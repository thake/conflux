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
            "/",
            get(|State(c): State<Arc<CapturedCmsWire>>, h: HeaderMap| async move {
                c.requests
                    .lock()
                    .await
                    .push(("GET".into(), "/".into(), headers_to_vec(&h), None));
                (
                    StatusCode::OK,
                    [("set-cookie", "CMSINITIAL=sess-prime-1; Path=/; HttpOnly")],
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
                        (StatusCode::OK, Json(json!({ "jwt": jwt, "turnServers": [] })))
                    }
                },
            ),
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
                                    *c.ws_close_code.lock().await =
                                        frame.map(|f| f.code).or(Some(1000));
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
    client.set_media_status(false, false, true).await.unwrap();
    client.set_media_status(false, false, true).await.unwrap();
    client.leave().await.unwrap();
    tokio::time::sleep(Duration::from_millis(80)).await;
    srv.abort();

    let reqs = cap.requests.lock().await;
    // Probe primed GET / BEFORE GET /api/configuration
    assert_eq!(reqs[0].1, "/");
    assert_eq!(reqs[1].1, "/api/configuration");
    assert!(
        header_val(&reqs[0].2, "accept")
            .unwrap_or("")
            .starts_with("text/html,"),
        "GET / must send Chrome navigation Accept header"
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
    assert_eq!(header_val(&reqs[1].2, "sec-fetch-mode"), Some("cors"));
    assert!(header_val(&reqs[1].2, "referer").is_some());

    // POST /api/join carries Origin, Referer, Sec-Fetch-*, spaced Accept-Encoding, and browser key order
    let join_req = reqs.iter().find(|(_, p, _, _)| p == "/api/join").unwrap();
    assert!(header_val(&join_req.2, "origin").is_some());
    assert!(header_val(&join_req.2, "referer").is_some());
    assert_eq!(header_val(&join_req.2, "sec-fetch-mode"), Some("cors"));
    assert_eq!(
        header_val(&join_req.2, "accept-encoding"),
        Some(conflux_common::BROWSER_ACCEPT_ENCODING)
    );
    let join_body = join_req.3.as_deref().unwrap();
    assert!(
        join_body.starts_with(r#"{"numericId":"#),
        "POST /api/join must preserve browser field order: {join_body}"
    );
    assert!(!join_body.to_ascii_lowercase().contains("conflux"));

    // WebSocket upgrade carries full browser headers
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
    assert!(
        header_val(&ws_hdrs, "cookie")
            .unwrap_or("")
            .contains("CMSINITIAL=")
    );

    // WS JSON-RPC envelopes put requestId first (JS insertion order) & deduplicate /api/call/status
    let texts = cap.ws_c2s_texts.lock().await;
    assert!(
        texts.iter().all(|t| t.starts_with(r#"{"requestId":"#)),
        "all CMS WS RPCs must serialize requestId first: {texts:?}"
    );
    let status_calls = texts
        .iter()
        .filter(|t| t.contains("/api/call/status"))
        .count();
    assert_eq!(
        status_calls, 1,
        "identical /api/call/status must be deduplicated"
    );

    // Clean RFC 6455 Close(1000) frame sent on leave
    assert_eq!(*cap.ws_close_code.lock().await, Some(1000));
}
