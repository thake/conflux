use super::*;
use crate::{MockCmsConfig, MockCmsServer};
use conflux_core::ProtocolRegistry;
use conflux_rtc::webrtc::{WebRtcMediaKind, WebRtcOutboundSample};

fn default_registry() -> ProtocolRegistry {
    let mut reg = ProtocolRegistry::new();
    reg.register(Box::new(CmsProvider));
    reg
}

#[test]
fn prepares_cms_sdp_offer_single_ssrc_and_reoffer_version() {
    let raw_offer = "\
v=0\r\n\
o=str0m-0.26.0 12345 2 IN IP4 0.0.0.0\r\n\
s=-\r\n\
t=0 0\r\n\
a=msid-semantic: WMS main-stream recv-stream\r\n\
m=audio 9 UDP/TLS/RTP/SAVPF 111\r\n\
c=IN IP4 0.0.0.0\r\n\
a=ice-ufrag:AbCd\r\n\
a=candidate:1 1 udp 2130706175 192.168.1.10 50000 typ host\r\n\
a=candidate:2 1 udp 1694498815 198.51.100.1 50001 typ srflx\r\n\
a=sendrecv\r\n\
a=msid:main-stream audio-track\r\n\
a=ssrc:1111 cname:audio\r\n\
m=video 9 UDP/TLS/RTP/SAVPF 96 97\r\n\
c=IN IP4 0.0.0.0\r\n\
a=sendrecv\r\n\
a=msid:main-stream video-track\r\n\
a=ssrc:2222 cname:video\r\n\
a=ssrc:3333 cname:video\r\n\
a=ssrc-group:FID 2222 3333\r\n\
m=video 9 UDP/TLS/RTP/SAVPF 96 97\r\n\
c=IN IP4 0.0.0.0\r\n\
a=recvonly\r\n\
a=msid:recv-stream recv-track\r\n\
a=ssrc:4444 cname:screen\r\n\
a=ssrc:5555 cname:screen\r\n\
a=ssrc-group:FID 4444 5555\r\n";

    // Extract candidates BEFORE prepare_cms_sdp_offer strips inline a=candidate: lines.
    let cands = extract_cms_candidates(raw_offer, &[Some("0"), Some("1"), Some("2")]);
    assert_eq!(cands.len(), 6);
    // Candidates must be grouped by m-line (0, 0, 1, 1, 2, 2) with usernameFragment populated.
    let mlines: Vec<Option<u16>> = cands.iter().map(|c| c.sdp_mline_index).collect();
    assert_eq!(
        mlines,
        vec![Some(0), Some(0), Some(1), Some(1), Some(2), Some(2)]
    );
    assert!(
        cands
            .iter()
            .all(|c| c.username_fragment.as_deref() == Some("AbCd"))
    );

    let cname = generate_cms_cname();
    let prepared = prepare_cms_sdp_offer(raw_offer, 3, &cname);
    let prepared_reoffer = prepare_cms_sdp_offer(raw_offer, 4, &cname);
    assert!(prepared.contains("o=- 12345 3 IN IP4 127.0.0.1"));
    assert!(prepared_reoffer.contains("o=- 12345 4 IN IP4 127.0.0.1"));
    assert!(!prepared.contains("str0m"));
    assert!(!prepared.contains("a=ssrc-group:FID"));
    assert!(!prepared.contains("a=msid:recv-stream"));
    // Orphaned recvonly stream ID must be pruned from a=msid-semantic: WMS
    assert!(
        prepared.contains("a=msid-semantic: WMS main-stream\r\n"),
        "expected pruned msid-semantic, got:\n{prepared}"
    );
    assert!(!prepared.contains("recv-stream"));
    // Inline a=candidate: stripped (sent via JSON candidates array like Chrome SPA)
    assert!(!prepared.contains("a=candidate:"));
    let cnames: Vec<&str> = prepared
        .lines()
        .filter_map(|l| l.split_once(" cname:").map(|(_, c)| c))
        .collect();
    let reoffer_cnames: Vec<&str> = prepared_reoffer
        .lines()
        .filter_map(|l| l.split_once(" cname:").map(|(_, c)| c))
        .collect();
    assert_eq!(cnames.len(), 2);
    assert_eq!(cnames[0], cnames[1], "audio and video must share one CNAME");
    assert_eq!(cnames[0], cname);
    assert_eq!(
        reoffer_cnames, cnames,
        "mid-call re-offers must preserve immutable RFC 3550 CNAME"
    );
    assert_eq!(cnames[0].len(), 16);
    assert!(cnames[0].chars().all(|c| c.is_ascii_alphanumeric()));
    assert!(!prepared.contains("a=ssrc:3333"));
    assert!(!prepared.contains("a=ssrc:4444"));
    assert!(!prepared.contains("a=ssrc:5555"));
}

#[test]
fn normalizes_real_acano_cms_sdp_answer_for_str0m() {
    let raw_acano = "\
v=0\r\n\
o=Acano 0 0 IN IP4 10.0.0.2\r\n\
s=-\r\n\
c=IN IP4 10.0.0.2\r\n\
b=CT:1500\r\n\
t=0 0\r\n\
a=setup:active\r\n\
a=ice-ufrag:abcd\r\n\
a=ice-pwd:0123456789abcdefghijkl\r\n\
a=fingerprint:sha-256 00:11:22:33:44:55:66:77:88:99:AA:BB:CC:DD:EE:FF:00:11:22:33:44:55:66:77:88:99:AA:BB:CC:DD:EE:FF\r\n\
a=group:BUNDLE a0 v1 s2\r\n\
m=audio 40000 RTP/SAVPF 111\r\n\
a=rtcp-mux\r\n\
a=sendrecv\r\n\
a=candidate:1 1 udp 2130706431 10.0.0.2 40000 typ host \r\n\
a=rtpmap:111 opus/48000/2\r\n\
a=mid:a0\r\n\
m=video 40000 RTP/SAVPF 96\r\n\
b=TIAS:1500000\r\n\
a=rtcp-mux\r\n\
a=sendrecv\r\n\
a=rtcp-fb:* nack pli\r\n\
a=rtpmap:96 VP8/90000\r\n\
a=mid:v1\r\n\
m=video 40000 RTP/SAVPF 96 97\r\n\
b=TIAS:1500000\r\n\
a=rtcp-mux\r\n\
a=sendrecv\r\n\
a=rtpmap:96 VP8/90000\r\n\
a=rtpmap:97 rtx/90000\r\n\
a=rtpmap:97 rtx/90000\r\n\
a=mid:s2\r\n";

    let norm = normalize_cms_sdp_answer(raw_acano);
    assert!(norm.contains("m=audio 40000 UDP/TLS/RTP/SAVPF 111"));
    assert!(norm.contains("m=video 40000 UDP/TLS/RTP/SAVPF 96"));
    assert!(norm.contains("a=rtcp-fb:96 nack pli"));
    assert!(!norm.contains("a=rtcp-fb:* "));
    assert_eq!(norm.matches("a=rtpmap:97 ").count(), 1);
    // Ensure RFC 4566 ordering: b=TIAS appears before any a= line inside the video section.
    let vid_section = norm
        .split("m=video 40000 UDP/TLS/RTP/SAVPF 96\r\n")
        .nth(1)
        .unwrap();
    let b_pos = vid_section.find("b=TIAS:1500000").unwrap();
    let a_pos = vid_section.find("a=").unwrap();
    assert!(
        b_pos < a_pos,
        "b= line must precede a= lines in SDP m-section"
    );
}

#[tokio::test]
async fn cms_provider_detect_probe_join_real_str0m_media_and_leave() {
    let server_peer_holder: Arc<Mutex<Option<WebRtcHandle>>> = Arc::new(Mutex::new(None));
    let holder_cb = Arc::clone(&server_peer_holder);
    let offer_handler = Arc::new(move |offer_sdp: String| {
        let holder = Arc::clone(&holder_cb);
        Box::pin(async move {
            let mut guard = holder.lock().await;
            if let Some(existing) = guard.as_ref() {
                return existing.accept_reoffer(&offer_sdp).await.ok();
            }
            let bind: SocketAddr = "127.0.0.1:0".parse().unwrap();
            let (peer, answer_sdp) = WebRtcPeer::accept_offer(&offer_sdp, bind).await.ok()?;
            let handle = peer.start();
            *guard = Some(handle);
            Some(answer_sdp)
        }) as std::pin::Pin<Box<dyn std::future::Future<Output = Option<String>> + Send>>
    });

    let mock = MockCmsServer::start(MockCmsConfig {
        expected_numeric_id: Some("5543327".into()),
        expected_passcode: Some("9850559056".into()),
        offer_handler: Some(offer_handler),
        ..Default::default()
    })
    .await;

    let url = mock.locale_meeting_url("en-US", "5543327", "9850559056");
    let reg = default_registry();
    let provider = reg.detect(&url).expect("registry must auto-detect CMS URL");
    assert_eq!(provider.protocol_id(), "cms");
    assert!(provider.matches_url(&url) >= 90);

    let mut backend = provider.create_backend().unwrap();
    let report = backend.probe(&url).await.expect("CMS probe should succeed");
    assert_eq!(report.protocol_id, "cms");
    assert!(report.summary.contains("Cisco Meeting Server"));

    let mut events = backend.subscribe();
    backend
        .join(&url, "Conflux Tester")
        .await
        .expect("CMS join should succeed");

    let bridge = backend
        .start_webrtc_media()
        .await
        .expect("start_webrtc_media should succeed")
        .expect("CMS must return ConferenceMediaBridge");

    // Wait for real str0m DTLS-SRTP connection on mock CMS server peer and send Opus + VP8 + ScreenVideo!
    let deadline = tokio::time::Instant::now() + Duration::from_secs(6);
    let mut connected = false;
    while tokio::time::Instant::now() < deadline {
        if let Some(sp) = server_peer_holder.lock().await.as_ref()
            && sp.is_connected()
        {
            connected = true;
            break;
        }
        tokio::time::sleep(Duration::from_millis(50)).await;
    }
    assert!(connected, "CMS str0m DTLS-SRTP peer did not connect");

    // Activate Extended screen share transceiver via SDP renegotiation, then push all 3 streams!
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

    // Push Opus audio + camera + screen share frames matching the negotiated codec to verify all 3 transceivers!
    let neg_codec = *bridge.negotiated_video_codec.borrow();
    let sample_video = if neg_codec == conflux_rtc::VideoCodec::H264 {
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

    let deadline = tokio::time::Instant::now() + Duration::from_secs(3);
    let (mut rx_a, mut rx_v) = (0, 0);
    while tokio::time::Instant::now() < deadline {
        if let Some(sp) = server_peer_holder.lock().await.as_ref() {
            rx_a = sp.rx_audio_count();
            rx_v = sp.rx_video_count();
            if rx_a > 0 && rx_v >= 2 {
                break;
            }
        }
        tokio::time::sleep(Duration::from_millis(40)).await;
    }
    assert!(rx_a > 0, "expected CMS server peer to receive Opus audio");
    assert!(
        rx_v >= 2,
        "expected CMS server peer to receive camera + screen video frames, got {rx_v}"
    );

    // Chat + Raise hand roundtrip via MeetingBackend trait
    backend
        .send_chat("Hi from Conflux CMS!")
        .await
        .expect("CMS chat should succeed");
    backend
        .set_raise_hand(true)
        .await
        .expect("CMS raise hand should succeed");

    let mut saw_chat = false;
    let deadline = tokio::time::Instant::now() + Duration::from_secs(3);
    while tokio::time::Instant::now() < deadline && !saw_chat {
        if let Ok(Ok(ConferenceEvent::ChatReceived(msg))) =
            tokio::time::timeout(Duration::from_millis(300), events.recv()).await
            && msg.text == "Hi from Conflux CMS!"
        {
            saw_chat = true;
        }
    }
    assert!(saw_chat, "expected ChatReceived event from CMS");

    backend.leave().await.expect("CMS leave should succeed");
    if let Some(sp) = server_peer_holder.lock().await.take() {
        sp.stop();
    }
}

#[tokio::test]
async fn cms_host_moderation_mute_admit_kick_and_spotlight_e2e() {
    let server = crate::mock_server::MockCmsServer::start(crate::mock_server::MockCmsConfig {
        expected_numeric_id: Some("777001".into()),
        expected_passcode: Some("hostpass".into()),
        join_as_host: true,
        ..Default::default()
    })
    .await;
    let url = server.locale_meeting_url("de-DE", "777001", "hostpass");
    let remote_guid = server.remote_participant_guid().to_string();

    let mut backend = CmsBackend::new();
    let mut events = backend.subscribe();
    backend.join(&url, "CMS Host").await.expect("host join CMS");

    // Wait until self ParticipantUpsert upgrades capabilities to moderator_controls=true
    let deadline = tokio::time::Instant::now() + Duration::from_secs(4);
    let mut upgraded = false;
    while tokio::time::Instant::now() < deadline && !upgraded {
        if let Ok(Ok(ConferenceEvent::CapabilitiesChanged(caps))) =
            tokio::time::timeout(Duration::from_millis(200), events.recv()).await
            && caps.moderator_controls
        {
            upgraded = true;
        }
    }
    assert!(
        upgraded,
        "CMS host should emit CapabilitiesChanged(moderator_controls=true)"
    );
    assert!(backend.capabilities().moderator_controls);

    let mod_ctl = backend
        .moderation()
        .expect("CMS host must expose ModeratorController");

    // Wait briefly for remote participant to populate roster
    let r_deadline = tokio::time::Instant::now() + Duration::from_secs(2);
    while tokio::time::Instant::now() < r_deadline
        && !backend
            .participants()
            .await
            .iter()
            .any(|p| p.id == remote_guid)
    {
        tokio::time::sleep(Duration::from_millis(40)).await;
    }

    // Exercise every CMS host moderation RPC: mute, unmute, mute_all, admit_guest, spotlight, kick
    mod_ctl
        .mute_participant(&remote_guid, true)
        .await
        .expect("mute_participant");
    mod_ctl
        .mute_participant(&remote_guid, false)
        .await
        .expect("unmute_participant");
    mod_ctl.mute_all(false).await.expect("mute_all");
    mod_ctl
        .admit_guest("lobby-guest-1", true)
        .await
        .expect("admit_guest allow");
    mod_ctl
        .admit_guest("lobby-guest-2", false)
        .await
        .expect("admit_guest deny");
    mod_ctl
        .assign_presenter(&remote_guid)
        .await
        .expect("assign_presenter spotlight");
    mod_ctl
        .kick_participant(&remote_guid)
        .await
        .expect("kick_participant");

    let ops = server.received_moderation_ops().await;
    assert!(
        ops.iter().any(|(m, p, d)| {
            m == "PUT"
                && p == &format!("/api/call/participants/{remote_guid}")
                && d.get("audioMuted").and_then(|v| v.as_bool()) == Some(true)
        }),
        "expected PUT audioMuted=true, got {ops:?}"
    );
    assert!(
        ops.iter().any(|(m, p, d)| {
            m == "PUT"
                && p == "/api/call/participants/lobby-guest-1"
                && d.get("awaitingActivation").and_then(|v| v.as_bool()) == Some(false)
        }),
        "expected PUT awaitingActivation=false, got {ops:?}"
    );
    assert!(
        ops.iter()
            .any(|(m, p, _)| { m == "DELETE" && p == "/api/call/participants/lobby-guest-2" }),
        "expected DELETE deny lobby guest, got {ops:?}"
    );
    assert!(
        ops.iter().any(|(m, p, d)| {
            m == "PUT"
                && p == &format!("/api/call/participants/{remote_guid}")
                && d.get("isImportant").and_then(|v| v.as_bool()) == Some(true)
        }),
        "expected PUT isImportant=true, got {ops:?}"
    );
    assert!(
        ops.iter().any(|(m, p, _)| {
            m == "DELETE" && p == &format!("/api/call/participants/{remote_guid}")
        }),
        "expected DELETE kick participant, got {ops:?}"
    );

    backend.leave().await.expect("host leave CMS");
}

#[tokio::test]
async fn cms_can_reshare_after_server_preempts_extended_stream() {
    let server_peer_holder: Arc<Mutex<Option<WebRtcHandle>>> = Arc::new(Mutex::new(None));
    let holder_cb = Arc::clone(&server_peer_holder);
    let offer_handler = Arc::new(move |offer_sdp: String| {
        let holder = Arc::clone(&holder_cb);
        Box::pin(async move {
            let mut guard = holder.lock().await;
            if let Some(existing) = guard.as_ref() {
                return existing.accept_reoffer(&offer_sdp).await.ok();
            }
            let bind: SocketAddr = "127.0.0.1:0".parse().unwrap();
            let (peer, answer_sdp) = WebRtcPeer::accept_offer(&offer_sdp, bind).await.ok()?;
            let handle = peer.start();
            *guard = Some(handle);
            Some(answer_sdp)
        }) as std::pin::Pin<Box<dyn std::future::Future<Output = Option<String>> + Send>>
    });

    let mock = MockCmsServer::start(MockCmsConfig {
        expected_numeric_id: Some("5543327".into()),
        expected_passcode: Some("9850559056".into()),
        offer_handler: Some(offer_handler),
        stop_screenshare_after_ms: Some(900),
        ..Default::default()
    })
    .await;

    let url = mock.locale_meeting_url("en-US", "5543327", "9850559056");
    let reg = default_registry();
    let mut backend = reg.create_backend_for_url(&url).unwrap();
    let mut events = backend.subscribe();
    backend.join(&url, "CMS Presenter").await.expect("join CMS");

    let bridge = backend
        .start_webrtc_media()
        .await
        .expect("start CMS media")
        .expect("CMS media bridge");

    // Wait for initial SDP offer (offer #1)
    let d1 = tokio::time::Instant::now() + Duration::from_secs(4);
    while tokio::time::Instant::now() < d1 && mock.received_offer_count().await < 1 {
        tokio::time::sleep(Duration::from_millis(30)).await;
    }
    assert_eq!(mock.received_offer_count().await, 1);

    // Start screen share -> triggers re-offer #2
    bridge
        .cmd_tx
        .send(WebRtcMediaCommand::SetScreenShareActive {
            active: true,
            width: 1280,
            height: 720,
            has_audio: false,
        })
        .await
        .unwrap();
    let d2 = tokio::time::Instant::now() + Duration::from_secs(4);
    while tokio::time::Instant::now() < d2 && mock.received_offer_count().await < 2 {
        tokio::time::sleep(Duration::from_millis(30)).await;
    }
    assert_eq!(
        mock.received_offer_count().await,
        2,
        "initial screen share must send re-offer #2"
    );

    // Wait for mock server to preempt our Extended stream via ServerStreamSelection(false)
    let mut saw_stopped = false;
    let d3 = tokio::time::Instant::now() + Duration::from_secs(4);
    while tokio::time::Instant::now() < d3 && !saw_stopped {
        if let Ok(Ok(ConferenceEvent::ScreenShareStopped { .. })) =
            tokio::time::timeout(Duration::from_millis(200), events.recv()).await
        {
            saw_stopped = true;
        }
    }
    assert!(
        saw_stopped,
        "expected ServerStreamSelection(extended=false) to emit ScreenShareStopped"
    );

    // Wait briefly for ServerStreamSelection(false) RecvOnly sync to settle before re-sharing
    tokio::time::sleep(Duration::from_millis(120)).await;
    let offers_before_reshare = mock.received_offer_count().await;

    // Now user clicks Share again -> must send a fresh SendOnly re-offer (not silently dropped!)
    bridge
        .cmd_tx
        .send(WebRtcMediaCommand::SetScreenShareActive {
            active: true,
            width: 1280,
            height: 720,
            has_audio: false,
        })
        .await
        .unwrap();
    let d4 = tokio::time::Instant::now() + Duration::from_secs(3);
    while tokio::time::Instant::now() < d4
        && mock.received_offer_count().await <= offers_before_reshare
    {
        tokio::time::sleep(Duration::from_millis(40)).await;
    }
    let all_offers = mock.received_offers().await;
    assert!(
        all_offers.len() > offers_before_reshare
            && all_offers
                .last()
                .is_some_and(|sdp| sdp.contains("a=sendonly")),
        "R2.13: re-sharing after CMS ServerStreamSelection(extended=false) must send a fresh a=sendonly re-offer (before={offers_before_reshare}, total={})",
        all_offers.len()
    );

    backend.leave().await.expect("leave CMS");
}

#[tokio::test]
async fn cms_join_with_lobby_emits_single_connected_and_stays_in_lobby() {
    let mock = MockCmsServer::start(MockCmsConfig {
        expected_numeric_id: Some("5543327".into()),
        expected_passcode: Some("9850559056".into()),
        lobby_delay_ms: Some(1200),
        ..Default::default()
    })
    .await;

    let url = mock.locale_meeting_url("en-US", "5543327", "9850559056");
    let reg = default_registry();
    let mut backend = reg.create_backend_for_url(&url).unwrap();
    let mut events = backend.subscribe();
    backend
        .join(&url, "CMS Lobby Guest")
        .await
        .expect("join CMS");

    let mut states = Vec::new();
    let deadline = tokio::time::Instant::now() + Duration::from_millis(350);
    while tokio::time::Instant::now() < deadline {
        if let Ok(Ok(ConferenceEvent::StateChanged(st))) =
            tokio::time::timeout(Duration::from_millis(40), events.recv()).await
        {
            states.push(st);
        }
    }
    let connected_count = states
        .iter()
        .filter(|s| matches!(s, ConferenceState::Connected))
        .count();
    assert_eq!(
        connected_count, 0,
        "R6.5: CmsBackend::join must NOT emit premature ConferenceState::Connected before InLobby (states={states:?})"
    );
    assert_eq!(
        states.last(),
        Some(&ConferenceState::InLobby),
        "R6.5: Lobby guest must remain in ConferenceState::InLobby while awaitingActivation (states={states:?})"
    );

    backend.leave().await.expect("leave CMS");
}

#[tokio::test]
async fn cms_extended_presentation_stream_is_tagged_as_screen_video() {
    let server_peer_holder: Arc<Mutex<Option<WebRtcHandle>>> = Arc::new(Mutex::new(None));
    let holder_cb = Arc::clone(&server_peer_holder);
    let offer_handler = Arc::new(move |offer_sdp: String| {
        let holder = Arc::clone(&holder_cb);
        Box::pin(async move {
            let mut guard = holder.lock().await;
            if let Some(existing) = guard.as_ref() {
                return existing.accept_reoffer(&offer_sdp).await.ok();
            }
            let bind: SocketAddr = "127.0.0.1:0".parse().unwrap();
            let (peer, answer_sdp) = WebRtcPeer::accept_offer(&offer_sdp, bind).await.ok()?;
            let handle = peer.start();
            *guard = Some(handle);
            Some(answer_sdp)
        }) as std::pin::Pin<Box<dyn std::future::Future<Output = Option<String>> + Send>>
    });

    let mock = MockCmsServer::start(MockCmsConfig {
        expected_numeric_id: Some("5543327".into()),
        expected_passcode: Some("9850559056".into()),
        offer_handler: Some(offer_handler),
        ..Default::default()
    })
    .await;

    let url = mock.locale_meeting_url("en-US", "5543327", "9850559056");
    let reg = default_registry();
    let mut backend = reg.create_backend_for_url(&url).unwrap();
    backend.join(&url, "CMS Viewer").await.expect("join CMS");

    let mut bridge = backend
        .start_webrtc_media()
        .await
        .expect("start CMS media")
        .expect("CMS media bridge");

    let deadline = tokio::time::Instant::now() + Duration::from_secs(6);
    let mut connected = false;
    while tokio::time::Instant::now() < deadline {
        if let Some(sp) = server_peer_holder.lock().await.as_ref()
            && sp.is_connected()
        {
            connected = true;
            break;
        }
        tokio::time::sleep(Duration::from_millis(40)).await;
    }
    assert!(connected, "CMS str0m peer did not connect");

    // Server sends a presentation video frame on the Extended screen_mid transceiver.
    let neg_codec = *bridge.negotiated_video_codec.borrow();
    let sample_video = if neg_codec == conflux_rtc::VideoCodec::H264 {
        vec![0x00, 0x00, 0x00, 0x01, 0x65, 0x88, 0x84, 0x21, 0xa0, 0x00]
    } else {
        vec![0x10, 0x00, 0x00, 0x9d, 0x01, 0x2a, 0x40, 0x01, 0xf0, 0x00]
    };
    if let Some(sp) = server_peer_holder.lock().await.as_ref() {
        let tx = sp.outbound_tx.clone();
        for _ in 0..8 {
            let _ = tx
                .send(WebRtcOutboundSample::video(
                    WebRtcMediaKind::ScreenVideo,
                    neg_codec,
                    sample_video.clone(),
                    33,
                ))
                .await;
            tokio::time::sleep(Duration::from_millis(25)).await;
        }
    }

    let mut pres_sample = None;
    let rx_deadline = tokio::time::Instant::now() + Duration::from_secs(3);
    while tokio::time::Instant::now() < rx_deadline {
        if let Ok(Ok(sample)) =
            tokio::time::timeout(Duration::from_millis(120), bridge.inbound_rx.recv()).await
            && sample.label.as_deref() == Some("Presentation")
        {
            pres_sample = Some(sample);
            break;
        }
    }
    let sample = pres_sample.expect("Expected inbound CMS Presentation frame");
    assert_eq!(
        sample.kind,
        WebRtcMediaKind::ScreenVideo,
        "R8.1: CMS Extended presentation stream must be tagged as WebRtcMediaKind::ScreenVideo"
    );

    backend.leave().await.expect("leave CMS");
}

#[tokio::test]
async fn cms_moderator_mute_all_surfaces_rpc_error_when_disconnected() {
    let mock = MockCmsServer::start(MockCmsConfig {
        expected_numeric_id: Some("5543327".into()),
        expected_passcode: Some("9850559056".into()),
        join_as_host: true,
        ..Default::default()
    })
    .await;
    let url = mock.locale_meeting_url("en-US", "5543327", "9850559056");
    let mut backend = CmsBackend::new();
    backend.join(&url, "CMS Host").await.expect("join CMS host");

    let deadline = tokio::time::Instant::now() + Duration::from_secs(2);
    while tokio::time::Instant::now() < deadline && backend.participants().await.len() < 2 {
        tokio::time::sleep(Duration::from_millis(30)).await;
    }
    assert!(
        backend.participants().await.len() >= 2,
        "expected self + remote participant"
    );
    let mod_ctl = backend.moderation().expect("CMS host ModeratorController");
    // Close the underlying CMS client transport while keeping `participants` populated
    // so `CmsModeratorAdapter::mute_all` attempts the RPC and hits a transport failure.
    let inner_client = backend
        .client
        .lock()
        .await
        .clone()
        .expect("inner CmsClient");
    let _ = inner_client.leave().await;

    let res = tokio::time::timeout(Duration::from_secs(6), mod_ctl.mute_all(false))
        .await
        .expect("mute_all must not hang");
    assert!(
        res.is_err(),
        "R8.4: CmsModeratorAdapter::mute_all must surface RPC error instead of returning Ok(())"
    );
    let _ = backend.leave().await;
}

#[tokio::test]
async fn cms_remote_screen_share_stop_selection_emits_video_ended_for_screen_mid() {
    let server_peer_holder: Arc<Mutex<Option<WebRtcHandle>>> = Arc::new(Mutex::new(None));
    let holder_cb = Arc::clone(&server_peer_holder);
    let offer_handler = Arc::new(move |offer_sdp: String| {
        let holder = Arc::clone(&holder_cb);
        Box::pin(async move {
            let mut guard = holder.lock().await;
            if let Some(existing) = guard.as_ref() {
                return existing.accept_reoffer(&offer_sdp).await.ok();
            }
            let bind: SocketAddr = "127.0.0.1:0".parse().unwrap();
            let (peer, answer_sdp) = WebRtcPeer::accept_offer(&offer_sdp, bind).await.ok()?;
            let handle = peer.start();
            *guard = Some(handle);
            Some(answer_sdp)
        }) as std::pin::Pin<Box<dyn std::future::Future<Output = Option<String>> + Send>>
    });

    let mock = MockCmsServer::start(MockCmsConfig {
        expected_numeric_id: Some("5543327".into()),
        expected_passcode: Some("9850559056".into()),
        offer_handler: Some(offer_handler),
        stop_screenshare_after_ms: Some(900),
        ..Default::default()
    })
    .await;

    let url = mock.locale_meeting_url("en-US", "5543327", "9850559056");
    let mut backend = CmsBackend::new();
    backend.join(&url, "CMS Viewer").await.expect("join CMS");
    // Local user is NOT sharing (`sharing_active == false`); server stops a remote Extended share.
    let mut bridge = backend
        .start_webrtc_media()
        .await
        .expect("start CMS media")
        .expect("CMS media bridge");

    let mut saw_ended = false;
    let deadline = tokio::time::Instant::now() + Duration::from_secs(2);
    while tokio::time::Instant::now() < deadline {
        if let Ok(Ok(sample)) =
            tokio::time::timeout(Duration::from_millis(120), bridge.inbound_rx.recv()).await
            && sample.is_ended()
        {
            saw_ended = true;
            break;
        }
    }
    assert!(
        saw_ended,
        "R12.2: CMS ServerStreamSelection(extended_video_active=false) while viewing must emit video_ended(screen_mid)"
    );

    let _ = backend.leave().await;
}

#[tokio::test]
async fn cms_backend_withholds_connected_when_rejoin_media_rebuild_fails() {
    let offer_count = Arc::new(std::sync::atomic::AtomicUsize::new(0));
    let offer_count_cb = Arc::clone(&offer_count);
    let server_peers: Arc<Mutex<Vec<conflux_rtc::webrtc::WebRtcHandle>>> =
        Arc::new(Mutex::new(Vec::new()));
    let peers_cb = Arc::clone(&server_peers);
    let offer_handler = Arc::new(move |offer_sdp: String| {
        let cnt = offer_count_cb.fetch_add(1, std::sync::atomic::Ordering::SeqCst);
        let peers_c = Arc::clone(&peers_cb);
        Box::pin(async move {
            if cnt > 0 {
                // Fail post-rejoin rebuild_cms_media() deterministically
                return Some("v=0\r\ninvalid".to_string());
            }
            let bind: SocketAddr = "127.0.0.1:0".parse().unwrap();
            let (peer, answer_sdp) = WebRtcPeer::accept_offer(&offer_sdp, bind).await.ok()?;
            peers_c.lock().await.push(peer.start());
            Some(answer_sdp)
        }) as std::pin::Pin<Box<dyn std::future::Future<Output = Option<String>> + Send>>
    });

    let mock = MockCmsServer::start(MockCmsConfig {
        expected_numeric_id: Some("5543327".into()),
        expected_passcode: Some("9850559056".into()),
        offer_handler: Some(offer_handler),
        drop_ws_after_ms: Some(1600),
        expire_jwt_on_drop: true,
        ..Default::default()
    })
    .await;

    let url = mock.locale_meeting_url("en-US", "5543327", "9850559056");
    let mut backend = CmsBackend::new();
    let mut events = backend.subscribe();
    backend.join(&url, "CMS Reconnect").await.expect("join CMS");
    let _bridge = backend
        .start_webrtc_media()
        .await
        .expect("start CMS media")
        .expect("CMS media bridge");

    let mut saw_reconnecting = false;
    let mut saw_false_connected = false;
    let deadline = tokio::time::Instant::now() + Duration::from_millis(3200);
    while tokio::time::Instant::now() < deadline {
        if let Ok(Ok(ev)) = tokio::time::timeout(Duration::from_millis(100), events.recv()).await {
            match ev {
                ConferenceEvent::Error(msg) if msg.contains("Reconnecting Cisco Meeting") => {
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
        "expected CMS WS drop + Reconnecting error event"
    );
    assert!(
        !saw_false_connected,
        "R16.2: CmsBackend must NOT emit false-green Connected when rejoin media rebuild fails"
    );

    let _ = backend.leave().await;
}

#[tokio::test]
async fn cms_lobby_admission_reaches_connected_even_after_start_webrtc_media() {
    let server_peers: Arc<Mutex<Vec<conflux_rtc::webrtc::WebRtcHandle>>> =
        Arc::new(Mutex::new(Vec::new()));
    let peers_cb = Arc::clone(&server_peers);
    let offer_handler = Arc::new(move |offer_sdp: String| {
        let peers_c = Arc::clone(&peers_cb);
        Box::pin(async move {
            let bind: SocketAddr = "127.0.0.1:0".parse().unwrap();
            let (peer, answer_sdp) = WebRtcPeer::accept_offer(&offer_sdp, bind).await.ok()?;
            peers_c.lock().await.push(peer.start());
            Some(answer_sdp)
        }) as std::pin::Pin<Box<dyn std::future::Future<Output = Option<String>> + Send>>
    });
    let mock = MockCmsServer::start(MockCmsConfig {
        expected_numeric_id: Some("5543327".into()),
        expected_passcode: Some("9850559056".into()),
        mid_call_lobby_after_ms: Some(300),
        offer_handler: Some(offer_handler),
        ..Default::default()
    })
    .await;

    let url = mock.locale_meeting_url("en-US", "5543327", "9850559056");
    let mut backend = CmsBackend::new();
    let mut events = backend.subscribe();
    backend.join(&url, "Lobby Guest").await.expect("join CMS");
    let _bridge = backend
        .start_webrtc_media()
        .await
        .expect("start CMS media")
        .expect("CMS media bridge");

    let mut saw_lobby = false;
    let mut saw_admitted_connected = false;
    let deadline = tokio::time::Instant::now() + Duration::from_millis(1600);
    while tokio::time::Instant::now() < deadline && !saw_admitted_connected {
        if let Ok(Ok(ConferenceEvent::StateChanged(st))) =
            tokio::time::timeout(Duration::from_millis(100), events.recv()).await
        {
            match st {
                ConferenceState::InLobby => saw_lobby = true,
                ConferenceState::Connected if saw_lobby => {
                    saw_admitted_connected = true;
                }
                _ => {}
            }
        }
    }
    assert!(saw_lobby, "expected CMS guest to enter InLobby");
    assert!(
        saw_admitted_connected,
        "R17.1: CMS lobby admission must deliver ConferenceState::Connected even after start_webrtc_media() set media_active"
    );

    let _ = backend.leave().await;
}

#[tokio::test]
async fn cms_initial_start_webrtc_media_sends_stream_selection_on_advertisement() {
    let mock = MockCmsServer::start(MockCmsConfig {
        expected_numeric_id: Some("5543327".into()),
        expected_passcode: Some("9850559056".into()),
        ..Default::default()
    })
    .await;

    let url = mock.locale_meeting_url("en-US", "5543327", "9850559056");
    let mut backend = CmsBackend::new();
    backend.join(&url, "Stream Sub").await.expect("join CMS");
    let _bridge = backend
        .start_webrtc_media()
        .await
        .expect("start CMS media")
        .expect("CMS media bridge");

    let deadline = tokio::time::Instant::now() + Duration::from_millis(1200);
    let mut count = 0;
    while tokio::time::Instant::now() < deadline {
        count = mock.received_selection_count().await;
        if count >= 1 {
            break;
        }
        tokio::time::sleep(Duration::from_millis(40)).await;
    }
    assert!(
        count >= 1,
        "R17.2: CMS initial start_webrtc_media() must receive /api/call/streams/advertisement and send /api/call/streams/selection (count={count})"
    );

    let _ = backend.leave().await;
}

#[test]
fn map_cms_error_preserves_cms_401_marker_for_empty_unauthorized_body() {
    let err = map_cms_error(crate::CmsError::Unauthorized(String::new()));
    let lower = err.to_string().to_ascii_lowercase();
    assert!(matches!(err, CoreError::PasscodeRequired(_)));
    assert!(err.requires_passcode());
    assert!(lower.contains("cms") && lower.contains("401"), "got: {err}");
}
