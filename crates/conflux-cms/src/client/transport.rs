use super::*;
use std::collections::hash_map::DefaultHasher;
use std::hash::{Hash, Hasher};
use std::sync::OnceLock;

pub(super) type WsStream = tokio_tungstenite::WebSocketStream<
    tokio_tungstenite::MaybeTlsStream<conflux_common::proxy::ProxyStream>,
>;

/// Axios `Accept` header sent by Cisco Meeting Server Web Bridge 3 SPA on `/api/*` requests.
pub(super) const CMS_API_ACCEPT: &str = "application/json, text/plain, */*";
/// Axios `Content-Type` header sent by Cisco Meeting Server Web Bridge 3 SPA on JSON `POST /api/*`.
pub(super) const CMS_API_CONTENT_TYPE: &str = "application/json;charset=UTF-8";
/// Hard cap on CMS REST response body reads (2 MiB).
pub(super) const MAX_CMS_BODY_BYTES: usize = 2 * 1024 * 1024;

struct CachedProbeEntry {
    origin: String,
    entry_hash: u64,
    cached_at: std::time::Instant,
    http: reqwest::Client,
    cookies: Vec<(String, String)>,
}

fn probe_cache() -> &'static std::sync::Mutex<Vec<CachedProbeEntry>> {
    static CACHE: OnceLock<std::sync::Mutex<Vec<CachedProbeEntry>>> = OnceLock::new();
    CACHE.get_or_init(|| std::sync::Mutex::new(Vec::new()))
}

fn hash_entry_path(entry_path: &str) -> u64 {
    let mut h = DefaultHasher::new();
    entry_path.hash(&mut h);
    h.finish()
}

pub(super) fn ensure_https_or_loopback(origin: &str) -> Result<()> {
    let parsed = url::Url::parse(origin)
        .map_err(|e| CmsError::InvalidUrl(format!("invalid CMS origin: {e}")))?;
    let host = parsed.host_str().unwrap_or("");
    let is_loopback = host.eq_ignore_ascii_case("localhost")
        || host == "127.0.0.1"
        || host == "::1"
        || host == "[::1]";
    if parsed.scheme() != "https" && !is_loopback {
        return Err(CmsError::InvalidUrl(
            "refusing to transmit CMS credentials or JWT over non-HTTPS origin".into(),
        ));
    }
    Ok(())
}

pub(super) async fn read_cms_text_limited(
    mut resp: reqwest::Response,
    max_bytes: usize,
) -> Result<String> {
    let mut buf = Vec::with_capacity(4096);
    while let Some(chunk) = resp.chunk().await.map_err(|e| {
        CmsError::Http(format!(
            "reading CMS response body failed: {}",
            e.without_url()
        ))
    })? {
        if buf.len().saturating_add(chunk.len()) > max_bytes {
            return Err(CmsError::Http(format!(
                "CMS HTTP response exceeded {max_bytes}-byte safety limit"
            )));
        }
        buf.extend_from_slice(&chunk);
    }
    Ok(String::from_utf8_lossy(&buf).into_owned())
}

pub(super) fn cache_probed_session(
    parsed: &CmsMeetingUrl,
    http: reqwest::Client,
    cookies: Vec<(String, String)>,
) {
    if let Ok(mut guard) = probe_cache().lock() {
        let now = std::time::Instant::now();
        let entry_hash = hash_entry_path(&parsed.entry_path);
        guard.retain(|e| {
            now.duration_since(e.cached_at) < Duration::from_secs(30)
                && !(e.origin == parsed.origin && e.entry_hash == entry_hash)
        });
        if guard.len() >= 4 {
            guard.remove(0);
        }
        guard.push(CachedProbeEntry {
            origin: parsed.origin.clone(),
            entry_hash,
            cached_at: now,
            http,
            cookies,
        });
    }
}

pub(super) fn take_cached_probe_session(
    parsed: &CmsMeetingUrl,
) -> Option<(reqwest::Client, Vec<(String, String)>)> {
    let mut guard = probe_cache().lock().ok()?;
    let now = std::time::Instant::now();
    guard.retain(|e| now.duration_since(e.cached_at) < Duration::from_secs(30));
    let entry_hash = hash_entry_path(&parsed.entry_path);
    let pos = guard
        .iter()
        .position(|e| e.origin == parsed.origin && e.entry_hash == entry_hash)?;
    let item = guard.remove(pos);
    Some((item.http, item.cookies))
}

/// Parses `Set-Cookie` headers into an ordered `(name, value)` jar, overwriting existing names
/// in-place so rotated cookies like `CMSINITIAL` are never duplicated on `/websockify/`, and
/// removing cookies cleared via `Max-Age=0` or an empty value.
pub(super) fn merge_set_cookies(
    jar: &mut Vec<(String, String)>,
    headers: &reqwest::header::HeaderMap,
) {
    for val in headers.get_all(reqwest::header::SET_COOKIE) {
        let Ok(raw) = val.to_str() else {
            continue;
        };
        let mut attrs = raw.split(';').map(str::trim);
        let Some(first) = attrs.next() else {
            continue;
        };
        let Some((name, value)) = first.split_once('=') else {
            continue;
        };
        let name = name.trim();
        let value = value.trim();
        if name.is_empty()
            || matches!(
                name.to_ascii_lowercase().as_str(),
                "path" | "domain" | "expires" | "max-age" | "samesite" | "secure" | "httponly"
            )
        {
            continue;
        }
        let expired = value.is_empty()
            || attrs.any(|a| {
                a.split_once('=').is_some_and(|(k, v)| {
                    k.trim().eq_ignore_ascii_case("max-age")
                        && v.trim().parse::<i64>().is_ok_and(|n| n <= 0)
                })
            });
        if expired {
            jar.retain(|(k, _)| k != name);
        } else if let Some((_, existing_val)) = jar.iter_mut().find(|(k, _)| k == name) {
            *existing_val = value.to_string();
        } else {
            jar.push((name.to_string(), value.to_string()));
        }
    }
}

pub(super) fn format_cookie_header(jar: &[(String, String)]) -> Option<String> {
    if jar.is_empty() {
        None
    } else {
        Some(
            jar.iter()
                .map(|(k, v)| format!("{k}={v}"))
                .collect::<Vec<_>>()
                .join("; "),
        )
    }
}

pub(super) fn build_http_client() -> Result<reqwest::Client> {
    let mut default_headers = reqwest::header::HeaderMap::new();
    default_headers.insert(
        reqwest::header::ACCEPT_LANGUAGE,
        reqwest::header::HeaderValue::from_static(conflux_common::BROWSER_ACCEPT_LANGUAGE),
    );
    default_headers.insert(
        "sec-ch-ua",
        reqwest::header::HeaderValue::from_static(conflux_common::BROWSER_SEC_CH_UA),
    );
    default_headers.insert(
        "sec-ch-ua-mobile",
        reqwest::header::HeaderValue::from_static(conflux_common::BROWSER_SEC_CH_UA_MOBILE),
    );
    default_headers.insert(
        "sec-ch-ua-platform",
        reqwest::header::HeaderValue::from_static(conflux_common::BROWSER_SEC_CH_UA_PLATFORM_LINUX),
    );
    let redirect_policy = reqwest::redirect::Policy::custom(|attempt| {
        if attempt.previous().len() >= 10 {
            return attempt.error("too many redirects");
        }
        if let Some(prev) = attempt.previous().last() {
            if prev.scheme() == "https" && attempt.url().scheme() != "https" {
                return attempt.error("refusing https -> http redirect downgrade");
            }
            if prev.path().starts_with("/api/") && prev.origin() != attempt.url().origin() {
                return attempt.error("refusing cross-origin redirect on CMS /api/ endpoint");
            }
        }
        attempt.follow()
    });
    reqwest::Client::builder()
        .http1_title_case_headers()
        .cookie_store(true)
        .redirect(redirect_policy)
        .connect_timeout(Duration::from_secs(10))
        .timeout(Duration::from_secs(15))
        .tcp_keepalive(Some(Duration::from_secs(30)))
        .default_headers(default_headers)
        .user_agent(conflux_common::BROWSER_USER_AGENT)
        .build()
        .map_err(|e| CmsError::Http(format!("failed to build HTTP client: {e}")))
}

pub(super) async fn prime_landing_cookie(
    http: &reqwest::Client,
    parsed: &CmsMeetingUrl,
) -> Vec<(String, String)> {
    let mut jar = Vec::new();
    let target_url = if parsed.entry_path.starts_with('/') {
        format!("{}{}", parsed.origin, parsed.entry_path)
    } else {
        format!("{}/{}", parsed.origin, parsed.entry_path)
    };
    let Ok(landing) = http
        .get(&target_url)
        .header(reqwest::header::ACCEPT, conflux_common::BROWSER_ACCEPT_HTML)
        .header("Upgrade-Insecure-Requests", "1")
        .header("Sec-Fetch-Site", "none")
        .header("Sec-Fetch-Mode", "navigate")
        .header("Sec-Fetch-User", "?1")
        .header("Sec-Fetch-Dest", "document")
        .timeout(Duration::from_secs(8))
        .send()
        .await
    else {
        return jar;
    };
    merge_set_cookies(&mut jar, landing.headers());
    jar
}

pub(super) async fn post_client_audit_log(
    http: &reqwest::Client,
    origin: &str,
    message: &str,
    timeout: Duration,
) -> Option<reqwest::header::HeaderMap> {
    #[derive(Serialize)]
    struct AuditLogBody<'a> {
        level: &'a str,
        message: &'a str,
    }
    let body = serde_json::to_string(&AuditLogBody {
        level: "info",
        message,
    })
    .ok()?;
    let referer = format!("{origin}/");
    let resp = http
        .post(format!("{origin}/api/clientAuditLog"))
        .header(reqwest::header::ACCEPT, CMS_API_ACCEPT)
        .header(reqwest::header::CONTENT_TYPE, CMS_API_CONTENT_TYPE)
        .header(reqwest::header::ORIGIN, origin)
        .header(reqwest::header::REFERER, &referer)
        .header("Sec-Fetch-Site", "same-origin")
        .header("Sec-Fetch-Mode", "cors")
        .header("Sec-Fetch-Dest", "empty")
        .timeout(timeout)
        .body(body)
        .send()
        .await
        .ok()?;
    Some(resp.headers().clone())
}

pub(super) fn decode_configuration(raw: &str) -> Option<CmsConfiguration> {
    let trimmed = raw.trim();
    if let Ok(cfg) = serde_json::from_str::<CmsConfiguration>(trimmed) {
        return Some(cfg);
    }
    let decoded = base64::engine::general_purpose::STANDARD
        .decode(trimmed)
        .ok()?;
    serde_json::from_slice::<CmsConfiguration>(&decoded).ok()
}

fn extract_error_detail(body: &str) -> String {
    if let Ok(v) = serde_json::from_str::<Value>(body)
        && let Some(err) = v
            .get("error")
            .or_else(|| v.get("message"))
            .and_then(Value::as_str)
    {
        return err.to_string();
    }
    let trimmed = body.trim();
    if trimmed.is_empty() {
        "request rejected by server".to_string()
    } else {
        trimmed.chars().take(200).collect()
    }
}

pub(super) async fn connect_ws(
    ws_url: &str,
    origin: &str,
    cookie: Option<&str>,
) -> Result<WsStream> {
    let mut req = ws_url.into_client_request().map_err(|e| {
        CmsError::WebSocket(format!(
            "invalid WS request {}: {e}",
            crate::url::redact_untrusted_url(ws_url)
        ))
    })?;
    let headers = req.headers_mut();
    headers.insert("Pragma", HeaderValue::from_static("no-cache"));
    headers.insert("Cache-Control", HeaderValue::from_static("no-cache"));
    headers.insert(
        "User-Agent",
        HeaderValue::from_static(conflux_common::BROWSER_USER_AGENT),
    );
    if let Ok(val) = HeaderValue::from_str(origin) {
        headers.insert("Origin", val);
    }
    headers.insert(
        "Accept-Encoding",
        HeaderValue::from_static(conflux_common::BROWSER_ACCEPT_ENCODING),
    );
    headers.insert(
        "Accept-Language",
        HeaderValue::from_static(conflux_common::BROWSER_ACCEPT_LANGUAGE),
    );
    if let Some(c) = cookie
        && let Ok(val) = HeaderValue::from_str(c)
    {
        headers.insert("Cookie", val);
    }
    let mut ws_cfg = tokio_tungstenite::tungstenite::protocol::WebSocketConfig::default();
    ws_cfg.max_message_size = Some(4 * 1024 * 1024);
    ws_cfg.max_frame_size = Some(1024 * 1024);
    let (stream, _resp) =
        conflux_common::proxy::connect_ws_with_proxy(req, Some(ws_cfg), Duration::from_secs(10))
            .await
            .map_err(|e| {
                CmsError::WebSocket(format!(
                    "WebSocket connect failed ({}): {}",
                    crate::url::redact_untrusted_url(ws_url),
                    crate::url::redact_untrusted_url(&e.to_string())
                ))
            })?;
    Ok(stream)
}

pub(super) async fn authenticate_ws(ws: &mut WsStream, jwt: &str, request_id: u64) -> Result<()> {
    let auth_msg = serde_json::to_string(&CmsWsRequest {
        data: Some(json!({ "jwt": jwt })),
        http_method: "POST",
        path: "/api/call/authentication",
        request_id,
    })
    .map_err(|e| CmsError::Protocol(format!("serializing WS auth failed: {e}")))?;
    ws.send(WsMessage::Text(auth_msg.into()))
        .await
        .map_err(|e| CmsError::WebSocket(format!("sending WS auth failed: {e}")))?;

    let deadline = tokio::time::Instant::now() + Duration::from_secs(10);
    loop {
        let remain = deadline.saturating_duration_since(tokio::time::Instant::now());
        if remain.is_zero() {
            return Err(CmsError::WebSocket(
                "CMS WebSocket authentication timed out".into(),
            ));
        }
        let next = tokio::time::timeout(remain, ws.next())
            .await
            .map_err(|_| CmsError::WebSocket("CMS WebSocket authentication timed out".into()))?;
        let Some(frame) = next else {
            return Err(CmsError::WebSocket(
                "CMS WebSocket closed before authentication completed".into(),
            ));
        };
        let msg = frame.map_err(|e| CmsError::WebSocket(format!("WS read error: {e}")))?;
        match msg {
            WsMessage::Text(txt) => {
                let Ok(val) = serde_json::from_str::<Value>(&txt) else {
                    continue;
                };
                if val.get("requestId").and_then(Value::as_u64) == Some(request_id)
                    && let Some(status) = val.get("status").and_then(Value::as_u64)
                {
                    if (200..300).contains(&status) {
                        return Ok(());
                    }
                    let msg_str = val.get("data").map(ToString::to_string).unwrap_or_default();
                    return Err(match status {
                        401 => CmsError::Unauthorized(msg_str),
                        403 => CmsError::Forbidden(msg_str),
                        404 => CmsError::NotFound(msg_str),
                        _ => CmsError::Signaling {
                            status: status as u16,
                            message: msg_str,
                        },
                    });
                }
            }
            WsMessage::Ping(p) => {
                let _ = ws.send(WsMessage::Pong(p)).await;
            }
            WsMessage::Close(_) => {
                return Err(CmsError::WebSocket(
                    "CMS WebSocket closed during authentication".into(),
                ));
            }
            _ => {}
        }
    }
}

pub(super) async fn perform_http_join(
    http: &reqwest::Client,
    parsed: &CmsMeetingUrl,
    effective_name: &str,
    session_uuid: &str,
    cached_cookies: Option<Vec<(String, String)>>,
) -> Result<(CmsJoinResponse, Option<String>)> {
    // Step 1: Reuse landing session cookies from a recent `probe()`, or navigate to the meeting
    // URL once to prime `CMSINITIAL` (matching Cisco Web Bridge 3 SPA without duplicate GETs).
    let mut cookie_jar = match cached_cookies {
        Some(jar) => jar,
        None => prime_landing_cookie(http, parsed).await,
    };

    let referer = format!("{}/", parsed.origin);

    // Step 1b: Best-effort `POST /api/lookup` matching Cisco Web Bridge 3 SPA pre-join lookup.
    #[derive(Serialize)]
    #[serde(rename_all = "camelCase")]
    struct CmsLookupRequest<'a> {
        #[serde(skip_serializing_if = "Option::is_none")]
        numeric_id: Option<&'a str>,
        #[serde(skip_serializing_if = "Option::is_none")]
        uri: Option<&'a str>,
        #[serde(skip_serializing_if = "Option::is_none")]
        secret: Option<&'a str>,
        #[serde(skip_serializing_if = "Option::is_none")]
        passcode: Option<&'a str>,
    }
    if let Ok(lookup_body) = serde_json::to_string(&CmsLookupRequest {
        numeric_id: parsed.numeric_id.as_deref(),
        uri: if parsed.numeric_id.is_none() {
            parsed.uri.as_deref()
        } else {
            None
        },
        secret: parsed.secret.as_deref(),
        passcode: if parsed.secret.is_none() {
            parsed.passcode.as_deref()
        } else {
            None
        },
    }) && let Ok(lookup_resp) = http
        .post(format!("{}/api/lookup", parsed.origin))
        .header(reqwest::header::ACCEPT, CMS_API_ACCEPT)
        .header(reqwest::header::CONTENT_TYPE, CMS_API_CONTENT_TYPE)
        .header(reqwest::header::ORIGIN, &parsed.origin)
        .header(reqwest::header::REFERER, &referer)
        .header("Sec-Fetch-Site", "same-origin")
        .header("Sec-Fetch-Mode", "cors")
        .header("Sec-Fetch-Dest", "empty")
        .timeout(Duration::from_secs(5))
        .body(lookup_body)
        .send()
        .await
    {
        merge_set_cookies(&mut cookie_jar, lookup_resp.headers());
    }

    // Step 1c: Best-effort `POST /api/clientAuditLog` join action matching Cisco Web Bridge 3 SPA.
    if let Some(audit_hdrs) = post_client_audit_log(
        http,
        &parsed.origin,
        &format!(
            "Session: {session_uuid} : Participant {effective_name} performed action of join call"
        ),
        Duration::from_secs(3),
    )
    .await
    {
        merge_set_cookies(&mut cookie_jar, &audit_hdrs);
    }

    // Step 2: Build exact CMS Web Bridge 3 `POST /api/join` payload in SPA field order.
    let join_body = serde_json::to_string(&CmsJoinRequest {
        numeric_id: parsed.numeric_id.as_deref(),
        uri: if parsed.numeric_id.is_none() {
            parsed.uri.as_deref()
        } else {
            None
        },
        secret: parsed.secret.as_deref(),
        passcode: if parsed.secret.is_none() {
            parsed.passcode.as_deref()
        } else {
            None
        },
        trace: false,
        display_name: effective_name,
        user_agent: "Chrome",
    })
    .map_err(|e| CmsError::Protocol(format!("serializing /api/join body failed: {e}")))?;

    let join_url = format!("{}/api/join", parsed.origin);
    info!(
        target = %parsed.redacted_summary(),
        "Joining Cisco Meeting Server via POST /api/join"
    );
    let join_resp = http
        .post(&join_url)
        .header(reqwest::header::ACCEPT, CMS_API_ACCEPT)
        .header(reqwest::header::CONTENT_TYPE, CMS_API_CONTENT_TYPE)
        .header(reqwest::header::ORIGIN, &parsed.origin)
        .header(reqwest::header::REFERER, &referer)
        .header("Sec-Fetch-Site", "same-origin")
        .header("Sec-Fetch-Mode", "cors")
        .header("Sec-Fetch-Dest", "empty")
        .timeout(Duration::from_secs(12))
        .body(join_body)
        .send()
        .await
        .map_err(|e| CmsError::Http(format!("POST /api/join failed: {}", e.without_url())))?;

    let status = join_resp.status();
    merge_set_cookies(&mut cookie_jar, join_resp.headers());
    let join_text = read_cms_text_limited(join_resp, MAX_CMS_BODY_BYTES).await?;

    if !status.is_success() {
        let detail = extract_error_detail(&join_text);
        return Err(match status.as_u16() {
            401 => CmsError::Unauthorized(detail),
            403 => CmsError::Forbidden(detail),
            404 => CmsError::NotFound(detail),
            code => CmsError::Http(format!("POST /api/join returned HTTP {code}: {detail}")),
        });
    }

    let join_data: CmsJoinResponse = serde_json::from_str(&join_text)
        .map_err(|e| CmsError::Protocol(format!("invalid /api/join JSON response: {e}")))?;

    if join_data.jwt.trim().is_empty() {
        return Err(CmsError::Protocol(
            "POST /api/join returned an empty call JWT".into(),
        ));
    }

    // Step 2b: Best-effort `POST /api/eltaninauth` right after `/api/join` (matching Cisco SPA).
    if let Ok(auth_resp) = http
        .post(format!("{}/api/eltaninauth", parsed.origin))
        .bearer_auth(&join_data.jwt)
        .header(reqwest::header::ACCEPT, CMS_API_ACCEPT)
        .header(reqwest::header::CONTENT_LENGTH, "0")
        .header(reqwest::header::ORIGIN, &parsed.origin)
        .header(reqwest::header::REFERER, &referer)
        .header("Sec-Fetch-Site", "same-origin")
        .header("Sec-Fetch-Mode", "cors")
        .header("Sec-Fetch-Dest", "empty")
        .timeout(Duration::from_secs(5))
        .body(Vec::new())
        .send()
        .await
    {
        merge_set_cookies(&mut cookie_jar, auth_resp.headers());
    }

    Ok((join_data, format_cookie_header(&cookie_jar)))
}

pub(super) struct WsSessionParams {
    pub(super) ws: WsStream,
    pub(super) ws_url: String,
    pub(super) parsed_url: CmsMeetingUrl,
    pub(super) display_name: String,
    pub(super) session_uuid: String,
    pub(super) http: reqwest::Client,
    pub(super) cookie_header: Option<String>,
    pub(super) initial_jwt: String,
    pub(super) claims: Arc<RwLock<CmsJwtClaims>>,
    pub(super) turn_servers: Arc<RwLock<Vec<CmsTurnServer>>>,
    pub(super) last_media_status: Arc<Mutex<Option<(bool, bool, bool)>>>,
    pub(super) outbound_rx: mpsc::Receiver<OutboundCmd>,
    pub(super) events_tx: broadcast::Sender<CmsEvent>,
    pub(super) locally_closed: Arc<AtomicBool>,
}

pub(super) async fn run_ws_session(params: WsSessionParams) {
    let WsSessionParams {
        mut ws,
        ws_url,
        parsed_url,
        display_name,
        session_uuid,
        http,
        mut cookie_header,
        initial_jwt: mut current_jwt,
        claims,
        turn_servers,
        last_media_status,
        mut outbound_rx,
        events_tx,
        locally_closed,
    } = params;
    let origin = parsed_url.origin.clone();
    let mut in_lobby = false;
    let mut initial_state_emitted = false;
    let mut reconnect_attempt: u32 = 0;

    const MAX_RECONNECT_ATTEMPTS: u32 = 15;
    const PING_INTERVAL: Duration = Duration::from_secs(15);
    const LIVENESS_TIMEOUT: Duration = Duration::from_secs(35);
    const INITIAL_STATUS_GRACE: Duration = Duration::from_millis(180);

    'outer: loop {
        let mut pending: HashMap<u64, oneshot::Sender<Result<RpcResponse>>> = HashMap::new();
        let mut server_ended = false;
        let mut move_jwt: Option<String> = None;
        let mut last_rx_at = tokio::time::Instant::now();
        let mut ping_ticker = tokio::time::interval(PING_INTERVAL);
        ping_ticker.set_missed_tick_behavior(tokio::time::MissedTickBehavior::Delay);
        ping_ticker.tick().await; // consume initial immediate tick
        let initial_deadline = tokio::time::sleep(INITIAL_STATUS_GRACE);
        tokio::pin!(initial_deadline);

        loop {
            tokio::select! {
                _ = &mut initial_deadline, if !initial_state_emitted => {
                    initial_state_emitted = true;
                    if !in_lobby {
                        let _ = events_tx.send(CmsEvent::StateChanged(CmsSessionState::Connected));
                    }
                }
                _ = ping_ticker.tick() => {
                    // Evict timed-out RPC callers whose oneshot receivers have already dropped.
                    pending.retain(|_, tx| !tx.is_closed());
                    if last_rx_at.elapsed() >= LIVENESS_TIMEOUT {
                        warn!(
                            idle_secs = last_rx_at.elapsed().as_secs(),
                            "CMS WebSocket heartbeat timed out (half-open connection); forcing reconnect"
                        );
                        break;
                    }
                    if let Err(e) = ws.send(WsMessage::Ping(Vec::new().into())).await {
                        warn!(error = %e, "CMS WebSocket keepalive ping failed; reconnecting");
                        break;
                    }
                }
                maybe_out = outbound_rx.recv() => {
                    let Some(cmd) = maybe_out else {
                        break 'outer;
                    };
                    match cmd {
                        OutboundCmd::Rpc { request_id, payload, reply } => {
                            if let Err(e) = ws.send(WsMessage::Text(payload.into())).await {
                                let _ = reply.send(Err(CmsError::WebSocket(format!("WS send failed: {e}"))));
                                break;
                            }
                            pending.insert(request_id, reply);
                        }
                        OutboundCmd::Close(done_tx) => {
                            let _ = ws.send(WsMessage::Close(None)).await;
                            let _ = ws.flush().await;
                            let _ = done_tx.send(());
                            break 'outer;
                        }
                    }
                }
                maybe_in = ws.next() => {
                    let Some(frame) = maybe_in else {
                        debug!("CMS WebSocket stream ended");
                        break;
                    };
                    let msg = match frame {
                        Ok(m) => m,
                        Err(e) => {
                            warn!(error = %e, "CMS WebSocket read error");
                            break;
                        }
                    };
                    last_rx_at = tokio::time::Instant::now();
                    match msg {
                        WsMessage::Text(txt) => {
                            let Ok(val) = serde_json::from_str::<Value>(&txt) else {
                                debug!("Ignoring non-JSON CMS WS text frame");
                                continue;
                            };
                            if let (Some(method), Some(path)) = (
                                val.get("http-method").and_then(Value::as_str),
                                val.get("path").and_then(Value::as_str),
                            ) {
                                // Server push: always acknowledge with 200 OK as CMS expects.
                                if let Some(req_id) = val.get("requestId").and_then(Value::as_u64) {
                                    let ack = format!(r#"{{"requestId":{req_id},"status":200}}"#);
                                    let _ = ws.send(WsMessage::Text(ack.into())).await;
                                }
                                let action = handle_server_push(
                                    method,
                                    path,
                                    val.get("data"),
                                    &events_tx,
                                    &mut in_lobby,
                                );
                                if !initial_state_emitted
                                    && method == "POST"
                                    && path == "/api/call/participation/status"
                                {
                                    initial_state_emitted = true;
                                    if !in_lobby {
                                        let _ = events_tx
                                            .send(CmsEvent::StateChanged(CmsSessionState::Connected));
                                    }
                                }
                                match action {
                                    PushAction::Continue => {}
                                    PushAction::SessionEnded => {
                                        server_ended = true;
                                        break;
                                    }
                                    PushAction::CallMove(new_jwt) => {
                                        move_jwt = Some(new_jwt);
                                        break;
                                    }
                                }
                            } else if let Some(req_id) = val.get("requestId").and_then(Value::as_u64) {
                                let status = val.get("status").and_then(Value::as_u64).unwrap_or(500) as u16;
                                let data = val.get("data").cloned().unwrap_or(Value::Null);
                                if let Some(tx) = pending.remove(&req_id) {
                                    let _ = tx.send(Ok(RpcResponse { status, data }));
                                }
                            }
                        }
                        WsMessage::Ping(p) => {
                            let _ = ws.send(WsMessage::Pong(p)).await;
                        }
                        WsMessage::Pong(_) => {}
                        WsMessage::Close(frame) => {
                            let code = frame.as_ref().map(|f| u16::from(f.code));
                            debug!(?code, "CMS WebSocket closed by peer");
                            if code == Some(4000) {
                                server_ended = true;
                                let _ = events_tx.send(CmsEvent::SessionEnded {
                                    reason: Some("Session superseded by another connection".into()),
                                });
                            }
                            break;
                        }
                        _ => {}
                    }
                }
            }
        }

        // Fail any in-flight RPCs on the broken socket.
        for (_id, tx) in pending.drain() {
            let _ = tx.send(Err(CmsError::WebSocket(
                "CMS WebSocket disconnected before RPC completed".into(),
            )));
        }

        if locally_closed.load(Ordering::SeqCst) || server_ended {
            let _ = events_tx.send(CmsEvent::StateChanged(CmsSessionState::Disconnected {
                reason: None,
            }));
            break;
        }

        let call_moved = move_jwt.is_some();
        if let Some(new_jwt) = move_jwt.take() {
            let new_claims = CmsJwtClaims::decode_unverified(&new_jwt);
            *claims.write().await = new_claims;
            current_jwt = new_jwt;
            reconnect_attempt = 0;
        }

        let _ = events_tx.send(CmsEvent::StateChanged(CmsSessionState::Reconnecting));
        let mut reconnected = None;
        let mut rejoined = false;
        while reconnect_attempt < MAX_RECONNECT_ATTEMPTS && !locally_closed.load(Ordering::SeqCst) {
            reconnect_attempt += 1;
            let delay_ms = 250_u64
                .saturating_mul(1_u64 << (reconnect_attempt - 1).min(4))
                .min(5_000);
            tokio::time::sleep(Duration::from_millis(delay_ms)).await;
            match connect_ws(&ws_url, &origin, cookie_header.as_deref()).await {
                Ok(mut new_ws) => match authenticate_ws(&mut new_ws, &current_jwt, 1).await {
                    Ok(()) => {
                        info!(
                            attempt = reconnect_attempt,
                            call_moved, rejoined, "CMS WebSocket reconnected"
                        );
                        reconnected = Some(new_ws);
                        break;
                    }
                    Err(CmsError::Unauthorized(_))
                    | Err(CmsError::NotFound(_))
                    | Err(CmsError::Signaling {
                        status: 401 | 404, ..
                    }) => {
                        // Server expired our call leg during a long network drop — mint a fresh
                        // JWT via POST /api/join so the meeting seamlessly recovers!
                        warn!(
                            attempt = reconnect_attempt,
                            "CMS JWT rejected after drop; refreshing session via POST /api/join"
                        );
                        match perform_http_join(
                            &http,
                            &parsed_url,
                            &display_name,
                            &session_uuid,
                            None,
                        )
                        .await
                        {
                            Ok((fresh_join, fresh_cookie)) => {
                                let fresh_claims = CmsJwtClaims::decode_unverified(&fresh_join.jwt);
                                *claims.write().await = fresh_claims;
                                *turn_servers.write().await = fresh_join.turn_servers;
                                current_jwt = fresh_join.jwt;
                                cookie_header = fresh_cookie;
                                rejoined = true;
                                if let Ok(mut rejoin_ws) =
                                    connect_ws(&ws_url, &origin, cookie_header.as_deref()).await
                                    && authenticate_ws(&mut rejoin_ws, &current_jwt, 1)
                                        .await
                                        .is_ok()
                                {
                                    info!(
                                        attempt = reconnect_attempt,
                                        "CMS WebSocket recovered via fresh /api/join JWT"
                                    );
                                    reconnected = Some(rejoin_ws);
                                    break;
                                }
                            }
                            Err(e) => {
                                warn!(
                                    attempt = reconnect_attempt,
                                    error = %e,
                                    "CMS /api/join refresh failed"
                                );
                            }
                        }
                    }
                    Err(e) => {
                        warn!(attempt = reconnect_attempt, error = %e, "CMS WS re-auth failed");
                    }
                },
                Err(e) => {
                    warn!(attempt = reconnect_attempt, error = %e, "CMS WS reconnect failed");
                }
            }
        }

        if let Some(new_ws) = reconnected {
            ws = new_ws;
            reconnect_attempt = 0;
            // Clear cached mute state so post-reconnect `set_media_status()` always re-syncs with CMS.
            *last_media_status.lock().await = None;
            let _ = events_tx.send(CmsEvent::Reconnected {
                call_moved,
                rejoined,
            });
            let _ = events_tx.send(CmsEvent::StateChanged(if in_lobby {
                CmsSessionState::InLobby
            } else {
                CmsSessionState::Connected
            }));
        } else {
            let _ = events_tx.send(CmsEvent::StateChanged(CmsSessionState::Disconnected {
                reason: Some("Lost connection to Cisco Meeting Server".into()),
            }));
            break;
        }
    }
}
