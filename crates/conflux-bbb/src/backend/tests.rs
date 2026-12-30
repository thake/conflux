use super::*;
use crate::{
    BbbMockConfig, BbbMockServerMode, LiveKitTrackKind, LiveKitTrackSource, start_bbb_mock_server,
};
use std::net::{IpAddr, Ipv4Addr};
use std::time::Duration;

#[test]
fn sanitizes_mediasoup_sfu_video_sdp_for_str0m() {
    let raw = "v=0\r\n\
        o=mediasoup-client 10000 1 IN IP4 0.0.0.0\r\n\
        s=-\r\n\
        t=0 0\r\n\
        a=ice-lite\r\n\
        a=fingerprint:sha-256 00:11:22:33:44:55:66:77:88:99:AA:BB:CC:DD:EE:FF:00:11:22:33:44:55:66:77:88:99:AA:BB:CC:DD:EE:FF\r\n\
        a=group:BUNDLE tMt\r\n\
        m=video 7 UDP/TLS/RTP/SAVPF 96\r\n\
        c=IN IP4 127.0.0.1\r\n\
        b=TIAS:300000\r\n\
        b=AS:300\r\n\
        a=rtpmap:96 VP8/90000\r\n\
        a=fmtp:96 \r\n\
        a=rtcp-fb:96 transport-cc \r\n\
        a=rtcp-fb:96 nack \r\n\
        a=setup:active\r\n\
        a=mid:tMt\r\n\
        a=recvonly\r\n\
        a=ice-ufrag:ufrag123\r\n\
        a=ice-pwd:password12345678901234\r\n\
        a=rtcp-mux\r\n";
    let clean = sanitize_sfu_sdp(raw, "0");
    assert_eq!(clean.matches("b=").count(), 1);
    assert!(!clean.contains("a=fmtp:96"));
    assert!(clean.contains("a=mid:tMt"));
    assert!(clean.contains("a=rtcp-fb:96 nack\r\n"));
}

#[tokio::test]
async fn preferred_media_selects_livekit_on_bbb4_and_sfu_on_bbb3() {
    let loopback = SocketAddr::new(IpAddr::V4(Ipv4Addr::LOCALHOST), 0);

    // 1. BBB 4.0 -> LiveKit + str0m Publisher SDP Offer/Answer
    let v4 = start_bbb_mock_server(
        loopback,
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
    let mut backend4 = BbbBackend::new().unwrap();
    let mut ev4 = backend4.subscribe();
    backend4.join(&v4.greenlight_url(), "Tester").await.unwrap();
    let deadline = tokio::time::Instant::now() + Duration::from_secs(4);
    while tokio::time::Instant::now() < deadline {
        if let Ok(Ok(ConferenceEvent::ServerInfo { detail, .. })) =
            tokio::time::timeout(Duration::from_millis(200), ev4.recv()).await
            && detail.contains("LiveKit ready")
        {
            break;
        }
    }
    let transport4 = backend4
        .connect_preferred_media(loopback)
        .await
        .expect("connect BBB 4.0 preferred media");
    match transport4 {
        BbbMediaTransport::LiveKit(session) => {
            assert_eq!(session.join_info.room_name, "demo-room-lk");
            let pub_track = session
                .publish_track(
                    "microphone",
                    LiveKitTrackKind::Audio,
                    LiveKitTrackSource::Microphone,
                    0,
                    0,
                    loopback,
                )
                .await
                .expect("publish audio track via str0m + LiveKit");
            assert!(!pub_track.sid.is_empty());
            session.close().await;
        }
        BbbMediaTransport::Sfu { .. } => panic!("Expected LiveKit transport on BBB 4.0"),
    }
    backend4.leave().await.unwrap();
    v4.shutdown();

    // 2. BBB 3.0 SFU -> bbb-webrtc-sfu + str0m
    let v3 = start_bbb_mock_server(
        loopback,
        BbbMockConfig {
            lobby_delay: Duration::from_millis(20),
            deny_lobby: false,
            moderator: true,
            include_initial_slide: false,
            mode: BbbMockServerMode::V3Sfu,
            ..Default::default()
        },
    )
    .await
    .unwrap();
    let mut backend3 = BbbBackend::new().unwrap();
    let mut ev3 = backend3.subscribe();
    backend3.join(&v3.greenlight_url(), "Tester").await.unwrap();
    let deadline = tokio::time::Instant::now() + Duration::from_secs(4);
    while tokio::time::Instant::now() < deadline {
        if let Ok(Ok(ConferenceEvent::StateChanged(ConferenceState::Connected))) =
            tokio::time::timeout(Duration::from_millis(200), ev3.recv()).await
        {
            break;
        }
    }
    let transport3 = backend3
        .connect_preferred_media(loopback)
        .await
        .expect("connect BBB 3.0 SFU preferred media");
    match transport3 {
        BbbMediaTransport::Sfu { client, peer } => {
            peer.stop();
            client.close();
        }
        BbbMediaTransport::LiveKit(_) => panic!("Expected SFU transport on BBB 3.0 SFU"),
    }
    backend3.leave().await.unwrap();
    v3.shutdown();
}

#[tokio::test]
async fn sfu_media_bridge_reconnects_after_breakout_return_and_activates_camera_and_screenshare() {
    let loopback = SocketAddr::new(IpAddr::V4(Ipv4Addr::LOCALHOST), 0);
    let v3 = start_bbb_mock_server(
        loopback,
        BbbMockConfig {
            lobby_delay: Duration::from_millis(20),
            deny_lobby: false,
            moderator: true,
            include_initial_slide: false,
            mode: BbbMockServerMode::V3Sfu,
            ..Default::default()
        },
    )
    .await
    .unwrap();
    let mut backend = BbbBackend::new().unwrap();
    let mut ev = backend.subscribe();
    backend.join(&v3.greenlight_url(), "Tester").await.unwrap();
    let deadline = tokio::time::Instant::now() + Duration::from_secs(4);
    while tokio::time::Instant::now() < deadline {
        if let Ok(Ok(ConferenceEvent::ServerInfo {
            media_ready: true, ..
        })) = tokio::time::timeout(Duration::from_millis(200), ev.recv()).await
        {
            break;
        }
    }

    // First bridge (main room initial join), then close (simulating entering a breakout room)
    let bridge1 = backend
        .start_webrtc_media()
        .await
        .expect("initial start_webrtc_media")
        .expect("SFU bridge 1");
    let _ = bridge1.cmd_tx.send(WebRtcMediaCommand::Close).await;
    tokio::time::timeout(Duration::from_secs(3), bridge1.cmd_tx.closed())
        .await
        .expect("bridge1 control task should exit after Close");

    // Second bridge (simulating returning to Lobby / main room from breakout)
    let bridge2 = backend
        .start_webrtc_media()
        .await
        .expect("reconnected start_webrtc_media after breakout return")
        .expect("SFU bridge 2");
    let out_tx = bridge2.outbound_tx.clone();
    let sent_frames = Arc::new(std::sync::atomic::AtomicU64::new(0));
    let sent_frames_task = Arc::clone(&sent_frames);
    let sender = tokio::spawn(async move {
        let mut tick = tokio::time::interval(Duration::from_millis(40));
        loop {
            tick.tick().await;
            if out_tx
                .send(WebRtcOutboundSample::video(
                    WebRtcMediaKind::Video,
                    conflux_rtc::VideoCodec::Vp8,
                    vec![0x10u8; 64],
                    40,
                ))
                .await
                .is_err()
            {
                break;
            }
            sent_frames_task.fetch_add(1, std::sync::atomic::Ordering::Relaxed);
        }
    });

    let offers_before_cam = v3.received_offers().await.len();
    bridge2
        .cmd_tx
        .send(WebRtcMediaCommand::SetCameraActive {
            active: true,
            width: 640,
            height: 480,
        })
        .await
        .unwrap();
    tokio::time::timeout(Duration::from_secs(4), async {
        while v3.received_offers().await.len() <= offers_before_cam
            || sent_frames.load(std::sync::atomic::Ordering::Relaxed) < 3
        {
            tokio::time::sleep(Duration::from_millis(15)).await;
        }
    })
    .await
    .expect("Webcam sender must publish offer and push >= 3 VP8 frames after breakout return");
    assert!(
        sent_frames.load(std::sync::atomic::Ordering::Relaxed) >= 3,
        "Webcam sender must push VP8 frames after breakout return"
    );
    bridge2
        .cmd_tx
        .send(WebRtcMediaCommand::SetCameraActive {
            active: false,
            width: 640,
            height: 480,
        })
        .await
        .unwrap();

    // Also exercise SFU outbound screenshare start + stop with explicit vw/vh + has_audio
    let offers_before_ss = v3.received_offers().await.len();
    bridge2
        .cmd_tx
        .send(WebRtcMediaCommand::SetScreenShareActive {
            active: true,
            width: 1280,
            height: 720,
            has_audio: true,
        })
        .await
        .unwrap();
    tokio::time::timeout(Duration::from_secs(4), async {
        while v3.received_offers().await.len() <= offers_before_ss {
            tokio::time::sleep(Duration::from_millis(15)).await;
        }
    })
    .await
    .expect("SFU outbound screenshare must submit SDP offer");
    bridge2
        .cmd_tx
        .send(WebRtcMediaCommand::SetScreenShareActive {
            active: false,
            width: 0,
            height: 0,
            has_audio: false,
        })
        .await
        .unwrap();
    let _ = bridge2.cmd_tx.send(WebRtcMediaCommand::Close).await;
    let _ = tokio::time::timeout(Duration::from_secs(3), bridge2.cmd_tx.closed()).await;
    sender.abort();
    backend.leave().await.unwrap();
    v3.shutdown();
}

#[tokio::test]
async fn bbb3_paused_remote_camera_emits_video_ended_when_remote_stops() {
    let loopback = SocketAddr::new(IpAddr::V4(Ipv4Addr::LOCALHOST), 0);
    let v3 = start_bbb_mock_server(
        loopback,
        BbbMockConfig {
            lobby_delay: Duration::from_millis(20),
            deny_lobby: false,
            moderator: true,
            include_initial_slide: false,
            mode: BbbMockServerMode::V3Sfu,
            stop_remote_camera_after: Some(Duration::from_millis(600)),
            ..Default::default()
        },
    )
    .await
    .unwrap();
    let mut backend = BbbBackend::new().unwrap();
    let mut ev = backend.subscribe();
    backend.join(&v3.greenlight_url(), "Tester").await.unwrap();
    let deadline = tokio::time::Instant::now() + Duration::from_secs(4);
    while tokio::time::Instant::now() < deadline {
        if let Ok(Ok(ConferenceEvent::ServerInfo {
            media_ready: true, ..
        })) = tokio::time::timeout(Duration::from_millis(200), ev.recv()).await
        {
            break;
        }
    }

    let mut bridge = backend
        .start_webrtc_media()
        .await
        .expect("start_webrtc_media")
        .expect("BBB 3.0 SFU bridge");

    // Wait deterministically for initial `cam-1` announcement/subscription, then pause it via Focus mode viewport
    let cam_announced = tokio::time::timeout(Duration::from_secs(3), async {
        while let Ok(sample) = bridge.inbound_rx.recv().await {
            if sample.mid == "cam-1" && !sample.is_ended() {
                return true;
            }
        }
        false
    })
    .await
    .unwrap_or(false);
    assert!(
        cam_announced,
        "Expected initial cam-1 announcement before pausing viewport"
    );
    bridge
        .cmd_tx
        .send(WebRtcMediaCommand::SetRemoteVideoViewport {
            mid: "cam-1".into(),
            width: 0,
            height: 0,
            visible: false,
            priority: 0,
        })
        .await
        .unwrap();

    // Wait for `stop_remote_camera_after` (600ms) to stop `cam-1` while it is paused off-screen
    let mut saw_ended = false;
    let rx_deadline = tokio::time::Instant::now() + Duration::from_secs(2);
    while tokio::time::Instant::now() < rx_deadline {
        if let Ok(Ok(sample)) =
            tokio::time::timeout(Duration::from_millis(120), bridge.inbound_rx.recv()).await
            && sample.mid == "cam-1"
            && sample.is_ended()
        {
            saw_ended = true;
            break;
        }
    }
    assert!(
        saw_ended,
        "R10.1: BBB 3.0 SFU must emit video_ended('cam-1') when a paused remote camera stops"
    );

    let _ = bridge.cmd_tx.send(WebRtcMediaCommand::Close).await;
    backend.leave().await.unwrap();
    v3.shutdown();
}

#[tokio::test]
async fn bbb_breakout_url_normalization_handles_uppercase_scheme_and_redacts_userinfo() {
    let normalized = crate::client::normalize_bbb_resource_url(
        "HTTPS://BBB.EXAMPLE.ORG/bigbluebutton/api/join?sessionToken=tok",
        "https://bbb.example.org",
    );
    assert_eq!(
        normalized,
        "HTTPS://BBB.EXAMPLE.ORG/bigbluebutton/api/join?sessionToken=tok"
    );
    assert!(conflux_common::is_same_origin(
        "https://bbb.example.org",
        &normalized
    ));

    let proto_rel = crate::client::normalize_bbb_resource_url(
        "//evil.example.org/bigbluebutton/api/join",
        "https://bbb.example.org",
    );
    assert!(
        !conflux_common::is_same_origin("https://bbb.example.org", &proto_rel),
        "protocol-relative //evil.example.org must not be treated as same-origin: {proto_rel}"
    );

    let backend = BbbBackend::new().unwrap();
    backend
        .inner()
        .seed_breakout_test_room(
            "https://bbb.example.org",
            "r-evil",
            "Evil Room",
            "https://user:SECRET_PW@evil.example.org/bigbluebutton/api/join?sessionToken=TOK123",
        )
        .await;
    let err = backend
        .inner()
        .join_breakout_room("r-evil")
        .await
        .expect_err("cross-origin breakout URL must be rejected");
    let msg = err.to_string();
    assert!(
        !msg.contains("SECRET_PW") && !msg.contains("TOK123"),
        "breakout error leaked secret: {msg}"
    );
}

#[tokio::test]
async fn regression_bbb_breakout_malformed_url_redacts_userinfo_secret() {
    let backend = BbbBackend::new().unwrap();
    backend
        .inner()
        .seed_breakout_test_room(
            "https://bbb.example.org",
            "r-malformed",
            "Malformed Room",
            "https://user:SECRET_PW@bad host/bigbluebutton/api/join?sessionToken=TOK123",
        )
        .await;
    let err = backend
        .inner()
        .join_breakout_room("r-malformed")
        .await
        .expect_err("malformed cross-origin breakout URL must be rejected");
    let msg = err.to_string();
    assert!(
        !msg.contains("SECRET_PW") && !msg.contains("TOK123"),
        "malformed breakout error leaked secret: {msg}"
    );
}
