use super::*;

type GraphQlWsStream = tokio_tungstenite::WebSocketStream<
    tokio_tungstenite::MaybeTlsStream<conflux_common::proxy::ProxyStream>,
>;

pub(super) fn build_bbb_http_client(cookie_jar: Arc<reqwest::cookie::Jar>) -> Result<Client> {
    let mut default_headers = reqwest::header::HeaderMap::new();
    default_headers.insert(
        reqwest::header::ACCEPT_LANGUAGE,
        reqwest::header::HeaderValue::from_static(BBB_ACCEPT_LANGUAGE),
    );
    let redirect_policy = reqwest::redirect::Policy::custom(|attempt| {
        if attempt.previous().len() >= 10 {
            return attempt.error("too many redirects");
        }
        if let Some(prev) = attempt.previous().last() {
            if prev.scheme() == "https" && attempt.url().scheme() != "https" {
                return attempt.error("refusing https -> http redirect downgrade");
            }
            let prev_path = prev.path().to_ascii_lowercase();
            let is_sensitive_path = prev_path.starts_with("/api/rest/")
                || prev_path.starts_with("/bigbluebutton/api/stuns")
                || prev_path.starts_with("/bigbluebutton/presentation/");
            if is_sensitive_path && prev.origin() != attempt.url().origin() {
                return attempt
                    .error("refusing cross-origin redirect on BBB REST/STUN/slide endpoint");
            }
        }
        attempt.follow()
    });
    Ok(Client::builder()
        .user_agent(BBB_BROWSER_USER_AGENT)
        .default_headers(default_headers)
        .referer(false)
        .cookie_provider(cookie_jar)
        .redirect(redirect_policy)
        .connect_timeout(std::time::Duration::from_secs(15))
        .timeout(std::time::Duration::from_secs(30))
        .build()?)
}

pub(super) fn normalize_bbb_resource_url(raw: &str, origin: &str) -> String {
    let trimmed = raw.trim();
    if trimmed.starts_with("//") {
        let scheme = origin.split("://").next().unwrap_or("https");
        return format!("{scheme}:{trimmed}");
    }
    if trimmed.starts_with('/') {
        return format!("{origin}{trimmed}");
    }
    let has_http_scheme = trimmed
        .get(..7)
        .is_some_and(|p| p.eq_ignore_ascii_case("http://"))
        || trimmed
            .get(..8)
            .is_some_and(|p| p.eq_ignore_ascii_case("https://"));
    if !has_http_scheme {
        if url::Url::parse(trimmed).is_ok() {
            return trimmed.to_string();
        }
        return format!("{origin}/{trimmed}");
    }
    if let (Ok(parsed), Ok(base)) = (url::Url::parse(trimmed), url::Url::parse(origin))
        && let (Some(h), Some(bh)) = (parsed.host_str(), base.host_str())
        && h != bh
        && !h.contains('.')
        && h != "localhost"
        && h.trim_matches(['[', ']'])
            .parse::<std::net::IpAddr>()
            .is_err()
    {
        let pq = match parsed.query() {
            Some(q) => format!("{}?{q}", parsed.path()),
            None => parsed.path().to_string(),
        };
        return format!("{origin}{pq}");
    }
    trimmed.to_string()
}

pub(super) async fn connect_graphql_ws(
    ws_graphql_url: &str,
    origin: &str,
    session_token: &str,
    client_session_uuid: &str,
    ws_cookie: Option<&str>,
) -> Result<(
    futures_util::stream::SplitSink<GraphQlWsStream, Message>,
    futures_util::stream::SplitStream<GraphQlWsStream>,
)> {
    let mut req = ws_graphql_url
        .into_client_request()
        .map_err(|e| BbbError::WebSocket(format!("Invalid WS request: {e}")))?;
    req.headers_mut().insert(
        "User-Agent",
        HeaderValue::from_static(BBB_BROWSER_USER_AGENT),
    );
    req.headers_mut().insert(
        "Accept-Language",
        HeaderValue::from_static(BBB_ACCEPT_LANGUAGE),
    );
    req.headers_mut()
        .insert("Cache-Control", HeaderValue::from_static("no-cache"));
    req.headers_mut()
        .insert("Pragma", HeaderValue::from_static("no-cache"));
    req.headers_mut().insert(
        "Sec-WebSocket-Protocol",
        HeaderValue::from_static("graphql-transport-ws"),
    );
    if let Ok(orig_hv) = HeaderValue::from_str(origin) {
        req.headers_mut().insert("Origin", orig_hv);
    }
    req.headers_mut().insert(
        "X-Session-Token",
        HeaderValue::from_str(session_token)
            .map_err(|e| BbbError::WebSocket(format!("Invalid sessionToken header: {e}")))?,
    );
    if let Some(cookie_val) = ws_cookie
        && let Ok(hv) = HeaderValue::from_str(cookie_val)
    {
        req.headers_mut().insert("Cookie", hv);
    }

    let mut ws_cfg = tokio_tungstenite::tungstenite::protocol::WebSocketConfig::default();
    ws_cfg.max_message_size = Some(4 * 1024 * 1024);
    ws_cfg.max_frame_size = Some(1024 * 1024);
    let (ws_stream, _) = conflux_common::proxy::connect_ws_with_proxy(
        req,
        Some(ws_cfg),
        conflux_common::proxy::DEFAULT_CONNECT_TIMEOUT,
    )
    .await
    .map_err(|e| {
        BbbError::WebSocket(format!(
            "GraphQL WS connect failed: {}",
            crate::url::redact_untrusted_url(&e.to_string())
        ))
    })?;
    let (mut ws_sink, mut ws_source) = ws_stream.split();

    let init_msg = json!({
        "type": "connection_init",
        "payload": {
            "headers": {
                "X-Session-Token": session_token,
                "X-ClientSessionUUID": client_session_uuid,
                "X-ClientType": "HTML5",
                "X-ClientIsMobile": "false",
            }
        }
    });
    debug!(
        ws_url = %crate::url::redact_untrusted_url(ws_graphql_url),
        has_cookie = ws_cookie.is_some(),
        "Sending BBB GraphQL connection_init"
    );
    ws_sink
        .send(Message::Text(init_msg.to_string().into()))
        .await
        .map_err(|e| BbbError::WebSocket(format!("connection_init send failed: {e}")))?;

    let mut close_diag = String::new();
    let acked = tokio::time::timeout(std::time::Duration::from_secs(10), async {
        while let Some(item) = ws_source.next().await {
            match item {
                Ok(Message::Text(txt)) => {
                    debug!(frame = %txt, "BBB GraphQL pre-ack frame");
                    if let Ok(v) = serde_json::from_str::<Value>(&txt) {
                        match v.get("type").and_then(Value::as_str) {
                            Some("connection_ack") => return true,
                            Some("ping") => {
                                let _ = ws_sink
                                    .send(Message::Text(
                                        json!({ "type": "pong", "payload": { "message": "keepalive" } })
                                            .to_string()
                                            .into(),
                                    ))
                                    .await;
                                continue;
                            }
                            _ => {}
                        }
                    }
                    close_diag = format!("unexpected text frame: {txt}");
                }
                Ok(Message::Close(cf)) => {
                    close_diag = format!("closed by server: {cf:?}");
                    return false;
                }
                Err(e) => {
                    close_diag = format!("ws error: {e}");
                    return false;
                }
                _ => {}
            }
        }
        false
    })
    .await
    .unwrap_or(false);
    if !acked {
        return Err(BbbError::GraphQl(format!(
            "Did not receive GraphQL connection_ack from BBB server ({close_diag})"
        )));
    }
    Ok((ws_sink, ws_source))
}

pub(super) async fn detect_server_version(http: &Client, origin: &str) -> BbbServerVersion {
    let base = origin.trim_end_matches('/');
    let api_url = format!("{base}/bigbluebutton/api");
    let referer = format!("{base}/html5client/");
    let res = tokio::time::timeout(
        std::time::Duration::from_secs(3),
        http.get(&api_url)
            .header("Content-Type", "application/json")
            .header("Referer", &referer)
            .header("Sec-Fetch-Site", "same-origin")
            .header("Sec-Fetch-Mode", "cors")
            .header("Sec-Fetch-Dest", "empty")
            .send(),
    )
    .await;
    if let Ok(Ok(resp)) = res
        && resp.status().is_success()
        && let Ok(body) = resp.text().await
        && let Some(ver) = BbbServerVersion::parse_api_response(&body)
    {
        return ver;
    }
    BbbServerVersion::default()
}

pub(super) fn format_rfc3339_millis(ts: Timestamp) -> String {
    ts.strftime("%Y-%m-%dT%H:%M:%S%.3fZ").to_string()
}

pub(super) fn parse_bbb_timestamp(ts: &str) -> Option<Timestamp> {
    let trimmed = ts.trim();
    if let Ok(parsed) = trimmed.parse::<Timestamp>() {
        return Some(parsed);
    }
    if let Ok(naive) = trimmed.parse::<jiff::civil::DateTime>()
        && let Ok(zoned) = naive.to_zoned(jiff::tz::TimeZone::UTC)
    {
        return Some(zoned.timestamp());
    }
    for fmt in ["%Y-%m-%dT%H:%M:%S%.f%z", "%Y-%m-%d %H:%M:%S%.f%z"] {
        if let Ok(parsed) = jiff::fmt::strtime::parse(fmt, trimmed)
            && let Ok(ts_val) = parsed.to_timestamp()
        {
            return Some(ts_val);
        }
    }
    None
}

pub(super) fn compute_breakout_remaining_secs(
    duration_secs: Option<u32>,
    started_at: Option<Timestamp>,
) -> Option<u32> {
    let dur = duration_secs?;
    let Some(start) = started_at else {
        return Some(dur);
    };
    let elapsed = Timestamp::now().duration_since(start).as_secs().max(0) as u32;
    Some(dur.saturating_sub(elapsed))
}

pub(super) fn build_connection_alive_variables(
    server_request_id: &str,
    client_session_uuid: &str,
    network_rtt_ms: f64,
    last_application_rtt_ms: Option<f64>,
    now: Timestamp,
) -> Value {
    let trace_log = format!("traceLog@client|{}", format_rfc3339_millis(now));
    json!({
        "serverRequestId": server_request_id,
        "clientSessionUUID": client_session_uuid,
        "networkRttInMs": network_rtt_ms,
        "applicationRttInMs": last_application_rtt_ms.unwrap_or(0.0),
        "traceLog": trace_log,
    })
}

pub(super) fn parse_tracelog_app_rtt_ms(trace_log: &str, now: Timestamp) -> Option<f64> {
    let rest = trace_log.strip_prefix("traceLog@client|")?;
    let client_ts_str = rest.split('@').next()?.trim();
    let sent_at = parse_bbb_timestamp(client_ts_str)?;
    let elapsed_ms = now.duration_since(sent_at).as_millis();
    if (0..=60_000).contains(&elapsed_ms) {
        Some(elapsed_ms.max(1) as f64)
    } else {
        None
    }
}

pub(super) fn urlencoding_simple(s: &str) -> String {
    let mut out = String::with_capacity(s.len());
    for b in s.bytes() {
        match b {
            b'A'..=b'Z' | b'a'..=b'z' | b'0'..=b'9' | b'-' | b'_' | b'.' | b'~' => {
                out.push(b as char);
            }
            b' ' => out.push_str("%20"),
            _ => out.push_str(&format!("%{b:02X}")),
        }
    }
    out
}
