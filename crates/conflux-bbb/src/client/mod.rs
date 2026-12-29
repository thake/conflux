//! BigBlueButton 3.0+ GraphQL-over-WebSocket (`graphql-transport-ws`) client.
//!
//! Connects to `bbb-graphql-middleware` (`/graphql`) using `X-Session-Token`, subscribes to:
//! - `user_current` (guest lobby admission `WAIT` → `ALLOW` / `DENY`, moderator status)
//! - `user` (participant roster, mute/video/raiseHand state)
//! - `chat_message_public` & `user_typing_public`
//! - `pres_page_curr` & `pres_annotation_curr` (read-only slides + `tldraw` v2 whiteboard)
//! - `breakoutRoom` (breakout rooms list, join URLs, remaining time, participants)
//! - `screenshare` (active WebRTC screen share state)
//!
//! And executes BBB 3.0 GraphQL mutations for chat, typing, leaving, and full breakout control.

use crate::error::{BbbError, Result};
use crate::url::BbbMeetingUrl;
use crate::version::{BbbGeneration, BbbMediaBridge, BbbMediaBridges, BbbServerVersion};
use crate::whiteboard::{BbbWhiteboardShape, encode_tldraw_annotation, parse_tldraw_annotation};
use futures_util::{SinkExt, StreamExt};
use jiff::Timestamp;
use reqwest::Client;
use reqwest::cookie::CookieStore;
use serde::{Deserialize, Serialize};
use serde_json::{Value, json};
use std::collections::HashMap;
use std::sync::Arc;
use tokio::sync::{Mutex, RwLock, broadcast, mpsc, oneshot};
use tokio_tungstenite::tungstenite::Message;
use tokio_tungstenite::tungstenite::client::IntoClientRequest;
use tokio_tungstenite::tungstenite::http::HeaderValue;
use tracing::{debug, info, warn};
use uuid::Uuid;

mod controls;
mod graphql_chat;
mod graphql_room;
mod graphql_users;
mod presentation;
#[cfg(test)]
mod tests;
mod transport;
mod types;

use graphql_users::handle_graphql_frame;
pub use presentation::MAX_PRESENTATION_UPLOAD_BYTES;
use transport::*;
use types::PendingMutations;
pub use types::*;

struct ActiveConnection {
    ws_tx: mpsc::Sender<String>,
    pending_mutations: PendingMutations,
    task: tokio::task::JoinHandle<()>,
}

impl Drop for ActiveConnection {
    fn drop(&mut self) {
        self.task.abort();
    }
}

/// Standard desktop Chrome User-Agent & Accept-Language headers aligned with BBB HTML5 clients.
pub(crate) use conflux_common::{
    BROWSER_ACCEPT_LANGUAGE as BBB_ACCEPT_LANGUAGE, BROWSER_USER_AGENT as BBB_BROWSER_USER_AGENT,
};

struct SharedBbbState {
    origin: String,
    client_session_uuid: String,
    self_user_id: Option<String>,
    self_display_name: Option<String>,
    is_moderator: bool,
    is_presenter: bool,
    meeting_id: Option<String>,
    voice_conf: Option<String>,
    join_sent: bool,
    in_meeting_subscribed: bool,
    livekit_v4_sub_id: Option<String>,
    livekit_v3_fallback_sent: bool,
    session_token: Option<String>,
    ws_cookie: Option<String>,
    ws_sfu_url: Option<String>,
    ws_livekit_url: Option<String>,
    livekit_token: Option<String>,
    livekit_room_name: Option<String>,
    server_version: BbbServerVersion,
    media_bridges: BbbMediaBridges,
    state: Option<BbbState>,
    breakout_rooms: Vec<BbbBreakoutRoom>,
    breakout_duration_secs: Option<u32>,
    breakout_started_at: Option<Timestamp>,
    breakout_free_join: Option<bool>,
    active_breakout_id: Option<String>,
    current_slide: Option<BbbPresentationSlide>,
    slide_fetch_task: Option<tokio::task::JoinHandle<()>>,
    participants: HashMap<String, BbbParticipant>,
    roster_initialized: bool,
    joined_at: Timestamp,
    active_cameras: Vec<(String, String, String)>,
    camera_quality_policy: BbbCameraQualityPolicy,
    last_self_role: Option<(bool, bool)>,
    last_self_muted: Option<bool>,
    self_camera_privileged: bool,
    self_voice_joined: bool,
    voice_joined_notify: Arc<tokio::sync::Notify>,
    last_app_rtt_ms: Option<f64>,
    pending_chat_last_seen: Option<(String, String)>,
    seen_chat_ids: BoundedSeenSet,
    seen_reaction_events: BoundedSeenSet,
    reactions_stream_active: bool,
    private_chats_by_user: HashMap<String, String>,
    private_chat_peers: HashMap<String, (String, String)>,
    active_typers: HashMap<String, String>,
    active_screenshare_stream: Option<String>,
    screenshare_has_audio: bool,
}

impl Default for SharedBbbState {
    fn default() -> Self {
        Self {
            origin: String::new(),
            client_session_uuid: String::new(),
            self_user_id: None,
            self_display_name: None,
            is_moderator: false,
            is_presenter: false,
            meeting_id: None,
            voice_conf: None,
            join_sent: false,
            in_meeting_subscribed: false,
            livekit_v4_sub_id: None,
            livekit_v3_fallback_sent: false,
            session_token: None,
            ws_cookie: None,
            ws_sfu_url: None,
            ws_livekit_url: None,
            livekit_token: None,
            livekit_room_name: None,
            server_version: BbbServerVersion::default(),
            media_bridges: BbbMediaBridges::default(),
            state: None,
            breakout_rooms: Vec::new(),
            breakout_duration_secs: None,
            breakout_started_at: None,
            breakout_free_join: None,
            active_breakout_id: None,
            current_slide: None,
            slide_fetch_task: None,
            participants: HashMap::new(),
            roster_initialized: false,
            joined_at: Timestamp::now(),
            active_cameras: Vec::new(),
            camera_quality_policy: BbbCameraQualityPolicy::default(),
            last_self_role: None,
            last_self_muted: None,
            self_camera_privileged: false,
            self_voice_joined: false,
            voice_joined_notify: Arc::new(tokio::sync::Notify::new()),
            last_app_rtt_ms: None,
            pending_chat_last_seen: None,
            seen_chat_ids: BoundedSeenSet::new(MAX_SEEN_CHAT_IDS),
            seen_reaction_events: BoundedSeenSet::new(128),
            reactions_stream_active: false,
            private_chats_by_user: HashMap::new(),
            private_chat_peers: HashMap::new(),
            active_typers: HashMap::new(),
            active_screenshare_stream: None,
            screenshare_has_audio: false,
        }
    }
}

impl Drop for SharedBbbState {
    fn drop(&mut self) {
        if let Some(h) = self.slide_fetch_task.take() {
            h.abort();
        }
        if let Some(sl) = self.current_slide.take()
            && let Some(bytes) = sl.image_bytes
        {
            bytes.clear();
        }
    }
}

#[derive(Clone)]
pub struct BbbClient {
    http: Client,
    cookie_jar: Arc<reqwest::cookie::Jar>,
    events_tx: broadcast::Sender<BbbEvent>,
    conn: Arc<Mutex<Option<ActiveConnection>>>,
    shared: Arc<RwLock<SharedBbbState>>,
}

impl BbbClient {
    pub fn new() -> Result<Self> {
        let cookie_jar = Arc::new(reqwest::cookie::Jar::default());
        let http = transport::build_bbb_http_client(Arc::clone(&cookie_jar))?;
        let (events_tx, _) = broadcast::channel(256);
        Ok(Self {
            http,
            cookie_jar,
            events_tx,
            conn: Arc::new(Mutex::new(None)),
            shared: Arc::new(RwLock::new(SharedBbbState::default())),
        })
    }

    pub fn subscribe(&self) -> broadcast::Receiver<BbbEvent> {
        self.events_tx.subscribe()
    }

    pub async fn is_moderator(&self) -> bool {
        self.shared.read().await.is_moderator
    }

    pub async fn is_presenter(&self) -> bool {
        self.shared.read().await.is_presenter
    }

    pub async fn is_camera_privileged(&self) -> bool {
        self.shared.read().await.self_camera_privileged
    }

    /// Returns cached active BBB 3.0 camera streams `(stream_id, user_id, user_name)` so
    /// late-starting SFU media bridges never miss cameras that were active before join.
    pub async fn active_camera_streams(&self) -> Vec<(String, String, String)> {
        self.shared.read().await.active_cameras.clone()
    }

    /// Returns the parsed BBB 3.0 `cameraQualityThresholds` + webcam pagination policy.
    pub async fn camera_quality_policy(&self) -> BbbCameraQualityPolicy {
        self.shared.read().await.camera_quality_policy.clone()
    }

    /// Returns whether a remote screen share is already active in this meeting.
    pub async fn has_active_screenshare(&self) -> bool {
        self.shared.read().await.active_screenshare_stream.is_some()
    }

    /// Whether the currently active remote BBB screenshare advertises `hasAudio: true`.
    pub async fn active_screenshare_has_audio(&self) -> bool {
        self.shared.read().await.screenshare_has_audio
    }

    /// Returns `(meeting_id, voice_conf, user_id, display_name)` required by BBB 3.0
    /// `bbb-webrtc-sfu` `ScreenshareBroker` (`internalMeetingId`, `voiceBridge`, `callerName`, `userName`).
    pub async fn screenshare_context(&self) -> Option<(String, String, String, String)> {
        let s = self.shared.read().await;
        Some((
            s.meeting_id.clone()?,
            s.voice_conf.clone()?,
            s.self_user_id.clone()?,
            s.self_display_name
                .clone()
                .unwrap_or_else(|| "Participant".into()),
        ))
    }

    /// Assigns presenter role (required to start screen sharing in BBB 3.0; moderator-only).
    pub async fn set_presenter(&self, user_id: &str) -> Result<()> {
        self.execute_mutation(
            "mutation UserSetPresenter($userId: String!) { userSetPresenter(userId: $userId) }",
            json!({ "userId": user_id }),
        )
        .await?;
        Ok(())
    }

    /// Returns a snapshot of the current participant roster for UI restoration (e.g. returning from breakout rooms).
    pub async fn participants(&self) -> Vec<BbbParticipant> {
        let s = self.shared.read().await;
        let mut list: Vec<BbbParticipant> = s.participants.values().cloned().collect();
        list.sort_by_key(|a| a.display_name.to_lowercase());
        list
    }

    pub async fn self_user_id(&self) -> Option<String> {
        self.shared.read().await.self_user_id.clone()
    }

    pub async fn client_session_uuid(&self) -> String {
        let uuid = self.shared.read().await.client_session_uuid.clone();
        if uuid.is_empty() {
            Uuid::new_v4().to_string()
        } else {
            uuid
        }
    }

    pub async fn probe(&self, raw_url: &str) -> Result<BbbProbeInfo> {
        let parsed = BbbMeetingUrl::parse(raw_url)?;
        // Never execute a mutating `/bigbluebutton/api/join` GET during a read-only probe,
        // as bbb-web immediately registers a new user & sessionToken on every `/api/join` hit.
        if parsed.session_token.is_some() || parsed.raw.contains("/bigbluebutton/api/join") {
            let server_version = detect_server_version(&self.http, &parsed.origin).await;
            return Ok(BbbProbeInfo {
                resolved_session_token: parsed.session_token.clone(),
                url: parsed,
                server_reachable: server_version.generation != BbbGeneration::Unknown
                    || server_version.api_version.is_some(),
                server_version,
            });
        }
        let resp = self.http.get(&parsed.raw).send().await?;
        let final_url = resp.url().to_string();
        let final_parsed = BbbMeetingUrl::parse(&final_url).ok();
        let token = final_parsed.as_ref().and_then(|u| u.session_token.clone());
        let probe_origin = final_parsed
            .as_ref()
            .map(|u| u.origin.as_str())
            .unwrap_or(parsed.origin.as_str());
        let server_version = detect_server_version(&self.http, probe_origin).await;
        Ok(BbbProbeInfo {
            url: parsed,
            server_reachable: resp.status().is_success() || resp.status().is_redirection(),
            resolved_session_token: token,
            server_version,
        })
    }

    /// Joins a BigBlueButton 3.0+ meeting via `graphql-transport-ws`.
    pub async fn join(&self, raw_url: &str, display_name: &str) -> Result<()> {
        if self.conn.lock().await.is_some() {
            let _ = self.leave().await;
        }
        let _ = self
            .events_tx
            .send(BbbEvent::StateChanged(BbbState::Connecting));

        let mut parsed = BbbMeetingUrl::parse(raw_url)?;
        let mut ws_cookie: Option<String> = None;
        let session_token = if let Some(tok) = parsed.session_token.clone() {
            tok
        } else {
            // 1. Try Greenlight Instant Trial (`/api/v1/demo/<slug>.json` -> `data` string URL)
            //    or Greenlight v3 (`/api/v1/rooms/<slug>/join.json` -> `data.joinUrl`)
            let mut resolved_token = None;
            if let Some(ref slug) = parsed.room_slug {
                let mut candidate_join_url: Option<String> = None;

                if parsed.raw.contains("/demo/") {
                    let demo_api = format!("{}/api/v1/demo/{slug}.json", parsed.origin);
                    if let Ok(resp) = self
                        .http
                        .get(&demo_api)
                        .header("Accept", "application/json")
                        .send()
                        .await
                        && resp.status().is_success()
                        && let Ok(body) = resp.json::<Value>().await
                        && let Some(u) = body.get("data").and_then(Value::as_str)
                    {
                        candidate_join_url = Some(u.to_string());
                    }
                }

                if candidate_join_url.is_none() {
                    let gl3_url = format!("{}/api/v1/rooms/{slug}/join.json", parsed.origin);
                    let access_code = ::url::Url::parse(&parsed.raw)
                        .ok()
                        .and_then(|u| {
                            u.query_pairs()
                                .find(|(k, _)| {
                                    k.eq_ignore_ascii_case("passcode")
                                        || k.eq_ignore_ascii_case("access_code")
                                })
                                .map(|(_, v)| v.into_owned())
                        })
                        .unwrap_or_default();
                    if let Ok(resp) = self
                        .http
                        .post(&gl3_url)
                        .header("Accept", "application/json")
                        .json(&json!({ "name": display_name, "access_code": access_code }))
                        .send()
                        .await
                    {
                        let st = resp.status();
                        if st.is_success() {
                            if let Ok(body) = resp.json::<Value>().await
                                && let Some(u) = body
                                    .pointer("/data/joinUrl")
                                    .or_else(|| body.get("joinUrl"))
                                    .and_then(Value::as_str)
                            {
                                candidate_join_url = Some(u.to_string());
                            }
                        } else if matches!(st.as_u16(), 401 | 403 | 422) {
                            let body_txt = resp.text().await.unwrap_or_default();
                            let lower_b = body_txt.to_ascii_lowercase();
                            if lower_b.contains("access_code")
                                || lower_b.contains("invalidaccesscode")
                                || lower_b.contains("passcode")
                            {
                                return Err(BbbError::GraphQl(
                                    "BigBlueButton room requires a valid access code (passcode)"
                                        .into(),
                                ));
                            }
                            if lower_b.contains("not running")
                                || lower_b.contains("roomnotrunning")
                                || lower_b.contains("has not started")
                            {
                                return Err(BbbError::GraphQl(
                                    "Meeting has not started yet — waiting for the moderator to start the room"
                                        .into(),
                                ));
                            }
                        }
                    }
                }

                if let Some(join_target) = candidate_join_url {
                    conflux_common::validate_derived_endpoint_url(
                        &parsed.origin,
                        &join_target,
                        false,
                    )
                    .map_err(|e| {
                        BbbError::GraphQl(format!("Refusing unsafe Greenlight join URL: {e}"))
                    })?;
                    if let Ok(join_resp) = self.http.get(&join_target).send().await {
                        let cookies: Vec<String> = join_resp
                            .cookies()
                            .map(|c| format!("{}={}", c.name(), c.value()))
                            .collect();
                        if !cookies.is_empty() {
                            ws_cookie = Some(cookies.join("; "));
                        }
                        if let Ok(resolved) = BbbMeetingUrl::parse(join_resp.url().as_str())
                            && let Some(tok) = resolved.session_token.clone()
                        {
                            parsed = resolved;
                            resolved_token = Some(tok);
                        }
                    }
                }
            }

            if let Some(tok) = resolved_token {
                tok
            } else {
                // 2. Fallback: follow direct signed `/bigbluebutton/api/join?...&checksum=...`
                //    or Greenlight v2 redirect. Never mutate signed BBB API URLs (appending
                //    `&name=` invalidates the SHA checksum!).
                let is_signed_api_join = parsed.raw.contains("checksum=")
                    || parsed.raw.contains("/bigbluebutton/api/join");
                let join_url = if is_signed_api_join {
                    parsed.raw.clone()
                } else if parsed.raw.contains('?') {
                    format!("{}&name={}", parsed.raw, urlencoding_simple(display_name))
                } else {
                    format!("{}?name={}", parsed.raw, urlencoding_simple(display_name))
                };
                let resp = self.http.get(&join_url).send().await?;
                let cookies: Vec<String> = resp
                    .cookies()
                    .map(|c| format!("{}={}", c.name(), c.value()))
                    .collect();
                if !cookies.is_empty() {
                    ws_cookie = Some(cookies.join("; "));
                }
                let final_url = resp.url().to_string();
                if let Ok(resolved) = BbbMeetingUrl::parse(&final_url)
                    && let Some(tok) = resolved.session_token.clone()
                {
                    parsed = resolved;
                    tok
                } else {
                    let pre_ver = detect_server_version(&self.http, &parsed.origin).await;
                    if !pre_ver.is_supported() {
                        return Err(BbbError::GraphQl(format!(
                            "Server at {} is running {} — Conflux requires BigBlueButton 3.0+ with GraphQL WebSocket",
                            parsed.origin,
                            pre_ver.label()
                        )));
                    }
                    return Err(BbbError::GraphQl(
                        "Could not extract BBB 3.0 sessionToken from room join URL (if the room requires a login/CAPTCHA or access code, join via browser or copy the /bigbluebutton/api/join URL)".into(),
                    ));
                }
            }
        };

        // Detect BigBlueButton server version (3.0 vs 4.0 vs unsupported 2.x) on the resolved node
        let server_version = detect_server_version(&self.http, &parsed.origin).await;
        if !server_version.is_supported() {
            return Err(BbbError::GraphQl(format!(
                "Server at {} is running {} — Conflux requires BigBlueButton 3.0+ with GraphQL WebSocket",
                parsed.origin,
                server_version.label()
            )));
        }
        if let Some(ref advertised_ws) = server_version.graphql_ws_url {
            let safe_ws = url::Url::parse(advertised_ws)
                .ok()
                .zip(url::Url::parse(&parsed.origin).ok())
                .is_some_and(|(ws_u, orig_u)| {
                    let scheme_ok = if orig_u.scheme() == "https" {
                        ws_u.scheme() == "wss"
                    } else {
                        matches!(ws_u.scheme(), "ws" | "wss")
                    };
                    scheme_ok && ws_u.host_str() == orig_u.host_str()
                });
            if safe_ws {
                parsed.ws_graphql_url = advertised_ws.clone();
            } else {
                warn!(
                    origin = %parsed.origin,
                    "Ignoring advertised graphqlWebsocketUrl that downgrades TLS or crosses origin"
                );
            }
        }
        info!(
            version = %server_version.label(),
            generation = ?server_version.generation,
            origin = %parsed.origin,
            "Detected BigBlueButton server version"
        );

        // Bootstrap REST calls matching the official BBB 3.0 HTML5 client (`meetingStaticData` + `userMetadata`).
        // Non-fatal if the server does not expose REST endpoints (e.g. lightweight unit mocks).
        let html5_referer = format!("{}/html5client/", parsed.origin.trim_end_matches('/'));
        let rest_base = server_version
            .graphql_api_url
            .clone()
            .unwrap_or_else(|| format!("{}/api/rest", parsed.origin.trim_end_matches('/')));
        let safe_rest_base = url::Url::parse(&rest_base)
            .ok()
            .zip(url::Url::parse(&parsed.origin).ok())
            .filter(|(r, o)| r.host_str() == o.host_str() && r.scheme() == o.scheme())
            .map(|_| rest_base.trim_end_matches('/').to_string())
            .unwrap_or_else(|| format!("{}/api/rest", parsed.origin.trim_end_matches('/')));
        for endpoint in ["meetingStaticData", "userMetadata"] {
            let url = format!("{safe_rest_base}/{endpoint}");
            let _ = tokio::time::timeout(
                std::time::Duration::from_secs(2),
                self.http
                    .get(&url)
                    .header("x-session-token", &session_token)
                    .header("Referer", &html5_referer)
                    .header("Sec-Fetch-Site", "same-origin")
                    .header("Sec-Fetch-Mode", "cors")
                    .header("Sec-Fetch-Dest", "empty")
                    .send(),
            )
            .await;
        }

        // Extract all cookies (including JSESSIONID set on intermediate 302 hops) for the BBB node
        if let Ok(origin_url) = ::url::Url::parse(&parsed.origin)
            && let Some(jar_cookie) = self.cookie_jar.cookies(&origin_url)
            && let Ok(s) = jar_cookie.to_str()
            && !s.is_empty()
        {
            ws_cookie = Some(s.to_string());
        }

        let client_session_uuid = Uuid::new_v4().to_string();
        let (mut ws_sink, mut ws_source) = connect_graphql_ws(
            &parsed.ws_graphql_url,
            &parsed.origin,
            &session_token,
            &client_session_uuid,
            ws_cookie.as_deref(),
        )
        .await?;
        info!(ws = %parsed.ws_graphql_url, "Connected to BigBlueButton 3.0 GraphQL WebSocket");

        // Reset shared state and store SFU/LiveKit endpoints + detected version for media negotiation
        {
            let mut s = self.shared.write().await;
            *s = SharedBbbState::default();
            s.origin = parsed.origin.clone();
            s.client_session_uuid = client_session_uuid.clone();
            s.session_token = Some(session_token.clone());
            s.ws_cookie = ws_cookie.clone();
            s.ws_sfu_url = Some(parsed.ws_sfu_url.clone());
            s.ws_livekit_url = Some(parsed.ws_livekit_url.clone());
            s.server_version = server_version.clone();
        }
        let _ = self.events_tx.send(BbbEvent::ServerInfo {
            version: server_version,
            bridges: BbbMediaBridges::default(),
            livekit_url: Some(parsed.ws_livekit_url.clone()),
            livekit_ready: false,
        });

        let (ws_tx, mut ws_rx) = mpsc::channel::<String>(128);
        let pending_mutations: Arc<Mutex<HashMap<String, oneshot::Sender<Result<Value>>>>> =
            Arc::new(Mutex::new(HashMap::new()));

        // Subscribe to `userCurrentSubscription` first (exact canonical operationName in
        // BBB 3.0/4.0 `AllowedSubscriptionsForNotInMeetingUsers`). Once `user_current`
        // delivers `authToken`, we call `userJoinMeeting`, and once `joined`/`currentlyInMeeting`
        // becomes true we subscribe to the in-meeting streams.
        let user_curr_msg = json!({
            "id": Uuid::new_v4().to_string(),
            "type": "subscribe",
            "payload": {
                "operationName": "userCurrentSubscription",
                "query": "subscription userCurrentSubscription { user_current { userId authToken name role guestStatus joined currentlyInMeeting loggedOut presenter isModerator } }",
                "variables": {},
                "extensions": {}
            }
        });
        let _ = ws_tx.send(user_curr_msg.to_string()).await;

        let events_tx = self.events_tx.clone();
        let shared = Arc::clone(&self.shared);
        let pending_bg = Arc::clone(&pending_mutations);
        let http = self.http.clone();
        let origin = parsed.origin.clone();
        let ws_graphql_url = parsed.ws_graphql_url.clone();
        let ws_session_token = session_token.clone();
        let ws_cookie_bg = ws_cookie.clone();
        let client_session_uuid_bg = client_session_uuid.clone();

        let task = tokio::spawn(async move {
            let mut ping_tick = tokio::time::interval(std::time::Duration::from_secs(15));
            ping_tick.set_missed_tick_behavior(tokio::time::MissedTickBehavior::Delay);
            ping_tick.tick().await;
            // Official BBB 3.0/4.0 HTML5 connection-status worker schedules the next
            // `/bigbluebutton/rtt-check` + `userSetConnectionAlive` via `setTimeout(10_000)` after
            // each check completes (first check ~7 s after join).
            let mut next_rtt_at = tokio::time::Instant::now() + std::time::Duration::from_secs(7);
            let mut chat_seen_deadline: Option<tokio::time::Instant> = None;
            const DEAD_TIMEOUT: std::time::Duration = std::time::Duration::from_secs(35);
            'outer: loop {
                let mut channel_closed = false;
                let mut last_rx_at = tokio::time::Instant::now();
                loop {
                    tokio::select! {
                        _ = async {
                            if let Some(dl) = chat_seen_deadline {
                                tokio::time::sleep_until(dl).await;
                            } else {
                                std::future::pending::<()>().await;
                            }
                        } => {
                            chat_seen_deadline = None;
                            let pending = shared.write().await.pending_chat_last_seen.take();
                            if let Some((chat_id, last_seen_at)) = pending {
                                let frame = json!({
                                    "id": Uuid::new_v4().to_string(),
                                    "type": "subscribe",
                                    "payload": {
                                        "operationName": "UpdateChatLastSeen",
                                        "query": "mutation UpdateChatLastSeen($chatId: String, $lastSeenAt: String) { chatSetLastSeen(chatId: $chatId, lastSeenAt: $lastSeenAt) }",
                                        "variables": {
                                            "chatId": chat_id,
                                            "lastSeenAt": last_seen_at,
                                        },
                                        "extensions": {}
                                    }
                                })
                                .to_string();
                                if ws_sink.send(Message::Text(frame.into())).await.is_err() {
                                    break;
                                }
                            }
                        }
                        _ = ping_tick.tick() => {
                            if last_rx_at.elapsed() >= DEAD_TIMEOUT {
                                warn!(
                                    silent_secs = last_rx_at.elapsed().as_secs(),
                                    "BBB GraphQL WebSocket silent past dead-socket timeout; forcing reconnect"
                                );
                                break;
                            }
                            if ws_sink.send(Message::Ping(Vec::new().into())).await.is_err() {
                                break;
                            }
                        }
                        _ = tokio::time::sleep_until(next_rtt_at) => {
                            let (uid_opt, mid_opt, is_connected, last_app_rtt_ms) = {
                                let s = shared.read().await;
                                (
                                    s.self_user_id.clone(),
                                    s.meeting_id.clone(),
                                    s.state == Some(BbbState::Connected),
                                    s.last_app_rtt_ms,
                                )
                            };
                            if is_connected
                                && let (Some(uid), Some(mid)) = (uid_opt, mid_opt)
                            {
                                let rtt_url = format!(
                                    "{}/bigbluebutton/rtt-check?session={}&user={}&meeting={}",
                                    origin.trim_end_matches('/'),
                                    client_session_uuid_bg,
                                    uid,
                                    mid
                                );
                                let referer = format!("{}/html5client/", origin.trim_end_matches('/'));
                                let started = std::time::Instant::now();
                                if let Ok(Ok(resp)) = tokio::time::timeout(
                                    std::time::Duration::from_secs(4),
                                    http.get(&rtt_url)
                                        .header("Referer", &referer)
                                        .header("Sec-Fetch-Site", "same-origin")
                                        .header("Sec-Fetch-Mode", "cors")
                                        .header("Sec-Fetch-Dest", "empty")
                                        .send(),
                                )
                                .await
                                    && resp.status().is_success()
                                {
                                    let net_rtt_ms = started.elapsed().as_millis().max(1) as f64;
                                    let req_id = resp
                                        .headers()
                                        .get("X-Request-Id")
                                        .and_then(|v| v.to_str().ok())
                                        .map(str::to_string)
                                        .unwrap_or_else(|| Uuid::new_v4().to_string());
                                    let vars = build_connection_alive_variables(
                                        &req_id,
                                        &client_session_uuid_bg,
                                        net_rtt_ms,
                                        last_app_rtt_ms,
                                        Timestamp::now(),
                                    );
                                    let alive_mut = json!({
                                        "id": Uuid::new_v4().to_string(),
                                        "type": "subscribe",
                                        "payload": {
                                            "operationName": "UpdateConnectionAliveAt",
                                            "query": "mutation UpdateConnectionAliveAt($serverRequestId: String!, $clientSessionUUID: String!, $networkRttInMs: Float!, $applicationRttInMs: Float, $traceLog: String) { userSetConnectionAlive(serverRequestId: $serverRequestId, clientSessionUUID: $clientSessionUUID, networkRttInMs: $networkRttInMs, applicationRttInMs: $applicationRttInMs, traceLog: $traceLog) }",
                                            "variables": vars,
                                            "extensions": {}
                                        }
                                    });
                                    if ws_sink
                                        .send(Message::Text(alive_mut.to_string().into()))
                                        .await
                                        .is_err()
                                    {
                                        break;
                                    }
                                }
                            }
                            next_rtt_at =
                                tokio::time::Instant::now() + std::time::Duration::from_secs(10);
                        }
                        outgoing = ws_rx.recv() => {
                            let Some(outgoing) = outgoing else {
                                channel_closed = true;
                                break;
                            };
                            if outgoing.is_empty() {
                                channel_closed = true;
                                let _ = ws_sink
                                    .send(Message::Close(Some(
                                        tokio_tungstenite::tungstenite::protocol::CloseFrame {
                                            code: tokio_tungstenite::tungstenite::protocol::frame::coding::CloseCode::Away,
                                            reason: "".into(),
                                        },
                                    )))
                                    .await;
                                let _ = ws_sink.flush().await;
                                break;
                            }
                            debug!(bytes = outgoing.len(), "BBB GraphQL tx frame");
                            if ws_sink.send(Message::Text(outgoing.into())).await.is_err() {
                                break;
                            }
                        }
                        incoming = ws_source.next() => {
                            match incoming {
                                Some(Ok(Message::Text(txt))) => {
                                    last_rx_at = tokio::time::Instant::now();
                                    debug!(bytes = txt.len(), "BBB GraphQL rx frame");
                                    if let Ok(v) = serde_json::from_str::<Value>(&txt) {
                                        if v.get("type").and_then(Value::as_str) == Some("ping") {
                                            const PONG_FRAME: &str =
                                                r#"{"type":"pong","payload":{"message":"keepalive"}}"#;
                                            let _ = ws_sink
                                                .send(Message::Text(PONG_FRAME.into()))
                                                .await;
                                            continue;
                                        }
                                        let mut out_frames = Vec::new();
                                        handle_graphql_frame(
                                            &v,
                                            &events_tx,
                                            &shared,
                                            &pending_bg,
                                            &http,
                                            &origin,
                                            &mut out_frames,
                                        )
                                        .await;
                                        let mut send_failed = false;
                                        for frame in out_frames {
                                            debug!(frame = %frame, "BBB GraphQL tx follow-up frame");
                                            if ws_sink.send(Message::Text(frame.into())).await.is_err() {
                                                send_failed = true;
                                                break;
                                            }
                                        }
                                        if send_failed {
                                            break;
                                        }
                                        if chat_seen_deadline.is_none()
                                            && shared.read().await.pending_chat_last_seen.is_some()
                                        {
                                            // Match official BBB HTML5's ~650 ms `chatSetLastSeen` debounce.
                                            chat_seen_deadline = Some(
                                                tokio::time::Instant::now()
                                                    + std::time::Duration::from_millis(650),
                                            );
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
                                Some(Ok(Message::Close(_))) | None => break,
                                Some(Err(e)) => {
                                    warn!(error = %e, "BBB 3.0 GraphQL WS read error");
                                    break;
                                }
                                _ => {}
                            }
                        }
                    }
                }

                // Fail any pending mutations immediately instead of waiting for their 10 s timeout
                for (_, tx) in pending_bg.lock().await.drain() {
                    let _ = tx.send(Err(BbbError::WebSocket(
                        "BBB GraphQL WebSocket interrupted".into(),
                    )));
                }

                let should_stop = channel_closed
                    || matches!(
                        shared.read().await.state,
                        Some(BbbState::Left) | Some(BbbState::Denied { .. })
                    );
                if should_stop {
                    break 'outer;
                }

                // Unexpected disconnect: attempt automatic reconnect with capped exponential backoff (~60s window)
                let backoffs_ms = [
                    500u64, 1000, 1500, 2000, 3000, 4000, 5000, 5000, 5000, 5000, 5000, 5000, 5000,
                    5000, 5000,
                ];
                let mut reconnected = false;
                for (idx, delay_ms) in backoffs_ms.iter().enumerate() {
                    let attempt = idx + 1;
                    warn!(
                        attempt,
                        max = backoffs_ms.len(),
                        "BBB GraphQL WebSocket interrupted — attempting reconnect"
                    );
                    let _ = events_tx.send(BbbEvent::Error(format!(
                        "Reconnecting to BigBlueButton signaling (attempt {attempt}/{})…",
                        backoffs_ms.len()
                    )));
                    tokio::time::sleep(std::time::Duration::from_millis(*delay_ms)).await;
                    if matches!(
                        shared.read().await.state,
                        Some(BbbState::Left) | Some(BbbState::Denied { .. })
                    ) {
                        break 'outer;
                    }
                    match connect_graphql_ws(
                        &ws_graphql_url,
                        &origin,
                        &ws_session_token,
                        &client_session_uuid_bg,
                        ws_cookie_bg.as_deref(),
                    )
                    .await
                    {
                        Ok((new_sink, new_source)) => {
                            ws_sink = new_sink;
                            ws_source = new_source;
                            {
                                let mut s = shared.write().await;
                                s.in_meeting_subscribed = false;
                                s.join_sent = false;
                                s.livekit_v3_fallback_sent = false;
                            }
                            let resub_msg = json!({
                                "id": Uuid::new_v4().to_string(),
                                "type": "subscribe",
                                "payload": {
                                    "operationName": "userCurrentSubscription",
                                    "query": "subscription userCurrentSubscription { user_current { userId authToken name role guestStatus joined currentlyInMeeting loggedOut presenter isModerator } }",
                                    "variables": {},
                                    "extensions": {}
                                }
                            });
                            if let Err(e) = ws_sink
                                .send(Message::Text(resub_msg.to_string().into()))
                                .await
                            {
                                warn!(attempt, error = %e, "BBB GraphQL resubscribe send failed");
                                continue;
                            }
                            info!(attempt, "Reconnected to BigBlueButton GraphQL WebSocket");
                            match shared.read().await.state {
                                Some(BbbState::Connected) => {
                                    let _ =
                                        events_tx.send(BbbEvent::StateChanged(BbbState::Connected));
                                }
                                Some(BbbState::InLobby) => {
                                    let _ =
                                        events_tx.send(BbbEvent::StateChanged(BbbState::InLobby));
                                }
                                _ => {}
                            }
                            reconnected = true;
                            break;
                        }
                        Err(e) => {
                            warn!(attempt, error = %e, "BBB GraphQL reconnect attempt failed");
                        }
                    }
                }
                if !reconnected {
                    let reason = "BigBlueButton signaling connection lost".to_string();
                    shared.write().await.state = Some(BbbState::Failed(reason.clone()));
                    let _ = events_tx.send(BbbEvent::StateChanged(BbbState::Failed(reason)));
                    break 'outer;
                }
            }
        });

        *self.conn.lock().await = Some(ActiveConnection {
            ws_tx,
            pending_mutations,
            task,
        });
        Ok(())
    }
}
