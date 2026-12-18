mod common;

use conflux_core::{activate_av_bridges, start_av_negotiation};
use conflux_media::{SrtpAudioTransport, SrtpEndpointConfig, SrtpVideoReceiver, SrtpVideoSender};
use conflux_sfb::{MeetingClient, MeetingEvent, MeetingState, SrtpKeyMaterial};
use conflux_sfb_mock::{start_mock_server, MockServerConfig};
use std::collections::HashMap;
use std::net::{IpAddr, Ipv4Addr, SocketAddr};
use std::sync::Arc;
use std::time::Duration;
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
        eprintln!("Skipping headless UI E2E test: neither xvfb-run nor gnome-shell --headless is available");
        return;
    };

    let rt = tokio::runtime::Runtime::new().expect("tokio runtime");
    let server = rt
        .block_on(start_mock_server(
            SocketAddr::new(IpAddr::V4(Ipv4Addr::LOCALHOST), 0),
            MockServerConfig {
                lobby_admit_delay: Duration::from_millis(200),
                server_fqdn: "mock-sfb2019.local".into(),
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
        eprintln!("Skipping headless multi-stream media E2E test: neither xvfb-run nor gnome-shell --headless is available");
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
            },
        ))
        .expect("start mock SfB server");
    let meeting_url = server.sample_meeting_url();

    let stop_peer = Arc::new(Notify::new());
    let stop_peer_task = Arc::clone(&stop_peer);
    let peer_url = meeting_url.clone();

    let peer_handle = rt.spawn(async move {
        let client = Arc::new(Mutex::new(MeetingClient::new().expect("peer MeetingClient")));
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
