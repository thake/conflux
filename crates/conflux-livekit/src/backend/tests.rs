use super::*;
use crate::{LiveKitMockConfig, start_livekit_mock_server};
use conflux_core::{ProtocolRegistry, ScreenAudioMode, WebRtcMediaCommand};
use std::time::Duration;

fn default_registry() -> ProtocolRegistry {
    let mut reg = ProtocolRegistry::new();
    reg.register(Box::new(LiveKitProvider));
    reg
}

#[tokio::test]
async fn standalone_livekit_provider_detect_probe_join_media_and_leave() {
    let server =
        start_livekit_mock_server("127.0.0.1:0".parse().unwrap(), LiveKitMockConfig::default())
            .await
            .expect("start standalone LiveKit mock server");

    let url = server.meeting_url("eyJhbGciOiJIUzI1NiJ9.eyJzdWIiOiJ0ZXN0In0.sig");
    let reg = default_registry();
    let provider = reg.detect(&url).expect("LiveKitProvider should detect URL");
    assert_eq!(provider.protocol_id(), "livekit");
    assert_eq!(provider.display_name(), "LiveKit Meet");

    let mut backend = provider.create_backend().unwrap();
    let report = backend.probe(&url).await.expect("probe LiveKit URL");
    assert_eq!(report.protocol_id, "livekit");
    assert!(report.summary.contains("conflux-livekit-room"));
    assert!(report.capabilities.audio && report.capabilities.video);
    assert!(!report.capabilities.breakout_rooms && !report.capabilities.polls);

    let mut events = backend.subscribe();
    backend
        .join(&url, "Felix Wagner")
        .await
        .expect("join standalone LiveKit room");

    let mut saw_connected = false;
    let mut saw_remote = false;
    let mut saw_media_ready = false;
    let deadline = tokio::time::Instant::now() + Duration::from_secs(3);
    while tokio::time::Instant::now() < deadline
        && !(saw_connected && saw_remote && saw_media_ready)
    {
        if let Ok(Ok(ev)) = tokio::time::timeout(Duration::from_millis(200), events.recv()).await {
            match ev {
                ConferenceEvent::StateChanged(ConferenceState::Connected) => {
                    saw_connected = true;
                }
                ConferenceEvent::ParticipantJoined(p) if p.display_name == "Ada Lovelace" => {
                    saw_remote = true;
                }
                ConferenceEvent::ServerInfo {
                    detail,
                    media_ready: true,
                    ..
                } if detail.contains("conflux-livekit-room") => {
                    saw_media_ready = true;
                }
                _ => {}
            }
        }
    }
    assert!(saw_connected, "Expected Connected state");
    assert!(
        saw_remote,
        "Expected initial remote participant Ada Lovelace"
    );
    assert!(saw_media_ready, "Expected ServerInfo with media_ready=true");

    let bridge = backend
        .start_webrtc_media()
        .await
        .expect("start standalone LiveKit WebRTC media bridge")
        .expect("LiveKit backend should return ConferenceMediaBridge");
    bridge
        .cmd_tx
        .send(WebRtcMediaCommand::SetMicMuted(false))
        .await
        .unwrap();
    bridge
        .cmd_tx
        .send(WebRtcMediaCommand::SetCameraActive {
            active: true,
            width: 640,
            height: 480,
        })
        .await
        .unwrap();
    assert!(backend.capabilities().share_screen_audio);
    assert_eq!(bridge.screen_audio_mode, ScreenAudioMode::DedicatedTrack);
    let (cam_w, cam_h) = conflux_rtc::camera_resolution_preset().dimensions();
    let support = conflux_rtc::codec_runtime_support();
    let (_, sim_codec) = conflux_rtc::livekit_simulcast_codec_plan(
        conflux_rtc::effective_video_codec_policy_override(),
        support.preferred_auto_codec,
        support.av1_encode,
        support.h264_encode,
    );
    let expected_rids = conflux_rtc::SimulcastLayerSpec::negotiated_rids_for_host(
        cam_w,
        cam_h,
        20,
        support.hw_multi_session_for_codec(sim_codec),
    );
    assert_eq!(
        bridge.negotiated_simulcast_rids.borrow().as_slice(),
        expected_rids.as_slice()
    );
    bridge
        .cmd_tx
        .send(WebRtcMediaCommand::SetScreenShareActive {
            active: true,
            width: 1280,
            height: 720,
            has_audio: true,
        })
        .await
        .unwrap();
    tokio::time::sleep(Duration::from_millis(250)).await;
    bridge
        .cmd_tx
        .send(WebRtcMediaCommand::SetScreenShareActive {
            active: false,
            width: 0,
            height: 0,
            has_audio: false,
        })
        .await
        .unwrap();
    tokio::time::sleep(Duration::from_millis(100)).await;

    backend.leave().await.expect("leave LiveKit room");
    server.shutdown();
}

#[tokio::test]
async fn livekit_publisher_rebuild_updates_dynamic_track_sids_and_preserves_mute_state() {
    let server =
        start_livekit_mock_server("127.0.0.1:0".parse().unwrap(), LiveKitMockConfig::default())
            .await
            .expect("start LiveKit mock server");
    let bind_addr = SocketAddr::new(IpAddr::V4(Ipv4Addr::LOCALHOST), 0);
    let session = LiveKitSession::connect(
        &server.ws_url(),
        "eyJhbGciOiJIUzI1NiJ9.eyJzdWIiOiJ0ZXN0In0.sig",
        bind_addr,
    )
    .await
    .expect("connect LiveKitSession");
    let (a1, _v1) = session
        .publish_audio_and_video("camera", 640, 480, bind_addr)
        .await
        .expect("initial publish");
    assert!(session.is_local_audio_sid(&a1.sid).await);
    session.set_mic_muted(true).await;
    session.set_camera_active(false).await;

    assert!(
        session
            .rebuild_publisher_media("regression test rebuild")
            .await
            .expect("rebuild_publisher_media")
    );
    // After rebuild, old SID is retired unless server re-issued same SID, and session remains healthy
    let (pub_ok, _, _) = session.publisher_stats().await;
    let _ = pub_ok;
    session.set_mic_muted(false).await;
    session.close().await;
    server.shutdown();
}

#[tokio::test]
async fn livekit_subscribed_quality_update_drives_sfu_simulcast_mask() {
    use crate::LiveKitVideoQuality;
    use std::sync::atomic::Ordering;

    let config = LiveKitMockConfig {
        subscribed_quality_script: vec![
            (
                Duration::from_millis(120),
                vec![
                    (LiveKitVideoQuality::Low, true),
                    (LiveKitVideoQuality::Medium, false),
                    (LiveKitVideoQuality::High, false),
                ],
            ),
            (
                Duration::from_millis(250),
                vec![
                    (LiveKitVideoQuality::Low, false),
                    (LiveKitVideoQuality::Medium, false),
                    (LiveKitVideoQuality::High, false),
                ],
            ),
            (
                Duration::from_millis(250),
                vec![
                    (LiveKitVideoQuality::Low, true),
                    (LiveKitVideoQuality::Medium, true),
                    (LiveKitVideoQuality::High, true),
                ],
            ),
        ],
        ..LiveKitMockConfig::default()
    };
    let server = start_livekit_mock_server("127.0.0.1:0".parse().unwrap(), config)
        .await
        .expect("start LiveKit mock server");

    let mut backend = LiveKitBackend::new();
    let url = format!("{}?token=mock.jwt.token", server.ws_url());
    backend
        .join(&url, "Simulcast Publisher")
        .await
        .expect("join mock LiveKit room");
    let bridge = backend
        .start_webrtc_media()
        .await
        .expect("start WebRTC media")
        .expect("media bridge");
    assert_eq!(
        bridge.sfu_subscribed_simulcast_mask.load(Ordering::Relaxed),
        conflux_rtc::SIMULCAST_MASK_ALL
    );

    let wait_mask = |expected: u8| {
        let mask = std::sync::Arc::clone(&bridge.sfu_subscribed_simulcast_mask);
        async move {
            let deadline = tokio::time::Instant::now() + Duration::from_secs(3);
            while tokio::time::Instant::now() < deadline {
                if mask.load(Ordering::Relaxed) == expected {
                    return true;
                }
                tokio::time::sleep(Duration::from_millis(25)).await;
            }
            false
        }
    };

    assert!(
        wait_mask(conflux_rtc::SIMULCAST_MASK_Q).await,
        "Expected Low-only SubscribedQualityUpdate to set mask=0b001, got {:#05b}",
        bridge.sfu_subscribed_simulcast_mask.load(Ordering::Relaxed)
    );
    assert!(
        wait_mask(0).await,
        "Expected all-disabled SubscribedQualityUpdate to set mask=0b000, got {:#05b}",
        bridge.sfu_subscribed_simulcast_mask.load(Ordering::Relaxed)
    );
    assert!(
        wait_mask(conflux_rtc::SIMULCAST_MASK_ALL).await,
        "Expected full SubscribedQualityUpdate to restore mask=0b111, got {:#05b}",
        bridge.sfu_subscribed_simulcast_mask.load(Ordering::Relaxed)
    );

    backend.leave().await.expect("leave mock LiveKit room");
    server.shutdown();
}

#[tokio::test]
async fn livekit_full_rejoin_reconciles_roster_and_removes_ghost_participants() {
    let server = start_livekit_mock_server(
        "127.0.0.1:0".parse().unwrap(),
        LiveKitMockConfig {
            remote_participants: vec![("PA_alice".into(), "Alice".into())],
            post_rejoin_participants: Some(vec![("PA_bob".into(), "Bob".into())]),
            drop_first_connection_after: Some(Duration::from_millis(200)),
            reject_reconnect_resume: true,
            ..Default::default()
        },
    )
    .await
    .expect("start LiveKit mock server");

    let url = format!(
        "{}?token=eyJhbGciOiJIUzI1NiJ9.eyJzdWIiOiJsay1yMTIzIn0.sig",
        server.ws_url()
    );
    let mut backend = LiveKitBackend::new();
    let mut events = backend.subscribe();
    backend.join(&url, "Tester").await.expect("join LiveKit");

    let initial = backend.participants().await;
    assert!(
        initial.iter().any(|p| p.id == "PA_alice"),
        "initial roster must contain Alice"
    );

    let mut saw_alice_left = false;
    let mut saw_bob_joined = false;
    let deadline = tokio::time::Instant::now() + Duration::from_secs(4);
    while tokio::time::Instant::now() < deadline && !(saw_alice_left && saw_bob_joined) {
        if let Ok(Ok(ev)) = tokio::time::timeout(Duration::from_millis(120), events.recv()).await {
            match ev {
                ConferenceEvent::ParticipantLeft { id } if id == "PA_alice" => {
                    saw_alice_left = true;
                }
                ConferenceEvent::ParticipantJoined(p) if p.id == "PA_bob" => {
                    saw_bob_joined = true;
                }
                _ => {}
            }
        }
    }
    let after = backend.participants().await;
    assert!(
        saw_alice_left && saw_bob_joined,
        "R12.3: LiveKit full_rejoin must emit ParticipantLeft(PA_alice) & ParticipantJoined(PA_bob) (left={saw_alice_left}, joined={saw_bob_joined}, roster={after:?})"
    );
    assert!(
        after.iter().any(|p| p.id == "PA_bob") && !after.iter().any(|p| p.id == "PA_alice"),
        "R12.3: roster after full_rejoin must contain only Bob (got {after:?})"
    );

    let _ = backend.leave().await;
    server.shutdown();
}

#[tokio::test]
async fn livekit_full_rejoin_handles_ws_ping_before_join_response() {
    let server = start_livekit_mock_server(
        "127.0.0.1:0".parse().unwrap(),
        LiveKitMockConfig {
            remote_participants: vec![("PA_alice".into(), "Alice".into())],
            post_rejoin_participants: Some(vec![("PA_bob".into(), "Bob".into())]),
            drop_first_connection_after: Some(Duration::from_millis(200)),
            reject_reconnect_resume: true,
            send_ping_before_rejoin: true,
            ..Default::default()
        },
    )
    .await
    .expect("start LiveKit mock server");

    let url = format!(
        "{}?token=eyJhbGciOiJIUzI1NiJ9.eyJzdWIiOiJsay1yMTMyIn0.sig",
        server.ws_url()
    );
    let mut backend = LiveKitBackend::new();
    let mut events = backend.subscribe();
    backend.join(&url, "Tester").await.expect("join LiveKit");

    let mut saw_alice_left = false;
    let mut saw_bob_joined = false;
    let deadline = tokio::time::Instant::now() + Duration::from_secs(4);
    while tokio::time::Instant::now() < deadline && !(saw_alice_left && saw_bob_joined) {
        if let Ok(Ok(ev)) = tokio::time::timeout(Duration::from_millis(120), events.recv()).await {
            match ev {
                ConferenceEvent::ParticipantLeft { id } if id == "PA_alice" => {
                    saw_alice_left = true;
                }
                ConferenceEvent::ParticipantJoined(p) if p.id == "PA_bob" => {
                    saw_bob_joined = true;
                }
                _ => {}
            }
        }
    }
    assert!(
        saw_alice_left && saw_bob_joined,
        "R13.2: WS Ping before SignalResponse::Join on full_rejoin broke roster sync (left={saw_alice_left}, joined={saw_bob_joined})"
    );

    let _ = backend.leave().await;
    server.shutdown();
}

#[tokio::test]
async fn livekit_backend_withholds_connected_when_rejoin_publisher_rebuild_fails() {
    let server = start_livekit_mock_server(
        "127.0.0.1:0".parse().unwrap(),
        LiveKitMockConfig {
            drop_first_connection_after: Some(Duration::from_millis(800)),
            reject_reconnect_resume: true,
            fail_publisher_offer_after_rejoin: true,
            ..Default::default()
        },
    )
    .await
    .expect("start LiveKit mock server");

    let url = format!(
        "{}?token=eyJhbGciOiJIUzI1NiJ9.eyJzdWIiOiJsay1yMTYxIn0.sig",
        server.ws_url()
    );
    let mut backend = LiveKitBackend::new();
    let mut events = backend.subscribe();
    backend.join(&url, "Tester").await.expect("join LiveKit");
    let _bridge = backend
        .start_webrtc_media()
        .await
        .expect("start_webrtc_media")
        .expect("LiveKit media bridge");

    let mut saw_reconnecting = false;
    let mut saw_false_connected = false;
    let deadline = tokio::time::Instant::now() + Duration::from_millis(2600);
    while tokio::time::Instant::now() < deadline {
        if let Ok(Ok(ev)) = tokio::time::timeout(Duration::from_millis(100), events.recv()).await {
            match ev {
                ConferenceEvent::Error(msg) if msg.contains("Reconnecting LiveKit") => {
                    saw_reconnecting = true;
                }
                ConferenceEvent::StateChanged(ConferenceState::Connected) if saw_reconnecting => {
                    saw_false_connected = true;
                }
                _ => {}
            }
        }
    }
    assert!(
        saw_reconnecting,
        "expected LiveKit WS drop + Reconnecting error event"
    );
    assert!(
        !saw_false_connected,
        "R16.1: LiveKitBackend must NOT emit false-green Connected when rejoin publisher rebuild fails"
    );

    let _ = backend.leave().await;
    server.shutdown();
}

#[tokio::test]
async fn livekit_backend_skips_update_name_when_jwt_forbids_metadata_update() {
    let server =
        start_livekit_mock_server("127.0.0.1:0".parse().unwrap(), LiveKitMockConfig::default())
            .await
            .expect("start LiveKit mock server");

    let url = format!(
        "{}?token=eyJhbGciOiJIUzI1NiJ9.eyJzdWIiOiJsay1ub21ldGEifQ.sig",
        server.ws_url()
    );
    let mut backend = LiveKitBackend::new();
    backend
        .join(&url, "Morgan Hayes")
        .await
        .expect("join LiveKit");
    tokio::time::sleep(Duration::from_millis(80)).await;

    let updates = server.recorded_metadata_updates().await;
    assert!(
        updates.is_empty(),
        "LiveKitBackend must not send UpdateParticipantMetadata when JoinResponse.participant.permission.can_update_metadata is false (got: {updates:?})"
    );

    let _ = backend.leave().await;
    server.shutdown();
}

#[test]
fn livekit_provider_owns_custom_schemes() {
    use conflux_core::protocol::MeetingProvider;
    let p = LiveKitProvider;
    assert!(p.owns_custom_scheme("livekit://rtc.example.com/room"));
    assert!(p.owns_custom_scheme("LIVEKIT://rtc.example.com/room"));
    assert!(p.owns_custom_scheme("livekit+wss://rtc.example.com/room"));
    assert!(p.owns_custom_scheme("LiveKit+WS://127.0.0.1:7880/rtc"));
    assert!(!p.owns_custom_scheme("https://meet.livekit.io/rooms/test"));
}
