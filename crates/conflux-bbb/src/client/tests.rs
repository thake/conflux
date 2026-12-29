use super::*;

#[test]
fn parses_rfc3339_and_postgres_utc_breakout_timestamps() {
    assert!(parse_bbb_timestamp("2026-12-18T22:15:30Z").is_some());
    assert!(parse_bbb_timestamp("2026-12-18T22:15:30.123456+00:00").is_some());
    assert!(parse_bbb_timestamp("2026-12-18T22:15:30.123456").is_some());
    assert!(parse_bbb_timestamp("2026-12-18 22:15:30.123456").is_some());
    assert!(parse_bbb_timestamp("not-a-timestamp").is_none());

    let started = Timestamp::now() - jiff::SignedDuration::from_secs(90);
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

#[tokio::test]
async fn bbb_user_list_emits_active_speakers_and_repeated_same_emoji_reactions() {
    let shared = Arc::new(RwLock::new(SharedBbbState::default()));
    shared.write().await.self_user_id = Some("w_self".into());
    let (events_tx, mut events_rx) = broadcast::channel::<BbbEvent>(32);
    let pending: PendingMutations = Arc::new(Mutex::new(HashMap::new()));
    let http = reqwest::Client::new();
    let origin = "https://bbb.example.test";
    let wrap =
        |data: Value| json!({ "id": "sub-users", "type": "next", "payload": { "data": data } });

    // Regression guard: ensure post-join UserListSubscription never requests `reactionEmojiTime`
    // (rejected by BBB 3.0.44 Hasura `bbb_client` permissions) and subscribes to `user_reaction`.
    let join_ack = wrap(json!({
        "user_current": [{
            "userId": "w_self",
            "name": "Local User",
            "joined": true,
            "guestStatus": "ALLOW",
            "isModerator": true,
            "presenter": true,
            "loggedOut": false,
            "ejected": false
        }]
    }));
    let mut sub_out = Vec::new();
    handle_graphql_frame(
        &join_ack,
        &events_tx,
        &shared,
        &pending,
        &http,
        origin,
        &mut sub_out,
    )
    .await;
    assert!(
        sub_out
            .iter()
            .any(|f| f.contains("UserListSubscription") && !f.contains("reactionEmojiTime")),
        "UserListSubscription must omit reactionEmojiTime so BBB 3.0 Hasura accepts it"
    );
    assert!(
        sub_out
            .iter()
            .any(|f| f.contains("UserReactionSubscription") && f.contains("user_reaction")),
        "BBB client must subscribe to user_reaction for repeated same-emoji reactions"
    );

    // Seed initial user_reaction snapshot (historical reactions must not replay on join)
    let rx_init = wrap(json!({ "user_reaction": [] }));
    let mut out = Vec::new();
    handle_graphql_frame(
        &rx_init, &events_tx, &shared, &pending, &http, origin, &mut out,
    )
    .await;

    // Update 1: Echo Bot joins quiet; self is talking (must not mask remote speakers)
    let d1 = wrap(json!({
        "user": [
            {
                "userId": "w_self",
                "name": "Local User",
                "role": "MODERATOR",
                "presenter": true,
                "raiseHand": false,
                "reactionEmoji": "none",
                "voice": { "joined": true, "listenOnly": false, "deafened": false, "muted": false, "talking": true },
                "cameras": []
            },
            {
                "userId": "w_echo",
                "name": "Echo Bot",
                "role": "VIEWER",
                "presenter": false,
                "raiseHand": false,
                "reactionEmoji": "none",
                "voice": { "joined": true, "listenOnly": false, "deafened": false, "muted": false, "talking": false },
                "cameras": []
            }
        ]
    }));
    handle_graphql_frame(&d1, &events_tx, &shared, &pending, &http, origin, &mut out).await;

    // Reaction #1: Echo Bot sends 👍 at T1 via `user_reaction`
    let r1 = wrap(json!({
        "user_reaction": [
            {
                "userId": "w_echo",
                "reactionEmoji": "👍",
                "createdAt": "2026-12-27T00:01:00.000Z",
                "user": { "name": "Echo Bot" }
            }
        ]
    }));
    handle_graphql_frame(&r1, &events_tx, &shared, &pending, &http, origin, &mut out).await;

    // Update 2: Echo Bot starts talking AND sends the exact same 👍 emoji again at T2!
    let d2 = wrap(json!({
        "user": [
            {
                "userId": "w_self",
                "name": "Local User",
                "role": "MODERATOR",
                "presenter": true,
                "raiseHand": false,
                "reactionEmoji": "none",
                "voice": { "joined": true, "listenOnly": false, "deafened": false, "muted": false, "talking": false },
                "cameras": []
            },
            {
                "userId": "w_echo",
                "name": "Echo Bot",
                "role": "VIEWER",
                "presenter": false,
                "raiseHand": false,
                "reactionEmoji": "👍",
                "voice": { "joined": true, "listenOnly": false, "deafened": false, "muted": false, "talking": true },
                "cameras": []
            }
        ]
    }));
    handle_graphql_frame(&d2, &events_tx, &shared, &pending, &http, origin, &mut out).await;
    let r2 = wrap(json!({
        "user_reaction": [
            {
                "userId": "w_echo",
                "reactionEmoji": "👍",
                "createdAt": "2026-12-27T00:01:05.000Z",
                "user": { "name": "Echo Bot" }
            }
        ]
    }));
    handle_graphql_frame(&r2, &events_tx, &shared, &pending, &http, origin, &mut out).await;

    // Update 3: Echo Bot stops talking -> emits empty ActiveSpeakersChanged to clear highlight.
    let d3 = wrap(json!({
        "user": [
            {
                "userId": "w_echo",
                "name": "Echo Bot",
                "role": "VIEWER",
                "presenter": false,
                "raiseHand": false,
                "reactionEmoji": "👍",
                "voice": { "joined": true, "listenOnly": false, "deafened": false, "muted": false, "talking": false },
                "cameras": []
            }
        ]
    }));
    handle_graphql_frame(&d3, &events_tx, &shared, &pending, &http, origin, &mut out).await;

    let mut reactions = Vec::new();
    let mut speaker_updates = Vec::new();
    while let Ok(ev) = events_rx.try_recv() {
        match ev {
            BbbEvent::ReactionReceived { emoji, .. } => reactions.push(emoji),
            BbbEvent::ActiveSpeakersChanged(sp) => speaker_updates.push(sp),
            _ => {}
        }
    }
    assert_eq!(
        reactions,
        vec!["👍".to_string(), "👍".to_string()],
        "repeated same-emoji reactions with new reactionEmojiTime must emit each time"
    );
    assert_eq!(speaker_updates.len(), 2);
    assert_eq!(speaker_updates[0].len(), 1);
    assert_eq!(speaker_updates[0][0].0, "Echo Bot");
    assert!(speaker_updates[1].is_empty());
}

#[tokio::test]
async fn reaction_snapshot_suppresses_history_preserves_first_live_and_private_chat_id() {
    let (events_tx, mut events_rx) = broadcast::channel(64);
    let mut initial = SharedBbbState::default();
    initial.self_user_id = Some("w_self".into());
    initial.joined_at = "2026-12-27T10:00:00.000Z".parse::<Timestamp>().unwrap();
    let shared = Arc::new(RwLock::new(initial));
    let pending: PendingMutations = Arc::new(Mutex::new(HashMap::new()));
    let http = reqwest::Client::new();
    let origin = "https://bbb.example.org";
    let mut out = Vec::new();
    let wrap = |data: Value| json!({ "id": "sub-1", "type": "next", "payload": { "data": data } });

    // 1. Initial `user` snapshot arrives BEFORE `user_reaction` with a stale `reactionEmoji`:
    //    must NOT fire a spurious historical ReactionReceived toast!
    let initial_roster = wrap(json!({
        "user": [{
            "userId": "w_old",
            "name": "Existing Peer",
            "role": "VIEWER",
            "presenter": false,
            "raiseHand": false,
            "reactionEmoji": "👏",
            "voice": null,
            "cameras": []
        }]
    }));
    handle_graphql_frame(
        &initial_roster,
        &events_tx,
        &shared,
        &pending,
        &http,
        origin,
        &mut out,
    )
    .await;

    // 2. First `user_reaction` frame contains one historical row (before joined_at) AND one
    //    live row (after joined_at): historical is skipped, live is emitted!
    let first_rx = wrap(json!({
        "user_reaction": [
            {
                "userId": "w_live",
                "reactionEmoji": "🎉",
                "createdAt": "2026-12-27T10:00:05.000Z",
                "user": { "name": "Live Peer" }
            },
            {
                "userId": "w_old",
                "reactionEmoji": "👏",
                "createdAt": "2026-12-27T09:50:00.000Z",
                "user": { "name": "Existing Peer" }
            }
        ]
    }));
    handle_graphql_frame(
        &first_rx, &events_tx, &shared, &pending, &http, origin, &mut out,
    )
    .await;

    // 3. Repeated timestamp-less reaction clicks must NOT be suppressed by a timeless dedup key.
    let no_ts = wrap(json!({
        "user_reaction": [{
            "userId": "w_live",
            "reactionEmoji": "❤️",
            "user": { "name": "Live Peer" }
        }]
    }));
    handle_graphql_frame(
        &no_ts, &events_tx, &shared, &pending, &http, origin, &mut out,
    )
    .await;
    handle_graphql_frame(
        &no_ts, &events_tx, &shared, &pending, &http, origin, &mut out,
    )
    .await;

    // 4. Private chat message must record its actual `chatId`, not MAIN-PUBLIC-GROUP-CHAT.
    let priv_msg = wrap(json!({
        "chat_message_private": [{
            "messageId": "pm-1",
            "chatId": "PRIVATE-CHAT-42",
            "senderId": "w_live",
            "senderName": "Live Peer",
            "message": "hello privately",
            "createdAt": "2026-12-27T10:01:00.000Z"
        }]
    }));
    handle_graphql_frame(
        &priv_msg, &events_tx, &shared, &pending, &http, origin, &mut out,
    )
    .await;

    let mut emojis = Vec::new();
    while let Ok(ev) = events_rx.try_recv() {
        if let BbbEvent::ReactionReceived { emoji, .. } = ev {
            emojis.push(emoji);
        }
    }
    assert_eq!(emojis, vec!["🎉", "❤️", "❤️"]);
    assert_eq!(
        shared
            .read()
            .await
            .pending_chat_last_seen
            .as_ref()
            .map(|(cid, _)| cid.as_str()),
        Some("PRIVATE-CHAT-42")
    );

    // 5. Descending-ordered chat windows (as returned by `order_by: [{createdAt: desc}]`) must
    //    emit messages in ascending chronological order and still deliver newly prepended messages
    //    even in long-running rooms with >50 total messages.
    let desc_window = wrap(json!({
        "chat_message_public": [
            {
                "messageId": "pub-2",
                "senderId": "w_live",
                "senderName": "Live Peer",
                "message": "newer message",
                "createdAt": "2026-12-27T10:02:00.000Z"
            },
            {
                "messageId": "pub-1",
                "senderId": "w_live",
                "senderName": "Live Peer",
                "message": "older message",
                "createdAt": "2026-12-27T10:01:30.000Z"
            }
        ]
    }));
    handle_graphql_frame(
        &desc_window,
        &events_tx,
        &shared,
        &pending,
        &http,
        origin,
        &mut out,
    )
    .await;
    let desc_update = wrap(json!({
        "chat_message_public": [
            {
                "messageId": "pub-3",
                "senderId": "w_live",
                "senderName": "Live Peer",
                "message": "screen share",
                "createdAt": "2026-12-27T10:03:00.000Z"
            },
            {
                "messageId": "pub-2",
                "senderId": "w_live",
                "senderName": "Live Peer",
                "message": "newer message",
                "createdAt": "2026-12-27T10:02:00.000Z"
            }
        ]
    }));
    handle_graphql_frame(
        &desc_update,
        &events_tx,
        &shared,
        &pending,
        &http,
        origin,
        &mut out,
    )
    .await;

    let mut pub_texts = Vec::new();
    while let Ok(ev) = events_rx.try_recv() {
        if let BbbEvent::ChatReceived(msg) = ev
            && msg.recipient_id.is_none()
        {
            pub_texts.push(msg.text);
        }
    }
    assert_eq!(
        pub_texts,
        vec!["older message", "newer message", "screen share"]
    );
    assert_eq!(
        shared.read().await.pending_chat_last_seen.as_ref(),
        Some(&(
            "MAIN-PUBLIC-GROUP-CHAT".to_string(),
            "2026-12-27T10:03:00.000Z".to_string()
        ))
    );
}

#[tokio::test]
async fn breakout_room_creation_assignments_and_live_move_user_roundtrip_on_mock() {
    use crate::mock_server::{BbbMockConfig, BbbMockServerMode, start_bbb_mock_server};

    let srv = start_bbb_mock_server(
        "127.0.0.1:0".parse().unwrap(),
        BbbMockConfig {
            mode: BbbMockServerMode::V3Sfu,
            lobby_delay: std::time::Duration::from_millis(10),
            moderator: true,
            ..Default::default()
        },
    )
    .await
    .expect("start mock BBB server");

    let client = BbbClient::new().unwrap();
    let mut rx = client.subscribe();
    client
        .join(&srv.greenlight_url(), "Moderator")
        .await
        .expect("join mock BBB");

    // Wait for Connected
    let deadline = tokio::time::Instant::now() + std::time::Duration::from_secs(3);
    while tokio::time::Instant::now() < deadline {
        if let Ok(Ok(BbbEvent::StateChanged(BbbState::Connected))) =
            tokio::time::timeout(std::time::Duration::from_millis(100), rx.recv()).await
        {
            break;
        }
    }

    // 1. Create 2 rooms with pre-assigned attendee `mod-1` in Room 1
    client
        .create_breakout_rooms(BbbCreateBreakoutRoomsRequest {
            room_count: 2,
            duration_minutes: 10,
            free_join: true,
            record: false,
            room_names: vec!["Alpha".into(), "Beta".into()],
            assignments: vec![(1, "mod-1".into())],
        })
        .await
        .expect("create breakout rooms with assignment");

    let mut rooms = Vec::new();
    let dl = tokio::time::Instant::now() + std::time::Duration::from_secs(3);
    while tokio::time::Instant::now() < dl {
        if let Ok(Ok(BbbEvent::BreakoutRoomsUpdated(rs))) =
            tokio::time::timeout(std::time::Duration::from_millis(150), rx.recv()).await
            && rs.len() == 2
        {
            rooms = rs;
            break;
        }
    }
    assert_eq!(rooms.len(), 2, "expected 2 breakout rooms");
    assert!(
        rooms[0].participants.iter().any(|p| p.user_id == "mod-1"),
        "expected mod-1 assigned to Room 1, got: {rooms:?}"
    );

    // 2. Live move `mod-1` from Room 1 (`br-1`) -> Room 2 (`br-2`)
    let room2_id = rooms[1].id.clone();
    client
        .move_breakout_room_user("mod-1", &room2_id)
        .await
        .expect("move user to Room 2");

    let dl2 = tokio::time::Instant::now() + std::time::Duration::from_secs(3);
    let mut moved_to_room2 = false;
    while tokio::time::Instant::now() < dl2 {
        if let Ok(Ok(BbbEvent::BreakoutRoomsUpdated(rs))) =
            tokio::time::timeout(std::time::Duration::from_millis(150), rx.recv()).await
            && !rs[0].participants.iter().any(|p| p.user_id == "mod-1")
            && rs[1].participants.iter().any(|p| p.user_id == "mod-1")
        {
            moved_to_room2 = true;
            break;
        }
    }
    assert!(moved_to_room2, "expected mod-1 moved to Room 2");

    // 3. Live move `mod-1` back to Main Room (`""`)
    client
        .move_breakout_room_user("mod-1", "")
        .await
        .expect("move user back to Main Room");

    let dl3 = tokio::time::Instant::now() + std::time::Duration::from_secs(3);
    let mut back_to_main = false;
    while tokio::time::Instant::now() < dl3 {
        if let Ok(Ok(BbbEvent::BreakoutRoomsUpdated(rs))) =
            tokio::time::timeout(std::time::Duration::from_millis(150), rx.recv()).await
            && rs
                .iter()
                .all(|r| !r.participants.iter().any(|p| p.user_id == "mod-1"))
        {
            back_to_main = true;
            break;
        }
    }
    assert!(back_to_main, "expected mod-1 removed from breakout rooms");

    let _ = client.leave().await;
}

#[tokio::test]
async fn breakout_create_preserves_custom_names_free_join_and_duration_with_blank_fallbacks() {
    use crate::mock_server::{BbbMockConfig, BbbMockServerMode, start_bbb_mock_server};

    for mode in [BbbMockServerMode::V3Sfu, BbbMockServerMode::V4LiveKit] {
        let srv = start_bbb_mock_server(
            "127.0.0.1:0".parse().unwrap(),
            BbbMockConfig {
                mode,
                lobby_delay: std::time::Duration::from_millis(10),
                moderator: true,
                ..Default::default()
            },
        )
        .await
        .expect("start mock BBB server");

        let client = BbbClient::new().expect("client");
        let mut rx = client.subscribe();
        client
            .join(&srv.greenlight_url(), "Alice Mod")
            .await
            .expect("join mock BBB");
        let deadline = tokio::time::Instant::now() + std::time::Duration::from_secs(3);
        while tokio::time::Instant::now() < deadline {
            if let Ok(Ok(BbbEvent::StateChanged(BbbState::Connected))) =
                tokio::time::timeout(std::time::Duration::from_millis(100), rx.recv()).await
            {
                break;
            }
        }

        client
            .create_breakout_rooms(BbbCreateBreakoutRoomsRequest {
                room_count: 3,
                duration_minutes: 25,
                free_join: false,
                record: false,
                room_names: vec![" 🚀 Design ".into(), "   ".into(), "👩‍💻 Backend".into()],
                assignments: vec![],
            })
            .await
            .expect("create breakout rooms with custom names & options");

        let dl = tokio::time::Instant::now() + std::time::Duration::from_secs(3);
        let mut rooms = Vec::new();
        while tokio::time::Instant::now() < dl {
            if let Ok(Ok(BbbEvent::BreakoutRoomsUpdated(rs))) =
                tokio::time::timeout(std::time::Duration::from_millis(150), rx.recv()).await
                && rs.len() == 3
            {
                rooms = rs;
                break;
            }
        }
        assert_eq!(
            rooms.len(),
            3,
            "expected 3 created breakout rooms ({mode:?})"
        );
        assert_eq!(rooms[0].name, "🚀 Design");
        assert_eq!(rooms[1].name, "Room 2");
        assert_eq!(rooms[2].name, "👩‍💻 Backend");
        assert_eq!(rooms[0].duration_secs, 25 * 60);
        assert!(!rooms[0].is_free_join);

        let _ = client.leave().await;
    }
}

#[tokio::test]
async fn create_breakout_rooms_maps_zero_duration_to_protocol_maximum_for_v3_and_v4() {
    use crate::mock_server::{BbbMockConfig, BbbMockServerMode, start_bbb_mock_server};

    for mode in [BbbMockServerMode::V3Sfu, BbbMockServerMode::V4LiveKit] {
        let srv = start_bbb_mock_server(
            "127.0.0.1:0".parse().unwrap(),
            BbbMockConfig {
                mode,
                lobby_delay: std::time::Duration::from_millis(10),
                moderator: true,
                ..Default::default()
            },
        )
        .await
        .expect("start mock BBB server");

        let client = BbbClient::new().expect("client");
        let mut rx = client.subscribe();
        client
            .join(&srv.greenlight_url(), "Alice Mod")
            .await
            .expect("join mock BBB");
        let deadline = tokio::time::Instant::now() + std::time::Duration::from_secs(3);
        while tokio::time::Instant::now() < deadline {
            if let Ok(Ok(BbbEvent::StateChanged(BbbState::Connected))) =
                tokio::time::timeout(std::time::Duration::from_millis(100), rx.recv()).await
            {
                break;
            }
        }

        client
            .create_breakout_rooms(BbbCreateBreakoutRoomsRequest {
                room_count: 2,
                duration_minutes: 0,
                free_join: true,
                record: false,
                room_names: vec![],
                assignments: vec![],
            })
            .await
            .expect("create breakout rooms with unlimited duration (0)");

        let dl = tokio::time::Instant::now() + std::time::Duration::from_secs(3);
        let mut rooms = Vec::new();
        while tokio::time::Instant::now() < dl {
            if let Ok(Ok(BbbEvent::BreakoutRoomsUpdated(rs))) =
                tokio::time::timeout(std::time::Duration::from_millis(150), rx.recv()).await
                && rs.len() == 2
            {
                rooms = rs;
                break;
            }
        }
        assert_eq!(rooms.len(), 2, "expected 2 rooms ({mode:?})");
        assert_eq!(
            rooms[0].duration_secs,
            1440 * 60,
            "0 minutes (Unlimited) must map to BBB protocol-safe max 1440 min ({mode:?})"
        );

        let _ = client.leave().await;
    }
}

#[tokio::test]
async fn bbb_voice_mute_distinguishes_no_audio_muted_and_talking() {
    let (events_tx, mut events_rx) = broadcast::channel(64);
    let shared = Arc::new(RwLock::new(SharedBbbState::default()));
    let pending: PendingMutations = Arc::new(Mutex::new(HashMap::new()));
    let http = reqwest::Client::new();
    let origin = "https://bbb.example.org";
    let mut out = Vec::new();
    let frame = json!({
        "id": "sub-voice",
        "type": "next",
        "payload": {
            "data": {
                "user": [
                    {
                        "userId": "u_cam_only",
                        "name": "Cam Only Bot",
                        "role": "VIEWER",
                        "presenter": false,
                        "raiseHand": false,
                        "reactionEmoji": "none",
                        "voice": null,
                        "cameras": [{ "streamId": "cam-1" }]
                    },
                    {
                        "userId": "u_muted",
                        "name": "Muted Speaker",
                        "role": "VIEWER",
                        "presenter": false,
                        "raiseHand": false,
                        "reactionEmoji": "none",
                        "voice": { "joined": true, "listenOnly": false, "deafened": false, "muted": true, "talking": false },
                        "cameras": []
                    },
                    {
                        "userId": "u_talking",
                        "name": "Echo Bot",
                        "role": "VIEWER",
                        "presenter": false,
                        "raiseHand": false,
                        "reactionEmoji": "none",
                        "voice": { "joined": true, "listenOnly": false, "deafened": false, "muted": true, "talking": true },
                        "cameras": []
                    },
                    {
                        "userId": "u_live",
                        "name": "Live Mic",
                        "role": "VIEWER",
                        "presenter": false,
                        "raiseHand": false,
                        "reactionEmoji": "none",
                        "voice": { "joined": true, "listenOnly": false, "deafened": false, "muted": false, "talking": false },
                        "cameras": []
                    }
                ]
            }
        }
    });
    handle_graphql_frame(
        &frame, &events_tx, &shared, &pending, &http, origin, &mut out,
    )
    .await;

    let mut by_id = HashMap::new();
    while let Ok(ev) = events_rx.try_recv() {
        if let BbbEvent::ParticipantJoined(p) = ev {
            by_id.insert(p.id.clone(), p);
        }
    }
    assert!(
        !by_id["u_cam_only"].audio_muted,
        "webcam-only user with voice=null must NOT show a muted mic icon"
    );
    assert!(
        by_id["u_muted"].audio_muted,
        "voice-joined muted user must show muted"
    );
    assert!(
        !by_id["u_talking"].audio_muted,
        "actively talking user must override any stale muted flag"
    );
    assert!(
        !by_id["u_live"].audio_muted,
        "voice-joined unmuted user must not show muted"
    );
}

#[tokio::test]
async fn self_camera_privilege_matches_official_bbb3_floor_or_pinned_not_presenter() {
    let (events_tx, mut events_rx) = broadcast::channel(32);
    let mut st = SharedBbbState::default();
    st.self_user_id = Some("u_self".into());
    let shared = Arc::new(RwLock::new(st));
    let pending: PendingMutations = Arc::new(Mutex::new(HashMap::new()));
    let http = Client::new();
    let origin = "https://bbb.example.test";

    let send_user = |presenter: bool, pinned: bool, floor: bool| {
        json!({
            "id": "sub-users",
            "type": "next",
            "payload": {
                "data": {
                    "user": [{
                        "userId": "u_self",
                        "name": "Self",
                        "role": "MODERATOR",
                        "presenter": presenter,
                        "pinned": pinned,
                        "raiseHand": false,
                        "reactionEmoji": "none",
                        "voice": { "joined": true, "listenOnly": false, "deafened": false, "muted": !floor, "talking": floor, "floor": floor },
                        "cameras": [{ "streamId": "u_self_cam" }]
                    }]
                }
            }
        })
    };

    let mut out = Vec::new();
    // 1. Presenter while muted & unpinned must NOT become camera-privileged.
    handle_graphql_frame(
        &send_user(true, false, false),
        &events_tx,
        &shared,
        &pending,
        &http,
        origin,
        &mut out,
    )
    .await;
    assert!(!shared.read().await.self_camera_privileged);
    while let Ok(ev) = events_rx.try_recv() {
        assert!(
            !matches!(ev, BbbEvent::SelfCameraPrivilegeUpdated { .. }),
            "becoming presenter alone must not emit SelfCameraPrivilegeUpdated"
        );
    }

    // 2. Voice floor grants camera privilege (official BBB 3.0 `e.floor || e?.pinned`).
    handle_graphql_frame(
        &send_user(true, false, true),
        &events_tx,
        &shared,
        &pending,
        &http,
        origin,
        &mut out,
    )
    .await;
    assert!(shared.read().await.self_camera_privileged);
    let mut saw_floor = false;
    while let Ok(ev) = events_rx.try_recv() {
        if matches!(
            ev,
            BbbEvent::SelfCameraPrivilegeUpdated {
                privileged: true,
                pinned: false,
                floor: true
            }
        ) {
            saw_floor = true;
        }
    }
    assert!(saw_floor);

    // 3. Losing voice floor while moderator-pinned stays privileged (no duplicate toggle).
    handle_graphql_frame(
        &send_user(false, true, false),
        &events_tx,
        &shared,
        &pending,
        &http,
        origin,
        &mut out,
    )
    .await;
    assert!(shared.read().await.self_camera_privileged);

    // 4. Clearing both pinned and floor revokes camera privilege.
    handle_graphql_frame(
        &send_user(true, false, false),
        &events_tx,
        &shared,
        &pending,
        &http,
        origin,
        &mut out,
    )
    .await;
    assert!(!shared.read().await.self_camera_privileged);
    let mut saw_revoke = false;
    while let Ok(ev) = events_rx.try_recv() {
        if matches!(
            ev,
            BbbEvent::SelfCameraPrivilegeUpdated {
                privileged: false,
                pinned: false,
                floor: false
            }
        ) {
            saw_revoke = true;
        }
    }
    assert!(saw_revoke);
}
