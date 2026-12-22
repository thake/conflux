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

const BROWSER_USER_AGENT: &str = "Mozilla/5.0 (X11; Linux x86_64) AppleWebKit/537.36 (KHTML, like Gecko) Chrome/136.0.0.0 Safari/537.36";

fn build_livekit_ws_request(
    rtc_url: &str,
) -> Result<tokio_tungstenite::tungstenite::handshake::client::Request> {
    let mut req = rtc_url
        .into_client_request()
        .map_err(|e| LiveKitError::InvalidUrl(format!("Invalid LiveKit WS request: {e}")))?;
    let headers = req.headers_mut();
    headers.insert("User-Agent", HeaderValue::from_static(BROWSER_USER_AGENT));
    headers.insert(
        "Accept-Language",
        HeaderValue::from_static("en-US,en;q=0.9"),
    );
    if let Ok(parsed) = Url::parse(rtc_url) {
        let http_scheme = if parsed.scheme() == "wss" {
            "https"
        } else {
            "http"
        };
        if let Some(host) = parsed.host_str() {
            let origin = match parsed.port() {
                Some(port) => format!("{http_scheme}://{host}:{port}"),
                None => format!("{http_scheme}://{host}"),
            };
            if let Ok(val) = HeaderValue::from_str(&origin) {
                headers.insert("Origin", val);
            }
        }
    }
    Ok(req)
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum LiveKitTarget {
    Publisher,
    Subscriber,
}

impl LiveKitTarget {
    fn to_proto(self) -> i32 {
        match self {
            Self::Publisher => lk::SignalTarget::Publisher as i32,
            Self::Subscriber => lk::SignalTarget::Subscriber as i32,
        }
    }

    fn from_proto(raw: i32) -> Self {
        if raw == lk::SignalTarget::Subscriber as i32 {
            Self::Subscriber
        } else {
            Self::Publisher
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum LiveKitTrackKind {
    Audio,
    Video,
    Data,
}

impl LiveKitTrackKind {
    fn to_proto(self) -> i32 {
        match self {
            Self::Audio => lk::TrackType::Audio as i32,
            Self::Video => lk::TrackType::Video as i32,
            Self::Data => lk::TrackType::Data as i32,
        }
    }

    fn from_proto(raw: i32) -> Self {
        match lk::TrackType::try_from(raw) {
            Ok(lk::TrackType::Audio) => Self::Audio,
            Ok(lk::TrackType::Video) => Self::Video,
            _ => Self::Data,
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum LiveKitTrackSource {
    Microphone,
    Camera,
    ScreenShare,
    ScreenShareAudio,
    Unknown,
}

impl LiveKitTrackSource {
    fn to_proto(self) -> i32 {
        match self {
            Self::Microphone => lk::TrackSource::Microphone as i32,
            Self::Camera => lk::TrackSource::Camera as i32,
            Self::ScreenShare => lk::TrackSource::ScreenShare as i32,
            Self::ScreenShareAudio => lk::TrackSource::ScreenShareAudio as i32,
            Self::Unknown => lk::TrackSource::Unknown as i32,
        }
    }

    fn from_proto(raw: i32) -> Self {
        match lk::TrackSource::try_from(raw) {
            Ok(lk::TrackSource::Microphone) => Self::Microphone,
            Ok(lk::TrackSource::Camera) => Self::Camera,
            Ok(lk::TrackSource::ScreenShare) => Self::ScreenShare,
            Ok(lk::TrackSource::ScreenShareAudio) => Self::ScreenShareAudio,
            _ => Self::Unknown,
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum LiveKitParticipantState {
    Joining,
    Joined,
    Active,
    Disconnected,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum LiveKitVideoQuality {
    Low,
    Medium,
    High,
    Off,
}

impl LiveKitVideoQuality {
    pub fn to_proto(self) -> i32 {
        match self {
            Self::Low => lk::VideoQuality::Low as i32,
            Self::Medium => lk::VideoQuality::Medium as i32,
            Self::High => lk::VideoQuality::High as i32,
            Self::Off => lk::VideoQuality::Off as i32,
        }
    }

    pub fn from_proto(raw: i32) -> Self {
        match lk::VideoQuality::try_from(raw) {
            Ok(lk::VideoQuality::Low) => Self::Low,
            Ok(lk::VideoQuality::Medium) => Self::Medium,
            Ok(lk::VideoQuality::Off) => Self::Off,
            _ => Self::High,
        }
    }

    /// Maps a rendered tile viewport `(width, height, visible)` to LiveKit's optimal receive
    /// simulcast quality tier (`Off` when hidden, `Low` for small thumbnails, `Medium` for
    /// mid-size gallery tiles, `High` for spotlight / large tiles).
    pub fn for_viewport(width: u32, height: u32, visible: bool) -> Self {
        if !visible || width == 0 || height == 0 {
            Self::Off
        } else if width <= 240 && height <= 180 {
            Self::Low
        } else if width <= 640 && height <= 360 {
            Self::Medium
        } else {
            Self::High
        }
    }
}

/// Receive-side Adaptive Stream / simulcast layer request sent to LiveKit (`UpdateTrackSettings`).
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct LiveKitTrackSettings {
    pub track_sids: Vec<String>,
    pub disabled: bool,
    pub width: u32,
    pub height: u32,
    pub quality: LiveKitVideoQuality,
    pub fps: u32,
    pub priority: u32,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct LiveKitSimulcastLayer {
    pub rid: String,
    pub width: u32,
    pub height: u32,
    pub bitrate: u32,
}

#[derive(Debug, Clone)]
pub struct LiveKitTrackInfo {
    pub sid: String,
    pub name: String,
    pub kind: LiveKitTrackKind,
    pub source: LiveKitTrackSource,
    pub muted: bool,
    pub width: u32,
    pub height: u32,
}

#[derive(Debug, Clone)]
pub struct LiveKitParticipant {
    pub sid: String,
    pub identity: String,
    pub name: String,
    pub state: LiveKitParticipantState,
    pub tracks: Vec<LiveKitTrackInfo>,
}

#[derive(Clone)]
pub struct LiveKitIceServer {
    pub urls: Vec<String>,
    pub username: String,
    pub credential: String,
}

impl std::fmt::Debug for LiveKitIceServer {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("LiveKitIceServer")
            .field("urls", &self.urls)
            .field("username", &self.username)
            .field(
                "credential",
                &if self.credential.is_empty() {
                    ""
                } else {
                    "[REDACTED]"
                },
            )
            .finish()
    }
}

#[derive(Debug, Clone)]
pub struct LiveKitJoinInfo {
    pub room_sid: String,
    pub room_name: String,
    pub local_sid: String,
    pub local_identity: String,
    pub local_name: String,
    pub can_update_own_metadata: bool,
    pub server_version: String,
    pub subscriber_primary: bool,
    pub ping_interval_secs: u64,
    pub other_participants: Vec<LiveKitParticipant>,
    pub ice_servers: Vec<LiveKitIceServer>,
}

#[derive(Debug, Clone)]
pub enum LiveKitEvent {
    /// Server sent an SDP offer for the subscriber PeerConnection.
    OfferReceived {
        sdp: String,
        id: u32,
    },
    /// Server sent an SDP answer for our publisher PeerConnection.
    AnswerReceived {
        sdp: String,
        id: u32,
    },
    /// Trickle ICE candidate received from LiveKit.
    TrickleReceived {
        target: LiveKitTarget,
        candidate: String,
        sdp_mid: Option<String>,
        sdp_mline_index: Option<u32>,
        is_final: bool,
    },
    ParticipantUpdated(LiveKitParticipant),
    ParticipantLeft {
        sid: String,
    },
    TrackPublished {
        cid: String,
        track: LiveKitTrackInfo,
    },
    /// Server muted or unmuted one of our local published tracks (e.g. moderator force-mute).
    TrackMuted {
        sid: String,
        muted: bool,
    },
    /// Server unpublished one of our local tracks (e.g. presenter takeover interrupting screen share).
    TrackUnpublished {
        sid: String,
    },
    /// Server-driven Adaptive Stream quality update telling the publisher which simulcast spatial
    /// layers (`Low` / `Medium` / `High`) currently have active remote subscribers so unused
    /// high layers can be paused at 0% encode CPU.
    SubscribedQualityUpdated {
        track_sid: String,
        subscribed_qualities: Vec<(LiveKitVideoQuality, bool)>,
    },
    SpeakersChanged(Vec<(String, f32)>),
    Reconnecting {
        attempt: u32,
    },
    /// WebSocket signaling reconnected (`full_rejoin = true` when the server created a brand-new
    /// participant session via fallback full join, requiring unconditional publisher rebuild).
    Reconnected {
        full_rejoin: bool,
    },
    Disconnected {
        reason: String,
    },
}

type PendingTracks = Arc<Mutex<HashMap<String, oneshot::Sender<LiveKitTrackInfo>>>>;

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
        let mut normalized = base_url.trim().trim_end_matches('/').to_string();
        if let Some(rest) = normalized.strip_prefix("https://") {
            normalized = format!("wss://{rest}");
        } else if let Some(rest) = normalized.strip_prefix("http://") {
            normalized = format!("ws://{rest}");
        }
        if !normalized.ends_with("/rtc") {
            normalized.push_str("/rtc");
        }
        let mut parsed = Url::parse(&normalized).map_err(|e| {
            LiveKitError::InvalidUrl(format!("Invalid LiveKit URL '{base_url}': {e}"))
        })?;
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
        let (ws_stream, _) = tokio_tungstenite::connect_async(ws_req)
            .await
            .map_err(|e| LiveKitError::WebSocket(format!("LiveKit WS connect failed: {e}")))?;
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
                        return Err(LiveKitError::WebSocket(format!(
                            "LiveKit WS read error: {e}"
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
                                    warn!(error = %e, "LiveKit WS read error");
                                    break e.to_string();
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
                            Ok(req) => tokio_tungstenite::connect_async(req).await.ok(),
                            Err(_) => None,
                        };
                        if let Some(ok) = recon_res {
                            (Ok(ok), false)
                        } else {
                            let fresh_res = match build_livekit_ws_request(&fresh_rtc_url) {
                                Ok(req) => tokio_tungstenite::connect_async(req).await,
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

    pub fn subscribe(&self) -> broadcast::Receiver<LiveKitEvent> {
        self.events_tx.subscribe()
    }

    async fn send_signal(&self, message: lk::signal_request::Message) -> Result<()> {
        let req = lk::SignalRequest {
            message: Some(message),
        };
        self.ws_tx
            .send(WsOutgoing::Frame(req.encode_to_vec()))
            .await
            .map_err(|_| LiveKitError::NotConnected)
    }

    /// Sends an SDP offer for the Publisher PeerConnection.
    pub async fn send_offer(&self, sdp: &str, id: u32) -> Result<()> {
        self.send_offer_with_mids(sdp, id, HashMap::new()).await
    }

    /// Sends an SDP offer for the Publisher PeerConnection with explicit `mid -> cid` track mapping.
    pub async fn send_offer_with_mids(
        &self,
        sdp: &str,
        id: u32,
        mid_to_track_id: HashMap<String, String>,
    ) -> Result<()> {
        self.send_signal(lk::signal_request::Message::Offer(lk::SessionDescription {
            r#type: "offer".into(),
            sdp: sdp.to_string(),
            id,
            mid_to_track_id,
        }))
        .await
    }

    /// Sends an SDP answer for the Subscriber PeerConnection.
    pub async fn send_answer(&self, sdp: &str, id: u32) -> Result<()> {
        self.send_signal(lk::signal_request::Message::Answer(
            lk::SessionDescription {
                r#type: "answer".into(),
                sdp: sdp.to_string(),
                id,
                mid_to_track_id: HashMap::new(),
            },
        ))
        .await
    }

    /// Sends a Trickle ICE candidate to LiveKit for either Publisher or Subscriber.
    pub async fn send_trickle(
        &self,
        target: LiveKitTarget,
        candidate: &str,
        sdp_mid: Option<&str>,
        sdp_mline_index: Option<u32>,
    ) -> Result<()> {
        let candidate_init = json!({
            "candidate": candidate,
            "sdpMid": sdp_mid.unwrap_or("0"),
            "sdpMLineIndex": sdp_mline_index.unwrap_or(0),
        })
        .to_string();
        self.send_signal(lk::signal_request::Message::Trickle(lk::TrickleRequest {
            candidate_init,
            target: target.to_proto(),
            r#final: false,
        }))
        .await
    }

    /// Registers a local audio/video/screenshare track with LiveKit and awaits `TrackPublished`.
    pub async fn add_track(
        &self,
        cid: &str,
        name: &str,
        kind: LiveKitTrackKind,
        source: LiveKitTrackSource,
        width: u32,
        height: u32,
    ) -> Result<LiveKitTrackInfo> {
        self.add_track_with_simulcast(cid, name, kind, source, width, height, &[])
            .await
    }

    /// Registers a local track with optional RFC 8851/8853 simulcast spatial layers (`q`, `h`, `f`).
    #[allow(deprecated, clippy::too_many_arguments)]
    pub async fn add_track_with_simulcast(
        &self,
        cid: &str,
        name: &str,
        kind: LiveKitTrackKind,
        source: LiveKitTrackSource,
        width: u32,
        height: u32,
        simulcast_layers: &[LiveKitSimulcastLayer],
    ) -> Result<LiveKitTrackInfo> {
        let (tx, rx) = oneshot::channel();
        self.pending_tracks.lock().await.insert(cid.to_string(), tx);

        let layers = if kind == LiveKitTrackKind::Video && simulcast_layers.len() >= 2 {
            simulcast_layers
                .iter()
                .enumerate()
                .map(|(idx, l)| {
                    let quality = match l.rid.as_str() {
                        "q" => lk::VideoQuality::Low as i32,
                        "h" => lk::VideoQuality::Medium as i32,
                        "f" => lk::VideoQuality::High as i32,
                        _ if idx == 0 => lk::VideoQuality::Low as i32,
                        _ if idx + 1 == simulcast_layers.len() => lk::VideoQuality::High as i32,
                        _ => lk::VideoQuality::Medium as i32,
                    };
                    lk::VideoLayer {
                        quality,
                        width: l.width,
                        height: l.height,
                        bitrate: l.bitrate,
                        ssrc: 0,
                        rid: l.rid.clone(),
                        ..Default::default()
                    }
                })
                .collect()
        } else if kind == LiveKitTrackKind::Video && width > 0 && height > 0 {
            vec![lk::VideoLayer {
                quality: lk::VideoQuality::High as i32,
                width,
                height,
                bitrate: 500_000,
                ssrc: 0,
                ..Default::default()
            }]
        } else {
            Vec::new()
        };

        let is_mic = kind == LiveKitTrackKind::Audio && source == LiveKitTrackSource::Microphone;
        let disable_dtx = is_mic;
        let audio_features = if is_mic {
            vec![
                lk::AudioTrackFeature::TfNoDtx as i32,
                lk::AudioTrackFeature::TfAutoGainControl as i32,
                lk::AudioTrackFeature::TfEchoCancellation as i32,
                lk::AudioTrackFeature::TfNoiseSuppression as i32,
            ]
        } else {
            Vec::new()
        };
        let stream = match source {
            LiveKitTrackSource::ScreenShare | LiveKitTrackSource::ScreenShareAudio => {
                "screen_share".to_string()
            }
            _ => "camera".to_string(),
        };
        let simulcast_codecs = if kind == LiveKitTrackKind::Video && layers.len() >= 2 {
            vec![lk::SimulcastCodec {
                codec: "vp8".into(),
                cid: cid.to_string(),
                layers: layers.clone(),
                video_layer_mode: lk::video_layer::Mode::OneSpatialLayerPerStream as i32,
            }]
        } else {
            Vec::new()
        };
        let backup_codec_policy = if kind == LiveKitTrackKind::Video {
            lk::BackupCodecPolicy::PreferRegression as i32
        } else {
            lk::BackupCodecPolicy::Simulcast as i32
        };

        if let Err(e) = self
            .send_signal(lk::signal_request::Message::AddTrack(lk::AddTrackRequest {
                cid: cid.to_string(),
                name: name.to_string(),
                r#type: kind.to_proto(),
                width,
                height,
                muted: false,
                disable_dtx,
                disable_red: kind == LiveKitTrackKind::Video,
                source: source.to_proto(),
                layers,
                simulcast_codecs,
                stream,
                backup_codec_policy,
                audio_features,
                ..Default::default()
            }))
            .await
        {
            self.pending_tracks.lock().await.remove(cid);
            return Err(e);
        }

        match tokio::time::timeout(Duration::from_secs(10), rx).await {
            Ok(Ok(info)) => Ok(info),
            Ok(Err(_)) => {
                self.pending_tracks.lock().await.remove(cid);
                Err(LiveKitError::NotConnected)
            }
            Err(_) => {
                self.pending_tracks.lock().await.remove(cid);
                Err(LiveKitError::WebSocket(
                    "Timed out waiting for LiveKit TrackPublished".into(),
                ))
            }
        }
    }

    /// Mutes or unmutes a published LiveKit track.
    pub async fn mute_track(&self, track_sid: &str, muted: bool) -> Result<()> {
        self.send_signal(lk::signal_request::Message::Mute(lk::MuteTrackRequest {
            sid: track_sid.to_string(),
            muted,
        }))
        .await
    }

    /// Explicitly subscribes or unsubscribes from remote LiveKit track SIDs (used when connected
    /// with `auto_subscribe = false`, matching official BBB 4.0 selective track subscriptions).
    pub async fn update_subscription(
        &self,
        participant_sid: &str,
        track_sids: Vec<String>,
        subscribe: bool,
    ) -> Result<()> {
        if track_sids.is_empty() {
            return Ok(());
        }
        let participant_tracks = if participant_sid.is_empty() {
            Vec::new()
        } else {
            vec![lk::ParticipantTracks {
                participant_sid: participant_sid.to_string(),
                track_sids: track_sids.clone(),
            }]
        };
        self.send_signal(lk::signal_request::Message::Subscription(
            lk::UpdateSubscription {
                track_sids,
                subscribe,
                participant_tracks,
            },
        ))
        .await
    }

    /// Sends receive-side Adaptive Stream / simulcast layer preferences (`UpdateTrackSettings`)
    /// for one or more subscribed remote tracks so LiveKit's SFU forwards the optimal spatial
    /// layer (`q` / `h` / `f`) or pauses hidden tiles (`disabled = true`).
    pub async fn update_track_settings(&self, settings: &LiveKitTrackSettings) -> Result<()> {
        if settings.track_sids.is_empty() {
            return Ok(());
        }
        self.send_signal(lk::signal_request::Message::TrackSetting(
            lk::UpdateTrackSettings {
                track_sids: settings.track_sids.clone(),
                disabled: settings.disabled,
                quality: settings.quality.to_proto(),
                width: settings.width,
                height: settings.height,
                fps: settings.fps,
                priority: settings.priority,
                fec: None,
            },
        ))
        .await
    }

    /// Updates the local participant's display name on LiveKit.
    pub async fn update_name(&self, name: &str) -> Result<()> {
        self.send_signal(lk::signal_request::Message::UpdateMetadata(
            lk::UpdateParticipantMetadata {
                name: name.to_string(),
                metadata: String::new(),
                attributes: HashMap::new(),
                request_id: 0,
            },
        ))
        .await
    }

    /// Sends a graceful `LeaveRequest`, flushes the WebSocket close frame, and stops the signaling task.
    pub async fn leave(&self) -> Result<()> {
        self.intentional_leave.store(true, Ordering::Relaxed);
        let req = lk::SignalRequest {
            message: Some(lk::signal_request::Message::Leave(lk::LeaveRequest {
                can_reconnect: false,
                reason: lk::DisconnectReason::ClientInitiated as i32,
                action: lk::leave_request::Action::Disconnect as i32,
                regions: None,
            })),
        };
        let (ack_tx, ack_rx) = oneshot::channel();
        if self
            .ws_tx
            .send(WsOutgoing::LeaveAndClose(req.encode_to_vec(), ack_tx))
            .await
            .is_ok()
        {
            let _ = tokio::time::timeout(Duration::from_millis(500), ack_rx).await;
        }
        self.task.abort();
        Ok(())
    }
}

impl Drop for LiveKitClient {
    fn drop(&mut self) {
        self.intentional_leave.store(true, Ordering::Relaxed);
        self.task.abort();
    }
}

fn parse_track(t: &lk::TrackInfo) -> LiveKitTrackInfo {
    LiveKitTrackInfo {
        sid: t.sid.clone(),
        name: t.name.clone(),
        kind: LiveKitTrackKind::from_proto(t.r#type),
        source: LiveKitTrackSource::from_proto(t.source),
        muted: t.muted,
        width: t.width,
        height: t.height,
    }
}

fn parse_participant(p: &lk::ParticipantInfo) -> LiveKitParticipant {
    let state = match lk::participant_info::State::try_from(p.state) {
        Ok(lk::participant_info::State::Joining) => LiveKitParticipantState::Joining,
        Ok(lk::participant_info::State::Joined) => LiveKitParticipantState::Joined,
        Ok(lk::participant_info::State::Disconnected) => LiveKitParticipantState::Disconnected,
        _ => LiveKitParticipantState::Active,
    };
    LiveKitParticipant {
        sid: p.sid.clone(),
        identity: p.identity.clone(),
        name: p.name.clone(),
        state,
        tracks: p.tracks.iter().map(parse_track).collect(),
    }
}

fn parse_join_response(j: &lk::JoinResponse) -> LiveKitJoinInfo {
    let room = j.room.as_ref();
    let local = j.participant.as_ref();
    let server_version = j
        .server_info
        .as_ref()
        .map(|s| s.version.clone())
        .filter(|v| !v.is_empty())
        .unwrap_or_else(|| j.server_version.clone());

    LiveKitJoinInfo {
        room_sid: room.map(|r| r.sid.clone()).unwrap_or_default(),
        room_name: room.map(|r| r.name.clone()).unwrap_or_default(),
        local_sid: local.map(|p| p.sid.clone()).unwrap_or_default(),
        local_identity: local.map(|p| p.identity.clone()).unwrap_or_default(),
        local_name: local.map(|p| p.name.clone()).unwrap_or_default(),
        can_update_own_metadata: local
            .and_then(|p| p.permission.as_ref())
            .is_some_and(|perm| perm.can_update_metadata),
        server_version,
        subscriber_primary: j.subscriber_primary,
        ping_interval_secs: if j.ping_interval > 0 {
            j.ping_interval as u64
        } else {
            15
        },
        other_participants: j.other_participants.iter().map(parse_participant).collect(),
        ice_servers: j
            .ice_servers
            .iter()
            .map(|s| LiveKitIceServer {
                urls: s.urls.clone(),
                username: s.username.clone(),
                credential: s.credential.clone(),
            })
            .collect(),
    }
}

async fn map_signal_events(
    msg: lk::signal_response::Message,
    pending_tracks: Option<&PendingTracks>,
) -> Vec<LiveKitEvent> {
    match msg {
        lk::signal_response::Message::Offer(sd) => vec![LiveKitEvent::OfferReceived {
            sdp: sd.sdp,
            id: sd.id,
        }],
        lk::signal_response::Message::Answer(sd) => vec![LiveKitEvent::AnswerReceived {
            sdp: sd.sdp,
            id: sd.id,
        }],
        lk::signal_response::Message::Trickle(tr) => {
            let parsed: serde_json::Value =
                serde_json::from_str(&tr.candidate_init).unwrap_or_default();
            let candidate = parsed
                .get("candidate")
                .and_then(serde_json::Value::as_str)
                .unwrap_or("")
                .to_string();
            let sdp_mid = parsed
                .get("sdpMid")
                .and_then(serde_json::Value::as_str)
                .map(str::to_string);
            let sdp_mline_index = parsed
                .get("sdpMLineIndex")
                .and_then(serde_json::Value::as_u64)
                .map(|v| v as u32);
            vec![LiveKitEvent::TrickleReceived {
                target: LiveKitTarget::from_proto(tr.target),
                candidate,
                sdp_mid,
                sdp_mline_index,
                is_final: tr.r#final,
            }]
        }
        lk::signal_response::Message::Update(u) => u
            .participants
            .iter()
            .map(|p| {
                let parsed = parse_participant(p);
                if parsed.state == LiveKitParticipantState::Disconnected {
                    LiveKitEvent::ParticipantLeft { sid: parsed.sid }
                } else {
                    LiveKitEvent::ParticipantUpdated(parsed)
                }
            })
            .collect(),
        lk::signal_response::Message::TrackPublished(tp) => {
            let track = tp
                .track
                .as_ref()
                .map(parse_track)
                .unwrap_or(LiveKitTrackInfo {
                    sid: String::new(),
                    name: String::new(),
                    kind: LiveKitTrackKind::Audio,
                    source: LiveKitTrackSource::Unknown,
                    muted: false,
                    width: 0,
                    height: 0,
                });
            if let Some(pending) = pending_tracks
                && let Some(tx) = pending.lock().await.remove(&tp.cid)
            {
                let _ = tx.send(track.clone());
            }
            vec![LiveKitEvent::TrackPublished { cid: tp.cid, track }]
        }
        lk::signal_response::Message::Mute(m) => vec![LiveKitEvent::TrackMuted {
            sid: m.sid,
            muted: m.muted,
        }],
        lk::signal_response::Message::TrackUnpublished(tu) => {
            vec![LiveKitEvent::TrackUnpublished { sid: tu.track_sid }]
        }
        lk::signal_response::Message::SubscribedQualityUpdate(upd) => {
            // LiveKit v1.13+ populates `subscribed_codecs`; older servers populate deprecated
            // `subscribed_qualities`. Merge enabled flags across codecs (OR semantics) so a layer
            // stays enabled if ANY active codec subscriber needs it.
            let mut merged: Vec<(LiveKitVideoQuality, bool)> = Vec::new();
            let mut record = |q: LiveKitVideoQuality, enabled: bool| {
                if let Some(entry) = merged.iter_mut().find(|(eq, _)| *eq == q) {
                    entry.1 |= enabled;
                } else {
                    merged.push((q, enabled));
                }
            };
            if !upd.subscribed_codecs.is_empty() {
                for sc in upd.subscribed_codecs {
                    for sq in sc.qualities {
                        record(LiveKitVideoQuality::from_proto(sq.quality), sq.enabled);
                    }
                }
            } else {
                #[allow(deprecated)]
                for sq in upd.subscribed_qualities {
                    record(LiveKitVideoQuality::from_proto(sq.quality), sq.enabled);
                }
            }
            vec![LiveKitEvent::SubscribedQualityUpdated {
                track_sid: upd.track_sid,
                subscribed_qualities: merged,
            }]
        }
        lk::signal_response::Message::SpeakersChanged(sc) => vec![LiveKitEvent::SpeakersChanged(
            sc.speakers.into_iter().map(|s| (s.sid, s.level)).collect(),
        )],
        lk::signal_response::Message::Leave(l) => vec![LiveKitEvent::Disconnected {
            reason: format!("Server requested leave (reason={})", l.reason),
        }],
        lk::signal_response::Message::PongResp(p) => {
            debug!(ts = p.timestamp, "LiveKit pong received");
            Vec::new()
        }
        _ => Vec::new(),
    }
}

/// Decoded LiveKit WebRTC DataChannel (`_reliable` / `_lossy`) payload.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum LiveKitDataMessage {
    /// Standard LiveKit room chat message (`DataPacket::ChatMessage` or `"lk.chat"` `UserPacket`).
    Chat {
        id: String,
        sender_identity: String,
        timestamp_ms: i64,
        text: String,
    },
    /// Generic application `UserPacket` (e.g. `"lk.reaction"` emoji reactions or custom topics).
    User {
        sender_identity: String,
        topic: Option<String>,
        payload: Vec<u8>,
    },
}

/// Encodes a LiveKit reliable `DataPacket::ChatMessage` protobuf payload for transmission on the
/// Publisher `_reliable` WebRTC DataChannel.
pub fn encode_livekit_chat_packet(
    id: &str,
    timestamp_ms: i64,
    text: &str,
    sender_identity: &str,
) -> Vec<u8> {
    #[allow(deprecated)]
    let pkt = lk::DataPacket {
        kind: lk::data_packet::Kind::Reliable as i32,
        participant_identity: sender_identity.to_string(),
        value: Some(lk::data_packet::Value::ChatMessage(lk::ChatMessage {
            id: id.to_string(),
            timestamp: timestamp_ms,
            edit_timestamp: None,
            message: text.to_string(),
            deleted: false,
            generated: false,
        })),
        ..Default::default()
    };
    pkt.encode_to_vec()
}

/// Encodes a LiveKit reliable `DataPacket::User` protobuf payload under `topic` (e.g. `"lk.chat"`
/// or `"lk.reaction"`).
pub fn encode_livekit_user_packet(
    topic: &str,
    payload: Vec<u8>,
    sender_identity: &str,
    destination_identities: Vec<String>,
) -> Vec<u8> {
    static USER_PKT_SEQ: std::sync::atomic::AtomicU64 = std::sync::atomic::AtomicU64::new(1);
    let seq = USER_PKT_SEQ.fetch_add(1, std::sync::atomic::Ordering::Relaxed);
    #[allow(deprecated)]
    let pkt = lk::DataPacket {
        kind: lk::data_packet::Kind::Reliable as i32,
        participant_identity: sender_identity.to_string(),
        destination_identities: destination_identities.clone(),
        value: Some(lk::data_packet::Value::User(lk::UserPacket {
            participant_sid: String::new(),
            participant_identity: sender_identity.to_string(),
            payload,
            destination_sids: Vec::new(),
            destination_identities,
            topic: Some(topic.to_string()),
            id: Some(format!("lk-u-{seq}")),
            start_time: None,
            end_time: None,
            nonce: Vec::new(),
        })),
        ..Default::default()
    };
    pkt.encode_to_vec()
}

/// Decodes an inbound LiveKit protobuf `DataPacket` received on `_reliable` or `_lossy`
/// DataChannels (supporting both native `ChatMessage` and legacy/JS-SDK `"lk.chat"` `UserPacket`).
pub fn decode_livekit_data_packet(bytes: &[u8]) -> Option<LiveKitDataMessage> {
    let pkt = lk::DataPacket::decode(bytes).ok()?;
    let top_identity = pkt.participant_identity;
    match pkt.value? {
        lk::data_packet::Value::ChatMessage(cm) => {
            if cm.deleted || cm.message.trim().is_empty() {
                return None;
            }
            Some(LiveKitDataMessage::Chat {
                id: cm.id,
                sender_identity: top_identity,
                timestamp_ms: cm.timestamp,
                text: cm.message,
            })
        }
        lk::data_packet::Value::User(up) => {
            #[allow(deprecated)]
            let sender_identity = if !top_identity.is_empty() {
                top_identity
            } else {
                up.participant_identity
            };
            if up.topic.as_deref() == Some("lk.chat") {
                if let Ok(v) = serde_json::from_slice::<serde_json::Value>(&up.payload)
                    && let Some(msg) = v.get("message").and_then(serde_json::Value::as_str)
                {
                    let id = v
                        .get("id")
                        .and_then(serde_json::Value::as_str)
                        .unwrap_or("")
                        .to_string();
                    let ts = v
                        .get("timestamp")
                        .and_then(serde_json::Value::as_i64)
                        .unwrap_or(0);
                    return Some(LiveKitDataMessage::Chat {
                        id,
                        sender_identity,
                        timestamp_ms: ts,
                        text: msg.to_string(),
                    });
                }
                if let Ok(text) = String::from_utf8(up.payload.clone())
                    && !text.trim().is_empty()
                {
                    return Some(LiveKitDataMessage::Chat {
                        id: up.id.unwrap_or_default(),
                        sender_identity,
                        timestamp_ms: 0,
                        text,
                    });
                }
            }
            Some(LiveKitDataMessage::User {
                sender_identity,
                topic: up.topic,
                payload: up.payload,
            })
        }
        _ => None,
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn builds_normalized_livekit_rtc_ws_url() {
        let u1 =
            LiveKitClient::build_rtc_url("https://livekit.example.com/livekit/", "tok123", true)
                .unwrap();
        assert!(u1.starts_with("wss://livekit.example.com/livekit/rtc?"));
        assert!(u1.contains("access_token=tok123"));
        assert!(u1.contains("auto_subscribe=1"));
        assert!(u1.contains("sdk=js"));
        assert!(u1.contains("protocol=16"));
        assert!(u1.contains("adaptive_stream=1"));

        let u2 =
            LiveKitClient::build_rtc_url("ws://127.0.0.1:7880/livekit/rtc", "abc", false).unwrap();
        assert!(u2.starts_with("ws://127.0.0.1:7880/livekit/rtc?"));
        assert!(u2.contains("auto_subscribe=0"));

        let u3 = LiveKitClient::build_reconnect_url(
            "https://livekit.example.com",
            "tok123",
            true,
            "PA_abc",
        )
        .unwrap();
        assert!(u3.contains("reconnect=1"));
        assert!(u3.contains("sid=PA_abc"));
    }

    #[tokio::test]
    async fn automatically_reconnects_after_transient_ws_drop() {
        let server = crate::mock_server::start_livekit_mock_server(
            "127.0.0.1:0".parse().unwrap(),
            crate::mock_server::LiveKitMockConfig {
                drop_first_connection_after: Some(Duration::from_millis(80)),
                ..Default::default()
            },
        )
        .await
        .expect("start mock server");

        let (client, info, mut rx) =
            LiveKitClient::connect_with_events(&server.ws_url(), "test-tok")
                .await
                .expect("initial LiveKit connect");
        assert_eq!(info.room_name, "conflux-livekit-room");

        let mut saw_reconnecting = false;
        let mut saw_reconnected = false;
        let deadline = tokio::time::Instant::now() + Duration::from_secs(4);
        while tokio::time::Instant::now() < deadline && !saw_reconnected {
            if let Ok(Ok(ev)) = tokio::time::timeout(Duration::from_millis(200), rx.recv()).await {
                match ev {
                    LiveKitEvent::Reconnecting { attempt } if attempt >= 1 => {
                        saw_reconnecting = true;
                    }
                    LiveKitEvent::Reconnected { .. } => {
                        saw_reconnected = true;
                    }
                    _ => {}
                }
            }
        }
        assert!(
            saw_reconnecting,
            "Expected Reconnecting event after transient drop"
        );
        assert!(
            saw_reconnected,
            "Expected Reconnected event after transient drop"
        );

        // Verify signaling still works on the reconnected WebSocket
        let track = client
            .add_track(
                "cid-after-reconnect",
                "microphone",
                LiveKitTrackKind::Audio,
                LiveKitTrackSource::Microphone,
                0,
                0,
            )
            .await
            .expect("add_track succeeds after automatic reconnect");
        assert!(!track.sid.is_empty());

        // Verify receive-side Adaptive Stream UpdateTrackSettings roundtrip
        let req_settings = LiveKitTrackSettings {
            track_sids: vec!["TR_remote_vid_1".into()],
            disabled: false,
            width: 196,
            height: 114,
            quality: LiveKitVideoQuality::for_viewport(196, 114, true),
            fps: 15,
            priority: 2,
        };
        assert_eq!(req_settings.quality, LiveKitVideoQuality::Low);
        client
            .update_track_settings(&req_settings)
            .await
            .expect("update_track_settings sends cleanly");
        let deadline = tokio::time::Instant::now() + Duration::from_secs(2);
        while tokio::time::Instant::now() < deadline {
            if !server.received_track_settings().await.is_empty() {
                break;
            }
            tokio::time::sleep(Duration::from_millis(20)).await;
        }
        assert_eq!(server.received_track_settings().await, vec![req_settings]);

        client.leave().await.unwrap();
        server.shutdown();
    }

    #[tokio::test]
    async fn decodes_subscribed_quality_update_from_codecs_and_legacy_fields() {
        // 1. Modern LiveKit v1.13+ `subscribed_codecs` payload
        let evs = map_signal_events(
            lk::signal_response::Message::SubscribedQualityUpdate(lk::SubscribedQualityUpdate {
                track_sid: "TR_cam_1".into(),
                subscribed_codecs: vec![lk::SubscribedCodec {
                    codec: "video/vp8".into(),
                    qualities: vec![
                        lk::SubscribedQuality {
                            quality: lk::VideoQuality::Low as i32,
                            enabled: true,
                        },
                        lk::SubscribedQuality {
                            quality: lk::VideoQuality::Medium as i32,
                            enabled: false,
                        },
                        lk::SubscribedQuality {
                            quality: lk::VideoQuality::High as i32,
                            enabled: false,
                        },
                    ],
                }],
                ..Default::default()
            }),
            None,
        )
        .await;
        assert_eq!(evs.len(), 1);
        match &evs[0] {
            LiveKitEvent::SubscribedQualityUpdated {
                track_sid,
                subscribed_qualities,
            } => {
                assert_eq!(track_sid, "TR_cam_1");
                assert_eq!(
                    subscribed_qualities,
                    &vec![
                        (LiveKitVideoQuality::Low, true),
                        (LiveKitVideoQuality::Medium, false),
                        (LiveKitVideoQuality::High, false),
                    ]
                );
            }
            other => panic!("expected SubscribedQualityUpdated, got {other:?}"),
        }

        // 2. Legacy `subscribed_qualities` fallback
        #[allow(deprecated)]
        let legacy = lk::SubscribedQualityUpdate {
            track_sid: "TR_cam_2".into(),
            subscribed_qualities: vec![
                lk::SubscribedQuality {
                    quality: lk::VideoQuality::Low as i32,
                    enabled: true,
                },
                lk::SubscribedQuality {
                    quality: lk::VideoQuality::High as i32,
                    enabled: true,
                },
            ],
            subscribed_codecs: Vec::new(),
        };
        let evs2 = map_signal_events(
            lk::signal_response::Message::SubscribedQualityUpdate(legacy),
            None,
        )
        .await;
        match &evs2[0] {
            LiveKitEvent::SubscribedQualityUpdated {
                track_sid,
                subscribed_qualities,
            } => {
                assert_eq!(track_sid, "TR_cam_2");
                assert_eq!(
                    subscribed_qualities,
                    &vec![
                        (LiveKitVideoQuality::Low, true),
                        (LiveKitVideoQuality::High, true),
                    ]
                );
            }
            other => panic!("expected SubscribedQualityUpdated, got {other:?}"),
        }
    }

    #[test]
    fn encodes_and_decodes_livekit_chat_and_user_data_packets() {
        let raw_chat =
            encode_livekit_chat_packet("msg-1", 1_735_000_000_000, "Hello LiveKit! 🚀", "alice-id");
        assert_eq!(
            decode_livekit_data_packet(&raw_chat),
            Some(LiveKitDataMessage::Chat {
                id: "msg-1".into(),
                sender_identity: "alice-id".into(),
                timestamp_ms: 1_735_000_000_000,
                text: "Hello LiveKit! 🚀".into(),
            })
        );

        let js_payload = serde_json::json!({
            "id": "lk-js-1",
            "timestamp": 1_735_000_000_123i64,
            "message": "From LiveKit JS SDK"
        });
        let raw_js = encode_livekit_user_packet(
            "lk.chat",
            serde_json::to_vec(&js_payload).unwrap(),
            "bob-id",
            Vec::new(),
        );
        assert_eq!(
            decode_livekit_data_packet(&raw_js),
            Some(LiveKitDataMessage::Chat {
                id: "lk-js-1".into(),
                sender_identity: "bob-id".into(),
                timestamp_ms: 1_735_000_000_123,
                text: "From LiveKit JS SDK".into(),
            })
        );

        let raw_react = encode_livekit_user_packet(
            "lk.reaction",
            r#"{"emoji":"👍"}"#.as_bytes().to_vec(),
            "carol-id",
            Vec::new(),
        );
        assert_eq!(
            decode_livekit_data_packet(&raw_react),
            Some(LiveKitDataMessage::User {
                sender_identity: "carol-id".into(),
                topic: Some("lk.reaction".into()),
                payload: r#"{"emoji":"👍"}"#.as_bytes().to_vec(),
            })
        );
    }

    #[tokio::test]
    async fn livekit_fresh_rejoin_terminal_leave_does_not_emit_false_reconnected() {
        let server = crate::start_livekit_mock_server(
            "127.0.0.1:0".parse().unwrap(),
            crate::LiveKitMockConfig {
                drop_first_connection_after: Some(Duration::from_millis(120)),
                reject_reconnect_resume: true,
                leave_before_rejoin_join: true,
                ..Default::default()
            },
        )
        .await
        .expect("start LiveKit mock server");

        let (client, _join, mut rx) = LiveKitClient::connect_with_events(
            &server.ws_url(),
            "eyJhbGciOiJIUzI1NiJ9.eyJzdWIiOiJsay1yMTQxIn0.sig",
        )
        .await
        .expect("connect LiveKitClient");

        let mut saw_reconnected = false;
        let mut saw_disconnected = false;
        let deadline = tokio::time::Instant::now() + Duration::from_secs(3);
        while tokio::time::Instant::now() < deadline && !saw_disconnected {
            if let Ok(Ok(ev)) = tokio::time::timeout(Duration::from_millis(120), rx.recv()).await {
                match ev {
                    LiveKitEvent::Reconnected { .. } => saw_reconnected = true,
                    LiveKitEvent::Disconnected { .. } => saw_disconnected = true,
                    _ => {}
                }
            }
        }
        assert!(
            !saw_reconnected && saw_disconnected,
            "R14.1: fresh-join terminal Leave before JoinResponse must emit Disconnected and NEVER false Reconnected (reconnected={saw_reconnected}, disconnected={saw_disconnected})"
        );
        let _ = client.leave().await;
        server.shutdown();
    }

    #[tokio::test]
    async fn livekit_ws_upgrade_uses_browser_headers_and_js_sdk_params_and_audio_features() {
        let server = crate::start_livekit_mock_server(
            "127.0.0.1:0".parse().unwrap(),
            crate::LiveKitMockConfig::default(),
        )
        .await
        .expect("start mock server");

        let (client, _info) = LiveKitClient::connect(&server.ws_url(), "tok-align")
            .await
            .expect("connect");

        let upgrades = server.recorded_upgrades().await;
        assert_eq!(upgrades.len(), 1);
        let up = &upgrades[0];
        assert!(
            up.query.contains("sdk=js") && !up.query.contains("sdk=rust"),
            "LiveKit WS query must announce JS SDK instead of sdk=rust (got: {})",
            up.query
        );
        assert!(
            !up.query.contains("version=0.1.0"),
            "LiveKit WS query must not announce version=0.1.0 (got: {})",
            up.query
        );
        assert!(
            up.user_agent
                .as_deref()
                .is_some_and(|ua| ua.contains("Chrome/")),
            "LiveKit WS upgrade must send browser User-Agent header (got: {:?})",
            up.user_agent
        );
        assert!(
            up.origin.as_deref().is_some_and(|o| o.starts_with("http")),
            "LiveKit WS upgrade must send Origin header (got: {:?})",
            up.origin
        );

        let cid = "22b80fec-4d4a-4e97-841e-489688113465";
        let _ = client
            .add_track(
                cid,
                "microphone",
                LiveKitTrackKind::Audio,
                LiveKitTrackSource::Microphone,
                0,
                0,
            )
            .await
            .expect("add_track audio");

        let tracks = server.recorded_add_tracks().await;
        assert_eq!(tracks.len(), 1);
        assert!(
            tracks[0].disable_dtx,
            "Microphone AddTrackRequest must set disable_dtx=true like browser LiveKit JS SDK"
        );
        assert!(
            tracks[0]
                .audio_features
                .contains(&(lk::AudioTrackFeature::TfNoDtx as i32))
                && tracks[0]
                    .audio_features
                    .contains(&(lk::AudioTrackFeature::TfEchoCancellation as i32)),
            "Microphone AddTrackRequest must include standard browser audio_features (got: {:?})",
            tracks[0].audio_features
        );

        client.leave().await.unwrap();
        server.shutdown();
    }
}
