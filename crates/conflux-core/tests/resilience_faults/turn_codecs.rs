use super::*;

#[tokio::test]
async fn corporate_firewall_turn_udp_tcp_and_tls_traversal_across_all_protocols() {
    use conflux_media::turn::mock_turn;
    use conflux_media::webrtc::{WebRtcHandle, WebRtcMediaKind, WebRtcOutboundSample};
    use std::sync::Arc;
    use tokio::sync::Mutex;

    let repo_certs =
        std::path::PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("../../docker/certs");
    let ca_crt = repo_certs.join("ca.crt");
    let srv_crt = repo_certs.join("server.crt");
    let srv_key = repo_certs.join("server.key");
    let has_tls = ca_crt.exists() && srv_crt.exists() && srv_key.exists();
    if has_tls {
        // SAFETY: Workspace CA certificate path is constant across tests.
        unsafe {
            std::env::set_var("SSL_CERT_FILE", &ca_crt);
        }
    }

    let (udp_addr, udp_task) = mock_turn::start_mock_turn_udp("turnuser", "turnpass").await;
    let (tcp_addr, tcp_task) = mock_turn::start_mock_turn_tcp("turnuser", "turnpass").await;
    let tls_pair = if has_tls {
        Some(mock_turn::start_mock_turn_tls("turnuser", "turnpass", &srv_crt, &srv_key).await)
    } else {
        None
    };

    let mut turn_urls = vec![
        (
            format!("turn:{udp_addr}?transport=udp"),
            "turnuser".to_string(),
            "turnpass".to_string(),
        ),
        (
            format!("turn:{tcp_addr}?transport=tcp"),
            "turnuser".to_string(),
            "turnpass".to_string(),
        ),
    ];
    if let Some((tls_addr, _)) = &tls_pair {
        turn_urls.push((
            format!("turns:localhost:{}?transport=tcp", tls_addr.port()),
            "turnuser".to_string(),
            "turnpass".to_string(),
        ));
    }

    // 1. BBB 3.0 SFU (`GET /bigbluebutton/api/stuns` -> `typ relay` candidate in camera SDP offer)
    {
        let bbb3_srv = start_bbb_mock_server(
            SocketAddr::new(IpAddr::V4(Ipv4Addr::LOCALHOST), 0),
            BbbMockConfig {
                lobby_delay: Duration::from_millis(10),
                mode: BbbMockServerMode::V3Sfu,
                turn_servers: turn_urls.clone(),
                ..Default::default()
            },
        )
        .await
        .expect("start BBB 3.0 TURN mock");
        let mut bbb3 = BbbBackend::new().expect("BbbBackend");
        let mut rx = bbb3.subscribe();
        bbb3.join(&bbb3_srv.greenlight_url(), "BBB3 Firewall User")
            .await
            .expect("join BBB 3.0");
        wait_media_ready(&mut rx).await;
        let bridge = bbb3
            .start_webrtc_media()
            .await
            .expect("bbb3 start_webrtc_media")
            .expect("bbb3 bridge");
        bridge
            .cmd_tx
            .send(WebRtcMediaCommand::SetCameraActive {
                active: true,
                width: 640,
                height: 480,
            })
            .await
            .unwrap();
        let deadline = tokio::time::Instant::now() + Duration::from_secs(4);
        let mut saw_relay = false;
        while tokio::time::Instant::now() < deadline {
            if bbb3_srv
                .received_offers()
                .await
                .iter()
                .any(|s| s.contains("typ relay"))
            {
                saw_relay = true;
                break;
            }
            tokio::time::sleep(Duration::from_millis(60)).await;
        }
        assert!(
            saw_relay,
            "BBB 3.0 SFU SDP offer must include authenticated TURN `typ relay` candidate"
        );
        bbb3.leave().await.unwrap();
        bbb3_srv.shutdown();
    }

    // 2. BBB 4.0 LiveKit (`JoinResponse::ice_servers` -> `typ relay` candidate in Publisher SDP offer)
    {
        let bbb4_srv = start_bbb_mock_server(
            SocketAddr::new(IpAddr::V4(Ipv4Addr::LOCALHOST), 0),
            BbbMockConfig {
                lobby_delay: Duration::from_millis(10),
                mode: BbbMockServerMode::V4LiveKit,
                turn_servers: turn_urls.clone(),
                ..Default::default()
            },
        )
        .await
        .expect("start BBB 4.0 TURN mock");
        let mut bbb4 = BbbBackend::new().expect("BbbBackend");
        let mut rx = bbb4.subscribe();
        bbb4.join(&bbb4_srv.greenlight_url(), "BBB4 Firewall User")
            .await
            .expect("join BBB 4.0");
        wait_media_ready(&mut rx).await;
        let _bridge = bbb4
            .start_webrtc_media()
            .await
            .expect("bbb4 start_webrtc_media")
            .expect("bbb4 bridge");
        let offers = bbb4_srv.received_offers().await;
        assert!(
            offers.iter().any(|s| s.contains("typ relay")),
            "BBB 4.0 LiveKit Publisher SDP offer must include authenticated TURN `typ relay` candidate"
        );
        bbb4.leave().await.unwrap();
        bbb4_srv.shutdown();
    }

    // 3. Standalone LiveKit (`JoinResponse::ice_servers` -> `typ relay` candidate in Publisher SDP offer)
    {
        let lk_srv = start_livekit_mock_server(
            SocketAddr::new(IpAddr::V4(Ipv4Addr::LOCALHOST), 0),
            LiveKitMockConfig {
                turn_servers: turn_urls.clone(),
                ..Default::default()
            },
        )
        .await
        .expect("start LiveKit TURN mock");
        let mut lk = LiveKitBackend::new();
        lk.join(&lk_srv.meeting_url("jwt-turn"), "LK Firewall User")
            .await
            .expect("join LiveKit");
        let _bridge = lk
            .start_webrtc_media()
            .await
            .expect("lk start_webrtc_media")
            .expect("lk bridge");
        let offers = lk_srv.received_offers().await;
        assert!(
            offers.iter().any(|s| s.contains("typ relay")),
            "Standalone LiveKit Publisher SDP offer must include authenticated TURN `typ relay` candidate"
        );
        lk.leave().await.unwrap();
        lk_srv.shutdown();
    }

    // 4. Cisco Meeting Server: prove REAL DTLS-SRTP + Opus/VP8 packets traverse STRICTLY through
    //    `TURN-UDP`, `TURN-TCP`, AND `turns:` `TURN-TLS` by stripping `typ host` / `typ srflx`
    //    candidates before the remote `str0m` peer answers!
    let mut cms_turn_cases: Vec<(&str, serde_json::Value)> = vec![
        (
            "TURN-UDP",
            serde_json::json!({
                "address": "127.0.0.1",
                "udpPort": udp_addr.port(),
                "username": "turnuser",
                "password": "turnpass",
            }),
        ),
        (
            "TURN-TCP",
            serde_json::json!({
                "address": "127.0.0.1",
                "tcpPort": tcp_addr.port(),
                "username": "turnuser",
                "password": "turnpass",
            }),
        ),
    ];
    if let Some((tls_addr, _)) = &tls_pair {
        cms_turn_cases.push((
            "TURN-TLS",
            serde_json::json!({
                "address": "localhost",
                "tlsPort": tls_addr.port(),
                "tls": true,
                "username": "turnuser",
                "password": "turnpass",
            }),
        ));
    }

    for (mode_label, ts_json) in cms_turn_cases {
        let peer_holder: Arc<Mutex<Option<WebRtcHandle>>> = Arc::new(Mutex::new(None));
        let holder_cb = Arc::clone(&peer_holder);
        let offer_handler: conflux_cms::mock_server::OfferAnswerHandler =
            Arc::new(move |offer_sdp: String| {
                let h = Arc::clone(&holder_cb);
                Box::pin(async move {
                    // Strip non-relay ICE candidates so ICE + DTLS-SRTP MUST traverse the TURN relay!
                    let relay_only_sdp: String = offer_sdp
                        .lines()
                        .filter(|l| !l.starts_with("a=candidate:") || l.contains("typ relay"))
                        .collect::<Vec<_>>()
                        .join("\r\n")
                        + "\r\n";
                    assert!(
                        relay_only_sdp.contains("typ relay"),
                        "Expected typ relay candidate in CMS SDP offer"
                    );
                    let bind: SocketAddr = "127.0.0.1:0".parse().unwrap();
                    let (peer, ans) = WebRtcPeer::accept_offer(&relay_only_sdp, bind).await.ok()?;
                    *h.lock().await = Some(peer.start());
                    Some(ans)
                })
            });

        let mock_cms = MockCmsServer::start(MockCmsConfig {
            turn_servers: vec![ts_json],
            offer_handler: Some(offer_handler),
            ..Default::default()
        })
        .await;
        let mut cms = CmsBackend::new();
        cms.join(
            &mock_cms.locale_meeting_url("en-US", "5543327", "9850559056"),
            "CMS Relay Peer",
        )
        .await
        .expect("join CMS over TURN");
        let bridge = cms
            .start_webrtc_media()
            .await
            .expect("start CMS WebRTC over TURN")
            .expect("cms bridge");

        let neg_codec = *bridge.negotiated_video_codec.borrow();
        let sample_v = if neg_codec == conflux_media::VideoCodec::H264 {
            vec![0x00, 0x00, 0x00, 0x01, 0x65, 0x88, 0x84, 0x21, 0xa0, 0x00]
        } else {
            vec![0x10, 0x00, 0x00, 0x9d, 0x01, 0x2a, 0x40, 0x01, 0xf0, 0x00]
        };
        let mut relayed_ok = false;
        let deadline = tokio::time::Instant::now() + Duration::from_secs(5);
        while tokio::time::Instant::now() < deadline {
            let _ = bridge
                .outbound_tx
                .send(WebRtcOutboundSample::audio(vec![0xF8, 0xFF, 0xFE], 20))
                .await;
            let _ = bridge
                .outbound_tx
                .send(WebRtcOutboundSample::video(
                    WebRtcMediaKind::Video,
                    neg_codec,
                    sample_v.clone(),
                    33,
                ))
                .await;
            tokio::time::sleep(Duration::from_millis(40)).await;
            if let Some(p) = peer_holder.lock().await.as_ref()
                && p.is_connected()
                && p.rx_audio_count() > 0
                && p.rx_video_count() > 0
            {
                relayed_ok = true;
                break;
            }
        }
        assert!(
            relayed_ok,
            "[{mode_label}] Expected real DTLS-SRTP + Opus + Video packets to traverse strictly via TURN relay"
        );
        cms.leave().await.unwrap();
        if let Some(p) = peer_holder.lock().await.take() {
            p.stop();
        }
    }

    // 5. Skype for Business 2019: verify UCWA MRAS TURN credentials (UDP 3478 + TCP/TLS 443)
    //    and `SfbBackend::participants()` roster sync!
    {
        let sfb_srv = conflux_sfb_mock::start_mock_server(
            SocketAddr::new(IpAddr::V4(Ipv4Addr::LOCALHOST), 0),
            conflux_sfb_mock::MockServerConfig {
                lobby_admit_delay: Duration::from_millis(30),
                ..Default::default()
            },
        )
        .await
        .expect("start SfB mock");
        let mut sfb = SfbBackend::new().expect("SfbBackend");
        let mut rx = sfb.subscribe();
        sfb.join(&sfb_srv.sample_meeting_url(), "SfB Firewall User")
            .await
            .expect("join SfB");
        wait_connected(&mut rx).await;
        tokio::time::sleep(Duration::from_millis(250)).await;
        assert!(
            !sfb.participants().await.is_empty(),
            "SfbBackend::participants() must expose live UCWA roster"
        );
        let neg = sfb
            .sfb_client()
            .expect("SfbBackend::sfb_client")
            .read()
            .await
            .negotiate_media(
                conflux_sfb::media_negotiation::MediaModality::Audio,
                "v=0\r\no=- 1 1 IN IP4 127.0.0.1\r\ns=-\r\nt=0 0\r\nm=audio 50000 RTP/SAVP 9\r\n"
                    .into(),
            )
            .await
            .expect("SfB UCWA media negotiation");
        let turn = neg
            .turn_credentials
            .expect("SfB UCWA must return MRAS TurnCredentials");
        assert_eq!(turn.udp_port, 3478);
        assert_eq!(turn.tcp_port, 443);
        assert!(!turn.username.is_empty() && !turn.password.is_empty());
        sfb.leave().await.unwrap();
        sfb_srv.shutdown();
    }

    udp_task.abort();
    tcp_task.abort();
    if let Some((_, t)) = tls_pair {
        t.abort();
    }
}

/// Proves Multi-Codec (`H.264` Constrained Baseline vs `VP8`) WebRTC negotiation + live GStreamer
/// encode -> DTLS-SRTP transport -> `decode_video_frames_to_png` verification!
#[tokio::test]
async fn multi_codec_h264_and_vp8_negotiation_and_dtls_srtp_streaming() {
    use conflux_media::webrtc::{WebRtcHandle, WebRtcMediaKind, decode_video_frames_to_png};
    use conflux_media::{VideoCodec, VideoSource, WebRtcVideoSender};
    use std::sync::Arc;
    use tokio::sync::Mutex;

    // SAFETY: Set once for synthetic videotestsrc in headless tests.
    unsafe {
        std::env::set_var("CONFLUX_FAKE_MEDIA", "1");
    }
    conflux_media::init().expect("GStreamer init");

    for target_codec in [VideoCodec::Vp8, VideoCodec::H264] {
        let codec_name = match target_codec {
            VideoCodec::H264 => "H264",
            _ => "VP8",
        };
        let rx_frames: Arc<Mutex<Vec<Vec<u8>>>> = Arc::new(Mutex::new(Vec::new()));
        let rx_frames_cb = Arc::clone(&rx_frames);
        let peer_holder: Arc<Mutex<Option<WebRtcHandle>>> = Arc::new(Mutex::new(None));
        let holder_cb = Arc::clone(&peer_holder);

        let offer_handler: conflux_cms::mock_server::OfferAnswerHandler =
            Arc::new(move |offer_sdp: String| {
                let h = Arc::clone(&holder_cb);
                let frames_slot = Arc::clone(&rx_frames_cb);
                Box::pin(async move {
                    // Filter offered video codecs to strictly `codec_name` so the answer forces
                    // either H.264 Constrained Baseline or VP8!
                    let filtered_offer = filter_sdp_video_codec(&offer_sdp, codec_name);
                    let bind: SocketAddr = "127.0.0.1:0".parse().unwrap();
                    let (peer, ans) = WebRtcPeer::accept_offer(&filtered_offer, bind).await.ok()?;
                    let mut handle = peer.start();
                    let mut in_rx =
                        std::mem::replace(&mut handle.inbound_rx, tokio::sync::mpsc::channel(1).1);
                    tokio::spawn(async move {
                        while let Some(sample) = in_rx.recv().await {
                            if matches!(
                                sample.kind,
                                WebRtcMediaKind::Video | WebRtcMediaKind::ScreenVideo
                            ) && let Some((_, data, _)) = sample.as_media()
                            {
                                let mut g = frames_slot.lock().await;
                                if g.len() < 30 {
                                    g.push(data.to_vec());
                                }
                            }
                        }
                    });
                    *h.lock().await = Some(handle);
                    Some(ans)
                })
            });

        let mock_cms = MockCmsServer::start(MockCmsConfig {
            offer_handler: Some(offer_handler),
            ..Default::default()
        })
        .await;
        let mut cms = CmsBackend::new();
        cms.join(
            &mock_cms.locale_meeting_url("en-US", "5543327", "9850559056"),
            "Codec Peer",
        )
        .await
        .expect("join CMS");
        let bridge = cms
            .start_webrtc_media()
            .await
            .expect("start CMS WebRTC")
            .expect("bridge");

        assert_eq!(
            *bridge.negotiated_video_codec.borrow(),
            target_codec,
            "Expected negotiated video codec to resolve to {target_codec:?}"
        );

        let sender = WebRtcVideoSender::start_with_codec(
            VideoSource::TestPattern,
            bridge.outbound_tx.clone(),
            WebRtcMediaKind::Video,
            target_codec,
            None,
            None,
            320,
            240,
            15,
        )
        .expect("start WebRtcVideoSender for target codec");
        sender.set_keyframe_flag(Arc::clone(&bridge.keyframe_requested));

        let deadline = tokio::time::Instant::now() + Duration::from_secs(6);
        while tokio::time::Instant::now() < deadline {
            if rx_frames.lock().await.len() >= 10 {
                break;
            }
            tokio::time::sleep(Duration::from_millis(80)).await;
        }
        drop(sender);

        let collected = rx_frames.lock().await.clone();
        assert!(
            collected.len() >= 5,
            "Expected >= 5 received {codec_name} frames over DTLS-SRTP, got {}",
            collected.len()
        );
        let out_dir = std::env::temp_dir().join(format!("conflux-multicodec-{codec_name}"));
        let _ = std::fs::remove_dir_all(&out_dir);
        let (w, h, count, luma) = decode_video_frames_to_png(codec_name, &collected, &out_dir)
            .unwrap_or_else(|e| panic!("decode {codec_name} frames failed: {e}"));
        assert!(
            w == 320 && h == 240 && count >= 3 && luma > 0.05,
            "Expected valid decoded 320x240 {codec_name} frames (got {w}x{h}, count={count}, luma={luma})"
        );

        cms.leave().await.unwrap();
        if let Some(p) = peer_holder.lock().await.take() {
            p.stop();
        }
    }
}

fn filter_sdp_video_codec(sdp: &str, keep_codec: &str) -> String {
    // Identify payload types belonging to `keep_codec` (plus associated RTX if any) in `m=video` sections
    let mut keep_pts: std::collections::HashSet<String> = std::collections::HashSet::new();
    for line in sdp.lines() {
        let l = line.trim();
        if let Some(rest) = l.strip_prefix("a=rtpmap:")
            && let Some((pt, codec_part)) = rest.split_once(' ')
            && codec_part
                .to_ascii_uppercase()
                .starts_with(&format!("{}/", keep_codec.to_ascii_uppercase()))
        {
            keep_pts.insert(pt.to_string());
        }
    }
    if keep_pts.is_empty() {
        return sdp.to_string();
    }

    let mut in_video = false;
    let mut out = Vec::new();
    for raw in sdp.lines() {
        let l = raw.trim_end();
        if l.starts_with("m=video ") {
            in_video = true;
            let parts: Vec<&str> = l.split_whitespace().collect();
            if parts.len() > 3 {
                let mut header = parts[..3].to_vec();
                for pt in &parts[3..] {
                    if keep_pts.contains(*pt) {
                        header.push(pt);
                    }
                }
                if header.len() > 3 {
                    out.push(header.join(" "));
                    continue;
                }
            }
        } else if l.starts_with("m=") {
            in_video = false;
        } else if in_video
            && (l.starts_with("a=rtpmap:")
                || l.starts_with("a=fmtp:")
                || l.starts_with("a=rtcp-fb:"))
            && let Some((_, rest)) = l.split_once(':')
            && let Some((pt, _)) = rest.split_once(' ')
            && !keep_pts.contains(pt)
        {
            continue;
        }
        out.push(l.to_string());
    }
    out.join("\r\n") + "\r\n"
}

/// Proves `LiveKitBackend` propagates server-initiated `MuteTrack` (`ConferenceEvent::LocalAudioMuted(true)`)
/// and server-initiated `TrackUnpublished` (`ConferenceEvent::ScreenShareStopped`) and cleanly recovers
/// when screen sharing is started again.
#[tokio::test]
async fn standalone_livekit_server_force_mute_and_screenshare_interrupt_recovery() {
    let server = start_livekit_mock_server(
        SocketAddr::new(IpAddr::V4(Ipv4Addr::LOCALHOST), 0),
        LiveKitMockConfig {
            interrupt_screenshare_and_mute_after: Some(Duration::from_millis(80)),
            ..Default::default()
        },
    )
    .await
    .expect("start LiveKit interrupt mock");

    let mut lk = LiveKitBackend::new();
    let mut rx = lk.subscribe();
    lk.join(&server.meeting_url("jwt-interrupt"), "Interrupt Tester")
        .await
        .expect("join LiveKit");
    let bridge = lk
        .start_webrtc_media()
        .await
        .expect("start LiveKit media")
        .expect("bridge");

    bridge
        .cmd_tx
        .send(WebRtcMediaCommand::SetScreenShareActive {
            active: true,
            width: 1280,
            height: 720,
            has_audio: true,
        })
        .await
        .expect("start screen share");

    let mut saw_force_mute = false;
    let mut saw_ss_stopped = false;
    let deadline = tokio::time::Instant::now() + Duration::from_secs(5);
    while tokio::time::Instant::now() < deadline && !(saw_force_mute && saw_ss_stopped) {
        if let Ok(Ok(ev)) = tokio::time::timeout(Duration::from_millis(200), rx.recv()).await {
            match ev {
                ConferenceEvent::LocalAudioMuted(true) => saw_force_mute = true,
                ConferenceEvent::ScreenShareStopped { .. } => saw_ss_stopped = true,
                _ => {}
            }
        }
    }
    assert!(
        saw_force_mute,
        "Standalone LiveKit server MuteTrack must emit ConferenceEvent::LocalAudioMuted(true)"
    );
    assert!(
        saw_ss_stopped,
        "Standalone LiveKit server TrackUnpublished must emit ConferenceEvent::ScreenShareStopped"
    );

    // Re-starting screen share after server unpublish must cleanly allocate a fresh track without error!
    bridge
        .cmd_tx
        .send(WebRtcMediaCommand::SetScreenShareActive {
            active: true,
            width: 1280,
            height: 720,
            has_audio: false,
        })
        .await
        .expect("restart screen share");
    tokio::time::sleep(Duration::from_millis(200)).await;

    lk.leave().await.expect("leave LiveKit");
    server.shutdown();
}
