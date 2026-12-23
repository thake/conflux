use conflux_cms::client::build_default_stream_selection;
use conflux_cms::{
    CmsClient, CmsError, CmsEvent, CmsIceCandidate, CmsOfferStream, CmsSessionState,
    CmsStreamPurpose, MockCmsConfig, MockCmsServer,
};
use std::time::Duration;

#[tokio::test]
async fn cms_full_lifecycle_both_url_formats_chat_hand_and_sdp() {
    let mock = MockCmsServer::start(MockCmsConfig {
        expected_numeric_id: Some("5543327".into()),
        expected_passcode: Some("9850559056".into()),
        ..Default::default()
    })
    .await;

    // 1. Test /en-US/meeting/<id>?passcode=<passcode> format!
    let url = mock.locale_meeting_url("en-US", "5543327", "9850559056");
    let probe = CmsClient::probe(&url).await.expect("probe should succeed");
    assert!(probe.configuration_reachable);
    assert_eq!(probe.server_version.as_deref(), Some("3.9.0-mock"));

    let (client, mut rx) = CmsClient::join(&url, "Alice")
        .await
        .expect("join should succeed");

    // Verify initial roster (self + CMS Remote Presenter) and call info arrive.
    let mut saw_remote = false;
    let mut saw_call_info = false;
    let deadline = tokio::time::Instant::now() + Duration::from_secs(3);
    while tokio::time::Instant::now() < deadline && !(saw_remote && saw_call_info) {
        if let Ok(Ok(ev)) = tokio::time::timeout(Duration::from_millis(500), rx.recv()).await {
            match ev {
                CmsEvent::ParticipantUpsert(p) if p.display_name == "CMS Remote Presenter" => {
                    saw_remote = true;
                }
                CmsEvent::CallInfoUpdated(info)
                    if info.name.as_deref() == Some("CMS Mock Meeting") =>
                {
                    saw_call_info = true;
                }
                _ => {}
            }
        }
    }
    assert!(saw_remote, "expected remote CMS participant upsert");
    assert!(saw_call_info, "expected CMS call info update");

    // 2. Send Unified Plan SDP offer & verify Answer + Stream Advertisement + Stream Selection.
    let offer_streams = vec![
        CmsOfferStream {
            purpose: CmsStreamPurpose::Main,
            audio_stream_identifier: Some("0".into()),
            video_stream_identifier: Some("1".into()),
        },
        CmsOfferStream {
            purpose: CmsStreamPurpose::Extended,
            audio_stream_identifier: None,
            video_stream_identifier: Some("2".into()),
        },
    ];
    let cands = vec![CmsIceCandidate {
        candidate: "candidate:1 1 udp 2122260223 127.0.0.1 50000 typ host".into(),
        sdp_mid: Some("0".into()),
        sdp_mline_index: Some(0),
        username_fragment: Some("ufrg".into()),
    }];
    client
        .send_offer("v=0\r\na=setup:actpass\r\n", &cands, &offer_streams)
        .await
        .expect("send_offer should succeed");

    let mut saw_answer = false;
    let mut advertised = Vec::new();
    let deadline = tokio::time::Instant::now() + Duration::from_secs(3);
    while tokio::time::Instant::now() < deadline && !(saw_answer && !advertised.is_empty()) {
        if let Ok(Ok(ev)) = tokio::time::timeout(Duration::from_millis(500), rx.recv()).await {
            match ev {
                CmsEvent::RemoteSdpAnswer { sdp } => {
                    assert!(sdp.contains("a=setup:active"));
                    saw_answer = true;
                }
                CmsEvent::StreamsAdvertised { streams } => {
                    advertised = streams;
                }
                _ => {}
            }
        }
    }
    assert!(saw_answer, "expected remote SDP answer");
    assert_eq!(
        advertised.len(),
        2,
        "expected Main + Extended advertisements"
    );

    let sel = build_default_stream_selection(&advertised, true, true, true);
    client
        .send_stream_selection(&sel)
        .await
        .expect("send_stream_selection should succeed");
    assert_eq!(mock.received_selection_count().await, 1);

    // 3. Send public chat & raise hand.
    client
        .send_chat("Hello Cisco Meeting Server!")
        .await
        .expect("send_chat should succeed");
    client
        .set_hand_raised(true)
        .await
        .expect("set_hand_raised should succeed");

    let mut saw_chat = false;
    let mut saw_hand = false;
    let deadline = tokio::time::Instant::now() + Duration::from_secs(3);
    while tokio::time::Instant::now() < deadline && !(saw_chat && saw_hand) {
        if let Ok(Ok(ev)) = tokio::time::timeout(Duration::from_millis(500), rx.recv()).await {
            match ev {
                CmsEvent::ChatMessage(m) if m.body == "Hello Cisco Meeting Server!" => {
                    saw_chat = true;
                }
                CmsEvent::ParticipantUpsert(p) if p.display_name == "Alice" && p.hand_raised() => {
                    saw_hand = true;
                }
                _ => {}
            }
        }
    }
    assert!(saw_chat, "expected echoed CMS chat message");
    assert!(saw_hand, "expected raised hand participant update");

    client.leave().await.expect("leave should succeed");
}

#[tokio::test]
async fn cms_invited_sf_and_invalid_secret_and_lobby_and_reconnect() {
    // 1. /invited.sf?id=...&secret=... with wrong secret returns Unauthorized.
    let auth_mock = MockCmsServer::start(MockCmsConfig {
        expected_numeric_id: Some("10091500".into()),
        expected_secret: Some("GoodSecret".into()),
        ..Default::default()
    })
    .await;
    let bad_url = auth_mock.invited_sf_url("10091500", "WrongSecret");
    let err = CmsClient::join(&bad_url, "Bob")
        .await
        .err()
        .expect("wrong secret must fail");
    assert!(matches!(err, CmsError::Unauthorized(_)), "got {err:?}");

    // 2. Lobby waiting -> admitted flow.
    let lobby_mock = MockCmsServer::start(MockCmsConfig {
        lobby_delay_ms: Some(150),
        deny_lobby: false,
        ..Default::default()
    })
    .await;
    let (client, mut rx) =
        CmsClient::join(&lobby_mock.invited_sf_url("10091500", "GoodSecret"), "Bob")
            .await
            .expect("lobby join should succeed");
    let mut saw_lobby = false;
    let mut saw_admitted = false;
    let deadline = tokio::time::Instant::now() + Duration::from_secs(3);
    while tokio::time::Instant::now() < deadline && !(saw_lobby && saw_admitted) {
        if let Ok(Ok(CmsEvent::StateChanged(st))) =
            tokio::time::timeout(Duration::from_millis(500), rx.recv()).await
        {
            if st == CmsSessionState::InLobby {
                saw_lobby = true;
            } else if saw_lobby && st == CmsSessionState::Connected {
                saw_admitted = true;
            }
        }
    }
    assert!(saw_lobby && saw_admitted, "expected InLobby -> Connected");
    client.leave().await.unwrap();

    // 3. Transient WS drop triggers automatic reconnect.
    let drop_mock = MockCmsServer::start(MockCmsConfig {
        drop_ws_once: true,
        ..Default::default()
    })
    .await;
    let (client, mut rx) = CmsClient::join(&drop_mock.invited_sf_url("10091500", "s"), "Carol")
        .await
        .expect("join should succeed");
    let mut saw_reconnecting = false;
    let mut saw_reconnected = false;
    let deadline = tokio::time::Instant::now() + Duration::from_secs(5);
    while tokio::time::Instant::now() < deadline && !(saw_reconnecting && saw_reconnected) {
        if let Ok(Ok(CmsEvent::StateChanged(st))) =
            tokio::time::timeout(Duration::from_millis(500), rx.recv()).await
        {
            if st == CmsSessionState::Reconnecting {
                saw_reconnecting = true;
            } else if saw_reconnecting && st == CmsSessionState::Connected {
                saw_reconnected = true;
            }
        }
    }
    assert!(
        saw_reconnecting && saw_reconnected,
        "expected Reconnecting -> Connected after WS drop"
    );
    client.leave().await.unwrap();
}
