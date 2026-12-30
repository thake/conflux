use super::*;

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

    // 3. Wrong passcode returns CoreError::PasscodeRequired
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
        matches!(err, CoreError::PasscodeRequired(_)),
        "expected CoreError::PasscodeRequired on 401 invalidPasscode, got {err:?}"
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

#[tokio::test]
async fn cms_screenshare_takeover_preempts_local_switches_to_remote_and_allows_retakeover() {
    use conflux_media::webrtc::{WebRtcHandle, WebRtcPeer};
    use std::sync::Arc;
    use tokio::sync::Mutex;

    let server_peers: Arc<Mutex<Vec<WebRtcHandle>>> = Arc::new(Mutex::new(Vec::new()));
    let peers_cb = Arc::clone(&server_peers);
    let offer_handler = Arc::new(move |offer_sdp: String| {
        let peers = Arc::clone(&peers_cb);
        Box::pin(async move {
            let mut guard = peers.lock().await;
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
        remote_presenter_takeover_after_ms: Some(900),
        offer_handler: Some(offer_handler),
        ..Default::default()
    })
    .await;

    let mut cms = CmsBackend::new();
    let mut rx = cms.subscribe();
    cms.join(
        &mock.locale_meeting_url("en-US", "5543327", "9850559056"),
        "CMS Local Sharer",
    )
    .await
    .expect("join CMS");
    let bridge = cms
        .start_webrtc_media()
        .await
        .expect("start CMS media")
        .expect("CMS bridge");

    // 1. Local peer starts Extended screen share -> sends a=sendonly re-offer #2
    bridge
        .cmd_tx
        .send(WebRtcMediaCommand::SetScreenShareActive {
            active: true,
            width: 1280,
            height: 720,
            has_audio: false,
        })
        .await
        .expect("start local share");
    let d1 = tokio::time::Instant::now() + Duration::from_secs(4);
    while tokio::time::Instant::now() < d1 && mock.received_offer_count().await < 2 {
        tokio::time::sleep(Duration::from_millis(30)).await;
    }
    assert!(
        mock.received_offers()
            .await
            .last()
            .is_some_and(|o| o.contains("a=sendonly")),
        "Local CMS share must send Extended a=sendonly re-offer"
    );

    // 2. Remote presenter takes over -> ServerStreamSelection(Extended=false) + participant sharing=true
    let mut saw_stopped = false;
    let mut saw_remote_started = false;
    let d2 = tokio::time::Instant::now() + Duration::from_secs(5);
    while tokio::time::Instant::now() < d2 && !(saw_stopped && saw_remote_started) {
        if let Ok(Ok(ev)) = tokio::time::timeout(Duration::from_millis(200), rx.recv()).await {
            match ev {
                ConferenceEvent::ScreenShareStopped { .. } => saw_stopped = true,
                ConferenceEvent::ScreenShareStarted { presenter_name, .. }
                    if presenter_name == "CMS Remote Presenter" =>
                {
                    saw_remote_started = true;
                }
                _ => {}
            }
        }
    }
    assert!(
        saw_stopped,
        "Expected CMS preemption to emit ScreenShareStopped"
    );
    assert!(
        saw_remote_started,
        "Expected CMS remote presenter takeover to emit ScreenShareStarted(CMS Remote Presenter)"
    );

    // Client must automatically renegotiate Extended back to a=recvonly (offer #3)
    let d3 = tokio::time::Instant::now() + Duration::from_secs(4);
    while tokio::time::Instant::now() < d3 && mock.received_offer_count().await < 3 {
        tokio::time::sleep(Duration::from_millis(30)).await;
    }
    let offers_after_preempt = mock.received_offers().await;
    assert!(
        offers_after_preempt.len() >= 3
            && offers_after_preempt
                .last()
                .is_some_and(|o| !o.contains("a=sendonly")),
        "Expected CMS preemption to renegotiate Extended m-line back to recvonly (offers={})",
        offers_after_preempt.len()
    );

    // 3. Reverse takeover: Local peer clicks Share again -> fresh a=sendonly re-offer #4
    let count_before = offers_after_preempt.len();
    bridge
        .cmd_tx
        .send(WebRtcMediaCommand::SetScreenShareActive {
            active: true,
            width: 1280,
            height: 720,
            has_audio: false,
        })
        .await
        .expect("retakeover share");
    let d4 = tokio::time::Instant::now() + Duration::from_secs(4);
    while tokio::time::Instant::now() < d4 && mock.received_offer_count().await <= count_before {
        tokio::time::sleep(Duration::from_millis(30)).await;
    }
    let final_offers = mock.received_offers().await;
    assert!(
        final_offers.len() > count_before
            && final_offers
                .last()
                .is_some_and(|o| o.contains("a=sendonly")),
        "Expected reverse CMS screen-share takeover to send fresh a=sendonly re-offer"
    );

    cms.leave().await.expect("clean CMS leave");
    for p in server_peers.lock().await.drain(..) {
        p.stop();
    }
}
