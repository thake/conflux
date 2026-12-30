use super::*;

#[test]
fn builds_normalized_livekit_rtc_ws_url() {
    let u1 = LiveKitClient::build_rtc_url("https://livekit.example.com/livekit/", "tok123", true)
        .unwrap();
    assert!(u1.starts_with("wss://livekit.example.com/livekit/rtc?"));
    assert!(u1.contains("access_token=tok123"));
    assert!(u1.contains("auto_subscribe=1"));
    assert!(u1.contains("sdk=js"));
    assert!(u1.contains("protocol=16"));
    assert!(u1.contains("adaptive_stream=1"));

    let u2 = LiveKitClient::build_rtc_url("ws://127.0.0.1:7880/livekit/rtc", "abc", false).unwrap();
    assert!(u2.starts_with("ws://127.0.0.1:7880/livekit/rtc?"));
    assert!(u2.contains("auto_subscribe=0"));

    let u3 =
        LiveKitClient::build_reconnect_url("https://livekit.example.com", "tok123", true, "PA_abc")
            .unwrap();
    assert!(u3.contains("reconnect=1"));
    assert!(u3.contains("sid=PA_abc"));
}

#[tokio::test]
async fn automatically_reconnects_after_transient_ws_drop() {
    let server = crate::mock_server::start_livekit_mock_server(
        "127.0.0.1:0".parse().unwrap(),
        crate::mock_server::LiveKitMockConfig {
            drop_first_connection_after: Some(Duration::from_millis(80)),
            ..Default::default()
        },
    )
    .await
    .expect("start mock server");

    let (client, info, mut rx) = LiveKitClient::connect_with_events(&server.ws_url(), "test-tok")
        .await
        .expect("initial LiveKit connect");
    assert_eq!(info.room_name, "conflux-livekit-room");

    let mut saw_reconnecting = false;
    let mut saw_reconnected = false;
    let deadline = tokio::time::Instant::now() + Duration::from_secs(4);
    while tokio::time::Instant::now() < deadline && !saw_reconnected {
        if let Ok(Ok(ev)) = tokio::time::timeout(Duration::from_millis(200), rx.recv()).await {
            match ev {
                LiveKitEvent::Reconnecting { attempt } if attempt >= 1 => {
                    saw_reconnecting = true;
                }
                LiveKitEvent::Reconnected { .. } => {
                    saw_reconnected = true;
                }
                _ => {}
            }
        }
    }
    assert!(
        saw_reconnecting,
        "Expected Reconnecting event after transient drop"
    );
    assert!(
        saw_reconnected,
        "Expected Reconnected event after transient drop"
    );

    // Verify signaling still works on the reconnected WebSocket
    let track = client
        .add_track(
            "cid-after-reconnect",
            "microphone",
            LiveKitTrackKind::Audio,
            LiveKitTrackSource::Microphone,
            0,
            0,
        )
        .await
        .expect("add_track succeeds after automatic reconnect");
    assert!(!track.sid.is_empty());

    // Verify receive-side Adaptive Stream UpdateTrackSettings roundtrip
    let req_settings = LiveKitTrackSettings {
        track_sids: vec!["TR_remote_vid_1".into()],
        disabled: false,
        width: 196,
        height: 114,
        quality: LiveKitVideoQuality::for_viewport(196, 114, true),
        fps: 15,
        priority: 2,
    };
    assert_eq!(req_settings.quality, LiveKitVideoQuality::Low);
    client
        .update_track_settings(&req_settings)
        .await
        .expect("update_track_settings sends cleanly");
    let deadline = tokio::time::Instant::now() + Duration::from_secs(2);
    while tokio::time::Instant::now() < deadline {
        if !server.received_track_settings().await.is_empty() {
            break;
        }
        tokio::time::sleep(Duration::from_millis(20)).await;
    }
    assert_eq!(server.received_track_settings().await, vec![req_settings]);

    client.leave().await.unwrap();
    server.shutdown();
}

#[tokio::test]
async fn decodes_subscribed_quality_update_from_codecs_and_legacy_fields() {
    // 1. Modern LiveKit v1.13+ `subscribed_codecs` payload
    let evs = map_signal_events(
        lk::signal_response::Message::SubscribedQualityUpdate(lk::SubscribedQualityUpdate {
            track_sid: "TR_cam_1".into(),
            subscribed_codecs: vec![lk::SubscribedCodec {
                codec: "video/vp8".into(),
                qualities: vec![
                    lk::SubscribedQuality {
                        quality: lk::VideoQuality::Low as i32,
                        enabled: true,
                    },
                    lk::SubscribedQuality {
                        quality: lk::VideoQuality::Medium as i32,
                        enabled: false,
                    },
                    lk::SubscribedQuality {
                        quality: lk::VideoQuality::High as i32,
                        enabled: false,
                    },
                ],
            }],
            ..Default::default()
        }),
        None,
    )
    .await;
    assert_eq!(evs.len(), 1);
    match &evs[0] {
        LiveKitEvent::SubscribedQualityUpdated {
            track_sid,
            subscribed_qualities,
        } => {
            assert_eq!(track_sid, "TR_cam_1");
            assert_eq!(
                subscribed_qualities,
                &vec![
                    (LiveKitVideoQuality::Low, true),
                    (LiveKitVideoQuality::Medium, false),
                    (LiveKitVideoQuality::High, false),
                ]
            );
        }
        other => panic!("expected SubscribedQualityUpdated, got {other:?}"),
    }

    // 2. Legacy `subscribed_qualities` fallback
    #[allow(deprecated)]
    let legacy = lk::SubscribedQualityUpdate {
        track_sid: "TR_cam_2".into(),
        subscribed_qualities: vec![
            lk::SubscribedQuality {
                quality: lk::VideoQuality::Low as i32,
                enabled: true,
            },
            lk::SubscribedQuality {
                quality: lk::VideoQuality::High as i32,
                enabled: true,
            },
        ],
        subscribed_codecs: Vec::new(),
    };
    let evs2 = map_signal_events(
        lk::signal_response::Message::SubscribedQualityUpdate(legacy),
        None,
    )
    .await;
    match &evs2[0] {
        LiveKitEvent::SubscribedQualityUpdated {
            track_sid,
            subscribed_qualities,
        } => {
            assert_eq!(track_sid, "TR_cam_2");
            assert_eq!(
                subscribed_qualities,
                &vec![
                    (LiveKitVideoQuality::Low, true),
                    (LiveKitVideoQuality::High, true),
                ]
            );
        }
        other => panic!("expected SubscribedQualityUpdated, got {other:?}"),
    }
}

#[test]
fn encodes_and_decodes_livekit_chat_and_user_data_packets() {
    let raw_chat =
        encode_livekit_chat_packet("msg-1", 1_735_000_000_000, "Hello LiveKit! 🚀", "alice-id");
    assert_eq!(
        decode_livekit_data_packet(&raw_chat),
        Some(LiveKitDataMessage::Chat {
            id: "msg-1".into(),
            sender_identity: "alice-id".into(),
            timestamp_ms: 1_735_000_000_000,
            text: "Hello LiveKit! 🚀".into(),
        })
    );

    let js_payload = serde_json::json!({
        "id": "lk-js-1",
        "timestamp": 1_735_000_000_123i64,
        "message": "From LiveKit JS SDK"
    });
    let raw_js = encode_livekit_user_packet(
        "lk.chat",
        serde_json::to_vec(&js_payload).unwrap(),
        "bob-id",
        Vec::new(),
    );
    assert_eq!(
        decode_livekit_data_packet(&raw_js),
        Some(LiveKitDataMessage::Chat {
            id: "lk-js-1".into(),
            sender_identity: "bob-id".into(),
            timestamp_ms: 1_735_000_000_123,
            text: "From LiveKit JS SDK".into(),
        })
    );

    let raw_react = encode_livekit_user_packet(
        "lk.reaction",
        r#"{"emoji":"👍"}"#.as_bytes().to_vec(),
        "carol-id",
        Vec::new(),
    );
    assert_eq!(
        decode_livekit_data_packet(&raw_react),
        Some(LiveKitDataMessage::User {
            sender_identity: "carol-id".into(),
            topic: Some("lk.reaction".into()),
            payload: r#"{"emoji":"👍"}"#.as_bytes().to_vec(),
        })
    );
}

#[tokio::test]
async fn livekit_fresh_rejoin_terminal_leave_does_not_emit_false_reconnected() {
    let server = crate::start_livekit_mock_server(
        "127.0.0.1:0".parse().unwrap(),
        crate::LiveKitMockConfig {
            drop_first_connection_after: Some(Duration::from_millis(120)),
            reject_reconnect_resume: true,
            leave_before_rejoin_join: true,
            ..Default::default()
        },
    )
    .await
    .expect("start LiveKit mock server");

    let (client, _join, mut rx) = LiveKitClient::connect_with_events(
        &server.ws_url(),
        "eyJhbGciOiJIUzI1NiJ9.eyJzdWIiOiJsay1yMTQxIn0.sig",
    )
    .await
    .expect("connect LiveKitClient");

    let mut saw_reconnected = false;
    let mut saw_disconnected = false;
    let deadline = tokio::time::Instant::now() + Duration::from_secs(3);
    while tokio::time::Instant::now() < deadline && !saw_disconnected {
        if let Ok(Ok(ev)) = tokio::time::timeout(Duration::from_millis(120), rx.recv()).await {
            match ev {
                LiveKitEvent::Reconnected { .. } => saw_reconnected = true,
                LiveKitEvent::Disconnected { .. } => saw_disconnected = true,
                _ => {}
            }
        }
    }
    assert!(
        !saw_reconnected && saw_disconnected,
        "R14.1: fresh-join terminal Leave before JoinResponse must emit Disconnected and NEVER false Reconnected (reconnected={saw_reconnected}, disconnected={saw_disconnected})"
    );
    let _ = client.leave().await;
    server.shutdown();
}

#[tokio::test]
async fn livekit_ws_upgrade_uses_browser_headers_and_js_sdk_params_and_audio_features() {
    let server = crate::start_livekit_mock_server(
        "127.0.0.1:0".parse().unwrap(),
        crate::LiveKitMockConfig::default(),
    )
    .await
    .expect("start mock server");

    let (client, _info) = LiveKitClient::connect(&server.ws_url(), "tok-align")
        .await
        .expect("connect");

    let upgrades = server.recorded_upgrades().await;
    assert_eq!(upgrades.len(), 1);
    let up = &upgrades[0];
    assert!(
        up.query.contains("sdk=js") && !up.query.contains("sdk=rust"),
        "LiveKit WS query must announce JS SDK instead of sdk=rust (got: {})",
        up.query
    );
    assert!(
        !up.query.contains("version=0.1.0"),
        "LiveKit WS query must not announce version=0.1.0 (got: {})",
        up.query
    );
    assert!(
        up.user_agent
            .as_deref()
            .is_some_and(|ua| ua.contains("Chrome/")),
        "LiveKit WS upgrade must send browser User-Agent header (got: {:?})",
        up.user_agent
    );
    assert!(
        up.origin.as_deref().is_some_and(|o| o.starts_with("http")),
        "LiveKit WS upgrade must send Origin header (got: {:?})",
        up.origin
    );

    let cid = "22b80fec-4d4a-4e97-841e-489688113465";
    let _ = client
        .add_track(
            cid,
            "microphone",
            LiveKitTrackKind::Audio,
            LiveKitTrackSource::Microphone,
            0,
            0,
        )
        .await
        .expect("add_track audio");

    let tracks = server.recorded_add_tracks().await;
    assert_eq!(tracks.len(), 1);
    assert!(
        tracks[0].disable_dtx,
        "Microphone AddTrackRequest must set disable_dtx=true like browser LiveKit JS SDK"
    );
    assert!(
        tracks[0]
            .audio_features
            .contains(&(lk::AudioTrackFeature::TfNoDtx as i32))
            && tracks[0]
                .audio_features
                .contains(&(lk::AudioTrackFeature::TfEchoCancellation as i32)),
        "Microphone AddTrackRequest must include standard browser audio_features (got: {:?})",
        tracks[0].audio_features
    );

    client.leave().await.unwrap();
    server.shutdown();
}

#[tokio::test]
async fn livekit_add_track_with_simulcast_codec_declares_vp9_spatial_layers() {
    let server = crate::start_livekit_mock_server(
        "127.0.0.1:0".parse().unwrap(),
        crate::LiveKitMockConfig::default(),
    )
    .await
    .expect("start mock LiveKit server");
    let (client, _info) = LiveKitClient::connect(&server.ws_url(), "tok-vp9")
        .await
        .expect("connect mock LiveKit");

    let layers = vec![
        LiveKitSimulcastLayer {
            rid: "q".into(),
            width: 320,
            height: 180,
            bitrate: 150_000,
        },
        LiveKitSimulcastLayer {
            rid: "h".into(),
            width: 640,
            height: 360,
            bitrate: 500_000,
        },
        LiveKitSimulcastLayer {
            rid: "f".into(),
            width: 1280,
            height: 720,
            bitrate: 1_700_000,
        },
    ];
    client
        .add_track_with_simulcast_codec(
            "cam-vp9-cid",
            "camera",
            LiveKitTrackKind::Video,
            LiveKitTrackSource::Camera,
            1280,
            720,
            &layers,
            "vp9",
        )
        .await
        .expect("add_track vp9 simulcast");

    let tracks = server.recorded_add_tracks().await;
    assert_eq!(tracks.len(), 1);
    assert_eq!(tracks[0].layer_count, 3);
    assert_eq!(tracks[0].simulcast_codecs, vec!["vp9".to_string()]);

    client.leave().await.unwrap();
    server.shutdown();
}

#[test]
fn livekit_client_build_rtc_url_handles_mixed_case_scheme_and_redacts_secrets() {
    let url = LiveKitClient::build_rtc_url("HTTPS://livekit.example.com/livekit/", "tok123", true)
        .expect("mixed-case HTTPS scheme must normalize to wss://");
    assert!(url.starts_with("wss://livekit.example.com/livekit/rtc?"));

    let err = LiveKitClient::build_rtc_url("https://user:topsecret@bad host", "tok123", true)
        .unwrap_err()
        .to_string();
    assert!(
        !err.contains("topsecret"),
        "build_rtc_url error leaked userinfo secret: {err}"
    );

    let sanitized = crate::url::redact_embedded_url_secrets(
        "HTTP error for wss://user:pwsecret@lk.example.com/rtc?access_token=jwtsecret123&sdk=js",
    );
    assert!(
        !sanitized.contains("pwsecret") && !sanitized.contains("jwtsecret123"),
        "WS error redaction leaked secret: {sanitized}"
    );
    assert!(sanitized.contains("sdk=js"));
}
