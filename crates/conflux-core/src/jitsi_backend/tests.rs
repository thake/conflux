use super::mock_server::{MockJitsiAction, MockJitsiServer};
use super::*;
use std::time::Duration;

#[test]
fn jitsi_sender_video_constraints_drive_simulcast_mask_cap_and_height() {
    let quality = AdaptiveVideoQuality::new(AdaptiveBitrateConfig::webrtc_camera());
    let mask = AtomicU8::new(SIMULCAST_MASK_ALL);

    apply_jitsi_sender_video_constraints(180, &quality, &mask);
    assert_eq!(mask.load(Ordering::Relaxed), SIMULCAST_MASK_Q);
    assert_eq!(quality.external_max_height(), 180);

    apply_jitsi_sender_video_constraints(360, &quality, &mask);
    assert_eq!(
        mask.load(Ordering::Relaxed),
        SIMULCAST_MASK_Q | SIMULCAST_MASK_H
    );
    assert_eq!(quality.external_max_height(), 360);

    apply_jitsi_sender_video_constraints(720, &quality, &mask);
    assert_eq!(mask.load(Ordering::Relaxed), SIMULCAST_MASK_ALL);
    assert_eq!(quality.external_max_height(), 720);

    apply_jitsi_sender_video_constraints(1080, &quality, &mask);
    assert_eq!(mask.load(Ordering::Relaxed), SIMULCAST_MASK_ALL);
    assert_eq!(quality.external_max_height(), 0);

    apply_jitsi_sender_video_constraints(0, &quality, &mask);
    assert_eq!(mask.load(Ordering::Relaxed), SIMULCAST_MASK_Q);
    assert_eq!(quality.external_max_height(), 180);
}

#[tokio::test]
async fn jitsi_source_add_remove_churn_reuses_slots_and_prevents_leaks() {
    let base = conflux_jitsi::parse_jingle_iq(
        r#"<iq id="i1" from="r@muc.meet.jitsi/focus" to="me@meet.jitsi/1" type="set" xmlns="jabber:client">
          <jingle action="session-initiate" initiator="r@muc.meet.jitsi/focus" sid="s1" xmlns="urn:xmpp:jingle:1">
            <group semantics="BUNDLE" xmlns="urn:xmpp:jingle:apps:grouping:0"><content name="video"/></group>
            <content creator="initiator" name="video" senders="both">
              <description media="video" xmlns="urn:xmpp:jingle:apps:rtp:1">
                <payload-type id="100" name="VP8" clockrate="90000"/>
                <rtcp-mux/>
              </description>
              <transport ufrag="u" pwd="p123456789012345678901" xmlns="urn:xmpp:jingle:transports:ice-udp:1">
                <fingerprint hash="sha-256" setup="actpass" xmlns="urn:xmpp:jingle:apps:dtls:0">AA:BB</fingerprint>
              </transport>
            </content>
          </jingle>
        </iq>"#,
    )
    .unwrap();
    let base_offer = Arc::new(Mutex::new(Some(base)));
    let remote_tracks: Arc<Mutex<Vec<UnifiedPlanRemoteTrack>>> = Arc::new(Mutex::new(Vec::new()));
    let mid_to_owner: Arc<Mutex<HashMap<String, String>>> = Arc::new(Mutex::new(HashMap::new()));
    let active_peer: Arc<Mutex<Option<JitsiActivePeer>>> = Arc::new(Mutex::new(None));
    let (inbound_tx, mut inbound_rx) = broadcast::channel(128);

    // Simulate 50 sequential join -> remove cycles; inactive slots must be reused (bounded SDP)
    // and `mid_to_owner` must drain to 0 with 50 `video_ended` tombstones emitted.
    for i in 0..50u32 {
        let ssrc = 10_000 + i;
        let add_xml = format!(
            r#"<iq id="a{i}" from="r@muc.meet.jitsi/focus" to="me@meet.jitsi/1" type="set" xmlns="jabber:client">
              <jingle action="source-add" initiator="r@muc.meet.jitsi/focus" sid="s1" xmlns="urn:xmpp:jingle:1">
                <content creator="initiator" name="video" senders="both">
                  <description media="video" xmlns="urn:xmpp:jingle:apps:rtp:1">
                    <source ssrc="{ssrc}" xmlns="urn:xmpp:jingle:apps:rtp:ssma:0">
                      <parameter name="cname" value="c{i}"/>
                      <parameter name="msid" value="s{i} t{i}"/>
                      <ssrc-info owner="r@muc.meet.jitsi/peer{i}" xmlns="http://jitsi.org/jitmeet"/>
                    </source>
                  </description>
                </content>
              </jingle>
            </iq>"#
        );
        let add = conflux_jitsi::parse_jingle_iq(&add_xml).unwrap();
        apply_jingle_source_add(
            &add,
            &base_offer,
            &remote_tracks,
            &mid_to_owner,
            &active_peer,
            &["q", "h", "f"],
            None,
        )
        .await;

        let rem_xml = add_xml.replace("action=\"source-add\"", "action=\"source-remove\"");
        let rem = conflux_jitsi::parse_jingle_iq(&rem_xml).unwrap();
        apply_jingle_source_remove(
            &rem,
            &base_offer,
            &remote_tracks,
            &mid_to_owner,
            &inbound_tx,
            &active_peer,
            &["q", "h", "f"],
            None,
        )
        .await;
    }

    assert_eq!(mid_to_owner.lock().await.len(), 0);
    let tracks = remote_tracks.lock().await;
    assert_eq!(
        tracks.len(),
        1,
        "50 churn cycles must reuse 1 m-section slot"
    );
    assert!(!tracks[0].active);
    drop(tracks);

    let mut ended_count = 0usize;
    while let Ok(sample) = inbound_rx.try_recv() {
        if sample.is_ended() {
            ended_count += 1;
        }
    }
    assert_eq!(ended_count, 50);

    // Also verify same participant's camera + simultaneous screenshare get 2 distinct active tracks!
    let dual_xml = r#"<iq id="dual" from="r@muc.meet.jitsi/focus" to="me@meet.jitsi/1" type="set" xmlns="jabber:client">
      <jingle action="source-add" initiator="r@muc.meet.jitsi/focus" sid="s1" xmlns="urn:xmpp:jingle:1">
        <content creator="initiator" name="video" senders="both">
          <description media="video" xmlns="urn:xmpp:jingle:apps:rtp:1">
            <source ssrc="5001" xmlns="urn:xmpp:jingle:apps:rtp:ssma:0">
              <parameter name="msid" value="alice cam0"/>
              <ssrc-info owner="r@muc.meet.jitsi/alice" xmlns="http://jitsi.org/jitmeet"/>
            </source>
            <source ssrc="5002" xmlns="urn:xmpp:jingle:apps:rtp:ssma:0">
              <parameter name="msid" value="alice screen0"/>
              <ssrc-info owner="r@muc.meet.jitsi/alice" xmlns="http://jitsi.org/jitmeet"/>
            </source>
          </description>
        </content>
      </jingle>
    </iq>"#;
    let dual = conflux_jitsi::parse_jingle_iq(dual_xml).unwrap();
    apply_jingle_source_add(
        &dual,
        &base_offer,
        &remote_tracks,
        &mid_to_owner,
        &active_peer,
        &["q", "h", "f"],
        None,
    )
    .await;
    assert_eq!(
        remote_tracks
            .lock()
            .await
            .iter()
            .filter(|t| t.active)
            .count(),
        2,
        "Simultaneous camera + screenshare from the same Jitsi participant must both be active"
    );
}

#[test]
fn jitsi_live_poll_is_not_marked_published() {
    let live = JitsiPoll {
        id: "p1".into(),
        question: "Lunch?".into(),
        options: vec![conflux_jitsi::JitsiPollOption {
            id: 0,
            label: "Pizza".into(),
            votes: 1,
        }],
        voters: HashMap::new(),
        ended: false,
    };
    let mapped = map_jitsi_poll(live);
    assert!(
        !mapped.published,
        "R2.12: live Jitsi poll (ended=false) must not show as 'Results published'"
    );
}

#[tokio::test]
async fn jitsi_mute_all_respects_except_presenters_and_surfaces_disconnect_errors() {
    let muted_targets: Arc<std::sync::Mutex<Vec<String>>> =
        Arc::new(std::sync::Mutex::new(Vec::new()));
    let muted_bg = Arc::clone(&muted_targets);

    let server = MockJitsiServer::start(move |s| {
        if s.starts_with("<presence") {
            MockJitsiAction::Reply(vec![
                "<presence from='r84@conference.meet.jitsi/local' xmlns='jabber:client'><x xmlns='http://jabber.org/protocol/muc#user'><item affiliation='owner' role='moderator'/><status code='110'/></x></presence>".into(),
                "<presence from='r84@conference.meet.jitsi/comod' xmlns='jabber:client'><nick xmlns='http://jabber.org/protocol/nick'>CoMod</nick><x xmlns='http://jabber.org/protocol/muc#user'><item affiliation='owner' role='moderator'/></x></presence>".into(),
                "<presence from='r84@conference.meet.jitsi/guest1' xmlns='jabber:client'><nick xmlns='http://jabber.org/protocol/nick'>Guest One</nick><x xmlns='http://jabber.org/protocol/muc#user'><item affiliation='none' role='participant'/></x></presence>".into(),
                "<message from='r84@conference.meet.jitsi' type='groupchat' xmlns='jabber:client'><json-message xmlns='http://jitsi.org/jitmeet'>{\"type\":\"breakout-rooms\",\"event\":\"update\",\"rooms\":{\"br1@breakout.meet.jitsi\":{\"id\":\"br1\",\"name\":\"Room 1\",\"isMainRoom\":false,\"participants\":{}}}}</json-message></message>".into(),
            ])
        } else if s.contains("<mute xmlns='http://jitsi.org/protocol/audio'>")
            && let Some(to_start) = s.find("to='")
        {
            let rest = &s[to_start + 4..];
            if let Some(to_end) = rest.find('\'')
                && let Ok(mut g) = muted_bg.lock()
            {
                g.push(rest[..to_end].to_string());
            }
            MockJitsiAction::Ignore
        } else {
            MockJitsiAction::Ignore
        }
    })
    .await;

    let client = JitsiClient::new().unwrap();
    client
        .join(&server.url("r84"), "Host")
        .await
        .expect("join mock jitsi");

    // Wait until remote moderator, attendee, and breakout room are registered
    let deadline = tokio::time::Instant::now() + Duration::from_secs(3);
    while tokio::time::Instant::now() < deadline {
        if client.participants().await.len() >= 2 && !client.breakout_rooms().await.is_empty() {
            break;
        }
        tokio::time::sleep(Duration::from_millis(30)).await;
    }
    assert!(client.participants().await.len() >= 2);

    let mod_adapter = JitsiModeratorAdapter {
        client: client.clone(),
    };
    let br_adapter = JitsiBreakoutAdapter {
        client: client.clone(),
    };

    // 1. Connected mute_all(except_presenters=true) must mute guest1 but NOT comod!
    mod_adapter
        .mute_all(true)
        .await
        .expect("connected mute_all(true)");
    tokio::time::sleep(Duration::from_millis(120)).await;
    let muted = muted_targets.lock().unwrap().clone();
    assert!(
        muted.iter().any(|t| t.ends_with("/guest1")),
        "expected guest1 to be muted, got {muted:?}"
    );
    assert!(
        !muted.iter().any(|t| t.ends_with("/comod")),
        "R8.4: JitsiModeratorAdapter::mute_all(true) must skip co-moderators (got {muted:?})"
    );

    // 2. Disconnect WS -> both mute_all(true) and close_all_rooms() must return Err(...)!
    server.close_ws();
    tokio::time::sleep(Duration::from_millis(180)).await;

    assert!(
        mod_adapter.mute_all(true).await.is_err(),
        "R8.4: JitsiModeratorAdapter::mute_all must return Err when XMPP WS is disconnected"
    );
    assert!(
        br_adapter.close_all_rooms().await.is_err(),
        "R8.4: JitsiBreakoutAdapter::close_all_rooms must return Err when XMPP WS is disconnected"
    );
}

#[tokio::test]
async fn jitsi_jingle_terminated_emits_video_ended_for_active_tracks() {
    let accept_seen = Arc::new(tokio::sync::Notify::new());
    let accept_bg = Arc::clone(&accept_seen);

    let server = MockJitsiServer::start(move |s| {
        if s.starts_with("<presence") {
            MockJitsiAction::Reply(vec![
                "<presence from='r113@conference.meet.jitsi/local' xmlns='jabber:client'><x xmlns='http://jabber.org/protocol/muc#user'><item affiliation='none' role='participant'/><status code='110'/></x></presence>".into(),
                "<presence from='r113@conference.meet.jitsi/alice' xmlns='jabber:client'><nick xmlns='http://jabber.org/protocol/nick'>Alice</nick><x xmlns='http://jabber.org/protocol/muc#user'><item affiliation='none' role='participant'/></x></presence>".into(),
                "<iq id='j1' from='r113@conference.meet.jitsi/focus' to='me@meet.jitsi/1' type='set' xmlns='jabber:client'>\
                  <jingle action='session-initiate' initiator='r113@conference.meet.jitsi/focus' sid='s113' xmlns='urn:xmpp:jingle:1'>\
                    <group semantics='BUNDLE' xmlns='urn:xmpp:jingle:apps:grouping:0'><content name='audio'/><content name='video'/></group>\
                    <content creator='initiator' name='audio' senders='both'>\
                      <description media='audio' xmlns='urn:xmpp:jingle:apps:rtp:1'><payload-type id='111' name='opus' clockrate='48000' channels='2'/><rtcp-mux/></description>\
                      <transport ufrag='u113' pwd='p113password1234567890' xmlns='urn:xmpp:jingle:transports:ice-udp:1'>\
                        <fingerprint hash='sha-256' setup='actpass' xmlns='urn:xmpp:jingle:apps:dtls:0'>00:11:22:33:44:55:66:77:88:99:AA:BB:CC:DD:EE:FF:00:11:22:33:44:55:66:77:88:99:AA:BB:CC:DD:EE:FF</fingerprint>\
                        <candidate component='1' foundation='1' generation='0' id='c1' ip='127.0.0.1' port='12345' priority='2130706431' protocol='udp' type='host'/>\
                      </transport>\
                    </content>\
                    <content creator='initiator' name='video' senders='both'>\
                      <description media='video' xmlns='urn:xmpp:jingle:apps:rtp:1'><payload-type id='96' name='VP8' clockrate='90000'/><rtcp-mux/></description>\
                      <transport ufrag='u113' pwd='p113password1234567890' xmlns='urn:xmpp:jingle:transports:ice-udp:1'>\
                        <fingerprint hash='sha-256' setup='actpass' xmlns='urn:xmpp:jingle:apps:dtls:0'>00:11:22:33:44:55:66:77:88:99:AA:BB:CC:DD:EE:FF:00:11:22:33:44:55:66:77:88:99:AA:BB:CC:DD:EE:FF</fingerprint>\
                        <candidate component='1' foundation='1' generation='0' id='c2' ip='127.0.0.1' port='12345' priority='2130706431' protocol='udp' type='host'/>\
                      </transport>\
                    </content>\
                  </jingle>\
                </iq>".into(),
                "<iq id='sa1' from='r113@conference.meet.jitsi/focus' to='me@meet.jitsi/1' type='set' xmlns='jabber:client'>\
                  <jingle action='source-add' initiator='r113@conference.meet.jitsi/focus' sid='s113' xmlns='urn:xmpp:jingle:1'>\
                    <content creator='initiator' name='video' senders='both'>\
                      <description media='video' xmlns='urn:xmpp:jingle:apps:rtp:1'>\
                        <source ssrc='5001' xmlns='urn:xmpp:jingle:apps:rtp:ssma:0'>\
                          <parameter name='msid' value='alice cam0'/>\
                          <ssrc-info owner='r113@conference.meet.jitsi/alice' xmlns='http://jitsi.org/jitmeet'/>\
                        </source>\
                      </description>\
                    </content>\
                  </jingle>\
                </iq>".into(),
            ])
        } else {
            if s.contains("session-accept") {
                accept_bg.notify_one();
            }
            MockJitsiAction::Ignore
        }
    })
    .await;

    let mut backend = JitsiBackend::new().expect("new JitsiBackend");
    backend
        .join(&server.url("r113"), "Viewer")
        .await
        .expect("join mock jitsi");
    let mut bridge = backend
        .start_webrtc_media()
        .await
        .expect("start_webrtc_media")
        .expect("Jitsi media bridge");

    // Event-driven wait for session-accept before sending session-terminate (no tight wall-clock race!)
    let _ = tokio::time::timeout(Duration::from_secs(3), accept_seen.notified()).await;
    tokio::time::sleep(Duration::from_millis(80)).await;
    server.push_stanza(
        "<iq id='term-1' from='r113@conference.meet.jitsi/focus' to='me@meet.jitsi/1' type='set' xmlns='jabber:client'><jingle action='session-terminate' sid='s113' xmlns='urn:xmpp:jingle:1'/></iq>",
    );

    let mut saw_ended = false;
    let deadline = tokio::time::Instant::now() + Duration::from_secs(2);
    while tokio::time::Instant::now() < deadline {
        if let Ok(Ok(sample)) =
            tokio::time::timeout(Duration::from_millis(120), bridge.inbound_rx.recv()).await
            && sample.is_ended()
            && sample.mid.contains("5001")
        {
            saw_ended = true;
            break;
        }
    }
    assert!(
        saw_ended,
        "R11.3: Jitsi JingleTerminated must emit video_ended for previously active remote tracks"
    );

    let _ = backend.leave().await;
}

#[tokio::test]
async fn jitsi_self_presence_echo_on_mute_does_not_emit_duplicate_connected() {
    let server = MockJitsiServer::start(|s| {
        if s.starts_with("<presence") {
            let to_attr = s
                .find("to='")
                .and_then(|i| s[i + 4..].split('\'').next())
                .unwrap_or("r133@conference.meet.jitsi/local");
            MockJitsiAction::Reply(vec![format!(
                "<presence from='{to_attr}' xmlns='jabber:client'><x xmlns='http://jabber.org/protocol/muc#user'><item affiliation='none' role='participant'/><status code='110'/></x></presence>"
            )])
        } else {
            MockJitsiAction::Ignore
        }
    })
    .await;

    let client = JitsiClient::new().unwrap();
    let mut events = client.subscribe();
    client
        .join(&server.url("r133"), "Tester")
        .await
        .expect("join mock jitsi");

    // Consume initial Connected
    let mut initial_connected = false;
    let deadline = tokio::time::Instant::now() + Duration::from_secs(2);
    while tokio::time::Instant::now() < deadline && !initial_connected {
        if let Ok(Ok(JitsiEvent::StateChanged(conflux_jitsi::JitsiState::Connected))) =
            tokio::time::timeout(Duration::from_millis(120), events.recv()).await
        {
            initial_connected = true;
        }
    }
    assert!(initial_connected, "expected initial JitsiState::Connected");

    // Now toggle mute & raise hand -> Prosody echoes self-presence, must NOT emit duplicate Connected!
    client.set_audio_muted(false).await.unwrap();
    client.set_raise_hand(true).await.unwrap();
    let mut spurious_connected = 0usize;
    let wait_until = tokio::time::Instant::now() + Duration::from_millis(300);
    while tokio::time::Instant::now() < wait_until {
        if let Ok(Ok(JitsiEvent::StateChanged(conflux_jitsi::JitsiState::Connected))) =
            tokio::time::timeout(Duration::from_millis(60), events.recv()).await
        {
            spurious_connected += 1;
        }
    }
    assert_eq!(
        spurious_connected, 0,
        "R13.3: Jitsi self-presence echo on mute/hand-raise must not emit spurious duplicate JitsiState::Connected"
    );

    let _ = client.leave().await;
}

#[tokio::test]
async fn jitsi_source_remove_and_participant_left_emit_audio_ended() {
    let base_xml = r#"<iq id="init" from="r@muc.meet.jitsi/focus" to="me@meet.jitsi/1" type="set" xmlns="jabber:client">
      <jingle action="session-initiate" initiator="r@muc.meet.jitsi/focus" sid="s1" xmlns="urn:xmpp:jingle:1">
        <content creator="initiator" name="audio" senders="both">
          <description media="audio" xmlns="urn:xmpp:jingle:apps:rtp:1"><payload-type id="111" name="opus" clockrate="48000" channels="2"/><rtcp-mux/></description>
          <transport ufrag="u1" pwd="p1" xmlns="urn:xmpp:jingle:transports:ice-udp:1"/>
        </content>
        <content creator="initiator" name="video" senders="both">
          <description media="video" xmlns="urn:xmpp:jingle:apps:rtp:1"><payload-type id="96" name="VP8" clockrate="90000"/><rtcp-mux/></description>
          <transport ufrag="u1" pwd="p1" xmlns="urn:xmpp:jingle:transports:ice-udp:1"/>
        </content>
      </jingle>
    </iq>"#;
    let base_offer = Arc::new(Mutex::new(Some(
        conflux_jitsi::parse_jingle_iq(base_xml).unwrap(),
    )));
    let remote_tracks: Arc<Mutex<Vec<UnifiedPlanRemoteTrack>>> = Arc::new(Mutex::new(Vec::new()));
    let mid_to_owner: Arc<Mutex<HashMap<String, String>>> = Arc::new(Mutex::new(HashMap::new()));
    let active_peer: Arc<Mutex<Option<JitsiActivePeer>>> = Arc::new(Mutex::new(None));
    let (inbound_tx, mut inbound_rx) = broadcast::channel(32);

    let add_xml = r#"<iq id="add1" from="r@muc.meet.jitsi/focus" to="me@meet.jitsi/1" type="set" xmlns="jabber:client">
      <jingle action="source-add" initiator="r@muc.meet.jitsi/focus" sid="s1" xmlns="urn:xmpp:jingle:1">
        <content creator="initiator" name="audio" senders="both">
          <description media="audio" xmlns="urn:xmpp:jingle:apps:rtp:1">
            <source ssrc="6001" xmlns="urn:xmpp:jingle:apps:rtp:ssma:0">
              <parameter name="msid" value="alice a0"/>
              <ssrc-info owner="r@muc.meet.jitsi/alice" xmlns="http://jitsi.org/jitmeet"/>
            </source>
            <source ssrc="6002" xmlns="urn:xmpp:jingle:apps:rtp:ssma:0">
              <parameter name="msid" value="bob a0"/>
              <ssrc-info owner="r@muc.meet.jitsi/bob" xmlns="http://jitsi.org/jitmeet"/>
            </source>
          </description>
        </content>
      </jingle>
    </iq>"#;
    let add = conflux_jitsi::parse_jingle_iq(add_xml).unwrap();
    apply_jingle_source_add(
        &add,
        &base_offer,
        &remote_tracks,
        &mid_to_owner,
        &active_peer,
        &["q", "f"],
        None,
    )
    .await;

    let rem_xml = r#"<iq id="rem1" from="r@muc.meet.jitsi/focus" to="me@meet.jitsi/1" type="set" xmlns="jabber:client">
      <jingle action="source-remove" initiator="r@muc.meet.jitsi/focus" sid="s1" xmlns="urn:xmpp:jingle:1">
        <content creator="initiator" name="audio" senders="both">
          <description media="audio" xmlns="urn:xmpp:jingle:apps:rtp:1">
            <source ssrc="6001" xmlns="urn:xmpp:jingle:apps:rtp:ssma:0"/>
          </description>
        </content>
      </jingle>
    </iq>"#;
    let rem = conflux_jitsi::parse_jingle_iq(rem_xml).unwrap();
    apply_jingle_source_remove(
        &rem,
        &base_offer,
        &remote_tracks,
        &mid_to_owner,
        &inbound_tx,
        &active_peer,
        &["q", "f"],
        None,
    )
    .await;
    deactivate_tracks_for_participant(
        "bob",
        &base_offer,
        &remote_tracks,
        &mid_to_owner,
        &inbound_tx,
        &active_peer,
        &["q", "f"],
        None,
    )
    .await;

    let mut ended_audio = Vec::new();
    while let Ok(sample) = inbound_rx.try_recv() {
        if sample.is_ended() && sample.kind == WebRtcMediaKind::Audio {
            ended_audio.push(sample.mid);
        }
    }
    assert_eq!(
        ended_audio.len(),
        2,
        "R13.4: apply_jingle_source_remove & deactivate_tracks_for_participant must emit audio_ended for deactivated audio tracks (got {ended_audio:?})"
    );
}

#[tokio::test]
async fn jitsi_json_source_add_keeps_rtx_and_sim_unified_while_separating_desktop() {
    let base_xml = r#"<iq id="init1" from="r@muc.meet.jitsi/focus" to="me@meet.jitsi/1" type="set" xmlns="jabber:client">
      <jingle action="session-initiate" initiator="r@muc.meet.jitsi/focus" sid="s-ss" xmlns="urn:xmpp:jingle:1">
        <content creator="initiator" name="video" senders="both">
          <description media="video" xmlns="urn:xmpp:jingle:apps:rtp:1">
            <payload-type id="100" name="VP8" clockrate="90000"/>
          </description>
          <transport ufrag="u1" pwd="p1" xmlns="urn:xmpp:jingle:transports:ice-udp:1"/>
        </content>
      </jingle>
    </iq>"#;
    let base_offer = Arc::new(Mutex::new(Some(
        conflux_jitsi::parse_jingle_iq(base_xml).unwrap(),
    )));
    let remote_tracks: Arc<Mutex<Vec<UnifiedPlanRemoteTrack>>> = Arc::new(Mutex::new(Vec::new()));
    let mid_to_owner: Arc<Mutex<HashMap<String, String>>> = Arc::new(Mutex::new(HashMap::new()));
    let active_peer: Arc<Mutex<Option<JitsiActivePeer>>> = Arc::new(Mutex::new(None));

    // Real Jicofo json-encoded-sources pattern: `"m"` only on primary SSRC, `"n"` on all SSRCs,
    // `"v":"d"` only on primary desktop SSRC; FID/SIM link primary+RTX+simulcast layers.
    let add_xml = r#"<iq id="add-ss" from="r@muc.meet.jitsi/focus" to="me@meet.jitsi/1" type="set" xmlns="jabber:client">
      <jingle action="source-add" initiator="r@muc.meet.jitsi/focus" sid="s-ss" xmlns="urn:xmpp:jingle:1">
        <json-message xmlns="http://jitsi.org/jitmeet">{"sources":{"alice":[[{"s":1001,"n":"alice-v0","m":"ms1 v0"},{"s":1002,"n":"alice-v0"},{"s":1003,"n":"alice-v0"},{"s":2001,"n":"alice-v1","m":"ms2 v1","v":"d"},{"s":2002,"n":"alice-v1"}],[["f",1001,1002],["s",1001,1003],["f",2001,2002]],[]]}}</json-message>
      </jingle>
    </iq>"#;
    let add = conflux_jitsi::parse_jingle_iq(add_xml).unwrap();
    apply_jingle_source_add(
        &add,
        &base_offer,
        &remote_tracks,
        &mid_to_owner,
        &active_peer,
        &["q", "f"],
        None,
    )
    .await;

    let tracks = remote_tracks.lock().await;
    assert_eq!(
        tracks.len(),
        2,
        "camera (3 SSRCs) and desktop (2 SSRCs) must form exactly 2 Unified Plan tracks, got {tracks:?}"
    );
    let cam = tracks
        .iter()
        .find(|t| !t.is_screenshare())
        .expect("camera track");
    let ss = tracks
        .iter()
        .find(|t| t.is_screenshare())
        .expect("desktop track");
    assert_eq!(cam.ssrcs.len(), 3);
    assert_eq!(ss.ssrcs.len(), 2);
}

#[tokio::test]
async fn jitsi_late_join_session_initiate_partitions_preexisting_sources_and_avoids_rtx_bridging() {
    // Late-join `session-initiate` containing JVB dummy sources + pre-existing Alice's camera
    // and simultaneous desktop screenshare (whose RTX SSRCs omit both `label` and `msid`).
    let late_init_xml = r#"<iq id="init-late" from="r@muc.meet.jitsi/focus" to="me@meet.jitsi/1" type="set" xmlns="jabber:client">
      <jingle action="session-initiate" initiator="r@muc.meet.jitsi/focus" sid="s-late" xmlns="urn:xmpp:jingle:1">
        <content creator="initiator" name="audio" senders="both">
          <description media="audio" xmlns="urn:xmpp:jingle:apps:rtp:1">
            <payload-type id="111" name="opus" clockrate="48000" channels="2"/>
            <source ssrc="1111" xmlns="urn:xmpp:jingle:apps:rtp:ssma:0">
              <parameter name="msid" value="mixedmslabel mixedlabelaudio0"/>
              <ssrc-info owner="jvb" xmlns="http://jitsi.org/jitmeet"/>
            </source>
            <source ssrc="2222" xmlns="urn:xmpp:jingle:apps:rtp:ssma:0">
              <parameter name="msid" value="alice-ms a0"/>
              <ssrc-info owner="r@muc.meet.jitsi/alice" xmlns="http://jitsi.org/jitmeet"/>
            </source>
          </description>
          <transport ufrag="u1" pwd="p1" xmlns="urn:xmpp:jingle:transports:ice-udp:1"/>
        </content>
        <content creator="initiator" name="video" senders="both">
          <description media="video" xmlns="urn:xmpp:jingle:apps:rtp:1">
            <payload-type id="100" name="VP8" clockrate="90000"/>
            <source ssrc="9999" xmlns="urn:xmpp:jingle:apps:rtp:ssma:0">
              <ssrc-info owner="jvb" xmlns="http://jitsi.org/jitmeet"/>
            </source>
            <source ssrc="3001" videoType="camera" xmlns="urn:xmpp:jingle:apps:rtp:ssma:0">
              <parameter name="msid" value="alice-ms v0"/>
              <ssrc-info owner="r@muc.meet.jitsi/alice" xmlns="http://jitsi.org/jitmeet"/>
            </source>
            <source ssrc="3002" xmlns="urn:xmpp:jingle:apps:rtp:ssma:0">
              <ssrc-info owner="r@muc.meet.jitsi/alice" xmlns="http://jitsi.org/jitmeet"/>
            </source>
            <source ssrc="4001" videoType="desktop" xmlns="urn:xmpp:jingle:apps:rtp:ssma:0">
              <parameter name="msid" value="alice-ms v1"/>
              <ssrc-info owner="r@muc.meet.jitsi/alice" xmlns="http://jitsi.org/jitmeet"/>
            </source>
            <source ssrc="4002" xmlns="urn:xmpp:jingle:apps:rtp:ssma:0">
              <ssrc-info owner="r@muc.meet.jitsi/alice" xmlns="http://jitsi.org/jitmeet"/>
            </source>
            <ssrc-group semantics="FID" xmlns="urn:xmpp:jingle:apps:rtp:ssma:0">
              <source ssrc="3001"/>
              <source ssrc="3002"/>
            </ssrc-group>
            <ssrc-group semantics="FID" xmlns="urn:xmpp:jingle:apps:rtp:ssma:0">
              <source ssrc="4001"/>
              <source ssrc="4002"/>
            </ssrc-group>
          </description>
          <transport ufrag="u1" pwd="p1" xmlns="urn:xmpp:jingle:transports:ice-udp:1"/>
        </content>
      </jingle>
    </iq>"#;
    let offer = conflux_jitsi::parse_jingle_iq(late_init_xml).unwrap();
    let (stripped, remotes) = partition_jingle_session_initiate(&offer);

    // JVB dummy sources remain in `stripped`, while Alice's sources are extracted.
    let base_audio = stripped
        .contents
        .iter()
        .find(|c| c.media == "audio")
        .unwrap();
    assert_eq!(base_audio.ssrcs.len(), 1);
    assert_eq!(base_audio.ssrcs[0].ssrc, "1111");
    let base_video = stripped
        .contents
        .iter()
        .find(|c| c.media == "video")
        .unwrap();
    assert_eq!(base_video.ssrcs.len(), 1);
    assert_eq!(base_video.ssrcs[0].ssrc, "9999");

    let mut tracks = Vec::new();
    let mut owner_map = HashMap::new();
    assert!(merge_jingle_sources_into_tracks(
        &remotes,
        &mut tracks,
        &mut owner_map
    ));

    // Must yield 3 separate Unified Plan tracks: Alice audio, Alice camera (FID 3001+3002),
    // and Alice desktop screenshare (FID 4001+4002) — never bridging bare RTX 3002 & 4002!
    assert_eq!(tracks.len(), 3, "got tracks: {tracks:?}");
    let v_tracks: Vec<&UnifiedPlanRemoteTrack> =
        tracks.iter().filter(|t| t.media == "video").collect();
    assert_eq!(v_tracks.len(), 2);
    let cam = v_tracks.iter().find(|t| !t.is_screenshare()).expect("cam");
    let ss = v_tracks
        .iter()
        .find(|t| t.is_screenshare())
        .expect("desktop");
    assert_eq!(cam.ssrcs.len(), 2);
    assert_eq!(ss.ssrcs.len(), 2);
    assert_eq!(owner_map.get(&cam.mid).map(String::as_str), Some("alice"));
    assert_eq!(owner_map.get(&ss.mid).map(String::as_str), Some("alice"));
}

#[tokio::test]
async fn jitsi_new_poll_muc_echo_preserves_cast_votes() {
    let pending_new_poll: Arc<std::sync::Mutex<Option<String>>> =
        Arc::new(std::sync::Mutex::new(None));
    let pending_bg = Arc::clone(&pending_new_poll);

    let server = MockJitsiServer::start(move |s| {
        if s.starts_with("<presence") {
            MockJitsiAction::Reply(vec![
                "<presence from='r152@conference.meet.jitsi/local' xmlns='jabber:client'><x xmlns='http://jabber.org/protocol/muc#user'><item affiliation='owner' role='moderator'/><status code='110'/></x></presence>".into(),
            ])
        } else if s.contains("new-poll") {
            // Hold the MUC echo until after the client votes (simulating network RTT)
            let echo = s.replace(
                "to='r152@conference.meet.jitsi'",
                "from='r152@conference.meet.jitsi/local'",
            );
            if let Ok(mut g) = pending_bg.lock() {
                *g = Some(echo);
            }
            MockJitsiAction::Ignore
        } else if s.contains("answer-poll") {
            // Deliver the delayed MUC echo of `new-poll` AFTER the vote!
            let echo = pending_bg.lock().ok().and_then(|mut g| g.take());
            match echo {
                Some(e) => MockJitsiAction::Reply(vec![e]),
                None => MockJitsiAction::Ignore,
            }
        } else {
            MockJitsiAction::Ignore
        }
    })
    .await;

    let client = JitsiClient::new().unwrap();
    client
        .join(&server.url("r152"), "Host")
        .await
        .expect("join mock jitsi");
    tokio::time::sleep(Duration::from_millis(120)).await;

    let poll = client
        .create_poll("Lunch?", &["Pizza".into(), "Sushi".into()])
        .await
        .expect("create_poll");
    client.vote_poll(&poll.id, &[0]).await.expect("vote_poll");
    tokio::time::sleep(Duration::from_millis(180)).await;

    let active = client.active_poll().await.expect("active poll");
    assert_eq!(
        active.options[0].votes, 1,
        "R15.2: Jitsi MUC echo of new-poll must not wipe cast votes (poll={active:?})"
    );

    let _ = client.leave().await;
}

#[tokio::test]
async fn jitsi_pre_muc_drop_emits_failed_and_clean_leave_does_not_emit_failed() {
    // Part A: WS drops immediately upon `<open/>` BEFORE MUC join -> must emit JitsiState::Failed (not Left)
    let server_a = MockJitsiServer::start_drop_on_open().await;
    let client_a = JitsiClient::new().unwrap();
    let mut rx_a = client_a.subscribe();
    client_a
        .join(&server_a.url("r173a"), "Tester")
        .await
        .expect("join mock jitsi A");
    let mut saw_failed_a = false;
    let mut saw_left_a = false;
    let deadline_a = tokio::time::Instant::now() + Duration::from_millis(800);
    while tokio::time::Instant::now() < deadline_a {
        if let Ok(Ok(conflux_jitsi::JitsiEvent::StateChanged(st))) =
            tokio::time::timeout(Duration::from_millis(80), rx_a.recv()).await
        {
            match st {
                conflux_jitsi::JitsiState::Failed(_) => saw_failed_a = true,
                conflux_jitsi::JitsiState::Left => saw_left_a = true,
                _ => {}
            }
        }
    }
    drop(server_a);
    assert!(
        saw_failed_a && !saw_left_a,
        "R17.3a: Jitsi pre-MUC WS disconnect must emit Failed (not silent Left); failed={saw_failed_a}, left={saw_left_a}"
    );

    // Part B: Compliant XMPP server closes WS immediately on `<close/>` during clean leave() -> must NOT emit Failed
    let server_b = MockJitsiServer::start(|s| {
        if s.starts_with("<presence") && !s.contains("unavailable") {
            let to_attr = s
                .find("to='")
                .and_then(|i| s[i + 4..].split('\'').next())
                .unwrap_or("r173b@conference.meet.jitsi/local");
            MockJitsiAction::Reply(vec![format!(
                "<presence from='{to_attr}' xmlns='jabber:client'><x xmlns='http://jabber.org/protocol/muc#user'><item affiliation='member' role='participant'/><status code='110'/></x></presence>"
            )])
        } else if s.starts_with("<close") {
            MockJitsiAction::Close
        } else {
            MockJitsiAction::Ignore
        }
    })
    .await;

    let client_b = JitsiClient::new().unwrap();
    let mut rx_b = client_b.subscribe();
    client_b
        .join(&server_b.url("r173b"), "Tester")
        .await
        .expect("join mock jitsi B");
    let deadline_c = tokio::time::Instant::now() + Duration::from_millis(800);
    let mut connected_b = false;
    while tokio::time::Instant::now() < deadline_c && !connected_b {
        if let Ok(Ok(conflux_jitsi::JitsiEvent::StateChanged(
            conflux_jitsi::JitsiState::Connected,
        ))) = tokio::time::timeout(Duration::from_millis(80), rx_b.recv()).await
        {
            connected_b = true;
        }
    }
    assert!(connected_b, "expected mock Jitsi B to reach Connected");

    client_b.leave().await.expect("clean leave");
    let mut saw_spurious_failed = false;
    let deadline_b = tokio::time::Instant::now() + Duration::from_millis(300);
    while tokio::time::Instant::now() < deadline_b {
        if let Ok(Ok(conflux_jitsi::JitsiEvent::StateChanged(conflux_jitsi::JitsiState::Failed(
            _,
        )))) = tokio::time::timeout(Duration::from_millis(50), rx_b.recv()).await
        {
            saw_spurious_failed = true;
        }
    }
    assert!(
        !saw_spurious_failed,
        "R17.3b: clean JitsiClient::leave() must NOT emit spurious JitsiState::Failed when server closes WS promptly on <close/>"
    );
}

#[tokio::test]
async fn jitsi_breakout_custom_names_blank_fallbacks_and_protocol_option_capabilities() {
    let caps = jitsi_capabilities(true);
    assert!(caps.breakout_rooms && caps.breakout_control);
    assert!(
        !caps.breakout_duration && !caps.breakout_free_join && !caps.breakout_broadcast,
        "Jitsi Prosody breakout rooms must not advertise unsupported BBB timer/free-join/broadcast options"
    );

    let captured_adds: Arc<std::sync::Mutex<Vec<String>>> = Arc::new(std::sync::Mutex::new(vec![]));
    let adds_bg = Arc::clone(&captured_adds);
    let server = MockJitsiServer::start(move |s| {
        if s.starts_with("<presence") && !s.contains("unavailable") {
            let to_attr = s
                .find("to='")
                .and_then(|i| s[i + 4..].split('\'').next())
                .unwrap_or("brroom@conference.meet.jitsi/local");
            MockJitsiAction::Reply(vec![format!(
                "<presence from='{to_attr}' xmlns='jabber:client'><x xmlns='http://jabber.org/protocol/muc#user'><item affiliation='owner' role='moderator'/><status code='110'/></x></presence>"
            )])
        } else if s.contains("features/breakout-rooms/add") {
            if let Some(subj) = s
                .find("subject='")
                .and_then(|i| s[i + 9..].split('\'').next())
            {
                adds_bg.lock().unwrap().push(subj.to_string());
            }
            MockJitsiAction::Ignore
        } else {
            MockJitsiAction::Ignore
        }
    })
    .await;

    let mut backend = JitsiBackend::new().expect("jitsi backend");
    backend
        .join(&server.url("brroom"), "Moderator")
        .await
        .expect("join mock jitsi");
    let ctrl = backend.breakouts().expect("breakouts controller");
    ctrl.create_rooms(CreateBreakoutRoomsRequest {
        room_count: 3,
        duration_minutes: 0,
        free_join: true,
        record: false,
        room_names: vec![" 🚀 Design ".into(), "   ".into(), "👩‍💻 Backend".into()],
        assignments: vec![],
    })
    .await
    .expect("create jitsi breakout rooms");

    let deadline = tokio::time::Instant::now() + Duration::from_secs(2);
    while tokio::time::Instant::now() < deadline && captured_adds.lock().unwrap().len() < 3 {
        tokio::time::sleep(Duration::from_millis(25)).await;
    }
    let subjects = captured_adds.lock().unwrap().clone();
    assert_eq!(subjects, vec!["🚀 Design", "Breakout Room 2", "👩‍💻 Backend"]);
    assert!(
        ctrl.extend_rooms(5).await.is_err(),
        "Jitsi extend_rooms must fail cleanly with UnsupportedCapability"
    );
    let _ = backend.leave().await;
}
