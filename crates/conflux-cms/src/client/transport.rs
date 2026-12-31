use super::*;

pub(super) type WsStream = tokio_tungstenite::WebSocketStream<
    tokio_tungstenite::MaybeTlsStream<conflux_common::proxy::ProxyStream>,
>;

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
        http_method: "POST",
        path: "/api/call/authentication",
        data: Some(json!({ "jwt": jwt })),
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
