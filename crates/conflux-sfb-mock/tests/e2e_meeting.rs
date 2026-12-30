use conflux_sfb::{
    MediaModality, MeetingClient, MeetingEvent, MeetingState, build_audio_sdp_offer,
};
use conflux_sfb_mock::{MockServerConfig, start_mock_server};
use std::time::Duration;

#[tokio::test]
async fn full_anonymous_meeting_lifecycle_against_mock_server() {
    let server = start_mock_server(
        "127.0.0.1:0".parse().unwrap(),
        MockServerConfig {
            lobby_admit_delay: Duration::from_millis(80),
            server_fqdn: "test-sfb2019.local".into(),
            ..Default::default()
        },
    )
    .await
    .expect("mock server starts");

    let mut client = MeetingClient::new().unwrap();

    // 1. Probing a URL without a meeting ID should report valid_meeting = false
    let bad_report = client
        .probe(&format!("{}/alice.organizer/", server.base_url))
        .await
        .unwrap();
    assert!(!bad_report.launcher.valid_meeting);
    assert_eq!(bad_report.launcher.error_code.as_deref(), Some("1"));

    // 2. Probing a valid meeting URL should resolve SfB 2019 metadata + conference URI + OAuth challenge
    let meeting_url = server.sample_meeting_url();
    let good_report = client.probe(&meeting_url).await.unwrap();
    assert!(good_report.launcher.valid_meeting);
    assert!(good_report.launcher.is_lwa_enabled);
    assert!(
        good_report
            .launcher
            .conference_uri
            .as_deref()
            .unwrap()
            .contains("MOCK1234")
    );
    assert_eq!(
        good_report.oauth_challenge.as_ref().unwrap().grant_type,
        "urn:microsoft.rtc:anonmeeting"
    );

    // 3. Join anonymously -> UCWA 2.0 OAuth token + app creation + joinOnlineMeeting -> Lobby -> Connected
    let mut rx = client.subscribe();
    let session = client.join(&meeting_url, "Felix Wagner").await.unwrap();
    assert!(!session.access_token.is_empty());

    let mut admitted = false;
    let mut got_welcome = false;
    let deadline = tokio::time::Instant::now() + Duration::from_secs(3);
    while tokio::time::Instant::now() < deadline && !(admitted && got_welcome) {
        if let Ok(Ok(ev)) = tokio::time::timeout(Duration::from_millis(500), rx.recv()).await {
            match ev {
                MeetingEvent::StateChanged(MeetingState::Connected) => admitted = true,
                MeetingEvent::ChatReceived(msg) if msg.text.contains("Welcome") => {
                    got_welcome = true;
                }
                _ => {}
            }
        }
    }
    assert!(admitted, "guest should be admitted from lobby");
    assert!(got_welcome, "guest should receive welcome chat message");

    // 4. Send a chat message and receive organizer echo
    client.send_chat("Hello from Linux!").await.unwrap();
    let mut got_reply = false;
    let deadline = tokio::time::Instant::now() + Duration::from_secs(3);
    while tokio::time::Instant::now() < deadline && !got_reply {
        if let Ok(Ok(MeetingEvent::ChatReceived(msg))) =
            tokio::time::timeout(Duration::from_millis(500), rx.recv()).await
            && !msg.is_self
            && msg.text.contains("Hello from Linux!")
        {
            got_reply = true;
        }
    }
    assert!(got_reply, "should receive mock host reply");

    // 5. Fetch MRAS TURN relay credentials & media policies + negotiate mock audio SDP
    let mras = client.fetch_media_relay_token().await.unwrap();
    assert_eq!(mras.relays.len(), 1);
    assert_eq!(mras.relays[0].udp_port, Some(3478));

    let policies = client.fetch_media_policies().await.unwrap();
    assert_eq!(policies.allow_ip_audio, Some(true));
    assert_eq!(policies.allow_ip_video, Some(true));

    let key = conflux_sfb::SrtpKeyMaterial::generate();
    let offer = build_audio_sdp_offer("12345", "127.0.0.1", 50000, &key.to_sdp_inline_base64());
    let media_resp = client
        .negotiate_media(MediaModality::Audio, offer)
        .await
        .unwrap();
    assert!(media_resp.sdp_answer.contains("G722/8000"));
    assert!(media_resp.turn_credentials.is_some());

    // 6. Leave cleanly
    client.leave().await.unwrap();
    assert_eq!(client.state().await, MeetingState::Left);

    server.shutdown();
}

#[tokio::test]
async fn two_clients_negotiate_add_audio_video_and_exchange_srtp_audio() {
    conflux_media::init().expect("GStreamer init");

    let server = start_mock_server(
        "127.0.0.1:0".parse().unwrap(),
        MockServerConfig {
            lobby_admit_delay: Duration::from_millis(50),
            server_fqdn: "av-test-sfb2019.local".into(),
            ..Default::default()
        },
    )
    .await
    .expect("mock server starts");

    let meeting_url = server.sample_meeting_url();
    let mut client_a = MeetingClient::new().unwrap();
    let mut client_b = MeetingClient::new().unwrap();
    let mut rx_a = client_a.subscribe();
    let mut rx_b = client_b.subscribe();

    // Both clients join the same meeting and get admitted from lobby
    client_a.join(&meeting_url, "Client A").await.unwrap();
    client_b.join(&meeting_url, "Client B").await.unwrap();

    async fn wait_connected(rx: &mut tokio::sync::broadcast::Receiver<MeetingEvent>) {
        let deadline = tokio::time::Instant::now() + Duration::from_secs(3);
        while tokio::time::Instant::now() < deadline {
            if let Ok(Ok(MeetingEvent::StateChanged(MeetingState::Connected))) =
                tokio::time::timeout(Duration::from_millis(300), rx.recv()).await
            {
                return;
            }
        }
        panic!("client did not reach Connected state");
    }

    wait_connected(&mut rx_a).await;
    wait_connected(&mut rx_b).await;

    // Give the event loop a moment to store addAudioVideo URLs
    tokio::time::sleep(Duration::from_millis(50)).await;

    // Each client generates its own 30-byte SDES-SRTP key and binds a distinct UDP port
    let port_a: u16 = 54210;
    let port_b: u16 = 54212;
    let key_a = conflux_sfb::SrtpKeyMaterial::generate();
    let key_b = conflux_sfb::SrtpKeyMaterial::generate();

    let offer_a = build_audio_sdp_offer("1001", "127.0.0.1", port_a, &key_a.to_sdp_inline_base64());
    let offer_b = build_audio_sdp_offer("2002", "127.0.0.1", port_b, &key_b.to_sdp_inline_base64());

    client_a.add_audio_video(&offer_a).await.unwrap();
    client_b.add_audio_video(&offer_b).await.unwrap();

    async fn wait_av_answer(rx: &mut tokio::sync::broadcast::Receiver<MeetingEvent>) -> String {
        let deadline = tokio::time::Instant::now() + Duration::from_secs(3);
        while tokio::time::Instant::now() < deadline {
            if let Ok(Ok(MeetingEvent::AudioVideoNegotiated { sdp_answer })) =
                tokio::time::timeout(Duration::from_millis(300), rx.recv()).await
            {
                return sdp_answer;
            }
        }
        panic!("did not receive AudioVideoNegotiated event");
    }

    let answer_for_a = wait_av_answer(&mut rx_a).await;
    let answer_for_b = wait_av_answer(&mut rx_b).await;

    let parsed_for_a = conflux_sfb::parse_sdp_answer(&answer_for_a).unwrap();
    let parsed_for_b = conflux_sfb::parse_sdp_answer(&answer_for_b).unwrap();

    assert_eq!(parsed_for_a.remote_port, port_b);
    assert_eq!(parsed_for_b.remote_port, port_a);
    assert_eq!(parsed_for_a.remote_srtp_key.as_ref().unwrap(), &key_b);
    assert_eq!(parsed_for_b.remote_srtp_key.as_ref().unwrap(), &key_a);

    // Start REAL encrypted G.722 SDES-SRTP audio transports on both Client A and Client B!
    let transport_a = conflux_sfb_media::SrtpAudioTransport::new(
        &conflux_sfb_media::SrtpEndpointConfig {
            local_bind_port: port_a,
            remote_host: parsed_for_a.remote_ip,
            remote_port: parsed_for_a.remote_port,
            local_key: key_a.raw,
            remote_key: parsed_for_a.remote_srtp_key.unwrap().raw,
        },
        true,
    )
    .expect("Client A SRTP audio transport");

    let transport_b = conflux_sfb_media::SrtpAudioTransport::new(
        &conflux_sfb_media::SrtpEndpointConfig {
            local_bind_port: port_b,
            remote_host: parsed_for_b.remote_ip,
            remote_port: parsed_for_b.remote_port,
            local_key: key_b.raw,
            remote_key: parsed_for_b.remote_srtp_key.unwrap().raw,
        },
        true,
    )
    .expect("Client B SRTP audio transport");

    transport_a.start().unwrap();
    transport_b.start().unwrap();

    tokio::time::sleep(Duration::from_millis(500)).await;

    let a_rx = transport_a.rx_decoded_frames();
    let b_rx = transport_b.rx_decoded_frames();
    assert!(
        a_rx > 0,
        "Client A should receive & decrypt real G.722 SRTP audio frames from Client B (got {a_rx})"
    );
    assert!(
        b_rx > 0,
        "Client B should receive & decrypt real G.722 SRTP audio frames from Client A (got {b_rx})"
    );

    transport_a.stop();
    transport_b.stop();
    client_a.leave().await.unwrap();
    client_b.leave().await.unwrap();
    server.shutdown();
}

#[tokio::test]
async fn client_exercises_utf8_emoji_chat_typing_renegotiation_and_clean_leave() {
    let server = start_mock_server(
        "127.0.0.1:0".parse().unwrap(),
        MockServerConfig {
            lobby_admit_delay: Duration::from_millis(60),
            server_fqdn: "test-sfb2019.local".into(),
            ..Default::default()
        },
    )
    .await
    .unwrap();
    let meeting_url = format!("{}/alice.organizer/E2ECHAT1", server.base_url);

    let mut client = MeetingClient::new().unwrap();
    let mut events = client.subscribe();
    let _session = client.join(&meeting_url, "Anna Weber").await.unwrap();

    // Wait for Connected
    let connected = tokio::time::timeout(Duration::from_secs(5), async {
        while let Ok(ev) = events.recv().await {
            if matches!(ev, MeetingEvent::StateChanged(MeetingState::Connected)) {
                return true;
            }
        }
        false
    })
    .await
    .unwrap();
    assert!(connected);

    // Wait briefly for UCWA event loop to discover sendMessage / addAudioVideo URLs
    tokio::time::sleep(Duration::from_millis(250)).await;

    // Fetch MRAS relay token
    let mras = client.fetch_media_relay_token().await.unwrap();
    assert!(!mras.relays.is_empty());

    // Send typing indicator (no-op or POST if endpoint present, must not error)
    client.send_typing_indicator().await.unwrap();

    // Send UTF-8 emoji + literal '+' chat and verify exact echo
    let emoji_msg = "Hello 1+1=2 🚀👍";
    client.send_chat(emoji_msg).await.unwrap();
    let echoed = tokio::time::timeout(Duration::from_secs(4), async {
        while let Ok(ev) = events.recv().await {
            if let MeetingEvent::ChatReceived(chat) = ev
                && chat.text.contains("🚀👍")
            {
                return Some(chat.text);
            }
        }
        None
    })
    .await
    .unwrap();
    assert_eq!(echoed.as_deref(), Some(emoji_msg));

    // Graceful stop_application_sharing when not currently sharing
    let _ = client.stop_application_sharing().await;

    // Clean leave -> subsequent send_chat must fail cleanly
    client.leave().await.unwrap();
    assert_eq!(client.state().await, MeetingState::Left);
    assert!(client.send_chat("after leave").await.is_err());

    server.shutdown();
}

#[tokio::test]
async fn two_clients_exchange_multi_party_chat_typing_and_roster_events() {
    let server = start_mock_server(
        "127.0.0.1:0".parse().unwrap(),
        MockServerConfig {
            lobby_admit_delay: Duration::from_millis(40),
            server_fqdn: "127.0.0.1".into(),
            ..Default::default()
        },
    )
    .await
    .unwrap();
    let meeting_url = format!("{}/alice.organizer/MULTI123", server.base_url);

    let mut alice = MeetingClient::new().unwrap();
    let mut bob = MeetingClient::new().unwrap();
    let mut rx_alice = alice.subscribe();
    let mut rx_bob = bob.subscribe();

    alice.join(&meeting_url, "Alice").await.unwrap();
    async fn wait_connected(rx: &mut tokio::sync::broadcast::Receiver<MeetingEvent>) -> bool {
        tokio::time::timeout(Duration::from_secs(4), async {
            while let Ok(ev) = rx.recv().await {
                if matches!(ev, MeetingEvent::StateChanged(MeetingState::Connected)) {
                    return true;
                }
            }
            false
        })
        .await
        .unwrap_or(false)
    }
    assert!(wait_connected(&mut rx_alice).await, "Alice should connect");

    bob.join(&meeting_url, "Bob").await.unwrap();
    assert!(wait_connected(&mut rx_bob).await, "Bob should connect");

    // Alice should see Bob join the roster
    let saw_bob_join = tokio::time::timeout(Duration::from_secs(3), async {
        while let Ok(ev) = rx_alice.recv().await {
            if let MeetingEvent::ParticipantJoined(p) = ev
                && p.display_name == "Bob"
            {
                return true;
            }
        }
        false
    })
    .await
    .unwrap_or(false);
    assert!(
        saw_bob_join,
        "Alice should receive ParticipantJoined for Bob"
    );

    // Give UCWA event loops a moment to store setIsTyping / sendMessage links
    tokio::time::sleep(Duration::from_millis(80)).await;

    // Alice sends typing indicator -> Bob receives TypingStatus(is_typing: true)
    alice.send_typing_indicator().await.unwrap();
    let bob_saw_typing = tokio::time::timeout(Duration::from_secs(3), async {
        while let Ok(ev) = rx_bob.recv().await {
            if matches!(
                ev,
                MeetingEvent::TypingStatus {
                    ref participant_name,
                    is_typing: true
                } if participant_name == "Alice"
            ) {
                return true;
            }
        }
        false
    })
    .await
    .unwrap_or(false);
    assert!(bob_saw_typing, "Bob should receive TypingStatus from Alice");

    // Alice sends a chat message -> Bob receives Incoming ChatReceived from Alice
    alice.send_chat("Hello Bob! 🎉").await.unwrap();
    let bob_saw_msg = tokio::time::timeout(Duration::from_secs(3), async {
        while let Ok(ev) = rx_bob.recv().await {
            if let MeetingEvent::ChatReceived(chat) = ev
                && !chat.is_self
                && chat.sender_name == "Alice"
                && chat.text == "Hello Bob! 🎉"
            {
                return true;
            }
        }
        false
    })
    .await
    .unwrap_or(false);
    assert!(
        bob_saw_msg,
        "Bob should receive broadcasted chat from Alice"
    );

    // Bob leaves -> Alice receives ParticipantLeft
    bob.leave().await.unwrap();
    let alice_saw_leave = tokio::time::timeout(Duration::from_secs(3), async {
        while let Ok(ev) = rx_alice.recv().await {
            if matches!(ev, MeetingEvent::ParticipantLeft { .. }) {
                return true;
            }
        }
        false
    })
    .await
    .unwrap_or(false);
    assert!(
        alice_saw_leave,
        "Alice should receive ParticipantLeft when Bob leaves"
    );

    alice.leave().await.unwrap();
    server.shutdown();
}

#[tokio::test]
async fn mock_server_can_simulate_lobby_denial() {
    let server = start_mock_server(
        "127.0.0.1:0".parse().unwrap(),
        MockServerConfig {
            lobby_admit_delay: Duration::from_millis(40),
            server_fqdn: "127.0.0.1".into(),
            deny_lobby: true,
            ..Default::default()
        },
    )
    .await
    .unwrap();
    let meeting_url = format!("{}/alice.organizer/DENY0001", server.base_url);

    let mut client = MeetingClient::new().unwrap();
    let mut events = client.subscribe();
    client.join(&meeting_url, "Denied Guest").await.unwrap();

    let denied_reason = tokio::time::timeout(Duration::from_secs(4), async {
        while let Ok(ev) = events.recv().await {
            if let MeetingEvent::StateChanged(MeetingState::Denied { reason }) = ev {
                return Some(reason);
            }
        }
        None
    })
    .await
    .unwrap_or(None);

    assert!(
        denied_reason
            .as_deref()
            .is_some_and(|r| r.contains("DeniedByOrganizer")),
        "expected DeniedByOrganizer, got {denied_reason:?}"
    );
    server.shutdown();
}

#[tokio::test]
async fn sfb_camera_toggle_screenshare_recovery_and_double_leave() {
    let server = start_mock_server(
        "127.0.0.1:0".parse().unwrap(),
        MockServerConfig {
            lobby_admit_delay: Duration::from_millis(30),
            server_fqdn: "127.0.0.1".into(),
            appsharing_answer_href: Some(
                "data:application/sdp;charset=utf-8,v%3D0%0D%0Ao%3D-%201%201%20IN%20IP4%20127.0.0.1%0D%0As%3Ds%0D%0At%3D0%200%0D%0Am%3Dapplicationsharing%2055000%20TCP/RTP/SAVP%20127%0D%0Ac%3DIN%20IP4%20127.0.0.1%0D%0A"
                    .into(),
            ),
            ..Default::default()
        },
    )
    .await
    .unwrap();
    let meeting_url = format!("{}/alice.organizer/TOGGLE01", server.base_url);

    let mut client = MeetingClient::new().unwrap();
    let mut events = client.subscribe();
    let mut peer = MeetingClient::new().unwrap();
    let mut peer_events = peer.subscribe();
    client.join(&meeting_url, "Alice Toggle").await.unwrap();
    peer.join(&meeting_url, "Bob Peer").await.unwrap();
    for rx in [&mut events, &mut peer_events] {
        tokio::time::timeout(Duration::from_secs(4), async {
            while let Ok(ev) = rx.recv().await {
                if matches!(ev, MeetingEvent::StateChanged(MeetingState::Connected)) {
                    return;
                }
            }
        })
        .await
        .expect("connected");
    }

    // Give event loop a moment to discover UCWA modality URLs
    tokio::time::sleep(Duration::from_millis(120)).await;

    // 1. Both peers add A/V -> Alice renegotiates video ON -> cam OFF -> cam back ON
    let km = conflux_sfb::SrtpKeyMaterial::generate();
    let km_b = conflux_sfb::SrtpKeyMaterial::generate();
    let offer_audio =
        conflux_sfb::build_audio_sdp_offer("5001", "127.0.0.1", 54100, &km.to_sdp_inline_base64());
    let offer_b = conflux_sfb::build_audio_sdp_offer(
        "6001",
        "127.0.0.1",
        54120,
        &km_b.to_sdp_inline_base64(),
    );
    client
        .add_audio_video(&offer_audio)
        .await
        .expect("add A/V initial");
    peer.add_audio_video(&offer_b).await.expect("peer add A/V");
    let av_ready = tokio::time::timeout(Duration::from_secs(4), async {
        while let Ok(ev) = events.recv().await {
            if matches!(ev, MeetingEvent::AudioVideoNegotiated { .. }) {
                return true;
            }
        }
        false
    })
    .await
    .unwrap_or(false);
    assert!(
        av_ready,
        "initial add_audio_video should emit AudioVideoNegotiated"
    );
    // Give UCWA event loop a moment to fetch audioVideoSession and store renegotiations_url
    tokio::time::sleep(Duration::from_millis(120)).await;

    let offer_cam_on = conflux_sfb::build_video_sdp_offer(
        "5002",
        "127.0.0.1",
        54102,
        &km.to_sdp_inline_base64(),
        false,
    );
    client
        .renegotiate_audio_video(&offer_cam_on)
        .await
        .expect("renegotiate cam ON");

    let offer_cam_off =
        conflux_sfb::build_audio_sdp_offer("5003", "127.0.0.1", 54100, &km.to_sdp_inline_base64());
    client
        .renegotiate_audio_video(&offer_cam_off)
        .await
        .expect("renegotiate cam OFF");

    let offer_cam_back = conflux_sfb::build_video_sdp_offer(
        "5004",
        "127.0.0.1",
        54104,
        &km.to_sdp_inline_base64(),
        false,
    );
    client
        .renegotiate_audio_video(&offer_cam_back)
        .await
        .expect("renegotiate cam back ON");

    // 2. Start application sharing -> stop -> renegotiate camera ON again
    let as_offer = client
        .start_application_sharing()
        .await
        .expect("start application sharing");
    assert!(as_offer.local_port > 0);
    let _ = client.stop_application_sharing().await;
    client
        .renegotiate_audio_video(&offer_cam_back)
        .await
        .expect("restore camera after application sharing");

    // 3. Idempotent double leave
    client.leave().await.expect("first leave");
    let _ = client.leave().await;
    peer.leave().await.expect("peer leave");
    server.shutdown();
}

#[tokio::test]
async fn sfb_mid_call_leave_late_joiner_and_abrupt_server_drop() {
    let server = start_mock_server(
        "127.0.0.1:0".parse().unwrap(),
        MockServerConfig {
            lobby_admit_delay: Duration::from_millis(30),
            server_fqdn: "127.0.0.1".into(),
            ..Default::default()
        },
    )
    .await
    .unwrap();
    let meeting_url = format!("{}/alice.organizer/LATE0001", server.base_url);

    let mut alice = MeetingClient::new().unwrap();
    let mut a_ev = alice.subscribe();
    alice.join(&meeting_url, "Alice").await.unwrap();
    tokio::time::timeout(Duration::from_secs(4), async {
        while let Ok(ev) = a_ev.recv().await {
            if matches!(ev, MeetingEvent::StateChanged(MeetingState::Connected)) {
                return;
            }
        }
    })
    .await
    .expect("alice connected");

    let mut bob = MeetingClient::new().unwrap();
    let mut b_ev = bob.subscribe();
    bob.join(&meeting_url, "Bob").await.unwrap();
    tokio::time::timeout(Duration::from_secs(4), async {
        while let Ok(ev) = b_ev.recv().await {
            if matches!(ev, MeetingEvent::StateChanged(MeetingState::Connected)) {
                return;
            }
        }
    })
    .await
    .expect("bob connected");

    // Bob leaves mid-call
    bob.leave().await.unwrap();

    // Late joiner Carol joins and exchanges chat with Alice
    let mut carol = MeetingClient::new().unwrap();
    let mut c_ev = carol.subscribe();
    carol.join(&meeting_url, "Carol Late").await.unwrap();
    tokio::time::timeout(Duration::from_secs(4), async {
        while let Ok(ev) = c_ev.recv().await {
            if matches!(ev, MeetingEvent::StateChanged(MeetingState::Connected)) {
                return;
            }
        }
    })
    .await
    .expect("carol connected");

    alice.send_chat("Welcome Carol!").await.unwrap();
    let carol_got_chat = tokio::time::timeout(Duration::from_secs(4), async {
        while let Ok(ev) = c_ev.recv().await {
            if let MeetingEvent::ChatReceived(m) = ev
                && m.text.contains("Welcome Carol!")
            {
                return true;
            }
        }
        false
    })
    .await
    .unwrap_or(false);
    assert!(
        carol_got_chat,
        "Late joiner Carol should receive Alice's chat"
    );

    // Abrupt server shutdown mid-call: subsequent chat must return Err cleanly (no panic/hang)
    server.shutdown();
    tokio::time::sleep(Duration::from_millis(100)).await;
    let post_drop = tokio::time::timeout(Duration::from_secs(4), alice.send_chat("after drop"))
        .await
        .expect("send_chat after server drop must not hang");
    assert!(
        post_drop.is_err(),
        "send_chat after abrupt server shutdown must fail cleanly"
    );
    let _ = tokio::time::timeout(Duration::from_secs(3), alice.leave()).await;
    let _ = tokio::time::timeout(Duration::from_secs(3), carol.leave()).await;
}
