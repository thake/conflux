//! Pure-Rust LiveKit RTC WebSocket signaling client (`livekit-protocol` over `/rtc`).
//!
//! Speaks LiveKit's official protobuf signaling protocol without pulling in C++ `libwebrtc`,
//! pairing directly with Conflux's pure-Rust `str0m` DTLS-SRTP WebRTC peer (`conflux-media::webrtc`).

use crate::error::{LiveKitError, Result};
use futures_util::{SinkExt, StreamExt};
use livekit_protocol as lk;
use prost::Message as ProstMessage;
use serde_json::json;
use std::collections::HashMap;
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering};
use std::time::{Duration, SystemTime, UNIX_EPOCH};
use tokio::sync::{Mutex, broadcast, mpsc, oneshot};
use tokio_tungstenite::tungstenite::Message;
use tokio_tungstenite::tungstenite::client::IntoClientRequest;
use tokio_tungstenite::tungstenite::http::HeaderValue;
use tracing::{debug, info, warn};
use url::Url;

use conflux_common::{BROWSER_ACCEPT_LANGUAGE, BROWSER_USER_AGENT, derive_http_origin};

mod signaling;
#[cfg(test)]
mod tests;
mod types;

pub use signaling::{
    LiveKitDataMessage, decode_livekit_data_packet, encode_livekit_chat_packet,
    encode_livekit_user_packet,
};
use signaling::{map_signal_events, parse_join_response};
use types::PendingTracks;
pub use types::*;

fn build_livekit_ws_request(
    rtc_url: &str,
) -> Result<tokio_tungstenite::tungstenite::handshake::client::Request> {
    let mut req = rtc_url.into_client_request().map_err(|_| {
        LiveKitError::InvalidUrl(format!(
            "Invalid LiveKit WS request: {}",
            conflux_common::redact_url_secrets(rtc_url)
        ))
    })?;
    let headers = req.headers_mut();
    headers.insert("User-Agent", HeaderValue::from_static(BROWSER_USER_AGENT));
    headers.insert(
        "Accept-Language",
        HeaderValue::from_static(BROWSER_ACCEPT_LANGUAGE),
    );
    if let Some(origin) = derive_http_origin(rtc_url)
        && let Ok(val) = HeaderValue::from_str(&origin)
    {
        headers.insert("Origin", val);
    }
    Ok(req)
}

enum WsOutgoing {
    Frame(Vec<u8>),
    LeaveAndClose(Vec<u8>, oneshot::Sender<()>),
}

pub struct LiveKitClient {
    ws_tx: mpsc::Sender<WsOutgoing>,
    pending_tracks: PendingTracks,
    events_tx: broadcast::Sender<LiveKitEvent>,
    intentional_leave: Arc<AtomicBool>,
    task: tokio::task::JoinHandle<()>,
}

impl LiveKitClient {
    /// Builds a LiveKit `/rtc` WebSocket URL with standard query parameters (`protocol=15`).
    pub fn build_rtc_url(base_url: &str, token: &str, auto_subscribe: bool) -> Result<String> {
        Self::build_rtc_url_inner(base_url, token, auto_subscribe, None)
    }

    /// Builds a LiveKit `/rtc` reconnect URL (`reconnect=1&sid=<participant_sid>`).
    pub fn build_reconnect_url(
        base_url: &str,
        token: &str,
        auto_subscribe: bool,
        participant_sid: &str,
    ) -> Result<String> {
        Self::build_rtc_url_inner(base_url, token, auto_subscribe, Some(participant_sid))
    }

    fn build_rtc_url_inner(
        base_url: &str,
        token: &str,
        auto_subscribe: bool,
        reconnect_sid: Option<&str>,
    ) -> Result<String> {
        let trimmed = base_url.trim().trim_end_matches('/');
        let lower = trimmed.to_ascii_lowercase();
        let mut normalized = if lower.starts_with("https://") {
            format!("wss://{}", &trimmed[8..])
        } else if lower.starts_with("http://") {
            format!("ws://{}", &trimmed[7..])
        } else {
            trimmed.to_string()
        };
        if !normalized.to_ascii_lowercase().ends_with("/rtc") {
            normalized.push_str("/rtc");
        }
        let mut parsed = Url::parse(&normalized).map_err(|e| {
            let safe = crate::url::redact_url_for_error(base_url);
            LiveKitError::InvalidUrl(format!("Invalid LiveKit URL '{safe}': {e}"))
        })?;
        let host = parsed
            .host_str()
            .filter(|h| !h.is_empty())
            .ok_or_else(|| LiveKitError::InvalidUrl("LiveKit URL missing host".into()))?;
        if conflux_common::is_link_local_or_unspecified_host(host) {
            return Err(LiveKitError::InvalidUrl(format!(
                "refusing link-local/unspecified LiveKit host '{host}'"
            )));
        }
        if !matches!(parsed.scheme(), "wss" | "ws") {
            return Err(LiveKitError::InvalidUrl(format!(
                "unsupported LiveKit scheme '{}'",
                parsed.scheme()
            )));
        }
        if parsed.scheme() == "ws" && !token.is_empty() && !conflux_common::is_loopback_host(host) {
            return Err(LiveKitError::InvalidUrl(
                "refusing to send LiveKit access_token over plaintext ws:// to a non-loopback host"
                    .into(),
            ));
        }
        {
            let mut pairs = parsed.query_pairs_mut();
            pairs
                .append_pair("access_token", token)
                .append_pair("auto_subscribe", if auto_subscribe { "1" } else { "0" })
                .append_pair("sdk", "js")
                .append_pair("version", "2.22.3")
                .append_pair("protocol", "16")
                .append_pair("adaptive_stream", "1");
            if let Some(sid) = reconnect_sid
                && !sid.is_empty()
            {
                pairs.append_pair("reconnect", "1").append_pair("sid", sid);
            }
        }
        Ok(parsed.to_string())
    }

    /// Connects to a LiveKit RTC signaling endpoint and completes the initial `JoinResponse`.
    pub async fn connect(livekit_url: &str, token: &str) -> Result<(Self, LiveKitJoinInfo)> {
        let (client, info, _rx) = Self::connect_with_events(livekit_url, token).await?;
        Ok((client, info))
    }

    /// Connects to a LiveKit RTC signaling endpoint and returns a pre-subscribed event receiver
    /// so no immediate post-`JoinResponse` `Offer` or `Trickle` frames are ever missed.
    pub async fn connect_with_events(
        livekit_url: &str,
        token: &str,
    ) -> Result<(Self, LiveKitJoinInfo, broadcast::Receiver<LiveKitEvent>)> {
        Self::connect_with_options(livekit_url, token, true).await
    }

    /// Connects to a LiveKit RTC signaling endpoint with explicit `auto_subscribe` control
    /// (`false` matches official BBB 4.0 selective track subscriptions via `update_subscription`).
    pub async fn connect_with_options(
        livekit_url: &str,
        token: &str,
        auto_subscribe: bool,
    ) -> Result<(Self, LiveKitJoinInfo, broadcast::Receiver<LiveKitEvent>)> {
        let rtc_url = Self::build_rtc_url(livekit_url, token, auto_subscribe)?;
        let ws_req = build_livekit_ws_request(&rtc_url)?;
        let mut ws_cfg = tokio_tungstenite::tungstenite::protocol::WebSocketConfig::default();
        ws_cfg.max_message_size = Some(4 * 1024 * 1024);
        ws_cfg.max_frame_size = Some(1024 * 1024);
        let (ws_stream, _) = conflux_common::proxy::connect_ws_with_proxy(
            ws_req,
            Some(ws_cfg),
            conflux_common::proxy::DEFAULT_CONNECT_TIMEOUT,
        )
        .await
        .map_err(|e| {
            let safe_err = crate::url::redact_embedded_url_secrets(&e.to_string());
            LiveKitError::WebSocket(format!("LiveKit WS connect failed: {safe_err}"))
        })?;
        let (mut ws_sink, mut ws_source) = ws_stream.split();

        let (events_tx, events_rx) = broadcast::channel(256);
        let mut buffered_events: Vec<LiveKitEvent> = Vec::new();

        // Wait for LiveKit `SignalResponse::Join`
        let join_resp = tokio::time::timeout(Duration::from_secs(10), async {
            while let Some(item) = ws_source.next().await {
                match item {
                    Ok(Message::Binary(bin)) => {
                        if let Ok(sig) = lk::SignalResponse::decode(bin.as_ref())
                            && let Some(msg) = sig.message
                        {
                            match msg {
                                lk::signal_response::Message::Join(j) => return Ok(j),
                                other => {
                                    buffered_events.extend(map_signal_events(other, None).await);
                                }
                            }
                        }
                    }
                    Ok(Message::Ping(p)) => {
                        let _ = ws_sink.send(Message::Pong(p)).await;
                    }
                    Ok(Message::Close(cf)) => {
                        return Err(LiveKitError::WebSocket(format!(
                            "LiveKit closed before JoinResponse: {cf:?}"
                        )));
                    }
                    Err(e) => {
                        let safe_err = crate::url::redact_embedded_url_secrets(&e.to_string());
                        return Err(LiveKitError::WebSocket(format!(
                            "LiveKit WS read error: {safe_err}"
                        )));
                    }
                    _ => {}
                }
            }
            Err(LiveKitError::WebSocket(
                "LiveKit WebSocket closed before JoinResponse".into(),
            ))
        })
        .await
        .map_err(|_| {
            LiveKitError::WebSocket("Timed out waiting for LiveKit JoinResponse".into())
        })??;

        let join_info = parse_join_response(&join_resp);
        info!(
            room = %join_info.room_name,
            local_identity = %join_info.local_identity,
            server_version = %join_info.server_version,
            participants = join_info.other_participants.len(),
            ice_servers = join_info.ice_servers.len(),
            "Connected to LiveKit RTC signaling server"
        );

        let (ws_tx, mut ws_rx) = mpsc::channel::<WsOutgoing>(128);
        let pending_tracks: PendingTracks = Arc::new(Mutex::new(HashMap::new()));
        let pending_bg = Arc::clone(&pending_tracks);
        let events_bg = events_tx.clone();
        let ping_secs = join_info.ping_interval_secs.clamp(5, 60);
        let intentional_leave = Arc::new(AtomicBool::new(false));
        let intentional_bg = Arc::clone(&intentional_leave);
        let mut reconnect_url =
            Self::build_reconnect_url(livekit_url, token, auto_subscribe, &join_info.local_sid)
                .unwrap_or_else(|_| rtc_url.clone());
        let livekit_url_owned = livekit_url.to_string();
        let token_owned = token.to_string();
        let fresh_rtc_url = rtc_url.clone();
        let mut known_participant_sids: std::collections::HashSet<String> = join_info
            .other_participants
            .iter()
            .map(|p| p.sid.clone())
            .collect();

        for ev in buffered_events {
            match &ev {
                LiveKitEvent::ParticipantUpdated(p) => {
                    known_participant_sids.insert(p.sid.clone());
                }
                LiveKitEvent::ParticipantLeft { sid } => {
                    known_participant_sids.remove(sid);
                }
                _ => {}
            }
            let _ = events_tx.send(ev);
        }

        let task = tokio::spawn(async move {
            let mut ping_interval = tokio::time::interval(Duration::from_secs(ping_secs));
            ping_interval.tick().await;
            let dead_timeout = Duration::from_secs((ping_secs * 2 + 10).max(35));
            let backoffs_ms = [
                250u64, 500, 1_000, 1_500, 2_000, 3_000, 4_000, 5_000, 5_000, 5_000, 5_000, 5_000,
                5_000, 5_000, 5_000,
            ];
            'session: loop {
                let mut server_requested_leave = false;
                let mut last_rx_at = tokio::time::Instant::now();
                let drop_reason: String = loop {
                    tokio::select! {
                        _ = ping_interval.tick() => {
                            if last_rx_at.elapsed() >= dead_timeout {
                                warn!(
                                    silent_secs = last_rx_at.elapsed().as_secs(),
                                    "LiveKit WebSocket silent past dead-socket timeout; forcing reconnect"
                                );
                                break "WebSocket half-open silence timeout".into();
                            }
                            let ts = SystemTime::now()
                                .duration_since(UNIX_EPOCH)
                                .map(|d| d.as_millis() as i64)
                                .unwrap_or(0);
                            let req = lk::SignalRequest {
                                message: Some(lk::signal_request::Message::PingReq(lk::Ping {
                                    timestamp: ts,
                                    rtt: 0,
                                })),
                            };
                            if ws_sink.send(Message::Binary(req.encode_to_vec().into())).await.is_err()
                                || ws_sink.send(Message::Ping(Vec::new().into())).await.is_err()
                            {
                                break "WebSocket send failed during ping".into();
                            }
                        }
                        Some(outgoing) = ws_rx.recv() => {
                            match outgoing {
                                WsOutgoing::Frame(bytes) => {
                                    if ws_sink.send(Message::Binary(bytes.into())).await.is_err() {
                                        break "WebSocket send failed".into();
                                    }
                                }
                                WsOutgoing::LeaveAndClose(bytes, ack) => {
                                    let _ = ws_sink.send(Message::Binary(bytes.into())).await;
                                    let _ = ws_sink.send(Message::Close(None)).await;
                                    let _ = ws_sink.flush().await;
                                    let _ = ack.send(());
                                    break 'session;
                                }
                            }
                        }
                        incoming = ws_source.next() => {
                            match incoming {
                                Some(Ok(Message::Binary(bin))) => {
                                    last_rx_at = tokio::time::Instant::now();
                                    match lk::SignalResponse::decode(bin.as_ref()) {
                                        Ok(sig) => {
                                            if let Some(msg) = sig.message {
                                                // If LiveKit asks us to reconnect (can_reconnect / Action::Reconnect),
                                                // drop out of the inner WS loop so automatic reconnect runs.
                                                if let lk::signal_response::Message::Leave(ref l) = msg
                                                    && (l.can_reconnect
                                                        || l.action
                                                            == lk::leave_request::Action::Reconnect
                                                                as i32)
                                                {
                                                    warn!(
                                                        reason = l.reason,
                                                        "LiveKit server requested reconnect"
                                                    );
                                                    break format!(
                                                        "Server requested reconnect (reason={})",
                                                        l.reason
                                                    );
                                                }
                                                let evs = map_signal_events(msg, Some(&pending_bg)).await;
                                                for ev in evs {
                                                    match &ev {
                                                        LiveKitEvent::ParticipantUpdated(p) => {
                                                            known_participant_sids.insert(p.sid.clone());
                                                        }
                                                        LiveKitEvent::ParticipantLeft { sid } => {
                                                            known_participant_sids.remove(sid);
                                                        }
                                                        LiveKitEvent::Disconnected { .. } => {
                                                            server_requested_leave = true;
                                                        }
                                                        _ => {}
                                                    }
                                                    let _ = events_bg.send(ev);
                                                }
                                                if server_requested_leave {
                                                    break 'session;
                                                }
                                            }
                                        }
                                        Err(e) => {
                                            debug!(error = %e, "Failed to decode LiveKit SignalResponse");
                                        }
                                    }
                                }
                                Some(Ok(Message::Ping(p))) => {
                                    last_rx_at = tokio::time::Instant::now();
                                    let _ = ws_sink.send(Message::Pong(p)).await;
                                }
                                Some(Ok(Message::Pong(_))) => {
                                    last_rx_at = tokio::time::Instant::now();
                                }
                                Some(Ok(Message::Close(cf))) => {
                                    break format!("WebSocket closed: {cf:?}");
                                }
                                None => {
                                    break "WebSocket stream ended".into();
                                }
                                Some(Err(e)) => {
                                    let safe_err =
                                        crate::url::redact_embedded_url_secrets(&e.to_string());
                                    warn!(error = %safe_err, "LiveKit WS read error");
                                    break safe_err;
                                }
                                _ => {}
                            }
                        }
                    }
                };

                // Drain pending publish waiters immediately on WebSocket drop so callers do not
                // hang until their 10s RPC timeout.
                pending_bg.lock().await.clear();

                if intentional_bg.load(Ordering::Relaxed) || server_requested_leave {
                    break 'session;
                }

                // Automatic reconnect with exponential backoff on transient WS drop
                let mut reconnected = false;
                for (idx, delay_ms) in backoffs_ms.iter().enumerate() {
                    if intentional_bg.load(Ordering::Relaxed) {
                        break 'session;
                    }
                    let attempt = (idx + 1) as u32;
                    warn!(
                        attempt,
                        reason = %drop_reason,
                        "LiveKit WebSocket dropped unexpectedly — attempting automatic reconnect"
                    );
                    let _ = events_bg.send(LiveKitEvent::Reconnecting { attempt });
                    tokio::time::sleep(Duration::from_millis(*delay_ms)).await;
                    let (conn, used_fresh_join) = {
                        let recon_res = match build_livekit_ws_request(&reconnect_url) {
                            Ok(req) => {
                                let mut ws_cfg = tokio_tungstenite::tungstenite::protocol::WebSocketConfig::default();
                                ws_cfg.max_message_size = Some(4 * 1024 * 1024);
                                ws_cfg.max_frame_size = Some(1024 * 1024);
                                conflux_common::proxy::connect_ws_with_proxy(
                                    req,
                                    Some(ws_cfg),
                                    conflux_common::proxy::DEFAULT_CONNECT_TIMEOUT,
                                )
                                .await
                                .ok()
                            }
                            Err(_) => None,
                        };
                        if let Some(ok) = recon_res {
                            (Ok(ok), false)
                        } else {
                            let fresh_res = match build_livekit_ws_request(&fresh_rtc_url) {
                                Ok(req) => {
                                    let mut ws_cfg = tokio_tungstenite::tungstenite::protocol::WebSocketConfig::default();
                                    ws_cfg.max_message_size = Some(4 * 1024 * 1024);
                                    ws_cfg.max_frame_size = Some(1024 * 1024);
                                    conflux_common::proxy::connect_ws_with_proxy(
                                        req,
                                        Some(ws_cfg),
                                        conflux_common::proxy::DEFAULT_CONNECT_TIMEOUT,
                                    )
                                    .await
                                }
                                Err(e) => Err(tokio_tungstenite::tungstenite::Error::Io(
                                    std::io::Error::other(e.to_string()),
                                )),
                            };
                            (fresh_res, true)
                        }
                    };
                    if let Ok((new_stream, _)) = conn {
                        let (mut new_sink, mut new_source) = new_stream.split();
                        let mut fresh_join_info: Option<LiveKitJoinInfo> = None;
                        let mut post_join_events: Vec<LiveKitEvent> = Vec::new();
                        if used_fresh_join {
                            // Consume the new session's initial `SignalResponse::Join` so subsequent
                            // offers/trickle frames remain synchronized (`M3`), and retain its fresh
                            // participant roster & new local SID for full-rejoin reconciliation.
                            let _ = tokio::time::timeout(Duration::from_secs(5), async {
                                while let Some(item) = new_source.next().await {
                                    match item {
                                        Ok(Message::Binary(bin)) => {
                                            if let Ok(sig) =
                                                lk::SignalResponse::decode(bin.as_ref())
                                                && let Some(msg) = sig.message
                                            {
                                                match msg {
                                                    lk::signal_response::Message::Join(j) => {
                                                        fresh_join_info =
                                                            Some(parse_join_response(&j));
                                                        break;
                                                    }
                                                    other => {
                                                        for ev in
                                                            map_signal_events(other, None).await
                                                        {
                                                            post_join_events.push(ev);
                                                        }
                                                    }
                                                }
                                            }
                                        }
                                        Ok(Message::Ping(p)) => {
                                            let _ = new_sink.send(Message::Pong(p)).await;
                                        }
                                        Ok(Message::Close(_)) | Err(_) => break,
                                        _ => {}
                                    }
                                }
                            })
                            .await;
                        }
                        if used_fresh_join && fresh_join_info.is_none() {
                            if let Some(term) = post_join_events
                                .into_iter()
                                .find(|ev| matches!(ev, LiveKitEvent::Disconnected { .. }))
                            {
                                let _ = events_bg.send(term);
                                break 'session;
                            }
                            warn!(
                                attempt,
                                "LiveKit fresh-join reconnect closed before JoinResponse; continuing backoff"
                            );
                            continue;
                        }
                        if let Some(ref fj) = fresh_join_info
                            && let Ok(updated_url) = Self::build_reconnect_url(
                                &livekit_url_owned,
                                &token_owned,
                                auto_subscribe,
                                &fj.local_sid,
                            )
                        {
                            reconnect_url = updated_url;
                        }
                        ws_sink = new_sink;
                        ws_source = new_source;
                        info!(
                            attempt,
                            used_fresh_join, "LiveKit WebSocket reconnected cleanly"
                        );
                        let _ = events_bg.send(LiveKitEvent::Reconnected {
                            full_rejoin: used_fresh_join,
                        });
                        if let Some(fj) = fresh_join_info {
                            let fresh_sids: std::collections::HashSet<String> = fj
                                .other_participants
                                .iter()
                                .map(|p| p.sid.clone())
                                .collect();
                            for departed_sid in known_participant_sids.difference(&fresh_sids) {
                                let _ = events_bg.send(LiveKitEvent::ParticipantLeft {
                                    sid: departed_sid.clone(),
                                });
                            }
                            for p in fj.other_participants {
                                let _ = events_bg.send(LiveKitEvent::ParticipantUpdated(p));
                            }
                            known_participant_sids = fresh_sids;
                        }
                        for ev in post_join_events {
                            match &ev {
                                LiveKitEvent::ParticipantUpdated(p) => {
                                    known_participant_sids.insert(p.sid.clone());
                                }
                                LiveKitEvent::ParticipantLeft { sid } => {
                                    known_participant_sids.remove(sid);
                                }
                                _ => {}
                            }
                            let _ = events_bg.send(ev);
                        }
                        reconnected = true;
                        break;
                    }
                }
                if !reconnected {
                    let _ = events_bg.send(LiveKitEvent::Disconnected {
                        reason: drop_reason,
                    });
                    break 'session;
                }
            }
        });

        Ok((
            Self {
                ws_tx,
                pending_tracks,
                events_tx,
                intentional_leave,
                task,
            },
            join_info,
            events_rx,
        ))
    }
}

impl Drop for LiveKitClient {
    fn drop(&mut self) {
        self.intentional_leave.store(true, Ordering::Relaxed);
        self.task.abort();
    }
}
