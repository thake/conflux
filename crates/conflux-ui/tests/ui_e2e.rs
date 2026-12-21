mod common;

use conflux_core::{activate_av_bridges, start_av_negotiation};
use conflux_media::{
    RdpFrame, SrtpAudioTransport, SrtpEndpointConfig, SrtpVideoReceiver, SrtpVideoSender,
    build_rtcp_receiver_report, spawn_rdp_sharer,
};
use conflux_sfb::{
    MeetingClient, MeetingEvent, MeetingState, SrtpKeyMaterial, accept_appsharing_xdata,
    parse_sdp_answer,
};
use conflux_sfb_mock::{MockServerConfig, start_mock_server};
use std::collections::HashMap;
use std::net::{IpAddr, Ipv4Addr, SocketAddr};
use std::sync::Arc;
use std::time::Duration;
use tokio::net::TcpListener;
use tokio::sync::{Mutex, Notify};

/// Tier 1 headless in-process GTK4 UI E2E test:
/// Spins up a real local `conflux-sfb-mock` server and drives the full `conflux` GTK4 UI
/// headlessly through:
///   Settings dialog (open, Audio & Video ↔ Background tabs, Blur/Office/Off effects, close)
///   → Pre-Join probe → Join Meeting → Lobby → Active Meeting
///   → All 5 layouts (Speaker, Top Strip, Side-by-Side, Focus, Gallery)
///   → Sidebar hide/show & People/Chat tabs
///   → Send Chat message & verify rendered row
///   → Clean Leave back to Pre-Join.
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

/// Headless GTK4 UI E2E test drive for **BigBlueButton 3.0+**:
/// Spins up the local `conflux-bbb` GraphQL-over-WebSocket mock server, connects the real
/// headless GTK4 `conflux` UI via a Greenlight URL (`/b/demo-room-30`), and drives:
///   - Protocol auto-detection (`BigBlueButton 3.0+`)
///   - Waiting Room -> Connected
///   - Read-only presentation slide + `tldraw` v2 whiteboard rendered on the GTK4 stage
///   - Public chat message
///   - Capability-driven Breakouts drawer: Create 3 rooms -> Join Room 1 -> Extend +5m ->
///     Broadcast -> Capture visual snapshot -> Return to main room -> Close All -> Leave.
#[test]
fn headless_gtk4_ui_bbb_30_whiteboard_and_breakouts_e2e() {
    let Some(headless) = common::HeadlessDisplay::start() else {
        eprintln!(
            "Skipping BBB 3.0 UI E2E test: neither xvfb-run nor gnome-shell --headless is available"
        );
        return;
    };

    let rt = tokio::runtime::Runtime::new().expect("tokio runtime");
    let server = rt
        .block_on(conflux_bbb::start_bbb_mock_server(
            SocketAddr::new(IpAddr::V4(Ipv4Addr::LOCALHOST), 0),
            conflux_bbb::BbbMockConfig {
                lobby_delay: Duration::from_millis(60),
                deny_lobby: false,
                moderator: true,
                include_initial_slide: true,
                ..Default::default()
            },
        ))
        .expect("start BBB 3.0 mock server");
    let url = server.greenlight_url();

    let snap_path = std::path::PathBuf::from(env!("CARGO_MANIFEST_DIR"))
        .join("../../target/ui-snapshots/11_bbb_whiteboard_breakouts.png");
    let _ = std::fs::remove_file(&snap_path);

    let bin = env!("CARGO_BIN_EXE_conflux");
    let output = headless
        .command(bin, &["--bbb-e2e-test", &url])
        .env("CONFLUX_FAKE_MEDIA", "1")
        .env("CONFLUX_BBB_SNAPSHOT", snap_path.to_string_lossy().as_ref())
        .output()
        .expect("failed to launch conflux --bbb-e2e-test");

    let broadcasts = rt.block_on(server.breakout_broadcasts());
    server.shutdown();

    if !output.status.success() {
        panic!(
            "headless BBB 3.0 UI E2E failed with {}\n--- stdout ---\n{}\n--- stderr ---\n{}",
            output.status,
            String::from_utf8_lossy(&output.stdout),
            String::from_utf8_lossy(&output.stderr),
        );
    }

    assert_eq!(
        broadcasts,
        vec!["Wrapping up in 5 minutes!"],
        "BBB 3.0 mock server should have received the breakout broadcast message"
    );
    assert!(
        snap_path.exists() && std::fs::metadata(&snap_path).unwrap().len() > 5_000,
        "expected BBB 3.0 UI snapshot at {}",
        snap_path.display()
    );
}

/// Headless GTK4 UI E2E test for BigBlueButton 4.0 + LiveKit media wiring:
/// - Auto-detects BBB 4.0 (`V4LiveKit` with hidden `<bbbVersion>`)
/// - Connects `ConferenceMediaBridge` (LiveKit RTC + `str0m` dual-track Publisher/Subscriber)
/// - Unmutes `WebRtcMicSender` (`CONFLUX_FAKE_MEDIA=1` -> live Opus packets)
/// - Enables `WebRtcVideoSender` (`CONFLUX_FAKE_MEDIA=1` -> live VP8 frames + local PiP preview)
/// - Verifies Whiteboard pill, chat, breakouts, and clean Leave teardown.
#[test]
fn headless_gtk4_ui_bbb_40_livekit_media_e2e() {
    let Some(headless) = common::HeadlessDisplay::start() else {
        eprintln!("Skipping BBB 4.0 LiveKit UI E2E test: no headless display available");
        return;
    };

    let rt = tokio::runtime::Runtime::new().expect("tokio runtime");
    let server = rt
        .block_on(conflux_bbb::start_bbb_mock_server(
            SocketAddr::new(IpAddr::V4(Ipv4Addr::LOCALHOST), 0),
            conflux_bbb::BbbMockConfig {
                lobby_delay: Duration::from_millis(40),
                deny_lobby: false,
                moderator: true,
                include_initial_slide: true,
                mode: conflux_bbb::BbbMockServerMode::V4LiveKit,
                ..Default::default()
            },
        ))
        .expect("start BBB 4.0 LiveKit mock server");
    let url = server.greenlight_url();

    let bin = env!("CARGO_BIN_EXE_conflux");
    let output = headless
        .command(bin, &["--bbb-e2e-test", &url])
        .env("CONFLUX_FAKE_MEDIA", "1")
        .env("CONFLUX_BBB_TEST_LIVEKIT_MEDIA", "1")
        .output()
        .expect("failed to launch conflux --bbb-e2e-test (BBB 4.0 LiveKit)");

    server.shutdown();

    if !output.status.success() {
        panic!(
            "headless BBB 4.0 LiveKit UI E2E failed with {}\n--- stdout ---\n{}\n--- stderr ---\n{}",
            output.status,
            String::from_utf8_lossy(&output.stdout),
            String::from_utf8_lossy(&output.stderr),
        );
    }
}

/// Live headless GTK4 UI test drive against a real BigBlueButton 3.0/4.0 server
/// (e.g. `https://my.bigbluebutton.com/demo/<slug>/join`).
/// Run with: `CONFLUX_LIVE_BBB_URL=<url> cargo test -p conflux-ui --test ui_e2e headless_gtk4_ui_live_bbb_40_e2e -- --ignored --nocapture`
#[test]
#[ignore]
fn headless_gtk4_ui_live_bbb_40_e2e() {
    let url = std::env::var("CONFLUX_LIVE_BBB_URL").expect("set CONFLUX_LIVE_BBB_URL");
    let Some(headless) = common::HeadlessDisplay::start() else {
        panic!("neither xvfb-run nor gnome-shell --headless is available");
    };

    let snap_path = std::env::var("CONFLUX_BBB_SNAPSHOT")
        .map(std::path::PathBuf::from)
        .unwrap_or_else(|_| {
            std::path::PathBuf::from(env!("CARGO_MANIFEST_DIR"))
                .join("../../target/ui-snapshots/12_live_bbb4_real_server.png")
        });
    let _ = std::fs::remove_file(&snap_path);

    let bin = env!("CARGO_BIN_EXE_conflux");
    let output = headless
        .command(bin, &["--bbb-e2e-test", &url])
        .env("CONFLUX_FAKE_MEDIA", "1")
        .env("CONFLUX_BBB_VIEWER_ONLY", "1")
        .env("CONFLUX_BBB_SNAPSHOT", snap_path.to_string_lossy().as_ref())
        .output()
        .expect("failed to launch conflux --bbb-e2e-test against live BBB server");

    if !output.status.success() {
        panic!(
            "live BBB 4.0 UI E2E failed with {}\n--- stdout ---\n{}\n--- stderr ---\n{}",
            output.status,
            String::from_utf8_lossy(&output.stdout),
            String::from_utf8_lossy(&output.stderr),
        );
    }
    println!(
        "--- stdout ---\n{}",
        String::from_utf8_lossy(&output.stdout)
    );
    println!(
        "--- stderr ---\n{}",
        String::from_utf8_lossy(&output.stderr)
    );

    assert!(
        snap_path.exists() && std::fs::metadata(&snap_path).unwrap().len() > 10_000,
        "expected live BBB 4.0 UI snapshot at {}",
        snap_path.display()
    );
    println!("Live BBB 4.0 UI snapshot saved to {}", snap_path.display());
}

/// Scriptable headless GTK4 UI peer driven via `CONFLUX_BBB_UI_INTEROP_DIR` by
/// `docker/verify-conflux-ui-live.mjs` (`./docker/bbb-ctl.sh ui-live`).
/// Uses `common::HeadlessDisplay` (isolated headless Wayland or Xvfb + isolated D-Bus & config)
/// so zero visible windows or desktop notifications ever appear.
#[test]
#[ignore]
fn headless_gtk4_ui_live_bbb_interop_peer() {
    let url = std::env::var("CONFLUX_LIVE_BBB_URL").expect("set CONFLUX_LIVE_BBB_URL");
    let interop_dir =
        std::env::var("CONFLUX_BBB_UI_INTEROP_DIR").expect("set CONFLUX_BBB_UI_INTEROP_DIR");
    let Some(headless) = common::HeadlessDisplay::start() else {
        panic!("neither xvfb-run nor gnome-shell --headless is available");
    };

    let bin = env!("CARGO_BIN_EXE_conflux");
    let output = headless
        .command(bin, &["--bbb-e2e-test", &url])
        .env("CONFLUX_FAKE_MEDIA", "1")
        .env("CONFLUX_BBB_UI_INTEROP_DIR", &interop_dir)
        .output()
        .expect("failed to launch conflux --bbb-e2e-test in live UI interop mode");

    let _ = std::fs::write(
        std::path::Path::new(&interop_dir).join("conflux_stderr.log"),
        &output.stderr,
    );

    let _ = std::fs::write(
        std::path::Path::new(&interop_dir).join("conflux_stderr.log"),
        &output.stderr,
    );
    let _ = std::fs::write(
        std::path::Path::new(&interop_dir).join("conflux_stdout.log"),
        &output.stdout,
    );

    if !output.status.success() {
        panic!(
            "live BBB GTK4 UI interop peer failed with {}\n--- stdout ---\n{}\n--- stderr ---\n{}",
            output.status,
            String::from_utf8_lossy(&output.stdout),
            String::from_utf8_lossy(&output.stderr),
        );
    }
}

/// Real headless GTK4 UI E2E test for Standalone LiveKit (`livekit://` / `/rooms/...?token=...`):
/// - Verifies protocol auto-detection (`LiveKit`)
/// - Verifies capability-driven UI hides Breakouts, Polls, and Raise Hand
/// - Verifies live WebRTC Opus mic + VP8 webcam + PiP + synthetic Screen Share + speaker mute + clean Leave.
#[test]
fn headless_gtk4_ui_standalone_livekit_e2e() {
    let Some(headless) = common::HeadlessDisplay::start() else {
        eprintln!("Skipping Standalone LiveKit UI E2E test: no headless display available");
        return;
    };

    let rt = tokio::runtime::Runtime::new().expect("tokio runtime");
    let server = rt
        .block_on(conflux_livekit::start_livekit_mock_server(
            SocketAddr::new(IpAddr::V4(Ipv4Addr::LOCALHOST), 0),
            conflux_livekit::LiveKitMockConfig::default(),
        ))
        .expect("start LiveKit mock server");
    let url = server.meeting_url("conflux-standalone-jwt");

    let bin = env!("CARGO_BIN_EXE_conflux");
    let output = headless
        .command(bin, &["--bbb-e2e-test", &url])
        .env("CONFLUX_FAKE_MEDIA", "1")
        .env("CONFLUX_LIVEKIT_UI_E2E", "1")
        .output()
        .expect("failed to launch conflux for Standalone LiveKit UI E2E");

    server.shutdown();

    if !output.status.success() {
        panic!(
            "headless Standalone LiveKit UI E2E failed with {}\n--- stdout ---\n{}\n--- stderr ---\n{}",
            output.status,
            String::from_utf8_lossy(&output.stdout),
            String::from_utf8_lossy(&output.stderr),
        );
    }
}

/// Real Headless GTK4 UI Live E2E test against a REAL Docker Standalone LiveKit (`livekit:v1.13.11`)
/// server: spawns a concurrent pure-Rust `LiveKitBackend` peer streaming live Opus + VP8 into the
/// room while the actual headless GTK4 `conflux` binary joins, renders remote `gdk::Paintable`
/// video + decodes Opus audio, streams 3-layer Simulcast (`q`/`h`/`f`), exercises BWE suspension &
/// recovery, runs simultaneous Camera + 1280x720 Screen Share + ScreenShareAudio + Presenter
/// Companion, verifies capability-hidden controls (Chat, Whiteboard, Breakouts, Polls, Hand),
/// exercises DeepFilterNet3/RNNoise Audio DSP & Virtual Backgrounds, and leaves cleanly.
/// Run via: `./docker/bbb-ctl.sh livekit`
#[test]
#[ignore]
fn headless_gtk4_ui_live_standalone_livekit_e2e() {
    use conflux_core::livekit_backend::LiveKitBackend;
    use conflux_core::{MeetingBackend, WebRtcMediaCommand};
    use conflux_media::webrtc::SyntheticWebRtcProducer;

    let url_gtk = std::env::var("CONFLUX_LIVE_LK_URL_GTK").expect("set CONFLUX_LIVE_LK_URL_GTK");
    let url_peer = std::env::var("CONFLUX_LIVE_LK_URL_PEER").expect("set CONFLUX_LIVE_LK_URL_PEER");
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

    let peer_task = rt.spawn(async move {
        let mut peer = LiveKitBackend::new();
        peer.join(&url_peer, "Remote LiveKit Peer")
            .await
            .expect("Remote LiveKit peer join");
        let bridge = peer
            .start_webrtc_media()
            .await
            .expect("peer start_webrtc_media")
            .expect("peer media bridge");
        let _ = bridge
            .cmd_tx
            .send(WebRtcMediaCommand::SetMicMuted(false))
            .await;
        let _ = bridge
            .cmd_tx
            .send(WebRtcMediaCommand::SetCameraActive {
                active: true,
                width: 640,
                height: 480,
            })
            .await;
        let mut rx_audio_pkts = 0u64;
        let mut rx_video_frames = 0u64;
        let mut inbound = bridge.inbound_rx;
        let mut producer =
            SyntheticWebRtcProducer::start(bridge.outbound_tx, true, true, 640, 480, 20)
                .expect("start remote SyntheticWebRtcProducer");
        ready_peer_bg.notify_one();

        let wait_stop = stop_peer_bg.notified();
        tokio::pin!(wait_stop);
        loop {
            tokio::select! {
                _ = &mut wait_stop => break,
                Ok(sample) = inbound.recv() => {
                    if !sample.ended {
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
        let _ = peer.leave().await;
        (rx_audio_pkts, rx_video_frames)
    });

    rt.block_on(async {
        tokio::time::timeout(Duration::from_secs(15), ready_peer.notified())
            .await
            .expect("remote LiveKit peer did not become ready");
    });

    let bin = env!("CARGO_BIN_EXE_conflux");
    let mut cmd = headless.command(bin, &["--bbb-e2e-test", &url_gtk]);
    cmd.env("CONFLUX_FAKE_MEDIA", "1")
        .env("CONFLUX_LIVEKIT_UI_E2E", "1")
        .env("CONFLUX_EXPECT_REMOTE_LIVEKIT_AV", "1");
    if let Ok(ca) = std::env::var("SSL_CERT_FILE") {
        cmd.env("SSL_CERT_FILE", ca);
    }
    let output = cmd
        .output()
        .expect("failed to launch conflux for live Standalone LiveKit GTK4 UI E2E");

    stop_peer.notify_one();
    let (peer_rx_audio, peer_rx_video) = rt.block_on(peer_task).expect("peer task panicked");

    if !output.status.success() {
        panic!(
            "live Standalone LiveKit GTK4 UI E2E failed with {}\n--- stdout ---\n{}\n--- stderr ---\n{}",
            output.status,
            String::from_utf8_lossy(&output.stdout),
            String::from_utf8_lossy(&output.stderr),
        );
    }
    assert!(
        peer_rx_audio >= 20 && peer_rx_video >= 15,
        "Expected remote LiveKit peer to receive real Opus + VP8/ScreenShare from GTK4 UI (audio={peer_rx_audio}, video={peer_rx_video})"
    );
    println!(
        "[LIVEKIT-UI-LIVE] PASS: Headless GTK4 UI <-> Live Docker LiveKit bidirectional media verified (peer_rx_audio={peer_rx_audio}, peer_rx_video={peer_rx_video})!"
    );
}

/// Real live headless GTK4 UI E2E test against a running local Docker Jitsi Meet stack
/// (Prosody + Jicofo + JVB + Web, started via `./docker/jitsi-ctl.sh up`).
/// Spawns a live remote Conflux Jitsi peer streaming synthetic Opus + VP8 and launches the real
/// headless GTK4 desktop binary against `CONFLUX_LIVE_JITSI_URL`, proving bidirectional JVB
/// Opus + VP8 media, decoded remote GTK4 video tile, capability-driven UI, chat, raise hand,
/// and clean leave.
#[test]
#[ignore = "Requires live Docker Jitsi stack (run via ./docker/jitsi-ctl.sh test)"]
fn headless_gtk4_ui_live_jitsi_e2e() {
    use conflux_core::jitsi_backend::JitsiBackend;
    use conflux_core::{ConferenceEvent, MeetingBackend, WebRtcMediaCommand};
    use conflux_media::webrtc::SyntheticWebRtcProducer;

    let url = std::env::var("CONFLUX_LIVE_JITSI_URL").unwrap_or_else(|_| {
        format!(
            "https://localhost:8444/conflux-jitsi-ui-{}",
            chrono::Utc::now().timestamp_millis()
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
        let bridge = peer
            .start_webrtc_media()
            .await
            .expect("peer start_webrtc_media")
            .expect("peer media bridge");
        let _ = bridge
            .cmd_tx
            .send(WebRtcMediaCommand::SetMicMuted(false))
            .await;
        let _ = bridge
            .cmd_tx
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
                    if !sample.ended {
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
            chrono::Utc::now().timestamp_millis()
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
        let _ = bridge
            .cmd_tx
            .send(WebRtcMediaCommand::SetMicMuted(false))
            .await;
        let _ = bridge
            .cmd_tx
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
                    if !sample.ended {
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
