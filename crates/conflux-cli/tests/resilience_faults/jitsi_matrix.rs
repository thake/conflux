use super::*;
use conflux_jitsi::backend::JitsiBackend;
use conflux_livekit::{LiveKitMockConfig, start_livekit_mock_server};
use conflux_matrix::backend::MatrixBackend;
use futures_util::{SinkExt, StreamExt};
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, AtomicUsize, Ordering};
use tokio_tungstenite::tungstenite::Message as WsMsg;

async fn spawn_jitsi_ws_fault_server(drop_before_muc: bool) -> (u16, tokio::task::JoinHandle<()>) {
    let listener = TcpListener::bind("127.0.0.1:0")
        .await
        .expect("bind mock jitsi fault listener");
    let port = listener.local_addr().unwrap().port();
    let conn_num = Arc::new(AtomicUsize::new(0));
    let dropped_once = Arc::new(AtomicBool::new(false));
    let handle = tokio::spawn(async move {
        loop {
            let Ok((stream, _)) = listener.accept().await else {
                break;
            };
            let mut peek = [0u8; 512];
            let n = stream.peek(&mut peek).await.unwrap_or(0);
            let head = String::from_utf8_lossy(&peek[..n]);
            if head.contains("Upgrade: websocket") || head.contains("upgrade: websocket") {
                let conn_id = conn_num.fetch_add(1, Ordering::Relaxed);
                let dropped_flag = Arc::clone(&dropped_once);
                tokio::spawn(async move {
                    let Ok(mut ws) = tokio_tungstenite::accept_hdr_async(
                        stream,
                        |_req: &tokio_tungstenite::tungstenite::handshake::server::Request,
                         mut resp: tokio_tungstenite::tungstenite::handshake::server::Response| {
                            resp.headers_mut().insert(
                                "Sec-WebSocket-Protocol",
                                tokio_tungstenite::tungstenite::http::HeaderValue::from_static(
                                    "xmpp",
                                ),
                            );
                            Ok(resp)
                        },
                    )
                    .await
                    else {
                        return;
                    };
                    if drop_before_muc {
                        let _ = ws.next().await;
                        let _ = ws.close(None).await;
                        return;
                    }
                    let mut open_count = 0u32;
                    while let Some(Ok(WsMsg::Text(txt))) = ws.next().await {
                        let s = txt.as_str();
                        if s.starts_with("<open") {
                            open_count += 1;
                            let _ = ws
                                .send(WsMsg::Text(
                                    "<open xmlns='urn:ietf:params:xml:ns:xmpp-framing' from='meet.jitsi' id='s1' version='1.0'/>".into(),
                                ))
                                .await;
                            let features = if open_count == 1 {
                                "<features xmlns='urn:ietf:params:xml:ns:xmpp-sasl'><mechanisms xmlns='urn:ietf:params:xml:ns:xmpp-sasl'><mechanism>ANONYMOUS</mechanism></mechanisms></features>"
                            } else {
                                "<features xmlns='urn:ietf:params:xml:ns:xmpp-bind'><bind xmlns='urn:ietf:params:xml:ns:xmpp-bind'/></features>"
                            };
                            let _ = ws.send(WsMsg::Text(features.into())).await;
                        } else if s.starts_with("<auth") {
                            let _ = ws
                                .send(WsMsg::Text(
                                    "<success xmlns='urn:ietf:params:xml:ns:xmpp-sasl'/>".into(),
                                ))
                                .await;
                        } else if s.contains("id='bind-1'") {
                            let _ = ws
                                .send(WsMsg::Text(
                                    "<iq id='bind-1' type='result' xmlns='jabber:client'><bind xmlns='urn:ietf:params:xml:ns:xmpp-bind'><jid>me@meet.jitsi/1</jid></bind></iq>".into(),
                                ))
                                .await;
                        } else if s.contains("id='conf-1'") {
                            let _ = ws
                                .send(WsMsg::Text(
                                    "<iq id='conf-1' type='result' xmlns='jabber:client'/>".into(),
                                ))
                                .await;
                        } else if s.starts_with("<presence") && !s.contains("unavailable") {
                            let to_attr = s
                                .find("to='")
                                .and_then(|i| s[i + 4..].split('\'').next())
                                .unwrap_or("post-muc-reconn@conference.meet.jitsi/local");
                            let _ = ws
                                .send(WsMsg::Text(
                                    format!(
                                        "<presence from='{to_attr}' xmlns='jabber:client'><x xmlns='http://jabber.org/protocol/muc#user'><item affiliation='owner' role='moderator'/><status code='110'/></x></presence>"
                                    )
                                    .into(),
                                ))
                                .await;
                            if conn_id == 0 && !dropped_flag.swap(true, Ordering::SeqCst) {
                                // Drop first admitted MUC WS immediately to exercise reconnect
                                let _ = ws.close(None).await;
                                break;
                            }
                        }
                    }
                });
            } else {
                tokio::spawn(async move {
                    let mut stream = stream;
                    let mut buf = [0u8; 4096];
                    let _ = stream.read(&mut buf).await;
                    let body = format!(
                        "var config = {{ hosts: {{ domain: 'meet.jitsi', muc: 'conference.meet.jitsi' }}, websocket: 'ws://127.0.0.1:{port}/xmpp-websocket' }};"
                    );
                    let resp = format!(
                        "HTTP/1.1 200 OK\r\nContent-Type: application/javascript\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{}",
                        body.len(),
                        body
                    );
                    let _ = stream.write_all(resp.as_bytes()).await;
                });
            }
        }
    });
    (port, handle)
}

#[derive(Clone, Copy)]
enum MatrixFaultMode {
    Sync401,
    RoomKick,
}

async fn spawn_matrix_fault_server(
    mode: MatrixFaultMode,
    livekit_ws_url: String,
) -> (u16, Arc<AtomicUsize>, tokio::task::JoinHandle<()>) {
    let listener = TcpListener::bind("127.0.0.1:0")
        .await
        .expect("bind mock matrix fault listener");
    let port = listener.local_addr().unwrap().port();
    let sync_hits = Arc::new(AtomicUsize::new(0));
    let sync_hits_bg = Arc::clone(&sync_hits);
    let handle = tokio::spawn(async move {
        loop {
            let Ok((mut sock, _)) = listener.accept().await else {
                break;
            };
            let hits = Arc::clone(&sync_hits_bg);
            let lk_url = livekit_ws_url.clone();
            tokio::spawn(async move {
                let mut buf = [0u8; 4096];
                let n = sock.read(&mut buf).await.unwrap_or(0);
                let req = String::from_utf8_lossy(&buf[..n]);
                let first_line = req.lines().next().unwrap_or("");
                let (status, body) = if first_line.contains("/_matrix/client/v3/sync") {
                    let hit = hits.fetch_add(1, Ordering::Relaxed);
                    match mode {
                        MatrixFaultMode::Sync401 if hit >= 1 => (
                            "401 Unauthorized",
                            r#"{"errcode":"M_UNKNOWN_TOKEN","error":"Invalid access token"}"#
                                .to_string(),
                        ),
                        MatrixFaultMode::RoomKick if hit >= 1 => (
                            "200 OK",
                            r#"{"next_batch":"s2","rooms":{"leave":{"!r1:local":{"timeline":{"events":[{"type":"m.room.member","state_key":"@u:local","sender":"@mod:local","content":{"membership":"leave","reason":"Removed by moderator"}}]}}}}} "#
                                .trim()
                                .to_string(),
                        ),
                        _ => (
                            "200 OK",
                            r#"{"next_batch":"s1","rooms":{"join":{"!r1:local":{"state":{"events":[]},"timeline":{"events":[]}}}}}"#
                                .to_string(),
                        ),
                    }
                } else if first_line.contains("/.well-known/matrix/client") {
                    (
                        "200 OK",
                        format!(
                            r#"{{"m.homeserver":{{"base_url":"http://127.0.0.1:{port}"}},"org.matrix.msc4143.rtc_foci":[{{"type":"livekit","livekit_service_url":"http://127.0.0.1:{port}"}}]}}"#
                        ),
                    )
                } else if first_line.contains("/_matrix/client/v3/register") {
                    (
                        "200 OK",
                        r#"{"user_id":"@u:local","access_token":"tok","device_id":"DEV1"}"#
                            .to_string(),
                    )
                } else if first_line.contains("/_matrix/client/v3/join/") {
                    ("200 OK", r#"{"room_id":"!r1:local"}"#.to_string())
                } else if first_line.contains("/openid/request_token") {
                    (
                        "200 OK",
                        r#"{"access_token":"oid","expires_in":3600,"matrix_server_name":"local","token_type":"Bearer"}"#
                            .to_string(),
                    )
                } else if first_line.contains("/sfu/get") {
                    ("200 OK", format!(r#"{{"url":"{lk_url}","jwt":"jwt123"}}"#))
                } else {
                    ("200 OK", r#"{"event_id":"$ev1"}"#.to_string())
                };
                let resp = format!(
                    "HTTP/1.1 {status}\r\nContent-Type: application/json\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{}",
                    body.len(),
                    body
                );
                let _ = sock.write_all(resp.as_bytes()).await;
            });
        }
    });
    (port, sync_hits, handle)
}

#[tokio::test]
async fn jitsi_and_matrix_unreachable_malformed_and_http_faults_fail_cleanly() {
    let dead_port = closed_localhost_port();

    // 1. Unreachable localhost port across Jitsi & Matrix
    let mut jitsi = JitsiBackend::new().expect("JitsiBackend");
    let jitsi_dead = format!("http://127.0.0.1:{dead_port}/unreachable-jitsi-room");
    let jitsi_res = tokio::time::timeout(Duration::from_secs(5), jitsi.join(&jitsi_dead, "Tester"))
        .await
        .expect("Jitsi join against closed port must not hang");
    assert!(
        jitsi_res.is_err(),
        "Jitsi join against closed port must fail cleanly"
    );

    let mut matrix = MatrixBackend::new().expect("MatrixBackend");
    let matrix_dead = format!("http://127.0.0.1:{dead_port}/unreachable-matrix-room");
    let matrix_res =
        tokio::time::timeout(Duration::from_secs(5), matrix.join(&matrix_dead, "Tester"))
            .await
            .expect("Matrix join against closed port must not hang");
    assert!(
        matrix_res.is_err(),
        "Matrix join against closed port must fail cleanly"
    );

    // 2. Malformed URLs & secret redaction
    let jitsi_secret_err = jitsi
        .join(
            "https://user:JITSI_PASS_SECRET@127.0.0.1:1/   ?jwt=JITSI_JWT_SECRET",
            "Tester",
        )
        .await
        .expect_err("malformed Jitsi URL must fail");
    let j_msg = jitsi_secret_err.to_string();
    assert!(
        !j_msg.contains("JITSI_PASS_SECRET") && !j_msg.contains("JITSI_JWT_SECRET"),
        "Jitsi error leaked URL secrets: {j_msg}"
    );

    let matrix_secret_err = matrix
        .join(
            "https://user:MATRIX_PASS_SECRET@bad host/room?access_token=MATRIX_TOK_SECRET",
            "Tester",
        )
        .await
        .expect_err("malformed Matrix URL must fail");
    let m_msg = matrix_secret_err.to_string();
    assert!(
        !m_msg.contains("MATRIX_PASS_SECRET") && !m_msg.contains("MATRIX_TOK_SECRET"),
        "Matrix error leaked URL secrets: {m_msg}"
    );

    // 3. HTTP 500 & 401 server faults
    let (addr_500, h500) = spawn_http_error_server("500 Internal Server Error").await;
    let (addr_401, h401) = spawn_http_error_server("401 Unauthorized").await;

    assert!(
        jitsi
            .join(&format!("http://{addr_500}/fault-500"), "Alice")
            .await
            .is_err(),
        "Jitsi join on HTTP 500 must fail cleanly"
    );
    assert!(
        jitsi
            .join(&format!("http://{addr_401}/fault-401"), "Alice")
            .await
            .is_err(),
        "Jitsi join on HTTP 401 must fail cleanly"
    );
    assert!(
        matrix
            .join(&format!("http://{addr_500}/fault-500"), "Alice")
            .await
            .is_err(),
        "Matrix join on HTTP 500 must fail cleanly"
    );
    assert!(
        matrix
            .join(&format!("http://{addr_401}/fault-401"), "Alice")
            .await
            .is_err(),
        "Matrix join on HTTP 401 must fail cleanly"
    );

    h500.abort();
    h401.abort();
}

#[tokio::test]
async fn jitsi_ws_drop_faults_and_double_leave_safe() {
    // 1. Pre-MUC WS drop fails cleanly without hanging
    let (drop_port, drop_srv) = spawn_jitsi_ws_fault_server(true).await;
    let mut jitsi_drop = JitsiBackend::new().expect("JitsiBackend");
    let mut rx_drop = jitsi_drop.subscribe();
    let drop_res = tokio::time::timeout(
        Duration::from_secs(5),
        jitsi_drop.join(&format!("http://127.0.0.1:{drop_port}/pre-muc-drop"), "Bob"),
    )
    .await
    .expect("Jitsi pre-MUC WS drop must not hang");
    if drop_res.is_ok() {
        let failed = tokio::time::timeout(Duration::from_secs(4), async {
            while let Ok(ev) = rx_drop.recv().await {
                if matches!(
                    ev,
                    ConferenceEvent::StateChanged(ConferenceState::Failed(_))
                ) {
                    return true;
                }
            }
            false
        })
        .await
        .unwrap_or(false);
        assert!(
            failed,
            "Jitsi pre-MUC WS drop must return Err or emit ConferenceState::Failed"
        );
    }
    let _ = jitsi_drop.leave().await;
    let _ = jitsi_drop.leave().await;
    drop_srv.abort();

    // 2. Post-MUC WS drop auto-reconnects and supports idempotent double leave()
    let (reconn_port, reconn_srv) = spawn_jitsi_ws_fault_server(false).await;
    let mut jitsi = JitsiBackend::new().expect("JitsiBackend");
    let mut rx = jitsi.subscribe();
    jitsi
        .join(
            &format!("http://127.0.0.1:{reconn_port}/post-muc-reconn"),
            "Carol",
        )
        .await
        .expect("Jitsi join must succeed on post-MUC reconnect server");

    let mut saw_error = false;
    let mut saw_reconnected = false;
    let deadline = tokio::time::Instant::now() + Duration::from_secs(6);
    while tokio::time::Instant::now() < deadline && !(saw_error && saw_reconnected) {
        if let Ok(Ok(ev)) = tokio::time::timeout(Duration::from_millis(200), rx.recv()).await {
            match ev {
                ConferenceEvent::Error(_) => saw_error = true,
                ConferenceEvent::StateChanged(ConferenceState::Connected) if saw_error => {
                    saw_reconnected = true;
                }
                _ => {}
            }
        }
    }
    assert!(
        saw_error && saw_reconnected,
        "Jitsi post-MUC WS drop must emit reconnect Error and recover to Connected (err={saw_error}, reconn={saw_reconnected})"
    );
    jitsi.leave().await.expect("first Jitsi leave");
    jitsi.leave().await.expect("second idempotent Jitsi leave");
    reconn_srv.abort();
}

#[tokio::test]
async fn matrix_sync_401_and_room_kick_stop_cleanly_and_double_leave_safe() {
    for mode in [MatrixFaultMode::Sync401, MatrixFaultMode::RoomKick] {
        let lk_server = start_livekit_mock_server(
            SocketAddr::new(IpAddr::V4(Ipv4Addr::LOCALHOST), 0),
            LiveKitMockConfig::default(),
        )
        .await
        .expect("start mock LiveKit for Matrix fault test");
        let (port, sync_hits, srv) = spawn_matrix_fault_server(mode, lk_server.ws_url()).await;
        let mut backend = MatrixBackend::new().expect("MatrixBackend");
        let mut rx = backend.subscribe();
        backend
            .join(&format!("http://127.0.0.1:{port}/room/fault"), "MatrixUser")
            .await
            .expect("Matrix initial join should succeed");

        let failed_reason = tokio::time::timeout(Duration::from_secs(4), async {
            while let Ok(ev) = rx.recv().await {
                if let ConferenceEvent::StateChanged(ConferenceState::Failed(reason)) = ev {
                    return Some(reason);
                }
            }
            None
        })
        .await
        .expect("timed out waiting for Matrix terminal Failed state");

        assert!(
            failed_reason.is_some(),
            "Matrix fault mode must emit ConferenceState::Failed"
        );
        let hits_at_fail = sync_hits.load(Ordering::Relaxed);
        backend.leave().await.expect("first Matrix leave");
        backend
            .leave()
            .await
            .expect("second idempotent Matrix leave");
        assert!(
            sync_hits.load(Ordering::Relaxed) <= hits_at_fail + 1,
            "Matrix /sync loop must stop polling after terminal auth/kick failure"
        );
        srv.abort();
        lk_server.shutdown();
    }
}
