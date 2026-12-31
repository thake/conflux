use super::*;

/// Extracts `a=candidate:...` lines per `m=` section from a raw `str0m` SDP offer, grouped by
/// actual `sdpMLineIndex` (`0`, `1`, `2`, ...) with per-section `a=mid:` and `a=ice-ufrag:`
/// (`usernameFragment`), falling back to session-level ufrag and m-line 0 bundled candidates
/// when `str0m` only emits candidates in the primary BUNDLE section.
pub(super) fn extract_cms_candidates(
    sdp: &str,
    fallback_mids: &[Option<&str>],
) -> Vec<CmsIceCandidate> {
    let mut session_ufrag: Option<String> = None;
    let mut sections: Vec<(Option<String>, Option<String>, Vec<String>)> = Vec::new();
    for line in sdp.lines().map(str::trim) {
        if line.starts_with("m=") {
            sections.push((None, None, Vec::new()));
            continue;
        }
        if let Some((sec_mid, sec_ufrag, sec_cands)) = sections.last_mut() {
            if let Some(m) = line.strip_prefix("a=mid:")
                && !m.is_empty()
            {
                *sec_mid = Some(m.to_string());
            } else if let Some(u) = line.strip_prefix("a=ice-ufrag:")
                && !u.is_empty()
            {
                *sec_ufrag = Some(u.to_string());
            } else if let Some(cand) = line.strip_prefix("a=candidate:") {
                let formatted = format!("candidate:{cand}");
                if !sec_cands.contains(&formatted) {
                    sec_cands.push(formatted);
                }
            }
        } else if let Some(u) = line.strip_prefix("a=ice-ufrag:")
            && !u.is_empty()
        {
            session_ufrag = Some(u.to_string());
        }
    }

    let primary_cands: Vec<String> = sections
        .iter()
        .find(|(_, _, c)| !c.is_empty())
        .map(|(_, _, c)| c.clone())
        .unwrap_or_default();
    let fallback_ufrag = session_ufrag.or_else(|| sections.iter().find_map(|(_, u, _)| u.clone()));

    let mut out = Vec::new();
    for (idx, (sec_mid, sec_ufrag, sec_cands)) in sections.into_iter().enumerate() {
        let mid = sec_mid.or_else(|| {
            fallback_mids
                .get(idx)
                .and_then(|opt| opt.map(ToString::to_string))
        });
        let Some(mid) = mid else {
            continue;
        };
        let ufrag = sec_ufrag.or_else(|| fallback_ufrag.clone());
        let cands = if sec_cands.is_empty() {
            &primary_cands
        } else {
            &sec_cands
        };
        for cand in cands {
            out.push(CmsIceCandidate {
                candidate: cand.clone(),
                sdp_mid: Some(mid.clone()),
                sdp_mline_index: Some(idx as u16),
                username_fragment: ufrag.clone(),
            });
        }
    }
    out
}

pub(super) async fn send_stream_size_hint(client: &CmsClient, width: u32, height: u32) {
    if let Err(e) = client
        .send_stream_size_hint(&[CmsStreamSizeHint {
            purpose: CmsStreamPurpose::Main,
            width,
            height,
            no_go: Vec::new(),
        }])
        .await
    {
        warn!(error = %e, width, height, "CMS /api/call/streams/size_hint failed");
    }
}

/// Establishes a fresh Unified Plan WebRTC DTLS-SRTP peer against Cisco Meeting Server.
///
/// Used both on initial `start_webrtc_media()` and during transparent in-place media recovery
/// after network drops, ICE blackouts, server `session/move`, or long-outage JWT rejoins.
#[allow(clippy::too_many_arguments)]
pub(super) async fn establish_cms_webrtc_peer(
    client: &Arc<CmsClient>,
    keyframe_requested: &Arc<AtomicBool>,
    screen_keyframe_requested: &Arc<AtomicBool>,
    quality: &Arc<AdaptiveVideoQuality>,
    inbound_tx: &broadcast::Sender<WebRtcInboundSample>,
    sharing_active: bool,
    audio_muted: bool,
    video_muted: bool,
) -> CoreResult<CmsActivePeer> {
    let bind_addr = SocketAddr::new(IpAddr::V4(Ipv4Addr::UNSPECIFIED), 0);

    // Resolve CMS-provided TURN/STUN server endpoints so we gather both a public `srflx`
    // candidate AND a `typ relay` candidate (TURN-UDP with TURN-TLS/TCP fallback for corporate
    // firewalls and symmetric NATs).
    let mut stun_servers: Vec<SocketAddr> = Vec::new();
    let mut turn_servers: Vec<conflux_rtc::TurnServerConfig> = Vec::new();
    for ts in client.turn_servers().await {
        let clean_host = ts.address.trim().trim_matches(['[', ']']);
        info!(
            turn_addr = %clean_host,
            udp_port = ?ts.udp_port,
            tcp_port = ?ts.tcp_port,
            "CMS advertised TURN/STUN server"
        );
        if let Some(port) = ts.udp_port {
            if let Ok(Ok(addrs)) = tokio::time::timeout(
                std::time::Duration::from_secs(3),
                tokio::net::lookup_host((clean_host, port)),
            )
            .await
            {
                for a in addrs {
                    if !stun_servers.contains(&a) {
                        stun_servers.push(a);
                    }
                }
            }
            if !ts.username.is_empty() && !ts.password.is_empty() {
                turn_servers.push(conflux_rtc::TurnServerConfig {
                    transport: conflux_rtc::TurnTransport::Udp,
                    host: clean_host.to_string(),
                    port,
                    username: ts.username.clone(),
                    credential: ts.password.clone(),
                });
            }
        }
        if let Some(tcp_port) = ts.tcp_port
            && !ts.username.is_empty()
            && !ts.password.is_empty()
        {
            let transport = if ts.tls == Some(true) || tcp_port == 443 || tcp_port == 5349 {
                conflux_rtc::TurnTransport::Tls
            } else {
                conflux_rtc::TurnTransport::Tcp
            };
            turn_servers.push(conflux_rtc::TurnServerConfig {
                transport,
                host: clean_host.to_string(),
                port: tcp_port,
                username: ts.username.clone(),
                credential: ts.password.clone(),
            });
        }
        if let Some(tls_port) = ts.tls_port
            && !ts.username.is_empty()
            && !ts.password.is_empty()
        {
            turn_servers.push(conflux_rtc::TurnServerConfig {
                transport: conflux_rtc::TurnTransport::Tls,
                host: clean_host.to_string(),
                port: tls_port,
                username: ts.username.clone(),
                credential: ts.password.clone(),
            });
        }
    }
    // Rely exclusively on CMS-advertised STUN/TURN servers (no third-party STUN leaks on private networks).

    let screen_dir = if sharing_active {
        WebRtcDirection::SendOnly
    } else {
        WebRtcDirection::RecvOnly
    };
    let main_stream_id = uuid::Uuid::new_v4().to_string();
    let main_audio_track_id = uuid::Uuid::new_v4().to_string();
    let main_video_track_id = uuid::Uuid::new_v4().to_string();
    let (mut peer, offer_sdp) = WebRtcPeer::new_offerer_with_options(
        WebRtcSessionConfig {
            audio: true,
            screen_audio: false,
            video: true,
            screen_video: true,
            screen_video_direction: Some(screen_dir),
            direction: WebRtcDirection::SendRecv,
            bind_addr,
            audio_stream_id: Some(main_stream_id.clone()),
            audio_track_id: Some(main_audio_track_id),
            video_stream_id: Some(main_stream_id),
            video_track_id: Some(main_video_track_id),
            opus_vp8_only: false,
            video_codec_policy: WebRtcVideoCodecPolicy::PreferVp8,
            simulcast_rids: Vec::new(),
            verify_fingerprint: true,
            keyframe_flag: Some(Arc::clone(keyframe_requested)),
            screen_keyframe_flag: Some(Arc::clone(screen_keyframe_requested)),
            enable_bwe: true,
            extended_vp8_descriptor: false,
            quality: Some(Arc::clone(quality)),
            sfu_subscribed_mask: None,
            stun_servers,
            turn_servers,
            e2ee: None,
            data_channels: Vec::new(),
        },
        WebRtcOfferOptions {
            legacy_audio_codecs: true,
        },
    )
    .await
    .map_err(|e| CoreError::Media(format!("CMS WebRTC offerer failed: {e}")))?;

    let audio_mid = peer.audio_mid_str();
    let video_mid = peer.video_mid_str();
    let screen_mid = peer.screen_video_mid_str();

    // Match CMS Web Bridge 3 Chrome client: list Extended first when sharing, then Main.
    let mut offer_streams = Vec::new();
    if sharing_active && let Some(sm) = &screen_mid {
        offer_streams.push(CmsOfferStream {
            purpose: CmsStreamPurpose::Extended,
            audio_stream_identifier: None,
            video_stream_identifier: Some(sm.clone()),
        });
    }
    offer_streams.push(CmsOfferStream {
        purpose: CmsStreamPurpose::Main,
        audio_stream_identifier: audio_mid.clone(),
        video_stream_identifier: video_mid.clone(),
    });

    // Extract ICE candidates + per-m-line usernameFragment BEFORE stripping inline `a=candidate:` from offer SDP.
    let shared_cname = generate_cms_cname();
    let candidates = extract_cms_candidates(
        &offer_sdp,
        &[
            audio_mid.as_deref(),
            video_mid.as_deref(),
            screen_mid.as_deref(),
        ],
    );
    let offer_sdp = prepare_cms_sdp_offer(&offer_sdp, 2, &shared_cname);

    // Match Chrome SPA: initial pre-offer status sends `extendedAudioMuted: false`,
    // transitioning to `true` after SDP answer negotiation.
    let _ = client
        .set_media_status(audio_muted, video_muted, false)
        .await;
    let mut cms_rx = client.subscribe();
    info!(
        audio_mid = ?audio_mid,
        video_mid = ?video_mid,
        screen_mid = ?screen_mid,
        sharing_active,
        candidates = candidates.len(),
        "Sending Unified Plan SDP offer to Cisco Meeting Server"
    );
    client
        .send_offer(&offer_sdp, &candidates, &offer_streams)
        .await
        .map_err(map_cms_error)?;

    // Wait for `POST /api/call/description/answer` while buffering any early stream advertisement.
    let mut early_advertised = None;
    let answer_sdp = tokio::time::timeout(Duration::from_secs(12), async {
        loop {
            match cms_rx.recv().await {
                Ok(CmsEvent::RemoteSdpAnswer { sdp }) => return Ok(sdp),
                Ok(CmsEvent::StreamsAdvertised { streams }) => {
                    early_advertised = Some(streams);
                }
                Ok(CmsEvent::SessionEnded { reason }) => {
                    return Err(CoreError::Media(format!(
                        "CMS session ended before SDP answer: {}",
                        reason.unwrap_or_else(|| "unknown".into())
                    )));
                }
                Ok(_) => {}
                Err(broadcast::error::RecvError::Lagged(_)) => {}
                Err(broadcast::error::RecvError::Closed) => {
                    return Err(CoreError::Media(
                        "CMS signaling closed before SDP answer".into(),
                    ));
                }
            }
        }
    })
    .await
    .map_err(|_| CoreError::Media("Timed out waiting for CMS SDP Answer".into()))??;

    let normalized_answer = normalize_cms_sdp_answer(&answer_sdp);
    tracing::debug!(offer = %conflux_core::protocol::redact_sdp(&offer_sdp), "CMS local SDP offer");
    tracing::debug!(answer = %conflux_core::protocol::redact_sdp(&normalized_answer), "CMS normalized SDP answer");
    if let Err(e) = peer.apply_answer(&normalized_answer) {
        tracing::warn!(
            answer_len = normalized_answer.len(),
            answer_preview = %conflux_core::protocol::redact_sdp(&normalized_answer).chars().take(1500).collect::<String>(),
            "CMS WebRTC apply_answer failed"
        );
        return Err(CoreError::Media(format!(
            "CMS WebRTC apply_answer failed: {e}"
        )));
    }

    let mut handle = peer.start();
    let mut raw_in_rx = std::mem::replace(&mut handle.inbound_rx, mpsc::channel(1).1);

    // Reply immediately if CMS already advertised streams before/with the SDP answer.
    if let Some(streams) = early_advertised {
        let selection = build_default_stream_selection(&streams, true, true, true);
        if !selection.is_empty() {
            match client.send_stream_selection(&selection).await {
                Ok(()) => {
                    info!(
                        count = selection.len(),
                        "Sent CMS /api/call/streams/selection"
                    );
                    send_stream_size_hint(client, 1280, 720).await;
                }
                Err(e) => warn!(error = %e, "CMS /api/call/streams/selection failed"),
            }
        }
    }

    let inbound_tx_bg = inbound_tx.clone();
    let screen_mid_for_in = screen_mid.clone();
    let inbound_task = tokio::spawn(async move {
        while let Some(mut sample) = raw_in_rx.recv().await {
            if sample.kind != conflux_rtc::webrtc::WebRtcMediaKind::Audio {
                if screen_mid_for_in.as_deref() == Some(sample.mid.as_str()) {
                    sample.kind = conflux_rtc::webrtc::WebRtcMediaKind::ScreenVideo;
                    if sample.label.is_none() {
                        sample.label = Some("Presentation".to_string());
                    }
                } else if sample.label.is_none() {
                    sample.label = Some("Cisco Meeting Video".to_string());
                }
            }
            let _ = inbound_tx_bg.send(sample);
        }
    });

    keyframe_requested.store(true, Ordering::Relaxed);
    let _ = client
        .set_media_status(audio_muted, video_muted, true)
        .await;

    Ok(CmsActivePeer {
        handle,
        audio_mid,
        video_mid,
        screen_mid,
        shared_cname,
        offer_version: 2,
        inbound_task,
        ice_disconnected_since: None,
    })
}
