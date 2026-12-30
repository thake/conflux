use super::*;

fn discover_local_ip(bind_addr: SocketAddr) -> IpAddr {
    if !bind_addr.ip().is_unspecified() {
        return bind_addr.ip();
    }
    if let Ok(s) = StdUdpSocket::bind("0.0.0.0:0")
        && s.connect("8.8.8.8:80").is_ok()
        && let Ok(local) = s.local_addr()
    {
        return local.ip();
    }
    IpAddr::V4(Ipv4Addr::LOCALHOST)
}

/// Sends an RFC 5389 STUN Binding Request from `socket` to each STUN/TURN server address
/// until a `XOR-MAPPED-ADDRESS` (or `MAPPED-ADDRESS`) public IPv4/IPv6 socket address is returned.
async fn gather_srflx_candidate(
    socket: &UdpSocket,
    stun_servers: &[SocketAddr],
) -> Option<SocketAddr> {
    const MAGIC_COOKIE: u32 = 0x2112_A442;
    if stun_servers.is_empty() {
        return None;
    }
    let txn_id = crate::turn::gen_txn_id(0);

    let mut req = [0u8; 20];
    req[0..2].copy_from_slice(&0x0001_u16.to_be_bytes()); // Binding Request
    req[2..4].copy_from_slice(&0x0000_u16.to_be_bytes()); // Length = 0
    req[4..8].copy_from_slice(&MAGIC_COOKIE.to_be_bytes());
    req[8..20].copy_from_slice(&txn_id);

    for &srv in stun_servers {
        let _ = socket.send_to(&req, srv).await;
    }

    let mut buf = [0u8; 512];
    let deadline = tokio::time::Instant::now() + std::time::Duration::from_millis(1200);
    while tokio::time::Instant::now() < deadline {
        let remain = deadline.saturating_duration_since(tokio::time::Instant::now());
        let Ok(Ok((n, _from))) = tokio::time::timeout(remain, socket.recv_from(&mut buf)).await
        else {
            break;
        };
        if n < 20 {
            continue;
        }
        let msg_type = u16::from_be_bytes([buf[0], buf[1]]);
        let cookie = u32::from_be_bytes([buf[4], buf[5], buf[6], buf[7]]);
        if msg_type != 0x0101 || cookie != MAGIC_COOKIE || buf[8..20] != txn_id {
            continue;
        }
        let msg_len = u16::from_be_bytes([buf[2], buf[3]]) as usize;
        let end = (20 + msg_len).min(n);
        let mut pos = 20;
        let mut mapped_fallback = None;
        while pos + 4 <= end {
            let attr_type = u16::from_be_bytes([buf[pos], buf[pos + 1]]);
            let attr_len = u16::from_be_bytes([buf[pos + 2], buf[pos + 3]]) as usize;
            pos += 4;
            if pos + attr_len > end {
                break;
            }
            let val = &buf[pos..pos + attr_len];
            // 0x0020 = XOR-MAPPED-ADDRESS, 0x0001 = MAPPED-ADDRESS
            if attr_type == 0x0020 && attr_len >= 8 && val[1] == 0x01 {
                let xport = u16::from_be_bytes([val[2], val[3]]) ^ ((MAGIC_COOKIE >> 16) as u16);
                let xip = u32::from_be_bytes([val[4], val[5], val[6], val[7]]) ^ MAGIC_COOKIE;
                return Some(SocketAddr::new(IpAddr::V4(Ipv4Addr::from(xip)), xport));
            } else if attr_type == 0x0001 && attr_len >= 8 && val[1] == 0x01 {
                let port = u16::from_be_bytes([val[2], val[3]]);
                let ip = Ipv4Addr::new(val[4], val[5], val[6], val[7]);
                mapped_fallback = Some(SocketAddr::new(IpAddr::V4(ip), port));
            }
            // Attributes are padded to 4-byte boundaries.
            pos += (attr_len + 3) & !3;
        }
        if mapped_fallback.is_some() {
            return mapped_fallback;
        }
    }
    None
}

static USER_VIDEO_CODEC_POLICY: AtomicU8 = AtomicU8::new(0);

/// Sets the process-wide user video codec preference configured via Settings UI
/// (`Auto` delegates to the hardware-aware codec planner).
pub fn set_user_video_codec_policy(policy: WebRtcVideoCodecPolicy) {
    USER_VIDEO_CODEC_POLICY.store(policy.as_u8(), Ordering::Relaxed);
}

/// Returns the user-selected video codec preference (`Auto` by default).
pub fn user_video_codec_policy() -> WebRtcVideoCodecPolicy {
    WebRtcVideoCodecPolicy::from_u8(USER_VIDEO_CODEC_POLICY.load(Ordering::Relaxed))
}

/// Parses optional `CONFLUX_VIDEO_CODEC` override (`vp9` / `vp9-svc` / `av1` / `h264` / `vp8`).
pub fn env_video_codec_policy() -> Option<WebRtcVideoCodecPolicy> {
    std::env::var("CONFLUX_VIDEO_CODEC").ok().and_then(|v| {
        match v.trim().to_ascii_lowercase().as_str() {
            "vp9" | "vp9-svc" => Some(WebRtcVideoCodecPolicy::PreferVp9),
            "av1" => Some(WebRtcVideoCodecPolicy::PreferAv1),
            "h264" => Some(WebRtcVideoCodecPolicy::PreferH264),
            "vp8" => Some(WebRtcVideoCodecPolicy::PreferVp8),
            _ => None,
        }
    })
}

/// Returns the active explicit codec override, giving `CONFLUX_VIDEO_CODEC` highest precedence,
/// followed by a non-`Auto` Settings UI preference, or `None` when automatic HW-aware selection
/// should decide.
pub fn effective_video_codec_policy_override() -> Option<WebRtcVideoCodecPolicy> {
    if let Some(env_p) = env_video_codec_policy() {
        return Some(env_p);
    }
    match user_video_codec_policy() {
        WebRtcVideoCodecPolicy::Auto => None,
        other => Some(other),
    }
}

/// Best-effort enlargement of UDP `SO_SNDBUF` / `SO_RCVBUF` to 2 MiB so multi-packet QHD/HD
/// screen-share keyframes (~100–250 KB) never overflow Linux's default 212 KiB UDP socket buffer
/// and trigger loopback/LAN packet drops + RTCP PLI storms.
#[cfg(unix)]
pub(crate) fn enlarge_udp_socket_buffers(socket: &UdpSocket) {
    use std::os::fd::AsRawFd;
    let fd = socket.as_raw_fd();
    let buf_bytes: libc::c_int = 2 * 1024 * 1024;
    let len = std::mem::size_of::<libc::c_int>() as libc::socklen_t;
    // SAFETY: `fd` is a live open UDP socket descriptor owned by `socket`, and `buf_bytes` is a
    // valid aligned `c_int` matching `len`. Failures are intentionally ignored (kernel caps to
    // `net.core.{w,r}mem_max`).
    unsafe {
        let _ = libc::setsockopt(
            fd,
            libc::SOL_SOCKET,
            libc::SO_SNDBUF,
            (&raw const buf_bytes).cast(),
            len,
        );
        let _ = libc::setsockopt(
            fd,
            libc::SOL_SOCKET,
            libc::SO_RCVBUF,
            (&raw const buf_bytes).cast(),
            len,
        );
    }
}

#[cfg(not(unix))]
pub(crate) fn enlarge_udp_socket_buffers(_socket: &UdpSocket) {}

impl WebRtcPeer {
    /// Creates an offering WebRTC peer and generates its initial SDP offer.
    pub async fn new_offerer(cfg: WebRtcSessionConfig) -> Result<(Self, String)> {
        let socket = UdpSocket::bind(cfg.bind_addr)
            .await
            .map_err(|e| MediaError::Pipeline(format!("WebRTC UDP bind failed: {e}")))?;
        enlarge_udp_socket_buffers(&socket);
        let raw_local = socket
            .local_addr()
            .map_err(|e| MediaError::Pipeline(format!("WebRTC local_addr failed: {e}")))?;
        let local_ip = discover_local_ip(cfg.bind_addr);
        let local_addr = SocketAddr::new(local_ip, raw_local.port());

        let sends_video = (cfg.video && cfg.direction != WebRtcDirection::RecvOnly)
            || (cfg.screen_video
                && cfg.screen_video_direction.unwrap_or(cfg.direction)
                    != WebRtcDirection::RecvOnly);
        let bwe_enabled = cfg.enable_bwe && sends_video;
        let quality = cfg.quality.unwrap_or_else(|| {
            Arc::new(AdaptiveVideoQuality::new(
                AdaptiveBitrateConfig::webrtc_camera(),
            ))
        });
        let mut builder = Rtc::builder().set_fingerprint_verification(cfg.verify_fingerprint);
        if bwe_enabled {
            builder = builder.enable_bwe(Some(Bitrate::bps(u64::from(
                quality
                    .config()
                    .start_bps
                    .saturating_add(quality.config().audio_reserve_bps),
            ))));
        }
        let policy_override = effective_video_codec_policy_override();
        let (hw_auto_codec, av1_ok) = tokio::task::spawn_blocking(|| {
            (
                hwaccel::preferred_auto_video_codec(),
                hwaccel::has_av1_support(),
            )
        })
        .await
        .unwrap_or((VideoCodec::Vp8, false));
        let effective_policy = codec_plan::resolve_offer_codec_policy(
            cfg.video_codec_policy,
            cfg.opus_vp8_only,
            policy_override,
            hw_auto_codec,
        );
        let initial_codec = codec_plan::initial_codec_for_policy(effective_policy, av1_ok);
        builder = codec_plan::configure_rtc_codecs(builder, effective_policy, av1_ok, false);
        let mut rtc = builder.build(Instant::now());
        let cand = Candidate::host(local_addr, "udp")
            .map_err(|e| MediaError::Pipeline(format!("WebRTC host candidate failed: {e}")))?;
        rtc.add_local_candidate(cand);
        let mut gathered_srflx = false;
        if let Some(srflx_addr) = gather_srflx_candidate(&socket, &cfg.stun_servers).await
            && srflx_addr != local_addr
            && let Ok(srflx) = Candidate::server_reflexive(srflx_addr, local_addr, "udp")
        {
            info!(
                %srflx_addr,
                %local_addr,
                "Gathered STUN server-reflexive (srflx) ICE candidate"
            );
            rtc.add_local_candidate(srflx);
            gathered_srflx = true;
        }
        let turn_relay = if !cfg.turn_servers.is_empty() {
            let alloc = TurnAllocation::allocate_first(&cfg.turn_servers).await;
            if let Some(ref a) = alloc {
                if !gathered_srflx
                    && let Some(mapped) = a.mapped_addr()
                    && mapped != local_addr
                    && let Ok(srflx) = Candidate::server_reflexive(mapped, local_addr, "udp")
                {
                    rtc.add_local_candidate(srflx);
                }
                if let Ok(relayed) = Candidate::relayed(a.relayed_addr(), local_addr, "udp") {
                    info!(
                        relayed = %a.relayed_addr(),
                        transport = a.transport().as_str(),
                        "Added TURN relayed ICE candidate"
                    );
                    rtc.add_local_candidate(relayed);
                }
            }
            alloc
        } else {
            None
        };

        let mut change = rtc.sdp_api();
        let dir = cfg.direction.to_str0m();
        let audio_mid = if cfg.audio {
            Some(change.add_media(
                MediaKind::Audio,
                dir,
                cfg.audio_stream_id.clone(),
                cfg.audio_track_id.clone(),
                None,
            ))
        } else {
            None
        };
        let screen_stream_id = uuid::Uuid::new_v4().to_string();
        let screen_audio_mid = if cfg.screen_audio {
            Some(change.add_media(
                MediaKind::Audio,
                dir,
                Some(screen_stream_id.clone()),
                Some(uuid::Uuid::new_v4().to_string()),
                None,
            ))
        } else {
            None
        };
        let video_simulcast = if !cfg.simulcast_rids.is_empty() {
            let mut sim = Simulcast::new();
            for rid in &cfg.simulcast_rids {
                sim.add_send_layer(SimulcastLayer::new(rid));
            }
            Some(sim)
        } else {
            None
        };
        let video_mid = if cfg.video {
            Some(change.add_media(
                MediaKind::Video,
                dir,
                cfg.video_stream_id.clone(),
                cfg.video_track_id.clone(),
                video_simulcast,
            ))
        } else {
            None
        };
        let screen_video_mid = if cfg.screen_video {
            let sdir = cfg
                .screen_video_direction
                .unwrap_or(cfg.direction)
                .to_str0m();
            Some(change.add_media(
                MediaKind::Video,
                sdir,
                Some(screen_stream_id),
                Some(uuid::Uuid::new_v4().to_string()),
                None,
            ))
        } else {
            None
        };
        for dc_label in &cfg.data_channels {
            change.add_channel(dc_label.clone());
        }
        let (offer, pending) = change
            .apply()
            .ok_or_else(|| MediaError::Pipeline("WebRTC SDP offer had no media lines".into()))?;
        let offer_sdp = normalize_outbound_sdp_origin(&offer.to_sdp_string());
        let (negotiated_codec_tx, _) = tokio::sync::watch::channel(initial_codec);
        let (negotiated_simulcast_tx, _) = tokio::sync::watch::channel(cfg.simulcast_rids.clone());

        Ok((
            Self {
                rtc,
                socket,
                local_addr,
                turn_relay,
                pending_offer: Some(pending),
                audio_mid,
                screen_audio_mid,
                video_mid,
                screen_video_mid,
                keyframe_flag: cfg
                    .keyframe_flag
                    .unwrap_or_else(|| Arc::new(AtomicBool::new(false))),
                screen_keyframe_flag: cfg
                    .screen_keyframe_flag
                    .unwrap_or_else(|| Arc::new(AtomicBool::new(false))),
                bwe_enabled,
                extended_vp8_descriptor: cfg.extended_vp8_descriptor,
                quality,
                sfu_subscribed_mask: cfg.sfu_subscribed_mask,
                negotiated_video_codec: Arc::new(AtomicU8::new(initial_codec as u8)),
                negotiated_codec_tx,
                negotiated_simulcast_tx,
                e2ee: cfg.e2ee,
                allow_non_sha256_dtls_fallback: !cfg.verify_fingerprint,
            },
            offer_sdp,
        ))
    }

    /// Creates an answering WebRTC peer from a remote SDP offer and returns `(peer, answer_sdp)`.
    pub async fn accept_offer(offer_sdp: &str, bind_addr: SocketAddr) -> Result<(Self, String)> {
        Self::accept_offer_with_options(offer_sdp, bind_addr, false, None, None).await
    }

    /// Creates an answering WebRTC peer with optional TWCC/REMB BWE (`bwe_enabled`), shared
    /// [`AdaptiveVideoQuality`], and SFU simulcast subscription mask.
    pub async fn accept_offer_with_options(
        offer_sdp: &str,
        bind_addr: SocketAddr,
        bwe_enabled: bool,
        quality: Option<Arc<AdaptiveVideoQuality>>,
        sfu_subscribed_mask: Option<Arc<AtomicU8>>,
    ) -> Result<(Self, String)> {
        Self::accept_offer_with_ice_and_e2ee(
            offer_sdp,
            bind_addr,
            bwe_enabled,
            quality,
            sfu_subscribed_mask,
            &[],
            &[],
            None,
        )
        .await
    }

    /// Full answering peer constructor supporting TWCC/REMB BWE, simulcast subscription mask,
    /// STUN/TURN corporate-firewall traversal, and frame-level SFrame/Insertable-Streams E2EE.
    ///
    /// Enforces cryptographic SHA-256 DTLS certificate fingerprint verification (fails closed if
    /// the remote SDP lacks a `sha-256` fingerprint).
    #[allow(clippy::too_many_arguments)]
    pub async fn accept_offer_with_ice_and_e2ee(
        offer_sdp: &str,
        bind_addr: SocketAddr,
        bwe_enabled: bool,
        quality: Option<Arc<AdaptiveVideoQuality>>,
        sfu_subscribed_mask: Option<Arc<AtomicU8>>,
        stun_servers: &[SocketAddr],
        turn_servers: &[TurnServerConfig],
        e2ee: Option<crate::e2ee::SharedFrameCryptor>,
    ) -> Result<(Self, String)> {
        Self::accept_offer_with_ice_e2ee_and_fallback(
            offer_sdp,
            bind_addr,
            bwe_enabled,
            quality,
            sfu_subscribed_mask,
            stun_servers,
            turn_servers,
            e2ee,
            false,
        )
        .await
    }

    /// Answering peer constructor with an explicit opt-in `allow_non_sha256_dtls_fallback`
    /// reserved exclusively for legacy mediasoup (`bbb-webrtc-sfu`) offers that omit `sha-256`.
    #[allow(clippy::too_many_arguments)]
    pub async fn accept_offer_with_ice_e2ee_and_fallback(
        offer_sdp: &str,
        bind_addr: SocketAddr,
        bwe_enabled: bool,
        quality: Option<Arc<AdaptiveVideoQuality>>,
        sfu_subscribed_mask: Option<Arc<AtomicU8>>,
        stun_servers: &[SocketAddr],
        turn_servers: &[TurnServerConfig],
        e2ee: Option<crate::e2ee::SharedFrameCryptor>,
        allow_non_sha256_dtls_fallback: bool,
    ) -> Result<(Self, String)> {
        Self::accept_offer_with_policy_inner(
            offer_sdp,
            bind_addr,
            bwe_enabled,
            quality,
            sfu_subscribed_mask,
            stun_servers,
            turn_servers,
            e2ee,
            allow_non_sha256_dtls_fallback,
            WebRtcVideoCodecPolicy::Auto,
        )
        .await
    }

    #[allow(clippy::too_many_arguments)]
    pub(crate) async fn accept_offer_with_policy_inner(
        offer_sdp: &str,
        bind_addr: SocketAddr,
        bwe_enabled: bool,
        quality: Option<Arc<AdaptiveVideoQuality>>,
        sfu_subscribed_mask: Option<Arc<AtomicU8>>,
        stun_servers: &[SocketAddr],
        turn_servers: &[TurnServerConfig],
        e2ee: Option<crate::e2ee::SharedFrameCryptor>,
        allow_non_sha256_dtls_fallback: bool,
        requested_codec_policy: WebRtcVideoCodecPolicy,
    ) -> Result<(Self, String)> {
        let socket = UdpSocket::bind(bind_addr)
            .await
            .map_err(|e| MediaError::Pipeline(format!("WebRTC UDP bind failed: {e}")))?;
        enlarge_udp_socket_buffers(&socket);
        let raw_local = socket
            .local_addr()
            .map_err(|e| MediaError::Pipeline(format!("WebRTC local_addr failed: {e}")))?;
        let local_ip = discover_local_ip(bind_addr);
        let local_addr = SocketAddr::new(local_ip, raw_local.port());

        let quality = quality.unwrap_or_else(|| {
            Arc::new(AdaptiveVideoQuality::new(
                AdaptiveBitrateConfig::webrtc_camera(),
            ))
        });

        let (effective_offer, verify_dtls) =
            sanitize_offer_dtls_fingerprints(offer_sdp, allow_non_sha256_dtls_fallback)?;
        let mut builder = Rtc::builder().set_fingerprint_verification(verify_dtls);
        if bwe_enabled {
            builder = builder.enable_bwe(Some(Bitrate::bps(u64::from(
                quality
                    .config()
                    .start_bps
                    .saturating_add(quality.config().audio_reserve_bps),
            ))));
        }
        // Only apply local hardware-encode codec priority when the remote offer actually requests
        // local video transmission (e.g. Jitsi `sendrecv`/`recvonly`), preserving remote sender
        // preference on receive-only subscriber offers (LiveKit/BBB 3.0 viewers).
        if codec_plan::offer_requests_local_video_send(&effective_offer) {
            let policy_override = if requested_codec_policy != WebRtcVideoCodecPolicy::Auto {
                Some(requested_codec_policy)
            } else {
                effective_video_codec_policy_override()
            };
            let (hw_auto_codec, av1_ok) = tokio::task::spawn_blocking(|| {
                (
                    hwaccel::preferred_auto_video_codec(),
                    hwaccel::has_av1_support(),
                )
            })
            .await
            .unwrap_or((VideoCodec::Vp8, false));
            if let Some(answer_policy) = codec_plan::resolve_answer_codec_policy(
                &effective_offer,
                policy_override,
                hw_auto_codec,
            ) {
                builder = codec_plan::configure_rtc_codecs(builder, answer_policy, av1_ok, true);
            }
        }
        let mut rtc = builder.build(Instant::now());
        let cand = Candidate::host(local_addr, "udp")
            .map_err(|e| MediaError::Pipeline(format!("WebRTC host candidate failed: {e}")))?;
        rtc.add_local_candidate(cand);

        if !stun_servers.is_empty()
            && let Some(srflx_addr) = gather_srflx_candidate(&socket, stun_servers).await
            && srflx_addr != local_addr
            && let Ok(srflx) = Candidate::server_reflexive(srflx_addr, local_addr, "udp")
        {
            info!(
                %srflx_addr,
                %local_addr,
                "Gathered answering-peer STUN server-reflexive (srflx) ICE candidate"
            );
            rtc.add_local_candidate(srflx);
        }

        let mut turn_relay: Option<TurnAllocation> = None;
        if let Some(alloc) = TurnAllocation::allocate_first(turn_servers).await {
            let relayed = alloc.relayed_addr();
            if let Ok(relay_cand) = Candidate::relayed(relayed, local_addr, "udp") {
                info!(
                    %relayed,
                    transport = ?alloc.transport(),
                    "Gathered answering-peer TURN relayed ICE candidate"
                );
                rtc.add_local_candidate(relay_cand);
            }
            if let Some(mapped) = alloc.mapped_addr()
                && mapped != local_addr
                && let Ok(srflx) = Candidate::server_reflexive(mapped, local_addr, "udp")
            {
                rtc.add_local_candidate(srflx);
            }
            turn_relay = Some(alloc);
        }

        let offer = SdpOffer::from_sdp_string(&effective_offer)
            .map_err(|e| MediaError::Pipeline(format!("Invalid WebRTC SDP offer: {e}")))?;
        let answer = rtc
            .sdp_api()
            .accept_offer(offer)
            .map_err(|e| MediaError::Pipeline(format!("WebRTC accept_offer failed: {e}")))?;
        let answer_sdp = normalize_outbound_sdp_origin(&answer.to_sdp_string());

        // Parse initial outbound simulcast RIDs and primary video mid straight from the SDP answer
        // (supports RFC 8853 dual-direction lines such as `a=simulcast:recv r1 send q;h;f`).
        let mut initial_simulcast_rids: Vec<String> = Vec::new();
        let mut initial_video_mid: Option<Mid> = None;
        let mut initial_screen_video_mid: Option<Mid> = None;
        let mut in_video_section = false;
        for l in answer_sdp.lines() {
            let t = l.trim();
            if let Some(m) = t.strip_prefix("m=") {
                in_video_section = m.starts_with("video ");
            } else if in_video_section && let Some(mid_str) = t.strip_prefix("a=mid:") {
                let trimmed = mid_str.trim();
                if !trimmed.is_empty() {
                    if initial_video_mid.is_none() {
                        initial_video_mid = Some(Mid::from(trimmed));
                    } else if initial_screen_video_mid.is_none() {
                        initial_screen_video_mid = Some(Mid::from(trimmed));
                    }
                }
            } else if let Some(rest) = t.strip_prefix("a=simulcast:") {
                let parts: Vec<&str> = rest.split_whitespace().collect();
                let mut i = 0usize;
                while i + 1 < parts.len() {
                    if parts[i].eq_ignore_ascii_case("send") {
                        for tok in parts[i + 1].split([';', ',']) {
                            let clean = tok.trim().trim_start_matches('~');
                            if !clean.is_empty() {
                                initial_simulcast_rids.push(clean.to_string());
                            }
                        }
                    }
                    i += 2;
                }
            }
        }
        let (negotiated_codec_tx, _) = tokio::sync::watch::channel(VideoCodec::Vp8);
        let (negotiated_simulcast_tx, _) = tokio::sync::watch::channel(initial_simulcast_rids);
        let mut peer = Self {
            rtc,
            socket,
            local_addr,
            turn_relay,
            pending_offer: None,
            audio_mid: None,
            screen_audio_mid: None,
            video_mid: initial_video_mid,
            screen_video_mid: initial_screen_video_mid,
            keyframe_flag: Arc::new(AtomicBool::new(false)),
            screen_keyframe_flag: Arc::new(AtomicBool::new(false)),
            bwe_enabled,
            extended_vp8_descriptor: true,
            quality,
            sfu_subscribed_mask,
            negotiated_video_codec: Arc::new(AtomicU8::new(VideoCodec::Vp8 as u8)),
            negotiated_codec_tx,
            negotiated_simulcast_tx,
            e2ee,
            allow_non_sha256_dtls_fallback,
        };
        peer.refresh_negotiated_video_codec();
        Ok((peer, answer_sdp))
    }

    fn detect_video_codec_for_mid(&mut self, mid: Mid) -> Option<VideoCodec> {
        let writer = self.rtc.writer(mid)?;
        for params in writer.payload_params() {
            match params.spec().codec {
                str0m::format::Codec::H264 => return Some(VideoCodec::H264),
                str0m::format::Codec::Vp8 => return Some(VideoCodec::Vp8),
                str0m::format::Codec::Vp9 => return Some(VideoCodec::Vp9),
                str0m::format::Codec::Av1 => return Some(VideoCodec::Av1),
                _ => {}
            }
        }
        None
    }

    fn detect_simulcast_rids_for_mid(&self, mid: Mid) -> Vec<String> {
        match self.rtc.media(mid).map(|m| m.rids_tx()) {
            Some(Rids::Specific(v)) => v.iter().map(ToString::to_string).collect(),
            _ => Vec::new(),
        }
    }

    pub(super) fn refresh_negotiated_video_codec(&mut self) -> VideoCodec {
        if let Some(vmid) = self.video_mid {
            let rids = self.detect_simulcast_rids_for_mid(vmid);
            self.negotiated_simulcast_tx.send_replace(rids);
        }
        let detected = self
            .video_mid
            .and_then(|m| self.detect_video_codec_for_mid(m))
            .or_else(|| {
                self.screen_video_mid
                    .and_then(|m| self.detect_video_codec_for_mid(m))
            });
        if let Some(codec) = detected {
            let prev = VideoCodec::from_u8(
                self.negotiated_video_codec
                    .swap(codec as u8, Ordering::Relaxed),
            );
            if prev != codec {
                info!(
                    prev = prev.as_str(),
                    negotiated = codec.as_str(),
                    "WebRTC negotiated outbound video codec"
                );
            }
            self.negotiated_codec_tx.send_replace(codec);
            codec
        } else {
            VideoCodec::from_u8(self.negotiated_video_codec.load(Ordering::Relaxed))
        }
    }

    /// Returns the currently negotiated outbound video codec for this peer.
    pub fn negotiated_video_codec(&self) -> VideoCodec {
        VideoCodec::from_u8(self.negotiated_video_codec.load(Ordering::Relaxed))
    }

    /// Returns the simulcast send RIDs accepted by the remote peer/SFU on `video_mid`.
    pub fn negotiated_simulcast_rids(&self) -> Vec<String> {
        self.negotiated_simulcast_tx.borrow().clone()
    }

    /// Applies the remote SDP answer to an offering peer.
    pub fn apply_answer(&mut self, answer_sdp: &str) -> Result<()> {
        let pending = self
            .pending_offer
            .take()
            .ok_or_else(|| MediaError::Pipeline("WebRTC peer has no pending offer".into()))?;
        let answer = SdpAnswer::from_sdp_string(answer_sdp)
            .map_err(|e| MediaError::Pipeline(format!("Invalid WebRTC SDP answer: {e}")))?;
        self.rtc
            .sdp_api()
            .accept_answer(pending, answer)
            .map_err(|e| MediaError::Pipeline(format!("WebRTC accept_answer failed: {e}")))?;
        let negotiated = self.refresh_negotiated_video_codec();
        info!(
            codec = negotiated.as_str(),
            "Applied remote SDP answer and resolved negotiated video codec"
        );
        Ok(())
    }

    /// Adds a Trickle ICE candidate (`candidate:...` or `a=candidate:...`).
    pub fn add_remote_candidate(&mut self, candidate_sdp: &str) -> Result<()> {
        let trimmed = candidate_sdp
            .trim()
            .strip_prefix("a=")
            .unwrap_or(candidate_sdp.trim());
        let cand = Candidate::from_sdp_string(trimmed)
            .map_err(|e| MediaError::Pipeline(format!("Invalid ICE candidate: {e}")))?;
        self.rtc.add_remote_candidate(cand);
        Ok(())
    }

    pub fn audio_mid_str(&self) -> Option<String> {
        self.audio_mid.map(|m| m.to_string())
    }

    pub fn screen_audio_mid_str(&self) -> Option<String> {
        self.screen_audio_mid.map(|m| m.to_string())
    }

    pub fn video_mid_str(&self) -> Option<String> {
        self.video_mid.map(|m| m.to_string())
    }

    pub fn screen_video_mid_str(&self) -> Option<String> {
        self.screen_video_mid.map(|m| m.to_string())
    }

    pub fn local_addr(&self) -> SocketAddr {
        self.local_addr
    }
}

/// Rewrites `str0m`'s `o=str0m-<ver> <sessid> <ver> IN IP4 0.0.0.0` SDP origin line to match
/// Chrome's RFC 8829 origin (`o=- <sessid> <ver> IN IP4 127.0.0.1`) so WebRTC signaling never
/// advertises the internal Rust engine name/version on the wire.
pub fn normalize_outbound_sdp_origin(sdp: &str) -> String {
    let mut out = String::with_capacity(sdp.len());
    for line in sdp.split_inclusive('\n') {
        let trimmed = line.trim_end_matches(['\r', '\n']);
        let ending = &line[trimmed.len()..];
        if let Some(rest) = trimmed.strip_prefix("o=") {
            let mut parts: Vec<&str> = rest.split_whitespace().collect();
            if parts.len() >= 6 && parts[0].starts_with("str0m") {
                parts[0] = "-";
                if parts[5] == "0.0.0.0" {
                    parts[5] = "127.0.0.1";
                }
                out.push_str("o=");
                out.push_str(&parts.join(" "));
                out.push_str(ending);
                continue;
            }
        }
        out.push_str(line);
    }
    out
}

/// Sanitizes remote SDP `a=fingerprint:` lines for `str0m` 0.26 (which verifies `sha-256`).
///
/// - If any `a=fingerprint:sha-256 ` line is present, strips non-`sha-256` lines and keeps
///   cryptographic DTLS verification enabled (`verify = true`) so an attacker appending a
///   secondary non-`sha-256` line can never downgrade verification.
/// - If no `a=fingerprint:sha-256 ` line is present, fails closed unless the caller explicitly
///   opted into `allow_non_sha256_fallback` (reserved for BBB 3.0 mediasoup SFU).
pub(crate) fn sanitize_offer_dtls_fingerprints(
    offer_sdp: &str,
    allow_non_sha256_fallback: bool,
) -> Result<(String, bool)> {
    let mut has_any_fp = false;
    let mut has_sha256 = false;
    let mut has_non_sha256 = false;
    for l in offer_sdp.lines() {
        let t = l.trim();
        if t.starts_with("a=fingerprint:") {
            has_any_fp = true;
            if t.to_ascii_lowercase().starts_with("a=fingerprint:sha-256 ") {
                has_sha256 = true;
            } else {
                has_non_sha256 = true;
            }
        }
    }
    if !has_any_fp || !has_non_sha256 {
        return Ok((offer_sdp.to_string(), true));
    }
    if has_sha256 {
        let mut filtered = String::with_capacity(offer_sdp.len());
        for line in offer_sdp.split_inclusive('\n') {
            let t = line.trim();
            if t.starts_with("a=fingerprint:")
                && !t.to_ascii_lowercase().starts_with("a=fingerprint:sha-256 ")
            {
                continue;
            }
            filtered.push_str(line);
        }
        return Ok((filtered, true));
    }
    if !allow_non_sha256_fallback {
        return Err(MediaError::Pipeline(
            "Remote SDP lacks a sha-256 DTLS fingerprint; refusing unverified DTLS handshake"
                .into(),
        ));
    }
    static WARNED_ONCE: std::sync::Once = std::sync::Once::new();
    let mut logged_warn = false;
    WARNED_ONCE.call_once(|| {
        tracing::warn!(
            "Remote BBB 3.0 SFU SDP advertises only non-sha-256 DTLS fingerprint; bypassing str0m 0.26 fingerprint check (suppressing further repetitions)"
        );
        logged_warn = true;
    });
    if !logged_warn {
        tracing::debug!(
            "Remote BBB 3.0 SFU SDP advertises only non-sha-256 DTLS fingerprint; bypassing str0m 0.26 fingerprint check"
        );
    }
    Ok((offer_sdp.to_string(), false))
}

#[cfg(test)]
mod origin_tests {
    use super::{normalize_outbound_sdp_origin, sanitize_offer_dtls_fingerprints};

    #[test]
    fn rewrites_str0m_origin_and_unspecified_ip_to_chrome_rfc8829_origin() {
        let raw = "v=0\r\no=str0m-0.26.0 4294967295 2 IN IP4 0.0.0.0\r\ns=-\r\n";
        let norm = normalize_outbound_sdp_origin(raw);
        assert_eq!(norm, "v=0\r\no=- 4294967295 2 IN IP4 127.0.0.1\r\ns=-\r\n");
        assert!(!norm.contains("str0m"));
    }

    #[test]
    fn dtls_fingerprint_sanitizer_preserves_verification_and_fails_closed() {
        // Appending a second non-sha-256 fingerprint must strip it and KEEP verification enabled!
        let dual = "v=0\r\na=fingerprint:sha-256 AA:BB\r\na=fingerprint:sha-384 CC:DD\r\n";
        let (clean, verify) = sanitize_offer_dtls_fingerprints(dual, false).unwrap();
        assert!(verify);
        assert!(clean.contains("sha-256 AA:BB"));
        assert!(!clean.contains("sha-384"));

        // Non-sha-256-only offer fails closed by default (Jitsi/LiveKit/Matrix/CMS)
        let sha384_only = "v=0\r\na=fingerprint:sha-384 CC:DD\r\n";
        assert!(sanitize_offer_dtls_fingerprints(sha384_only, false).is_err());

        // Explicit BBB 3.0 SFU fallback allows sha-384-only offer with verify=false
        let (_, verify_bbb) = sanitize_offer_dtls_fingerprints(sha384_only, true).unwrap();
        assert!(!verify_bbb);
    }
}
