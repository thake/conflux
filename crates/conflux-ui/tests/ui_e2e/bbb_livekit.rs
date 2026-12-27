use super::*;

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

fn run_headless_gtk4_interop_peer(url: &str, interop_dir: &str) {
    let Some(headless) = common::HeadlessDisplay::start() else {
        panic!("neither xvfb-run nor gnome-shell --headless is available");
    };

    let bin = env!("CARGO_BIN_EXE_conflux");
    let mut cmd = headless.command(bin, &["--bbb-e2e-test", url]);
    cmd.env("CONFLUX_FAKE_MEDIA", "1")
        .env("CONFLUX_INTEROP_DIR", interop_dir)
        .env("CONFLUX_BBB_UI_INTEROP_DIR", interop_dir);
    for passthrough in [
        "CONFLUX_INTEROP_DISPLAY_NAME",
        "CONFLUX_SKIP_PROBE",
        "SSL_CERT_FILE",
    ] {
        if let Ok(val) = std::env::var(passthrough) {
            cmd.env(passthrough, val);
        }
    }
    let output = cmd
        .output()
        .expect("failed to launch conflux --bbb-e2e-test in live UI interop mode");

    let _ = std::fs::write(
        std::path::Path::new(interop_dir).join("conflux_stderr.log"),
        &output.stderr,
    );
    let _ = std::fs::write(
        std::path::Path::new(interop_dir).join("conflux_stdout.log"),
        &output.stdout,
    );

    if !output.status.success() {
        panic!(
            "live GTK4 UI interop peer failed with {}\n--- stdout ---\n{}\n--- stderr ---\n{}",
            output.status,
            String::from_utf8_lossy(&output.stdout),
            String::from_utf8_lossy(&output.stderr),
        );
    }
}

/// Protocol-neutral scriptable headless GTK4 UI peer driven via `CONFLUX_INTEROP_URL` and
/// `CONFLUX_INTEROP_DIR` (with legacy `CONFLUX_LIVE_BBB_URL` / `CONFLUX_BBB_UI_INTEROP_DIR`
/// fallbacks). Uses `common::HeadlessDisplay` (isolated headless Wayland or Xvfb + isolated
/// D-Bus & config) so zero visible windows or desktop notifications ever appear.
#[test]
#[ignore]
fn headless_gtk4_ui_interop_peer() {
    let url = std::env::var("CONFLUX_INTEROP_URL")
        .or_else(|_| std::env::var("CONFLUX_LIVE_BBB_URL"))
        .expect("set CONFLUX_INTEROP_URL (or CONFLUX_LIVE_BBB_URL)");
    let interop_dir = std::env::var("CONFLUX_INTEROP_DIR")
        .or_else(|_| std::env::var("CONFLUX_BBB_UI_INTEROP_DIR"))
        .expect("set CONFLUX_INTEROP_DIR (or CONFLUX_BBB_UI_INTEROP_DIR)");
    run_headless_gtk4_interop_peer(&url, &interop_dir);
}

/// Backward-compatible alias for [`headless_gtk4_ui_interop_peer`] used by
/// `docker/verify-conflux-ui-live.mjs` (`./docker/bbb-ctl.sh ui-live`).
#[test]
#[ignore]
fn headless_gtk4_ui_live_bbb_interop_peer() {
    let url = std::env::var("CONFLUX_LIVE_BBB_URL")
        .or_else(|_| std::env::var("CONFLUX_INTEROP_URL"))
        .expect("set CONFLUX_LIVE_BBB_URL");
    let interop_dir = std::env::var("CONFLUX_BBB_UI_INTEROP_DIR")
        .or_else(|_| std::env::var("CONFLUX_INTEROP_DIR"))
        .expect("set CONFLUX_BBB_UI_INTEROP_DIR");
    run_headless_gtk4_interop_peer(&url, &interop_dir);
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
