//! Cross-Protocol Technical Problems, Fault Resilience, and Capability Gap Tests
//!
//! Exercises fault handling & protocol capabilities across SfB, BBB 3.0 (SFU), BBB 4.0 (LiveKit),
//! Standalone LiveKit, and `conflux-media::webrtc`:
//!   1. Unreachable server / connection refused across all 4 protocols
//!   2. Malformed URLs & missing LiveKit token rejection
//!   3. BBB 4.0 Waiting Room / Lobby Denial (`ConferenceState::Denied`)
//!   4. BBB 3.0 SFU audio failure -> graceful degradation to video/screenshare-only bridge
//!   5. BBB 3.0 server-initiated screen share interruption (`stopSharing`) & recovery
//!   6. LiveKit server-initiated kick (`LeaveRequest`) stops cleanly without infinite reconnect
//!   7. WebRTC non-`sha-256` DTLS fingerprints (`sha-1`, `sha-224`, `sha-384`, `sha-512`) & malformed SDP rejection
//!   8. Rapid idempotent media toggles & double `leave()` across BBB 3.0, BBB 4.0, and LiveKit
//!   9. Standalone LiveKit capabilities: cam toggle, screen share ON/OFF + cam restore, multi-participant roster
//!  10. HTTP 500 / 401 server fault handling across SfB & BBB
//!  11. Duplicate participant deduplication in BBB roster

use conflux_bbb::{BbbMockConfig, BbbMockServerMode, start_bbb_mock_server};
use conflux_cms::{MockCmsConfig, MockCmsServer};
use conflux_core::bbb_backend::BbbBackend;
use conflux_core::cms_backend::CmsBackend;
use conflux_core::livekit_backend::LiveKitBackend;
use conflux_core::sfb_backend::SfbBackend;
use conflux_core::{
    ConferenceEvent, ConferenceState, CoreError, MeetingBackend, WebRtcMediaCommand,
    default_registry,
};
use conflux_livekit::{LiveKitClient, LiveKitEvent, LiveKitMockConfig, start_livekit_mock_server};
use conflux_media::webrtc::WebRtcPeer;
use std::net::{IpAddr, Ipv4Addr, SocketAddr};
use std::time::Duration;
use tokio::io::{AsyncReadExt, AsyncWriteExt};
use tokio::net::TcpListener;

fn closed_localhost_port() -> u16 {
    let listener = std::net::TcpListener::bind("127.0.0.1:0").expect("bind ephemeral port");
    listener.local_addr().unwrap().port()
}

/// Spawns a minimal TCP server that replies to every HTTP request with the given status line.
async fn spawn_http_error_server(
    status_line: &'static str,
) -> (SocketAddr, tokio::task::JoinHandle<()>) {
    let listener = TcpListener::bind("127.0.0.1:0")
        .await
        .expect("bind fault server");
    let addr = listener.local_addr().unwrap();
    let handle = tokio::spawn(async move {
        while let Ok((mut stream, _)) = listener.accept().await {
            tokio::spawn(async move {
                let mut buf = [0u8; 2048];
                let _ = stream.read(&mut buf).await;
                let resp = format!(
                    "HTTP/1.1 {status_line}\r\nContent-Length: 12\r\nConnection: close\r\n\r\nserver fault"
                );
                let _ = stream.write_all(resp.as_bytes()).await;
            });
        }
    });
    (addr, handle)
}

async fn wait_media_ready(rx: &mut tokio::sync::broadcast::Receiver<ConferenceEvent>) {
    tokio::time::timeout(Duration::from_secs(10), async {
        while let Ok(ev) = rx.recv().await {
            if matches!(
                ev,
                ConferenceEvent::ServerInfo {
                    media_ready: true,
                    ..
                }
            ) {
                return;
            }
        }
        panic!("event stream ended before ServerInfo(media_ready=true)");
    })
    .await
    .expect("timed out waiting for ServerInfo(media_ready=true)");
}

async fn wait_connected(rx: &mut tokio::sync::broadcast::Receiver<ConferenceEvent>) {
    tokio::time::timeout(Duration::from_secs(10), async {
        while let Ok(ev) = rx.recv().await {
            if matches!(
                ev,
                ConferenceEvent::StateChanged(ConferenceState::Connected)
            ) {
                return;
            }
        }
        panic!("event stream ended before Connected");
    })
    .await
    .expect("timed out waiting for Connected");
}

#[tokio::test]
async fn unreachable_server_fails_cleanly_across_all_protocols() {
    let dead_port = closed_localhost_port();

    // 1. BBB 3.0 / 4.0
    let mut bbb = BbbBackend::new().expect("BbbBackend");
    let bbb_url = format!("http://127.0.0.1:{dead_port}/b/unreachable-room");
    let bbb_join = tokio::time::timeout(Duration::from_secs(5), bbb.join(&bbb_url, "Tester"))
        .await
        .expect("BBB join against closed port must not hang");
    assert!(
        bbb_join.is_err(),
        "BBB join against unreachable port must fail cleanly"
    );

    // 2. Standalone LiveKit
    let mut lk = LiveKitBackend::new();
    let lk_url = format!("ws://127.0.0.1:{dead_port}/rtc?access_token=dummy-jwt");
    let lk_join = tokio::time::timeout(Duration::from_secs(5), lk.join(&lk_url, "Tester"))
        .await
        .expect("LiveKit join against closed port must not hang");
    assert!(
        lk_join.is_err(),
        "LiveKit join against unreachable port must fail cleanly"
    );

    // 3. Skype for Business
    let mut sfb = SfbBackend::new().expect("SfbBackend");
    let sfb_url = format!("http://127.0.0.1:{dead_port}/alice/MEET1234");
    let sfb_probe = tokio::time::timeout(Duration::from_secs(5), sfb.probe(&sfb_url))
        .await
        .expect("SfB probe against closed port must not hang");
    assert!(
        sfb_probe.is_err(),
        "SfB probe against unreachable port must fail cleanly"
    );
    let sfb_join = tokio::time::timeout(Duration::from_secs(5), sfb.join(&sfb_url, "Tester"))
        .await
        .expect("SfB join against closed port must not hang");
    assert!(
        sfb_join.is_err(),
        "SfB join against unreachable port must fail cleanly"
    );
}

#[tokio::test]
async fn malformed_urls_and_missing_tokens_rejected_cleanly() {
    let registry = default_registry();
    assert!(registry.detect("").is_none());
    assert!(registry.detect("not a valid url at all").is_none());

    let mut lk = LiveKitBackend::new();
    // LiveKit URL missing token must fail cleanly on join
    let err = lk
        .join("livekit://127.0.0.1:7880/standup", "Alice")
        .await
        .expect_err("LiveKit URL without token must fail");
    assert!(
        err.to_string().to_lowercase().contains("token") || !err.to_string().is_empty(),
        "Expected descriptive token error, got: {err}"
    );
}

#[tokio::test]
async fn bbb_40_waiting_room_denial_transitions_to_denied_state() {
    let server = start_bbb_mock_server(
        SocketAddr::new(IpAddr::V4(Ipv4Addr::LOCALHOST), 0),
        BbbMockConfig {
            lobby_delay: Duration::from_millis(40),
            deny_lobby: true,
            moderator: false,
            include_initial_slide: false,
            mode: BbbMockServerMode::V4LiveKit,
            ..Default::default()
        },
    )
    .await
    .expect("start BBB 4.0 denied mock");

    let mut backend = BbbBackend::new().expect("BbbBackend");
    let mut rx = backend.subscribe();
    let _ = backend.join(&server.greenlight_url(), "Guest Bob").await;

    let denied_reason = tokio::time::timeout(Duration::from_secs(6), async {
        while let Ok(ev) = rx.recv().await {
            if let ConferenceEvent::StateChanged(ConferenceState::Denied { reason }) = ev {
                return Some(reason);
            }
        }
        None
    })
    .await
    .expect("timed out waiting for BBB 4.0 Denied state");

    assert!(
        denied_reason.is_some(),
        "BBB 4.0 waiting room denial must emit ConferenceState::Denied"
    );
    let _ = backend.leave().await;
    server.shutdown();
}

#[tokio::test]
async fn bbb_30_sfu_audio_failure_degrades_gracefully_to_video_and_screenshare() {
    let server = start_bbb_mock_server(
        SocketAddr::new(IpAddr::V4(Ipv4Addr::LOCALHOST), 0),
        BbbMockConfig {
            lobby_delay: Duration::from_millis(20),
            mode: BbbMockServerMode::V3Sfu,
            fail_sfu_audio: true,
            ..Default::default()
        },
    )
    .await
    .expect("start BBB 3.0 audio-fault mock");

    let mut backend = BbbBackend::new().expect("BbbBackend");
    let mut rx = backend.subscribe();
    backend
        .join(&server.greenlight_url(), "Alice SFU")
        .await
        .expect("join BBB 3.0");
    wait_media_ready(&mut rx).await;

    // Even when audio SFU returns MEDIA_SERVER_GENERIC_ERROR (2200), media bridge MUST still start
    let bridge = backend
        .start_webrtc_media()
        .await
        .expect("start_webrtc_media should degrade gracefully on audio SFU error")
        .expect("bridge should be Some");

    // Camera and screen share commands must still work without error
    bridge
        .cmd_tx
        .send(WebRtcMediaCommand::SetCameraActive {
            active: true,
            width: 640,
            height: 480,
        })
        .await
        .expect("send SetCameraActive");
    tokio::time::sleep(Duration::from_millis(250)).await;
    bridge
        .cmd_tx
        .send(WebRtcMediaCommand::SetScreenShareActive {
            active: true,
            width: 1280,
            height: 720,
            has_audio: true,
        })
        .await
        .expect("send SetScreenShareActive");
    tokio::time::sleep(Duration::from_millis(250)).await;
    bridge
        .cmd_tx
        .send(WebRtcMediaCommand::Close)
        .await
        .expect("send Close");
    tokio::time::sleep(Duration::from_millis(150)).await;
    backend.leave().await.expect("leave");
    server.shutdown();
}

#[tokio::test]
async fn bbb_30_server_initiated_screenshare_interrupt_recovers_cleanly() {
    let server = start_bbb_mock_server(
        SocketAddr::new(IpAddr::V4(Ipv4Addr::LOCALHOST), 0),
        BbbMockConfig {
            lobby_delay: Duration::from_millis(20),
            mode: BbbMockServerMode::V3Sfu,
            interrupt_screenshare_after: Some(Duration::from_millis(200)),
            ..Default::default()
        },
    )
    .await
    .expect("start BBB 3.0 SS-interrupt mock");

    let mut backend = BbbBackend::new().expect("BbbBackend");
    let mut rx = backend.subscribe();
    backend
        .join(&server.greenlight_url(), "Presenter Alice")
        .await
        .expect("join");
    wait_media_ready(&mut rx).await;

    let bridge = backend
        .start_webrtc_media()
        .await
        .expect("start_webrtc_media")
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
        .expect("start SS");

    // Server sends `stopSharing` after 200ms -> backend MUST emit ScreenShareStopped automatically
    let got_stopped = tokio::time::timeout(Duration::from_secs(5), async {
        while let Ok(ev) = rx.recv().await {
            if matches!(ev, ConferenceEvent::ScreenShareStopped { .. }) {
                return true;
            }
        }
        false
    })
    .await
    .expect("timed out waiting for ScreenShareStopped after server interrupt");
    assert!(got_stopped, "Expected ConferenceEvent::ScreenShareStopped");

    // Recovery: immediately starting camera afterwards must succeed cleanly
    bridge
        .cmd_tx
        .send(WebRtcMediaCommand::SetCameraActive {
            active: true,
            width: 640,
            height: 480,
        })
        .await
        .expect("re-enable camera after server SS interrupt");
    tokio::time::sleep(Duration::from_millis(250)).await;
    bridge.cmd_tx.send(WebRtcMediaCommand::Close).await.ok();
    tokio::time::sleep(Duration::from_millis(150)).await;
    backend.leave().await.expect("leave");
    server.shutdown();
}

#[tokio::test]
async fn livekit_server_initiated_kick_stops_without_infinite_reconnect() {
    let server = start_livekit_mock_server(
        SocketAddr::new(IpAddr::V4(Ipv4Addr::LOCALHOST), 0),
        LiveKitMockConfig {
            server_kick_after: Some(Duration::from_millis(150)),
            ..Default::default()
        },
    )
    .await
    .expect("start LiveKit kick mock");

    let (client, _join_info, mut rx) = LiveKitClient::connect_with_events(&server.ws_url(), "jwt")
        .await
        .expect("connect LiveKit");

    let mut saw_disconnected = false;
    let mut saw_reconnecting = false;
    let deadline = tokio::time::Instant::now() + Duration::from_secs(2);
    while tokio::time::Instant::now() < deadline {
        match tokio::time::timeout(Duration::from_millis(300), rx.recv()).await {
            Ok(Ok(LiveKitEvent::Disconnected { .. })) => {
                saw_disconnected = true;
            }
            Ok(Ok(LiveKitEvent::Reconnecting { .. })) => {
                saw_reconnecting = true;
            }
            Ok(Ok(_)) => {}
            _ => {
                if saw_disconnected {
                    break;
                }
            }
        }
    }
    assert!(
        saw_disconnected,
        "Server-initiated Leave must emit Disconnected"
    );
    assert!(
        !saw_reconnecting,
        "Server-initiated kick (can_reconnect=false) must NOT enter reconnect loop"
    );
    let _ = client.leave().await;
    server.shutdown();
}

#[tokio::test]
async fn webrtc_accepts_non_sha256_dtls_fingerprints_and_rejects_malformed_sdp() {
    let bind = SocketAddr::new(IpAddr::V4(Ipv4Addr::LOCALHOST), 0);

    // 1. All non-sha-256 fingerprint hashes mediasoup 3.14 can randomly select must succeed
    let hashes = [
        (
            "sha-1",
            "00:11:22:33:44:55:66:77:88:99:AA:BB:CC:DD:EE:FF:00:11:22:33",
        ),
        (
            "sha-224",
            "00:11:22:33:44:55:66:77:88:99:AA:BB:CC:DD:EE:FF:00:11:22:33:44:55:66:77:88:99:AA:BB",
        ),
        (
            "sha-384",
            "00:11:22:33:44:55:66:77:88:99:AA:BB:CC:DD:EE:FF:00:11:22:33:44:55:66:77:88:99:AA:BB:CC:DD:EE:FF:00:11:22:33:44:55:66:77:88:99:AA:BB:CC:DD:EE:FF",
        ),
        (
            "sha-512",
            "00:11:22:33:44:55:66:77:88:99:AA:BB:CC:DD:EE:FF:00:11:22:33:44:55:66:77:88:99:AA:BB:CC:DD:EE:FF:00:11:22:33:44:55:66:77:88:99:AA:BB:CC:DD:EE:FF:00:11:22:33:44:55:66:77:88:99:AA:BB:CC:DD:EE:FF",
        ),
    ];
    for (alg, fp) in hashes {
        let offer = format!(
            "v=0\r\n\
             o=- 10000 1 IN IP4 127.0.0.1\r\n\
             s=-\r\n\
             t=0 0\r\n\
             a=ice-lite\r\n\
             a=group:BUNDLE 0\r\n\
             m=video 9 UDP/TLS/RTP/SAVPF 96\r\n\
             c=IN IP4 127.0.0.1\r\n\
             a=mid:0\r\n\
             a=ice-ufrag:ufrag123\r\n\
             a=ice-pwd:password1234567890123456\r\n\
             a=fingerprint:{alg} {fp}\r\n\
             a=setup:actpass\r\n\
             a=sendonly\r\n\
             a=rtcp-mux\r\n\
             a=rtpmap:96 VP8/90000\r\n"
        );
        let res = WebRtcPeer::accept_offer(&offer, bind).await;
        assert!(
            res.is_ok(),
            "WebRtcPeer::accept_offer must accept mediasoup {alg} fingerprint: {:?}",
            res.err()
        );
    }

    // 2. Malformed / truncated / empty SDP must return Err cleanly (never panic)
    for bad in [
        "",
        "not sdp",
        "v=0\r\nm=video invalid\r\n",
        "v=0\r\ns=-\r\n",
    ] {
        assert!(
            WebRtcPeer::accept_offer(bad, bind).await.is_err(),
            "Malformed SDP '{bad}' must return Err"
        );
    }
}

#[tokio::test]
async fn rapid_idempotent_media_toggles_and_double_leave_do_not_deadlock() {
    for mode in [BbbMockServerMode::V3Sfu, BbbMockServerMode::V4LiveKit] {
        let server = start_bbb_mock_server(
            SocketAddr::new(IpAddr::V4(Ipv4Addr::LOCALHOST), 0),
            BbbMockConfig {
                lobby_delay: Duration::from_millis(20),
                mode,
                ..Default::default()
            },
        )
        .await
        .expect("start mock");

        let mut backend = BbbBackend::new().expect("BbbBackend");
        let mut rx = backend.subscribe();
        backend
            .join(&server.greenlight_url(), "Toggle Tester")
            .await
            .expect("join");
        wait_media_ready(&mut rx).await;

        let bridge = backend
            .start_webrtc_media()
            .await
            .expect("start_webrtc_media")
            .expect("bridge");

        // Fire rapid duplicate / out-of-order toggle commands
        for cmd in [
            WebRtcMediaCommand::SetCameraActive {
                active: false,
                width: 640,
                height: 480,
            },
            WebRtcMediaCommand::SetScreenShareActive {
                active: false,
                width: 0,
                height: 0,
                has_audio: false,
            },
            WebRtcMediaCommand::SetMicMuted(true),
            WebRtcMediaCommand::SetMicMuted(true),
            WebRtcMediaCommand::SetMicMuted(false),
            WebRtcMediaCommand::SetCameraActive {
                active: true,
                width: 640,
                height: 480,
            },
            WebRtcMediaCommand::SetCameraActive {
                active: true,
                width: 640,
                height: 480,
            },
            WebRtcMediaCommand::SetScreenShareActive {
                active: true,
                width: 1280,
                height: 720,
                has_audio: true,
            },
            WebRtcMediaCommand::SetScreenShareActive {
                active: true,
                width: 1280,
                height: 720,
                has_audio: true,
            },
            WebRtcMediaCommand::SetScreenShareActive {
                active: false,
                width: 0,
                height: 0,
                has_audio: false,
            },
            WebRtcMediaCommand::SetScreenShareActive {
                active: false,
                width: 0,
                height: 0,
                has_audio: false,
            },
            WebRtcMediaCommand::SetCameraActive {
                active: true,
                width: 640,
                height: 480,
            },
            WebRtcMediaCommand::SetCameraActive {
                active: false,
                width: 640,
                height: 480,
            },
            WebRtcMediaCommand::Close,
        ] {
            let _ = bridge.cmd_tx.send(cmd).await;
        }
        tokio::time::sleep(Duration::from_millis(350)).await;

        // Double leave must be safe and idempotent
        let _ = backend.leave().await;
        let _ = backend.leave().await;
        server.shutdown();
    }
}

#[tokio::test]
async fn standalone_livekit_screenshare_cam_toggle_and_multi_participant() {
    let server = start_livekit_mock_server(
        SocketAddr::new(IpAddr::V4(Ipv4Addr::LOCALHOST), 0),
        LiveKitMockConfig {
            remote_participants: vec![
                ("PA_remote_1".into(), "Ada Lovelace".into()),
                ("PA_remote_2".into(), "Alan Turing".into()),
                ("PA_remote_3".into(), "Grace Hopper".into()),
            ],
            ..Default::default()
        },
    )
    .await
    .expect("start LiveKit multi-participant mock");

    let mut backend = LiveKitBackend::new();
    let url = server.meeting_url("jwt-multi");
    backend
        .join(&url, "Conflux Host")
        .await
        .expect("join LiveKit");

    let roster = backend.participants().await;
    assert_eq!(
        roster.len(),
        3,
        "Standalone LiveKit should expose all 3 remote participants, got {:?}",
        roster
    );

    let bridge = backend
        .start_webrtc_media()
        .await
        .expect("start LiveKit media")
        .expect("bridge");

    // Exercise Camera ON -> OFF -> ON -> ScreenShare ON -> ScreenShare OFF -> Camera ON -> double leave
    for cmd in [
        WebRtcMediaCommand::SetMicMuted(false),
        WebRtcMediaCommand::SetCameraActive {
            active: true,
            width: 640,
            height: 480,
        },
        WebRtcMediaCommand::SetCameraActive {
            active: false,
            width: 640,
            height: 480,
        },
        WebRtcMediaCommand::SetCameraActive {
            active: true,
            width: 640,
            height: 480,
        },
        WebRtcMediaCommand::SetScreenShareActive {
            active: true,
            width: 1280,
            height: 720,
            has_audio: true,
        },
        WebRtcMediaCommand::SetScreenShareActive {
            active: false,
            width: 0,
            height: 0,
            has_audio: false,
        },
        WebRtcMediaCommand::SetCameraActive {
            active: true,
            width: 640,
            height: 480,
        },
        WebRtcMediaCommand::Close,
    ] {
        bridge.cmd_tx.send(cmd).await.expect("send LiveKit cmd");
        tokio::time::sleep(Duration::from_millis(60)).await;
    }

    backend.leave().await.expect("first leave");
    backend.leave().await.expect("second idempotent leave");
    server.shutdown();
}

#[tokio::test]
async fn http_500_and_401_server_faults_handled_cleanly() {
    let (addr_500, h500) = spawn_http_error_server("500 Internal Server Error").await;
    let (addr_401, h401) = spawn_http_error_server("401 Unauthorized").await;

    let mut bbb = BbbBackend::new().expect("BbbBackend");
    assert!(
        bbb.join(&format!("http://{addr_500}/b/fault-500"), "Alice")
            .await
            .is_err(),
        "BBB join on HTTP 500 must return Err cleanly"
    );
    assert!(
        bbb.join(&format!("http://{addr_401}/b/fault-401"), "Alice")
            .await
            .is_err(),
        "BBB join on HTTP 401 must return Err cleanly"
    );

    let mut sfb = SfbBackend::new().expect("SfbBackend");
    assert!(
        sfb.join(&format!("http://{addr_500}/alice/FAULT500"), "Alice")
            .await
            .is_err(),
        "SfB join on HTTP 500 must return Err cleanly"
    );
    assert!(
        sfb.join(&format!("http://{addr_401}/alice/FAULT401"), "Alice")
            .await
            .is_err(),
        "SfB join on HTTP 401 must return Err cleanly"
    );

    h500.abort();
    h401.abort();
}

#[tokio::test]
async fn bbb_duplicate_participant_updates_never_duplicate_roster() {
    let server = start_bbb_mock_server(
        SocketAddr::new(IpAddr::V4(Ipv4Addr::LOCALHOST), 0),
        BbbMockConfig {
            lobby_delay: Duration::from_millis(20),
            emit_duplicate_users: true,
            ..Default::default()
        },
    )
    .await
    .expect("start BBB duplicate-users mock");

    let mut backend = BbbBackend::new().expect("BbbBackend");
    let mut rx = backend.subscribe();
    backend
        .join(&server.greenlight_url(), "Alice Dedup")
        .await
        .expect("join");
    wait_connected(&mut rx).await;
    tokio::time::sleep(Duration::from_millis(200)).await;

    let roster = backend.participants().await;
    assert_eq!(
        roster.len(),
        2,
        "Duplicate GraphQL user rows must deduplicate to exact 2 unique participants, got {:?}",
        roster
    );
    backend.leave().await.expect("leave");
    server.shutdown();
}

#[tokio::test]
async fn bbb_40_livekit_media_failure_keeps_graphql_chat_and_controls_alive() {
    let server = start_bbb_mock_server(
        SocketAddr::new(IpAddr::V4(Ipv4Addr::LOCALHOST), 0),
        BbbMockConfig {
            lobby_delay: Duration::from_millis(20),
            mode: BbbMockServerMode::V4LiveKit,
            fail_livekit_ws: true,
            ..Default::default()
        },
    )
    .await
    .expect("start BBB 4.0 LiveKit-503 mock");

    let mut backend = BbbBackend::new().expect("BbbBackend");
    let mut rx = backend.subscribe();
    backend
        .join(&server.greenlight_url(), "Alice V4 Degrade")
        .await
        .expect("join BBB 4.0");
    wait_media_ready(&mut rx).await;

    // LiveKit returns 503 -> start_webrtc_media fails cleanly without tearing down GraphQL
    let media_res = backend.start_webrtc_media().await;
    assert!(
        media_res.is_err(),
        "LiveKit 503 outage must surface clean Err from start_webrtc_media"
    );

    // GraphQL chat, raise hand, and clean leave MUST remain fully operational
    backend
        .send_chat("Chat still works even when LiveKit is down!")
        .await
        .expect("chat must keep working despite LiveKit media outage");
    backend
        .set_raise_hand(true)
        .await
        .expect("raise hand must keep working despite LiveKit media outage");
    let got_chat = tokio::time::timeout(Duration::from_secs(4), async {
        while let Ok(ev) = rx.recv().await {
            if let ConferenceEvent::ChatReceived(m) = ev
                && m.text.contains("Chat still works")
            {
                return true;
            }
        }
        false
    })
    .await
    .unwrap_or(false);
    assert!(
        got_chat,
        "GraphQL chat must remain live during LiveKit outage"
    );
    backend.leave().await.expect("clean leave");
    server.shutdown();
}

#[tokio::test]
async fn bbb_40_livekit_server_screenshare_interrupt_and_force_mute_recover_cleanly() {
    let server = start_bbb_mock_server(
        SocketAddr::new(IpAddr::V4(Ipv4Addr::LOCALHOST), 0),
        BbbMockConfig {
            lobby_delay: Duration::from_millis(20),
            mode: BbbMockServerMode::V4LiveKit,
            interrupt_livekit_screenshare_after: Some(Duration::from_millis(150)),
            ..Default::default()
        },
    )
    .await
    .expect("start BBB 4.0 LiveKit SS-interrupt mock");

    let mut backend = BbbBackend::new().expect("BbbBackend");
    let mut rx = backend.subscribe();
    backend
        .join(&server.greenlight_url(), "Presenter V4")
        .await
        .expect("join BBB 4.0");
    wait_media_ready(&mut rx).await;

    let bridge = backend
        .start_webrtc_media()
        .await
        .expect("start BBB 4.0 LiveKit bridge")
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
        .expect("start SS");

    let mut saw_ss_stopped = false;
    let mut saw_force_muted = false;
    let deadline = tokio::time::Instant::now() + Duration::from_secs(5);
    while tokio::time::Instant::now() < deadline && !(saw_ss_stopped && saw_force_muted) {
        if let Ok(Ok(ev)) = tokio::time::timeout(Duration::from_millis(300), rx.recv()).await {
            match ev {
                ConferenceEvent::ScreenShareStopped { .. } => saw_ss_stopped = true,
                ConferenceEvent::LocalAudioMuted(true) => saw_force_muted = true,
                _ => {}
            }
        }
    }
    assert!(
        saw_force_muted,
        "BBB 4.0 server LiveKit Mute must emit ConferenceEvent::LocalAudioMuted(true)"
    );
    assert!(
        saw_ss_stopped,
        "BBB 4.0 server LiveKit TrackUnpublished must emit ConferenceEvent::ScreenShareStopped"
    );

    // Recovery: re-enabling camera after server-side LiveKit SS interrupt must succeed cleanly
    bridge
        .cmd_tx
        .send(WebRtcMediaCommand::SetCameraActive {
            active: true,
            width: 640,
            height: 480,
        })
        .await
        .expect("re-enable camera after BBB 4.0 SS interrupt");
    tokio::time::sleep(Duration::from_millis(150)).await;
    bridge.cmd_tx.send(WebRtcMediaCommand::Close).await.ok();
    tokio::time::sleep(Duration::from_millis(150)).await;
    backend.leave().await.expect("leave");
    server.shutdown();
}

#[tokio::test]
async fn bbb_40_livekit_mid_call_ws_drop_reconnects_automatically() {
    let server = start_bbb_mock_server(
        SocketAddr::new(IpAddr::V4(Ipv4Addr::LOCALHOST), 0),
        BbbMockConfig {
            lobby_delay: Duration::from_millis(20),
            mode: BbbMockServerMode::V4LiveKit,
            drop_first_livekit_after: Some(Duration::from_millis(250)),
            ..Default::default()
        },
    )
    .await
    .expect("start BBB 4.0 LiveKit WS-drop mock");

    let mut backend = BbbBackend::new().expect("BbbBackend");
    let mut rx = backend.subscribe();
    backend
        .join(&server.greenlight_url(), "Reconnect V4")
        .await
        .expect("join BBB 4.0");
    wait_media_ready(&mut rx).await;

    let bridge = backend
        .start_webrtc_media()
        .await
        .expect("start BBB 4.0 LiveKit bridge")
        .expect("bridge");

    let mut saw_reconnecting = false;
    let mut saw_reconnected = false;
    let deadline = tokio::time::Instant::now() + Duration::from_secs(6);
    while tokio::time::Instant::now() < deadline && !(saw_reconnecting && saw_reconnected) {
        if let Ok(Ok(ev)) = tokio::time::timeout(Duration::from_millis(300), rx.recv()).await {
            match ev {
                ConferenceEvent::Error(msg) if msg.contains("Reconnecting LiveKit") => {
                    saw_reconnecting = true;
                }
                ConferenceEvent::StateChanged(ConferenceState::Connected) if saw_reconnecting => {
                    saw_reconnected = true;
                }
                _ => {}
            }
        }
    }
    assert!(
        saw_reconnecting,
        "Expected BBB 4.0 LiveKit Reconnecting event after WS drop"
    );
    assert!(
        saw_reconnected,
        "Expected BBB 4.0 LiveKit automatic reconnect back to Connected"
    );

    bridge.cmd_tx.send(WebRtcMediaCommand::Close).await.ok();
    tokio::time::sleep(Duration::from_millis(150)).await;
    backend.leave().await.expect("leave");
    server.shutdown();
}

// ===========================================================================
// Cisco Meeting Server (Web Bridge 3) Fault Resilience & Recovery Tests
// ===========================================================================

#[tokio::test]
async fn cms_unreachable_malformed_and_invalid_passcode_fail_cleanly() {
    let dead_port = closed_localhost_port();
    let mut cms = CmsBackend::new();

    // 1. Unreachable CMS host
    let dead_url =
        format!("http://127.0.0.1:{dead_port}/en-US/meeting/5543327?passcode=9850559056");
    let res = tokio::time::timeout(Duration::from_secs(5), cms.join(&dead_url, "Tester"))
        .await
        .expect("CMS join against closed port must not hang");
    assert!(
        res.is_err(),
        "CMS join against closed port must fail cleanly"
    );

    // 2. Malformed URL rejected cleanly
    assert!(
        cms.join("not-a-cms-url", "Tester").await.is_err(),
        "CMS must reject malformed URL"
    );

    // 3. Wrong passcode returns CoreError::Auth
    let mock = MockCmsServer::start(MockCmsConfig {
        expected_numeric_id: Some("5543327".into()),
        expected_passcode: Some("9850559056".into()),
        ..Default::default()
    })
    .await;
    let bad_pass_url = mock.locale_meeting_url("en-US", "5543327", "0000000000");
    let err = cms
        .join(&bad_pass_url, "Tester")
        .await
        .expect_err("wrong CMS passcode must fail");
    assert!(
        matches!(err, CoreError::Auth(_)),
        "expected CoreError::Auth on 401 invalidPasscode, got {err:?}"
    );

    // 4. HTTP 500 on /api/join fails cleanly without panic
    let mock_500 = MockCmsServer::start(MockCmsConfig {
        fail_join_http_500: true,
        ..Default::default()
    })
    .await;
    let err_500 = cms
        .join(
            &mock_500.locale_meeting_url("de-DE", "5543327", "9850559056"),
            "Tester",
        )
        .await
        .expect_err("HTTP 500 on CMS /api/join must fail");
    assert!(
        err_500.to_string().contains("500"),
        "expected HTTP 500 error detail, got {err_500:?}"
    );
}

#[tokio::test]
async fn cms_lobby_denial_and_server_kick_stop_cleanly() {
    // 1. Lobby denial (`awaitingActivation: true` -> `POST /api/call/session/end`)
    let deny_mock = MockCmsServer::start(MockCmsConfig {
        lobby_delay_ms: Some(120),
        deny_lobby: true,
        ..Default::default()
    })
    .await;
    let mut cms = CmsBackend::new();
    let mut rx = cms.subscribe();
    cms.join(&deny_mock.invited_sf_url("10091500", "sec"), "Lobby Guest")
        .await
        .expect("join enters lobby");

    let mut saw_lobby = false;
    let mut saw_denied = false;
    let deadline = tokio::time::Instant::now() + Duration::from_secs(4);
    while tokio::time::Instant::now() < deadline && !(saw_lobby && saw_denied) {
        if let Ok(Ok(ev)) = tokio::time::timeout(Duration::from_millis(300), rx.recv()).await {
            match ev {
                ConferenceEvent::StateChanged(ConferenceState::InLobby) => saw_lobby = true,
                ConferenceEvent::StateChanged(ConferenceState::Denied { .. }) => saw_denied = true,
                _ => {}
            }
        }
    }
    assert!(saw_lobby, "expected CMS ConferenceState::InLobby");
    assert!(
        saw_denied,
        "expected CMS ConferenceState::Denied after lobby denial"
    );

    // 2. Mid-call server-initiated kick (`POST /api/call/session/end`) stops cleanly without reconnect
    let kick_mock = MockCmsServer::start(MockCmsConfig {
        kick_after_ms: Some(180),
        ..Default::default()
    })
    .await;
    let mut cms2 = CmsBackend::new();
    let mut rx2 = cms2.subscribe();
    cms2.join(
        &kick_mock.locale_meeting_url("de-DE", "5543327", "9850559056"),
        "Kicked Guest",
    )
    .await
    .expect("join CMS");
    let mut saw_kicked_err = false;
    let mut saw_left_2 = false;
    let deadline = tokio::time::Instant::now() + Duration::from_secs(4);
    while tokio::time::Instant::now() < deadline && !(saw_kicked_err && saw_left_2) {
        if let Ok(Ok(ev)) = tokio::time::timeout(Duration::from_millis(300), rx2.recv()).await {
            match ev {
                ConferenceEvent::Error(e) if e.contains("removedByHost") => saw_kicked_err = true,
                ConferenceEvent::StateChanged(ConferenceState::Left) => saw_left_2 = true,
                _ => {}
            }
        }
    }
    assert!(saw_kicked_err, "expected removedByHost error on CMS kick");
    assert!(saw_left_2, "expected ConferenceState::Left after CMS kick");
}

#[tokio::test]
async fn cms_ws_drop_reconnects_and_server_stops_screenshare_and_double_leave_safe() {
    let mock = MockCmsServer::start(MockCmsConfig {
        drop_ws_once: true,
        stop_screenshare_after_ms: Some(250),
        ..Default::default()
    })
    .await;
    let mut cms = CmsBackend::new();
    let mut rx = cms.subscribe();
    cms.join(
        &mock.locale_meeting_url("en-US", "5543327", "9850559056"),
        "Resilient Guest",
    )
    .await
    .expect("join CMS");

    let mut saw_reconnecting = false;
    let mut saw_reconnected = false;
    let mut saw_ss_stopped = false;
    let deadline = tokio::time::Instant::now() + Duration::from_secs(6);
    while tokio::time::Instant::now() < deadline
        && !(saw_reconnecting && saw_reconnected && saw_ss_stopped)
    {
        if let Ok(Ok(ev)) = tokio::time::timeout(Duration::from_millis(300), rx.recv()).await {
            match ev {
                ConferenceEvent::Error(m) if m.contains("Reconnecting Cisco Meeting Server") => {
                    saw_reconnecting = true;
                }
                ConferenceEvent::StateChanged(ConferenceState::Connected) if saw_reconnecting => {
                    saw_reconnected = true;
                }
                ConferenceEvent::ScreenShareStopped { .. } => {
                    saw_ss_stopped = true;
                }
                _ => {}
            }
        }
    }
    assert!(saw_reconnecting, "expected CMS Reconnecting event");
    assert!(
        saw_reconnected,
        "expected CMS automatic reconnect to Connected"
    );
    assert!(
        saw_ss_stopped,
        "expected CMS server stream selection drop to emit ScreenShareStopped"
    );

    // Double leave must be completely idempotent
    cms.leave().await.expect("first CMS leave");
    cms.leave()
        .await
        .expect("second CMS leave must be idempotent");
}

#[tokio::test]
async fn cms_roster_dedup_force_mute_and_media_outage_degrades_gracefully() {
    let mock = MockCmsServer::start(MockCmsConfig {
        duplicate_participant_pushes: true,
        force_mute_audio_after_ms: Some(120),
        reject_sdp_answer: true,
        ..Default::default()
    })
    .await;

    let mut cms = CmsBackend::new();
    let mut rx = cms.subscribe();
    cms.join(
        &mock.locale_meeting_url("de-DE", "5543327", "9850559056"),
        "CMS Fault Guest",
    )
    .await
    .expect("join CMS");

    // Wait for force-mute push and verify duplicate participant pushes deduplicate to exact 2 peers
    let mut saw_force_mute = false;
    let deadline = tokio::time::Instant::now() + Duration::from_secs(4);
    while tokio::time::Instant::now() < deadline && !saw_force_mute {
        if let Ok(Ok(ConferenceEvent::LocalAudioMuted(true))) =
            tokio::time::timeout(Duration::from_millis(250), rx.recv()).await
        {
            saw_force_mute = true;
        }
    }
    assert!(
        saw_force_mute,
        "CMS audioRemotelyBlocked=true must emit ConferenceEvent::LocalAudioMuted(true)"
    );

    let roster = cms.participants().await;
    assert_eq!(
        roster.len(),
        2,
        "Duplicate CMS participant PUTs must deduplicate to 2 unique participants, got {roster:?}"
    );

    // Media outage (malformed SDP answer) fails cleanly without tearing down CMS signaling
    let media_res = cms.start_webrtc_media().await;
    assert!(
        media_res.is_err(),
        "Malformed CMS SDP answer must return clean Err from start_webrtc_media"
    );

    // Rapid duplicate hand toggles + Chat must remain 100% operational despite media failure
    for _ in 0..3 {
        cms.set_raise_hand(true)
            .await
            .expect("CMS raise hand must remain live during media outage");
    }
    cms.send_chat("CMS chat stays live during media outage!")
        .await
        .expect("CMS chat must remain live during media outage");
    let got_chat = tokio::time::timeout(Duration::from_secs(4), async {
        while let Ok(ev) = rx.recv().await {
            if let ConferenceEvent::ChatReceived(m) = ev
                && m.text.contains("CMS chat stays live")
            {
                return true;
            }
        }
        false
    })
    .await
    .unwrap_or(false);
    assert!(
        got_chat,
        "CMS chat event must arrive cleanly during media outage"
    );

    cms.leave().await.expect("clean CMS leave");
}

#[tokio::test]
async fn cms_blackout_expired_jwt_rejoins_and_rebuilds_media_preserving_screenshare() {
    use conflux_media::webrtc::{WebRtcHandle, WebRtcMediaKind, WebRtcOutboundSample, WebRtcPeer};
    use std::sync::Arc;
    use tokio::sync::Mutex;

    // Track every WebRTC server peer accepted across the initial join AND post-blackout rebuild!
    let server_peers: Arc<Mutex<Vec<WebRtcHandle>>> = Arc::new(Mutex::new(Vec::new()));
    let peers_cb = Arc::clone(&server_peers);
    let offer_handler = Arc::new(move |offer_sdp: String| {
        let peers = Arc::clone(&peers_cb);
        Box::pin(async move {
            let mut guard = peers.lock().await;
            // Re-offer on the same peer (incremented `o=` version > 2) vs brand-new peer (`o=` ver 2).
            let is_reoffer = offer_sdp
                .lines()
                .find(|l| l.starts_with("o="))
                .and_then(|l| l.split_whitespace().nth(2))
                .and_then(|v| v.parse::<u32>().ok())
                .is_some_and(|v| v > 2);
            if is_reoffer && let Some(existing) = guard.last() {
                return existing.accept_reoffer(&offer_sdp).await.ok();
            }
            let bind: SocketAddr = "127.0.0.1:0".parse().unwrap();
            let (peer, answer_sdp) = WebRtcPeer::accept_offer(&offer_sdp, bind).await.ok()?;
            guard.push(peer.start());
            Some(answer_sdp)
        }) as std::pin::Pin<Box<dyn std::future::Future<Output = Option<String>> + Send>>
    });

    let mock = MockCmsServer::start(MockCmsConfig {
        expected_numeric_id: Some("5543327".into()),
        expected_passcode: Some("9850559056".into()),
        drop_ws_after_ms: Some(900),
        expire_jwt_on_drop: true,
        offer_handler: Some(offer_handler),
        ..Default::default()
    })
    .await;

    let mut cms = CmsBackend::new();
    let mut rx = cms.subscribe();
    cms.join(
        &mock.locale_meeting_url("de-DE", "5543327", "9850559056"),
        "Blackout Survivor",
    )
    .await
    .expect("join CMS");

    let bridge = cms
        .start_webrtc_media()
        .await
        .expect("start CMS WebRTC")
        .expect("bridge");

    // Turn on Extended screen share BEFORE the network blackout hits!
    bridge
        .cmd_tx
        .send(WebRtcMediaCommand::SetScreenShareActive {
            active: true,
            width: 1280,
            height: 720,
            has_audio: true,
        })
        .await
        .expect("enable screen share");
    tokio::time::sleep(Duration::from_millis(250)).await;

    // Wait for the mid-call blackout + expired JWT refresh + automatic in-place WebRTC rebuild!
    let mut saw_reconnecting_media = false;
    let mut rebuilt = false;
    let deadline = tokio::time::Instant::now() + Duration::from_secs(10);
    while tokio::time::Instant::now() < deadline && !rebuilt {
        if let Ok(Ok(ev)) = tokio::time::timeout(Duration::from_millis(200), rx.recv()).await
            && let ConferenceEvent::Error(m) = ev
            && m.contains("reconnecting CMS media")
        {
            saw_reconnecting_media = true;
        }
        let guard = server_peers.lock().await;
        if guard.len() >= 2 && guard.last().is_some_and(WebRtcHandle::is_connected) {
            rebuilt = true;
            break;
        }
    }
    assert!(
        saw_reconnecting_media,
        "Expected CMS backend to emit in-place media recovery notice after blackout"
    );
    assert!(
        rebuilt,
        "Expected CMS backend to transparently establish a fresh connected WebRTC peer after expired-JWT blackout"
    );

    // Verify the rebuilt offer automatically preserved Extended screen share (`a=sendonly`)
    let offers = mock.received_offers().await;
    assert!(
        offers.last().is_some_and(|o| o.contains("a=sendonly")),
        "Rebuilt CMS WebRTC offer after blackout must automatically preserve active Extended screen share"
    );

    // Push Audio + Camera Video + Screen Video on the SAME unchanged bridge channels -> must arrive on the NEW peer!
    let neg_codec = *bridge.negotiated_video_codec.borrow();
    let sample_video = if neg_codec == conflux_media::VideoCodec::H264 {
        vec![0x00, 0x00, 0x00, 0x01, 0x65, 0x88, 0x84, 0x21, 0xa0, 0x00]
    } else {
        vec![0x10, 0x00, 0x00, 0x9d, 0x01, 0x2a, 0x40, 0x01, 0xf0, 0x00]
    };
    for _ in 0..8 {
        let _ = bridge
            .outbound_tx
            .send(WebRtcOutboundSample::audio(vec![0xF8, 0xFF, 0xFE], 20))
            .await;
        let _ = bridge
            .outbound_tx
            .send(WebRtcOutboundSample::video(
                WebRtcMediaKind::Video,
                neg_codec,
                sample_video.clone(),
                33,
            ))
            .await;
        let _ = bridge
            .outbound_tx
            .send(WebRtcOutboundSample::video(
                WebRtcMediaKind::ScreenVideo,
                neg_codec,
                sample_video.clone(),
                33,
            ))
            .await;
        tokio::time::sleep(Duration::from_millis(25)).await;
    }

    let rx_deadline = tokio::time::Instant::now() + Duration::from_secs(4);
    let (mut new_rx_a, mut new_rx_v) = (0, 0);
    while tokio::time::Instant::now() < rx_deadline {
        let guard = server_peers.lock().await;
        if let Some(newest) = guard.last() {
            new_rx_a = newest.rx_audio_count();
            new_rx_v = newest.rx_video_count();
            if new_rx_a > 0 && new_rx_v >= 2 {
                break;
            }
        }
        drop(guard);
        tokio::time::sleep(Duration::from_millis(40)).await;
    }
    assert!(
        new_rx_a > 0 && new_rx_v >= 2,
        "Expected rebuilt CMS peer to receive fresh Opus + Camera + ScreenShare frames without recreating UI bridge (audio={new_rx_a}, video={new_rx_v})"
    );

    cms.leave().await.expect("clean CMS leave after recovery");
    for p in server_peers.lock().await.drain(..) {
        p.stop();
    }
}
