use super::*;
use axum::extract::State;
use axum::extract::ws::{Message as AxumWsMsg, WebSocketUpgrade};
use axum::http::{HeaderMap, StatusCode};
use axum::response::IntoResponse;
use axum::routing::{get, post};
use axum::{Json, Router};
use base64::Engine;

type CapturedHttpReq = (String, String, Vec<(String, String)>, String);

#[derive(Default)]
struct ParityCapture {
    requests: Mutex<Vec<CapturedHttpReq>>,
    ws_upgrade_headers: Mutex<Vec<(String, String)>>,
    ws_c2s_texts: Mutex<Vec<String>>,
    drop_ws_after_auth: AtomicBool,
}

fn capture_headers(headers: &HeaderMap) -> Vec<(String, String)> {
    headers
        .iter()
        .map(|(k, v)| {
            (
                k.as_str().to_ascii_lowercase(),
                v.to_str().unwrap_or("").to_string(),
            )
        })
        .collect()
}

fn find_header<'a>(headers: &'a [(String, String)], name: &str) -> Option<&'a str> {
    headers
        .iter()
        .find(|(k, _)| k.eq_ignore_ascii_case(name))
        .map(|(_, v)| v.as_str())
}

async fn start_parity_server(
    cap: Arc<ParityCapture>,
) -> (std::net::SocketAddr, tokio::task::JoinHandle<()>) {
    let fake_payload = base64::engine::general_purpose::URL_SAFE_NO_PAD
        .encode(r#"{"callGuid":"call-parity","participantGuid":"part-parity"}"#);
    let fake_jwt = format!("eyJhbGciOiJub25lIn0.{fake_payload}.sig");

    let app = Router::new()
        .route(
            "/{locale}/meeting/{id}",
            get(|State(c): State<Arc<ParityCapture>>, h: HeaderMap| async move {
                c.requests.lock().await.push((
                    "GET".into(),
                    "/en-US/meeting/5543327".into(),
                    capture_headers(&h),
                    String::new(),
                ));
                (
                    StatusCode::OK,
                    [("set-cookie", "CMSINITIAL=prime-1; Path=/; HttpOnly")],
                    "<html></html>",
                )
            }),
        )
        .route(
            "/branding/strings.json",
            get(|State(c): State<Arc<ParityCapture>>, h: HeaderMap| async move {
                c.requests.lock().await.push((
                    "GET".into(),
                    "/branding/strings.json".into(),
                    capture_headers(&h),
                    String::new(),
                ));
                (
                    StatusCode::OK,
                    [("set-cookie", "CMSINITIAL=brand-2; Path=/; HttpOnly")],
                    "{}",
                )
            }),
        )
        .route(
            "/branding/en-us.json",
            get(|State(c): State<Arc<ParityCapture>>, h: HeaderMap| async move {
                c.requests.lock().await.push((
                    "GET".into(),
                    "/branding/en-us.json".into(),
                    capture_headers(&h),
                    String::new(),
                ));
                (
                    StatusCode::OK,
                    [("set-cookie", "CMSINITIAL=brand-3; Path=/; HttpOnly")],
                    "{}",
                )
            }),
        )
        .route(
            "/api/configuration",
            get(|State(c): State<Arc<ParityCapture>>, h: HeaderMap| async move {
                c.requests.lock().await.push((
                    "GET".into(),
                    "/api/configuration".into(),
                    capture_headers(&h),
                    String::new(),
                ));
                (StatusCode::OK, r#"{"serverVersion":"3.9","guestAccess":true}"#)
            }),
        )
        .route(
            "/api/lookup",
            post(
                |State(c): State<Arc<ParityCapture>>, h: HeaderMap, body: String| async move {
                    c.requests.lock().await.push((
                        "POST".into(),
                        "/api/lookup".into(),
                        capture_headers(&h),
                        body,
                    ));
                    (StatusCode::OK, Json(json!({ "name": "Parity Meeting" })))
                },
            ),
        )
        .route(
            "/api/clientAuditLog",
            post(
                |State(c): State<Arc<ParityCapture>>, h: HeaderMap, body: String| async move {
                    c.requests.lock().await.push((
                        "POST".into(),
                        "/api/clientAuditLog".into(),
                        capture_headers(&h),
                        body,
                    ));
                    StatusCode::OK
                },
            ),
        )
        .route(
            "/api/join",
            post(
                move |State(c): State<Arc<ParityCapture>>, h: HeaderMap, body: String| {
                    let jwt = fake_jwt.clone();
                    async move {
                        c.requests.lock().await.push((
                            "POST".into(),
                            "/api/join".into(),
                            capture_headers(&h),
                            body,
                        ));
                        (
                            StatusCode::OK,
                            Json(json!({ "jwt": jwt, "turnServers": [] })),
                        )
                    }
                },
            ),
        )
        .route(
            "/api/eltaninauth",
            post(
                |State(c): State<Arc<ParityCapture>>, h: HeaderMap, body: String| async move {
                    c.requests.lock().await.push((
                        "POST".into(),
                        "/api/eltaninauth".into(),
                        capture_headers(&h),
                        body,
                    ));
                    StatusCode::OK
                },
            ),
        )
        .route(
            "/api/calls/leave",
            post(
                |State(c): State<Arc<ParityCapture>>, h: HeaderMap, body: String| async move {
                    c.requests.lock().await.push((
                        "POST".into(),
                        "/api/calls/leave".into(),
                        capture_headers(&h),
                        body,
                    ));
                    StatusCode::OK
                },
            ),
        )
        .route(
            "/websockify/",
            get(
                |State(c): State<Arc<ParityCapture>>, h: HeaderMap, ws: WebSocketUpgrade| async move {
                    *c.ws_upgrade_headers.lock().await = capture_headers(&h);
                    ws.on_upgrade(move |mut socket| async move {
                        while let Some(Ok(msg)) = socket.recv().await {
                            if let AxumWsMsg::Text(txt) = msg {
                                let s = txt.to_string();
                                c.ws_c2s_texts.lock().await.push(s.clone());
                                if let Ok(v) = serde_json::from_str::<Value>(&s)
                                    && let Some(id) = v.get("requestId").and_then(Value::as_u64)
                                {
                                    let resp = format!(r#"{{"requestId":{id},"status":200}}"#);
                                    let _ = socket.send(AxumWsMsg::Text(resp.into())).await;
                                    if v.get("path").and_then(Value::as_str)
                                        == Some("/api/call/authentication")
                                        && c.drop_ws_after_auth.load(Ordering::SeqCst)
                                    {
                                        // Hold socket briefly or drop without responding to subsequent RPCs
                                        // by closing immediately.
                                        let _ = socket.close().await;
                                        break;
                                    }
                                }
                            } else if let AxumWsMsg::Close(_) = msg {
                                break;
                            }
                        }
                    })
                    .into_response()
                },
            ),
        )
        .with_state(cap);

    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let addr = listener.local_addr().unwrap();
    let srv = tokio::spawn(async move {
        let _ = axum::serve(listener, app).await;
    });
    (addr, srv)
}

#[tokio::test]
async fn ws_rpc_envelope_places_http_method_first_and_data_after_path() {
    let cap = Arc::new(ParityCapture::default());
    let (addr, srv) = start_parity_server(Arc::clone(&cap)).await;
    let url = format!("http://{addr}/en-US/meeting/5543327?passcode=1234");
    let (client, _rx) = CmsClient::join(&url, "Tester").await.unwrap();
    client.set_media_status(true, false, true).await.unwrap();
    client.leave().await.unwrap();
    srv.abort();

    let texts = cap.ws_c2s_texts.lock().await;
    let status_frame = texts
        .iter()
        .find(|t| t.contains("/api/call/status"))
        .expect("expected /api/call/status WS frame");
    assert!(
        status_frame.starts_with(
            r#"{"http-method":"POST","path":"/api/call/status","data":{"audioMuted":true"#
        ),
        "WS RPC envelope key order must be http-method -> path -> data -> requestId, got: {status_frame}"
    );
    let auth_frame = texts
        .iter()
        .find(|t| t.contains("/api/call/authentication"))
        .expect("expected /api/call/authentication WS frame");
    assert!(
        auth_frame
            .starts_with(r#"{"http-method":"POST","path":"/api/call/authentication","data":"#),
        "auth WS RPC envelope key order must be http-method -> path -> data -> requestId, got: {auth_frame}"
    );
}

#[tokio::test]
async fn rest_posts_use_plain_application_json_content_type() {
    let cap = Arc::new(ParityCapture::default());
    let (addr, srv) = start_parity_server(Arc::clone(&cap)).await;
    let url = format!("http://{addr}/en-US/meeting/5543327?passcode=1234");
    let (client, _rx) = CmsClient::join(&url, "Tester").await.unwrap();
    client.leave().await.unwrap();
    srv.abort();

    let reqs = cap.requests.lock().await;
    for path in ["/api/lookup", "/api/clientAuditLog", "/api/join"] {
        let req = reqs
            .iter()
            .find(|(m, p, _, _)| m == "POST" && p == path)
            .unwrap_or_else(|| panic!("missing POST {path}"));
        assert_eq!(
            find_header(&req.2, "content-type"),
            Some("application/json"),
            "POST {path} must use Content-Type: application/json"
        );
    }
}

#[tokio::test]
async fn leave_falls_back_to_http_calls_leave_when_ws_is_disconnected() {
    let cap = Arc::new(ParityCapture::default());
    cap.drop_ws_after_auth.store(true, Ordering::SeqCst);
    let (addr, srv) = start_parity_server(Arc::clone(&cap)).await;
    let url = format!("http://{addr}/en-US/meeting/5543327?passcode=1234");
    let (client, _rx) = CmsClient::join(&url, "Tester").await.unwrap();
    // Give the server WS task a moment to close the socket so WS session/end fails.
    tokio::time::sleep(Duration::from_millis(80)).await;
    client.leave().await.unwrap();
    srv.abort();

    let reqs = cap.requests.lock().await;
    let http_leave = reqs
        .iter()
        .find(|(m, p, _, _)| m == "POST" && p == "/api/calls/leave")
        .expect("expected HTTP POST /api/calls/leave fallback when WS is disconnected");
    assert_eq!(http_leave.3, "");
    assert_eq!(find_header(&http_leave.2, "content-length"), Some("0"));
    assert_eq!(find_header(&http_leave.2, "sec-fetch-mode"), Some("cors"));
    assert_eq!(
        find_header(&http_leave.2, "sec-fetch-site"),
        Some("same-origin")
    );
    assert_eq!(find_header(&http_leave.2, "sec-fetch-dest"), Some("empty"));
}

#[tokio::test]
async fn probe_fetches_branding_strings_and_merges_rotated_cookies() {
    let cap = Arc::new(ParityCapture::default());
    let (addr, srv) = start_parity_server(Arc::clone(&cap)).await;
    let url = format!("http://{addr}/en-US/meeting/5543327?passcode=1234");
    let probe = CmsClient::probe(&url).await.unwrap();
    assert!(probe.configuration_reachable);
    let (client, _rx) = CmsClient::join(&url, "Tester").await.unwrap();
    client.leave().await.unwrap();
    srv.abort();

    let reqs = cap.requests.lock().await;
    let paths: Vec<&str> = reqs.iter().map(|(_, p, _, _)| p.as_str()).collect();
    assert!(
        paths.windows(4).any(|w| {
            w == [
                "/en-US/meeting/5543327",
                "/branding/strings.json",
                "/branding/en-us.json",
                "/api/configuration",
            ]
        }),
        "expected landing -> /branding/strings.json -> /branding/en-us.json -> /api/configuration, got: {paths:?}"
    );
    let cfg_req = reqs
        .iter()
        .find(|(_, p, _, _)| p == "/api/configuration")
        .unwrap();
    assert_eq!(
        find_header(&cfg_req.2, "cookie"),
        Some("CMSINITIAL=brand-3"),
        "GET /api/configuration must carry rotated CMSINITIAL cookie from /branding/*.json"
    );
}

#[tokio::test]
async fn send_stream_size_hint_and_candidates_and_mock_server_parity() {
    let mock = crate::MockCmsServer::start(crate::MockCmsConfig {
        expected_numeric_id: Some("5543327".into()),
        expected_passcode: Some("9850559056".into()),
        ..Default::default()
    })
    .await;
    let url = mock.locale_meeting_url("en-US", "5543327", "9850559056");
    let probe = CmsClient::probe(&url).await.unwrap();
    assert!(probe.configuration_reachable);

    let (client, _rx) = CmsClient::join(&url, "Tester").await.unwrap();
    let hints = vec![CmsStreamSizeHint {
        purpose: CmsStreamPurpose::Main,
        width: 780,
        height: 493,
        no_go: Vec::new(),
    }];
    client.send_stream_size_hint(&hints).await.unwrap();
    client
        .send_ice_candidates(&[CmsIceCandidate {
            candidate: "candidate:1 1 udp 2122260223 127.0.0.1 50000 typ host".into(),
            sdp_mid: Some("0".into()),
            sdp_mline_index: Some(0),
            username_fragment: Some("ufrg".into()),
        }])
        .await
        .unwrap();
    client.leave().await.unwrap();

    let recorded_hints = mock.received_size_hints().await;
    assert_eq!(recorded_hints.len(), 1);
    assert_eq!(
        recorded_hints[0],
        json!({
            "streams": [{
                "purpose": "Main",
                "width": 780,
                "height": 493,
                "no_go": []
            }]
        })
    );
    assert_eq!(mock.received_candidates().await.len(), 1);
    assert_eq!(mock.received_http_leave_count().await, 0);
    assert!(
        mock.protocol_violations().await.is_empty(),
        "compliant Conflux client must incur zero mock CMS protocol violations: {:?}",
        mock.protocol_violations().await
    );
}

#[tokio::test]
async fn mock_cms_server_rejects_non_browser_ua_missing_content_length_bad_cookies_and_stale_selection()
 {
    use crate::mock_server::{MockCmsConfig, MockCmsServer};
    use futures_util::{SinkExt, StreamExt};
    use tokio_tungstenite::tungstenite::Message as WsMsg;
    use tokio_tungstenite::tungstenite::client::IntoClientRequest;
    use tokio_tungstenite::tungstenite::http::HeaderValue;

    let mock = MockCmsServer::start(MockCmsConfig {
        expected_numeric_id: Some("7770001".into()),
        expected_passcode: Some("123456".into()),
        ..Default::default()
    })
    .await;
    let base = format!("http://{}", mock.addr);

    // 1. Non-browser User-Agent (or missing UA) must be rejected with 400 Bad Request
    let bare_http = reqwest::Client::new();
    let r_no_ua = bare_http
        .get(format!("{base}/api/configuration"))
        .send()
        .await
        .unwrap();
    assert_eq!(r_no_ua.status(), reqwest::StatusCode::BAD_REQUEST);

    let r_conflux_ua = bare_http
        .get(format!("{base}/api/configuration"))
        .header(reqwest::header::USER_AGENT, "Conflux/0.1.0")
        .send()
        .await
        .unwrap();
    assert_eq!(r_conflux_ua.status(), reqwest::StatusCode::BAD_REQUEST);

    // 2. POST /api/eltaninauth without Content-Length must be rejected with 411 Length Required
    {
        use tokio::io::{AsyncReadExt, AsyncWriteExt};
        let mut tcp = tokio::net::TcpStream::connect(mock.addr).await.unwrap();
        let req = format!(
            "POST /api/eltaninauth HTTP/1.1\r\nHost: {}\r\nUser-Agent: {}\r\nTransfer-Encoding: chunked\r\nConnection: close\r\n\r\n0\r\n\r\n",
            mock.addr,
            conflux_common::BROWSER_USER_AGENT
        );
        tcp.write_all(req.as_bytes()).await.unwrap();
        let mut resp_buf = Vec::new();
        tcp.read_to_end(&mut resp_buf).await.unwrap();
        let resp_str = String::from_utf8_lossy(&resp_buf);
        assert!(
            resp_str.starts_with("HTTP/1.1 411 "),
            "expected 411 Length Required for /api/eltaninauth without Content-Length, got: {resp_str}"
        );
    }
    let browser_http = reqwest::Client::builder()
        .user_agent(conflux_common::BROWSER_USER_AGENT)
        .build()
        .unwrap();

    // 3. POST /api/join with non-browser body userAgent must be rejected with 400
    let r_bad_join = browser_http
        .post(format!("{base}/api/join"))
        .json(&json!({
            "numericId": "7770001",
            "passcode": "123456",
            "trace": false,
            "displayName": "BadClient",
            "userAgent": "conflux-rust"
        }))
        .send()
        .await
        .unwrap();
    assert_eq!(r_bad_join.status(), reqwest::StatusCode::BAD_REQUEST);

    // 4. /websockify/ upgrade with malformed Set-Cookie attributes or duplicate CMSINITIAL -> 400
    let ws_url = format!("ws://{}/websockify/", mock.addr);
    let mut bad_cookie_req = ws_url.as_str().into_client_request().unwrap();
    bad_cookie_req.headers_mut().insert(
        "User-Agent",
        HeaderValue::from_static(conflux_common::BROWSER_USER_AGENT),
    );
    bad_cookie_req.headers_mut().insert(
        "Cookie",
        HeaderValue::from_static("CMSINITIAL=aaa; Path=/; HttpOnly"),
    );
    assert!(
        tokio_tungstenite::connect_async(bad_cookie_req)
            .await
            .is_err(),
        "malformed Cookie with Set-Cookie attributes must be rejected on /websockify/"
    );

    let mut dup_cookie_req = ws_url.as_str().into_client_request().unwrap();
    dup_cookie_req.headers_mut().insert(
        "User-Agent",
        HeaderValue::from_static(conflux_common::BROWSER_USER_AGENT),
    );
    dup_cookie_req.headers_mut().insert(
        "Cookie",
        HeaderValue::from_static("CMSINITIAL=old; CMSINITIAL=new"),
    );
    assert!(
        tokio_tungstenite::connect_async(dup_cookie_req)
            .await
            .is_err(),
        "duplicate CMSINITIAL cookie must be rejected on /websockify/"
    );

    // 5. Valid HTTP join + valid WS auth, then test stale stream selection (500),
    //    camelCase noGo (400), and non-monotonic SDP o= version (400).
    let join_ok: Value = browser_http
        .post(format!("{base}/api/join"))
        .json(&json!({
            "numericId": "7770001",
            "passcode": "123456",
            "trace": false,
            "displayName": "BrowserTester",
            "userAgent": "Chrome"
        }))
        .send()
        .await
        .unwrap()
        .json()
        .await
        .unwrap();
    let jwt = join_ok["jwt"].as_str().unwrap();

    let mut ok_ws_req = ws_url.as_str().into_client_request().unwrap();
    ok_ws_req.headers_mut().insert(
        "User-Agent",
        HeaderValue::from_static(conflux_common::BROWSER_USER_AGENT),
    );
    let (mut ws, _) = tokio_tungstenite::connect_async(ok_ws_req).await.unwrap();

    async fn send_rpc_and_wait(
        ws: &mut tokio_tungstenite::WebSocketStream<
            tokio_tungstenite::MaybeTlsStream<tokio::net::TcpStream>,
        >,
        id: u64,
        path: &str,
        data: Value,
    ) -> u64 {
        let msg = json!({
            "http-method": "POST",
            "path": path,
            "data": data,
            "requestId": id
        })
        .to_string();
        ws.send(WsMsg::Text(msg.into())).await.unwrap();
        while let Some(Ok(frame)) = ws.next().await {
            if let WsMsg::Text(t) = frame
                && let Ok(v) = serde_json::from_str::<Value>(&t)
                && v.get("requestId").and_then(Value::as_u64) == Some(id)
                && v.get("status").is_some()
            {
                return v["status"].as_u64().unwrap();
            }
        }
        panic!("WS closed before response for {path}");
    }

    assert_eq!(
        send_rpc_and_wait(
            &mut ws,
            1,
            "/api/call/authentication",
            json!({ "jwt": jwt })
        )
        .await,
        200
    );

    // 5a. Stale stream selection BEFORE /api/call/streams/advertisement -> 500
    assert_eq!(
        send_rpc_and_wait(
            &mut ws,
            2,
            "/api/call/streams/selection",
            json!({ "streams": [{ "purpose": "Main", "no_go": [] }] })
        )
        .await,
        500
    );

    // 5b. Initial offer (o= version 2) -> 200 (also pushes advertisement)
    let offer_v2 = "v=0\r\no=- 12345 2 IN IP4 127.0.0.1\r\ns=-\r\nt=0 0\r\nm=audio 9 UDP/TLS/RTP/SAVPF 111\r\n";
    assert_eq!(
        send_rpc_and_wait(
            &mut ws,
            3,
            "/api/call/description/offer",
            json!({ "SDP": offer_v2, "candidates": [], "streams": [] })
        )
        .await,
        200
    );

    // 5c. Non-monotonic re-offer (same o= version 2) -> 400
    assert_eq!(
        send_rpc_and_wait(
            &mut ws,
            4,
            "/api/call/description/offer",
            json!({ "SDP": offer_v2, "candidates": [], "streams": [] })
        )
        .await,
        400
    );

    // 5d. CamelCase "noGo" in stream selection after advertisement -> 400
    assert_eq!(
        send_rpc_and_wait(
            &mut ws,
            5,
            "/api/call/streams/selection",
            json!({ "streams": [{ "purpose": "Main", "noGo": [] }] })
        )
        .await,
        400
    );

    // 5e. Proper snake_case "no_go" after advertisement -> 200
    assert_eq!(
        send_rpc_and_wait(
            &mut ws,
            6,
            "/api/call/streams/selection",
            json!({ "streams": [{ "purpose": "Main", "no_go": [] }] })
        )
        .await,
        200
    );
}
