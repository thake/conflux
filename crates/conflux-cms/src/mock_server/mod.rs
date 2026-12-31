//! Local axum HTTP + WebSocket mock of Cisco Meeting Server (CMS) Web Bridge 3.
//!
//! Used by automated core, fault-resilience, headless GTK4 UI E2E, and MITM protocol-diff
//! tests so every CMS wire flow (both `/invited.sf?id=...&secret=...` and
//! `/<locale>/meeting/<id>?passcode=...`, `/api/configuration`, `/api/join`, `/websockify/`
//! JSON-RPC, lobby waiting/denial, chat, raise hand, WebRTC SDP offer/answer, stream
//! advertisement/selection, WS drop reconnect, and server-initiated kick / screen-share stop)
//! is verified deterministically with zero external dependencies.

mod ui_html;
mod ws;

use axum::extract::State;
use axum::http::{HeaderMap, HeaderValue, StatusCode, header};
use axum::response::IntoResponse;
use axum::routing::{get, post};
use axum::{Json, Router};
use base64::Engine;
use jiff::Timestamp;
use serde_json::{Value, json};
use std::net::SocketAddr;
use std::pin::Pin;
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, AtomicU64};
use tokio::sync::Mutex;
use uuid::Uuid;

/// Async callback that accepts a client's Unified Plan SDP offer and returns an SDP answer.
///
/// Higher-layer tests (e.g. `conflux-core` / `conflux-ui`) can plug in a real `str0m`
/// `WebRtcPeer::accept_offer` so real DTLS-SRTP Opus/VP8 audio, webcam, and screen share
/// frames flow through the mock CMS server end-to-end!
pub type OfferAnswerHandler = Arc<
    dyn Fn(String) -> Pin<Box<dyn std::future::Future<Output = Option<String>> + Send>>
        + Send
        + Sync,
>;

#[derive(Clone, Default)]
pub struct MockCmsConfig {
    /// Expected numeric meeting ID (if `Some`, mismatches return 404).
    pub expected_numeric_id: Option<String>,
    /// Expected passcode (if `Some`, mismatches return 401).
    pub expected_passcode: Option<String>,
    /// Expected invite secret (if `Some`, mismatches return 401).
    pub expected_secret: Option<String>,
    /// Optional lobby waiting duration (ms) before admitting or denying the participant.
    pub lobby_delay_ms: Option<u64>,
    /// If `true` alongside `lobby_delay_ms`, deny the waiting participant via `session/end`.
    pub deny_lobby: bool,
    /// If `Some(ms)`, forcefully kick the participant via `POST /api/call/session/end`.
    pub kick_after_ms: Option<u64>,
    /// If `Some(ms)`, push `POST /api/call/streams/selection` stopping Extended screen share.
    pub stop_screenshare_after_ms: Option<u64>,
    /// If `Some(ms)`, simulate another presenter taking over CMS Extended screen share by pushing
    /// `POST /api/call/streams/selection` (`Extended: false`) AND `PUT /api/call/participants/{remote_guid}` (`sharing: true`).
    pub remote_presenter_takeover_after_ms: Option<u64>,
    /// If `true`, drop the first authenticated WebSocket once to exercise auto-reconnect.
    pub drop_ws_once: bool,
    /// If `Some(ms)`, drop the first authenticated WebSocket after `ms` (mid-call drop).
    pub drop_ws_after_ms: Option<u64>,
    /// If `true`, invalidate the issued JWT when dropping the WS so the client must refresh via `/api/join`.
    pub expire_jwt_on_drop: bool,
    /// If `true`, `POST /api/join` returns HTTP 500 to test server-error handling.
    pub fail_join_http_500: bool,
    /// If `true`, push duplicate `PUT /api/call/participants/{guid}` events for the remote peer.
    pub duplicate_participant_pushes: bool,
    /// If `Some(ms)`, push `POST /api/call/participation/status {"audioRemotelyBlocked": true}`.
    pub force_mute_audio_after_ms: Option<u64>,
    /// If `true`, return a malformed SDP answer on `POST /api/call/description/offer` to test graceful degradation.
    pub reject_sdp_answer: bool,
    /// Optional TURN relay server descriptors returned in `POST /api/join` `"turnServers"`.
    pub turn_servers: Vec<Value>,
    /// If `true`, mark the joining participant as a non-guest CMS host with full moderation rights.
    pub join_as_host: bool,
    /// If `Some(ms)`, move an already-connected participant into the lobby (`awaitingActivation: true`)
    /// and re-admit them (`awaitingActivation: false`) 250 ms later while media is active.
    pub mid_call_lobby_after_ms: Option<u64>,
    /// Optional custom WebRTC SDP offer -> answer handler (for real `str0m` loopback).
    pub offer_handler: Option<OfferAnswerHandler>,
}

pub(super) struct MockCmsState {
    pub(super) cfg: MockCmsConfig,
    pub(super) call_guid: String,
    pub(super) remote_guid: String,
    pub(super) issued_tokens: Mutex<Vec<(String, String, String)>>, // (jwt, participant_guid, display_name)
    pub(super) dropped_once: AtomicBool,
    pub(super) received_offers: Mutex<Vec<String>>,
    pub(super) received_selections: Mutex<Vec<Value>>,
    pub(super) received_size_hints: Mutex<Vec<Value>>,
    pub(super) received_candidates: Mutex<Vec<Value>>,
    pub(super) received_chats: Mutex<Vec<String>>,
    pub(super) received_http_leaves: Mutex<u64>,
    pub(super) received_moderation_ops: Mutex<Vec<(String, String, Value)>>,
    pub(super) protocol_violations: Mutex<Vec<String>>,
    pub(super) next_server_req_id: AtomicU64,
}

pub struct MockCmsServer {
    pub addr: SocketAddr,
    state: Arc<MockCmsState>,
    handle: tokio::task::JoinHandle<()>,
}

impl MockCmsServer {
    pub async fn start(cfg: MockCmsConfig) -> Self {
        let state = Arc::new(MockCmsState {
            cfg,
            call_guid: Uuid::new_v4().to_string(),
            remote_guid: Uuid::new_v4().to_string(),
            issued_tokens: Mutex::new(Vec::new()),
            dropped_once: AtomicBool::new(false),
            received_offers: Mutex::new(Vec::new()),
            received_selections: Mutex::new(Vec::new()),
            received_size_hints: Mutex::new(Vec::new()),
            received_candidates: Mutex::new(Vec::new()),
            received_chats: Mutex::new(Vec::new()),
            received_http_leaves: Mutex::new(0),
            received_moderation_ops: Mutex::new(Vec::new()),
            protocol_violations: Mutex::new(Vec::new()),
            next_server_req_id: AtomicU64::new(1000),
        });

        let app = Router::new()
            .route("/", get(landing_handler))
            .route("/invited.sf", get(landing_handler))
            .route("/meeting/{id}", get(landing_handler))
            .route("/{locale}/meeting/{id}", get(landing_handler))
            .route("/branding/strings.json", get(branding_handler))
            .route("/branding/en-us.json", get(branding_handler))
            .route("/api/configuration", get(config_handler))
            .route("/api/lookup", post(lookup_handler))
            .route("/api/clientAuditLog", post(audit_log_handler))
            .route("/api/eltaninauth", post(eltaninauth_handler))
            .route("/api/join", post(join_handler))
            .route("/api/calls/leave", post(http_leave_handler))
            .route("/websockify/", get(ws::ws_handler))
            .route("/websockify", get(ws::ws_handler))
            .with_state(Arc::clone(&state));

        let listener = tokio::net::TcpListener::bind("127.0.0.1:0")
            .await
            .expect("bind mock CMS listener");
        let addr = listener.local_addr().expect("mock CMS local addr");
        let handle = tokio::spawn(async move {
            let _ = axum::serve(listener, app).await;
        });
        Self {
            addr,
            state,
            handle,
        }
    }

    /// Returns a `/invited.sf?id=...&secret=...` join URL pointing at this mock server.
    pub fn invited_sf_url(&self, id: &str, secret: &str) -> String {
        format!("http://{}/invited.sf?id={id}&secret={secret}", self.addr)
    }

    /// Returns a `/en-US/meeting/<id>?passcode=<passcode>` join URL pointing at this mock server.
    pub fn locale_meeting_url(&self, locale: &str, id: &str, passcode: &str) -> String {
        format!(
            "http://{}/{locale}/meeting/{id}?passcode={passcode}",
            self.addr
        )
    }

    pub async fn received_offer_count(&self) -> usize {
        self.state.received_offers.lock().await.len()
    }

    pub async fn received_offers(&self) -> Vec<String> {
        self.state.received_offers.lock().await.clone()
    }

    pub async fn received_selection_count(&self) -> usize {
        self.state.received_selections.lock().await.len()
    }

    pub async fn received_size_hints(&self) -> Vec<Value> {
        self.state.received_size_hints.lock().await.clone()
    }

    pub async fn received_candidates(&self) -> Vec<Value> {
        self.state.received_candidates.lock().await.clone()
    }

    pub async fn received_http_leave_count(&self) -> u64 {
        *self.state.received_http_leaves.lock().await
    }

    pub async fn received_chats(&self) -> Vec<String> {
        self.state.received_chats.lock().await.clone()
    }

    pub async fn received_moderation_ops(&self) -> Vec<(String, String, Value)> {
        self.state.received_moderation_ops.lock().await.clone()
    }

    pub async fn protocol_violations(&self) -> Vec<String> {
        self.state.protocol_violations.lock().await.clone()
    }

    pub fn remote_participant_guid(&self) -> &str {
        &self.state.remote_guid
    }
}

impl Drop for MockCmsServer {
    fn drop(&mut self) {
        self.handle.abort();
    }
}

pub(super) async fn record_violation(state: &MockCmsState, msg: impl Into<String>) {
    state.protocol_violations.lock().await.push(msg.into());
}

pub(super) fn validate_browser_user_agent(headers: &HeaderMap) -> Result<(), String> {
    let ua = headers
        .get(header::USER_AGENT)
        .and_then(|v| v.to_str().ok())
        .map(str::trim)
        .unwrap_or("");
    if ua.is_empty() {
        return Err("missing User-Agent header".to_string());
    }
    let low = ua.to_ascii_lowercase();
    for forbidden in ["conflux", "reqwest", "curl", "python", "tungstenite"] {
        if low.contains(forbidden) {
            return Err(format!("non-browser User-Agent contains '{forbidden}'"));
        }
    }
    if !(ua.contains("Chrome/") || ua.contains("Firefox/") || ua.contains("Safari/")) {
        return Err(format!(
            "User-Agent does not emulate a standard desktop browser: '{ua}'"
        ));
    }
    Ok(())
}

pub(super) fn validate_ws_cookie_header(headers: &HeaderMap) -> Result<(), String> {
    let Some(raw) = headers.get(header::COOKIE).and_then(|v| v.to_str().ok()) else {
        return Ok(());
    };
    let mut cmsinitial_count = 0usize;
    for part in raw.split(';').map(str::trim).filter(|p| !p.is_empty()) {
        let key = part.split('=').next().unwrap_or("").trim();
        let low = key.to_ascii_lowercase();
        if matches!(
            low.as_str(),
            "path" | "domain" | "httponly" | "secure" | "samesite" | "max-age" | "expires"
        ) {
            return Err(format!(
                "malformed Cookie header contains Set-Cookie attribute '{key}'"
            ));
        }
        if key == "CMSINITIAL" {
            cmsinitial_count += 1;
        }
    }
    if cmsinitial_count > 1 {
        return Err(format!(
            "duplicate CMSINITIAL cookie in Cookie header ({cmsinitial_count} entries)"
        ));
    }
    Ok(())
}

async fn landing_handler(
    State(state): State<Arc<MockCmsState>>,
    req_headers: HeaderMap,
) -> impl IntoResponse {
    if let Err(err) = validate_browser_user_agent(&req_headers) {
        record_violation(&state, format!("GET landing: {err}")).await;
        return (
            StatusCode::BAD_REQUEST,
            HeaderMap::new(),
            format!(r#"{{"error":"invalidUserAgent","detail":"{err}"}}"#),
        );
    }
    let mut headers = HeaderMap::new();
    let cookie = format!("CMSINITIAL={}; Path=/; HttpOnly", Uuid::new_v4());
    if let Ok(val) = HeaderValue::from_str(&cookie) {
        headers.insert(header::SET_COOKIE, val);
    }
    headers.insert(
        header::CONTENT_TYPE,
        HeaderValue::from_static("text/html; charset=utf-8"),
    );
    (
        StatusCode::OK,
        headers,
        ui_html::MOCK_CMS_LANDING_HTML.to_string(),
    )
}

async fn branding_handler(
    State(state): State<Arc<MockCmsState>>,
    req_headers: HeaderMap,
) -> impl IntoResponse {
    if let Err(err) = validate_browser_user_agent(&req_headers) {
        record_violation(&state, format!("GET /branding: {err}")).await;
        return (
            StatusCode::BAD_REQUEST,
            Json(json!({ "error": "invalidUserAgent", "detail": err })),
        );
    }
    (StatusCode::OK, Json(json!({})))
}

async fn config_handler(
    State(state): State<Arc<MockCmsState>>,
    req_headers: HeaderMap,
) -> impl IntoResponse {
    if let Err(err) = validate_browser_user_agent(&req_headers) {
        record_violation(&state, format!("GET /api/configuration: {err}")).await;
        return (
            StatusCode::BAD_REQUEST,
            json!({ "error": "invalidUserAgent", "detail": err }).to_string(),
        );
    }
    let cfg_json = json!({
        "serverVersion": "3.9.0-mock",
        "guestAccess": true,
        "brandTitle": "Cisco Meeting Server"
    })
    .to_string();
    let encoded = base64::engine::general_purpose::STANDARD.encode(cfg_json.as_bytes());
    (StatusCode::OK, encoded)
}

async fn lookup_handler(
    State(state): State<Arc<MockCmsState>>,
    req_headers: HeaderMap,
) -> impl IntoResponse {
    if let Err(err) = validate_browser_user_agent(&req_headers) {
        record_violation(&state, format!("POST /api/lookup: {err}")).await;
        return (
            StatusCode::BAD_REQUEST,
            Json(json!({ "error": "invalidUserAgent", "detail": err })),
        );
    }
    (StatusCode::OK, Json(json!({ "name": "CMS Mock Meeting" })))
}

async fn audit_log_handler(
    State(state): State<Arc<MockCmsState>>,
    req_headers: HeaderMap,
) -> impl IntoResponse {
    if let Err(err) = validate_browser_user_agent(&req_headers) {
        record_violation(&state, format!("POST /api/clientAuditLog: {err}")).await;
        return StatusCode::BAD_REQUEST;
    }
    StatusCode::OK
}

async fn eltaninauth_handler(
    State(state): State<Arc<MockCmsState>>,
    req_headers: HeaderMap,
) -> impl IntoResponse {
    if let Err(err) = validate_browser_user_agent(&req_headers) {
        record_violation(&state, format!("POST /api/eltaninauth: {err}")).await;
        return StatusCode::BAD_REQUEST;
    }
    if !req_headers.contains_key(header::CONTENT_LENGTH) {
        record_violation(
            &state,
            "POST /api/eltaninauth: missing Content-Length header (real CMS returns 411)",
        )
        .await;
        return StatusCode::LENGTH_REQUIRED;
    }
    StatusCode::OK
}

async fn http_leave_handler(
    State(state): State<Arc<MockCmsState>>,
    req_headers: HeaderMap,
) -> impl IntoResponse {
    if let Err(err) = validate_browser_user_agent(&req_headers) {
        record_violation(&state, format!("POST /api/calls/leave: {err}")).await;
        return StatusCode::BAD_REQUEST;
    }
    let mut count = state.received_http_leaves.lock().await;
    *count += 1;
    StatusCode::OK
}

async fn join_handler(
    State(state): State<Arc<MockCmsState>>,
    req_headers: HeaderMap,
    Json(body): Json<Value>,
) -> impl IntoResponse {
    if let Err(err) = validate_browser_user_agent(&req_headers) {
        record_violation(&state, format!("POST /api/join: {err}")).await;
        return (
            StatusCode::BAD_REQUEST,
            Json(json!({ "error": "invalidUserAgent", "detail": err })),
        );
    }
    let body_ua = body
        .get("userAgent")
        .and_then(Value::as_str)
        .map(str::trim)
        .unwrap_or("");
    if body_ua.is_empty()
        || body_ua.to_ascii_lowercase().contains("conflux")
        || body_ua.to_ascii_lowercase().contains("reqwest")
    {
        let err = format!("invalid /api/join userAgent field: '{body_ua}'");
        record_violation(&state, format!("POST /api/join: {err}")).await;
        return (
            StatusCode::BAD_REQUEST,
            Json(json!({ "error": "invalidUserAgent", "detail": err })),
        );
    }
    if state.cfg.fail_join_http_500 {
        return (
            StatusCode::INTERNAL_SERVER_ERROR,
            Json(json!({ "error": "internalServerError" })),
        );
    }
    let numeric_id = body
        .get("numericId")
        .and_then(Value::as_str)
        .unwrap_or_default();
    let passcode = body.get("passcode").and_then(Value::as_str);
    let secret = body.get("secret").and_then(Value::as_str);
    let display_name = body
        .get("displayName")
        .and_then(Value::as_str)
        .unwrap_or("Guest")
        .to_string();

    if let Some(expected_id) = &state.cfg.expected_numeric_id
        && numeric_id != expected_id
    {
        return (
            StatusCode::NOT_FOUND,
            Json(json!({ "error": "meetingNotFound" })),
        );
    }

    if let Some(expected_pass) = &state.cfg.expected_passcode
        && passcode != Some(expected_pass.as_str())
    {
        return (
            StatusCode::UNAUTHORIZED,
            Json(json!({ "error": "invalidPasscode" })),
        );
    }

    if let Some(expected_sec) = &state.cfg.expected_secret
        && secret != Some(expected_sec.as_str())
    {
        return (
            StatusCode::UNAUTHORIZED,
            Json(json!({ "error": "invalidSecret" })),
        );
    }

    let participant_guid = Uuid::new_v4().to_string();
    let jwt = make_mock_jwt(&participant_guid, &state.call_guid, &display_name);
    state
        .issued_tokens
        .lock()
        .await
        .push((jwt.clone(), participant_guid, display_name));

    (
        StatusCode::OK,
        Json(json!({
            "jwt": jwt,
            "turnServers": state.cfg.turn_servers,
        })),
    )
}

fn make_mock_jwt(participant_guid: &str, call_guid: &str, name: &str) -> String {
    let header =
        base64::engine::general_purpose::URL_SAFE_NO_PAD.encode(br#"{"alg":"HS256","typ":"JWT"}"#);
    let payload_json = json!({
        "participantGuid": participant_guid,
        "callGuid": call_guid,
        "name": name,
        "sub": name.to_ascii_lowercase().replace(' ', "."),
        "exp": Timestamp::now().as_second() + 3600,
    })
    .to_string();
    let payload = base64::engine::general_purpose::URL_SAFE_NO_PAD.encode(payload_json.as_bytes());
    format!("{header}.{payload}.mock_signature")
}
