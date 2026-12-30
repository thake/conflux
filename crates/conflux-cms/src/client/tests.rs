use super::*;
use axum::extract::State;
use axum::extract::ws::{Message as AxumWsMsg, WebSocketUpgrade};
use axum::http::{HeaderMap, StatusCode};
use axum::response::IntoResponse;
use axum::routing::{get, post};
use axum::{Json, Router};
use base64::Engine;

type CapturedHttpReq = (String, String, Vec<(String, String)>, Option<String>);

#[derive(Default)]
struct CapturedCmsWire {
    requests: Mutex<Vec<CapturedHttpReq>>,
    ws_upgrade_headers: Mutex<Vec<(String, String)>>,
    ws_c2s_texts: Mutex<Vec<String>>,
    ws_close_code: Mutex<Option<u16>>,
}

fn headers_to_vec(headers: &HeaderMap) -> Vec<(String, String)> {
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

fn header_val<'a>(headers: &'a [(String, String)], name: &str) -> Option<&'a str> {
    headers
        .iter()
        .find(|(k, _)| k.eq_ignore_ascii_case(name))
        .map(|(_, v)| v.as_str())
}

#[tokio::test]
async fn cms_client_aligns_http_ws_headers_key_order_cookie_priming_and_close_frame_with_chrome() {
    let cap = Arc::new(CapturedCmsWire::default());
    let cap_router = Arc::clone(&cap);

    let fake_jwt_payload = base64::engine::general_purpose::URL_SAFE_NO_PAD
        .encode(r#"{"callGuid":"call-1","participantGuid":"part-1"}"#);
    let fake_jwt = format!("eyJhbGciOiJub25lIn0.{fake_jwt_payload}.sig");
    let jwt_for_join = fake_jwt.clone();

    let app = Router::new()
        .route(
            "/{locale}/meeting/{id}",
            get(|State(c): State<Arc<CapturedCmsWire>>, h: HeaderMap| async move {
                c.requests.lock().await.push((
                    "GET".into(),
                    "/en-US/meeting/5543327".into(),
                    headers_to_vec(&h),
                    None,
                ));
                (
                    StatusCode::OK,
                    [
                        ("set-cookie", "Path=/"),
                        ("set-cookie", "CMSINITIAL=sess-prime-1; Path=/; HttpOnly"),
                    ],
                    "<html></html>",
                )
            }),
        )
        .route(
            "/api/configuration",
            get(|State(c): State<Arc<CapturedCmsWire>>, h: HeaderMap| async move {
                c.requests.lock().await.push((
                    "GET".into(),
                    "/api/configuration".into(),
                    headers_to_vec(&h),
                    None,
                ));
                (StatusCode::OK, r#"{"serverVersion":"3.9","guestAccess":true}"#)
            }),
        )
        .route(
            "/api/lookup",
            post(|State(c): State<Arc<CapturedCmsWire>>, h: HeaderMap, body: String| async move {
                c.requests.lock().await.push((
                    "POST".into(),
                    "/api/lookup".into(),
                    headers_to_vec(&h),
                    Some(body),
                ));
                (
                    StatusCode::OK,
                    [("set-cookie", "CMSINITIAL=sess-prime-2; Path=/; HttpOnly")],
                    Json(json!({ "name": "Test Meeting" })),
                )
            }),
        )
        .route(
            "/api/clientAuditLog",
            post(|State(c): State<Arc<CapturedCmsWire>>, h: HeaderMap, body: String| async move {
                c.requests.lock().await.push((
                    "POST".into(),
                    "/api/clientAuditLog".into(),
                    headers_to_vec(&h),
                    Some(body),
                ));
                StatusCode::OK
            }),
        )
        .route(
            "/api/join",
            post(
                move |State(c): State<Arc<CapturedCmsWire>>, h: HeaderMap, body: String| {
                    let jwt = jwt_for_join.clone();
                    async move {
                        c.requests.lock().await.push((
                            "POST".into(),
                            "/api/join".into(),
                            headers_to_vec(&h),
                            Some(body),
                        ));
                        (
                            StatusCode::OK,
                            [("set-cookie", "CMSINITIAL=sess-join-3; Path=/; HttpOnly")],
                            Json(json!({ "jwt": jwt, "turnServers": [] })),
                        )
                    }
                },
            ),
        )
        .route(
            "/api/eltaninauth",
            post(|State(c): State<Arc<CapturedCmsWire>>, h: HeaderMap, body: String| async move {
                c.requests.lock().await.push((
                    "POST".into(),
                    "/api/eltaninauth".into(),
                    headers_to_vec(&h),
                    Some(body),
                ));
                StatusCode::OK
            }),
        )
        .route(
            "/websockify/",
            get(
                |State(c): State<Arc<CapturedCmsWire>>, h: HeaderMap, ws: WebSocketUpgrade| async move {
                    *c.ws_upgrade_headers.lock().await = headers_to_vec(&h);
                    ws.on_upgrade(move |mut socket| async move {
                        while let Some(Ok(msg)) = socket.recv().await {
                            match msg {
                                AxumWsMsg::Text(txt) => {
                                    let s = txt.to_string();
                                    c.ws_c2s_texts.lock().await.push(s.clone());
                                    if let Ok(v) = serde_json::from_str::<Value>(&s)
                                        && let Some(id) = v.get("requestId").and_then(Value::as_u64)
                                    {
                                        let resp = format!(r#"{{"requestId":{id},"status":200}}"#);
                                        let _ = socket.send(AxumWsMsg::Text(resp.into())).await;
                                    }
                                }
                                AxumWsMsg::Close(frame) => {
                                    // Empty RFC 6455 Close frame maps to WebSocket closeCode 1005.
                                    *c.ws_close_code.lock().await =
                                        Some(frame.map(|f| f.code).unwrap_or(1005));
                                    let _ = socket.send(AxumWsMsg::Close(None)).await;
                                    break;
                                }
                                _ => {}
                            }
                        }
                    })
                    .into_response()
                },
            ),
        )
        .with_state(cap_router);

    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let addr = listener.local_addr().unwrap();
    let srv = tokio::spawn(async move {
        let _ = axum::serve(listener, app).await;
    });

    let url = format!("http://{addr}/en-US/meeting/5543327?passcode=9850559056");
    let probe = CmsClient::probe(&url).await.expect("CMS probe");
    assert!(probe.configuration_reachable);

    let (client, _rx) = CmsClient::join(&url, "Alex Weber").await.expect("CMS join");
    // Duplicate identical media status should only emit ONE RPC frame.
    client.set_media_status(false, false, false).await.unwrap();
    client.set_media_status(false, false, false).await.unwrap();
    // Stream selection must prefer `Default` even when `Speaker only` appears first in layouts,
    // and serialize snake_case `no_go` (not `noGo`) in Cisco SPA key order.
    let sel = build_default_stream_selection(
        &[CmsStreamAdvertisement {
            purpose: CmsStreamPurpose::Main,
            audio_stream_identifier: Some("0".into()),
            video_stream_identifier: Some("1".into()),
            layouts: vec!["Speaker only".into(), "Default".into()],
            source_width: None,
            source_height: None,
        }],
        true,
        true,
        false,
    );
    client.send_stream_selection(&sel).await.unwrap();
    client
        .send_offer(
            "v=0\r\n",
            &[CmsIceCandidate {
                candidate: "candidate:1 1 udp 2122260223 192.0.2.1 50000 typ host".into(),
                sdp_mid: Some("0".into()),
                sdp_mline_index: Some(0),
                username_fragment: Some("ufrg".into()),
            }],
            &[CmsOfferStream {
                purpose: CmsStreamPurpose::Main,
                audio_stream_identifier: Some("0".into()),
                video_stream_identifier: Some("1".into()),
            }],
        )
        .await
        .unwrap();
    client.leave().await.unwrap();
    tokio::time::sleep(Duration::from_millis(80)).await;
    srv.abort();

    let reqs = cap.requests.lock().await;
    // Exact SPA REST sequence without duplicate landing GET:
    // landing -> /api/configuration -> /api/lookup -> /api/clientAuditLog (join) -> /api/join -> /api/eltaninauth -> /api/clientAuditLog (leave)
    let paths: Vec<&str> = reqs.iter().map(|(_, p, _, _)| p.as_str()).collect();
    assert_eq!(
        paths,
        vec![
            "/en-US/meeting/5543327",
            "/api/configuration",
            "/api/lookup",
            "/api/clientAuditLog",
            "/api/join",
            "/api/eltaninauth",
            "/api/clientAuditLog",
        ],
        "unexpected CMS REST lifecycle order: {paths:?}"
    );
    assert!(
        header_val(&reqs[0].2, "accept")
            .unwrap_or("")
            .starts_with("text/html,"),
        "landing GET must send Chrome navigation Accept header"
    );
    assert_eq!(
        header_val(&reqs[0].2, "upgrade-insecure-requests"),
        Some("1")
    );
    assert_eq!(header_val(&reqs[0].2, "sec-fetch-mode"), Some("navigate"));
    assert!(
        header_val(&reqs[1].2, "cookie")
            .unwrap_or("")
            .contains("CMSINITIAL=sess-prime-1"),
        "GET /api/configuration must carry primed CMSINITIAL cookie"
    );
    assert_eq!(
        header_val(&reqs[1].2, "accept"),
        Some(CMS_API_ACCEPT),
        "GET /api/configuration must send Axios Accept header"
    );
    assert_eq!(header_val(&reqs[1].2, "sec-fetch-mode"), Some("cors"));
    assert!(header_val(&reqs[1].2, "referer").is_some());

    // POST /api/join carries Axios headers and SPA key order (trace before displayName)
    let join_req = reqs.iter().find(|(_, p, _, _)| p == "/api/join").unwrap();
    assert!(header_val(&join_req.2, "origin").is_some());
    assert!(header_val(&join_req.2, "referer").is_some());
    assert_eq!(header_val(&join_req.2, "accept"), Some(CMS_API_ACCEPT));
    assert_eq!(
        header_val(&join_req.2, "content-type"),
        Some(CMS_API_CONTENT_TYPE)
    );
    assert_eq!(header_val(&join_req.2, "sec-fetch-mode"), Some("cors"));
    let join_body = join_req.3.as_deref().unwrap();
    assert!(
        join_body.starts_with(r#"{"numericId":"5543327","passcode":"9850559056","trace":false,"displayName":"Alex Weber","userAgent":"Chrome"}"#),
        "POST /api/join must match Cisco Web Bridge 3 SPA field order: {join_body}"
    );
    assert!(!join_body.to_ascii_lowercase().contains("conflux"));

    // POST /api/eltaninauth carries Bearer JWT + explicit Content-Length: 0 + empty body
    let elt_req = reqs
        .iter()
        .find(|(_, p, _, _)| p == "/api/eltaninauth")
        .unwrap();
    assert!(
        header_val(&elt_req.2, "authorization")
            .unwrap_or("")
            .starts_with("Bearer ")
    );
    assert_eq!(
        header_val(&elt_req.2, "content-length"),
        Some("0"),
        "POST /api/eltaninauth must send explicit Content-Length: 0 to avoid HTTP 411"
    );
    assert_eq!(elt_req.3.as_deref(), Some(""));

    // POST /api/clientAuditLog emitted for both join call and leave call
    let audit_bodies: Vec<&str> = reqs
        .iter()
        .filter(|(_, p, _, _)| p == "/api/clientAuditLog")
        .filter_map(|(_, _, _, b)| b.as_deref())
        .collect();
    assert!(audit_bodies[0].contains("performed action of join call"));
    assert!(audit_bodies[1].contains("performed action of leave call"));

    // WebSocket upgrade carries full browser headers and deduplicated latest CMSINITIAL cookie
    let ws_hdrs = cap.ws_upgrade_headers.lock().await;
    assert_eq!(
        header_val(&ws_hdrs, "user-agent"),
        Some(conflux_common::BROWSER_USER_AGENT)
    );
    assert_eq!(
        header_val(&ws_hdrs, "accept-language"),
        Some(conflux_common::BROWSER_ACCEPT_LANGUAGE)
    );
    assert_eq!(header_val(&ws_hdrs, "pragma"), Some("no-cache"));
    assert_eq!(header_val(&ws_hdrs, "cache-control"), Some("no-cache"));
    let ws_cookie = header_val(&ws_hdrs, "cookie").unwrap_or("");
    assert_eq!(
        ws_cookie, "CMSINITIAL=sess-join-3",
        "WS Cookie must deduplicate rotated CMSINITIAL and exclude Path attributes: {ws_cookie}"
    );

    // WS JSON-RPC envelopes match Cisco SPA key order (`data` first, or `http-method` first when no data)
    let texts = cap.ws_c2s_texts.lock().await;
    assert!(
        texts
            .iter()
            .all(|t| t.starts_with(r#"{"data":"#) || t.starts_with(r#"{"http-method":"#)),
        "all CMS WS RPCs must match Cisco SPA key order: {texts:?}"
    );
    let status_calls: Vec<&String> = texts
        .iter()
        .filter(|t| t.contains("/api/call/status"))
        .collect();
    assert_eq!(
        status_calls.len(),
        1,
        "identical /api/call/status must be deduplicated"
    );
    assert!(
        status_calls[0]
            .contains(r#"{"audioMuted":false,"videoMuted":false,"extendedAudioMuted":false}"#),
        "status field order must match SPA: {}",
        status_calls[0]
    );
    let sel_frame = texts
        .iter()
        .find(|t| t.contains("/api/call/streams/selection"))
        .expect("stream selection frame");
    assert!(
        sel_frame.contains(r#""no_go":[]"#) && !sel_frame.contains(r#""noGo""#),
        "stream selection must use snake_case `no_go` and Default layout: {sel_frame}"
    );
    assert!(
        sel_frame.contains(r#""layout":"Default""#),
        "stream selection must default to `Default` layout: {sel_frame}"
    );
    let offer_frame = texts
        .iter()
        .find(|t| t.contains("/api/call/description/offer"))
        .expect("offer frame");
    assert!(
        offer_frame.contains(r#""sdpMid":"0","sdpMLineIndex":0,"usernameFragment":"ufrg""#),
        "offer candidates must preserve Chrome field order (sdpMid before sdpMLineIndex): {offer_frame}"
    );

    // Clean RFC 6455 empty Close frame (code 1005) matching Chrome `ws.close()`
    assert_eq!(*cap.ws_close_code.lock().await, Some(1005));
}

#[test]
fn cms_security_invariants_https_enforcement_event_debug_redaction_and_cookie_deletion() {
    // Non-loopback http:// CMS origin must be rejected; https:// and loopback http:// allowed
    assert!(ensure_https_or_loopback("http://cms.example.com").is_err());
    assert!(ensure_https_or_loopback("https://cms.example.com").is_ok());
    assert!(ensure_https_or_loopback("http://127.0.0.1:8443").is_ok());

    // CmsEvent Debug must redact JWTs and SDP ICE passwords
    let move_dbg = format!(
        "{:?}",
        CmsEvent::CallMove {
            jwt: "eyJ_SECRET_MOVE_JWT".into()
        }
    );
    assert!(!move_dbg.contains("SECRET_MOVE_JWT") && move_dbg.contains("REDACTED"));
    let sdp_dbg = format!(
        "{:?}",
        CmsEvent::RemoteSdpAnswer {
            sdp: "v=0\r\na=ice-pwd:TOP_SECRET_ICE_PWD\r\n".into()
        }
    );
    assert!(!sdp_dbg.contains("TOP_SECRET_ICE_PWD"));

    // merge_set_cookies must delete expired cookies (Max-Age=0) and deduplicate rotated values
    let mut jar = Vec::new();
    let mut h1 = reqwest::header::HeaderMap::new();
    h1.append(
        reqwest::header::SET_COOKIE,
        "CMSINITIAL=v1; Path=/; HttpOnly".parse().unwrap(),
    );
    h1.append(
        reqwest::header::SET_COOKIE,
        "EXTRA=keep; Path=/".parse().unwrap(),
    );
    merge_set_cookies(&mut jar, &h1);
    assert_eq!(
        format_cookie_header(&jar).as_deref(),
        Some("CMSINITIAL=v1; EXTRA=keep")
    );

    let mut h2 = reqwest::header::HeaderMap::new();
    h2.append(
        reqwest::header::SET_COOKIE,
        "CMSINITIAL=v2; Path=/".parse().unwrap(),
    );
    h2.append(
        reqwest::header::SET_COOKIE,
        "EXTRA=gone; Max-Age=0; Path=/".parse().unwrap(),
    );
    merge_set_cookies(&mut jar, &h2);
    assert_eq!(format_cookie_header(&jar).as_deref(), Some("CMSINITIAL=v2"));
}

#[tokio::test]
async fn cms_http_error_sanitization_strips_secret_query_and_enforces_body_cap() {
    use tokio::io::{AsyncReadExt, AsyncWriteExt};
    use tokio::net::TcpListener;

    // 1. Force a transport error on a URL containing sensitive passcode/JWT query params
    let closed_listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let unused_port = closed_listener.local_addr().unwrap().port();
    drop(closed_listener);

    let secret_url = format!(
        "http://127.0.0.1:{unused_port}/api/join?passcode=SUPER_SECRET_PIN_999&jwt=eyJ_SECRET_TOKEN"
    );
    let http = reqwest::Client::new();
    let err = http
        .get(&secret_url)
        .send()
        .await
        .map_err(|e| CmsError::Http(format!("CMS request failed: {}", e.without_url())))
        .expect_err("connecting to closed port must fail");
    let msg = err.to_string();
    assert!(
        !msg.contains("SUPER_SECRET_PIN_999") && !msg.contains("eyJ_SECRET_TOKEN"),
        "CMS HTTP error must strip query secrets via without_url(), got: {msg}"
    );

    // 2. Verify read_cms_text_limited rejects oversized HTTP responses
    let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let port = listener.local_addr().unwrap().port();
    let srv = tokio::spawn(async move {
        let (mut sock, _) = listener.accept().await.unwrap();
        let mut req = [0u8; 512];
        let _ = sock.read(&mut req).await;
        let body = "x".repeat(256);
        let resp = format!(
            "HTTP/1.1 200 OK\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{}",
            body.len(),
            body
        );
        let _ = sock.write_all(resp.as_bytes()).await;
    });
    let resp = http
        .get(format!("http://127.0.0.1:{port}/api/test"))
        .send()
        .await
        .unwrap();
    let cap_err = read_cms_text_limited(resp, 64)
        .await
        .expect_err("oversized CMS body must fail");
    assert!(cap_err.to_string().contains("64-byte safety limit"));
    srv.await.unwrap();
}

#[test]
fn cms_provider_owns_custom_scheme_case_insensitively() {
    use conflux_core::protocol::MeetingProvider;
    let p = crate::CmsProvider;
    assert!(p.owns_custom_scheme("cms://cms.example.com/meeting/123"));
    assert!(p.owns_custom_scheme("Cms://cms.example.com/meeting/123"));
    assert!(!p.owns_custom_scheme("https://cms.example.com/meeting/123"));
}

#[tokio::test]
async fn cms_error_from_reqwest_strips_url_secrets() {
    use tokio::net::TcpListener;

    let closed_listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let unused_port = closed_listener.local_addr().unwrap().port();
    drop(closed_listener);

    let secret_url = format!(
        "http://127.0.0.1:{unused_port}/api/join?passcode=FROM_REQWEST_PIN&secret=FROM_REQWEST_SECRET"
    );
    let req_err = reqwest::Client::new()
        .get(&secret_url)
        .send()
        .await
        .expect_err("connecting to closed port must fail");
    let cms_err = CmsError::from(req_err);
    let msg = cms_err.to_string();
    assert!(
        !msg.contains("FROM_REQWEST_PIN") && !msg.contains("FROM_REQWEST_SECRET"),
        "From<reqwest::Error> for CmsError leaked query secrets: {msg}"
    );
}

#[tokio::test]
async fn regression_cms_connect_ws_malformed_url_redacts_userinfo_secret() {
    let err = crate::client::transport::connect_ws(
        "ws://user:SECRET_PW@bad host/websockify/?token=TOK123",
        "https://cms.example.com",
        None,
    )
    .await
    .expect_err("malformed WS URL must fail");
    let msg = err.to_string();
    assert!(
        !msg.contains("SECRET_PW") && !msg.contains("TOK123"),
        "CMS WS error leaked userinfo or token secret: {msg}"
    );
}
