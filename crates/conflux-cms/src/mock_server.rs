//! Local axum HTTP + WebSocket mock of Cisco Meeting Server (CMS) Web Bridge 3.
//!
//! Used by automated core, fault-resilience, and headless GTK4 UI E2E tests so every CMS
//! wire flow (both `/invited.sf?id=...&secret=...` and `/<locale>/meeting/<id>?passcode=...`,
//! `/api/configuration`, `/api/join`, `/websockify/` JSON-RPC, lobby waiting/denial, chat,
//! raise hand, WebRTC SDP offer/answer, stream advertisement/selection, WS drop reconnect,
//! and server-initiated kick / screen-share stop) is verified deterministically with zero
//! external dependencies.

use axum::extract::State;
use axum::extract::ws::{Message as AxumWsMsg, WebSocket, WebSocketUpgrade};
use axum::http::{HeaderMap, HeaderValue, StatusCode, header};
use axum::response::IntoResponse;
use axum::routing::{get, post};
use axum::{Json, Router};
use base64::Engine;
use futures_util::{SinkExt, StreamExt};
use jiff::Timestamp;
use serde_json::{Value, json};
use std::net::SocketAddr;
use std::pin::Pin;
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::time::Duration;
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

struct MockCmsState {
    cfg: MockCmsConfig,
    call_guid: String,
    remote_guid: String,
    issued_tokens: Mutex<Vec<(String, String, String)>>, // (jwt, participant_guid, display_name)
    dropped_once: AtomicBool,
    received_offers: Mutex<Vec<String>>,
    received_selections: Mutex<Vec<Value>>,
    received_chats: Mutex<Vec<String>>,
    received_moderation_ops: Mutex<Vec<(String, String, Value)>>,
    next_server_req_id: AtomicU64,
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
            received_chats: Mutex::new(Vec::new()),
            received_moderation_ops: Mutex::new(Vec::new()),
            next_server_req_id: AtomicU64::new(1000),
        });

        let app = Router::new()
            .route("/", get(landing_handler))
            .route("/invited.sf", get(landing_handler))
            .route("/meeting/{id}", get(landing_handler))
            .route("/{locale}/meeting/{id}", get(landing_handler))
            .route("/api/configuration", get(config_handler))
            .route(
                "/api/lookup",
                post(|| async { (StatusCode::OK, Json(json!({ "name": "CMS Mock Meeting" }))) }),
            )
            .route("/api/clientAuditLog", post(|| async { StatusCode::OK }))
            .route("/api/eltaninauth", post(|| async { StatusCode::OK }))
            .route("/api/join", post(join_handler))
            .route("/websockify/", get(ws_handler))
            .route("/websockify", get(ws_handler))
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

    pub async fn received_chats(&self) -> Vec<String> {
        self.state.received_chats.lock().await.clone()
    }

    pub async fn received_moderation_ops(&self) -> Vec<(String, String, Value)> {
        self.state.received_moderation_ops.lock().await.clone()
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

async fn landing_handler() -> impl IntoResponse {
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
        "<!doctype html><html><head><title>Cisco Meeting Server web app</title></head><body></body></html>",
    )
}

async fn config_handler() -> impl IntoResponse {
    let cfg_json = json!({
        "serverVersion": "3.9.0-mock",
        "guestAccess": true,
        "brandTitle": "Cisco Meeting Server"
    })
    .to_string();
    let encoded = base64::engine::general_purpose::STANDARD.encode(cfg_json.as_bytes());
    (StatusCode::OK, encoded)
}

async fn join_handler(
    State(state): State<Arc<MockCmsState>>,
    Json(body): Json<Value>,
) -> impl IntoResponse {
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

async fn ws_handler(
    ws: WebSocketUpgrade,
    State(state): State<Arc<MockCmsState>>,
) -> impl IntoResponse {
    ws.on_upgrade(move |socket| handle_ws(socket, state))
}

async fn send_push(
    sink: &mut futures_util::stream::SplitSink<WebSocket, AxumWsMsg>,
    state: &MockCmsState,
    method: &str,
    path: &str,
    data: Value,
) -> bool {
    let req_id = state.next_server_req_id.fetch_add(1, Ordering::Relaxed);
    let msg = json!({
        "requestId": req_id,
        "http-method": method,
        "path": path,
        "data": data,
    })
    .to_string();
    sink.send(AxumWsMsg::Text(msg.into())).await.is_ok()
}

async fn handle_ws(socket: WebSocket, state: Arc<MockCmsState>) {
    let (mut sink, mut stream) = socket.split();

    // Wait for `POST /api/call/authentication`.
    let (self_guid, self_name) = loop {
        let Some(Ok(frame)) = stream.next().await else {
            return;
        };
        let AxumWsMsg::Text(txt) = frame else {
            continue;
        };
        let Ok(val) = serde_json::from_str::<Value>(&txt) else {
            continue;
        };
        let req_id = val.get("requestId").and_then(Value::as_u64).unwrap_or(1);
        if val.get("path").and_then(Value::as_str) == Some("/api/call/authentication") {
            let jwt = val
                .get("data")
                .and_then(|d| d.get("jwt"))
                .and_then(Value::as_str)
                .unwrap_or_default();
            let found = state
                .issued_tokens
                .lock()
                .await
                .iter()
                .find(|(t, _, _)| t == jwt)
                .cloned();
            if let Some((_, guid, name)) = found {
                let ack = json!({ "requestId": req_id, "status": 200, "data": {} }).to_string();
                if sink.send(AxumWsMsg::Text(ack.into())).await.is_err() {
                    return;
                }
                break (guid, name);
            } else {
                let err = json!({ "requestId": req_id, "status": 401, "data": { "error": "invalidJwt" } }).to_string();
                let _ = sink.send(AxumWsMsg::Text(err.into())).await;
                return;
            }
        }
    };

    // Optional lobby simulation.
    if let Some(delay_ms) = state.cfg.lobby_delay_ms {
        let _ = send_push(
            &mut sink,
            &state,
            "POST",
            "/api/call/participation/status",
            json!({
                "audioRemotelyBlocked": false,
                "videoRemotelyBlocked": false,
                "awaitingActivation": true
            }),
        )
        .await;
        tokio::time::sleep(Duration::from_millis(delay_ms)).await;
        if state.cfg.deny_lobby {
            let _ = send_push(
                &mut sink,
                &state,
                "POST",
                "/api/call/session/end",
                json!({ "disconnectReason": "deniedFromLobby" }),
            )
            .await;
            return;
        }
        let _ = send_push(
            &mut sink,
            &state,
            "POST",
            "/api/call/participation/status",
            json!({
                "audioRemotelyBlocked": false,
                "videoRemotelyBlocked": false,
                "awaitingActivation": false
            }),
        )
        .await;
    }

    // Push initial call info + roster (self + remote presenter) matching real CMS stringified JSON!
    let _ = send_push(
        &mut sink,
        &state,
        "PUT",
        "/api/call/info/",
        Value::String(
            json!({
                "name": "CMS Mock Meeting",
                "locked": false,
                "recordingActive": false,
                "streamingActive": false
            })
            .to_string(),
        ),
    )
    .await;

    let mut self_audio_muted = false;
    let mut self_hand_status = "lowered".to_string();
    let self_is_host = state.cfg.join_as_host;
    let push_self = |muted: bool, hand: &str| {
        Value::String(
            json!({
                "displayName": self_name,
                "uri": "local@cms.mock",
                "audioMuted": muted,
                "audioBlocked": false,
                "videoBlocked": false,
                "audioOnly": false,
                "speaking": false,
                "sharing": false,
                "awaitingActivation": false,
                "guest": !self_is_host,
                "isHost": self_is_host,
                "canMuteOthers": self_is_host,
                "canRemoveOthers": self_is_host,
                "canAdmitOthers": self_is_host,
                "handStatus": hand,
                "state": "connected"
            })
            .to_string(),
        )
    };
    let _ = send_push(
        &mut sink,
        &state,
        "PUT",
        &format!("/api/call/participants/{self_guid}"),
        push_self(self_audio_muted, &self_hand_status),
    )
    .await;

    let remote_payload = Value::String(
        json!({
            "displayName": "CMS Remote Presenter",
            "uri": "presenter@cms.mock",
            "audioMuted": false,
            "audioBlocked": false,
            "videoBlocked": false,
            "audioOnly": false,
            "speaking": true,
            "sharing": false,
            "awaitingActivation": false,
            "guest": false,
            "handStatus": "lowered",
            "state": "connected"
        })
        .to_string(),
    );
    let remote_repeat = if state.cfg.duplicate_participant_pushes {
        3
    } else {
        1
    };
    for _ in 0..remote_repeat {
        let _ = send_push(
            &mut sink,
            &state,
            "PUT",
            &format!("/api/call/participants/{}", state.remote_guid),
            remote_payload.clone(),
        )
        .await;
    }

    // Optional transient WS drop right after initial state to exercise client auto-reconnect.
    if state.cfg.drop_ws_once && !state.dropped_once.swap(true, Ordering::SeqCst) {
        tokio::time::sleep(Duration::from_millis(80)).await;
        if state.cfg.expire_jwt_on_drop {
            state.issued_tokens.lock().await.clear();
        }
        let _ = sink.close().await;
        return;
    }

    let (timer_tx, mut timer_rx) = tokio::sync::mpsc::channel::<(&'static str, Value)>(8);
    if let Some(drop_ms) = state.cfg.drop_ws_after_ms
        && !state.dropped_once.swap(true, Ordering::SeqCst)
    {
        let tx = timer_tx.clone();
        tokio::spawn(async move {
            tokio::time::sleep(Duration::from_millis(drop_ms)).await;
            let _ = tx.send(("__drop_ws__", Value::Null)).await;
        });
    }
    if let Some(mute_ms) = state.cfg.force_mute_audio_after_ms {
        let tx = timer_tx.clone();
        tokio::spawn(async move {
            tokio::time::sleep(Duration::from_millis(mute_ms)).await;
            let _ = tx
                .send((
                    "/api/call/participation/status",
                    json!({
                        "audioRemotelyBlocked": true,
                        "videoRemotelyBlocked": false,
                        "awaitingActivation": false
                    }),
                ))
                .await;
        });
    }
    if let Some(kick_ms) = state.cfg.kick_after_ms {
        let tx = timer_tx.clone();
        tokio::spawn(async move {
            tokio::time::sleep(Duration::from_millis(kick_ms)).await;
            let _ = tx
                .send((
                    "/api/call/session/end",
                    json!({ "disconnectReason": "removedByHost" }),
                ))
                .await;
        });
    }
    if let Some(stop_ss_ms) = state.cfg.stop_screenshare_after_ms {
        let tx = timer_tx.clone();
        tokio::spawn(async move {
            tokio::time::sleep(Duration::from_millis(stop_ss_ms)).await;
            let _ = tx
                .send((
                    "/api/call/streams/selection",
                    json!({
                        "streams": [
                            { "purpose": "Main", "audio": true, "video": true },
                            { "purpose": "Extended", "audio": false, "video": false }
                        ]
                    }),
                ))
                .await;
        });
    }

    if let Some(takeover_ms) = state.cfg.remote_presenter_takeover_after_ms {
        let tx = timer_tx.clone();
        tokio::spawn(async move {
            tokio::time::sleep(Duration::from_millis(takeover_ms)).await;
            let _ = tx
                .send((
                    "/api/call/streams/selection",
                    json!({
                        "streams": [
                            { "purpose": "Main", "audio": true, "video": true },
                            { "purpose": "Extended", "audio": false, "video": false }
                        ]
                    }),
                ))
                .await;
            let _ = tx.send(("__remote_takeover__", Value::Null)).await;
        });
    }

    let mut lobby_cycle_spawned = false;
    loop {
        tokio::select! {
            Some((path, data)) = timer_rx.recv() => {
                if path == "__drop_ws__" {
                    if state.cfg.expire_jwt_on_drop {
                        state.issued_tokens.lock().await.clear();
                    }
                    let _ = sink.close().await;
                    break;
                }
                if path == "__remote_takeover__" {
                    let remote_sharing_payload = Value::String(
                        json!({
                            "displayName": "CMS Remote Presenter",
                            "uri": "presenter@cms.mock",
                            "audioMuted": false,
                            "audioBlocked": false,
                            "videoBlocked": false,
                            "audioOnly": false,
                            "speaking": true,
                            "sharing": true,
                            "awaitingActivation": false,
                            "guest": false,
                            "handStatus": "lowered",
                            "state": "connected"
                        })
                        .to_string(),
                    );
                    let _ = send_push(
                        &mut sink,
                        &state,
                        "PUT",
                        &format!("/api/call/participants/{}", state.remote_guid),
                        remote_sharing_payload,
                    )
                    .await;
                    continue;
                }
                let _ = send_push(&mut sink, &state, "POST", path, data).await;
                if path == "/api/call/session/end" {
                    break;
                }
            }
            maybe_in = stream.next() => {
                let Some(Ok(frame)) = maybe_in else {
                    break;
                };
                let AxumWsMsg::Text(txt) = frame else {
                    continue;
                };
                let Ok(val) = serde_json::from_str::<Value>(&txt) else {
                    continue;
                };
                let Some(method) = val.get("http-method").and_then(Value::as_str) else {
                    // Client ACK for our server push.
                    continue;
                };
                let path = val.get("path").and_then(Value::as_str).unwrap_or_default();
                let req_id = val.get("requestId").and_then(Value::as_u64).unwrap_or(0);
                let data = val.get("data");

                let ack = json!({ "requestId": req_id, "status": 200, "data": {} }).to_string();
                if sink.send(AxumWsMsg::Text(ack.into())).await.is_err() {
                    break;
                }

                match (method, path) {
                    ("POST", "/api/call/description/offer") => {
                        let raw_offer_sdp = data
                            .and_then(|d| d.get("SDP"))
                            .and_then(Value::as_str)
                            .unwrap_or_default()
                            .to_string();
                        let offer_sdp = if !raw_offer_sdp.contains("a=candidate:")
                            && let Some(cands) = data
                                .and_then(|d| d.get("candidates"))
                                .and_then(Value::as_array)
                        {
                            // Merge out-of-band `data.candidates` into SDP for local `str0m` offer_handler
                            // (matching real Acano CMS behavior when offer SDP omits inline candidates).
                            let mut by_mline: std::collections::HashMap<usize, Vec<String>> =
                                std::collections::HashMap::new();
                            for c in cands {
                                if let Some(cand_str) = c.get("candidate").and_then(Value::as_str) {
                                    let idx = c
                                        .get("sdpMLineIndex")
                                        .and_then(Value::as_u64)
                                        .unwrap_or(0) as usize;
                                    let line = if cand_str.starts_with("a=") {
                                        cand_str.to_string()
                                    } else {
                                        format!("a={cand_str}")
                                    };
                                    by_mline.entry(idx).or_default().push(line);
                                }
                            }
                            let mut merged = String::with_capacity(raw_offer_sdp.len() + 512);
                            let mut mline_idx: Option<usize> = None;
                            let mut inserted = false;
                            for l in raw_offer_sdp.lines() {
                                if l.starts_with("m=") {
                                    mline_idx = Some(mline_idx.map_or(0, |n| n + 1));
                                    inserted = false;
                                }
                                merged.push_str(l);
                                merged.push_str("\r\n");
                                if !inserted
                                    && l.starts_with("c=")
                                    && let Some(idx) = mline_idx
                                    && let Some(lines) = by_mline.get(&idx)
                                {
                                    for cl in lines {
                                        merged.push_str(cl);
                                        merged.push_str("\r\n");
                                    }
                                    inserted = true;
                                }
                            }
                            merged
                        } else {
                            raw_offer_sdp
                        };
                        state.received_offers.lock().await.push(offer_sdp.clone());

                        let answer_sdp = if state.cfg.reject_sdp_answer {
                            "v=0\r\nCORRUPTED_SDP_ANSWER\r\n".to_string()
                        } else if let Some(handler) = &state.cfg.offer_handler {
                            handler(offer_sdp.clone()).await.unwrap_or_else(|| synthetic_answer_for(&offer_sdp))
                        } else {
                            synthetic_answer_for(&offer_sdp)
                        };

                        let _ = send_push(
                            &mut sink,
                            &state,
                            "POST",
                            "/api/call/description/answer",
                            json!({ "SDP": answer_sdp }),
                        )
                        .await;

                        // Advertise Main (audio+video) and Extended (presentation) streams.
                        let _ = send_push(
                            &mut sink,
                            &state,
                            "POST",
                            "/api/call/streams/advertisement",
                            json!({
                                "streams": [
                                    {
                                        "purpose": "Main",
                                        "audioStreamIdentifier": "0",
                                        "videoStreamIdentifier": "1",
                                        "layouts": ["Default", "All equal", "Speaker only"]
                                    },
                                    {
                                        "purpose": "Extended",
                                        "videoStreamIdentifier": "2",
                                        "layouts": ["Presentation"],
                                        "sourceWidth": 1920,
                                        "sourceHeight": 1080
                                    }
                                ]
                            }),
                        )
                        .await;

                        if let Some(lobby_ms) = state.cfg.mid_call_lobby_after_ms
                            && !lobby_cycle_spawned
                        {
                            lobby_cycle_spawned = true;
                            let tx = timer_tx.clone();
                            tokio::spawn(async move {
                                tokio::time::sleep(Duration::from_millis(lobby_ms)).await;
                                let _ = tx
                                    .send((
                                        "/api/call/participation/status",
                                        json!({
                                            "audioRemotelyBlocked": false,
                                            "videoRemotelyBlocked": false,
                                            "awaitingActivation": true
                                        }),
                                    ))
                                    .await;
                                tokio::time::sleep(Duration::from_millis(250)).await;
                                let _ = tx
                                    .send((
                                        "/api/call/participation/status",
                                        json!({
                                            "audioRemotelyBlocked": false,
                                            "videoRemotelyBlocked": false,
                                            "awaitingActivation": false
                                        }),
                                    ))
                                    .await;
                            });
                        }
                    }
                    ("POST", "/api/call/streams/selection") => {
                        if let Some(d) = data {
                            state.received_selections.lock().await.push(d.clone());
                        }
                    }
                    ("POST", "/api/call/status") => {
                        if let Some(m) = data.and_then(|d| d.get("audioMuted")).and_then(Value::as_bool) {
                            self_audio_muted = m;
                            let _ = send_push(
                                &mut sink,
                                &state,
                                "PUT",
                                &format!("/api/call/participants/{self_guid}"),
                                push_self(self_audio_muted, &self_hand_status),
                            )
                            .await;
                        }
                    }
                    ("PUT", p) if p == format!("/api/call/participants/{self_guid}") => {
                        if let Some(hs) = data.and_then(|d| d.get("handStatus")).and_then(Value::as_str) {
                            self_hand_status = hs.to_string();
                            let _ = send_push(
                                &mut sink,
                                &state,
                                "PUT",
                                &format!("/api/call/participants/{self_guid}"),
                                push_self(self_audio_muted, &self_hand_status),
                            )
                            .await;
                        }
                    }
                    ("PUT", p) if p.starts_with("/api/call/participants/") => {
                        let target_guid = p.trim_start_matches("/api/call/participants/");
                        let payload = data.cloned().unwrap_or(Value::Null);
                        state
                            .received_moderation_ops
                            .lock()
                            .await
                            .push(("PUT".into(), p.to_string(), payload.clone()));
                        if target_guid == state.remote_guid {
                            let muted = payload
                                .get("audioMuted")
                                .and_then(Value::as_bool)
                                .unwrap_or(false);
                            let important = payload
                                .get("isImportant")
                                .and_then(Value::as_bool)
                                .unwrap_or(false);
                            let awaiting = payload
                                .get("awaitingActivation")
                                .and_then(Value::as_bool)
                                .unwrap_or(false);
                            let updated = Value::String(
                                json!({
                                    "displayName": "CMS Remote Presenter",
                                    "uri": "presenter@cms.mock",
                                    "audioMuted": muted,
                                    "audioBlocked": false,
                                    "videoBlocked": false,
                                    "audioOnly": false,
                                    "speaking": !muted,
                                    "sharing": false,
                                    "awaitingActivation": awaiting,
                                    "guest": false,
                                    "isImportant": important,
                                    "handStatus": "lowered",
                                    "state": "connected"
                                })
                                .to_string(),
                            );
                            let _ = send_push(&mut sink, &state, "PUT", p, updated).await;
                        }
                    }
                    ("DELETE", p) if p.starts_with("/api/call/participants/") => {
                        state
                            .received_moderation_ops
                            .lock()
                            .await
                            .push(("DELETE".into(), p.to_string(), Value::Null));
                        let _ = send_push(&mut sink, &state, "DELETE", p, Value::Null).await;
                    }
                    ("PUT", "/api/call/info/") | ("PUT", "/api/call/info") => {
                        state.received_moderation_ops.lock().await.push((
                            "PUT".into(),
                            path.to_string(),
                            data.cloned().unwrap_or(Value::Null),
                        ));
                    }
                    ("POST", "/api/call/messageBoard") => {
                        if let Some(body) = data.and_then(|d| d.get("body")).and_then(Value::as_str) {
                            state.received_chats.lock().await.push(body.to_string());
                            let msg_guid = Uuid::new_v4().to_string();
                            let payload = Value::String(
                                json!({
                                    "body": body,
                                    "participantGuid": self_guid,
                                    "username": self_name.to_ascii_lowercase(),
                                    "displayName": self_name,
                                    "timestamp": Timestamp::now().to_string(),
                                    "avatar": { "text": "CF", "colour": "Blue" }
                                })
                                .to_string(),
                            );
                            let _ = send_push(
                                &mut sink,
                                &state,
                                "PUT",
                                &format!("/api/call/messageBoard/{msg_guid}"),
                                payload,
                            )
                            .await;
                        }
                    }
                    ("DELETE", "/api/call") | ("POST", "/api/call/session/end") => {
                        break;
                    }
                    _ => {}
                }
            }
        }
    }
}

fn synthetic_answer_for(offer_sdp: &str) -> String {
    let mut out = String::new();
    for line in offer_sdp.lines() {
        if line.starts_with("a=setup:actpass") {
            out.push_str("a=setup:active\r\n");
        } else {
            out.push_str(line);
            out.push_str("\r\n");
        }
    }
    if out.is_empty() {
        "v=0\r\no=- 0 0 IN IP4 127.0.0.1\r\ns=CMS Mock\r\nt=0 0\r\n".to_string()
    } else {
        out
    }
}
