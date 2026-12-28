use conflux_bbb::{
    BbbClient, BbbCreateBreakoutRoomsRequest, BbbEvent, BbbGeneration, BbbLiveKitClient,
    BbbMockConfig, BbbMockServerMode, BbbState, BbbWhiteboardShapeKind, LiveKitEvent,
    LiveKitTrackKind, LiveKitTrackSource, start_bbb_mock_server,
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
            mode: BbbMockServerMode::V3Sfu,
            ..Default::default()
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
    assert!(
        extended,
        "Expected breakout remaining time to extend to 1200s"
    );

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
    assert!(
        closed,
        "Expected breakout rooms list to become empty after close_all"
    );

    // 5. Live Polls lifecycle: create -> vote -> publish -> cancel
    client
        .create_poll("Proceed with release?", vec!["Yes".into(), "No".into()])
        .await
        .expect("create poll");
    let created_poll = tokio::time::timeout(Duration::from_secs(3), async {
        while let Ok(ev) = events.recv().await {
            if let BbbEvent::PollUpdated(Some(p)) = ev
                && p.question == "Proceed with release?"
            {
                return Some(p);
            }
        }
        None
    })
    .await
    .unwrap()
    .expect("expected created BBB poll event");
    assert_eq!(created_poll.options.len(), 2);
    assert!(!created_poll.ended);

    client
        .vote_poll(&created_poll.id, vec![created_poll.options[0].id])
        .await
        .expect("vote poll");
    let voted_poll = tokio::time::timeout(Duration::from_secs(3), async {
        while let Ok(ev) = events.recv().await {
            if let BbbEvent::PollUpdated(Some(p)) = ev
                && p.options.first().map(|o| o.vote_count) == Some(1)
            {
                return Some(p);
            }
        }
        None
    })
    .await
    .unwrap()
    .expect("expected poll vote count update");
    assert_eq!(voted_poll.options[0].vote_count, 1);

    client
        .publish_poll_results(&created_poll.id)
        .await
        .expect("publish poll");
    let published = tokio::time::timeout(Duration::from_secs(3), async {
        while let Ok(ev) = events.recv().await {
            if let BbbEvent::PollUpdated(Some(p)) = ev
                && p.published
                && p.ended
            {
                return true;
            }
        }
        false
    })
    .await
    .unwrap_or(false);
    assert!(published, "Expected poll published & ended event");

    client.cancel_poll().await.expect("cancel poll");
    let cleared = tokio::time::timeout(Duration::from_secs(3), async {
        while let Ok(ev) = events.recv().await {
            if matches!(ev, BbbEvent::PollUpdated(None)) {
                return true;
            }
        }
        false
    })
    .await
    .unwrap_or(false);
    assert!(cleared, "Expected poll cleared event after cancel");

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
            mode: BbbMockServerMode::V3Sfu,
            ..Default::default()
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
            mode: BbbMockServerMode::V3Sfu,
            ..Default::default()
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
            && let Some(bytes) = sl.image_bytes.and_then(|b| b.as_arc())
            && String::from_utf8_lossy(&bytes).contains("<svg")
        {
            got_svg_bytes = true;
        }
    }
    assert!(
        got_svg_bytes,
        "Expected real SVG slide bytes from /slides/1.svg"
    );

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
async fn bbb_40_version_detection_and_livekit_signaling() {
    let server = start_bbb_mock_server(
        "127.0.0.1:0".parse().unwrap(),
        BbbMockConfig {
            lobby_delay: Duration::from_millis(30),
            deny_lobby: false,
            moderator: true,
            include_initial_slide: false,
            mode: BbbMockServerMode::V4LiveKit,
            ..Default::default()
        },
    )
    .await
    .expect("start BBB 4.0 LiveKit mock server");

    let client = BbbClient::new().unwrap();
    let mut events = client.subscribe();

    // 1. Probe detects BBB 4.0+ even when `<bbbVersion>` XML tag is blank (via plugin SDK 1.0.x)
    let probe = client.probe(&server.greenlight_url()).await.unwrap();
    assert_eq!(probe.server_version.generation, BbbGeneration::V4);
    assert!(probe.server_version.is_supported());

    // 2. Join receives `meeting_clientSettings` (refines to 4.0.7), LiveKit bridges, and `livekitRooms` JWT
    client
        .join(&server.greenlight_url(), "LiveKit Tester")
        .await
        .expect("BBB 4.0 join");

    let mut lk_ready = false;
    let deadline = tokio::time::Instant::now() + Duration::from_secs(4);
    while tokio::time::Instant::now() < deadline && !lk_ready {
        if let Ok(Ok(BbbEvent::ServerInfo {
            livekit_ready: true,
            ..
        })) = tokio::time::timeout(Duration::from_millis(250), events.recv()).await
        {
            lk_ready = true;
        }
    }
    assert!(
        lk_ready,
        "Expected LiveKit credentials from BBB 4.0 livekitRooms"
    );
    assert_eq!(client.server_version().await.generation, BbbGeneration::V4);
    assert!(client.media_bridges().await.uses_livekit());

    // 3. Connect to LiveKit `/livekit/rtc` using protobuf signaling, publish a track, and exchange SDP
    let (lk_url, lk_token, room_name) = client.livekit_connection_info().await.unwrap();
    assert_eq!(room_name.as_deref(), Some("demo-room-lk"));

    let (lk_client, join_info) = BbbLiveKitClient::connect(&lk_url, &lk_token)
        .await
        .expect("connect LiveKit RTC");
    assert_eq!(join_info.room_name, "demo-room-lk");
    assert_eq!(join_info.server_version, "1.9.1");
    assert_eq!(join_info.other_participants.len(), 1);
    assert_eq!(join_info.other_participants[0].name, "Prof. Ada Lovelace");

    let mut lk_events = lk_client.subscribe();
    let published = lk_client
        .add_track(
            "cid-mic-1",
            "microphone",
            LiveKitTrackKind::Audio,
            LiveKitTrackSource::Microphone,
            0,
            0,
        )
        .await
        .expect("LiveKit add_track");
    assert!(!published.sid.is_empty());
    assert_eq!(published.kind, LiveKitTrackKind::Audio);

    let dummy_offer = "v=0\r\no=- 1 1 IN IP4 127.0.0.1\r\ns=-\r\nt=0 0\r\nm=audio 9 UDP/TLS/RTP/SAVPF 111\r\na=setup:actpass\r\n";
    lk_client.send_offer(dummy_offer, 1).await.unwrap();
    let got_answer = tokio::time::timeout(Duration::from_secs(3), async {
        while let Ok(ev) = lk_events.recv().await {
            if let LiveKitEvent::AnswerReceived { sdp, .. } = ev {
                return sdp.contains("a=setup:active");
            }
        }
        false
    })
    .await
    .unwrap_or(false);
    assert!(got_answer, "Expected LiveKit Publisher SDP Answer");

    lk_client.mute_track(&published.sid, true).await.unwrap();
    lk_client.leave().await.unwrap();
    client.leave().await.unwrap();
    server.shutdown();
}

#[tokio::test]
async fn bbb_30_livekit_token_fallback_and_legacy_2x_rejection() {
    // Part A: BBB 3.0 with LiveKit (`user_current.livekit.livekitToken`)
    let v3_server = start_bbb_mock_server(
        "127.0.0.1:0".parse().unwrap(),
        BbbMockConfig {
            lobby_delay: Duration::from_millis(30),
            deny_lobby: false,
            moderator: true,
            include_initial_slide: false,
            mode: BbbMockServerMode::V3LiveKit,
            ..Default::default()
        },
    )
    .await
    .unwrap();

    let client = BbbClient::new().unwrap();
    let mut events = client.subscribe();
    let probe = client.probe(&v3_server.greenlight_url()).await.unwrap();
    assert_eq!(probe.server_version.generation, BbbGeneration::V3);
    assert_eq!(probe.server_version.label(), "BigBlueButton 3.0.12");

    client
        .join(&v3_server.greenlight_url(), "BBB 3.0 LK Tester")
        .await
        .unwrap();
    let mut lk_ready = false;
    let deadline = tokio::time::Instant::now() + Duration::from_secs(4);
    while tokio::time::Instant::now() < deadline && !lk_ready {
        if let Ok(Ok(BbbEvent::ServerInfo {
            livekit_ready: true,
            ..
        })) = tokio::time::timeout(Duration::from_millis(250), events.recv()).await
        {
            lk_ready = true;
        }
    }
    assert!(
        lk_ready,
        "Expected LiveKit token from BBB 3.0 user_current.livekit"
    );
    let (lk_url, lk_token, _) = client.livekit_connection_info().await.unwrap();
    let (lk_client, join_info) = BbbLiveKitClient::connect(&lk_url, &lk_token)
        .await
        .expect("connect BBB 3.0 LiveKit");
    assert_eq!(join_info.room_name, "demo-room-lk");
    lk_client.leave().await.unwrap();
    client.leave().await.unwrap();
    v3_server.shutdown();

    // Part B: Legacy BBB 2.x server is detected & rejected cleanly before WS connect
    let v2_server = start_bbb_mock_server(
        "127.0.0.1:0".parse().unwrap(),
        BbbMockConfig {
            lobby_delay: Duration::from_millis(10),
            deny_lobby: false,
            moderator: false,
            include_initial_slide: false,
            mode: BbbMockServerMode::Legacy2x,
            ..Default::default()
        },
    )
    .await
    .unwrap();
    let v2_client = BbbClient::new().unwrap();
    let v2_probe = v2_client
        .probe(&v2_server.direct_url("legacy-tok"))
        .await
        .unwrap();
    assert_eq!(v2_probe.server_version.generation, BbbGeneration::Legacy2x);
    assert!(!v2_probe.server_version.is_supported());

    let join_err = v2_client
        .join(&v2_server.direct_url("legacy-tok"), "Guest")
        .await
        .expect_err("BBB 2.x join must be rejected cleanly");
    assert!(
        join_err.to_string().contains("BigBlueButton 3.0+"),
        "unexpected error: {join_err}"
    );
    v2_server.shutdown();
}

#[tokio::test]
async fn bbb_graphql_interrupt_reconnects_and_v4_breakouts_use_seconds_schema() {
    let server = start_bbb_mock_server(
        "127.0.0.1:0".parse().unwrap(),
        BbbMockConfig {
            lobby_delay: Duration::from_millis(20),
            deny_lobby: false,
            moderator: true,
            include_initial_slide: false,
            mode: BbbMockServerMode::V4LiveKit,
            ..Default::default()
        },
    )
    .await
    .unwrap();

    let client = BbbClient::new().unwrap();
    let mut events = client.subscribe();
    client
        .join(&server.direct_url("reconnect-v4-tok"), "Resilient User")
        .await
        .unwrap();

    // Wait for initial Connected state
    let connected = tokio::time::timeout(Duration::from_secs(3), async {
        while let Ok(ev) = events.recv().await {
            if matches!(ev, BbbEvent::StateChanged(BbbState::Connected)) {
                return true;
            }
        }
        false
    })
    .await
    .unwrap_or(false);
    assert!(connected, "Expected initial Connected state");

    // Simulate sudden server/network WebSocket interrupt
    server.simulate_graphql_interrupt().await;

    let mut saw_reconnecting = false;
    let mut saw_reconnected = false;
    let deadline = tokio::time::Instant::now() + Duration::from_secs(5);
    while tokio::time::Instant::now() < deadline && !(saw_reconnecting && saw_reconnected) {
        if let Ok(Ok(ev)) = tokio::time::timeout(Duration::from_millis(300), events.recv()).await {
            match ev {
                BbbEvent::Error(msg) if msg.starts_with("Reconnecting") => {
                    saw_reconnecting = true;
                }
                BbbEvent::StateChanged(BbbState::Connected) if saw_reconnecting => {
                    saw_reconnected = true;
                }
                _ => {}
            }
        }
    }
    assert!(
        saw_reconnecting,
        "Expected Reconnecting event after WS interrupt"
    );
    assert!(
        saw_reconnected,
        "Expected automatic reconnect back to Connected"
    );

    // Verify mutations work immediately after reconnect AND BBB 4.0 uses `durationInSeconds`/`timeInSeconds`
    client
        .create_breakout_rooms(BbbCreateBreakoutRoomsRequest {
            room_count: 2,
            duration_minutes: 10,
            free_join: true,
            record: false,
            room_names: vec!["Alpha".into(), "Beta".into()],
            assignments: vec![],
        })
        .await
        .expect("BBB 4.0 breakoutRoomCreate (durationInSeconds) must succeed after reconnect");

    client
        .extend_breakout_rooms(5)
        .await
        .expect("BBB 4.0 breakoutRoomSetTime (timeInSeconds) must succeed");

    client.leave().await.unwrap();
    server.shutdown();
}

#[tokio::test]
async fn bbb_presentation_slide_navigation_and_upload_roundtrip() {
    let server = start_bbb_mock_server(
        "127.0.0.1:0".parse().unwrap(),
        BbbMockConfig {
            lobby_delay: Duration::from_millis(20),
            ..Default::default()
        },
    )
    .await
    .expect("start BBB mock server");

    let client = BbbClient::new().unwrap();
    let mut events = client.subscribe();
    client
        .join(&server.greenlight_url(), "Presenter Alice")
        .await
        .expect("join BBB mock");

    // 1. Wait for initial slide 1/5
    let mut got_initial = false;
    let deadline = tokio::time::Instant::now() + Duration::from_secs(4);
    while tokio::time::Instant::now() < deadline && !got_initial {
        if let Ok(Ok(BbbEvent::PresentationUpdated(sl))) =
            tokio::time::timeout(Duration::from_millis(250), events.recv()).await
            && sl.presentation_name == "Architecture Slides.pdf"
            && sl.page_num == 1
            && sl.total_pages == 5
        {
            got_initial = true;
        }
    }
    assert!(got_initial, "Expected initial BBB slide 1/5");

    // 2. Navigate to slide 2/5 via `pres_page` + `presentationSetPage`
    client
        .set_presentation_page(2)
        .await
        .expect("set_presentation_page(2)");
    let mut got_page2 = false;
    let deadline = tokio::time::Instant::now() + Duration::from_secs(4);
    while tokio::time::Instant::now() < deadline && !got_page2 {
        if let Ok(Ok(BbbEvent::PresentationUpdated(sl))) =
            tokio::time::timeout(Duration::from_millis(250), events.recv()).await
            && sl.page_num == 2
            && sl.total_pages == 5
            && sl.image_bytes.as_ref().is_some_and(|b| !b.is_empty())
        {
            got_page2 = true;
        }
    }
    assert!(got_page2, "Expected slide 2/5 with fetched SVG bytes");

    // 3. Upload a new presentation PDF via token request + multipart POST
    let sample_pdf = b"%PDF-1.4\n1 0 obj <<>> endobj\ntrailer <<>>\n%%EOF\n";
    client
        .upload_presentation("Q4 Roadmap.pdf", sample_pdf)
        .await
        .expect("upload_presentation");

    let mut got_uploaded_slide = false;
    let deadline = tokio::time::Instant::now() + Duration::from_secs(4);
    while tokio::time::Instant::now() < deadline && !got_uploaded_slide {
        if let Ok(Ok(BbbEvent::PresentationUpdated(sl))) =
            tokio::time::timeout(Duration::from_millis(250), events.recv()).await
            && sl.presentation_name == "Q4 Roadmap.pdf"
            && sl.page_num == 1
            && sl.total_pages == 3
        {
            got_uploaded_slide = true;
        }
    }
    assert!(
        got_uploaded_slide,
        "Expected newly uploaded presentation 'Q4 Roadmap.pdf' (1/3) via pres_page_curr"
    );
    let uploaded = server.uploaded_presentations().await;
    assert_eq!(uploaded.len(), 1);
    assert_eq!(uploaded[0].0, "Q4 Roadmap.pdf");
    assert!(uploaded[0].1 > sample_pdf.len());

    let _ = client.leave().await;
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
    client
        .join(&url, "Conflux Live Tester")
        .await
        .expect("live BBB join");
    let deadline = tokio::time::Instant::now() + Duration::from_secs(8);
    let mut got_connected = false;
    let mut tested_livekit = false;
    while tokio::time::Instant::now() < deadline {
        if let Ok(Ok(ev)) = tokio::time::timeout(Duration::from_millis(500), events.recv()).await {
            match &ev {
                BbbEvent::PresentationUpdated(sl) => {
                    println!(
                        "LIVE BBB EVENT: PresentationUpdated({} p.{}/{}, svg_bytes={})",
                        sl.presentation_name,
                        sl.page_num,
                        sl.total_pages,
                        sl.image_bytes.as_ref().map(|b| b.len()).unwrap_or(0)
                    );
                }
                _ => println!("LIVE BBB EVENT: {ev:?}"),
            }
            if matches!(ev, BbbEvent::StateChanged(BbbState::Connected)) && !got_connected {
                got_connected = true;
                let _ = client
                    .send_chat("Hello from Conflux native Rust client!")
                    .await;
            }
            if matches!(
                ev,
                BbbEvent::ServerInfo {
                    livekit_ready: true,
                    ..
                }
            ) && !tested_livekit
            {
                tested_livekit = true;
                if let Ok((lk_url, lk_token, room)) = client.livekit_connection_info().await {
                    println!("Connecting to LIVE LiveKit RTC at {lk_url} (room={room:?})...");
                    let (lk, info) = BbbLiveKitClient::connect(&lk_url, &lk_token)
                        .await
                        .expect("connect to real BBB 4.0 LiveKit server");
                    println!(
                        "LIVE LIVEKIT JOINED: room={} sid={} server={} ice_servers={} others={}",
                        info.room_name,
                        info.room_sid,
                        info.server_version,
                        info.ice_servers.len(),
                        info.other_participants.len()
                    );
                    let _ = lk.leave().await;
                }
            }
        }
    }
    println!(
        "FINAL DETECTED SERVER: version={:?} bridges={:?}",
        client.server_version().await,
        client.media_bridges().await
    );
    let _ = client.leave().await;
}
