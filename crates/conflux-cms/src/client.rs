use crate::error::{CmsError, Result};
use crate::types::{
    CmsCallInfo, CmsChatMessage, CmsConfiguration, CmsEvent, CmsIceCandidate, CmsJoinResponse,
    CmsJwtClaims, CmsOfferStream, CmsParticipant, CmsSessionState, CmsStreamAdvertisement,
    CmsStreamPurpose, CmsStreamSelection, CmsTurnServer,
};
use crate::url::CmsMeetingUrl;
use base64::Engine;
use chrono::{DateTime, Utc};
use futures_util::{SinkExt, StreamExt};
use serde_json::{Value, json};
use std::collections::HashMap;
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::time::Duration;
use tokio::sync::{Mutex, RwLock, broadcast, mpsc, oneshot};
use tokio_tungstenite::tungstenite::Message as WsMessage;
use tokio_tungstenite::tungstenite::client::IntoClientRequest;
use tokio_tungstenite::tungstenite::http::HeaderValue;
use tracing::{debug, info, warn};

/// Result of probing a Cisco Meeting Server Web Bridge 3 host without joining.
#[derive(Debug, Clone)]
pub struct CmsProbeInfo {
    pub origin: String,
    pub meeting_label: String,
    pub server_version: Option<String>,
    pub brand_title: Option<String>,
    pub guest_access: Option<bool>,
    pub configuration_reachable: bool,
}

#[derive(Debug)]
struct RpcResponse {
    status: u16,
    data: Value,
}

struct OutboundRpc {
    request_id: u64,
    payload: String,
    reply: oneshot::Sender<Result<RpcResponse>>,
}

/// Active Cisco Meeting Server (CMS) Web Bridge 3 signaling client.
pub struct CmsClient {
    url: CmsMeetingUrl,
    claims: Arc<RwLock<CmsJwtClaims>>,
    turn_servers: Arc<RwLock<Vec<CmsTurnServer>>>,
    next_request_id: AtomicU64,
    outbound_tx: mpsc::Sender<OutboundRpc>,
    events_tx: broadcast::Sender<CmsEvent>,
    locally_closed: Arc<AtomicBool>,
    ws_task: Mutex<Option<tokio::task::JoinHandle<()>>>,
}

impl CmsClient {
    /// Probes a CMS Web Bridge 3 server (`GET /api/configuration`) without joining a call.
    pub async fn probe(raw_url: &str) -> Result<CmsProbeInfo> {
        let parsed = CmsMeetingUrl::parse(raw_url)?;
        let http = build_http_client()?;
        let cfg_url = format!("{}/api/configuration", parsed.origin);
        let resp = http
            .get(&cfg_url)
            .timeout(Duration::from_secs(6))
            .send()
            .await
            .map_err(|e| CmsError::Http(format!("GET {cfg_url} failed: {e}")))?;

        if !resp.status().is_success() {
            return Err(CmsError::Http(format!(
                "GET {cfg_url} returned HTTP {}",
                resp.status().as_u16()
            )));
        }

        let raw_text = resp
            .text()
            .await
            .map_err(|e| CmsError::Http(format!("reading /api/configuration failed: {e}")))?;

        let cfg = decode_configuration(&raw_text).unwrap_or_default();
        Ok(CmsProbeInfo {
            origin: parsed.origin.clone(),
            meeting_label: parsed.meeting_label().to_string(),
            server_version: cfg.server_version,
            brand_title: cfg.brand_title,
            guest_access: cfg.guest_access,
            configuration_reachable: true,
        })
    }

    /// Joins a CMS Web Bridge 3 meeting via `POST /api/join` and authenticates on `/websockify/`.
    pub async fn join(
        raw_url: &str,
        display_name: &str,
    ) -> Result<(Self, broadcast::Receiver<CmsEvent>)> {
        let parsed = CmsMeetingUrl::parse(raw_url)?;
        let http = build_http_client()?;
        let effective_name = if !display_name.trim().is_empty() {
            display_name.trim().to_string()
        } else if let Some(url_name) = &parsed.display_name {
            url_name.clone()
        } else {
            "Conflux User".to_string()
        };

        let (join_data, cookie_header) = perform_http_join(&http, &parsed, &effective_name).await?;

        let claims = CmsJwtClaims::decode_unverified(&join_data.jwt);
        info!(
            call_guid = %claims.call_guid,
            participant_guid = %claims.participant_guid,
            turn_servers = join_data.turn_servers.len(),
            "CMS /api/join succeeded; connecting /websockify/"
        );

        let (events_tx, events_rx) = broadcast::channel::<CmsEvent>(256);
        let (outbound_tx, outbound_rx) = mpsc::channel::<OutboundRpc>(128);
        let locally_closed = Arc::new(AtomicBool::new(false));
        let claims_arc = Arc::new(RwLock::new(claims));
        let turn_servers_arc = Arc::new(RwLock::new(join_data.turn_servers));

        // Step 3: Open initial WebSocket & authenticate synchronously so join() fails fast on auth error.
        let ws_url = parsed.ws_url();
        let mut ws_stream = connect_ws(&ws_url, &parsed.origin, cookie_header.as_deref()).await?;
        authenticate_ws(&mut ws_stream, &join_data.jwt, 1).await?;

        let _ = events_tx.send(CmsEvent::StateChanged(CmsSessionState::Connected));

        let ws_task = tokio::spawn(run_ws_session(WsSessionParams {
            ws: ws_stream,
            ws_url,
            parsed_url: parsed.clone(),
            display_name: effective_name,
            http,
            cookie_header,
            initial_jwt: join_data.jwt,
            claims: Arc::clone(&claims_arc),
            turn_servers: Arc::clone(&turn_servers_arc),
            outbound_rx,
            events_tx: events_tx.clone(),
            locally_closed: Arc::clone(&locally_closed),
        }));

        let client = Self {
            url: parsed,
            claims: claims_arc,
            turn_servers: turn_servers_arc,
            next_request_id: AtomicU64::new(2),
            outbound_tx,
            events_tx,
            locally_closed,
            ws_task: Mutex::new(Some(ws_task)),
        };
        Ok((client, events_rx))
    }

    pub fn url(&self) -> &CmsMeetingUrl {
        &self.url
    }

    pub async fn turn_servers(&self) -> Vec<CmsTurnServer> {
        self.turn_servers.read().await.clone()
    }

    pub async fn claims(&self) -> CmsJwtClaims {
        self.claims.read().await.clone()
    }

    pub async fn self_participant_guid(&self) -> String {
        self.claims.read().await.participant_guid.clone()
    }

    pub fn subscribe(&self) -> broadcast::Receiver<CmsEvent> {
        self.events_tx.subscribe()
    }

    /// Sends a Unified Plan WebRTC SDP offer (`POST /api/call/description/offer`).
    pub async fn send_offer(
        &self,
        sdp: &str,
        candidates: &[CmsIceCandidate],
        streams: &[CmsOfferStream],
    ) -> Result<()> {
        let body = json!({
            "SDP": sdp,
            "candidates": candidates,
            "isUnifiedPlan": true,
            "streams": streams,
        });
        self.send_rpc("POST", "/api/call/description/offer", Some(body))
            .await?;
        Ok(())
    }

    /// Sends trickled ICE candidates (`POST /api/call/description/candidates`).
    pub async fn send_ice_candidates(&self, candidates: &[CmsIceCandidate]) -> Result<()> {
        if candidates.is_empty() {
            return Ok(());
        }
        let body = json!({ "candidates": candidates });
        self.send_rpc("POST", "/api/call/description/candidates", Some(body))
            .await?;
        Ok(())
    }

    /// Sends desired remote stream layout & resolution (`POST /api/call/streams/selection`).
    pub async fn send_stream_selection(&self, streams: &[CmsStreamSelection]) -> Result<()> {
        let body = json!({ "streams": streams });
        self.send_rpc("POST", "/api/call/streams/selection", Some(body))
            .await?;
        Ok(())
    }

    /// Sends media mute state (`POST /api/call/status`).
    pub async fn set_media_status(
        &self,
        audio_muted: bool,
        video_muted: bool,
        extended_audio_muted: bool,
    ) -> Result<()> {
        let body = json!({
            "audioMuted": audio_muted,
            "videoMuted": video_muted,
            "extendedAudioMuted": extended_audio_muted,
        });
        self.send_rpc("POST", "/api/call/status", Some(body))
            .await?;
        Ok(())
    }

    /// Sends a public chat message (`POST /api/call/messageBoard`).
    pub async fn send_chat(&self, body_text: &str) -> Result<()> {
        let body = json!({ "body": body_text });
        self.send_rpc("POST", "/api/call/messageBoard", Some(body))
            .await?;
        Ok(())
    }

    /// Raises or lowers the local participant's hand (`PUT /api/call/participants/{selfGuid}`).
    pub async fn set_hand_raised(&self, raised: bool) -> Result<()> {
        let guid = self.self_participant_guid().await;
        if guid.is_empty() {
            return Err(CmsError::Protocol(
                "cannot toggle hand status: participantGuid not yet known".into(),
            ));
        }
        let path = format!("/api/call/participants/{guid}");
        let body = json!({ "handStatus": if raised { "raised" } else { "lowered" } });
        self.send_rpc("PUT", &path, Some(body)).await?;
        Ok(())
    }

    /// Host moderation: mutes or unmutes a participant (`PUT /api/call/participants/{guid}`).
    pub async fn mute_participant(&self, participant_guid: &str, muted: bool) -> Result<()> {
        let path = format!("/api/call/participants/{participant_guid}");
        self.send_rpc("PUT", &path, Some(json!({ "audioMuted": muted })))
            .await?;
        Ok(())
    }

    /// Host moderation: admits (`PUT awaitingActivation=false`) or denies (`DELETE`) a lobby guest.
    pub async fn admit_lobby_participant(&self, participant_guid: &str, allow: bool) -> Result<()> {
        let path = format!("/api/call/participants/{participant_guid}");
        if allow {
            self.send_rpc("PUT", &path, Some(json!({ "awaitingActivation": false })))
                .await?;
        } else {
            self.send_rpc("DELETE", &path, None).await?;
        }
        Ok(())
    }

    /// Host moderation: disconnects / removes a participant (`DELETE /api/call/participants/{guid}`).
    pub async fn remove_participant(&self, participant_guid: &str) -> Result<()> {
        let path = format!("/api/call/participants/{participant_guid}");
        self.send_rpc("DELETE", &path, None).await?;
        Ok(())
    }

    /// Host moderation: spotlights / marks a participant as important (`PUT /api/call/participants/{guid}`).
    pub async fn set_participant_important(
        &self,
        participant_guid: &str,
        important: bool,
    ) -> Result<()> {
        let path = format!("/api/call/participants/{participant_guid}");
        self.send_rpc("PUT", &path, Some(json!({ "isImportant": important })))
            .await?;
        Ok(())
    }

    /// Host moderation: locks or unlocks the CMS meeting room (`PUT /api/call/info/`).
    pub async fn set_call_locked(&self, locked: bool) -> Result<()> {
        self.send_rpc("PUT", "/api/call/info/", Some(json!({ "locked": locked })))
            .await?;
        Ok(())
    }

    /// Gracefully leaves the CMS meeting (`POST /api/call/session/end`).
    ///
    /// Note: `DELETE /api/call` ends the entire conference for all participants (host-only),
    /// whereas `POST /api/call/session/end` leaves only our own session cleanly.
    pub async fn leave(&self) -> Result<()> {
        self.locally_closed.store(true, Ordering::SeqCst);
        let _ = tokio::time::timeout(
            Duration::from_secs(3),
            self.send_rpc("POST", "/api/call/session/end", None),
        )
        .await;
        if let Some(handle) = self.ws_task.lock().await.take() {
            handle.abort();
        }
        let _ = self
            .events_tx
            .send(CmsEvent::StateChanged(CmsSessionState::Disconnected {
                reason: Some("Left meeting".into()),
            }));
        Ok(())
    }

    async fn send_rpc(&self, method: &str, path: &str, data: Option<Value>) -> Result<RpcResponse> {
        let request_id = self.next_request_id.fetch_add(1, Ordering::Relaxed);
        let mut obj = serde_json::Map::new();
        obj.insert("requestId".into(), json!(request_id));
        obj.insert("http-method".into(), json!(method));
        obj.insert("path".into(), json!(path));
        if let Some(d) = data {
            obj.insert("data".into(), d);
        }
        let payload = Value::Object(obj).to_string();
        let (tx, rx) = oneshot::channel();
        self.outbound_tx
            .send(OutboundRpc {
                request_id,
                payload,
                reply: tx,
            })
            .await
            .map_err(|_| CmsError::WebSocket("CMS signaling session is closed".into()))?;

        let resp = tokio::time::timeout(Duration::from_secs(10), rx)
            .await
            .map_err(|_| CmsError::WebSocket(format!("CMS RPC timeout on {method} {path}")))?
            .map_err(|_| CmsError::WebSocket("CMS signaling task terminated".into()))??;

        if !(200..300).contains(&resp.status) {
            return Err(CmsError::Signaling {
                status: resp.status,
                message: resp.data.to_string(),
            });
        }
        Ok(resp)
    }
}

impl Drop for CmsClient {
    fn drop(&mut self) {
        self.locally_closed.store(true, Ordering::SeqCst);
        if let Ok(mut guard) = self.ws_task.try_lock()
            && let Some(h) = guard.take()
        {
            h.abort();
        }
    }
}

type WsStream =
    tokio_tungstenite::WebSocketStream<tokio_tungstenite::MaybeTlsStream<tokio::net::TcpStream>>;

fn build_http_client() -> Result<reqwest::Client> {
    let mut default_headers = reqwest::header::HeaderMap::new();
    default_headers.insert(
        reqwest::header::ACCEPT_LANGUAGE,
        reqwest::header::HeaderValue::from_static(conflux_common::BROWSER_ACCEPT_LANGUAGE),
    );
    reqwest::Client::builder()
        .cookie_store(true)
        .default_headers(default_headers)
        .user_agent(conflux_common::BROWSER_USER_AGENT)
        .build()
        .map_err(|e| CmsError::Http(format!("failed to build HTTP client: {e}")))
}

fn decode_configuration(raw: &str) -> Option<CmsConfiguration> {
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

async fn connect_ws(ws_url: &str, origin: &str, cookie: Option<&str>) -> Result<WsStream> {
    let mut req = ws_url
        .into_client_request()
        .map_err(|e| CmsError::WebSocket(format!("invalid WS request {ws_url}: {e}")))?;
    if let Ok(val) = HeaderValue::from_str(origin) {
        req.headers_mut().insert("Origin", val);
    }
    if let Some(c) = cookie
        && let Ok(val) = HeaderValue::from_str(c)
    {
        req.headers_mut().insert("Cookie", val);
    }
    let (stream, _resp) = tokio::time::timeout(
        Duration::from_secs(10),
        tokio_tungstenite::connect_async(req),
    )
    .await
    .map_err(|_| CmsError::WebSocket(format!("WebSocket connect timeout ({ws_url})")))?
    .map_err(|e| CmsError::WebSocket(format!("WebSocket connect failed ({ws_url}): {e}")))?;
    Ok(stream)
}

async fn authenticate_ws(ws: &mut WsStream, jwt: &str, request_id: u64) -> Result<()> {
    let auth_msg = json!({
        "requestId": request_id,
        "http-method": "POST",
        "path": "/api/call/authentication",
        "data": { "jwt": jwt },
    })
    .to_string();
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

async fn perform_http_join(
    http: &reqwest::Client,
    parsed: &CmsMeetingUrl,
    effective_name: &str,
) -> Result<(CmsJoinResponse, Option<String>)> {
    // Step 1: Prime session cookie (`CMSINITIAL`) from landing page (best-effort).
    let mut cookie_header: Option<String> = None;
    if let Ok(landing) = http
        .get(format!("{}/", parsed.origin))
        .timeout(Duration::from_secs(8))
        .send()
        .await
    {
        let cookies: Vec<String> = landing
            .headers()
            .get_all(reqwest::header::SET_COOKIE)
            .iter()
            .filter_map(|v| v.to_str().ok())
            .filter_map(|s| s.split(';').next())
            .map(str::trim)
            .filter(|s| !s.is_empty())
            .map(ToString::to_string)
            .collect();
        if !cookies.is_empty() {
            cookie_header = Some(cookies.join("; "));
        }
    }

    // Step 2: Build exact CMS Web Bridge 3 `POST /api/join` request payload.
    let mut join_body = serde_json::Map::new();
    if let Some(id) = &parsed.numeric_id {
        join_body.insert("numericId".into(), json!(id));
    } else if let Some(uri) = &parsed.uri {
        join_body.insert("uri".into(), json!(uri));
    }
    if let Some(secret) = &parsed.secret {
        join_body.insert("secret".into(), json!(secret));
    } else if let Some(passcode) = &parsed.passcode {
        join_body.insert("passcode".into(), json!(passcode));
    }
    join_body.insert("displayName".into(), json!(effective_name));
    join_body.insert("trace".into(), json!(false));
    join_body.insert("userAgent".into(), json!("Chrome"));

    let join_url = format!("{}/api/join", parsed.origin);
    info!(
        target = %parsed.redacted_summary(),
        "Joining Cisco Meeting Server via POST /api/join"
    );
    let join_resp = http
        .post(&join_url)
        .timeout(Duration::from_secs(12))
        .json(&Value::Object(join_body))
        .send()
        .await
        .map_err(|e| CmsError::Http(format!("POST /api/join failed: {e}")))?;

    let status = join_resp.status();
    let extra_cookies: Vec<String> = join_resp
        .headers()
        .get_all(reqwest::header::SET_COOKIE)
        .iter()
        .filter_map(|v| v.to_str().ok())
        .filter_map(|s| s.split(';').next())
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .map(ToString::to_string)
        .collect();
    if !extra_cookies.is_empty() {
        cookie_header = Some(match cookie_header {
            Some(existing) => format!("{existing}; {}", extra_cookies.join("; ")),
            None => extra_cookies.join("; "),
        });
    }

    if !status.is_success() {
        let err_body = join_resp.text().await.unwrap_or_default();
        let detail = extract_error_detail(&err_body);
        return Err(match status.as_u16() {
            401 => CmsError::Unauthorized(detail),
            403 => CmsError::Forbidden(detail),
            404 => CmsError::NotFound(detail),
            code => CmsError::Http(format!("POST /api/join returned HTTP {code}: {detail}")),
        });
    }

    let join_data: CmsJoinResponse = join_resp
        .json()
        .await
        .map_err(|e| CmsError::Protocol(format!("invalid /api/join JSON response: {e}")))?;

    if join_data.jwt.trim().is_empty() {
        return Err(CmsError::Protocol(
            "POST /api/join returned an empty call JWT".into(),
        ));
    }

    Ok((join_data, cookie_header))
}

struct WsSessionParams {
    ws: WsStream,
    ws_url: String,
    parsed_url: CmsMeetingUrl,
    display_name: String,
    http: reqwest::Client,
    cookie_header: Option<String>,
    initial_jwt: String,
    claims: Arc<RwLock<CmsJwtClaims>>,
    turn_servers: Arc<RwLock<Vec<CmsTurnServer>>>,
    outbound_rx: mpsc::Receiver<OutboundRpc>,
    events_tx: broadcast::Sender<CmsEvent>,
    locally_closed: Arc<AtomicBool>,
}

async fn run_ws_session(params: WsSessionParams) {
    let WsSessionParams {
        mut ws,
        ws_url,
        parsed_url,
        display_name,
        http,
        mut cookie_header,
        initial_jwt: mut current_jwt,
        claims,
        turn_servers,
        mut outbound_rx,
        events_tx,
        locally_closed,
    } = params;
    let origin = parsed_url.origin.clone();
    let mut in_lobby = false;
    let mut reconnect_attempt: u32 = 0;

    const MAX_RECONNECT_ATTEMPTS: u32 = 15;
    const PING_INTERVAL: Duration = Duration::from_secs(15);
    const LIVENESS_TIMEOUT: Duration = Duration::from_secs(35);

    'outer: loop {
        let mut pending: HashMap<u64, oneshot::Sender<Result<RpcResponse>>> = HashMap::new();
        let mut server_ended = false;
        let mut move_jwt: Option<String> = None;
        let mut last_rx_at = tokio::time::Instant::now();
        let mut ping_ticker = tokio::time::interval(PING_INTERVAL);
        ping_ticker.set_missed_tick_behavior(tokio::time::MissedTickBehavior::Delay);
        ping_ticker.tick().await; // consume initial immediate tick

        loop {
            tokio::select! {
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
                    let Some(rpc) = maybe_out else {
                        break 'outer;
                    };
                    if let Err(e) = ws.send(WsMessage::Text(rpc.payload.into())).await {
                        let _ = rpc.reply.send(Err(CmsError::WebSocket(format!("WS send failed: {e}"))));
                        break;
                    }
                    pending.insert(rpc.request_id, rpc.reply);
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
                        match perform_http_join(&http, &parsed_url, &display_name).await {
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

enum PushAction {
    Continue,
    SessionEnded,
    CallMove(String),
}

/// Parses CMS `data` payloads which may be EITHER a JSON-encoded string (real CMS Web Bridge 3
/// behavior for `PUT /api/call/participants/{guid}`, `PUT /api/call/messageBoard/{guid}`,
/// `PUT /api/call/info/`) OR a direct JSON object.
fn parse_cms_json_data(data: Option<&Value>) -> Option<Value> {
    let val = data?;
    if let Some(s) = val.as_str() {
        serde_json::from_str::<Value>(s).ok()
    } else if val.is_object() || val.is_array() {
        Some(val.clone())
    } else {
        None
    }
}

fn handle_server_push(
    method: &str,
    path: &str,
    data: Option<&Value>,
    events_tx: &broadcast::Sender<CmsEvent>,
    in_lobby: &mut bool,
) -> PushAction {
    match (method, path) {
        ("POST", "/api/call/description/answer") => {
            if let Some(sdp) = data.and_then(|d| d.get("SDP")).and_then(Value::as_str) {
                let _ = events_tx.send(CmsEvent::RemoteSdpAnswer {
                    sdp: sdp.to_string(),
                });
            }
        }
        ("POST", "/api/call/streams/advertisement") => {
            info!(payload = ?data, "CMS pushed /api/call/streams/advertisement");
            if let Some(streams_val) = data.and_then(|d| d.get("streams")) {
                match serde_json::from_value::<Vec<CmsStreamAdvertisement>>(streams_val.clone()) {
                    Ok(streams) => {
                        let _ = events_tx.send(CmsEvent::StreamsAdvertised { streams });
                    }
                    Err(e) => {
                        warn!(error = %e, raw = %streams_val, "Failed to parse CMS streams/advertisement");
                    }
                }
            }
        }
        ("POST", "/api/call/streams/selection") => {
            if let Some(streams) = data
                .and_then(|d| d.get("streams"))
                .and_then(Value::as_array)
            {
                let extended_video_active = streams.iter().any(|s| {
                    s.get("purpose").and_then(Value::as_str) == Some("Extended")
                        && s.get("video").and_then(Value::as_bool).unwrap_or(false)
                });
                let _ = events_tx.send(CmsEvent::ServerStreamSelection {
                    extended_video_active,
                });
            }
        }
        ("POST", "/api/call/participation/status") => {
            if let Some(d) = data {
                let audio_blocked = d
                    .get("audioRemotelyBlocked")
                    .and_then(Value::as_bool)
                    .unwrap_or(false);
                let video_blocked = d
                    .get("videoRemotelyBlocked")
                    .and_then(Value::as_bool)
                    .unwrap_or(false);
                let awaiting_activation = d
                    .get("awaitingActivation")
                    .and_then(Value::as_bool)
                    .unwrap_or(false);
                let _ = events_tx.send(CmsEvent::RemoteMediaBlocked {
                    audio_blocked,
                    video_blocked,
                    awaiting_activation,
                });
                if awaiting_activation && !*in_lobby {
                    *in_lobby = true;
                    let _ = events_tx.send(CmsEvent::StateChanged(CmsSessionState::InLobby));
                } else if !awaiting_activation && *in_lobby {
                    *in_lobby = false;
                    let _ = events_tx.send(CmsEvent::StateChanged(CmsSessionState::Connected));
                }
            }
        }
        ("POST", "/api/call/session/end") => {
            let reason = data
                .and_then(|d| d.get("disconnectReason"))
                .and_then(Value::as_str)
                .map(ToString::to_string);
            let _ = events_tx.send(CmsEvent::SessionEnded { reason });
            return PushAction::SessionEnded;
        }
        ("POST", "/api/call/session/move") => {
            if let Some(jwt) = data.and_then(|d| d.get("jwt")).and_then(Value::as_str) {
                let _ = events_tx.send(CmsEvent::CallMove {
                    jwt: jwt.to_string(),
                });
                return PushAction::CallMove(jwt.to_string());
            }
        }
        ("PUT", "/api/call/info/") | ("PUT", "/api/call/info") => {
            if let Some(parsed) = parse_cms_json_data(data)
                && let Ok(info) = serde_json::from_value::<CmsCallInfo>(parsed)
            {
                let _ = events_tx.send(CmsEvent::CallInfoUpdated(info));
            }
        }
        ("PUT", p) if p.starts_with("/api/call/participants/") => {
            let guid = p.trim_start_matches("/api/call/participants/").to_string();
            if let Some(parsed) = parse_cms_json_data(data)
                && let Ok(mut participant) = serde_json::from_value::<CmsParticipant>(parsed)
            {
                participant.guid = guid;
                let _ = events_tx.send(CmsEvent::ParticipantUpsert(participant));
            }
        }
        ("DELETE", p) if p.starts_with("/api/call/participants/") => {
            let guid = p.trim_start_matches("/api/call/participants/").to_string();
            let _ = events_tx.send(CmsEvent::ParticipantRemoved { guid });
        }
        ("PUT", p)
            if p.starts_with("/api/call/messageBoard/")
                || p.starts_with("/api/call/directedmessage/") =>
        {
            let is_direct = p.starts_with("/api/call/directedmessage/");
            let message_guid = p.rsplit('/').next().unwrap_or_default().to_string();
            if let Some(parsed) = parse_cms_json_data(data) {
                let body = parsed
                    .get("body")
                    .and_then(Value::as_str)
                    .unwrap_or_default()
                    .to_string();
                if !body.is_empty() {
                    let participant_guid = parsed
                        .get("participantGuid")
                        .and_then(Value::as_str)
                        .unwrap_or_default()
                        .to_string();
                    let username = parsed
                        .get("username")
                        .and_then(Value::as_str)
                        .unwrap_or_default()
                        .to_string();
                    let display_name = parsed
                        .get("displayName")
                        .and_then(Value::as_str)
                        .unwrap_or("Participant")
                        .to_string();
                    let timestamp = parsed
                        .get("timestamp")
                        .and_then(Value::as_str)
                        .and_then(|s| DateTime::parse_from_rfc3339(s).ok())
                        .map(|dt| dt.with_timezone(&Utc))
                        .unwrap_or_else(Utc::now);
                    let _ = events_tx.send(CmsEvent::ChatMessage(CmsChatMessage {
                        message_guid,
                        participant_guid,
                        username,
                        display_name,
                        body,
                        timestamp,
                        is_direct,
                    }));
                }
            }
        }
        _ => {
            debug!(method, path, "Unhandled CMS Web Bridge 3 server push");
        }
    }
    PushAction::Continue
}

/// Builds a default CMS stream selection matching an advertised stream list.
pub fn build_default_stream_selection(
    advertised: &[CmsStreamAdvertisement],
    want_audio: bool,
    want_video: bool,
    want_presentation: bool,
) -> Vec<CmsStreamSelection> {
    let mut selections = Vec::new();
    for adv in advertised {
        let has_audio = adv
            .audio_stream_identifier
            .as_deref()
            .is_some_and(|s| !s.is_empty());
        let has_video = adv
            .video_stream_identifier
            .as_deref()
            .is_some_and(|s| !s.is_empty());
        match adv.purpose {
            CmsStreamPurpose::Main => {
                let audio = want_audio && has_audio;
                let video = want_video && has_video;
                if audio || video {
                    let layout = if video {
                        adv.layouts
                            .iter()
                            .find(|l| {
                                matches!(
                                    l.as_str(),
                                    "Default" | "All equal" | "Overlaid" | "Speaker only"
                                )
                            })
                            .or_else(|| adv.layouts.first())
                            .cloned()
                            .unwrap_or_else(|| "Default".to_string())
                    } else {
                        String::new()
                    };
                    selections.push(CmsStreamSelection {
                        purpose: CmsStreamPurpose::Main,
                        audio,
                        video,
                        layout,
                        width: 1280,
                        height: 720,
                        background_colour: "F2F4F5".to_string(),
                        no_go: Vec::new(),
                    });
                }
            }
            CmsStreamPurpose::Extended => {
                let video = want_presentation && has_video;
                if video {
                    let layout = adv
                        .layouts
                        .iter()
                        .find(|l| l.eq_ignore_ascii_case("Presentation"))
                        .or_else(|| adv.layouts.first())
                        .cloned()
                        .unwrap_or_else(|| "Presentation".to_string());
                    selections.push(CmsStreamSelection {
                        purpose: CmsStreamPurpose::Extended,
                        audio: false,
                        video: true,
                        layout,
                        width: 1920,
                        height: 1080,
                        background_colour: "F2F4F5".to_string(),
                        no_go: Vec::new(),
                    });
                }
            }
        }
    }
    selections
}
