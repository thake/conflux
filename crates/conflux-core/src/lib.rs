//! Headless call & media-signaling orchestration shared by `conflux-ui` and `conflux-cli`.
//!
//! Provides:
//! - Protocol-agnostic conferencing abstractions ([`protocol`]) with compile-time Cargo feature
//!   flags (`protocol-sfb`, `protocol-bbb`, `protocol-livekit`, `protocol-cms`, `protocol-jitsi`,
//!   `protocol-matrix`) and runtime [`ProtocolRegistry`] auto-detection.
//! - Shared LiveKit WebRTC session engine ([`livekit_session`]) reused by standalone LiveKit,
//!   BBB 4.0, and MatrixRTC / Element Call.
//! - Protocol-agnostic reconnect/backoff resilience helpers ([`resilience`]).
//!
//! # Core Invariants
//! - **Compile-time feature isolation:** Every single feature (`protocol-{sfb,bbb,livekit,cms,
//!   jitsi,matrix}`) MUST compile independently with `--no-default-features --features <flag>`
//!   (enforced by `make check` and CI).
//! - **Subscription-before-publish ordering:** Backends must subscribe to underlying protocol
//!   client event channels *before* awaiting SDP/media publish (`publish_audio_and_video`,
//!   `establish_cms_webrtc_peer`) so startup stream advertisements or reconnect events are never
//!   dropped.
//! - **Capability-driven contract:** Backends report accurate [`Capabilities`] (screenshare,
//!   polls, breakouts, raise hand, reactions, whiteboard) and update them dynamically on role or
//!   permission changes so the UI enforces server permissions faithfully.

#[cfg(feature = "protocol-bbb")]
pub mod bbb_backend;
#[cfg(feature = "protocol-cms")]
pub mod cms_backend;
pub mod command;
#[cfg(feature = "protocol-jitsi")]
pub mod jitsi_backend;
#[cfg(feature = "protocol-livekit")]
pub mod livekit_backend;
#[cfg(any(
    feature = "protocol-bbb",
    feature = "protocol-livekit",
    feature = "protocol-matrix"
))]
pub mod livekit_session;
#[cfg(feature = "protocol-matrix")]
pub mod matrix_backend;
pub mod protocol;
pub mod resilience;
#[cfg(feature = "protocol-sfb")]
pub mod sfb_backend;
#[cfg(feature = "protocol-sfb")]
pub mod sfb_media_session;

pub use command::MeetingCommand;
pub use protocol::{
    BackendProbeReport, BreakoutController, BreakoutJoinTarget, BreakoutParticipant, BreakoutRoom,
    Capabilities, ConferenceChatMessage, ConferenceEvent, ConferenceMediaBridge,
    ConferenceParticipant, ConferencePoll, ConferenceRole, ConferenceState, CoreError, CoreResult,
    CreateBreakoutRoomsRequest, MeetingBackend, MeetingProvider, ModeratorController,
    PollController, PollOption, PresentationController, PresentationSlide, PresentationViewer,
    ProtocolRegistry, ReactionPalette, ScreenAudioMode, SlideImageBytes,
    WEBRTC_CMD_CHANNEL_CAPACITY, WebRtcBridgeStatus, WebRtcMediaCommand, WebRtcMediaMode,
    WhiteboardColor, WhiteboardController, WhiteboardShape, WhiteboardShapeKind,
};

/// Creates a [`ProtocolRegistry`] populated with all compiled-in conferencing protocol providers.
pub fn default_registry() -> ProtocolRegistry {
    let mut reg = ProtocolRegistry::new();
    #[cfg(feature = "protocol-sfb")]
    reg.register(Box::new(sfb_backend::SfbProvider));
    #[cfg(feature = "protocol-bbb")]
    reg.register(Box::new(bbb_backend::BbbProvider));
    #[cfg(feature = "protocol-livekit")]
    reg.register(Box::new(livekit_backend::LiveKitProvider));
    #[cfg(feature = "protocol-cms")]
    reg.register(Box::new(cms_backend::CmsProvider));
    #[cfg(feature = "protocol-jitsi")]
    reg.register(Box::new(jitsi_backend::JitsiProvider));
    #[cfg(feature = "protocol-matrix")]
    reg.register(Box::new(matrix_backend::MatrixProvider));
    reg
}

#[cfg(feature = "protocol-sfb")]
pub use sfb_media_session::{SfbMediaSession, SharerFrameSlot};

#[cfg(feature = "protocol-sfb")]
mod sfb_media_bridge {
    use conflux_sfb::{
        AppSharingOffer, AppSharingRole, MediaRelayAccessToken, MeetingClient, NiceIceSession,
        Result, SfbError, SrtpKeyMaterial, connect_appsharing_xdata, parse_sdp_answer,
        parse_sdp_sections,
    };
    use conflux_sfb_media::{
        MS_RTP_VSR_SOURCE_ANY, RdpFrame, SrtpEndpointConfig, SrtpRtcpBridge, build_ms_rtp_vsr_rtcp,
        build_ms_rtp_vsr_rtcp_with_mode, spawn_rdp_sharer, spawn_rdp_viewer,
    };
    use std::collections::HashMap;
    use std::net::SocketAddr;
    use std::sync::Arc;
    use std::sync::atomic::Ordering;
    use std::time::Duration;
    use tokio::sync::Mutex;
    use tracing::{error, info};

    /// Local loopback UDP endpoint ready for `SrtpAudioTransport`.
    #[derive(Debug, Clone)]
    pub struct AudioBridgeEndpoint {
        pub local_rx_port: u16,
        pub remote_tx_port: u16,
        pub remote_key: [u8; 30],
        /// Random 32-bit RTP SSRC advertised in `m=audio` `a=x-ssrc-range`.
        pub local_ssrc: u32,
    }

    /// Local loopback UDP endpoint ready for `MultiStreamVideoReceiver` / `SrtpVideoSender`.
    #[derive(Debug, Clone)]
    pub struct VideoBridgeEndpoint {
        pub local_rx_port: u16,
        pub remote_tx_port: u16,
        pub remote_key: [u8; 30],
        pub payload_type: u8,
        /// Random 32-bit primary RTP SSRC advertised in `m=video` `a=x-ssrc-range`.
        pub local_ssrc: u32,
    }

    /// Result of activating `libnice` A/V loopback bridges and the `[MS-RTP]` VSR RTCP loop.
    pub struct AvBridgeResult {
        pub audio: Option<AudioBridgeEndpoint>,
        pub video: Option<VideoBridgeEndpoint>,
        pub vsr_task: Option<tokio::task::JoinHandle<()>>,
        /// Shared adaptive outbound video quality controller driven by decrypted SDES-SRTCP RR/REMB/VSR packets.
        pub video_quality: Option<Arc<conflux_media::AdaptiveVideoQuality>>,
        /// Channel to inject raw RTCP feedback packets (e.g. Receiver Reports / REMB) onto the live SDES-SRTCP video bridge.
        pub rtcp_tx: Option<tokio::sync::mpsc::Sender<Vec<u8>>>,
    }

    /// Parsed audio & multiplexed video parameters extracted from a SfB 2019 SDP answer.
    #[derive(Debug, Clone)]
    pub struct ParsedAvAnswerMedia {
        pub audio_key: SrtpKeyMaterial,
        pub video: Option<ParsedVideoAnswerMedia>,
    }

    #[derive(Debug, Clone)]
    pub struct ParsedVideoAnswerMedia {
        pub remote_key: SrtpKeyMaterial,
        pub payload_type: u8,
        pub primary_mcu_ssrc: u32,
        pub video_mcu_ssrcs: Vec<u32>,
    }

    /// Extracts audio and multiplexed Gallery video parameters from a SfB 2019 SDP answer.
    pub fn parse_av_answer_media(sdp_answer: &str) -> Option<ParsedAvAnswerMedia> {
        let sections = parse_sdp_sections(sdp_answer);
        let audio_key = sections
            .iter()
            .find(|s| s.media_type == "audio")
            .and_then(|s| s.remote_srtp_key.clone())
            .or_else(|| parse_sdp_answer(sdp_answer).and_then(|p| p.remote_srtp_key))?;

        let video_mcu_ssrcs: Vec<u32> = sections
            .iter()
            .filter(|s| s.media_type == "video" && s.remote_port > 0)
            .filter_map(|s| s.ssrc_range_start)
            .collect();

        let video = sections
            .iter()
            .find(|s| s.media_type == "video" && s.remote_port > 0)
            .and_then(|s| {
                let remote_key = s.remote_srtp_key.clone()?;
                let payload_type = s.payload_types.first().copied().unwrap_or(122);
                let primary_mcu_ssrc = s.ssrc_range_start.unwrap_or(0);
                Some(ParsedVideoAnswerMedia {
                    remote_key,
                    payload_type,
                    primary_mcu_ssrc,
                    video_mcu_ssrcs,
                })
            });

        Some(ParsedAvAnswerMedia { audio_key, video })
    }

    /// Gathers `libnice` (`OC2007R2`) candidates with optional MRAS Edge TURN relays,
    /// builds the `[MS-SDPEXT]` A/V offer, and posts `addAudioVideo` to UCWA.
    pub async fn start_av_negotiation(
        client: &Arc<Mutex<MeetingClient>>,
        mras: Option<&MediaRelayAccessToken>,
        local_audio_key_b64: &str,
        local_video_key_b64: Option<&str>,
        include_video: bool,
        vbss: bool,
        video_recvonly: bool,
    ) -> Result<NiceIceSession> {
        // Fetch server mediaPolicies BEFORE sending addAudioVideo (matching official SfB client).
        let _ = client.lock().await.fetch_media_policies().await;
        let nice = NiceIceSession::gather_av(mras, include_video).await?;
        let offer = nice.build_av_sdp_offer_with_dir(
            "0",
            local_audio_key_b64,
            local_video_key_b64,
            vbss,
            video_recvonly,
        )?;
        client.lock().await.add_audio_video(&offer).await?;
        Ok(nice)
    }

    /// Concurrent `RwLock`-backed variant of [`start_av_negotiation`] used by `SfbBackend`
    /// so long-running MRAS/ICE media setup never blocks concurrent chat or typing calls.
    pub async fn start_av_negotiation_rw(
        client: &Arc<tokio::sync::RwLock<MeetingClient>>,
        mras: Option<&MediaRelayAccessToken>,
        local_audio_key_b64: &str,
        local_video_key_b64: Option<&str>,
        include_video: bool,
        vbss: bool,
        video_recvonly: bool,
    ) -> Result<NiceIceSession> {
        let _ = client.read().await.fetch_media_policies().await;
        let nice = NiceIceSession::gather_av(mras, include_video).await?;
        let offer = nice.build_av_sdp_offer_with_dir(
            "0",
            local_audio_key_b64,
            local_video_key_b64,
            vbss,
            video_recvonly,
        )?;
        client.read().await.add_audio_video(&offer).await?;
        Ok(nice)
    }

    /// Sends a versioned mid-call A/V SDP renegotiation offer (e.g. toggling camera `sendrecv`/`recvonly`).
    pub async fn renegotiate_av_video(
        client: &Arc<Mutex<MeetingClient>>,
        nice: &NiceIceSession,
        local_audio_key_b64: &str,
        local_video_key_b64: Option<&str>,
        sdp_version: u32,
        video_recvonly: bool,
    ) -> Result<()> {
        let offer = nice.build_av_sdp_offer_versioned(
            "0",
            sdp_version,
            local_audio_key_b64,
            local_video_key_b64,
            false,
            video_recvonly,
        )?;
        client.lock().await.renegotiate_audio_video(&offer).await
    }

    /// Concurrent `RwLock`-backed variant of [`renegotiate_av_video`] used by `SfbBackend`.
    pub async fn renegotiate_av_video_rw(
        client: &Arc<tokio::sync::RwLock<MeetingClient>>,
        nice: &NiceIceSession,
        local_audio_key_b64: &str,
        local_video_key_b64: Option<&str>,
        sdp_version: u32,
        video_recvonly: bool,
    ) -> Result<()> {
        let offer = nice.build_av_sdp_offer_versioned(
            "0",
            sdp_version,
            local_audio_key_b64,
            local_video_key_b64,
            false,
            video_recvonly,
        )?;
        client.read().await.renegotiate_audio_video(&offer).await
    }

    /// Activates `libnice` audio + video + video-RTCP loopback bridges for a negotiated SDP answer
    /// and spawns the periodic `[MS-RTP]` VSR RTCP requester for active/multiplexed Gallery video.
    pub async fn activate_av_bridges(
        nice: &mut NiceIceSession,
        sdp_answer: &str,
        local_video_key_raw: [u8; 30],
        fallback_port: u16,
        participant_msis: Arc<Mutex<HashMap<u32, String>>>,
        slot_labels: Arc<Mutex<HashMap<u32, String>>>,
    ) -> Option<AvBridgeResult> {
        let parsed = parse_av_answer_media(sdp_answer)?;

        let a_sock = std::net::UdpSocket::bind("127.0.0.1:0").ok();
        let v_sock = std::net::UdpSocket::bind("127.0.0.1:0").ok();
        let vrtcp_sock = std::net::UdpSocket::bind("127.0.0.1:0").ok();
        let gst_rx_port = a_sock
            .as_ref()
            .and_then(|s| s.local_addr().ok())
            .map(|a| a.port())
            .unwrap_or(fallback_port);
        let prealloc_v_rx_port = v_sock
            .as_ref()
            .and_then(|s| s.local_addr().ok())
            .map(|a| a.port())
            .unwrap_or(fallback_port.saturating_add(2));
        let prealloc_vrtcp_rx_port = vrtcp_sock
            .as_ref()
            .and_then(|s| s.local_addr().ok())
            .map(|a| a.port())
            .unwrap_or(fallback_port.saturating_add(4));
        drop(a_sock);
        drop(v_sock);
        drop(vrtcp_sock);

        let gst_rx_addr: SocketAddr = format!("127.0.0.1:{gst_rx_port}").parse().ok()?;
        let audio = match nice.start_media_bridge(sdp_answer, gst_rx_addr).await {
            Ok(gst_tx_target) => Some(AudioBridgeEndpoint {
                local_rx_port: gst_rx_port,
                remote_tx_port: gst_tx_target.port(),
                remote_key: parsed.audio_key.raw,
                local_ssrc: nice.audio_ssrc(),
            }),
            Err(e) => {
                error!(error = %e, "libnice audio bridge failed");
                None
            }
        };

        let mut video = None;
        let mut vsr_task = None;
        let mut video_quality = None;
        let mut rtcp_tx = None;

        if let Some(vinfo) = parsed.video {
            let v_rx_addr: SocketAddr = format!("127.0.0.1:{prealloc_v_rx_port}").parse().ok()?;
            match nice.start_video_bridge(sdp_answer, v_rx_addr).await {
                Ok(v_tx_target) => {
                    let local_video_ssrc = nice.video_ssrc();
                    video = Some(VideoBridgeEndpoint {
                        local_rx_port: prealloc_v_rx_port,
                        remote_tx_port: v_tx_target.port(),
                        remote_key: vinfo.remote_key.raw,
                        payload_type: vinfo.payload_type,
                        local_ssrc: local_video_ssrc,
                    });

                    let rtcp_rx_addr: SocketAddr =
                        format!("127.0.0.1:{prealloc_vrtcp_rx_port}").parse().ok()?;
                    if let Ok(rtcp_tx_target) = nice.start_video_rtcp_bridge(rtcp_rx_addr).await {
                        let rcfg = SrtpEndpointConfig {
                            local_bind_port: prealloc_vrtcp_rx_port,
                            remote_host: "127.0.0.1".into(),
                            remote_port: rtcp_tx_target.port(),
                            local_key: local_video_key_raw,
                            remote_key: vinfo.remote_key.raw,
                        };
                        if let Ok(rb) = SrtpRtcpBridge::new(&rcfg) {
                            let _ = rb.start();
                            video_quality = Some(rb.quality());
                            let (r_tx, mut r_rx) = tokio::sync::mpsc::channel::<Vec<u8>>(32);
                            rtcp_tx = Some(r_tx);
                            let vpt = vinfo.payload_type;
                            let mcu_ssrc = vinfo.primary_mcu_ssrc;
                            let video_mcu_ssrcs = vinfo.video_mcu_ssrcs;
                            vsr_task = Some(tokio::spawn(async move {
                                let mut req_id: u16 = 1;
                                let mut interval = tokio::time::interval(Duration::from_secs(4));
                                interval.tick().await;
                                loop {
                                    tokio::select! {
                                        Some(raw_rtcp) = r_rx.recv() => {
                                            rb.send_rtcp(&raw_rtcp);
                                        }
                                        _ = interval.tick() => {
                                            let targets: Vec<(u32, String)> = participant_msis
                                                .lock()
                                                .await
                                                .iter()
                                                .map(|(&msi, name)| (msi, name.clone()))
                                                .take(6)
                                                .collect();
                                            if targets.is_empty() {
                                                let vsr = build_ms_rtp_vsr_rtcp(
                                                    local_video_ssrc,
                                                    mcu_ssrc,
                                                    MS_RTP_VSR_SOURCE_ANY,
                                                    req_id,
                                                    vpt,
                                                );
                                                req_id = req_id.wrapping_add(1).max(1);
                                                rb.send_rtcp(&vsr);
                                            } else {
                                                let max_slots = video_mcu_ssrcs.len().max(1);
                                                for (idx, (target_msi, name)) in
                                                    targets.into_iter().take(max_slots).enumerate()
                                                {
                                                    let sender_ssrc = local_video_ssrc
                                                        .wrapping_add((idx as u32) * 100);
                                                    let mcu_s = video_mcu_ssrcs
                                                        .get(idx)
                                                        .copied()
                                                        .unwrap_or(mcu_ssrc);
                                                    slot_labels.lock().await.insert(mcu_s, name);
                                                    let tv = build_ms_rtp_vsr_rtcp(
                                                        sender_ssrc,
                                                        mcu_s,
                                                        target_msi,
                                                        req_id,
                                                        vpt,
                                                    );
                                                    req_id = req_id.wrapping_add(1).max(1);
                                                    rb.send_rtcp(&tv);
                                                }
                                            }
                                        }
                                    }
                                }
                            }));
                        }
                    }
                }
                Err(e) => error!(error = %e, "libnice video bridge failed"),
            }
        }

        Some(AvBridgeResult {
            audio,
            video,
            vsr_task,
            video_quality,
            rtcp_tx,
        })
    }

    /// Result of activating a standalone SfB VbSS (`applicationsharing-video`) `libnice` bridge.
    pub struct VbssBridgeResult {
        pub video: VideoBridgeEndpoint,
        pub vsr_task: Option<tokio::task::JoinHandle<()>>,
        pub video_quality: Option<Arc<conflux_media::AdaptiveVideoQuality>>,
    }

    /// Extracts the `m=video` parameters from a standalone SfB VbSS (`RTCASMCU`) SDP answer.
    pub fn parse_vbss_answer_media(sdp_answer: &str) -> Option<ParsedVideoAnswerMedia> {
        let sections = parse_sdp_sections(sdp_answer);
        let video_mcu_ssrcs: Vec<u32> = sections
            .iter()
            .filter(|s| s.media_type == "video" && s.remote_port > 0)
            .filter_map(|s| s.ssrc_range_start)
            .collect();
        sections
            .iter()
            .find(|s| s.media_type == "video" && s.remote_port > 0)
            .and_then(|s| {
                let remote_key = s.remote_srtp_key.clone()?;
                let payload_type = s.payload_types.first().copied().unwrap_or(122);
                let primary_mcu_ssrc = s.ssrc_range_start.unwrap_or(0);
                Some(ParsedVideoAnswerMedia {
                    remote_key,
                    payload_type,
                    primary_mcu_ssrc,
                    video_mcu_ssrcs,
                })
            })
    }

    /// Gathers a standalone VbSS (`applicationsharing-video`) `libnice` session and posts the
    /// unidirectional (`a=sendonly` for Sharer, `a=recvonly` for Viewer) SDP offer to UCWA
    /// `addScreenSharing` / `addApplicationSharing`.
    pub async fn start_vbss_negotiation_rw(
        client: &Arc<tokio::sync::RwLock<MeetingClient>>,
        mras: Option<&MediaRelayAccessToken>,
        local_video_key_b64: &str,
        role: AppSharingRole,
    ) -> Result<NiceIceSession> {
        let nice = NiceIceSession::gather_vbss(mras).await?;
        let offer = nice.build_vbss_sdp_offer("0", local_video_key_b64, role)?;
        client
            .read()
            .await
            .add_application_sharing_sdp(&offer)
            .await?;
        Ok(nice)
    }

    /// Activates the standalone VbSS `libnice` video RTP + RTCP bridges for a `RTCASMCU` SDP answer.
    ///
    /// For [`AppSharingRole::Viewer`], also spawns a periodic `[MS-RTP]` VSR requester on RTCP
    /// component 2 targeting `target_msi` (or `MS_RTP_VSR_SOURCE_ANY` if not yet known) so
    /// `RTCASMCU` streams the active sharer's H.264 screen video.
    pub async fn activate_vbss_bridge(
        nice: &mut NiceIceSession,
        sdp_answer: &str,
        local_video_key_raw: [u8; 30],
        role: AppSharingRole,
        target_msi: Option<u32>,
        fallback_port: u16,
    ) -> Option<VbssBridgeResult> {
        let vinfo = parse_vbss_answer_media(sdp_answer)?;
        let v_sock = std::net::UdpSocket::bind("127.0.0.1:0").ok();
        let vrtcp_sock = std::net::UdpSocket::bind("127.0.0.1:0").ok();
        let prealloc_v_rx_port = v_sock
            .as_ref()
            .and_then(|s| s.local_addr().ok())
            .map(|a| a.port())
            .unwrap_or(fallback_port);
        let prealloc_vrtcp_rx_port = vrtcp_sock
            .as_ref()
            .and_then(|s| s.local_addr().ok())
            .map(|a| a.port())
            .unwrap_or(fallback_port.saturating_add(2));
        drop(v_sock);
        drop(vrtcp_sock);

        let v_rx_addr: SocketAddr = format!("127.0.0.1:{prealloc_v_rx_port}").parse().ok()?;
        let v_tx_target = match nice.start_video_bridge(sdp_answer, v_rx_addr).await {
            Ok(t) => t,
            Err(e) => {
                error!(error = %e, "libnice VbSS video bridge failed");
                return None;
            }
        };
        let local_video_ssrc = nice.video_ssrc();
        let video = VideoBridgeEndpoint {
            local_rx_port: prealloc_v_rx_port,
            remote_tx_port: v_tx_target.port(),
            remote_key: vinfo.remote_key.raw,
            payload_type: vinfo.payload_type,
            local_ssrc: local_video_ssrc,
        };

        let mut vsr_task = None;
        let mut video_quality = None;
        if let Ok(rtcp_rx_addr) =
            format!("127.0.0.1:{prealloc_vrtcp_rx_port}").parse::<SocketAddr>()
            && let Ok(rtcp_tx_target) = nice.start_video_rtcp_bridge(rtcp_rx_addr).await
        {
            let rcfg = SrtpEndpointConfig {
                local_bind_port: prealloc_vrtcp_rx_port,
                remote_host: "127.0.0.1".into(),
                remote_port: rtcp_tx_target.port(),
                local_key: local_video_key_raw,
                remote_key: vinfo.remote_key.raw,
            };
            if let Ok(rb) = SrtpRtcpBridge::new(&rcfg) {
                let _ = rb.start();
                video_quality = Some(rb.quality());
                let vpt = vinfo.payload_type;
                let mcu_ssrc = vinfo.primary_mcu_ssrc;
                let req_msi = target_msi.unwrap_or(MS_RTP_VSR_SOURCE_ANY);
                vsr_task = Some(tokio::spawn(async move {
                    if role == AppSharingRole::Viewer {
                        let mut req_id: u16 = 1;
                        tokio::time::sleep(Duration::from_millis(400)).await;
                        let mut interval = tokio::time::interval(Duration::from_secs(3));
                        loop {
                            interval.tick().await;
                            let vsr = build_ms_rtp_vsr_rtcp_with_mode(
                                local_video_ssrc,
                                mcu_ssrc,
                                req_msi,
                                req_id,
                                vpt,
                                0x01,
                            );
                            req_id = req_id.wrapping_add(1).max(1);
                            rb.send_rtcp(&vsr);
                        }
                    } else {
                        // Keep SRTCP bridge alive for sharer to receive PLI/REMB feedback from RTCASMCU
                        let _keep_alive = rb;
                        std::future::pending::<()>().await;
                    }
                }));
            }
        }

        Some(VbssBridgeResult {
            video,
            vsr_task,
            video_quality,
        })
    }

    /// Optional outbound screen-share frame source for [`run_appsharing_session`].
    pub struct SharerFrameSource {
        pub frame_rx: tokio::sync::mpsc::Receiver<RdpFrame>,
        pub width: u16,
        pub height: u16,
    }

    /// Runs a complete SfB 2019 RDP `applicationSharing` session over RFC 4571 ICE-TCP `x-data`:
    /// parses the SDP answer, connects SRTP `x-data`, performs STUN + UCWA renegotiation, and
    /// launches either the outbound `ironrdp` server (`Sharer`) or inbound viewer (`Viewer`).
    pub async fn run_appsharing_session(
        client: Arc<tokio::sync::RwLock<MeetingClient>>,
        offer: AppSharingOffer,
        sdp_answer: &str,
        sharer_source: Option<SharerFrameSource>,
        viewer_frame_tx: Option<tokio::sync::mpsc::Sender<RdpFrame>>,
    ) -> Result<()> {
        let ans = parse_sdp_answer(sdp_answer).ok_or_else(|| {
            SfbError::MediaNegotiation("Invalid applicationSharing SDP answer".into())
        })?;
        let (rip, rport) = ans.tcp_pass_relay_endpoint().ok_or_else(|| {
            SfbError::MediaNegotiation(
                "applicationSharing SDP missing TCP-PASS relay endpoint".into(),
            )
        })?;
        let rufrag = ans.ice_ufrag.clone().ok_or_else(|| {
            SfbError::MediaNegotiation("applicationSharing SDP missing ice-ufrag".into())
        })?;
        let rpwd = ans.ice_pwd.clone().ok_or_else(|| {
            SfbError::MediaNegotiation("applicationSharing SDP missing ice-pwd".into())
        })?;
        let rkey = ans.remote_srtp_key.clone().ok_or_else(|| {
            SfbError::MediaNegotiation("applicationSharing SDP missing SRTP key".into())
        })?;

        let peer_ip: std::net::IpAddr =
            rip.trim().trim_matches(['[', ']']).parse().map_err(|e| {
                SfbError::MediaNegotiation(format!(
                    "Invalid applicationSharing peer IP '{rip}': {e}"
                ))
            })?;
        let peer = SocketAddr::new(peer_ip, rport);

        let mut tr = connect_appsharing_xdata(
            peer,
            offer.ice_ufrag.clone(),
            offer.ice_pwd.clone(),
            rufrag,
            rpwd,
            offer.local_srtp_key.clone(),
            rkey,
            1,
        )
        .await?;

        for _ in 0..40 {
            if tr.ice_connected.load(Ordering::Relaxed) {
                break;
            }
            tokio::time::sleep(Duration::from_millis(150)).await;
        }
        if !tr.ice_connected.load(Ordering::Relaxed) {
            tr.stop();
            return Err(SfbError::MediaNegotiation(
                "AppSharing ICE-TCP STUN check timed out".into(),
            ));
        }

        let prflx = tr.prflx_addr.lock().ok().and_then(|g| *g);
        let _ = client
            .read()
            .await
            .renegotiate_application_sharing(&offer, &rip, rport, prflx, tr.local_addr.port())
            .await;
        tokio::time::sleep(Duration::from_millis(500)).await;

        struct AbortOnDrop(tokio::task::JoinHandle<()>);
        impl Drop for AbortOnDrop {
            fn drop(&mut self) {
                self.0.abort();
            }
        }

        if offer.role == AppSharingRole::Sharer {
            if let Some(src) = sharer_source {
                info!(
                    width = src.width,
                    height = src.height,
                    "Starting IronRDP server for outbound screen share"
                );
                let mut sharer_guard = AbortOnDrop(spawn_rdp_sharer(
                    tr.tx.clone(),
                    tr.take_rx(),
                    src.frame_rx,
                    src.width,
                    src.height,
                ));
                let _ = (&mut sharer_guard.0).await;
            }
        } else if let Some(tx) = viewer_frame_tx {
            let (mut frame_rx, rdp_handle) =
                spawn_rdp_viewer(tr.tx.clone(), tr.take_rx(), tr.local_addr);
            let _rdp_guard = AbortOnDrop(rdp_handle);
            while let Some(frame) = frame_rx.recv().await {
                if tx.send(frame).await.is_err() {
                    break;
                }
            }
        }

        Ok(())
    }
} // mod sfb_media_bridge

#[cfg(feature = "protocol-sfb")]
pub use sfb_media_bridge::{
    AudioBridgeEndpoint, AvBridgeResult, ParsedAvAnswerMedia, ParsedVideoAnswerMedia,
    SharerFrameSource, VbssBridgeResult, VideoBridgeEndpoint, activate_av_bridges,
    activate_vbss_bridge, parse_av_answer_media, parse_vbss_answer_media, renegotiate_av_video,
    renegotiate_av_video_rw, run_appsharing_session, start_av_negotiation, start_av_negotiation_rw,
    start_vbss_negotiation_rw,
};

#[cfg(all(test, feature = "protocol-sfb"))]
mod tests {
    use super::*;

    #[test]
    fn parses_multiplexed_gallery_av_answer_media() {
        let sdp = "v=0\r\n\
            o=- 1 2 IN IP4 10.0.0.5\r\n\
            s=session\r\n\
            c=IN IP4 10.0.0.5\r\n\
            t=0 0\r\n\
            m=audio 50000 RTP/SAVP 9\r\n\
            a=crypto:1 AES_CM_128_HMAC_SHA1_80 inline:AAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAA\r\n\
            m=video 50002 RTP/SAVP 122\r\n\
            a=crypto:1 AES_CM_128_HMAC_SHA1_80 inline:BBBBBBBBBBBBBBBBBBBBBBBBBBBBBBBBBBBBBBBB\r\n\
            a=x-ssrc-range:1029-1128\r\n\
            m=video 50002 RTP/SAVP 122\r\n\
            a=crypto:1 AES_CM_128_HMAC_SHA1_80 inline:BBBBBBBBBBBBBBBBBBBBBBBBBBBBBBBBBBBBBBBB\r\n\
            a=x-ssrc-range:2029-2128\r\n\
            m=video 0 RTP/SAVP 122\r\n";

        let parsed = parse_av_answer_media(sdp).expect("parsed A/V answer");
        let vid = parsed.video.expect("active video section");
        assert_eq!(vid.payload_type, 122);
        assert_eq!(vid.primary_mcu_ssrc, 1029);
        assert_eq!(vid.video_mcu_ssrcs, vec![1029, 2029]);
    }
}
