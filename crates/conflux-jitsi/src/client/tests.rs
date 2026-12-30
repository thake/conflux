use super::*;

#[test]
fn snaps_jvb_heights_and_builds_receiver_video_constraints() {
    assert_eq!(snap_jvb_height(720, false), 0);
    assert_eq!(snap_jvb_height(0, true), 0);
    assert_eq!(snap_jvb_height(160, true), 180);
    assert_eq!(snap_jvb_height(360, true), 360);
    assert_eq!(snap_jvb_height(720, true), 720);
    assert_eq!(snap_jvb_height(1080, true), 1080);

    let msg = build_colibri_receiver_constraints(
        &[
            ("alice".to_string(), 720, true, 1),
            ("bob".to_string(), 180, true, 0),
            ("carol".to_string(), 720, false, 0),
        ],
        360,
        12,
    );
    assert_eq!(msg["colibriClass"], "ReceiverVideoConstraints");
    assert_eq!(msg["lastN"], 2);
    assert_eq!(msg["constraints"]["alice-v0"]["maxHeight"], 720);
    assert_eq!(msg["constraints"]["bob-v0"]["maxHeight"], 180);
    assert_eq!(msg["constraints"]["carol-v0"]["maxHeight"], 0);
    assert_eq!(msg["onStageSources"], serde_json::json!(["alice-v0"]));
    assert_eq!(msg["selectedSources"], serde_json::json!(["alice-v0"]));

    // Qualified `-v1` screenshare source names must pass through verbatim alongside `-v0` camera!
    let ss_msg = build_colibri_receiver_constraints(
        &[
            ("alice-v0".to_string(), 180, false, 0),
            ("alice-v1".to_string(), 1080, true, 1),
        ],
        720,
        12,
    );
    assert_eq!(ss_msg["lastN"], 1);
    assert_eq!(ss_msg["constraints"]["alice-v0"]["maxHeight"], 0);
    assert_eq!(ss_msg["constraints"]["alice-v1"]["maxHeight"], 1080);
    assert_eq!(ss_msg["onStageSources"], serde_json::json!(["alice-v1"]));
    assert_eq!(ss_msg["selectedSources"], serde_json::json!(["alice-v1"]));
}

#[test]
fn parses_colibri_sender_video_constraints() {
    let json =
        r#"{"colibriClass":"SenderVideoConstraints","videoConstraints":{"idealHeight":360}}"#;
    assert_eq!(parse_colibri_sender_constraints(json), Some(360));
    let zero = r#"{"colibriClass":"SenderVideoConstraints","videoConstraints":{"idealHeight":0}}"#;
    assert_eq!(parse_colibri_sender_constraints(zero), Some(0));
    let other = r#"{"colibriClass":"DominantSpeakerEndpointChangeEvent","dominantSpeakerEndpoint":"alice"}"#;
    assert_eq!(parse_colibri_sender_constraints(other), None);
    assert_eq!(parse_colibri_dominant_speaker(other), Some("alice".into()));
    assert_eq!(parse_colibri_dominant_speaker(json), None);
}

#[tokio::test]
async fn dropping_colibri_ws_sender_shuts_down_task_and_closes_socket() {
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let port = listener.local_addr().unwrap().port();
    let (closed_tx, closed_rx) = tokio::sync::oneshot::channel::<()>();
    tokio::spawn(async move {
        let Ok((stream, _)) = listener.accept().await else {
            return;
        };
        let Ok(mut ws) = tokio_tungstenite::accept_hdr_async(
            stream,
            |_req: &tokio_tungstenite::tungstenite::handshake::server::Request,
             mut resp: tokio_tungstenite::tungstenite::handshake::server::Response| {
                resp.headers_mut()
                    .insert("Sec-WebSocket-Protocol", "xmpp".parse().unwrap());
                Ok(resp)
            },
        )
        .await
        else {
            return;
        };
        while let Some(msg) = ws.next().await {
            if matches!(msg, Ok(Message::Close(_)) | Err(_)) {
                break;
            }
        }
        let _ = closed_tx.send(());
    });

    let client = JitsiClient::new().unwrap();
    let (ws_tx, handle) =
        client.spawn_colibri_ws(format!("ws://127.0.0.1:{port}/colibri-ws?pwd=secret"));
    tokio::time::sleep(std::time::Duration::from_millis(80)).await;
    // Drop sender WITHOUT aborting handle -> task must exit and close WS promptly!
    drop(ws_tx);
    tokio::time::timeout(std::time::Duration::from_millis(500), handle)
        .await
        .expect("spawn_colibri_ws leaked after ws_tx drop")
        .unwrap();
    tokio::time::timeout(std::time::Duration::from_millis(500), closed_rx)
        .await
        .expect("mock Colibri WS server did not observe clean close")
        .unwrap();
}

#[test]
fn parses_jitsi_muc_polls_and_breakout_rooms() {
    let new_poll = serde_json::json!({
        "type": "new-poll",
        "pollId": "p-1",
        "question": "Ready?",
        "answers": [{"name": "Yes"}, {"name": "No"}]
    });
    let mut poll = parse_jitsi_new_poll(&new_poll).expect("parse new-poll");
    assert_eq!(poll.options.len(), 2);
    let ans = serde_json::json!({
        "type": "answer-poll",
        "id": "p-1",
        "answers": [true, false]
    });
    let updated = apply_jitsi_poll_answer(Some(&mut poll), "alice", &ans).expect("apply answer");
    assert_eq!(updated.options[0].votes, 1);
    assert_eq!(updated.options[1].votes, 0);

    let br = serde_json::json!({
        "type": "breakout_rooms",
        "event": "features/breakout-rooms/update",
        "rooms": {
            "r1": {
                "id": "r1",
                "jid": "r1@breakout.meet.jitsi",
                "name": "Room Alpha",
                "isMainRoom": false,
                "participants": {
                    "u1": { "displayName": "Alice" }
                }
            }
        }
    });
    let rooms = parse_jitsi_breakout_rooms(&br).expect("parse breakout rooms");
    assert_eq!(rooms.len(), 1);
    assert_eq!(rooms[0].name, "Room Alpha");
    assert_eq!(rooms[0].jid, "r1@breakout.meet.jitsi");
    assert_eq!(rooms[0].participants.len(), 1);
}

#[test]
fn jitsi_presence_and_disco_align_with_jitsi_meet_without_conflux_identifiers() {
    let pres = build_muc_presence_with_password(
        "room@muc.meet.jitsi",
        "ad36654a",
        "Devon Clarke",
        true,
        true,
        None,
        None,
    );
    assert!(
        !pres.to_lowercase().contains("conflux") && !pres.contains("github.com/thake"),
        "MUC presence must never leak 'conflux' or repo URL (got: {pres})"
    );
    assert!(
        pres.contains("node='https://jitsi.org/jitsi-meet'"),
        "MUC presence caps must advertise official Jitsi Meet caps node (got: {pres})"
    );
    assert!(
        pres.contains("<stats-id>") && pres.contains("</stats-id>"),
        "MUC presence must include <stats-id> so Jicofo/JVB do not log stats-id=null (got: {pres})"
    );
}

#[test]
fn jitsi_disco_info_matches_jicofo_recognized_uris_and_json_sources() {
    let reply = build_disco_info_reply(
        "d-1",
        "room@muc.meet.jitsi/focus",
        Some("https://jitsi.org/jitsi-meet#v1"),
    );
    assert!(
        reply.contains("<feature var='https://jitsi.org/meet/e2ee'/>"),
        "Must advertise Jicofo's exact E2EE URI (got: {reply})"
    );
    assert!(
        reply.contains("<feature var='http://jitsi.org/visitors-1'/>"),
        "Must advertise Jicofo's exact visitors-1 URI (got: {reply})"
    );
    assert!(
        reply.contains("<feature var='http://jitsi.org/json-encoded-sources'/>"),
        "Must advertise json-encoded-sources so Jicofo preserves <content name='data'> SCTP in session-initiate (got: {reply})"
    );
    assert!(
        !reply.contains("http://jitsi.org/protocol/e2ee")
            && !reply.contains("http://jitsi.org/visitors/1"),
        "Must not advertise unrecognized Jicofo feature URIs (got: {reply})"
    );
}

#[tokio::test]
async fn lobby_unavailable_after_main_room_entry_preserves_admitted_participant_and_prunes_state() {
    use futures_util::{SinkExt, StreamExt};
    use tokio::net::TcpListener;
    use tokio_tungstenite::tungstenite::Message as WsMsg;

    let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let port = listener.local_addr().unwrap().port();

    let srv = tokio::spawn(async move {
        // 1st connection: HTTP GET /config.js
        if let Ok((mut http_sock, _)) = listener.accept().await {
            use tokio::io::{AsyncReadExt, AsyncWriteExt};
            let mut buf = [0u8; 2048];
            let _ = http_sock.read(&mut buf).await;
            let cfg = format!(
                "var config = {{ hosts: {{ domain: 'meet.jitsi', muc: 'conference.meet.jitsi' }}, websocket: 'ws://127.0.0.1:{port}/xmpp-websocket' }};"
            );
            let resp = format!(
                "HTTP/1.1 200 OK\r\nContent-Type: application/javascript\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{}",
                cfg.len(),
                cfg
            );
            let _ = http_sock.write_all(resp.as_bytes()).await;
        }
        // 2nd connection: WebSocket /xmpp-websocket
        let Ok((stream, _)) = listener.accept().await else {
            return;
        };
        let Ok(mut ws) = tokio_tungstenite::accept_hdr_async(
            stream,
            |_req: &tokio_tungstenite::tungstenite::handshake::server::Request,
             mut resp: tokio_tungstenite::tungstenite::handshake::server::Response| {
                resp.headers_mut()
                    .insert("Sec-WebSocket-Protocol", "xmpp".parse().unwrap());
                Ok(resp)
            },
        )
        .await
        else {
            return;
        };
        let mut local_nick = String::new();
        let mut authed = false;
        while let Some(Ok(WsMsg::Text(txt))) = ws.next().await {
            if txt.contains("<open ") {
                let _ = ws
                    .send(WsMsg::Text(
                        "<open xmlns='urn:ietf:params:xml:ns:xmpp-framing' from='meet.jitsi' id='s1' version='1.0'/>".into(),
                    ))
                    .await;
                let features = if !authed {
                    "<stream:features xmlns:stream='http://etherx.jabber.org/streams'><mechanisms xmlns='urn:ietf:params:xml:ns:xmpp-sasl'><mechanism>ANONYMOUS</mechanism></mechanisms></stream:features>"
                } else {
                    "<stream:features xmlns:stream='http://etherx.jabber.org/streams'><bind xmlns='urn:ietf:params:xml:ns:xmpp-bind'/></stream:features>"
                };
                let _ = ws.send(WsMsg::Text(features.into())).await;
            } else if txt.contains("<auth ") {
                authed = true;
                let _ = ws
                    .send(WsMsg::Text(
                        "<success xmlns='urn:ietf:params:xml:ns:xmpp-sasl'/>".into(),
                    ))
                    .await;
            } else if txt.contains("<bind ") {
                let id = txt
                    .split("id='")
                    .nth(1)
                    .and_then(|s| s.split('\'').next())
                    .unwrap_or("b1");
                let _ = ws
                    .send(WsMsg::Text(format!(
                        "<iq id='{id}' type='result' xmlns='jabber:client'><bind xmlns='urn:ietf:params:xml:ns:xmpp-bind'><jid>mod@meet.jitsi/r1</jid></bind></iq>"
                    ).into()))
                    .await;
            } else if txt.contains("id='conf-1'") {
                let _ = ws
                    .send(WsMsg::Text(
                        "<iq id='conf-1' type='result' xmlns='jabber:client'><conference xmlns='http://jitsi.org/protocol/focus' ready='true'/></iq>".into(),
                    ))
                    .await;
            } else if txt.contains("<presence ") && txt.contains("room@conference.meet.jitsi/") {
                if let Some(n) = txt
                    .split("room@conference.meet.jitsi/")
                    .nth(1)
                    .and_then(|s| s.split('\'').next())
                {
                    local_nick = n.to_string();
                }
                let _ = ws
                    .send(WsMsg::Text(format!(
                        "<presence from='room@conference.meet.jitsi/{local_nick}' xmlns='jabber:client'><x xmlns='http://jabber.org/protocol/muc#user'><item role='moderator' affiliation='owner'/><status code='110'/></x></presence>"
                    ).into()))
                    .await;
            } else if txt.contains("muc#roomconfig_membersonly") && txt.contains("<value>1</value>")
            {
                // 1. Guest1 enters lobby
                let _ = ws
                    .send(WsMsg::Text(
                        "<presence from='room@lobby.meet.jitsi/guest1' xmlns='jabber:client'><nick xmlns='http://jabber.org/protocol/nick'>Guest One</nick><x xmlns='http://jabber.org/protocol/muc#user'><item jid='g1@meet.jitsi/res1' role='participant'/></x></presence>".into(),
                    ))
                    .await;
                // 2. Guest2 also enters lobby (will stay waiting when lobby is disabled)
                let _ = ws
                    .send(WsMsg::Text(
                        "<presence from='room@lobby.meet.jitsi/guest2' xmlns='jabber:client'><nick xmlns='http://jabber.org/protocol/nick'>Guest Two</nick><x xmlns='http://jabber.org/protocol/muc#user'><item jid='g2@meet.jitsi/res2' role='participant'/></x></presence>".into(),
                    ))
                    .await;
                // 3. Guest1 is admitted -> joins main room FIRST, then leaves lobby!
                let _ = ws
                    .send(WsMsg::Text(
                        "<presence from='room@conference.meet.jitsi/guest1' xmlns='jabber:client'><nick xmlns='http://jabber.org/protocol/nick'>Guest One</nick><x xmlns='http://jabber.org/protocol/muc#user'><item role='participant'/></x></presence>".into(),
                    ))
                    .await;
                let _ = ws
                    .send(WsMsg::Text(
                        "<presence from='room@lobby.meet.jitsi/guest1' type='unavailable' xmlns='jabber:client'/>".into(),
                    ))
                    .await;
            } else if txt.contains("<close ") {
                break;
            }
        }
    });

    let client = JitsiClient::new().unwrap();
    let mut rx = client.subscribe();
    client
        .join(&format!("http://127.0.0.1:{port}/room"), "Moderator")
        .await
        .expect("join mock jitsi");

    // Wait for Connected
    let deadline = tokio::time::Instant::now() + std::time::Duration::from_secs(3);
    while tokio::time::Instant::now() < deadline {
        if let Ok(Ok(JitsiEvent::StateChanged(JitsiState::Connected))) =
            tokio::time::timeout(std::time::Duration::from_millis(100), rx.recv()).await
        {
            break;
        }
    }

    client.set_lobby_enabled(true).await.unwrap();
    tokio::time::sleep(std::time::Duration::from_millis(200)).await;

    // Drain events and check that guest1 was NOT falsely emitted as ParticipantLeft
    let mut guest1_left = false;
    while let Ok(ev) = rx.try_recv() {
        if matches!(ev, JitsiEvent::ParticipantLeft { ref nick } if nick == "guest1") {
            guest1_left = true;
        }
    }
    let parts = client.participants().await;
    assert!(
        !guest1_left,
        "lobby unavailable after main-room entry must NOT emit ParticipantLeft for admitted guest1"
    );
    assert!(
        parts.iter().any(|p| p.nick == "guest1" && !p.in_lobby),
        "admitted guest1 must remain in main-room participants, got: {parts:?}"
    );

    // Disabling lobby must prune lingering lobby_real_jids and in_lobby guests (guest2)
    client.set_lobby_enabled(false).await.unwrap();
    let s = client.shared.read().await;
    assert!(
        s.lobby_real_jids.is_empty(),
        "set_lobby_enabled(false) must clear lobby_real_jids, got: {:?}",
        s.lobby_real_jids
    );
    assert!(
        !s.participants.values().any(|p| p.in_lobby),
        "set_lobby_enabled(false) must clear lingering in_lobby participants, got: {:?}",
        s.participants
    );
    drop(s);

    let _ = client.leave().await;
    srv.abort();
}

#[tokio::test]
async fn presence_updates_before_muc_join_are_deferred_until_conf_result() {
    use futures_util::{SinkExt, StreamExt};
    use std::sync::Arc;
    use tokio::net::TcpListener;
    use tokio::sync::{Mutex, Notify};
    use tokio_tungstenite::tungstenite::Message as WsMsg;

    let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let port = listener.local_addr().unwrap().port();
    let allow_conf_reply = Arc::new(Notify::new());
    let allow_conf_bg = Arc::clone(&allow_conf_reply);
    let saw_premature_presence = Arc::new(std::sync::atomic::AtomicBool::new(false));
    let saw_premature_bg = Arc::clone(&saw_premature_presence);
    let initial_presence_xml: Arc<Mutex<Option<String>>> = Arc::new(Mutex::new(None));
    let initial_presence_bg = Arc::clone(&initial_presence_xml);
    let conf_received = Arc::new(Notify::new());
    let conf_received_bg = Arc::clone(&conf_received);

    let srv = tokio::spawn(async move {
        if let Ok((mut http_sock, _)) = listener.accept().await {
            use tokio::io::{AsyncReadExt, AsyncWriteExt};
            let mut buf = [0u8; 2048];
            let _ = http_sock.read(&mut buf).await;
            let cfg = format!(
                "var config = {{ hosts: {{ domain: 'meet.jitsi', muc: 'conference.meet.jitsi' }}, websocket: 'ws://127.0.0.1:{port}/xmpp-websocket' }};"
            );
            let resp = format!(
                "HTTP/1.1 200 OK\r\nContent-Type: application/javascript\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{}",
                cfg.len(),
                cfg
            );
            let _ = http_sock.write_all(resp.as_bytes()).await;
        }
        let Ok((stream, _)) = listener.accept().await else {
            return;
        };
        let Ok(mut ws) = tokio_tungstenite::accept_hdr_async(
            stream,
            |_req: &tokio_tungstenite::tungstenite::handshake::server::Request,
             mut resp: tokio_tungstenite::tungstenite::handshake::server::Response| {
                resp.headers_mut()
                    .insert("Sec-WebSocket-Protocol", "xmpp".parse().unwrap());
                Ok(resp)
            },
        )
        .await
        else {
            return;
        };
        let mut authed = false;
        let mut conf_replied = false;
        while let Some(Ok(WsMsg::Text(txt))) = ws.next().await {
            if txt.contains("<presence ") && !conf_replied {
                saw_premature_bg.store(true, std::sync::atomic::Ordering::SeqCst);
            } else if txt.contains("<presence ") && conf_replied {
                *initial_presence_bg.lock().await = Some(txt.to_string());
                let _ = ws
                    .send(WsMsg::Text(
                        "<presence from='room@conference.meet.jitsi/peer1' xmlns='jabber:client'><x xmlns='http://jabber.org/protocol/muc#user'><item role='moderator'/><status code='110'/></x></presence>".into(),
                    ))
                    .await;
            } else if txt.contains("<open ") {
                let _ = ws
                    .send(WsMsg::Text(
                        "<open xmlns='urn:ietf:params:xml:ns:xmpp-framing' from='meet.jitsi' id='s1' version='1.0'/>".into(),
                    ))
                    .await;
                let features = if !authed {
                    "<stream:features xmlns:stream='http://etherx.jabber.org/streams'><mechanisms xmlns='urn:ietf:params:xml:ns:xmpp-sasl'><mechanism>ANONYMOUS</mechanism></mechanisms></stream:features>"
                } else {
                    "<stream:features xmlns:stream='http://etherx.jabber.org/streams'><bind xmlns='urn:ietf:params:xml:ns:xmpp-bind'/></stream:features>"
                };
                let _ = ws.send(WsMsg::Text(features.into())).await;
            } else if txt.contains("<auth ") {
                authed = true;
                let _ = ws
                    .send(WsMsg::Text(
                        "<success xmlns='urn:ietf:params:xml:ns:xmpp-sasl'/>".into(),
                    ))
                    .await;
            } else if txt.contains("<bind ") {
                let _ = ws
                    .send(WsMsg::Text(
                        "<iq id='bind-1' type='result' xmlns='jabber:client'><bind xmlns='urn:ietf:params:xml:ns:xmpp-bind'><jid>peer1@meet.jitsi/r1</jid></bind></iq>".into(),
                    ))
                    .await;
            } else if txt.contains("id='conf-1'") {
                conf_received_bg.notify_one();
                allow_conf_bg.notified().await;
                conf_replied = true;
                let _ = ws
                    .send(WsMsg::Text(
                        "<iq id='conf-1' type='result' xmlns='jabber:client'><conference xmlns='http://jitsi.org/protocol/focus' ready='true'/></iq>".into(),
                    ))
                    .await;
            } else if txt.contains("<close ") {
                break;
            }
        }
    });

    let client = JitsiClient::new().unwrap();
    // Disconnected client must still return Err(NotConnected) (R2.16 UI revert invariant).
    assert!(
        matches!(
            client.set_raise_hand(true).await,
            Err(JitsiError::NotConnected)
        ),
        "disconnected JitsiClient::set_raise_hand must return NotConnected"
    );
    client.shared.write().await.hand_raised_ts = None;
    let mut rx = client.subscribe();
    client
        .join(&format!("http://127.0.0.1:{port}/room"), "Early Unmuter")
        .await
        .expect("join mock jitsi");

    // Wait until `conf-1` reached the mock server (so XMPP handshake is paused before MUC join),
    // then unmute audio & video — must NOT send premature `<presence>` before `conf-1` result.
    tokio::time::timeout(std::time::Duration::from_secs(3), conf_received.notified())
        .await
        .expect("conf-1 IQ was not sent");
    client.set_audio_muted(false).await.unwrap();
    client.set_video_muted(false).await.unwrap();
    tokio::time::sleep(std::time::Duration::from_millis(50)).await;
    assert!(
        !saw_premature_presence.load(std::sync::atomic::Ordering::SeqCst),
        "Must never send raw <presence> over XMPP before conf-1 confirms MUC join"
    );

    allow_conf_reply.notify_one();
    let deadline = tokio::time::Instant::now() + std::time::Duration::from_secs(3);
    while tokio::time::Instant::now() < deadline {
        if let Ok(Ok(JitsiEvent::StateChanged(JitsiState::Connected))) =
            tokio::time::timeout(std::time::Duration::from_millis(100), rx.recv()).await
        {
            break;
        }
    }

    let pres = initial_presence_xml
        .lock()
        .await
        .clone()
        .expect("initial MUC presence must be sent after conf-1 result");
    assert!(
        pres.contains("<audiomuted>false</audiomuted>")
            && pres.contains("<videomuted>false</videomuted>"),
        "Initial MUC presence must carry deferred pre-join mute state (got: {pres})"
    );

    let _ = client.leave().await;
    srv.abort();
}

#[tokio::test]
async fn jitsi_breakout_move_resolves_real_occupant_jid_and_handles_inbound_move_request() {
    use futures_util::{SinkExt, StreamExt};
    use std::sync::Arc;
    use tokio::net::TcpListener;
    use tokio::sync::Mutex;
    use tokio_tungstenite::tungstenite::Message as WsMsg;

    let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let port = listener.local_addr().unwrap().port();
    let sent_move_stanza: Arc<Mutex<Option<String>>> = Arc::new(Mutex::new(None));
    let sent_move_bg = Arc::clone(&sent_move_stanza);

    let srv = tokio::spawn(async move {
        if let Ok((mut http_sock, _)) = listener.accept().await {
            use tokio::io::{AsyncReadExt, AsyncWriteExt};
            let mut buf = [0u8; 2048];
            let _ = http_sock.read(&mut buf).await;
            let cfg = format!(
                "var config = {{ hosts: {{ domain: 'meet.jitsi', muc: 'conference.meet.jitsi' }}, websocket: 'ws://127.0.0.1:{port}/xmpp-websocket' }};"
            );
            let resp = format!(
                "HTTP/1.1 200 OK\r\nContent-Type: application/javascript\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{}",
                cfg.len(),
                cfg
            );
            let _ = http_sock.write_all(resp.as_bytes()).await;
        }
        let Ok((stream, _)) = listener.accept().await else {
            return;
        };
        let Ok(mut ws) = tokio_tungstenite::accept_hdr_async(
            stream,
            |_req: &tokio_tungstenite::tungstenite::handshake::server::Request,
             mut resp: tokio_tungstenite::tungstenite::handshake::server::Response| {
                resp.headers_mut()
                    .insert("Sec-WebSocket-Protocol", "xmpp".parse().unwrap());
                Ok(resp)
            },
        )
        .await
        else {
            return;
        };
        let mut authed = false;
        while let Some(Ok(WsMsg::Text(txt))) = ws.next().await {
            if txt.contains("<open ") {
                let _ = ws
                    .send(WsMsg::Text(
                        "<open xmlns='urn:ietf:params:xml:ns:xmpp-framing' from='meet.jitsi' id='s1' version='1.0'/>".into(),
                    ))
                    .await;
                let features = if !authed {
                    "<stream:features xmlns:stream='http://etherx.jabber.org/streams'><mechanisms xmlns='urn:ietf:params:xml:ns:xmpp-sasl'><mechanism>ANONYMOUS</mechanism></mechanisms></stream:features>"
                } else {
                    "<stream:features xmlns:stream='http://etherx.jabber.org/streams'><bind xmlns='urn:ietf:params:xml:ns:xmpp-bind'/></stream:features>"
                };
                let _ = ws.send(WsMsg::Text(features.into())).await;
            } else if txt.contains("<auth ") {
                authed = true;
                let _ = ws
                    .send(WsMsg::Text(
                        "<success xmlns='urn:ietf:params:xml:ns:xmpp-sasl'/>".into(),
                    ))
                    .await;
            } else if txt.contains("<bind ") {
                let _ = ws
                    .send(WsMsg::Text(
                        "<iq id='bind-1' type='result' xmlns='jabber:client'><bind xmlns='urn:ietf:params:xml:ns:xmpp-bind'><jid>aaaa1111-0000-0000-0000-000000000000@meet.jitsi/r1</jid></bind></iq>".into(),
                    ))
                    .await;
            } else if txt.contains("id='conf-1'") {
                let _ = ws
                    .send(WsMsg::Text(
                        "<iq id='conf-1' type='result' xmlns='jabber:client'><conference xmlns='http://jitsi.org/protocol/focus' ready='true'/></iq>".into(),
                    ))
                    .await;
            } else if txt.contains("<presence ") {
                let _ = ws
                    .send(WsMsg::Text(
                        "<presence from='room@conference.meet.jitsi/aaaa1111' xmlns='jabber:client'><x xmlns='http://jabber.org/protocol/muc#user'><item role='moderator' affiliation='owner'/><status code='110'/></x></presence>".into(),
                    ))
                    .await;
                // Push Prosody `features/breakout-rooms/update` with real full occupant JID for `bbbb2222`
                let update_json = serde_json::json!({
                    "type": "breakout_rooms",
                    "event": "features/breakout-rooms/update",
                    "rooms": {
                        "room": {
                            "id": "room",
                            "jid": "room@conference.meet.jitsi",
                            "name": "Main",
                            "isMainRoom": true,
                            "participants": {
                                "room@conference.meet.jitsi/bbbb2222": {
                                    "jid": "bbbb2222-real@meet.jitsi/res9",
                                    "role": "participant",
                                    "displayName": "Bob"
                                }
                            }
                        },
                        "br-uuid-1": {
                            "id": "br-uuid-1",
                            "jid": "br-uuid-1@breakout.meet.jitsi",
                            "name": "Room 1",
                            "isMainRoom": false,
                            "participants": {}
                        }
                    }
                });
                let _ = ws
                    .send(WsMsg::Text(format!(
                        "<message from='breakout.meet.jitsi' xmlns='jabber:client'><json-message xmlns='http://jitsi.org/jitmeet'>{}</json-message></message>",
                        xml_esc(&update_json.to_string())
                    ).into()))
                    .await;
            } else if txt.contains("features/breakout-rooms/move-to-room") {
                *sent_move_bg.lock().await = Some(txt.to_string());
                // Echo a move-to-room directive back to prove attendee-side handling too
                let move_json = serde_json::json!({
                    "type": "breakout_rooms",
                    "event": "features/breakout-rooms/move-to-room",
                    "roomJid": "br-uuid-1@breakout.meet.jitsi"
                });
                let _ = ws
                    .send(WsMsg::Text(format!(
                        "<message from='breakout.meet.jitsi' xmlns='jabber:client'><json-message xmlns='http://jitsi.org/jitmeet'>{}</json-message></message>",
                        xml_esc(&move_json.to_string())
                    ).into()))
                    .await;
            } else if txt.contains("<close ") {
                break;
            }
        }
    });

    let client = JitsiClient::new().unwrap();
    let mut rx = client.subscribe();
    client
        .join(&format!("http://127.0.0.1:{port}/room"), "Mod")
        .await
        .expect("join mock jitsi");

    // Wait for BreakoutRoomsUpdated
    let dl = tokio::time::Instant::now() + std::time::Duration::from_secs(3);
    while tokio::time::Instant::now() < dl {
        if let Ok(Ok(JitsiEvent::BreakoutRoomsUpdated(rooms))) =
            tokio::time::timeout(std::time::Duration::from_millis(100), rx.recv()).await
            && rooms.iter().any(|r| r.id == "br-uuid-1")
        {
            break;
        }
    }

    // Move by short MUC nick `bbbb2222` -> must resolve to real full JID `bbbb2222-real@meet.jitsi/res9`
    client
        .move_participant_to_breakout_room("bbbb2222", "br-uuid-1")
        .await
        .expect("send move-to-room");

    let mut got_move_ev = None;
    let dl2 = tokio::time::Instant::now() + std::time::Duration::from_secs(3);
    while tokio::time::Instant::now() < dl2 {
        if let Ok(Ok(JitsiEvent::BreakoutMoveRequested {
            room_id,
            room_name,
            join_url,
        })) = tokio::time::timeout(std::time::Duration::from_millis(100), rx.recv()).await
        {
            got_move_ev = Some((room_id, room_name, join_url));
            break;
        }
    }

    let stanza = sent_move_stanza
        .lock()
        .await
        .clone()
        .expect("move-to-room stanza must be sent");
    assert!(
        stanza.contains("to='breakout.meet.jitsi'")
            && stanza.contains("type='features/breakout-rooms/move-to-room'")
            && stanza.contains("participantJid='bbbb2222-real@meet.jitsi/res9'")
            && stanza.contains("roomJid='br-uuid-1@breakout.meet.jitsi'"),
        "Unexpected Jitsi move-to-room stanza: {stanza}"
    );
    let (rid, rname, jurl) = got_move_ev.expect("expected BreakoutMoveRequested event");
    assert_eq!(rid, "br-uuid-1");
    assert_eq!(rname, "Room 1");
    assert_eq!(
        jurl.as_deref(),
        Some(format!("http://127.0.0.1:{port}/br-uuid-1?muc=breakout.meet.jitsi").as_str())
    );

    let _ = client.leave().await;
    srv.abort();
}

#[tokio::test]
async fn jitsi_xmpp_ws_drop_after_join_auto_reconnects_and_prunes_ghost_roster() {
    use futures_util::{SinkExt, StreamExt};
    use tokio::net::TcpListener;
    use tokio_tungstenite::tungstenite::Message as WsMsg;

    let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let port = listener.local_addr().unwrap().port();
    let pre_bind_ping_seen = std::sync::Arc::new(std::sync::atomic::AtomicBool::new(false));
    let pre_bind_ping_bg = std::sync::Arc::clone(&pre_bind_ping_seen);

    let srv = tokio::spawn(async move {
        if let Ok((mut http_sock, _)) = listener.accept().await {
            use tokio::io::{AsyncReadExt, AsyncWriteExt};
            let mut buf = [0u8; 2048];
            let _ = http_sock.read(&mut buf).await;
            let cfg = format!(
                "var config = {{ hosts: {{ domain: 'meet.jitsi', muc: 'conference.meet.jitsi' }}, websocket: 'ws://127.0.0.1:{port}/xmpp-websocket' }};"
            );
            let resp = format!(
                "HTTP/1.1 200 OK\r\nContent-Type: application/javascript\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{}",
                cfg.len(),
                cfg
            );
            let _ = http_sock.write_all(resp.as_bytes()).await;
        }

        for session_idx in 0..2 {
            let Ok((stream, _)) = listener.accept().await else {
                return;
            };
            let Ok(mut ws) = tokio_tungstenite::accept_hdr_async(
                stream,
                |_req: &tokio_tungstenite::tungstenite::handshake::server::Request,
                 mut resp: tokio_tungstenite::tungstenite::handshake::server::Response| {
                    resp.headers_mut()
                        .insert("Sec-WebSocket-Protocol", "xmpp".parse().unwrap());
                    Ok(resp)
                },
            )
            .await
            else {
                return;
            };
            let mut authed = false;
            let mut bound = false;
            while let Some(Ok(WsMsg::Text(txt))) = ws.next().await {
                if txt.contains("urn:xmpp:ping") && !bound {
                    pre_bind_ping_bg.store(true, std::sync::atomic::Ordering::SeqCst);
                }
                if txt.contains("<open ") {
                    let _ = ws
                        .send(WsMsg::Text(
                            "<open xmlns='urn:ietf:params:xml:ns:xmpp-framing' from='meet.jitsi' id='s1' version='1.0'/>".into(),
                        ))
                        .await;
                    let features = if !authed {
                        "<stream:features xmlns:stream='http://etherx.jabber.org/streams'><mechanisms xmlns='urn:ietf:params:xml:ns:xmpp-sasl'><mechanism>ANONYMOUS</mechanism></mechanisms></stream:features>"
                    } else {
                        "<stream:features xmlns:stream='http://etherx.jabber.org/streams'><bind xmlns='urn:ietf:params:xml:ns:xmpp-bind'/></stream:features>"
                    };
                    let _ = ws.send(WsMsg::Text(features.into())).await;
                } else if txt.contains("<auth ") {
                    authed = true;
                    let _ = ws
                        .send(WsMsg::Text(
                            "<success xmlns='urn:ietf:params:xml:ns:xmpp-sasl'/>".into(),
                        ))
                        .await;
                } else if txt.contains("<bind ") {
                    bound = true;
                    let _ = ws
                        .send(WsMsg::Text(
                            "<iq id='bind-1' type='result' xmlns='jabber:client'><bind xmlns='urn:ietf:params:xml:ns:xmpp-bind'><jid>aaaa1111-0000-0000-0000-000000000000@meet.jitsi/r1</jid></bind></iq>".into(),
                        ))
                        .await;
                } else if txt.contains("id='conf-1'") {
                    let _ = ws
                        .send(WsMsg::Text(
                            "<iq id='conf-1' type='result' xmlns='jabber:client'><conference xmlns='http://jitsi.org/protocol/focus' ready='true'/></iq>".into(),
                        ))
                        .await;
                } else if txt.contains("<presence ") && txt.contains("conference.meet.jitsi") {
                    if session_idx == 0 {
                        let _ = ws
                            .send(WsMsg::Text(
                                "<presence from='room1@conference.meet.jitsi/ghost999' xmlns='jabber:client'><nick xmlns='http://jabber.org/protocol/nick'>Ghost</nick><x xmlns='http://jabber.org/protocol/muc#user'><item affiliation='none' role='participant'/></x></presence>".into(),
                            ))
                            .await;
                    }
                    let _ = ws
                        .send(WsMsg::Text(
                            "<presence from='room1@conference.meet.jitsi/aaaa1111' xmlns='jabber:client'><x xmlns='http://jabber.org/protocol/muc#user'><item affiliation='owner' role='moderator'/><status code='110'/></x></presence>".into(),
                        ))
                        .await;
                    if session_idx == 0 {
                        tokio::time::sleep(std::time::Duration::from_millis(40)).await;
                        let _ = ws.close(None).await;
                        break;
                    }
                }
            }
        }
    });

    let client = JitsiClient::new().unwrap();
    let mut rx = client.subscribe();
    let url = format!("http://127.0.0.1:{port}/room1");
    client.join(&url, "Tester").await.expect("join Jitsi");

    let mut connected_count = 0usize;
    let mut saw_reconnecting = false;
    let mut saw_ghost_pruned = false;
    let deadline = tokio::time::Instant::now() + std::time::Duration::from_secs(5);
    while tokio::time::Instant::now() < deadline && connected_count < 2 {
        if let Ok(Ok(ev)) =
            tokio::time::timeout(std::time::Duration::from_millis(200), rx.recv()).await
        {
            match ev {
                JitsiEvent::StateChanged(JitsiState::Connected) => connected_count += 1,
                JitsiEvent::StateChanged(JitsiState::Reconnecting) => saw_reconnecting = true,
                JitsiEvent::ParticipantLeft { nick } if nick == "ghost999" => {
                    saw_ghost_pruned = true;
                }
                _ => {}
            }
        }
    }
    assert!(
        saw_reconnecting,
        "expected JitsiState::Reconnecting after WS drop"
    );
    assert!(
        saw_ghost_pruned,
        "expected ghost999 pruned before MUC rejoin"
    );
    assert_eq!(
        connected_count, 2,
        "expected automatic reconnect to emit second JitsiState::Connected"
    );
    assert!(
        !pre_bind_ping_seen.load(std::sync::atomic::Ordering::SeqCst),
        "Jitsi XMPP must never send <iq><ping/></iq> before SASL auth + resource bind"
    );

    let _ = client.leave().await;
    srv.abort();
}

#[test]
fn ws_connect_error_redacts_embedded_url_secrets_without_truncating_trailing_text() {
    let formatted = super::xmpp::format_ws_connect_error(
        "wss://meet.jit.si/xmpp-websocket",
        "HTTP handshake wss://alice:pw99@meet.jit.si/xmpp-websocket?token=jwtsecret123 failed: 502 Bad Gateway",
    );
    assert!(!formatted.contains("alice"), "username leaked: {formatted}");
    assert!(!formatted.contains("pw99"), "password leaked: {formatted}");
    assert!(
        !formatted.contains("jwtsecret123"),
        "token leaked: {formatted}"
    );
    assert!(
        formatted.ends_with("failed: 502 Bad Gateway"),
        "trailing error text truncated: {formatted}"
    );
}
