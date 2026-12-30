use super::*;

#[test]
fn headless_gtk4_ui_e2e_test_drive_against_mock_server() {
    let Some(headless) = common::HeadlessDisplay::start() else {
        eprintln!(
            "Skipping headless UI E2E test: neither xvfb-run nor gnome-shell --headless is available"
        );
        return;
    };

    let rt = tokio::runtime::Runtime::new().expect("tokio runtime");
    let server = rt
        .block_on(start_mock_server(
            SocketAddr::new(IpAddr::V4(Ipv4Addr::LOCALHOST), 0),
            MockServerConfig {
                lobby_admit_delay: Duration::from_millis(200),
                server_fqdn: "mock-sfb2019.local".into(),
                ..Default::default()
            },
        ))
        .expect("start mock SfB server");
    let meeting_url = server.sample_meeting_url();

    let bin = env!("CARGO_BIN_EXE_conflux");
    let output = headless
        .command(bin, &["--self-test", &meeting_url])
        .env("CONFLUX_FAKE_MEDIA", "1")
        .output()
        .expect("failed to launch conflux --self-test");

    server.shutdown();

    if !output.status.success() {
        panic!(
            "headless GTK4 UI E2E failed with {}\n--- stdout ---\n{}\n--- stderr ---\n{}",
            output.status,
            String::from_utf8_lossy(&output.stdout),
            String::from_utf8_lossy(&output.stderr),
        );
    }
}

/// Tier 1 headless bidirectional audio + multi-stream video E2E test:
/// Uses `CONFLUX_FAKE_MEDIA=1` (synthetic GStreamer `videotestsrc` camera, `audiotestsrc` 440Hz mic,
/// and silent `fakesink` speaker) and pairs the real headless GTK4 `conflux` UI with a real
/// headless multi-stream peer in the same `conflux-sfb-mock` room:
///   - Pre-Join simulated camera + MediaPipe AI Soft Blur renders live frames
///   - Full ICE/STUN + SDES-SRTP negotiation between GTK4 UI and headless peer
///   - Bidirectional G.722 SRTP audio (both sides decrypt frames, local VAD + Mute/Unmute verified)
///   - Outbound H.264/X-H264UC SRTP video from UI's simulated camera decrypted by peer
///   - TWO concurrent remote H.264/X-H264UC video streams (SSRC 4828 & 4928) multiplexed over
///     one video ICE bridge, demuxed by `MultiStreamVideoReceiver`, and rendered as 2 live gallery tiles.
#[test]
fn headless_gtk4_ui_multi_stream_audio_video_e2e() {
    let Some(headless) = common::HeadlessDisplay::start() else {
        eprintln!(
            "Skipping headless multi-stream media E2E test: neither xvfb-run nor gnome-shell --headless is available"
        );
        return;
    };

    conflux_media::init().expect("GStreamer init");

    let rt = tokio::runtime::Runtime::new().expect("tokio runtime");
    let server = rt
        .block_on(start_mock_server(
            SocketAddr::new(IpAddr::V4(Ipv4Addr::LOCALHOST), 0),
            MockServerConfig {
                lobby_admit_delay: Duration::from_millis(150),
                server_fqdn: "127.0.0.1".into(),
                ..Default::default()
            },
        ))
        .expect("start mock SfB server");
    let meeting_url = server.sample_meeting_url();

    let stop_peer = Arc::new(Notify::new());
    let stop_peer_task = Arc::clone(&stop_peer);
    let peer_url = meeting_url.clone();

    let peer_handle = rt.spawn(async move {
        let client = Arc::new(Mutex::new(
            MeetingClient::new().expect("peer MeetingClient"),
        ));
        let mut events = client.lock().await.subscribe();
        client
            .lock()
            .await
            .join(&peer_url, "Remote Multi-Stream Peer")
            .await
            .expect("peer join");

        // Wait for Connected
        let connected = tokio::time::timeout(Duration::from_secs(6), async {
            while let Ok(ev) = events.recv().await {
                if matches!(ev, MeetingEvent::StateChanged(MeetingState::Connected)) {
                    return true;
                }
            }
            false
        })
        .await
        .unwrap_or(false);
        assert!(connected, "peer failed to reach Connected state");
        tokio::time::sleep(Duration::from_millis(50)).await;

        let local_audio_key = SrtpKeyMaterial::generate();
        let local_video_key = SrtpKeyMaterial::generate();
        let mut nice = start_av_negotiation(
            &client,
            None,
            &local_audio_key.to_sdp_inline_base64(),
            Some(&local_video_key.to_sdp_inline_base64()),
            true,
            false,
            false,
        )
        .await
        .expect("peer start_av_negotiation");

        // Wait for the GTK4 UI's SDP offer brokered back as AudioVideoNegotiated
        let sdp_answer = tokio::time::timeout(Duration::from_secs(30), async {
            while let Ok(ev) = events.recv().await {
                if let MeetingEvent::AudioVideoNegotiated { sdp_answer } = ev {
                    return Some(sdp_answer);
                }
            }
            None
        })
        .await
        .ok()
        .flatten()
        .expect("peer did not receive AudioVideoNegotiated SDP from GTK4 UI");

        let bridges = activate_av_bridges(
            &mut nice,
            &sdp_answer,
            local_video_key.raw,
            54320,
            Arc::new(Mutex::new(HashMap::new())),
            Arc::new(Mutex::new(HashMap::new())),
        )
        .await
        .expect("peer activate_av_bridges");

        let audio_bridge = bridges.audio.expect("peer audio bridge");
        let video_bridge = bridges.video.expect("peer video bridge");

        let audio_cfg = SrtpEndpointConfig {
            local_bind_port: audio_bridge.local_rx_port,
            remote_host: "127.0.0.1".into(),
            remote_port: audio_bridge.remote_tx_port,
            local_key: local_audio_key.raw,
            remote_key: audio_bridge.remote_key,
        };
        let peer_audio =
            SrtpAudioTransport::new(&audio_cfg, true).expect("peer SrtpAudioTransport");
        peer_audio.start().expect("peer audio start");

        let video_cfg = SrtpEndpointConfig {
            local_bind_port: video_bridge.local_rx_port,
            remote_host: "127.0.0.1".into(),
            remote_port: video_bridge.remote_tx_port,
            local_key: local_video_key.raw,
            remote_key: video_bridge.remote_key,
        };
        let pt = video_bridge.payload_type as u32;
        let peer_video_rx =
            SrtpVideoReceiver::new(&video_cfg, pt as i32, true).expect("peer SrtpVideoReceiver");
        peer_video_rx.start().expect("peer video rx start");

        // Stream TWO distinct remote participants (SSRC 4828 & 4928) over the multiplexed video bridge!
        let peer_video_tx_1 =
            SrtpVideoSender::new_test_pattern_with_ssrc(&video_cfg, pt, "smpte", 4828)
                .expect("peer video tx stream 1");
        let peer_video_tx_2 =
            SrtpVideoSender::new_test_pattern_with_ssrc(&video_cfg, pt, "ball", 4928)
                .expect("peer video tx stream 2");
        peer_video_tx_1.start().expect("peer video tx 1 start");
        peer_video_tx_2.start().expect("peer video tx 2 start");

        // Keep streaming until the GTK4 UI finishes its assertions and exits
        let _ = tokio::time::timeout(Duration::from_secs(35), stop_peer_task.notified()).await;

        let rx_audio_frames = peer_audio.rx_decoded_frames();
        let rx_video_frames = peer_video_rx.rx_decoded_frames();

        peer_video_tx_1.stop();
        peer_video_tx_2.stop();
        peer_video_rx.stop();
        peer_audio.stop();
        if let Some(vsr) = bridges.vsr_task {
            vsr.abort();
        }
        let _ = client.lock().await.leave().await;

        (rx_audio_frames, rx_video_frames)
    });

    // Launch the real GTK4 UI headlessly with CONFLUX_FAKE_MEDIA=1
    let bin = env!("CARGO_BIN_EXE_conflux");
    let output = headless
        .command(bin, &["--media-e2e-test", &meeting_url])
        .env("CONFLUX_FAKE_MEDIA", "1")
        .output()
        .expect("failed to launch conflux --media-e2e-test");

    stop_peer.notify_one();
    let peer_res = rt.block_on(peer_handle);
    server.shutdown();

    if !output.status.success() {
        panic!(
            "headless GTK4 multi-stream media E2E failed with {}\n--- stdout ---\n{}\n--- stderr ---\n{}",
            output.status,
            String::from_utf8_lossy(&output.stdout),
            String::from_utf8_lossy(&output.stderr),
        );
    }

    let (peer_rx_audio, peer_rx_video) = peer_res.expect("peer task panicked");
    assert!(
        peer_rx_audio > 0,
        "Peer should receive & decrypt outbound G.722 SRTP audio from GTK4 UI (got {peer_rx_audio})"
    );
    assert!(
        peer_rx_video >= 1,
        "Peer should receive & decrypt outbound H.264/X-H264UC SRTP video from GTK4 UI (got {peer_rx_video})"
    );
}

fn make_synthetic_screen_frame(width: u16, height: u16) -> RdpFrame {
    let mut rgba = vec![0u8; width as usize * height as usize * 4];
    for y in 0..height as usize {
        for x in 0..width as usize {
            let idx = (y * width as usize + x) * 4;
            let bar = (x * 6) / width as usize;
            let (r, g, b) = match bar {
                0 => (240, 240, 240),
                1 => (230, 210, 40),
                2 => (40, 210, 220),
                3 => (45, 200, 70),
                4 => (210, 60, 200),
                _ => (220, 50, 50),
            };
            rgba[idx] = r;
            rgba[idx + 1] = g;
            rgba[idx + 2] = b;
            rgba[idx + 3] = 255;
        }
    }
    RdpFrame {
        width: width as u32,
        height: height as u32,
        rgba,
    }
}

/// High-scale headless E2E test:
/// - **9 concurrent remote H.264/X-H264UC video streams** (SSRC 4828..5628) multiplexed over
///   a single video ICE bridge, demuxed by `MultiStreamVideoReceiver`, and rendered as 9 live
///   GTK4 gallery tiles
/// - **Real encrypted RDP screen sharing** (`IronRDP` sharer → SDES-SRTP `x-data` over RFC 4571
///   ICE-TCP → `IronRDP` viewer inside GTK4 UI → live `rdp_active` stage + Side-by-Side & Focus layouts)
/// - **Bidirectional G.722 SRTP audio** + local VAD + Mute/Unmute + outbound simulated webcam H.264 video.
#[test]
fn headless_gtk4_ui_nine_streams_and_screenshare_e2e() {
    let Some(headless) = common::HeadlessDisplay::start() else {
        eprintln!(
            "Skipping 9-stream + screenshare E2E test: neither xvfb-run nor gnome-shell --headless is available"
        );
        return;
    };

    conflux_media::init().expect("GStreamer init");

    let rt = tokio::runtime::Runtime::new().expect("tokio runtime");

    // 1. Bind a local TCP-PASS listener for encrypted RDP-over-ICE-TCP screen sharing
    let rdp_listener = rt
        .block_on(TcpListener::bind("127.0.0.1:0"))
        .expect("bind TCP-PASS RDP listener");
    let rdp_port = rdp_listener.local_addr().unwrap().port();
    let rdp_server_key = SrtpKeyMaterial::generate();
    let rdp_ufrag = "asrv";
    let rdp_pwd = "mockappsharingicepassword24";
    let rdp_answer_sdp = format!(
        "v=0\r\n\
         o=- 77777 1 IN IP4 127.0.0.1\r\n\
         s=mock-asmcu\r\n\
         c=IN IP4 127.0.0.1\r\n\
         t=0 0\r\n\
         m=applicationsharing {rdp_port} TCP/RTP/SAVP 127\r\n\
         c=IN IP4 127.0.0.1\r\n\
         a=setup:passive\r\n\
         a=connection:new\r\n\
         a=ice-ufrag:{rdp_ufrag}\r\n\
         a=ice-pwd:{rdp_pwd}\r\n\
         a=candidate:1 1 TCP-PASS 10000 127.0.0.1 {rdp_port} typ relay raddr 127.0.0.1 rport {rdp_port}\r\n\
         a=crypto:1 AES_CM_128_HMAC_SHA1_80 inline:{}|2^31|1:1\r\n\
         a=rtpmap:127 x-data/90000\r\n\
         a=sendonly\r\n",
        rdp_server_key.to_sdp_inline_base64()
    );
    let rdp_answer_href = format!(
        "data:application/sdp;charset=utf-8,{}",
        rdp_answer_sdp
            .replace('%', "%25")
            .replace("\r\n", "%0D%0A")
            .replace('+', "%2B")
    );

    let server = Arc::new(
        rt.block_on(start_mock_server(
            SocketAddr::new(IpAddr::V4(Ipv4Addr::LOCALHOST), 0),
            MockServerConfig {
                lobby_admit_delay: Duration::from_millis(150),
                server_fqdn: "127.0.0.1".into(),
                appsharing_answer_href: Some(rdp_answer_href),
                ..Default::default()
            },
        ))
        .expect("start mock SfB server"),
    );
    let meeting_url = server.sample_meeting_url();

    let stop_all = Arc::new(Notify::new());

    // 2. Spawn the encrypted RDP Screen Sharer task (accepts the GTK4 UI's ICE-TCP x-data connection)
    let server_for_rdp = Arc::clone(&server);
    let stop_rdp = Arc::clone(&stop_all);
    let rdp_handle = rt.spawn(async move {
        let offer_sdp = server_for_rdp
            .wait_appsharing_offer_sdp(Duration::from_secs(30))
            .await
            .expect("did not receive applicationSharing SDP offer from GTK4 UI");
        let parsed = parse_sdp_answer(&offer_sdp).expect("parse client appsharing SDP offer");
        let client_rdp_key = parsed
            .remote_srtp_key
            .expect("client appsharing SDP missing SRTP key");

        let mut tr = accept_appsharing_xdata(
            rdp_listener,
            rdp_pwd.to_string(),
            rdp_server_key,
            client_rdp_key,
            1,
        )
        .await
        .expect("accept ICE-TCP x-data connection");

        let (frame_tx, frame_rx) = tokio::sync::mpsc::channel::<RdpFrame>(4);
        let sharer = spawn_rdp_sharer(tr.tx.clone(), tr.take_rx(), frame_rx, 640, 360);

        // Push periodic synthetic 640x360 SMPTE frames until the test completes
        let frame = make_synthetic_screen_frame(640, 360);
        let feeder = tokio::spawn(async move {
            for _ in 0..60 {
                if frame_tx.send(frame.clone()).await.is_err() {
                    break;
                }
                tokio::time::sleep(Duration::from_millis(250)).await;
            }
        });

        let _ = tokio::time::timeout(Duration::from_secs(40), stop_rdp.notified()).await;
        feeder.abort();
        sharer.abort();
    });

    // 3. Spawn the 9-stream remote video + audio peer task
    let rtcp_phase_file = std::env::temp_dir().join(format!(
        "conflux-rtcp-phase-{}-{}.flag",
        std::process::id(),
        std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .unwrap_or_default()
            .as_nanos()
    ));
    let _ = std::fs::remove_file(&rtcp_phase_file);
    let rtcp_phase_file_ui = rtcp_phase_file.clone();
    let stop_peer = Arc::clone(&stop_all);
    let peer_url = meeting_url.clone();
    let peer_handle = rt.spawn(async move {
        let client = Arc::new(Mutex::new(
            MeetingClient::new().expect("peer MeetingClient"),
        ));
        let mut events = client.lock().await.subscribe();
        client
            .lock()
            .await
            .join(&peer_url, "9-Stream Gallery MCU Peer")
            .await
            .expect("peer join");

        let connected = tokio::time::timeout(Duration::from_secs(6), async {
            while let Ok(ev) = events.recv().await {
                if matches!(ev, MeetingEvent::StateChanged(MeetingState::Connected)) {
                    return true;
                }
            }
            false
        })
        .await
        .unwrap_or(false);
        assert!(connected, "9-stream peer failed to reach Connected state");
        tokio::time::sleep(Duration::from_millis(50)).await;

        let local_audio_key = SrtpKeyMaterial::generate();
        let local_video_key = SrtpKeyMaterial::generate();
        let mut nice = start_av_negotiation(
            &client,
            None,
            &local_audio_key.to_sdp_inline_base64(),
            Some(&local_video_key.to_sdp_inline_base64()),
            true,
            false,
            false,
        )
        .await
        .expect("9-stream peer start_av_negotiation");

        let sdp_answer = tokio::time::timeout(Duration::from_secs(30), async {
            while let Ok(ev) = events.recv().await {
                if let MeetingEvent::AudioVideoNegotiated { sdp_answer } = ev {
                    return Some(sdp_answer);
                }
            }
            None
        })
        .await
        .ok()
        .flatten()
        .expect("9-stream peer did not receive AudioVideoNegotiated SDP from GTK4 UI");

        let bridges = activate_av_bridges(
            &mut nice,
            &sdp_answer,
            local_video_key.raw,
            54360,
            Arc::new(Mutex::new(HashMap::new())),
            Arc::new(Mutex::new(HashMap::new())),
        )
        .await
        .expect("9-stream peer activate_av_bridges");

        let audio_bridge = bridges.audio.expect("peer audio bridge");
        let video_bridge = bridges.video.expect("peer video bridge");

        let audio_cfg = SrtpEndpointConfig {
            local_bind_port: audio_bridge.local_rx_port,
            remote_host: "127.0.0.1".into(),
            remote_port: audio_bridge.remote_tx_port,
            local_key: local_audio_key.raw,
            remote_key: audio_bridge.remote_key,
        };
        let peer_audio =
            SrtpAudioTransport::new(&audio_cfg, true).expect("peer SrtpAudioTransport");
        peer_audio.start().expect("peer audio start");

        let video_cfg = SrtpEndpointConfig {
            local_bind_port: video_bridge.local_rx_port,
            remote_host: "127.0.0.1".into(),
            remote_port: video_bridge.remote_tx_port,
            local_key: local_video_key.raw,
            remote_key: video_bridge.remote_key,
        };
        let pt = video_bridge.payload_type as u32;
        let peer_video_rx =
            SrtpVideoReceiver::new(&video_cfg, pt as i32, true).expect("peer SrtpVideoReceiver");
        peer_video_rx.start().expect("peer video rx start");

        // Multiplex 9 concurrent remote video streams (SSRC 4828..5628) over the single video ICE bridge!
        let patterns = [
            "smpte",
            "ball",
            "snow",
            "checkers-8",
            "circular",
            "pinwheel",
            "spokes",
            "gamut",
            "smpte100",
        ];
        let mut senders = Vec::with_capacity(9);
        for (idx, pattern) in patterns.iter().enumerate() {
            let ssrc = 4828u32 + (idx as u32) * 100;
            let tx = SrtpVideoSender::new_test_pattern_with_ssrc(&video_cfg, pt, pattern, ssrc)
                .unwrap_or_else(|e| panic!("peer video tx stream #{idx} (ssrc={ssrc}): {e}"));
            tx.start()
                .unwrap_or_else(|e| panic!("peer video tx start #{idx}: {e}"));
            senders.push(tx);
        }

        // Phase-synchronized encrypted SDES-SRTCP feeder for a full-round quality adaptation test:
        //  Phase A (loss): sends 25% loss Receiver Reports so GTK4 UI drops x264enc bitrate.
        //  Phase B (recovery): once GTK4 UI signals `rtcp_phase_file` after adapting down &
        //  streaming degraded frames, snapshots `peer_video_rx` decoded frames and switches to
        //  clean 0%-loss Receiver Reports so GTK4 UI recovers x264enc back to High quality!
        let rx_after_degraded = Arc::new(std::sync::atomic::AtomicU64::new(0));
        let rx_degraded_slot = Arc::clone(&rx_after_degraded);
        let peer_video_rx = Arc::new(peer_video_rx);
        let peer_video_rx_monitor = Arc::clone(&peer_video_rx);
        let phase_file_peer = rtcp_phase_file.clone();
        let rtcp_feeder = bridges.rtcp_tx.clone().map(|rtx| {
            tokio::spawn(async move {
                let rr_loss = build_rtcp_receiver_report(9001, 1001, 64, 50, 1400);
                let rr_clean = build_rtcp_receiver_report(9001, 1001, 0, 50, 100);
                let mut recovering = false;
                for _ in 0..160 {
                    tokio::time::sleep(Duration::from_millis(200)).await;
                    if !recovering && phase_file_peer.exists() {
                        rx_degraded_slot.store(
                            peer_video_rx_monitor.rx_decoded_frames(),
                            std::sync::atomic::Ordering::Relaxed,
                        );
                        recovering = true;
                    }
                    let pkt = if recovering { &rr_clean } else { &rr_loss };
                    if rtx.send(pkt.clone()).await.is_err() {
                        break;
                    }
                }
            })
        });

        let _ = tokio::time::timeout(Duration::from_secs(45), stop_peer.notified()).await;
        if let Some(rf) = rtcp_feeder {
            rf.abort();
        }

        let rx_audio_frames = peer_audio.rx_decoded_frames();
        let rx_degraded_frames = rx_after_degraded.load(std::sync::atomic::Ordering::Relaxed);
        let rx_video_frames = peer_video_rx.rx_decoded_frames();

        for tx in senders {
            tx.stop();
        }
        peer_video_rx.stop();
        peer_audio.stop();
        if let Some(vsr) = bridges.vsr_task {
            vsr.abort();
        }
        let _ = client.lock().await.leave().await;

        (rx_audio_frames, rx_degraded_frames, rx_video_frames)
    });

    // 4. Launch the real headless GTK4 UI expecting 9 remote gallery streams + live RDP screen share
    let bin = env!("CARGO_BIN_EXE_conflux");
    let output = headless
        .command(bin, &["--media-e2e-test", &meeting_url])
        .env("CONFLUX_FAKE_MEDIA", "1")
        .env("CONFLUX_EXPECT_REMOTE_STREAMS", "9")
        .env("CONFLUX_EXPECT_SCREENSHARE", "1")
        .env(
            "CONFLUX_RTCP_PHASE_FILE",
            rtcp_phase_file_ui.to_string_lossy().as_ref(),
        )
        .output()
        .expect("failed to launch conflux --media-e2e-test (9 streams + screenshare)");

    let _ = std::fs::remove_file(&rtcp_phase_file_ui);
    stop_all.notify_waiters();
    rdp_handle.abort();
    let peer_res = rt.block_on(peer_handle);
    if let Ok(srv) = Arc::try_unwrap(server) {
        srv.shutdown();
    }

    if !output.status.success() {
        panic!(
            "headless 9-stream + screenshare E2E failed with {}\n--- stdout ---\n{}\n--- stderr ---\n{}",
            output.status,
            String::from_utf8_lossy(&output.stdout),
            String::from_utf8_lossy(&output.stderr),
        );
    }

    let (peer_rx_audio, peer_rx_degraded, peer_rx_video) =
        peer_res.expect("9-stream peer task panicked");
    assert!(
        peer_rx_audio > 0,
        "Peer should receive & decrypt outbound G.722 SRTP audio from GTK4 UI (got {peer_rx_audio})"
    );
    assert!(
        peer_rx_degraded >= 2,
        "Peer should decode >= 2 H.264 frames from GTK4 UI during degraded quality phase (got {peer_rx_degraded})"
    );
    assert!(
        peer_rx_video >= peer_rx_degraded + 2,
        "Peer should decode >= 2 fresh H.264 frames from GTK4 UI after quality recovers to High (degraded={peer_rx_degraded}, final={peer_rx_video})"
    );
}

/// Live headless GTK4 Desktop UI E2E test against a REAL Skype for Business Server 2019/SE
/// deployment (`CONFLUX_LIVE_SFB_URL`, with `SSL_CERT_FILE`, `HTTPS_PROXY`, and
/// `CONFLUX_SFB_LOCAL_IP` set as needed for local lab routing).
///
/// Pairs the real compiled GTK4 `conflux` binary (`--media-e2e-test`, `CONFLUX_FAKE_MEDIA=1`)
/// with a real headless Conflux peer in the same live SfB meeting so both negotiate ICE +
/// SDES-SRTP through the real `RTCAVMCU` and verify bidirectional G.722 audio, H.264/X-H264UC
/// video gallery rendering, camera/mic/layout controls, and clean leave.
#[test]
#[ignore = "Requires live SfB Server 2019/SE instance (CONFLUX_LIVE_SFB_URL)"]
fn headless_gtk4_ui_live_sfb_e2e() {
    let Some(headless) = common::HeadlessDisplay::start() else {
        panic!("Headless display (xvfb-run or gnome-shell --headless) required");
    };
    let meeting_url =
        std::env::var("CONFLUX_LIVE_SFB_URL").expect("set CONFLUX_LIVE_SFB_URL for live UI E2E");
    conflux_media::init().expect("GStreamer init");

    let rt = tokio::runtime::Runtime::new().expect("tokio runtime");
    let stop_peer = Arc::new(Notify::new());
    let stop_peer_task = Arc::clone(&stop_peer);
    let ready_peer = Arc::new(Notify::new());
    let ready_peer_task = Arc::clone(&ready_peer);
    let peer_url = meeting_url.clone();

    let peer_handle = rt.spawn(async move {
        let client = Arc::new(Mutex::new(
            MeetingClient::new().expect("peer MeetingClient"),
        ));
        let mut events = client.lock().await.subscribe();
        client
            .lock()
            .await
            .join(&peer_url, "Live SfB Peer")
            .await
            .expect("live peer join");

        let connected = tokio::time::timeout(Duration::from_secs(20), async {
            while let Ok(ev) = events.recv().await {
                if matches!(ev, MeetingEvent::StateChanged(MeetingState::Connected)) {
                    return true;
                }
            }
            false
        })
        .await
        .unwrap_or(false);
        assert!(connected, "live SfB peer failed to reach Connected state");
        tokio::time::sleep(Duration::from_millis(400)).await;

        let local_audio_key = SrtpKeyMaterial::generate();
        let local_video_key = SrtpKeyMaterial::generate();
        let mut nice = start_av_negotiation(
            &client,
            None,
            &local_audio_key.to_sdp_inline_base64(),
            Some(&local_video_key.to_sdp_inline_base64()),
            true,
            false,
            false,
        )
        .await
        .expect("live peer start_av_negotiation");

        let msis = Arc::new(Mutex::new(HashMap::<u32, String>::new()));
        let sdp_answer = tokio::time::timeout(Duration::from_secs(20), async {
            while let Ok(ev) = events.recv().await {
                match ev {
                    MeetingEvent::AudioVideoNegotiated { sdp_answer } => return Some(sdp_answer),
                    MeetingEvent::ParticipantVideoChanged {
                        display_name,
                        video_msi: Some(msi),
                        active: true,
                        ..
                    } => {
                        msis.lock()
                            .await
                            .insert(msi, display_name.unwrap_or_else(|| format!("msi-{msi}")));
                    }
                    _ => {}
                }
            }
            None
        })
        .await
        .ok()
        .flatten()
        .expect("live peer did not receive RTCAVMCU AudioVideoNegotiated SDP");

        let msis_bg = Arc::clone(&msis);
        let msi_pump = tokio::spawn(async move {
            while let Ok(ev) = events.recv().await {
                if let MeetingEvent::ParticipantVideoChanged {
                    display_name,
                    video_msi: Some(msi),
                    active,
                    ..
                } = ev
                {
                    if active {
                        msis_bg
                            .lock()
                            .await
                            .insert(msi, display_name.unwrap_or_else(|| format!("msi-{msi}")));
                    } else {
                        msis_bg.lock().await.remove(&msi);
                    }
                }
            }
        });

        let bridges = activate_av_bridges(
            &mut nice,
            &sdp_answer,
            local_video_key.raw,
            54800,
            msis,
            Arc::new(Mutex::new(HashMap::new())),
        )
        .await
        .expect("live peer activate_av_bridges");

        let audio_bridge = bridges.audio.expect("live peer audio bridge");
        let video_bridge = bridges.video.expect("live peer video bridge");

        let audio_cfg = SrtpEndpointConfig {
            local_bind_port: audio_bridge.local_rx_port,
            remote_host: "127.0.0.1".into(),
            remote_port: audio_bridge.remote_tx_port,
            local_key: local_audio_key.raw,
            remote_key: audio_bridge.remote_key,
        };
        let peer_audio =
            SrtpAudioTransport::new_with_ssrc(&audio_cfg, true, Some(audio_bridge.local_ssrc))
                .expect("live peer SrtpAudioTransport");
        peer_audio.start().expect("live peer audio start");

        let video_cfg = SrtpEndpointConfig {
            local_bind_port: video_bridge.local_rx_port,
            remote_host: "127.0.0.1".into(),
            remote_port: video_bridge.remote_tx_port,
            local_key: local_video_key.raw,
            remote_key: video_bridge.remote_key,
        };
        let pt = video_bridge.payload_type as u32;
        let peer_video_rx = SrtpVideoReceiver::new(&video_cfg, pt as i32, true)
            .expect("live peer SrtpVideoReceiver");
        peer_video_rx.start().expect("live peer video rx start");
        let peer_video_tx = SrtpVideoSender::new_test_pattern_with_ssrc(
            &video_cfg,
            pt,
            "smpte",
            video_bridge.local_ssrc,
        )
        .expect("live peer SrtpVideoSender");
        peer_video_tx.start().expect("live peer video tx start");

        // Also start a real VbSS screen share through RTCASMCU so the headless GTK4 UI
        // proves live VbSS screen-share reception & rendering in its Stage view!
        let mut vbss_events = client.lock().await.subscribe();
        let vbss_key = SrtpKeyMaterial::generate();
        let mut vbss_nice = conflux_sfb::NiceIceSession::gather_vbss(None)
            .await
            .expect("peer gather_vbss");
        let vbss_offer = vbss_nice
            .build_vbss_sdp_offer(
                "0",
                &vbss_key.to_sdp_inline_base64(),
                conflux_sfb::AppSharingRole::Sharer,
            )
            .expect("peer build_vbss_sdp_offer");
        client
            .lock()
            .await
            .add_application_sharing_sdp(&vbss_offer)
            .await
            .expect("peer add_application_sharing_sdp");
        let vbss_sdp = tokio::time::timeout(Duration::from_secs(15), async {
            while let Ok(ev) = vbss_events.recv().await {
                if let MeetingEvent::ApplicationSharingNegotiated { sdp_answer } = ev {
                    return Some(sdp_answer);
                }
            }
            None
        })
        .await
        .ok()
        .flatten()
        .expect("live peer did not receive RTCASMCU VbSS SDP answer");
        let mut vbss_bridge = conflux_sfb::activate_vbss_bridge(
            &mut vbss_nice,
            &vbss_sdp,
            vbss_key.raw,
            conflux_sfb::AppSharingRole::Sharer,
            None,
            54820,
        )
        .await
        .expect("live peer activate_vbss_bridge");
        let vbss_cfg = SrtpEndpointConfig {
            local_bind_port: vbss_bridge.video.local_rx_port,
            remote_host: "127.0.0.1".into(),
            remote_port: vbss_bridge.video.remote_tx_port,
            local_key: vbss_key.raw,
            remote_key: vbss_bridge.video.remote_key,
        };
        let peer_vbss_tx = SrtpVideoSender::new_test_pattern_with_ssrc(
            &vbss_cfg,
            u32::from(vbss_bridge.video.payload_type),
            "smpte",
            vbss_bridge.video.local_ssrc,
        )
        .expect("live peer VbSS SrtpVideoSender");
        if let Some(ref q) = vbss_bridge.video_quality {
            peer_vbss_tx.set_quality_controller(Arc::clone(q));
        }
        peer_vbss_tx.start().expect("live peer VbSS tx start");
        ready_peer_task.notify_one();

        let _ = tokio::time::timeout(Duration::from_secs(45), stop_peer_task.notified()).await;

        let rx_audio_frames = peer_audio.rx_decoded_frames();
        let rx_video_frames = peer_video_rx.rx_decoded_frames();

        peer_vbss_tx.stop();
        if let Some(vsr) = vbss_bridge.vsr_task.take() {
            vsr.abort();
        }
        let _ = client.lock().await.stop_application_sharing().await;
        drop(vbss_nice);
        peer_video_tx.stop();
        peer_video_rx.stop();
        peer_audio.stop();
        msi_pump.abort();
        if let Some(vsr) = bridges.vsr_task {
            vsr.abort();
        }
        let _ = client.lock().await.leave().await;

        (rx_audio_frames, rx_video_frames)
    });

    // Wait deterministically until the live peer has started AV + VbSS publishing before GTK4 UI joins
    rt.block_on(async {
        tokio::time::timeout(Duration::from_secs(25), ready_peer.notified())
            .await
            .expect("live SfB peer did not become ready to publish AV + VbSS");
    });

    let bin = env!("CARGO_BIN_EXE_conflux");
    let output = headless
        .command(bin, &["--media-e2e-test", &meeting_url])
        .env("CONFLUX_FAKE_MEDIA", "1")
        .env("CONFLUX_EXPECT_REMOTE_STREAMS", "1")
        .env("CONFLUX_EXPECT_VBSS_SCREEN", "1")
        .output()
        .expect("failed to launch conflux --media-e2e-test against live SfB SE");

    stop_peer.notify_one();
    let peer_res = rt.block_on(peer_handle);

    if !output.status.success() {
        panic!(
            "headless GTK4 UI live SfB E2E failed with {}\n--- stdout ---\n{}\n--- stderr ---\n{}",
            output.status,
            String::from_utf8_lossy(&output.stdout),
            String::from_utf8_lossy(&output.stderr),
        );
    }

    let (peer_rx_audio, peer_rx_video) = peer_res.expect("live SfB peer task panicked");
    println!(
        "[UI-LIVE-SFB PASS] Real GTK4 UI + Live SfB Server SE RTCAVMCU: peer_rx_audio={peer_rx_audio} peer_rx_video={peer_rx_video}"
    );
    assert!(
        peer_rx_audio > 0,
        "Live SfB peer should receive & decrypt outbound G.722 SRTP audio from GTK4 UI (got {peer_rx_audio})"
    );
    assert!(
        peer_rx_video >= 1,
        "Live SfB peer should receive & decrypt outbound H.264/X-H264UC SRTP video from GTK4 UI (got {peer_rx_video})"
    );
}
