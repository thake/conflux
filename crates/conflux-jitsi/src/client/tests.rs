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
        let Ok(mut ws) = tokio_tungstenite::accept_async(stream).await else {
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
        "type": "breakout-rooms",
        "event": "update",
        "rooms": {
            "r1@breakout.meet.jitsi": {
                "id": "r1",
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
