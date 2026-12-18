use conflux_bbb::{
    start_bbb_mock_server, BbbClient, BbbCreateBreakoutRoomsRequest, BbbEvent, BbbMockConfig,
    BbbState, BbbWhiteboardShapeKind,
};
use std::time::Duration;

#[tokio::test]
async fn bbb_30_full_lifecycle_read_only_whiteboard_and_breakout_control() {
    let server = start_bbb_mock_server(
        "127.0.0.1:0".parse().unwrap(),
        BbbMockConfig {
            lobby_delay: Duration::from_millis(50),
            deny_lobby: false,
            moderator: true,
            include_initial_slide: true,
        },
    )
    .await
    .expect("start BBB 3.0 mock server");

    let client = BbbClient::new().unwrap();
    let mut events = client.subscribe();

    // 1. Probe & join via Greenlight redirect URL (`/b/demo-room-30` -> `sessionToken`)
    let probe = client.probe(&server.greenlight_url()).await.unwrap();
    assert!(probe.server_reachable);
    assert!(probe.resolved_session_token.is_some());

    client
        .join(&server.greenlight_url(), "Felix Wagner")
        .await
        .expect("BBB 3.0 join");

    // 2. Wait for Waiting Room -> Connected + initial roster + read-only slide w/ tldraw annotations
    let mut saw_lobby = false;
    let mut saw_connected = false;
    let mut saw_slide_with_wb = false;
    let deadline = tokio::time::Instant::now() + Duration::from_secs(5);
    while tokio::time::Instant::now() < deadline && !(saw_connected && saw_slide_with_wb) {
        if let Ok(Ok(ev)) = tokio::time::timeout(Duration::from_millis(300), events.recv()).await {
            match ev {
                BbbEvent::StateChanged(BbbState::InLobby) => saw_lobby = true,
                BbbEvent::StateChanged(BbbState::Connected) => saw_connected = true,
                BbbEvent::PresentationUpdated(sl) if sl.annotations.len() >= 2 => {
                    assert_eq!(sl.presentation_name, "Architecture Slides.pdf");
                    assert_eq!(sl.page_num, 1);
                    assert_eq!(sl.total_pages, 5);
                    assert!(sl.annotations.iter().any(|a| matches!(
                        a.kind,
                        BbbWhiteboardShapeKind::Text { ref text, .. }
                        if text.contains("Read-Only Whiteboard")
                    )));
                    saw_slide_with_wb = true;
                }
                _ => {}
            }
        }
    }
    assert!(saw_lobby, "Expected InLobby state before admission");
    assert!(saw_connected, "Expected Connected state after admission");
    assert!(
        saw_slide_with_wb,
        "Expected read-only presentation slide + parsed tldraw v2 whiteboard shapes"
    );
    assert!(client.is_moderator().await);

    // 3. Send public chat message & typing indicator
    client.send_typing().await.unwrap();
    client.send_chat("Hello BBB 3.0! 🚀").await.unwrap();
    let saw_chat = tokio::time::timeout(Duration::from_secs(3), async {
        while let Ok(ev) = events.recv().await {
            if let BbbEvent::ChatReceived(m) = ev
                && m.text == "Hello BBB 3.0! 🚀"
            {
                return true;
            }
        }
        false
    })
    .await
    .unwrap_or(false);
    assert!(saw_chat, "Expected echoed BBB 3.0 public chat message");

    // 4. Full Breakout Room control lifecycle: create -> list -> join -> extend -> broadcast -> leave -> close all
    client
        .create_breakout_rooms(BbbCreateBreakoutRoomsRequest {
            room_count: 3,
            duration_minutes: 15,
            free_join: true,
            record: false,
            room_names: vec!["Backend".into(), "Frontend".into(), "Media".into()],
            assignments: vec![],
        })
        .await
        .expect("create breakout rooms");

    let rooms = tokio::time::timeout(Duration::from_secs(3), async {
        while let Ok(ev) = events.recv().await {
            if let BbbEvent::BreakoutRoomsUpdated(r) = ev
                && r.len() == 3
            {
                return Some(r);
            }
        }
        None
    })
    .await
    .unwrap()
    .expect("expected 3 created breakout rooms");
    assert_eq!(rooms[0].name, "Backend");
    assert_eq!(rooms[1].name, "Frontend");
    assert_eq!(rooms[2].name, "Media");
    assert_eq!(rooms[0].remaining_secs, Some(900));

    let (joined_name, join_url) = client.join_breakout_room(&rooms[0].id).await.unwrap();
    assert_eq!(joined_name, "Backend");
    assert!(join_url.contains("sessionToken=breakout-br-1"));

    client.extend_breakout_rooms(5).await.unwrap();
    let extended = tokio::time::timeout(Duration::from_secs(3), async {
        while let Ok(ev) = events.recv().await {
            if let BbbEvent::BreakoutRoomsUpdated(r) = ev
                && r.first().and_then(|x| x.remaining_secs) == Some(1200)
            {
                return true;
            }
        }
        false
    })
    .await
    .unwrap_or(false);
    assert!(extended, "Expected breakout remaining time to extend to 1200s");

    client
        .send_breakout_broadcast("5 minutes remaining!")
        .await
        .unwrap();
    assert_eq!(
        server.breakout_broadcasts().await,
        vec!["5 minutes remaining!"]
    );

    client.leave_breakout_room().await.unwrap();
    client.close_all_breakout_rooms().await.unwrap();
    let closed = tokio::time::timeout(Duration::from_secs(3), async {
        while let Ok(ev) = events.recv().await {
            if let BbbEvent::BreakoutRoomsUpdated(r) = ev
                && r.is_empty()
            {
                return true;
            }
        }
        false
    })
    .await
    .unwrap_or(false);
    assert!(closed, "Expected breakout rooms list to become empty after close_all");

    client.leave().await.unwrap();
    server.shutdown();
}

#[tokio::test]
async fn bbb_30_waiting_room_denial() {
    let server = start_bbb_mock_server(
        "127.0.0.1:0".parse().unwrap(),
        BbbMockConfig {
            lobby_delay: Duration::from_millis(40),
            deny_lobby: true,
            moderator: false,
            include_initial_slide: false,
        },
    )
    .await
    .unwrap();

    let client = BbbClient::new().unwrap();
    let mut events = client.subscribe();
    client
        .join(&server.direct_url("denied-tok"), "Guest")
        .await
        .unwrap();

    let denied = tokio::time::timeout(Duration::from_secs(3), async {
        while let Ok(ev) = events.recv().await {
            if matches!(ev, BbbEvent::StateChanged(BbbState::Denied { .. })) {
                return true;
            }
        }
        false
    })
    .await
    .unwrap_or(false);
    assert!(denied, "Expected Denied state from BBB 3.0 waiting room");
    server.shutdown();
}

#[tokio::test]
async fn bbb_30_sfu_webrtc_signaling_svg_slide_and_raise_hand() {
    let server = start_bbb_mock_server(
        "127.0.0.1:0".parse().unwrap(),
        BbbMockConfig {
            lobby_delay: Duration::from_millis(40),
            deny_lobby: false,
            moderator: true,
            include_initial_slide: true,
        },
    )
    .await
    .unwrap();

    let client = BbbClient::new().unwrap();
    let mut events = client.subscribe();
    let gl3_url = format!("{}/rooms/demo-gl3/join", server.base_url);
    client.join(&gl3_url, "WebRTC Tester").await.unwrap();

    // Wait for Connected + SVG slide bytes fetched from `/slides/1.svg`
    let mut got_svg_bytes = false;
    let deadline = tokio::time::Instant::now() + Duration::from_secs(4);
    while tokio::time::Instant::now() < deadline && !got_svg_bytes {
        if let Ok(Ok(BbbEvent::PresentationUpdated(sl))) =
            tokio::time::timeout(Duration::from_millis(250), events.recv()).await
            && let Some(bytes) = sl.image_bytes
            && String::from_utf8_lossy(&bytes).contains("<svg")
        {
            got_svg_bytes = true;
        }
    }
    assert!(got_svg_bytes, "Expected real SVG slide bytes from /slides/1.svg");

    // Raise & lower hand via GraphQL mutation
    client.set_raise_hand(true).await.unwrap();
    client.set_raise_hand(false).await.unwrap();

    // Connect to `/bbb-webrtc-sfu` and negotiate audio, video, and screenshare
    let (sfu_url, token) = client.sfu_connection_info().await.unwrap();
    let sfu = conflux_bbb::BbbSfuClient::connect(&sfu_url, &token)
        .await
        .expect("connect bbb-webrtc-sfu");
    let dummy_offer = "v=0\r\no=- 1 1 IN IP4 127.0.0.1\r\ns=-\r\nt=0 0\r\nm=audio 9 UDP/TLS/RTP/SAVPF 111\r\na=setup:actpass\r\n";

    let audio_ans = sfu
        .start_media(
            conflux_bbb::SfuMediaType::Audio,
            conflux_bbb::SfuRole::SendRecv,
            None,
            dummy_offer,
        )
        .await
        .expect("SFU audio start");
    assert!(audio_ans.contains("a=setup:active"));

    let video_ans = sfu
        .start_media(
            conflux_bbb::SfuMediaType::Video,
            conflux_bbb::SfuRole::Share,
            Some("cam-local-1"),
            dummy_offer,
        )
        .await
        .expect("SFU video start");
    assert!(video_ans.contains("a=setup:active"));

    let screen_ans = sfu
        .start_media(
            conflux_bbb::SfuMediaType::Screenshare,
            conflux_bbb::SfuRole::Recv,
            None,
            dummy_offer,
        )
        .await
        .expect("SFU screenshare start");
    assert!(screen_ans.contains("a=setup:active"));

    sfu.close();
    client.leave().await.unwrap();
    server.shutdown();
}

#[tokio::test]
#[ignore]
async fn live_bbb_smoke() {
    let _ = tracing_subscriber::fmt()
        .with_env_filter("info,conflux_bbb=debug")
        .try_init();
    let url = std::env::var("CONFLUX_LIVE_BBB_URL").expect("set CONFLUX_LIVE_BBB_URL");
    let client = BbbClient::new().unwrap();
    let mut events = client.subscribe();
    println!("Joining live BBB URL: {url}");
    client.join(&url, "Conflux Live Tester").await.expect("live BBB join");
    let deadline = tokio::time::Instant::now() + Duration::from_secs(8);
    let mut got_connected = false;
    while tokio::time::Instant::now() < deadline {
        if let Ok(Ok(ev)) = tokio::time::timeout(Duration::from_millis(500), events.recv()).await {
            println!("LIVE BBB EVENT: {ev:?}");
            if matches!(ev, BbbEvent::StateChanged(BbbState::Connected)) && !got_connected {
                got_connected = true;
                let _ = client.send_chat("Hello from Conflux native Rust client!").await;
            }
        }
    }
    let _ = client.leave().await;
}
