use super::*;

#[test]
fn parses_rfc3339_and_postgres_utc_breakout_timestamps() {
    assert!(parse_bbb_timestamp("2026-12-18T22:15:30Z").is_some());
    assert!(parse_bbb_timestamp("2026-12-18T22:15:30.123456+00:00").is_some());
    assert!(parse_bbb_timestamp("2026-12-18T22:15:30.123456").is_some());
    assert!(parse_bbb_timestamp("2026-12-18 22:15:30.123456").is_some());
    assert!(parse_bbb_timestamp("not-a-timestamp").is_none());

    let started = Utc::now() - chrono::Duration::seconds(90);
    let rem = compute_breakout_remaining_secs(Some(900), Some(started)).unwrap();
    assert!((808..=812).contains(&rem), "expected ~810s left, got {rem}");
}

#[test]
fn parses_and_evaluates_bbb3_camera_quality_thresholds_and_pagination() {
    let cs = serde_json::json!({
        "public": {
            "kurento": {
                "paginationEnabled": true,
                "paginationThresholds": {
                    "desktopPageSizes": [6, 12]
                },
                "cameraProfiles": [
                    { "id": "low-u8", "bitrate": 140, "constraints": { "width": { "ideal": 320 }, "height": { "ideal": 240 }, "frameRate": { "max": 15 } } },
                    { "id": "low-u12", "bitrate": 90, "constraints": { "width": 160, "height": 120, "frameRate": 10 } }
                ],
                "cameraQualityThresholds": {
                    "enabled": true,
                    "debounceTime": 2500,
                    "privilegedStreams": true,
                    "thresholds": [
                        { "threshold": 8, "profile": "low-u8" },
                        { "threshold": 12, "profile": "low-u12" }
                    ]
                }
            }
        }
    });
    let pol = BbbCameraQualityPolicy::parse_from_client_settings(&cs);
    assert!(pol.enabled);
    assert!(pol.pagination_enabled);
    assert_eq!(pol.max_visible_webcams, 6);
    assert_eq!(pol.resolve_bitrate_cap_bps(7, false), None);
    assert_eq!(pol.resolve_bitrate_cap_bps(8, false), Some(140_000));
    assert_eq!(pol.resolve_bitrate_cap_bps(12, false), Some(90_000));
    assert_eq!(pol.resolve_bitrate_cap_bps(15, true), None);
    assert_eq!(pol.resolve_max_height(7, false), None);
    assert_eq!(pol.resolve_max_height(8, false), Some(240));
    assert_eq!(pol.resolve_max_height(12, false), Some(120));
    assert_eq!(pol.resolve_max_height(15, true), None);
}

#[tokio::test]
async fn bbb_join_subscribes_conn_status_tracelog_and_initial_chat_last_seen() {
    let server = crate::mock_server::start_bbb_mock_server(
        "127.0.0.1:0".parse().unwrap(),
        crate::mock_server::BbbMockConfig {
            mode: crate::mock_server::BbbMockServerMode::V4LiveKit,
            ..Default::default()
        },
    )
    .await
    .expect("start BBB mock server");

    let client = BbbClient::new().expect("create BbbClient");
    let mut rx = client.subscribe();
    client
        .join(&server.direct_url("tok-bbb4-tdd"), "Tester")
        .await
        .expect("join BBB4 mock");

    let deadline = tokio::time::Instant::now() + std::time::Duration::from_secs(3);
    while tokio::time::Instant::now() < deadline {
        if let Ok(Ok(BbbEvent::StateChanged(BbbState::Connected))) =
            tokio::time::timeout(std::time::Duration::from_millis(100), rx.recv()).await
        {
            break;
        }
    }
    tokio::time::sleep(std::time::Duration::from_millis(150)).await;

    let ops = server.subscribed_ops().await;
    assert!(
        ops.iter().any(|op| op == "ConnStatusWithTraceLog"),
        "BBB client must subscribe to ConnStatusWithTraceLog so traceLog round-trip & real applicationRttInMs work (ops={ops:?})"
    );

    let seen = server.chat_last_seen_calls().await;
    assert!(
        !seen.is_empty(),
        "BBB client must emit initial chatSetLastSeen on join like official BBB HTML5"
    );

    let _ = client.leave().await;
    server.shutdown();
}

#[test]
fn connection_alive_tracelog_is_never_null_and_parses_real_app_rtt() {
    let now = parse_bbb_timestamp("2026-12-22T16:50:12.404Z").unwrap();
    let v1 = build_connection_alive_variables("req-1", "sess-1", 4.0, None, now);
    assert_eq!(v1["applicationRttInMs"], json!(0.0));
    assert_eq!(
        v1["traceLog"],
        json!("traceLog@client|2026-12-22T16:50:12.404Z")
    );

    let full_trace = "traceLog@client|2026-12-22T16:50:12.404Z@gqlmiddleware|2026-12-22T16:50:12.409Z@pg|2026-12-22T16:50:12.449+00:00";
    let recv_now = parse_bbb_timestamp("2026-12-22T16:50:12.589Z").unwrap();
    assert_eq!(parse_tracelog_app_rtt_ms(full_trace, recv_now), Some(185.0));

    let v2 = build_connection_alive_variables("req-2", "sess-1", 3.0, Some(185.0), recv_now);
    assert_eq!(v2["applicationRttInMs"], json!(185.0));
}
