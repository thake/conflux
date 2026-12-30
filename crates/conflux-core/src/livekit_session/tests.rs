use super::*;

#[test]
fn livekit_track_label_falls_back_to_identity_when_name_empty() {
    assert_eq!(
        effective_participant_label("Ada Lovelace", "@ada:matrix.org", "PA_1"),
        "Ada Lovelace"
    );
    assert_eq!(
        effective_participant_label("  ", "@ada:matrix.org", "PA_1"),
        "@ada:matrix.org"
    );
    assert_eq!(effective_participant_label("", "", "PA_1"), "PA_1");
}

#[tokio::test]
async fn livekit_full_rejoin_emits_video_ended_for_stale_subscriber_mids() {
    use conflux_livekit::{LiveKitMockConfig, start_livekit_mock_server};
    use std::net::{IpAddr, Ipv4Addr};
    use std::time::Duration;

    let sub_offer_sdp = "\
v=0\r\n\
o=- 1 2 IN IP4 127.0.0.1\r\n\
s=-\r\n\
t=0 0\r\n\
a=group:BUNDLE 0\r\n\
m=video 9 UDP/TLS/RTP/SAVPF 96\r\n\
c=IN IP4 0.0.0.0\r\n\
a=rtcp:9 IN IP4 0.0.0.0\r\n\
a=ice-ufrag:lksub1\r\n\
a=ice-pwd:lksubpassword1234567890\r\n\
a=fingerprint:sha-256 00:11:22:33:44:55:66:77:88:99:AA:BB:CC:DD:EE:FF:00:11:22:33:44:55:66:77:88:99:AA:BB:CC:DD:EE:FF\r\n\
a=setup:actpass\r\n\
a=mid:0\r\n\
a=sendonly\r\n\
a=rtcp-mux\r\n\
a=rtpmap:96 VP8/90000\r\n\
a=msid:PA_alice TR_V_alice\r\n\
a=ssrc:12345 cname:alice\r\n\
a=candidate:1 1 udp 2130706431 127.0.0.1 12345 typ host\r\n";

    let server = start_livekit_mock_server(
        "127.0.0.1:0".parse().unwrap(),
        LiveKitMockConfig {
            initial_subscriber_offer_sdp: Some(sub_offer_sdp.into()),
            drop_first_connection_after: Some(Duration::from_millis(250)),
            reject_reconnect_resume: true,
            ..Default::default()
        },
    )
    .await
    .expect("start LiveKit mock server");

    let bind_addr = SocketAddr::new(IpAddr::V4(Ipv4Addr::LOCALHOST), 0);
    let session = LiveKitSession::connect(
        &server.ws_url(),
        "eyJhbGciOiJIUzI1NiJ9.eyJzdWIiOiJsay1yMTE0In0.sig",
        bind_addr,
    )
    .await
    .expect("connect LiveKitSession");
    let mut media_rx = session.subscribe_inbound_media();

    // Wait for connection #0 drop -> full_rejoin reconnect on connection #1
    let mut saw_ended = false;
    let deadline = tokio::time::Instant::now() + Duration::from_secs(4);
    while tokio::time::Instant::now() < deadline {
        if let Ok(Ok(sample)) =
            tokio::time::timeout(Duration::from_millis(120), media_rx.recv()).await
            && sample.mid == "0"
            && sample.is_ended()
        {
            saw_ended = true;
            break;
        }
    }
    assert!(
        saw_ended,
        "R11.4: LiveKit full_rejoin must emit video_ended('0') for stale Subscriber PC mids"
    );

    session.close().await;
    server.shutdown();
}

#[tokio::test]
async fn livekit_subscriber_gathers_turn_relay_and_prunes_participant_labels_on_full_rejoin() {
    use conflux_livekit::{LiveKitMockConfig, start_livekit_mock_server};
    use std::net::{IpAddr, Ipv4Addr};
    use std::time::Duration;

    let (turn_addr, turn_task) =
        conflux_media::turn::mock_turn::start_mock_turn_udp("lkturn", "s3cr3t").await;
    let sub_offer_sdp = "\
v=0\r\n\
o=- 1 2 IN IP4 127.0.0.1\r\n\
s=-\r\n\
t=0 0\r\n\
a=group:BUNDLE 0\r\n\
m=video 9 UDP/TLS/RTP/SAVPF 96\r\n\
c=IN IP4 0.0.0.0\r\n\
a=rtcp:9 IN IP4 0.0.0.0\r\n\
a=ice-ufrag:lksub2\r\n\
a=ice-pwd:lksubpassword1234567890\r\n\
a=fingerprint:sha-256 00:11:22:33:44:55:66:77:88:99:AA:BB:CC:DD:EE:FF:00:11:22:33:44:55:66:77:88:99:AA:BB:CC:DD:EE:FF\r\n\
a=setup:actpass\r\n\
a=mid:0\r\n\
a=sendonly\r\n\
a=rtcp-mux\r\n\
a=rtpmap:96 VP8/90000\r\n\
a=msid:PA_alice TR_V_alice\r\n\
a=ssrc:12345 cname:alice\r\n\
a=candidate:1 1 udp 2130706431 127.0.0.1 12345 typ host\r\n";

    let server = start_livekit_mock_server(
        "127.0.0.1:0".parse().unwrap(),
        LiveKitMockConfig {
            remote_participants: vec![("PA_remote_1".into(), "Ada Lovelace".into())],
            turn_servers: vec![(
                format!("turn:127.0.0.1:{}?transport=udp", turn_addr.port()),
                "lkturn".into(),
                "s3cr3t".into(),
            )],
            initial_subscriber_offer_sdp: Some(sub_offer_sdp.into()),
            drop_first_connection_after: Some(Duration::from_millis(300)),
            reject_reconnect_resume: true,
            post_rejoin_participants: Some(Vec::new()),
            ..Default::default()
        },
    )
    .await
    .expect("start LiveKit mock server");

    let bind_addr = SocketAddr::new(IpAddr::V4(Ipv4Addr::LOCALHOST), 0);
    let session = LiveKitSession::connect(
        &server.ws_url(),
        "eyJhbGciOiJIUzI1NiJ9.eyJzdWIiOiJsay10dXJuIn0.sig",
        bind_addr,
    )
    .await
    .expect("connect LiveKitSession");

    // 1. Wait for Subscriber SDP Answer to be sent
    let deadline = tokio::time::Instant::now() + Duration::from_secs(3);
    let mut answers = Vec::new();
    while tokio::time::Instant::now() < deadline {
        answers = server.recorded_answers().await;
        if !answers.is_empty() {
            break;
        }
        tokio::time::sleep(Duration::from_millis(30)).await;
    }
    assert!(!answers.is_empty(), "Subscriber must send an SDP Answer");
    assert!(
        answers[0].contains("typ relay"),
        "Subscriber SDP Answer MUST include TURN typ relay candidate when ice_servers advertises TURN (got: {})",
        answers[0]
    );

    // 2. Wait for full_rejoin with empty post_rejoin_participants -> participant_labels must be pruned to 0!
    let mut lk_rx = session.client.subscribe();
    let deadline2 = tokio::time::Instant::now() + Duration::from_secs(4);
    while tokio::time::Instant::now() < deadline2 {
        if let Ok(Ok(LiveKitEvent::Reconnected { full_rejoin: true })) =
            tokio::time::timeout(Duration::from_millis(100), lk_rx.recv()).await
        {
            tokio::time::sleep(Duration::from_millis(80)).await;
            break;
        }
    }
    let counts = session.debug_state_counts().await;
    session.close().await;
    server.shutdown();
    turn_task.abort();
    assert_eq!(
        counts.participant_labels, 0,
        "participant_labels must be pruned on ParticipantLeft and full_rejoin reconnect (got {})",
        counts.participant_labels
    );
}

#[tokio::test]
async fn publisher_health_decision_requests_rebuild_when_publisher_none_with_publish_params() {
    use conflux_livekit::{LiveKitMockConfig, start_livekit_mock_server};
    use std::net::{IpAddr, Ipv4Addr};

    let server =
        start_livekit_mock_server("127.0.0.1:0".parse().unwrap(), LiveKitMockConfig::default())
            .await
            .expect("start LiveKit mock server");

    let bind_addr = SocketAddr::new(IpAddr::V4(Ipv4Addr::LOCALHOST), 0);
    let session = LiveKitSession::connect(
        &server.ws_url(),
        "eyJhbGciOiJIUzI1NiJ9.eyJzdWIiOiJsay1yMTUxIn0.sig",
        bind_addr,
    )
    .await
    .expect("connect LiveKitSession");

    session
        .publish_audio_and_video("cam", 640, 480, bind_addr)
        .await
        .expect("initial publish");
    // Simulate a transient failed `rebuild_publisher_media`: publisher detached/taken while
    // `last_publish_params` remains `Some(...)`.
    if let Some(old) = session.publisher.lock().await.take() {
        old.stop();
    }

    let decision = session.publisher_health_decision().await;
    assert!(
        matches!(decision, MediaHealthDecision::NeedRebuild { .. }),
        "R15.1: publisher_health_decision must return NeedRebuild when publisher is None but last_publish_params is Some (got {decision:?})"
    );

    session.close().await;
    server.shutdown();
}

#[tokio::test]
async fn livekit_publish_uses_uuidv4_track_cids_without_conflux_prefix() {
    use conflux_livekit::{LiveKitMockConfig, start_livekit_mock_server};
    use std::net::{IpAddr, Ipv4Addr};

    let server =
        start_livekit_mock_server("127.0.0.1:0".parse().unwrap(), LiveKitMockConfig::default())
            .await
            .expect("start LiveKit mock server");

    let bind_addr = SocketAddr::new(IpAddr::V4(Ipv4Addr::LOCALHOST), 0);
    let session = LiveKitSession::connect(
        &server.ws_url(),
        "eyJhbGciOiJIUzI1NiJ9.eyJzdWIiOiJsay11dWlkIn0.sig",
        bind_addr,
    )
    .await
    .expect("connect LiveKitSession");

    session
        .publish_audio_and_video("w_user_sess_hash", 640, 480, bind_addr)
        .await
        .expect("publish audio and video");

    let tracks = server.recorded_add_tracks().await;
    assert_eq!(tracks.len(), 2);
    for t in &tracks {
        assert!(
            !t.cid.to_lowercase().contains("conflux"),
            "LiveKit track cid must never leak 'conflux' (got: {})",
            t.cid
        );
        assert!(
            uuid::Uuid::parse_str(&t.cid).is_ok(),
            "LiveKit track cid must be a standard UUIDv4 like browser WebRTC (got: {})",
            t.cid
        );
    }

    let offers = server.received_offers().await;
    assert!(!offers.is_empty());
    for sdp in &offers {
        assert!(
            !sdp.to_lowercase().contains("conflux"),
            "LiveKit Publisher SDP offer must never leak 'conflux' in a=msid or stream IDs"
        );
    }

    session.close().await;
    server.shutdown();
}

#[tokio::test]
async fn livekit_simulcast_publish_aligns_sdp_and_add_track_codec_with_hw_plan() {
    use conflux_livekit::{LiveKitMockConfig, start_livekit_mock_server};
    use std::net::{IpAddr, Ipv4Addr};

    let server = start_livekit_mock_server(
        SocketAddr::new(IpAddr::V4(Ipv4Addr::LOCALHOST), 0),
        LiveKitMockConfig::default(),
    )
    .await
    .expect("start LiveKit mock server");

    let bind_addr = SocketAddr::new(IpAddr::V4(Ipv4Addr::LOCALHOST), 0);
    let session = LiveKitSession::connect(
        &server.ws_url(),
        "eyJhbGciOiJIUzI1NiJ9.eyJzdWIiOiJsay12cDgifQ.sig",
        bind_addr,
    )
    .await
    .expect("connect LiveKitSession");

    let _ = session
        .publish_audio_and_video("", 1280, 720, bind_addr)
        .await
        .expect("publish audio and video");

    let support = conflux_media::codec_runtime_support();
    let (_, expected_codec) = conflux_media::livekit_simulcast_codec_plan(
        conflux_media::env_video_codec_policy(),
        support.preferred_auto_codec,
        support.av1_encode,
        support.h264_encode,
    );
    let tracks = server.recorded_add_tracks().await;
    let video_track = tracks
        .iter()
        .find(|t| t.kind == 1)
        .expect("recorded video AddTrackRequest");
    assert_eq!(
        video_track.simulcast_codecs,
        vec![expected_codec.to_string()],
        "LiveKit AddTrackRequest simulcast_codecs must match resolved HW-aware codec plan"
    );

    let offers = server.received_offers().await;
    let offer = offers.first().expect("captured publisher offer");
    let video_mline = offer
        .lines()
        .find(|l| l.starts_with("m=video "))
        .expect("video m-line in offer");
    let first_pt = video_mline
        .split_whitespace()
        .nth(3)
        .expect("first video payload type");
    let rtpmap_prefix = format!("a=rtpmap:{first_pt} ");
    let first_codec_line = offer
        .lines()
        .find(|l| l.starts_with(&rtpmap_prefix))
        .expect("rtpmap for first video PT");
    let expected_sdp_token = format!("{}/", expected_codec.to_ascii_uppercase());
    assert!(
        first_codec_line
            .to_ascii_uppercase()
            .contains(&expected_sdp_token),
        "LiveKit Publisher SDP offer first video codec must match AddTrackRequest simulcast_codecs='{expected_codec}'; got m-line='{video_mline}' first='{first_codec_line}'"
    );
    assert!(
        offer.to_ascii_uppercase().contains("VP8/90000"),
        "LiveKit Publisher SDP offer must retain VP8/90000 fallback for VP8-only SFUs"
    );

    session.close().await;
    server.shutdown();
}

#[tokio::test]
async fn livekit_subscribe_only_bridge_survives_demotion_and_midcall_can_publish_promotion() {
    use crate::livekit_session::bridge::{
        LiveKitBridgeConfig, LiveKitBridgeHooks, spawn_livekit_media_bridge,
    };
    use conflux_livekit::{LiveKitMockConfig, start_livekit_mock_server};
    use std::net::{IpAddr, Ipv4Addr};
    use std::sync::Arc;

    struct NoopHooks;
    #[async_trait::async_trait]
    impl LiveKitBridgeHooks for NoopHooks {
        fn label(&self) -> &'static str {
            "LiveKitTest"
        }
    }

    let server =
        start_livekit_mock_server("127.0.0.1:0".parse().unwrap(), LiveKitMockConfig::default())
            .await
            .expect("start LiveKit mock server");

    let bind_addr = SocketAddr::new(IpAddr::V4(Ipv4Addr::LOCALHOST), 0);
    let session = Arc::new(
        LiveKitSession::connect(
            &server.ws_url(),
            "eyJhbGciOiJIUzI1NiJ9.eyJzdWIiOiJsay1zdWItb25seSJ9.sig",
            bind_addr,
        )
        .await
        .expect("connect LiveKitSession"),
    );

    // Simulate pre-media demotion to subscribe-only (`can_publish_now() == false`):
    // `spawn_livekit_media_bridge` must succeed using the permanent `outbound_bridge_tx()` channel
    // instead of failing with "publisher outbound_tx missing".
    session.set_can_publish(false);
    assert!(!session.can_publish_now());
    assert!(session.publisher_outbound_tx().await.is_none());

    let (ev_tx, _ev_rx) = tokio::sync::broadcast::channel(16);
    let lk_events = session.client.subscribe();
    let (_bridge, handles) = spawn_livekit_media_bridge(LiveKitBridgeConfig {
        session: Arc::clone(&session),
        lk_events,
        events_tx: ev_tx,
        hooks: NoopHooks,
    })
    .await
    .expect("subscribe-only LiveKit bridge must initialize cleanly via can_publish_now()");

    // Simulate mid-call promotion (`can_publish: false -> true`) and publish audio+video
    session.set_can_publish(true);
    assert!(session.can_publish_now());
    session
        .publish_audio_and_video("", 640, 360, bind_addr)
        .await
        .expect("promoted LiveKit session must publish audio and video");
    assert!(
        session.publisher_outbound_tx().await.is_some(),
        "publisher outbound_tx must be active after mid-call can_publish promotion"
    );

    for h in handles {
        h.abort();
    }
    session.close().await;
    server.shutdown();
}
