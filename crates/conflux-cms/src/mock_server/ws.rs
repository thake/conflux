use super::{
    MockCmsState, record_violation, validate_browser_user_agent, validate_ws_cookie_header,
};
use axum::extract::State;
use axum::extract::ws::{Message as AxumWsMsg, WebSocket, WebSocketUpgrade};
use axum::http::{HeaderMap, StatusCode};
use axum::response::IntoResponse;
use futures_util::{SinkExt, StreamExt};
use jiff::Timestamp;
use serde_json::{Value, json};
use std::sync::Arc;
use std::sync::atomic::Ordering;
use std::time::Duration;
use uuid::Uuid;

pub(super) async fn ws_handler(
    ws: WebSocketUpgrade,
    req_headers: HeaderMap,
    State(state): State<Arc<MockCmsState>>,
) -> impl IntoResponse {
    if let Err(err) = validate_browser_user_agent(&req_headers) {
        record_violation(&state, format!("GET /websockify/: {err}")).await;
        return (
            StatusCode::BAD_REQUEST,
            json!({ "error": "invalidUserAgent", "detail": err }).to_string(),
        )
            .into_response();
    }
    if let Err(err) = validate_ws_cookie_header(&req_headers) {
        record_violation(&state, format!("GET /websockify/: {err}")).await;
        return (
            StatusCode::BAD_REQUEST,
            json!({ "error": "malformedCookie", "detail": err }).to_string(),
        )
            .into_response();
    }
    ws.on_upgrade(move |socket| handle_ws(socket, state))
        .into_response()
}

fn parse_sdp_origin(sdp: &str) -> Option<(String, u64)> {
    let rest = sdp
        .lines()
        .map(str::trim)
        .find_map(|line| line.strip_prefix("o="))?;
    let mut parts = rest.split_whitespace();
    let _user = parts.next()?;
    let sess_id = parts.next()?.to_string();
    let ver = parts.next()?.parse::<u64>().ok()?;
    Some((sess_id, ver))
}

fn validate_offer_payload(
    raw_offer_sdp: &str,
    data: Option<&Value>,
    last_sdp_origin: &mut Option<(String, u64)>,
) -> Result<(), String> {
    if !raw_offer_sdp.trim_start().starts_with("v=0") {
        return Err("SDP offer missing v=0".to_string());
    }
    if let Some((sess_id, ver)) = parse_sdp_origin(raw_offer_sdp) {
        if let Some((prev_id, prev_ver)) = last_sdp_origin.as_ref()
            && *prev_id == sess_id
            && ver <= *prev_ver
        {
            return Err(format!(
                "non-monotonic SDP o= version on re-offer for session {sess_id} (prev={prev_ver}, got={ver})"
            ));
        }
        *last_sdp_origin = Some((sess_id, ver));
    }
    if let Some(cands) = data
        .and_then(|d| d.get("candidates"))
        .and_then(Value::as_array)
    {
        for (i, c) in cands.iter().enumerate() {
            if c.get("candidate").and_then(Value::as_str).is_none()
                || c.get("sdpMLineIndex").and_then(Value::as_u64).is_none()
            {
                return Err(format!(
                    "offer data.candidates[{i}] missing required 'candidate' or 'sdpMLineIndex'"
                ));
            }
        }
    }
    Ok(())
}

fn validate_stream_selection_payload(data: Option<&Value>) -> Result<(), String> {
    let Some(streams) = data
        .and_then(|d| d.get("streams"))
        .and_then(Value::as_array)
    else {
        return Err("stream selection missing 'streams' array".to_string());
    };
    for (i, s) in streams.iter().enumerate() {
        if s.get("noGo").is_some() {
            return Err(format!(
                "streams[{i}] used camelCase 'noGo' instead of Cisco snake_case 'no_go'"
            ));
        }
    }
    Ok(())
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

fn merge_oob_candidates_into_sdp(raw_offer_sdp: &str, data: Option<&Value>) -> String {
    if !raw_offer_sdp.contains("a=candidate:")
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
                let idx = c.get("sdpMLineIndex").and_then(Value::as_u64).unwrap_or(0) as usize;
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
        raw_offer_sdp.to_string()
    }
}

async fn resolve_offer_answer(state: &MockCmsState, offer_sdp: &str) -> String {
    if state.cfg.reject_sdp_answer {
        "v=0\r\nCORRUPTED_SDP_ANSWER\r\n".to_string()
    } else if let Some(handler) = &state.cfg.offer_handler {
        handler(offer_sdp.to_string())
            .await
            .unwrap_or_else(|| synthetic_answer_for(offer_sdp))
    } else {
        synthetic_answer_for(offer_sdp)
    }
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
    let mut advertised_on_this_ws = false;
    let mut last_sdp_origin: Option<(String, u64)> = None;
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

                if (method, path) == ("POST", "/api/call/webrtc/offer") {
                    let raw_offer_sdp = data
                        .and_then(|d| d.get("SDP").or_else(|| d.get("sdp")))
                        .and_then(Value::as_str)
                        .unwrap_or_default();
                    if let Err(err) =
                        validate_offer_payload(raw_offer_sdp, data, &mut last_sdp_origin)
                    {
                        record_violation(&state, format!("POST {path}: {err}")).await;
                        let ack = json!({
                            "requestId": req_id,
                            "status": 400,
                            "data": { "error": "invalidOffer", "detail": err }
                        })
                        .to_string();
                        if sink.send(AxumWsMsg::Text(ack.into())).await.is_err() {
                            break;
                        }
                        continue;
                    }
                    let offer_sdp = merge_oob_candidates_into_sdp(raw_offer_sdp, data);
                    state.received_offers.lock().await.push(offer_sdp.clone());
                    let answer_sdp = resolve_offer_answer(&state, &offer_sdp).await;
                    let ack = json!({
                        "requestId": req_id,
                        "status": 200,
                        "data": { "sdp": answer_sdp, "SDP": answer_sdp }
                    })
                    .to_string();
                    if sink.send(AxumWsMsg::Text(ack.into())).await.is_err() {
                        break;
                    }
                    continue;
                }

                if (method, path) == ("POST", "/api/call/description/offer") {
                    let raw_offer_sdp = data
                        .and_then(|d| d.get("SDP").or_else(|| d.get("sdp")))
                        .and_then(Value::as_str)
                        .unwrap_or_default();
                    if let Err(err) =
                        validate_offer_payload(raw_offer_sdp, data, &mut last_sdp_origin)
                    {
                        record_violation(&state, format!("POST {path}: {err}")).await;
                        let ack = json!({
                            "requestId": req_id,
                            "status": 400,
                            "data": { "error": "invalidOffer", "detail": err }
                        })
                        .to_string();
                        if sink.send(AxumWsMsg::Text(ack.into())).await.is_err() {
                            break;
                        }
                        continue;
                    }
                }

                if (method, path) == ("POST", "/api/call/streams/selection") {
                    if !advertised_on_this_ws {
                        let err = "POST /api/call/streams/selection sent before /api/call/streams/advertisement on this WS session (real CMS returns 500)";
                        record_violation(&state, err).await;
                        let ack = json!({
                            "requestId": req_id,
                            "status": 500,
                            "data": { "error": "staleStreamAdvertisement", "detail": err }
                        })
                        .to_string();
                        if sink.send(AxumWsMsg::Text(ack.into())).await.is_err() {
                            break;
                        }
                        continue;
                    }
                    if let Err(err) = validate_stream_selection_payload(data) {
                        record_violation(&state, format!("POST {path}: {err}")).await;
                        let ack = json!({
                            "requestId": req_id,
                            "status": 400,
                            "data": { "error": "invalidStreamSelection", "detail": err }
                        })
                        .to_string();
                        if sink.send(AxumWsMsg::Text(ack.into())).await.is_err() {
                            break;
                        }
                        continue;
                    }
                }

                let ack = json!({ "requestId": req_id, "status": 200, "data": {} }).to_string();
                if sink.send(AxumWsMsg::Text(ack.into())).await.is_err() {
                    break;
                }

                match (method, path) {
                    ("POST", "/api/call/description/offer") => {
                        let raw_offer_sdp = data
                            .and_then(|d| d.get("SDP").or_else(|| d.get("sdp")))
                            .and_then(Value::as_str)
                            .unwrap_or_default();
                        let offer_sdp = merge_oob_candidates_into_sdp(raw_offer_sdp, data);
                        state.received_offers.lock().await.push(offer_sdp.clone());

                        let answer_sdp = resolve_offer_answer(&state, &offer_sdp).await;
                        let _ = send_push(
                            &mut sink,
                            &state,
                            "POST",
                            "/api/call/description/answer",
                            json!({ "SDP": answer_sdp }),
                        )
                        .await;

                        // Advertise Main (audio+video) and Extended (presentation) streams.
                        if send_push(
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
                        .await
                        {
                            advertised_on_this_ws = true;
                        }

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
                    ("POST", "/api/call/streams/size_hint") => {
                        if let Some(d) = data {
                            state.received_size_hints.lock().await.push(d.clone());
                        }
                    }
                    ("POST", "/api/call/description/candidates") => {
                        if let Some(d) = data {
                            state.received_candidates.lock().await.push(d.clone());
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
                    ("PUT", "/api/call/me/handRaised") => {
                        let raised = data
                            .and_then(|d| d.get("handRaised"))
                            .and_then(Value::as_bool)
                            .unwrap_or(false);
                        self_hand_status = if raised { "raised" } else { "lowered" }.to_string();
                        let _ = send_push(
                            &mut sink,
                            &state,
                            "PUT",
                            &format!("/api/call/participants/{self_guid}"),
                            push_self(self_audio_muted, &self_hand_status),
                        )
                        .await;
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
                    ("POST", "/api/call/messageBoard") | ("POST", "/api/call/chat/messages") => {
                        if let Some(body) = data
                            .and_then(|d| d.get("body").or_else(|| d.get("text")))
                            .and_then(Value::as_str)
                        {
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
                    ("DELETE", "/api/call")
                    | ("POST", "/api/call/session/end")
                    | ("POST", "/api/call/leave") => {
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
