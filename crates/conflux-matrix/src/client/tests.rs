use super::*;
use std::sync::atomic::{AtomicUsize, Ordering};
use tokio::io::{AsyncReadExt, AsyncWriteExt};

#[tokio::test]
async fn dropping_matrix_client_without_leave_aborts_sync_task_and_drops_state() {
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let port = listener.local_addr().unwrap().port();
    let sync_hits = Arc::new(AtomicUsize::new(0));
    let hits_bg = Arc::clone(&sync_hits);
    let server = tokio::spawn(async move {
        loop {
            let Ok((mut sock, _)) = listener.accept().await else {
                break;
            };
            let hits = Arc::clone(&hits_bg);
            tokio::spawn(async move {
                let mut buf = [0u8; 4096];
                let n = sock.read(&mut buf).await.unwrap_or(0);
                let req = String::from_utf8_lossy(&buf[..n]);
                let first_line = req.lines().next().unwrap_or("");
                let body = if first_line.contains("/_matrix/client/v3/sync") {
                    hits.fetch_add(1, Ordering::Relaxed);
                    r#"{"next_batch":"s1","rooms":{"join":{}}}"#.to_string()
                } else if first_line.contains("/.well-known/matrix/client") {
                    format!(
                        r#"{{"m.homeserver":{{"base_url":"http://127.0.0.1:{port}"}},"org.matrix.msc4143.rtc_foci":[{{"type":"livekit","livekit_service_url":"http://127.0.0.1:{port}"}}]}}"#
                    )
                } else if first_line.contains("/_matrix/client/v3/register") {
                    r#"{"user_id":"@u:local","access_token":"tok","device_id":"DEV1"}"#.to_string()
                } else if first_line.contains("/_matrix/client/v3/join/") {
                    r#"{"room_id":"!r1:local"}"#.to_string()
                } else if first_line.contains("/openid/request_token") {
                    r#"{"access_token":"oid","expires_in":3600,"matrix_server_name":"local","token_type":"Bearer"}"#.to_string()
                } else if first_line.contains("/sfu/get") {
                    r#"{"url":"ws://127.0.0.1:7880","jwt":"jwt123"}"#.to_string()
                } else {
                    r#"{"event_id":"$ev1"}"#.to_string()
                };
                let resp = format!(
                    "HTTP/1.1 200 OK\r\nContent-Type: application/json\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{}",
                    body.len(),
                    body
                );
                let _ = sock.write_all(resp.as_bytes()).await;
            });
        }
    });

    let client = MatrixClient::new().unwrap();
    let weak_shared = Arc::downgrade(&client.shared);
    let url = format!("http://127.0.0.1:{port}/room/leak-test");
    client
        .join(&url, "LeakCheck")
        .await
        .expect("join mock matrix");
    assert!(sync_hits.load(Ordering::Relaxed) >= 1);

    // Drop `MatrixClient` WITHOUT calling `leave()` — `ActiveMatrixSync::drop` must abort
    // `/sync` immediately and break any `Arc` cycle so `SharedMatrixState` is freed!
    drop(client);
    let deadline = tokio::time::Instant::now() + std::time::Duration::from_millis(500);
    while tokio::time::Instant::now() < deadline && weak_shared.upgrade().is_some() {
        tokio::time::sleep(std::time::Duration::from_millis(20)).await;
    }
    assert!(
        weak_shared.upgrade().is_none(),
        "MatrixClient::shared leaked after drop (Arc reference cycle or orphaned sync_task)"
    );
    let hits_after_drop = sync_hits.load(Ordering::Relaxed);
    tokio::time::sleep(std::time::Duration::from_millis(250)).await;
    assert_eq!(
        sync_hits.load(Ordering::Relaxed),
        hits_after_drop,
        "Orphaned Matrix /sync task continued polling after MatrixClient drop"
    );
    server.abort();
}

#[test]
fn parses_matrix_msc3381_poll_start_and_tallies_votes() {
    let start = json!({
        "org.matrix.msc3381.poll.start": {
            "question": { "org.matrix.msc1767.text": "Preferred codec?" },
            "answers": [
                { "id": "a0", "org.matrix.msc1767.text": "AV1" },
                { "id": "a1", "org.matrix.msc1767.text": "VP9" }
            ]
        }
    });
    let mut poll = parse_matrix_poll_start("$poll1", &start).expect("poll start");
    assert_eq!(poll.question, "Preferred codec?");
    assert_eq!(poll.options.len(), 2);

    let mut voters = HashMap::new();
    apply_matrix_poll_response(&mut poll, &mut voters, "@alice:local", &["a0".into()]);
    apply_matrix_poll_response(&mut poll, &mut voters, "@bob:local", &["a1".into()]);
    assert_eq!(poll.options[0].votes, 1);
    assert_eq!(poll.options[1].votes, 1);

    // Latest response per voter replaces earlier vote per MSC3381
    apply_matrix_poll_response(&mut poll, &mut voters, "@bob:local", &["a0".into()]);
    assert_eq!(poll.options[0].votes, 2);
    assert_eq!(poll.options[1].votes, 0);
}

#[tokio::test]
async fn matrix_sync_room_leave_kick_emits_terminal_state_and_stops_polling() {
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let port = listener.local_addr().unwrap().port();
    let sync_hits = Arc::new(AtomicUsize::new(0));
    let hits_bg = Arc::clone(&sync_hits);
    let server = tokio::spawn(async move {
        loop {
            let Ok((mut sock, _)) = listener.accept().await else {
                break;
            };
            let hits = Arc::clone(&hits_bg);
            tokio::spawn(async move {
                let mut buf = [0u8; 4096];
                let n = sock.read(&mut buf).await.unwrap_or(0);
                let req = String::from_utf8_lossy(&buf[..n]);
                let first_line = req.lines().next().unwrap_or("");
                let body = if first_line.contains("/_matrix/client/v3/sync") {
                    let hit = hits.fetch_add(1, Ordering::Relaxed);
                    if hit == 0 {
                        r#"{"next_batch":"s1","rooms":{"join":{"!r1:local":{"state":{"events":[]},"timeline":{"events":[]}}}}}"#.to_string()
                    } else {
                        r#"{"next_batch":"s2","rooms":{"leave":{"!r1:local":{"timeline":{"events":[{"type":"m.room.member","state_key":"@u:local","sender":"@mod:local","content":{"membership":"leave","reason":"Removed by moderator"}}]}}}}} "#.trim().to_string()
                    }
                } else if first_line.contains("/.well-known/matrix/client") {
                    format!(
                        r#"{{"m.homeserver":{{"base_url":"http://127.0.0.1:{port}"}},"org.matrix.msc4143.rtc_foci":[{{"type":"livekit","livekit_service_url":"http://127.0.0.1:{port}"}}]}}"#
                    )
                } else if first_line.contains("/_matrix/client/v3/register") {
                    r#"{"user_id":"@u:local","access_token":"tok","device_id":"DEV1"}"#.to_string()
                } else if first_line.contains("/_matrix/client/v3/join/") {
                    r#"{"room_id":"!r1:local"}"#.to_string()
                } else if first_line.contains("/openid/request_token") {
                    r#"{"access_token":"oid","expires_in":3600,"matrix_server_name":"local","token_type":"Bearer"}"#.to_string()
                } else if first_line.contains("/sfu/get") {
                    r#"{"url":"ws://127.0.0.1:7880","jwt":"jwt123"}"#.to_string()
                } else {
                    r#"{"event_id":"$ev1"}"#.to_string()
                };
                let resp = format!(
                    "HTTP/1.1 200 OK\r\nContent-Type: application/json\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{}",
                    body.len(),
                    body
                );
                let _ = sock.write_all(resp.as_bytes()).await;
            });
        }
    });

    let client = MatrixClient::new().unwrap();
    let mut events = client.subscribe();
    let url = format!("http://127.0.0.1:{port}/room/kick-test");
    client
        .join(&url, "KickVictim")
        .await
        .expect("join mock matrix");

    let mut terminal_err: Option<String> = None;
    let deadline = tokio::time::Instant::now() + std::time::Duration::from_secs(2);
    while tokio::time::Instant::now() < deadline && terminal_err.is_none() {
        if let Ok(Ok(MatrixEvent::StateChanged(MatrixState::Failed(reason)))) =
            tokio::time::timeout(std::time::Duration::from_millis(120), events.recv()).await
        {
            terminal_err = Some(reason);
        }
    }
    assert!(
        terminal_err
            .as_deref()
            .is_some_and(|r| r.contains("Removed by moderator")),
        "R7.4: Matrix /sync /rooms/leave kick must emit MatrixState::Failed with reason (got {terminal_err:?})"
    );

    // Sync task must stop polling after room removal
    let hits_after = sync_hits.load(Ordering::Relaxed);
    tokio::time::sleep(std::time::Duration::from_millis(200)).await;
    assert_eq!(
        sync_hits.load(Ordering::Relaxed),
        hits_after,
        "R7.4: Matrix /sync task must stop polling after user is removed from room"
    );
    server.abort();
}

#[tokio::test]
async fn matrix_self_reaction_uses_display_name_instead_of_mxid() {
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let port = listener.local_addr().unwrap().port();
    let sync_hits = Arc::new(AtomicUsize::new(0));
    let hits_bg = Arc::clone(&sync_hits);
    let server = tokio::spawn(async move {
        loop {
            let Ok((mut sock, _)) = listener.accept().await else {
                break;
            };
            let hits = Arc::clone(&hits_bg);
            tokio::spawn(async move {
                let mut buf = [0u8; 4096];
                let n = sock.read(&mut buf).await.unwrap_or(0);
                let req = String::from_utf8_lossy(&buf[..n]);
                let first_line = req.lines().next().unwrap_or("");
                let body = if first_line.contains("/_matrix/client/v3/sync") {
                    let hit = hits.fetch_add(1, Ordering::Relaxed);
                    if hit == 0 {
                        r#"{"next_batch":"s1","rooms":{"join":{"!r1:local":{"state":{"events":[]},"timeline":{"events":[]}}}}}"#.to_string()
                    } else if hit == 1 {
                        r#"{"next_batch":"s2","rooms":{"join":{"!r1:local":{"timeline":{"events":[{"type":"m.reaction","event_id":"$react1","sender":"@u:local","content":{"m.relates_to":{"rel_type":"m.annotation","event_id":"$m1","key":"👍"}}}]}}}}}"#.to_string()
                    } else {
                        tokio::time::sleep(std::time::Duration::from_millis(250)).await;
                        r#"{"next_batch":"s3","rooms":{"join":{}}}"#.to_string()
                    }
                } else if first_line.contains("/.well-known/matrix/client") {
                    format!(
                        r#"{{"m.homeserver":{{"base_url":"http://127.0.0.1:{port}"}},"org.matrix.msc4143.rtc_foci":[{{"type":"livekit","livekit_service_url":"http://127.0.0.1:{port}"}}]}}"#
                    )
                } else if first_line.contains("/_matrix/client/v3/register") {
                    r#"{"user_id":"@u:local","access_token":"tok","device_id":"DEV1"}"#.to_string()
                } else if first_line.contains("/_matrix/client/v3/join/") {
                    r#"{"room_id":"!r1:local"}"#.to_string()
                } else if first_line.contains("/openid/request_token") {
                    r#"{"access_token":"oid","expires_in":3600,"matrix_server_name":"local","token_type":"Bearer"}"#.to_string()
                } else if first_line.contains("/sfu/get") {
                    r#"{"url":"ws://127.0.0.1:7880","jwt":"jwt123"}"#.to_string()
                } else {
                    r#"{"event_id":"$ev1"}"#.to_string()
                };
                let resp = format!(
                    "HTTP/1.1 200 OK\r\nContent-Type: application/json\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{}",
                    body.len(),
                    body
                );
                let _ = sock.write_all(resp.as_bytes()).await;
            });
        }
    });

    let client = MatrixClient::new().unwrap();
    let mut events = client.subscribe();
    let url = format!("http://127.0.0.1:{port}/room/react-test");
    client.join(&url, "Alice").await.expect("join mock matrix");

    let mut reaction_sender: Option<String> = None;
    let deadline = tokio::time::Instant::now() + std::time::Duration::from_secs(2);
    while tokio::time::Instant::now() < deadline && reaction_sender.is_none() {
        if let Ok(Ok(MatrixEvent::ReactionReceived { sender_name, .. })) =
            tokio::time::timeout(std::time::Duration::from_millis(120), events.recv()).await
        {
            reaction_sender = Some(sender_name);
        }
    }
    assert_eq!(
        reaction_sender.as_deref(),
        Some("Alice"),
        "R14.3: Matrix self-reaction must use display name 'Alice', not raw MXID"
    );
    let _ = client.leave().await;
    server.abort();
}

#[tokio::test]
async fn matrix_poll_start_echo_preserves_votes_and_ended_state() {
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let port = listener.local_addr().unwrap().port();
    let echo_ready = Arc::new(std::sync::atomic::AtomicBool::new(false));
    let echo_flag = Arc::clone(&echo_ready);
    let sync_hits = Arc::new(AtomicUsize::new(0));
    let hits_bg = Arc::clone(&sync_hits);
    let server = tokio::spawn(async move {
        loop {
            let Ok((mut sock, _)) = listener.accept().await else {
                break;
            };
            let hits = Arc::clone(&hits_bg);
            let flag = Arc::clone(&echo_flag);
            tokio::spawn(async move {
                let mut buf = [0u8; 4096];
                let n = sock.read(&mut buf).await.unwrap_or(0);
                let req = String::from_utf8_lossy(&buf[..n]);
                let first_line = req.lines().next().unwrap_or("");
                let body = if first_line.contains("/_matrix/client/v3/sync") {
                    let hit = hits.fetch_add(1, Ordering::Relaxed);
                    if hit == 0 {
                        r#"{"next_batch":"s1","rooms":{"join":{"!r1:local":{"state":{"events":[]},"timeline":{"events":[]}}}}}"#.to_string()
                    } else if flag.swap(false, Ordering::SeqCst) {
                        r#"{"next_batch":"s2","rooms":{"join":{"!r1:local":{"timeline":{"events":[{"type":"org.matrix.msc3381.poll.start","event_id":"$poll1","sender":"@u:local","content":{"org.matrix.msc3381.poll.start":{"question":{"org.matrix.msc1767.text":"Lunch?"},"answers":[{"id":"a0","org.matrix.msc1767.text":"Pizza"},{"id":"a1","org.matrix.msc1767.text":"Sushi"}]}}}]}}}}}"#.to_string()
                    } else {
                        tokio::time::sleep(std::time::Duration::from_millis(60)).await;
                        r#"{"next_batch":"s3","rooms":{"join":{}}}"#.to_string()
                    }
                } else if first_line.contains("/.well-known/matrix/client") {
                    format!(
                        r#"{{"m.homeserver":{{"base_url":"http://127.0.0.1:{port}"}},"org.matrix.msc4143.rtc_foci":[{{"type":"livekit","livekit_service_url":"http://127.0.0.1:{port}"}}]}}"#
                    )
                } else if first_line.contains("/_matrix/client/v3/register") {
                    r#"{"user_id":"@u:local","access_token":"tok","device_id":"DEV1"}"#.to_string()
                } else if first_line.contains("/_matrix/client/v3/join/") {
                    r#"{"room_id":"!r1:local"}"#.to_string()
                } else if first_line.contains("/openid/request_token") {
                    r#"{"access_token":"oid","expires_in":3600,"matrix_server_name":"local","token_type":"Bearer"}"#.to_string()
                } else if first_line.contains("/sfu/get") {
                    r#"{"url":"ws://127.0.0.1:7880","jwt":"jwt123"}"#.to_string()
                } else if first_line.contains("poll.start") {
                    r#"{"event_id":"$poll1"}"#.to_string()
                } else {
                    r#"{"event_id":"$ev2"}"#.to_string()
                };
                let resp = format!(
                    "HTTP/1.1 200 OK\r\nContent-Type: application/json\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{}",
                    body.len(),
                    body
                );
                let _ = sock.write_all(resp.as_bytes()).await;
            });
        }
    });

    let client = MatrixClient::new().unwrap();
    let url = format!("http://127.0.0.1:{port}/room/poll-echo");
    client.join(&url, "Alice").await.expect("join mock matrix");

    let poll_id = client
        .create_poll("Lunch?", &["Pizza".into(), "Sushi".into()])
        .await
        .expect("create_poll");
    client.vote_poll(&poll_id, &[0]).await.expect("vote_poll");
    client.end_poll(&poll_id).await.expect("end_poll");

    // Trigger the delayed /sync echo of `$poll1`'s `poll.start` event
    echo_ready.store(true, Ordering::SeqCst);
    tokio::time::sleep(std::time::Duration::from_millis(250)).await;

    let current = client
        .shared
        .read()
        .await
        .polls
        .get(&poll_id)
        .cloned()
        .expect("poll present");
    assert_eq!(
        current.options[0].votes, 1,
        "R15.2: Matrix /sync echo of poll.start must not wipe cast votes (poll={current:?})"
    );
    assert!(
        current.ended,
        "R15.2: Matrix /sync echo of poll.start must not resurrect an ended poll"
    );

    let _ = client.leave().await;
    server.abort();
}

#[tokio::test]
async fn matrix_client_aligns_guest_identity_headers_call_member_schema_and_sync_with_element_call()
{
    // 1. Verify JS encodeURIComponent parity (`!` stays unencoded in room IDs)
    assert_eq!(
        percent_encode("!room123:matrix.local"),
        "!room123%3Amatrix.local",
        "Matrix room IDs must keep '!' unencoded to match matrix-js-sdk encodeURIComponent"
    );

    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let port = listener.local_addr().unwrap().port();
    let captured = Arc::new(tokio::sync::Mutex::new(
        Vec::<(String, String, String)>::new(),
    ));
    let cap_bg = Arc::clone(&captured);

    let server = tokio::spawn(async move {
        loop {
            let Ok((mut sock, _)) = listener.accept().await else {
                break;
            };
            let cap = Arc::clone(&cap_bg);
            tokio::spawn(async move {
                let mut buf = vec![0u8; 16384];
                let n = sock.read(&mut buf).await.unwrap_or(0);
                let req = String::from_utf8_lossy(&buf[..n]).to_string();
                let first_line = req.lines().next().unwrap_or("").to_string();
                let (hdrs, req_body) = req.split_once("\r\n\r\n").unwrap_or((&req, ""));
                cap.lock()
                    .await
                    .push((first_line.clone(), hdrs.to_string(), req_body.to_string()));
                let body = if first_line.contains("/.well-known/matrix/client") {
                    format!(
                        r#"{{"m.homeserver":{{"base_url":"http://127.0.0.1:{port}"}},"org.matrix.msc4143.rtc_foci":[{{"type":"livekit","livekit_service_url":"http://127.0.0.1:{port}"}}]}}"#
                    )
                } else if first_line.contains("/_matrix/client/versions") {
                    r#"{"versions":["v1.11"]}"#.to_string()
                } else if first_line.contains("/_matrix/client/v3/register") {
                    r#"{"user_id":"@amber-calm-otter:matrix.local","access_token":"tok1","device_id":"ABCDEFGHIJ"}"#
                            .to_string()
                } else if first_line.contains("/_matrix/client/v3/directory/room/") {
                    r#"{"room_id":"!room123:matrix.local","servers":["matrix.local"]}"#.to_string()
                } else if first_line.contains("/_matrix/client/v3/join/") {
                    r#"{"room_id":"!room123:matrix.local"}"#.to_string()
                } else if first_line.contains("/_matrix/client/v1/rtc/transports") {
                    r#"{"rtc_transports":[]}"#.to_string()
                } else if first_line.contains("/openid/request_token") {
                    r#"{"access_token":"oid","expires_in":3600,"matrix_server_name":"matrix.local","token_type":"Bearer"}"#
                            .to_string()
                } else if first_line.contains("/sfu/get") {
                    r#"{"url":"ws://127.0.0.1:7880","jwt":"jwt123"}"#.to_string()
                } else if first_line.contains("/_matrix/client/v3/sync") {
                    r#"{"next_batch":"s1","rooms":{"join":{"!room123:matrix.local":{"state":{"events":[]},"timeline":{"events":[]}}}}}"#
                            .to_string()
                } else {
                    r#"{"event_id":"$ev1"}"#.to_string()
                };
                let resp = format!(
                    "HTTP/1.1 200 OK\r\nContent-Type: application/json\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{}",
                    body.len(),
                    body
                );
                let _ = sock.write_all(resp.as_bytes()).await;
            });
        }
    });

    let client = MatrixClient::new().unwrap();
    let url = format!("http://127.0.0.1:{port}/room/team-sync");
    client
        .join(&url, "Morgan Hayes")
        .await
        .expect("join mock matrix");
    client.send_chat("hello").await.expect("send_chat");
    client.leave().await.expect("leave");
    server.abort();

    let reqs = captured.lock().await;
    // 2. Every request must send a browser User-Agent header (never empty)
    for (line, hdrs, _) in reqs.iter() {
        let has_ua = hdrs.lines().any(|l| {
            l.to_ascii_lowercase()
                .starts_with("user-agent: mozilla/5.0")
        });
        assert!(
            has_ua,
            "Matrix request '{line}' must send Chrome User-Agent (hdrs: {hdrs})"
        );
    }

    // 3. /register must never leak 'conflux' or 'initial_device_display_name'
    let (_, _, reg_body) = reqs
        .iter()
        .find(|(l, _, _)| l.contains("/_matrix/client/v3/register"))
        .expect("saw /register");
    assert!(
        !reg_body.to_ascii_lowercase().contains("conflux"),
        "/register body must never contain 'conflux' (got: {reg_body})"
    );
    assert!(
        !reg_body.contains("initial_device_display_name"),
        "/register body should match Element Call guest registration without initial_device_display_name (got: {reg_body})"
    );
    let reg_json: Value = serde_json::from_str(reg_body).unwrap();
    let uname = reg_json["username"].as_str().unwrap_or("");
    assert_eq!(
        uname.split('-').count(),
        3,
        "Guest username must use Element Call 3-word hyphenated format (got: {uname})"
    );

    // 4. Bare room slug resolves via /directory/room/ then joins room ID with unencoded '!'
    assert!(
        reqs.iter()
            .any(|(l, _, _)| l.contains("GET /_matrix/client/v3/directory/room/%23team-sync")),
        "Must resolve bare room alias via /directory/room/ first"
    );
    assert!(
        reqs.iter()
            .any(|(l, _, _)| l.contains("POST /_matrix/client/v3/join/!room123%3Amatrix.local")),
        "Must join resolved room ID with unencoded '!'"
    );

    // 5. Must query /_matrix/client/v1/rtc/transports and send Origin on /sfu/get
    assert!(
        reqs.iter()
            .any(|(l, _, _)| l.contains("GET /_matrix/client/v1/rtc/transports")),
        "Must query /_matrix/client/v1/rtc/transports like Element Call"
    );
    let (_, sfu_hdrs, _) = reqs
        .iter()
        .find(|(l, _, _)| l.contains("POST /sfu/get"))
        .expect("saw /sfu/get");
    assert!(
        sfu_hdrs.lines().any(|l| l
            .to_ascii_lowercase()
            .starts_with("origin: http://127.0.0.1:")),
        "lk-jwt /sfu/get must include non-empty Origin header (hdrs: {sfu_hdrs})"
    );

    // 6. org.matrix.msc3401.call.member must include membershipID + focus_selection: multi_sfu
    let (_, _, cm_body) = reqs
        .iter()
        .find(|(l, _, b)| l.contains("org.matrix.msc3401.call.member") && !b.trim().eq("{}"))
        .expect("saw non-empty call.member PUT");
    let cm: Value = serde_json::from_str(cm_body).unwrap();
    assert_eq!(
        cm.get("membershipID").and_then(Value::as_str),
        Some("@amber-calm-otter:matrix.local:ABCDEFGHIJ"),
        "call.member must include membershipID (<user_id>:<device_id>), got: {cm_body}"
    );
    assert_eq!(
        cm.pointer("/focus_active/focus_selection")
            .and_then(Value::as_str),
        Some("multi_sfu"),
        "call.member focus_active.focus_selection must be 'multi_sfu', got: {cm_body}"
    );

    // 7. Initial /sync must include use_state_after=true and run before /sfu/get
    let sync_idx = reqs
        .iter()
        .position(|(l, _, _)| l.contains("/_matrix/client/v3/sync"))
        .expect("saw /sync");
    let sfu_idx = reqs
        .iter()
        .position(|(l, _, _)| l.contains("/sfu/get"))
        .expect("saw /sfu/get");
    assert!(
        sync_idx < sfu_idx,
        "Initial /sync ({sync_idx}) must run before lk-jwt /sfu/get ({sfu_idx})"
    );
    assert!(
        reqs[sync_idx].0.contains("use_state_after=true"),
        "/sync must pass use_state_after=true (got: {})",
        reqs[sync_idx].0
    );

    // 8. Chat txnId must match matrix-js-sdk `m<epoch_ms>.<seq>` format
    let (chat_line, _, _) = reqs
        .iter()
        .find(|(l, _, _)| l.contains("/send/m.room.message/"))
        .expect("saw m.room.message PUT");
    let txn = chat_line
        .split("/send/m.room.message/")
        .nth(1)
        .and_then(|s| s.split_whitespace().next())
        .unwrap_or("");
    assert!(
        txn.starts_with('m') && txn.contains('.'),
        "Chat txnId must match matrix-js-sdk m<ms>.<seq> format (got: {txn})"
    );
}

#[tokio::test]
async fn matrix_sync_prunes_poll_voters_and_ignores_historical_inactive_ghost_members() {
    use tokio::io::{AsyncReadExt, AsyncWriteExt};
    use tokio::net::TcpListener;

    let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let port = listener.local_addr().unwrap().port();
    let sync_json = serde_json::json!({
        "next_batch": "s2",
        "rooms": {
            "join": {
                "!room1:matrix.local": {
                    "state": {
                        "events": [
                            {
                                "type": "org.matrix.msc3401.call.member",
                                "sender": "@ghost1:matrix.local",
                                "state_key": "_@ghost1:matrix.local_DEV1",
                                "content": {}
                            },
                            {
                                "type": "org.matrix.msc4143.raise_hand",
                                "sender": "@ghost2:matrix.local",
                                "state_key": "@ghost2:matrix.local",
                                "content": { "raised": false }
                            }
                        ]
                    },
                    "timeline": {
                        "events": [
                            {
                                "event_id": "$resp_unknown",
                                "type": "org.matrix.msc3381.poll.response",
                                "sender": "@alice:matrix.local",
                                "content": {
                                    "m.relates_to": { "rel_type": "m.reference", "event_id": "$nonexistent_poll" },
                                    "org.matrix.msc3381.poll.response": { "answers": ["a1"] }
                                }
                            },
                            {
                                "event_id": "$poll1",
                                "type": "org.matrix.msc3381.poll.start",
                                "sender": "@alice:matrix.local",
                                "content": {
                                    "org.matrix.msc3381.poll.start": {
                                        "question": { "org.matrix.msc1767.text": "Ready?" },
                                        "answers": [{ "id": "y", "org.matrix.msc1767.text": "Yes" }]
                                    }
                                }
                            },
                            {
                                "event_id": "$resp1",
                                "type": "org.matrix.msc3381.poll.response",
                                "sender": "@alice:matrix.local",
                                "content": {
                                    "m.relates_to": { "rel_type": "m.reference", "event_id": "$poll1" },
                                    "org.matrix.msc3381.poll.response": { "answers": ["y"] }
                                }
                            },
                            {
                                "event_id": "$end1",
                                "type": "org.matrix.msc3381.poll.end",
                                "sender": "@alice:matrix.local",
                                "content": {
                                    "m.relates_to": { "rel_type": "m.reference", "event_id": "$poll1" },
                                    "org.matrix.msc3381.poll.end": {}
                                }
                            }
                        ]
                    }
                }
            }
        }
    })
    .to_string();

    let srv = tokio::spawn(async move {
        if let Ok((mut sock, _)) = listener.accept().await {
            let mut buf = vec![0u8; 4096];
            let _ = sock.read(&mut buf).await;
            let resp = format!(
                "HTTP/1.1 200 OK\r\nContent-Type: application/json\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{}",
                sync_json.len(),
                sync_json
            );
            let _ = sock.write_all(resp.as_bytes()).await;
        }
    });

    let client = MatrixClient::new().unwrap();
    {
        let mut s = client.shared.write().await;
        s.homeserver_url = format!("http://127.0.0.1:{port}");
        s.access_token = "tok".into();
        s.user_id = "@me:matrix.local".into();
        s.room_id = "!room1:matrix.local".into();
    }
    sync::sync_once_inner(&client.http, &client.events_tx, &client.shared, None, 0)
        .await
        .expect("sync");
    srv.abort();

    let s = client.shared.read().await;
    assert!(
        s.participants.is_empty(),
        "historical inactive call.member {{}} and raise_hand=false must NOT insert ghost participants, got: {:?}",
        s.participants
    );
    assert!(
        s.poll_voters.is_empty(),
        "unknown poll_id and ended polls must NOT leak entries in poll_voters, got: {:?}",
        s.poll_voters
    );
}
