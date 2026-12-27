use super::*;

#[test]
#[ignore = "Requires live Docker Jitsi stack (run via ./docker/jitsi-ctl.sh test)"]
fn headless_gtk4_ui_live_jitsi_e2e() {
    use conflux_core::jitsi_backend::JitsiBackend;
    use conflux_core::{ConferenceEvent, MeetingBackend, WebRtcMediaCommand};
    use conflux_media::webrtc::SyntheticWebRtcProducer;

    let url = std::env::var("CONFLUX_LIVE_JITSI_URL").unwrap_or_else(|_| {
        format!(
            "https://localhost:8444/conflux-jitsi-ui-{}",
            jiff::Timestamp::now().as_millisecond()
        )
    });
    let Some(headless) = common::HeadlessDisplay::start() else {
        panic!("neither xvfb-run nor gnome-shell --headless is available");
    };

    conflux_media::init().expect("GStreamer init");
    // Remote peer runs in the headless test-harness process (no GTK4 main loop); disable
    // HW accel in the harness only so it negotiates VP8 for thread-safe SyntheticWebRtcProducer,
    // while the child `conflux` GTK4 desktop binary runs with full default GPU VA-API accel.
    conflux_media::set_hw_accel_enabled(false);
    let rt = tokio::runtime::Runtime::new().expect("tokio runtime");
    let stop_peer = Arc::new(tokio::sync::Notify::new());
    let stop_peer_bg = Arc::clone(&stop_peer);
    let ready_peer = Arc::new(tokio::sync::Notify::new());
    let ready_peer_bg = Arc::clone(&ready_peer);
    let url_peer = url.clone();

    let peer_task = rt.spawn(async move {
        let mut peer = JitsiBackend::new().expect("JitsiBackend::new");
        let mut ev_rx = peer.subscribe();
        peer.join(&url_peer, "Remote Jitsi Peer")
            .await
            .expect("Remote Jitsi peer join");
        let join_deadline = tokio::time::Instant::now() + Duration::from_secs(12);
        let mut peer_connected = false;
        while tokio::time::Instant::now() < join_deadline {
            match tokio::time::timeout(Duration::from_millis(200), ev_rx.recv()).await {
                Ok(Ok(ConferenceEvent::StateChanged(conflux_core::ConferenceState::Connected))) => {
                    peer_connected = true;
                    break;
                }
                Ok(Ok(ConferenceEvent::StateChanged(conflux_core::ConferenceState::Failed(
                    reason,
                )))) => {
                    panic!("Remote Jitsi peer failed before MUC join: {reason}");
                }
                _ => {}
            }
        }
        assert!(peer_connected, "Remote Jitsi peer did not reach Connected");
        let bridge = peer
            .start_webrtc_media()
            .await
            .expect("peer start_webrtc_media")
            .expect("peer media bridge");
        let cmd_tx = bridge.cmd_tx;
        let _ = cmd_tx.send(WebRtcMediaCommand::SetMicMuted(false)).await;
        let _ = cmd_tx
            .send(WebRtcMediaCommand::SetCameraActive {
                active: true,
                width: 640,
                height: 480,
            })
            .await;
        let mut rx_audio_pkts = 0u64;
        let mut rx_video_frames = 0u64;
        let mut got_gtk_chat = false;
        let mut inbound = bridge.inbound_rx;
        let mut producer = SyntheticWebRtcProducer::start_simulcast(bridge.outbound_tx, true, 15)
            .expect("start remote 3-layer simulcast SyntheticWebRtcProducer");
        ready_peer_bg.notify_one();

        let wait_stop = stop_peer_bg.notified();
        tokio::pin!(wait_stop);
        loop {
            tokio::select! {
                _ = &mut wait_stop => break,
                Ok(ev) = ev_rx.recv() => {
                    if let ConferenceEvent::ChatReceived(m) = ev
                        && m.text.contains("Hello from GTK4 Jitsi UI!")
                    {
                        got_gtk_chat = true;
                    }
                }
                Ok(sample) = inbound.recv() => {
                    if sample.as_media().is_some() {
                        match sample.kind {
                            conflux_media::webrtc::WebRtcMediaKind::Audio
                            | conflux_media::webrtc::WebRtcMediaKind::ScreenAudio => {
                                rx_audio_pkts += 1;
                            }
                            conflux_media::webrtc::WebRtcMediaKind::Video
                            | conflux_media::webrtc::WebRtcMediaKind::ScreenVideo => {
                                rx_video_frames += 1;
                            }
                        }
                    }
                }
            }
        }
        producer.stop();
        let _ = cmd_tx.send(WebRtcMediaCommand::Close).await;
        drop(cmd_tx);
        let _ = peer.leave().await;
        (rx_audio_pkts, rx_video_frames, got_gtk_chat)
    });

    rt.block_on(async {
        tokio::time::timeout(Duration::from_secs(15), ready_peer.notified())
            .await
            .expect("remote Jitsi peer did not become ready");
    });

    let bin = env!("CARGO_BIN_EXE_conflux");
    let mut cmd = headless.command(bin, &["--bbb-e2e-test", &url]);
    cmd.env("CONFLUX_FAKE_MEDIA", "1")
        .env("CONFLUX_JITSI_UI_E2E", "1");
    if let Ok(ca) = std::env::var("SSL_CERT_FILE") {
        cmd.env("SSL_CERT_FILE", ca);
    }
    let output = cmd
        .output()
        .expect("failed to launch conflux for live Jitsi Meet GTK4 UI E2E");

    stop_peer.notify_one();
    let (peer_rx_audio, peer_rx_video, got_gtk_chat) =
        rt.block_on(peer_task).expect("peer task panicked");

    if !output.status.success() {
        panic!(
            "live Jitsi Meet GTK4 UI E2E failed with {}\n--- stdout ---\n{}\n--- stderr ---\n{}",
            output.status,
            String::from_utf8_lossy(&output.stdout),
            String::from_utf8_lossy(&output.stderr),
        );
    }
    assert!(
        peer_rx_audio >= 15 && peer_rx_video >= 5,
        "Expected remote Jitsi peer to receive live Opus + VP8 from GTK4 UI via JVB (audio={peer_rx_audio}, video={peer_rx_video})"
    );
    assert!(
        got_gtk_chat,
        "Expected remote Jitsi peer to receive chat message sent from GTK4 UI"
    );
    println!(
        "[JITSI-UI-LIVE] PASS: Headless GTK4 UI <-> Live Docker Jitsi Meet bidirectional JVB audio/video & MUC chat verified (peer_rx_audio={peer_rx_audio}, peer_rx_video={peer_rx_video})!"
    );
}

/// Real live headless GTK4 UI E2E test against a running local Docker MatrixRTC / Element Call
/// stack (Synapse + `lk-jwt-service` + LiveKit SFU + Caddy, started via `./docker/matrix-ctl.sh up`).
/// Spawns a live remote Conflux MatrixRTC peer streaming synthetic Opus + VP8 and launches the
/// real headless GTK4 desktop binary against `CONFLUX_LIVE_MATRIX_URL`, proving `.well-known`
/// `rtc_foci` discovery, Synapse registration, MSC3401 call membership, OpenID `lk-jwt-service`
/// exchange, bidirectional LiveKit SFU Opus + VP8 media, decoded remote GTK4 video tile,
/// Matrix timeline chat, and clean leave.
#[test]
#[ignore = "Requires live Docker MatrixRTC stack (run via ./docker/matrix-ctl.sh test)"]
fn headless_gtk4_ui_live_matrix_e2e() {
    use conflux_core::matrix_backend::MatrixBackend;
    use conflux_core::{ConferenceEvent, MeetingBackend, WebRtcMediaCommand};
    use conflux_media::webrtc::SyntheticWebRtcProducer;

    let url = std::env::var("CONFLUX_LIVE_MATRIX_URL").unwrap_or_else(|_| {
        format!(
            "matrix://localhost:8445/conflux-matrix-ui-{}",
            jiff::Timestamp::now().as_millisecond()
        )
    });
    let Some(headless) = common::HeadlessDisplay::start() else {
        panic!("neither xvfb-run nor gnome-shell --headless is available");
    };

    conflux_media::init().expect("GStreamer init");
    // Remote peer runs in the headless test-harness process (no GTK4 main loop); disable
    // HW accel in the harness only so it negotiates VP8 for thread-safe SyntheticWebRtcProducer,
    // while the child `conflux` GTK4 desktop binary runs with full default GPU VA-API accel.
    conflux_media::set_hw_accel_enabled(false);
    let rt = tokio::runtime::Runtime::new().expect("tokio runtime");
    let stop_peer = Arc::new(tokio::sync::Notify::new());
    let stop_peer_bg = Arc::clone(&stop_peer);
    let ready_peer = Arc::new(tokio::sync::Notify::new());
    let ready_peer_bg = Arc::clone(&ready_peer);
    let url_peer = url.clone();

    let peer_task = rt.spawn(async move {
        let mut peer = MatrixBackend::new().expect("MatrixBackend::new");
        let mut ev_rx = peer.subscribe();
        peer.join(&url_peer, "Remote Matrix Peer")
            .await
            .expect("Remote Matrix peer join");
        let bridge = peer
            .start_webrtc_media()
            .await
            .expect("peer start_webrtc_media")
            .expect("peer media bridge");
        let cmd_tx = bridge.cmd_tx;
        let _ = cmd_tx.send(WebRtcMediaCommand::SetMicMuted(false)).await;
        let _ = cmd_tx
            .send(WebRtcMediaCommand::SetCameraActive {
                active: true,
                width: 640,
                height: 480,
            })
            .await;
        let mut rx_audio_pkts = 0u64;
        let mut rx_video_frames = 0u64;
        let mut got_gtk_chat = false;
        let mut inbound = bridge.inbound_rx;
        let mut producer = SyntheticWebRtcProducer::start_simulcast(bridge.outbound_tx, true, 15)
            .expect("start remote 3-layer simulcast SyntheticWebRtcProducer");
        ready_peer_bg.notify_one();

        let wait_stop = stop_peer_bg.notified();
        tokio::pin!(wait_stop);
        loop {
            tokio::select! {
                _ = &mut wait_stop => break,
                Ok(ev) = ev_rx.recv() => {
                    if let ConferenceEvent::ChatReceived(m) = ev
                        && m.text.contains("Hello from GTK4 MatrixRTC UI!")
                    {
                        got_gtk_chat = true;
                    }
                }
                Ok(sample) = inbound.recv() => {
                    if sample.as_media().is_some() {
                        match sample.kind {
                            conflux_media::webrtc::WebRtcMediaKind::Audio
                            | conflux_media::webrtc::WebRtcMediaKind::ScreenAudio => {
                                rx_audio_pkts += 1;
                            }
                            conflux_media::webrtc::WebRtcMediaKind::Video
                            | conflux_media::webrtc::WebRtcMediaKind::ScreenVideo => {
                                rx_video_frames += 1;
                            }
                        }
                    }
                }
            }
        }
        producer.stop();
        let _ = cmd_tx.send(WebRtcMediaCommand::Close).await;
        drop(cmd_tx);
        let _ = peer.leave().await;
        (rx_audio_pkts, rx_video_frames, got_gtk_chat)
    });

    rt.block_on(async {
        tokio::time::timeout(Duration::from_secs(20), ready_peer.notified())
            .await
            .expect("remote MatrixRTC peer did not become ready");
    });

    let bin = env!("CARGO_BIN_EXE_conflux");
    let mut cmd = headless.command(bin, &["--bbb-e2e-test", &url]);
    cmd.env("CONFLUX_FAKE_MEDIA", "1")
        .env("CONFLUX_MATRIX_UI_E2E", "1");
    if let Ok(ca) = std::env::var("SSL_CERT_FILE") {
        cmd.env("SSL_CERT_FILE", ca);
    }
    let output = cmd
        .output()
        .expect("failed to launch conflux for live MatrixRTC GTK4 UI E2E");

    stop_peer.notify_one();
    let (peer_rx_audio, peer_rx_video, got_gtk_chat) =
        rt.block_on(peer_task).expect("peer task panicked");

    if !output.status.success() {
        panic!(
            "live MatrixRTC GTK4 UI E2E failed with {}\n--- stdout ---\n{}\n--- stderr ---\n{}",
            output.status,
            String::from_utf8_lossy(&output.stdout),
            String::from_utf8_lossy(&output.stderr),
        );
    }
    assert!(
        peer_rx_audio >= 15 && peer_rx_video >= 5,
        "Expected remote MatrixRTC peer to receive live Opus + VP8 from GTK4 UI via LiveKit SFU (audio={peer_rx_audio}, video={peer_rx_video})"
    );
    assert!(
        got_gtk_chat,
        "Expected remote MatrixRTC peer to receive Matrix timeline chat message sent from GTK4 UI"
    );
    println!(
        "[MATRIX-UI-LIVE] PASS: Headless GTK4 UI <-> Live Docker MatrixRTC / Element Call bidirectional SFU audio/video & Matrix chat verified (peer_rx_audio={peer_rx_audio}, peer_rx_video={peer_rx_video})!"
    );
}

/// Real headless GTK4 UI E2E test for Cisco Meeting Server (Web Bridge 3):
/// Exercises BOTH `/en-US/meeting/<id>?passcode=<passcode>` AND `/invited.sf?id=<id>&secret=<secret>`
/// against a real local `MockCmsServer` backed by a real `str0m` DTLS-SRTP answering peer,
/// verifying auto-detection, probe, join, capability visibility (Chat + Raise Hand shown;
/// Breakouts/Polls hidden), live DeepFilterNet3 AI Studio + RNNoise Audio DSP, Guided-Filter
/// blur & virtual backgrounds, simultaneous Webcam + Screen Share + Presenter Companion,
/// full-round adaptive VP8 bitrate recovery, chat, raise hand, and clean leave.
#[test]
fn headless_gtk4_ui_cms_e2e() {
    let Some(headless) = common::HeadlessDisplay::start() else {
        eprintln!("Skipping Cisco Meeting Server UI E2E test: no headless display available");
        return;
    };

    let rt = tokio::runtime::Runtime::new().expect("tokio runtime");
    let bin = env!("CARGO_BIN_EXE_conflux");

    // 1. Test `/en-US/meeting/5543327?passcode=9850559056` format with real BIDIRECTIONAL str0m peer + Lobby!
    conflux_media::init().expect("GStreamer init");
    let (mock_passcode, peer_holder_1, producer_holder_1) = rt.block_on(async {
        let holder: Arc<Mutex<Option<conflux_media::webrtc::WebRtcHandle>>> =
            Arc::new(Mutex::new(None));
        let prod_holder: Arc<Mutex<Option<conflux_media::webrtc::SyntheticWebRtcProducer>>> =
            Arc::new(Mutex::new(None));
        let holder_cb = Arc::clone(&holder);
        let prod_cb = Arc::clone(&prod_holder);
        let offer_handler: conflux_cms::mock_server::OfferAnswerHandler =
            Arc::new(move |offer_sdp: String| {
                let h = Arc::clone(&holder_cb);
                let p_slot = Arc::clone(&prod_cb);
                Box::pin(async move {
                    let mut guard = h.lock().await;
                    if let Some(existing) = guard.as_ref() {
                        return existing.accept_reoffer(&offer_sdp).await.ok();
                    }
                    let bind: SocketAddr = "127.0.0.1:0".parse().unwrap();
                    let (peer, answer_sdp) =
                        conflux_media::webrtc::WebRtcPeer::accept_offer(&offer_sdp, bind)
                            .await
                            .ok()?;
                    let handle = peer.start();
                    // Stream real synthetic Opus + 640x480 VP8 BACK into Conflux GTK4!
                    if let Ok(prod) = conflux_media::webrtc::SyntheticWebRtcProducer::start(
                        handle.outbound_tx.clone(),
                        true,
                        true,
                        640,
                        480,
                        15,
                    ) {
                        *p_slot.lock().await = Some(prod);
                    }
                    *guard = Some(handle);
                    Some(answer_sdp)
                })
            });
        let server = conflux_cms::MockCmsServer::start(conflux_cms::MockCmsConfig {
            expected_numeric_id: Some("5543327".into()),
            expected_passcode: Some("9850559056".into()),
            lobby_delay_ms: Some(260),
            offer_handler: Some(offer_handler),
            ..Default::default()
        })
        .await;
        (server, holder, prod_holder)
    });
    let passcode_url = mock_passcode.locale_meeting_url("en-US", "5543327", "9850559056");
    let out1 = headless
        .command(bin, &["--bbb-e2e-test", &passcode_url])
        .env("CONFLUX_FAKE_MEDIA", "1")
        .env("CONFLUX_CMS_UI_E2E", "1")
        .env("CONFLUX_EXPECT_CMS_BIDIR", "1")
        .output()
        .expect("failed to launch conflux for CMS locale+passcode UI E2E");
    let rx_counts_1 = rt.block_on(async {
        if let Some(mut prod) = producer_holder_1.lock().await.take() {
            prod.stop();
        }
        let mut guard = peer_holder_1.lock().await;
        let counts = guard
            .as_ref()
            .map(|p| (p.is_connected(), p.rx_audio_count(), p.rx_video_count()));
        if let Some(p) = guard.take() {
            p.stop();
        }
        counts
    });
    drop(mock_passcode);
    if !out1.status.success() {
        panic!(
            "headless CMS (locale+passcode) UI E2E failed with {}\n--- stdout ---\n{}\n--- stderr ---\n{}",
            out1.status,
            String::from_utf8_lossy(&out1.stdout),
            String::from_utf8_lossy(&out1.stderr),
        );
    }
    let (conn1, rx_a1, rx_v1) = rx_counts_1.expect("CMS mock server peer must have been created");
    assert!(
        conn1 && rx_a1 > 0 && rx_v1 > 0,
        "Expected real DTLS-SRTP Opus + VP8 frames received by CMS server peer (connected={conn1}, audio={rx_a1}, video={rx_v1})"
    );

    // 2. Test `/invited.sf?id=10091500&secret=MyInviteSecret` format too!
    let mock_invite = rt.block_on(conflux_cms::MockCmsServer::start(
        conflux_cms::MockCmsConfig {
            expected_numeric_id: Some("10091500".into()),
            expected_secret: Some("MyInviteSecret".into()),
            ..Default::default()
        },
    ));
    let invite_url = mock_invite.invited_sf_url("10091500", "MyInviteSecret");
    let out2 = headless
        .command(bin, &["--bbb-e2e-test", &invite_url])
        .env("CONFLUX_FAKE_MEDIA", "1")
        .env("CONFLUX_CMS_UI_E2E", "1")
        .output()
        .expect("failed to launch conflux for CMS invited.sf UI E2E");
    drop(mock_invite);
    if !out2.status.success() {
        panic!(
            "headless CMS (invited.sf) UI E2E failed with {}\n--- stdout ---\n{}\n--- stderr ---\n{}",
            out2.status,
            String::from_utf8_lossy(&out2.stdout),
            String::from_utf8_lossy(&out2.stderr),
        );
    }
}

/// Real headless GTK4 UI fault-recovery test:
/// - Verifies Lobby Denial on BBB 4.0 surfaces denial cleanly without crashing or entering meeting
/// - Verifies Unreachable Server (closed localhost port) surfaces connection error cleanly.
#[test]
fn headless_gtk4_ui_fault_recovery_e2e() {
    let Some(headless) = common::HeadlessDisplay::start() else {
        eprintln!("Skipping UI fault-recovery test: no headless display available");
        return;
    };

    let rt = tokio::runtime::Runtime::new().expect("tokio runtime");
    let bin = env!("CARGO_BIN_EXE_conflux");

    // 1. Lobby Denial on BBB 4.0
    let denied_server = rt
        .block_on(conflux_bbb::start_bbb_mock_server(
            SocketAddr::new(IpAddr::V4(Ipv4Addr::LOCALHOST), 0),
            conflux_bbb::BbbMockConfig {
                lobby_delay: Duration::from_millis(40),
                deny_lobby: true,
                moderator: false,
                include_initial_slide: false,
                mode: conflux_bbb::BbbMockServerMode::V4LiveKit,
                ..Default::default()
            },
        ))
        .expect("start denied BBB 4.0 mock server");
    let denied_url = denied_server.greenlight_url();
    let out_denied = headless
        .command(bin, &["--bbb-e2e-test", &denied_url])
        .env("CONFLUX_FAKE_MEDIA", "1")
        .env("CONFLUX_UI_EXPECT_FAIL", "lobby_denied")
        .output()
        .expect("failed to launch conflux for lobby-denied UI fault test");
    denied_server.shutdown();
    if !out_denied.status.success() {
        panic!(
            "UI lobby-denied fault recovery failed with {}\n--- stdout ---\n{}\n--- stderr ---\n{}",
            out_denied.status,
            String::from_utf8_lossy(&out_denied.stdout),
            String::from_utf8_lossy(&out_denied.stderr),
        );
    }

    // 2. Unreachable server (bind ephemeral port and drop immediately)
    let dead_port = {
        let l = std::net::TcpListener::bind("127.0.0.1:0").expect("bind ephemeral port");
        l.local_addr().unwrap().port()
    };
    let dead_url = format!("http://127.0.0.1:{dead_port}/b/unreachable-room");
    let out_dead = headless
        .command(bin, &["--bbb-e2e-test", &dead_url])
        .env("CONFLUX_FAKE_MEDIA", "1")
        .env("CONFLUX_UI_EXPECT_FAIL", "unreachable")
        .output()
        .expect("failed to launch conflux for unreachable-server UI fault test");
    if !out_dead.status.success() {
        panic!(
            "UI unreachable-server fault recovery failed with {}\n--- stdout ---\n{}\n--- stderr ---\n{}",
            out_dead.status,
            String::from_utf8_lossy(&out_dead.stdout),
            String::from_utf8_lossy(&out_dead.stderr),
        );
    }

    // 3. CMS Lobby Denial in real headless GTK4 UI
    let cms_denied = rt.block_on(conflux_cms::MockCmsServer::start(
        conflux_cms::MockCmsConfig {
            lobby_delay_ms: Some(80),
            deny_lobby: true,
            ..Default::default()
        },
    ));
    let cms_denied_url = cms_denied.locale_meeting_url("de-DE", "5543327", "9850559056");
    let out_cms_denied = headless
        .command(bin, &["--bbb-e2e-test", &cms_denied_url])
        .env("CONFLUX_FAKE_MEDIA", "1")
        .env("CONFLUX_UI_EXPECT_FAIL", "lobby_denied")
        .output()
        .expect("failed to launch conflux for CMS lobby-denied UI fault test");
    drop(cms_denied);
    if !out_cms_denied.status.success() {
        panic!(
            "CMS UI lobby-denied fault recovery failed with {}\n--- stdout ---\n{}\n--- stderr ---\n{}",
            out_cms_denied.status,
            String::from_utf8_lossy(&out_cms_denied.stdout),
            String::from_utf8_lossy(&out_cms_denied.stderr),
        );
    }

    // 4. Unreachable CMS server in real headless GTK4 UI
    let dead_cms_url =
        format!("http://127.0.0.1:{dead_port}/de-DE/meeting/5543327?passcode=9850559056");
    let out_cms_dead = headless
        .command(bin, &["--bbb-e2e-test", &dead_cms_url])
        .env("CONFLUX_FAKE_MEDIA", "1")
        .env("CONFLUX_UI_EXPECT_FAIL", "unreachable")
        .output()
        .expect("failed to launch conflux for CMS unreachable-server UI fault test");
    if !out_cms_dead.status.success() {
        panic!(
            "CMS UI unreachable-server fault recovery failed with {}\n--- stdout ---\n{}\n--- stderr ---\n{}",
            out_cms_dead.status,
            String::from_utf8_lossy(&out_cms_dead.stdout),
            String::from_utf8_lossy(&out_cms_dead.stderr),
        );
    }

    // 5. CMS Wrong Passcode (HTTP 401) in real headless GTK4 UI
    let cms_auth = rt.block_on(conflux_cms::MockCmsServer::start(
        conflux_cms::MockCmsConfig {
            expected_numeric_id: Some("5543327".into()),
            expected_passcode: Some("9850559056".into()),
            ..Default::default()
        },
    ));
    let cms_bad_pass = cms_auth.locale_meeting_url("de-DE", "5543327", "0000000000");
    let out_cms_401 = headless
        .command(bin, &["--bbb-e2e-test", &cms_bad_pass])
        .env("CONFLUX_FAKE_MEDIA", "1")
        .env("CONFLUX_UI_EXPECT_FAIL", "auth_error")
        .output()
        .expect("failed to launch conflux for CMS 401 passcode UI fault test");
    drop(cms_auth);
    if !out_cms_401.status.success() {
        panic!(
            "CMS UI 401-passcode fault recovery failed with {}\n--- stdout ---\n{}\n--- stderr ---\n{}",
            out_cms_401.status,
            String::from_utf8_lossy(&out_cms_401.stdout),
            String::from_utf8_lossy(&out_cms_401.stderr),
        );
    }

    // 6. Legacy BBB 2.x rejection in real headless GTK4 UI
    let legacy_bbb = rt
        .block_on(conflux_bbb::start_bbb_mock_server(
            SocketAddr::new(IpAddr::V4(Ipv4Addr::LOCALHOST), 0),
            conflux_bbb::BbbMockConfig {
                mode: conflux_bbb::BbbMockServerMode::Legacy2x,
                ..Default::default()
            },
        ))
        .expect("start legacy BBB 2.x mock");
    let out_legacy = headless
        .command(bin, &["--bbb-e2e-test", &legacy_bbb.greenlight_url()])
        .env("CONFLUX_FAKE_MEDIA", "1")
        .env("CONFLUX_UI_EXPECT_FAIL", "legacy_2x")
        .output()
        .expect("failed to launch conflux for legacy BBB 2.x UI fault test");
    legacy_bbb.shutdown();
    if !out_legacy.status.success() {
        panic!(
            "Legacy BBB 2.x UI fault recovery failed with {}\n--- stdout ---\n{}\n--- stderr ---\n{}",
            out_legacy.status,
            String::from_utf8_lossy(&out_legacy.stdout),
            String::from_utf8_lossy(&out_legacy.stderr),
        );
    }

    // 7. Standalone LiveKit unreachable server in real headless GTK4 UI
    let dead_lk_url = format!("ws://127.0.0.1:{dead_port}/rtc?access_token=dummy-jwt");
    let out_lk_dead = headless
        .command(bin, &["--bbb-e2e-test", &dead_lk_url])
        .env("CONFLUX_FAKE_MEDIA", "1")
        .env("CONFLUX_UI_EXPECT_FAIL", "unreachable")
        .output()
        .expect("failed to launch conflux for LiveKit unreachable UI fault test");
    if !out_lk_dead.status.success() {
        panic!(
            "LiveKit UI unreachable fault recovery failed with {}\n--- stdout ---\n{}\n--- stderr ---\n{}",
            out_lk_dead.status,
            String::from_utf8_lossy(&out_lk_dead.stdout),
            String::from_utf8_lossy(&out_lk_dead.stderr),
        );
    }

    // 8. Skype for Business 2019 Lobby Denial in real headless GTK4 UI
    let sfb_denied = rt
        .block_on(conflux_sfb_mock::start_mock_server(
            SocketAddr::new(IpAddr::V4(Ipv4Addr::LOCALHOST), 0),
            conflux_sfb_mock::MockServerConfig {
                lobby_admit_delay: Duration::from_millis(60),
                deny_lobby: true,
                ..Default::default()
            },
        ))
        .expect("start SfB denied mock");
    let out_sfb_denied = headless
        .command(bin, &["--bbb-e2e-test", &sfb_denied.sample_meeting_url()])
        .env("CONFLUX_FAKE_MEDIA", "1")
        .env("CONFLUX_UI_EXPECT_FAIL", "lobby_denied")
        .output()
        .expect("failed to launch conflux for SfB lobby-denied UI fault test");
    sfb_denied.shutdown();
    if !out_sfb_denied.status.success() {
        panic!(
            "SfB UI lobby-denied fault recovery failed with {}\n--- stdout ---\n{}\n--- stderr ---\n{}",
            out_sfb_denied.status,
            String::from_utf8_lossy(&out_sfb_denied.stdout),
            String::from_utf8_lossy(&out_sfb_denied.stderr),
        );
    }
}

/// Real headless GTK4 UI internationalization E2E test:
/// Launches the real `conflux` GTK4 desktop binary across ALL 8 supported locales
/// (`en`, `de`, `fr`, `es`, `it`, `pt`, `nl`, `pl`) and verifies rendered GTK4 widget labels
/// and Settings window titles match each embedded locale catalog.
#[test]
fn headless_gtk4_ui_i18n_localized_labels_e2e() {
    let Some(headless) = common::HeadlessDisplay::start() else {
        eprintln!("Skipping UI i18n E2E test: no headless display available");
        return;
    };
    let bin = env!("CARGO_BIN_EXE_conflux");
    for lang in ["en", "de", "fr", "es", "it", "pt", "nl", "pl"] {
        let output = headless
            .command(bin, &["--self-test", "http://127.0.0.1:1/dummy"])
            .env("CONFLUX_LANG", lang)
            .env("CONFLUX_ASSERT_LANG", lang)
            .output()
            .unwrap_or_else(|e| panic!("failed to launch conflux i18n check ({lang}): {e}"));
        if !output.status.success() {
            panic!(
                "GTK4 UI i18n check failed for '{lang}' with {}\n--- stdout ---\n{}\n--- stderr ---\n{}",
                output.status,
                String::from_utf8_lossy(&output.stdout),
                String::from_utf8_lossy(&output.stderr),
            );
        }
    }
}

/// Real headless GTK4 UI memory-safety & GObject reference-cycle regression test:
/// Verifies PresenterWindow + MediaState finalization after destroy, chat_list 500-row cap,
/// Gallery & SideBySide widget caps under 200 attendees, and slide Pixbuf cache reclamation.
#[test]
fn headless_gtk4_ui_memory_safety_and_cycle_leak_regression() {
    let Some(headless) = common::HeadlessDisplay::start() else {
        eprintln!("Skipping GTK4 UI memory-safety test: no headless display available");
        return;
    };
    let bin = env!("CARGO_BIN_EXE_conflux");
    let output = headless
        .command(bin, &["--memory-safety-test"])
        .env("CONFLUX_FAKE_MEDIA", "1")
        .output()
        .expect("failed to launch conflux --memory-safety-test");
    if !output.status.success() {
        panic!(
            "GTK4 UI memory-safety regression failed with {}\n--- stdout ---\n{}\n--- stderr ---\n{}",
            output.status,
            String::from_utf8_lossy(&output.stdout),
            String::from_utf8_lossy(&output.stderr),
        );
    }
}

/// Real headless GTK4 UI UX & failure-path regression suite (`--ux-regression-test`):
/// Confirms UX state transitions, persistence roundtrips, dialog validation, E2EE/passcode
/// flows, moderation/whiteboard/poll/breakout sync, and error feedback on real GTK4 widgets.
#[test]
fn headless_gtk4_ui_ux_regression_suite() {
    let Some(headless) = common::HeadlessDisplay::start() else {
        eprintln!("Skipping GTK4 UI UX regression suite: no headless display available");
        return;
    };
    let bin = env!("CARGO_BIN_EXE_conflux");
    let output = headless
        .command(bin, &["--ux-regression-test"])
        .env("CONFLUX_FAKE_MEDIA", "1")
        .output()
        .expect("failed to launch conflux --ux-regression-test");
    if !output.status.success() {
        panic!(
            "GTK4 UI UX regression suite failed with {}\n--- stdout ---\n{}\n--- stderr ---\n{}",
            output.status,
            String::from_utf8_lossy(&output.stdout),
            String::from_utf8_lossy(&output.stderr),
        );
    }
}
