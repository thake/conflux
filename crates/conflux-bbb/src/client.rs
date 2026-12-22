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
use chrono::{DateTime, Utc};
use futures_util::{SinkExt, StreamExt};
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

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum BbbState {
    Idle,
    Connecting,
    InLobby,
    Connected,
    Denied { reason: String },
    Left,
    Failed(String),
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum BbbRole {
    Moderator,
    Presenter,
    Viewer,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct BbbParticipant {
    pub id: String,
    pub display_name: String,
    pub role: BbbRole,
    pub audio_muted: bool,
    pub video_active: bool,
    pub hand_raised: bool,
    pub reaction_emoji: Option<String>,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct BbbChatMessage {
    pub id: String,
    pub sender_id: String,
    pub sender_name: String,
    pub text: String,
    pub timestamp: DateTime<Utc>,
    pub is_self: bool,
    pub recipient_id: Option<String>,
    pub recipient_name: Option<String>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct BbbBreakoutParticipant {
    pub user_id: String,
    pub display_name: String,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct BbbBreakoutRoom {
    pub id: String,
    pub name: String,
    pub sequence: u32,
    pub duration_secs: u32,
    pub remaining_secs: Option<u32>,
    pub is_free_join: bool,
    pub join_url: Option<String>,
    pub participants: Vec<BbbBreakoutParticipant>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct BbbCreateBreakoutRoomsRequest {
    pub room_count: u32,
    pub duration_minutes: u32,
    pub free_join: bool,
    pub record: bool,
    pub room_names: Vec<String>,
    pub assignments: Vec<(u32, String)>,
}

/// Maximum number of chat message IDs retained in the deduplication ring.
pub const MAX_SEEN_CHAT_IDS: usize = 2_000;
/// Maximum number of whiteboard shapes retained per presentation slide.
pub const MAX_WHITEBOARD_SHAPES: usize = 2_000;

/// Revocable shared slide image buffer.
///
/// Stored inside [`BbbPresentationSlide`] so that when a newer slide replaces the current one
/// (or when the meeting ends), calling [`Self::clear`] immediately releases the underlying
/// `Arc<[u8]>` even if older `PresentationUpdated` events are still sitting inside `broadcast`
/// ring buffers.
#[derive(Debug, Clone, Default)]
pub struct SlideImageBytes {
    inner: Arc<std::sync::RwLock<Option<Arc<[u8]>>>>,
}

impl PartialEq for SlideImageBytes {
    fn eq(&self, other: &Self) -> bool {
        Arc::ptr_eq(&self.inner, &other.inner) || self.as_arc() == other.as_arc()
    }
}

impl SlideImageBytes {
    pub fn new(bytes: impl Into<Arc<[u8]>>) -> Self {
        Self {
            inner: Arc::new(std::sync::RwLock::new(Some(bytes.into()))),
        }
    }

    pub fn as_arc(&self) -> Option<Arc<[u8]>> {
        self.inner.read().ok().and_then(|g| g.clone())
    }

    pub fn len(&self) -> usize {
        self.inner
            .read()
            .ok()
            .and_then(|g| g.as_ref().map(|b| b.len()))
            .unwrap_or(0)
    }

    pub fn is_empty(&self) -> bool {
        self.len() == 0
    }

    pub fn clear(&self) {
        if let Ok(mut g) = self.inner.write() {
            *g = None;
        }
    }
}

#[derive(Debug, Clone, PartialEq)]
pub struct BbbPresentationSlide {
    pub presentation_id: String,
    pub page_id: String,
    pub presentation_name: String,
    pub page_num: u32,
    pub total_pages: u32,
    pub image_url: Option<String>,
    pub image_bytes: Option<SlideImageBytes>,
    pub width: f64,
    pub height: f64,
    pub annotations: Vec<BbbWhiteboardShape>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct BbbPollOption {
    pub id: u32,
    pub key: String,
    pub vote_count: u32,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct BbbPoll {
    pub id: String,
    pub question: String,
    pub multiple_response: bool,
    pub ended: bool,
    pub published: bool,
    pub options: Vec<BbbPollOption>,
}

/// Camera encoding profile advertised by BBB 3.0 `public.kurento.cameraProfiles`.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct BbbCameraProfile {
    pub id: String,
    pub bitrate_kbps: u32,
    pub width: u32,
    pub height: u32,
    pub frame_rate: u32,
}

/// Room-size step-down threshold from BBB 3.0 `public.kurento.cameraQualityThresholds.thresholds`.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct BbbCameraQualityThreshold {
    pub threshold: usize,
    pub profile: String,
}

/// Parsed BBB 3.0 `public.kurento.cameraQualityThresholds` + `cameraProfiles` + pagination policy.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct BbbCameraQualityPolicy {
    pub enabled: bool,
    pub debounce_ms: u64,
    pub privileged_streams: bool,
    pub pagination_enabled: bool,
    pub max_visible_webcams: usize,
    pub profiles: Vec<BbbCameraProfile>,
    pub thresholds: Vec<BbbCameraQualityThreshold>,
}

impl Default for BbbCameraQualityPolicy {
    fn default() -> Self {
        Self {
            enabled: true,
            debounce_ms: 2500,
            privileged_streams: true,
            pagination_enabled: true,
            max_visible_webcams: 12,
            profiles: vec![
                BbbCameraProfile {
                    id: "low-u8".into(),
                    bitrate_kbps: 150,
                    width: 320,
                    height: 240,
                    frame_rate: 15,
                },
                BbbCameraProfile {
                    id: "low-u12".into(),
                    bitrate_kbps: 100,
                    width: 160,
                    height: 120,
                    frame_rate: 10,
                },
                BbbCameraProfile {
                    id: "low".into(),
                    bitrate_kbps: 100,
                    width: 320,
                    height: 240,
                    frame_rate: 15,
                },
                BbbCameraProfile {
                    id: "medium".into(),
                    bitrate_kbps: 200,
                    width: 640,
                    height: 480,
                    frame_rate: 15,
                },
            ],
            thresholds: vec![
                BbbCameraQualityThreshold {
                    threshold: 8,
                    profile: "low-u8".into(),
                },
                BbbCameraQualityThreshold {
                    threshold: 12,
                    profile: "low-u12".into(),
                },
            ],
        }
    }
}

impl BbbCameraQualityPolicy {
    /// Parses BBB 3.0 `meeting_clientSettings.clientSettingsJson` (`public.kurento.*`), falling
    /// back cleanly to stock BBB 3.0 defaults for any omitted fields.
    pub fn parse_from_client_settings(cs: &Value) -> Self {
        let mut policy = Self::default();
        let Some(kurento) = cs.pointer("/public/kurento") else {
            return policy;
        };
        if let Some(pag) = kurento.get("paginationEnabled").and_then(Value::as_bool) {
            policy.pagination_enabled = pag;
        }
        if let Some(max_cams) = kurento
            .pointer("/paginationThresholds/desktopPageSizes/0")
            .and_then(Value::as_u64)
            .or_else(|| {
                kurento
                    .pointer("/paginationThresholds/thresholds/0/desktopPageSize")
                    .and_then(Value::as_u64)
            })
            .filter(|&v| (2..=64).contains(&v))
        {
            policy.max_visible_webcams = max_cams as usize;
        }
        if let Some(profs) = kurento.get("cameraProfiles").and_then(Value::as_array) {
            let mut parsed_profiles = Vec::new();
            for p in profs {
                let Some(id) = p.get("id").and_then(Value::as_str) else {
                    continue;
                };
                let bitrate_kbps = p.get("bitrate").and_then(Value::as_u64).unwrap_or(150) as u32;
                let width =
                    parse_media_constraint_u32(p.pointer("/constraints/width")).unwrap_or(0);
                let height =
                    parse_media_constraint_u32(p.pointer("/constraints/height")).unwrap_or(0);
                let frame_rate =
                    parse_media_constraint_u32(p.pointer("/constraints/frameRate")).unwrap_or(15);
                parsed_profiles.push(BbbCameraProfile {
                    id: id.to_string(),
                    bitrate_kbps,
                    width,
                    height,
                    frame_rate,
                });
            }
            if !parsed_profiles.is_empty() {
                policy.profiles = parsed_profiles;
            }
        }
        if let Some(cqt) = kurento.get("cameraQualityThresholds") {
            if let Some(en) = cqt.get("enabled").and_then(Value::as_bool) {
                policy.enabled = en;
            }
            if let Some(db) = cqt.get("debounceTime").and_then(Value::as_u64) {
                policy.debounce_ms = db.clamp(100, 15_000);
            }
            if let Some(priv_s) = cqt.get("privilegedStreams").and_then(Value::as_bool) {
                policy.privileged_streams = priv_s;
            }
            if let Some(arr) = cqt.get("thresholds").and_then(Value::as_array) {
                let mut parsed_t: Vec<BbbCameraQualityThreshold> = arr
                    .iter()
                    .filter_map(|t| {
                        let threshold = t.get("threshold").and_then(Value::as_u64)? as usize;
                        let profile = t.get("profile").and_then(Value::as_str)?.to_string();
                        Some(BbbCameraQualityThreshold { threshold, profile })
                    })
                    .collect();
                parsed_t.sort_by_key(|t| t.threshold);
                if !parsed_t.is_empty() {
                    policy.thresholds = parsed_t;
                }
            }
        }
        policy
    }

    /// Resolves the outbound camera bitrate cap in bits/sec for `active_camera_count` streams,
    /// matching stock BBB 3.0 `cameraQualityThresholds`. Returns `None` when uncapped (below all
    /// thresholds, disabled, or exempted as a privileged/presenter stream).
    pub fn resolve_bitrate_cap_bps(
        &self,
        active_camera_count: usize,
        is_privileged: bool,
    ) -> Option<u32> {
        if !self.enabled || (is_privileged && self.privileged_streams) {
            return None;
        }
        let matched = self
            .thresholds
            .iter()
            .filter(|t| active_camera_count >= t.threshold)
            .max_by_key(|t| t.threshold)?;
        if matched.profile.eq_ignore_ascii_case("original") {
            return None;
        }
        let kbps = self
            .profiles
            .iter()
            .find(|p| p.id.eq_ignore_ascii_case(&matched.profile))
            .map(|p| p.bitrate_kbps)
            .unwrap_or_else(|| {
                if matched.profile.contains("12") || matched.profile.contains("16") {
                    100
                } else if matched.profile.contains("low") {
                    150
                } else {
                    250
                }
            });
        Some(kbps.clamp(64, 2_000) * 1_000)
    }

    /// Resolves the outbound camera maximum height ceiling (in pixels) for `active_camera_count`
    /// streams from `cameraQualityThresholds` + `cameraProfiles`. Returns `None` when uncapped.
    pub fn resolve_max_height(
        &self,
        active_camera_count: usize,
        is_privileged: bool,
    ) -> Option<u32> {
        if !self.enabled || (is_privileged && self.privileged_streams) {
            return None;
        }
        let matched = self
            .thresholds
            .iter()
            .filter(|t| active_camera_count >= t.threshold)
            .max_by_key(|t| t.threshold)?;
        if matched.profile.eq_ignore_ascii_case("original") {
            return None;
        }
        let height = self
            .profiles
            .iter()
            .find(|p| p.id.eq_ignore_ascii_case(&matched.profile))
            .map(|p| p.height)
            .filter(|&h| h > 0)
            .unwrap_or_else(|| {
                if matched.profile.contains("12") || matched.profile.contains("16") {
                    180
                } else if matched.profile.contains("low") {
                    240
                } else {
                    480
                }
            });
        Some(height.clamp(120, 1080))
    }
}

/// Parses a WebRTC `MediaTrackConstraints` numeric field accepting either a bare integer (`240`)
/// or an object constraint (`{ "ideal": 240 }` / `{ "max": 240 }` / `{ "exact": 240 }`).
fn parse_media_constraint_u32(val: Option<&Value>) -> Option<u32> {
    let v = val?;
    v.as_u64()
        .or_else(|| v.get("ideal").and_then(Value::as_u64))
        .or_else(|| v.get("max").and_then(Value::as_u64))
        .or_else(|| v.get("exact").and_then(Value::as_u64))
        .map(|n| n as u32)
}

#[derive(Debug, Clone)]
pub enum BbbEvent {
    StateChanged(BbbState),
    ParticipantJoined(BbbParticipant),
    ParticipantUpdated(BbbParticipant),
    ParticipantLeft {
        id: String,
    },
    ChatReceived(BbbChatMessage),
    ReactionReceived {
        participant_id: String,
        participant_name: String,
        emoji: String,
    },
    TypingStatus {
        participant_name: String,
        is_typing: bool,
    },
    ScreenShareStarted {
        presenter_id: String,
        presenter_name: String,
    },
    ScreenShareStopped {
        presenter_id: String,
    },
    BreakoutRoomsUpdated(Vec<BbbBreakoutRoom>),
    BreakoutRoomJoined {
        room_id: String,
        room_name: String,
    },
    BreakoutRoomLeft,
    PresentationUpdated(BbbPresentationSlide),
    PresentationCleared,
    PollUpdated(Option<BbbPoll>),
    CameraStreamsUpdated(Vec<(String, String, String)>),
    CameraQualityPolicyUpdated(BbbCameraQualityPolicy),
    SelfRoleUpdated {
        is_moderator: bool,
        is_presenter: bool,
    },
    SelfForceMuted(bool),
    ServerInfo {
        version: BbbServerVersion,
        bridges: BbbMediaBridges,
        livekit_url: Option<String>,
        livekit_ready: bool,
    },
    Error(String),
}

#[derive(Debug, Clone)]
pub struct BbbProbeInfo {
    pub url: BbbMeetingUrl,
    pub server_reachable: bool,
    pub resolved_session_token: Option<String>,
    pub server_version: BbbServerVersion,
}

type PendingMutations = Arc<Mutex<HashMap<String, oneshot::Sender<Result<Value>>>>>;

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
pub(crate) const BBB_BROWSER_USER_AGENT: &str = "Mozilla/5.0 (X11; Linux x86_64) AppleWebKit/537.36 (KHTML, like Gecko) Chrome/136.0.0.0 Safari/537.36";
pub(crate) const BBB_ACCEPT_LANGUAGE: &str = "en-US,en;q=0.9";

#[derive(Default)]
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
    breakout_started_at: Option<DateTime<Utc>>,
    breakout_free_join: Option<bool>,
    active_breakout_id: Option<String>,
    current_slide: Option<BbbPresentationSlide>,
    slide_fetch_task: Option<tokio::task::JoinHandle<()>>,
    participants: HashMap<String, BbbParticipant>,
    active_cameras: Vec<(String, String, String)>,
    camera_quality_policy: BbbCameraQualityPolicy,
    last_self_role: Option<(bool, bool)>,
    last_self_muted: Option<bool>,
    self_voice_joined: bool,
    voice_joined_notify: Arc<tokio::sync::Notify>,
    last_app_rtt_ms: Option<f64>,
    pending_chat_last_seen: Option<(String, String)>,
    seen_chat_ids: std::collections::HashSet<String>,
    seen_chat_order: std::collections::VecDeque<String>,
    private_chats_by_user: HashMap<String, String>,
    private_chat_peers: HashMap<String, (String, String)>,
    active_typers: HashMap<String, String>,
    seen_screenshare: bool,
    screenshare_has_audio: bool,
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
        let mut default_headers = reqwest::header::HeaderMap::new();
        default_headers.insert(
            reqwest::header::ACCEPT_LANGUAGE,
            reqwest::header::HeaderValue::from_static(BBB_ACCEPT_LANGUAGE),
        );
        let http = Client::builder()
            .user_agent(BBB_BROWSER_USER_AGENT)
            .default_headers(default_headers)
            .referer(false)
            .cookie_provider(Arc::clone(&cookie_jar))
            .redirect(reqwest::redirect::Policy::limited(10))
            .connect_timeout(std::time::Duration::from_secs(15))
            .timeout(std::time::Duration::from_secs(30))
            .build()?;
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
        self.shared.read().await.seen_screenshare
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

                if let Some(join_target) = candidate_join_url
                    && let Ok(join_resp) = self.http.get(&join_target).send().await
                {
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
                                        Utc::now(),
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
                            debug!(frame = %outgoing, "BBB GraphQL tx frame");
                            if ws_sink.send(Message::Text(outgoing.into())).await.is_err() {
                                break;
                            }
                        }
                        incoming = ws_source.next() => {
                            match incoming {
                                Some(Ok(Message::Text(txt))) => {
                                    last_rx_at = tokio::time::Instant::now();
                                    debug!(frame = %txt, "BBB GraphQL rx frame");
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

    async fn execute_mutation(&self, query: &str, variables: Value) -> Result<Value> {
        let (ws_tx, pending_map) = {
            let guard = self.conn.lock().await;
            let Some(c) = guard.as_ref() else {
                return Err(BbbError::NotConnected);
            };
            (c.ws_tx.clone(), Arc::clone(&c.pending_mutations))
        };
        let id = format!("mut-{}", Uuid::new_v4());
        let (tx, rx) = oneshot::channel();
        pending_map.lock().await.insert(id.clone(), tx);

        let op_name = query
            .trim_start()
            .strip_prefix("mutation ")
            .and_then(|rest| rest.split(['(', '{', ' ']).next())
            .filter(|s| !s.is_empty());
        let mut inner = json!({
            "query": query,
            "variables": variables,
            "extensions": {},
        });
        if let Some(name) = op_name {
            inner["operationName"] = json!(name);
        }
        let payload = json!({
            "id": id,
            "type": "subscribe",
            "payload": inner,
        });
        if ws_tx.send(payload.to_string()).await.is_err() {
            pending_map.lock().await.remove(&id);
            return Err(BbbError::NotConnected);
        }

        match tokio::time::timeout(std::time::Duration::from_secs(10), rx).await {
            Ok(Ok(res)) => res,
            Ok(Err(_)) => {
                pending_map.lock().await.remove(&id);
                Err(BbbError::GraphQl("GraphQL mutation channel closed".into()))
            }
            Err(_) => {
                pending_map.lock().await.remove(&id);
                Err(BbbError::GraphQl("GraphQL mutation timed out".into()))
            }
        }
    }

    pub async fn send_chat(&self, text: &str) -> Result<()> {
        self.execute_mutation(
            "mutation ChatSendMessage($chatId: String!, $chatMessageInMarkdownFormat: String!) { chatSendMessage(chatId: $chatId, chatMessageInMarkdownFormat: $chatMessageInMarkdownFormat) }",
            json!({
                "chatId": "MAIN-PUBLIC-GROUP-CHAT",
                "chatMessageInMarkdownFormat": text,
            }),
        )
        .await?;
        Ok(())
    }

    /// Creates (if needed) a BBB 3.0/4.0 private 1:1 chat with `recipient_user_id` and sends `text`.
    pub async fn send_private_chat(&self, recipient_user_id: &str, text: &str) -> Result<()> {
        let mut chat_id = self
            .shared
            .read()
            .await
            .private_chats_by_user
            .get(recipient_user_id)
            .cloned();
        if chat_id.is_none() {
            let _ = self
                .execute_mutation(
                    "mutation ChatCreateWithUser($userId: String!) { chatCreateWithUser(userId: $userId) }",
                    json!({ "userId": recipient_user_id }),
                )
                .await?;
            // Wait briefly for Hasura `chat` subscription to populate the new private `chatId`.
            for _ in 0..20 {
                if let Some(id) = self
                    .shared
                    .read()
                    .await
                    .private_chats_by_user
                    .get(recipient_user_id)
                    .cloned()
                {
                    chat_id = Some(id);
                    break;
                }
                tokio::time::sleep(std::time::Duration::from_millis(100)).await;
            }
        }
        let Some(cid) = chat_id else {
            return Err(BbbError::GraphQl(format!(
                "Private chat with user '{recipient_user_id}' was not created by server"
            )));
        };
        self.execute_mutation(
            "mutation ChatSendMessage($chatId: String!, $chatMessageInMarkdownFormat: String!) { chatSendMessage(chatId: $chatId, chatMessageInMarkdownFormat: $chatMessageInMarkdownFormat) }",
            json!({
                "chatId": cid,
                "chatMessageInMarkdownFormat": text,
            }),
        )
        .await?;
        Ok(())
    }

    /// Sets a quick reaction emoji (`👍`, `👏`, `❤️`, etc., or `"none"` to clear) via BBB GraphQL.
    pub async fn send_reaction(&self, emoji: &str) -> Result<()> {
        let val = if emoji.trim().is_empty() {
            "none"
        } else {
            emoji.trim()
        };
        self.execute_mutation(
            "mutation UserSetReactionEmoji($reactionEmoji: String!) { userSetReactionEmoji(reactionEmoji: $reactionEmoji) }",
            json!({ "reactionEmoji": val }),
        )
        .await?;
        Ok(())
    }

    /// Moderator action: mute or unmute another participant's microphone.
    pub async fn mute_participant(&self, user_id: &str, muted: bool) -> Result<()> {
        self.execute_mutation(
            "mutation UserSetMuted($userId: String!, $muted: Boolean!) { userSetMuted(userId: $userId, muted: $muted) }",
            json!({ "userId": user_id, "muted": muted }),
        )
        .await?;
        Ok(())
    }

    /// Moderator action: mute all participants in the meeting (optionally sparing the presenter).
    pub async fn mute_all(&self, except_presenter: bool) -> Result<()> {
        self.execute_mutation(
            "mutation MeetingSetMuted($muted: Boolean!, $exceptPresenter: Boolean!) { meetingSetMuted(muted: $muted, exceptPresenter: $exceptPresenter) }",
            json!({ "muted": true, "exceptPresenter": except_presenter }),
        )
        .await?;
        Ok(())
    }

    /// Moderator action: admit (`ALLOW`) or deny (`DENY`) a waiting-room guest user.
    pub async fn admit_guest(&self, user_id: &str, allow: bool) -> Result<()> {
        let status = if allow { "ALLOW" } else { "DENY" };
        self.execute_mutation(
            "mutation GuestUsersSubmitApprovalStatus($guests: [GuestUserApprovalStatusInput!]!) { guestUsersSubmitApprovalStatus(guests: $guests) }",
            json!({ "guests": [{ "guest": user_id, "status": status }] }),
        )
        .await?;
        Ok(())
    }

    /// Moderator action: remove a participant from the meeting.
    pub async fn kick_participant(&self, user_id: &str, ban_user: bool) -> Result<()> {
        self.execute_mutation(
            "mutation UserEjectFromMeeting($userId: String!, $banUser: Boolean!) { userEjectFromMeeting(userId: $userId, banUser: $banUser) }",
            json!({ "userId": user_id, "banUser": ban_user }),
        )
        .await?;
        Ok(())
    }

    /// Presenter action: submits a whiteboard `tldraw` v2 annotation onto `page_id`.
    pub async fn submit_whiteboard_annotation(
        &self,
        page_id: &str,
        shape: &BbbWhiteboardShape,
    ) -> Result<()> {
        let (sw, sh, resolved_page_id, self_uid, is_mod) = {
            let s = self.shared.read().await;
            let slide = s.current_slide.as_ref();
            let pid = if !page_id.is_empty() {
                page_id.to_string()
            } else {
                slide.map(|sl| sl.page_id.clone()).unwrap_or_default()
            };
            let w = slide.map(|sl| sl.width).unwrap_or(1280.0);
            let h = slide.map(|sl| sl.height).unwrap_or(720.0);
            (
                w,
                h,
                pid,
                s.self_user_id.clone().unwrap_or_default(),
                s.is_moderator,
            )
        };
        if resolved_page_id.is_empty() {
            return Err(BbbError::GraphQl(
                "No active presentation pageId for whiteboard drawing".into(),
            ));
        }
        let ann_id = if shape.id.starts_with("shape:") {
            shape.id.clone()
        } else {
            format!("shape:{}", shape.id)
        };
        let mut info = encode_tldraw_annotation(shape, sw, sh);
        if let Some(obj) = info.as_object_mut() {
            obj.insert("isModerator".into(), json!(is_mod));
        }
        self.execute_mutation(
            "mutation PresAnnotationSubmit($pageId: String!, $annotations: json!) { presAnnotationSubmit(pageId: $pageId, annotations: $annotations) }",
            json!({
                "pageId": resolved_page_id,
                "annotations": [{
                    "id": ann_id,
                    "annotationInfo": info,
                    "wbId": resolved_page_id,
                    "userId": self_uid,
                }],
            }),
        )
        .await?;
        Ok(())
    }

    /// Presenter action: deletes whiteboard annotations from `page_id`.
    pub async fn delete_whiteboard_annotations(
        &self,
        page_id: &str,
        annotation_ids: Vec<String>,
    ) -> Result<()> {
        let resolved_page_id = if !page_id.is_empty() {
            page_id.to_string()
        } else {
            self.shared
                .read()
                .await
                .current_slide
                .as_ref()
                .map(|sl| sl.page_id.clone())
                .unwrap_or_default()
        };
        if resolved_page_id.is_empty() || annotation_ids.is_empty() {
            return Ok(());
        }
        self.execute_mutation(
            "mutation PresAnnotationDelete($pageId: String!, $annotationsIds: [String!]!) { presAnnotationDelete(pageId: $pageId, annotationsIds: $annotationsIds) }",
            json!({
                "pageId": resolved_page_id,
                "annotationsIds": annotation_ids,
            }),
        )
        .await?;
        Ok(())
    }

    pub async fn send_typing(&self) -> Result<()> {
        self.execute_mutation(
            "mutation ChatSetTyping($chatId: String) { chatSetTyping(chatId: $chatId) }",
            json!({ "chatId": "MAIN-PUBLIC-GROUP-CHAT" }),
        )
        .await?;
        Ok(())
    }

    pub async fn set_raise_hand(&self, raised: bool) -> Result<()> {
        let user_id = self.shared.read().await.self_user_id.clone();
        self.execute_mutation(
            "mutation UserSetRaiseHand($raiseHand: Boolean!, $userId: String) { userSetRaiseHand(raiseHand: $raiseHand, userId: $userId) }",
            json!({
                "raiseHand": raised,
                "userId": user_id,
            }),
        )
        .await?;
        Ok(())
    }

    /// Mutes or unmutes the local user's voice state in BBB 3.0/4.0 GraphQL (`userSetMuted`).
    /// Deduplicates against the last acknowledged local voice mute state to avoid redundant no-op mutations.
    pub async fn set_audio_muted(&self, muted: bool) -> Result<()> {
        {
            let mut s = self.shared.write().await;
            if s.last_self_muted == Some(muted) {
                return Ok(());
            }
            s.last_self_muted = Some(muted);
        }
        let res = self
            .execute_mutation(
                "mutation UserSetMuted($muted: Boolean!) { userSetMuted(muted: $muted) }",
                json!({ "muted": muted }),
            )
            .await;
        if res.is_err() {
            // Roll back optimistic cache so a subsequent retry is not suppressed.
            self.shared.write().await.last_self_muted = None;
        }
        res?;
        Ok(())
    }

    /// Notifies BBB 3.0/4.0 GraphQL whether the user is using a listen-only audio input device
    /// (`userSetListenOnlyInput`), matching the official BBB HTML5 audio lifecycle.
    pub async fn set_listen_only_input(&self, listen_only_input: bool) -> Result<()> {
        if !listen_only_input {
            // Classic BBB 3.0 FreeSWITCH fullaudio joins unmuted (`muted: false`); seed
            // `last_self_muted` so an immediate UI mic sync does not emit a redundant
            // `userSetMuted(false)`. On LiveKit, voice joins `muted: true` until unmuted.
            let mut s = self.shared.write().await;
            if s.last_self_muted.is_none() && !s.media_bridges.uses_livekit() {
                s.last_self_muted = Some(false);
            }
        }
        self.execute_mutation(
            "mutation UserSetListenOnlyInput($listenOnlyInputDevice: Boolean!) { userSetListenOnlyInput(listenOnlyInputDevice: $listenOnlyInputDevice) }",
            json!({ "listenOnlyInputDevice": listen_only_input }),
        )
        .await?;
        Ok(())
    }

    /// Waits up to `timeout` until BigBlueButton's GraphQL `user.voice.joined` reports `true`
    /// for the local user (preventing startup `userSetMuted` races before voice conf join).
    pub async fn wait_for_voice_joined(&self, timeout: std::time::Duration) -> bool {
        let notify = {
            let s = self.shared.read().await;
            if s.self_voice_joined {
                return true;
            }
            Arc::clone(&s.voice_joined_notify)
        };
        let deadline = tokio::time::Instant::now() + timeout;
        loop {
            if self.shared.read().await.self_voice_joined {
                return true;
            }
            let remaining = deadline.saturating_duration_since(tokio::time::Instant::now());
            if remaining.is_zero() {
                return false;
            }
            let _ = tokio::time::timeout(remaining, notify.notified()).await;
        }
    }

    /// Performs the LiveKit JS SDK's non-fatal pre-connect `HEAD /livekit` reachability check
    /// using the BBB browser HTTP client.
    pub async fn probe_livekit_http(&self) {
        let (origin, ws_lk_url) = {
            let s = self.shared.read().await;
            (s.origin.clone(), s.ws_livekit_url.clone())
        };
        let target = ws_lk_url
            .as_deref()
            .map(|u| {
                u.trim_end_matches("/rtc")
                    .trim_end_matches('/')
                    .replacen("wss://", "https://", 1)
                    .replacen("ws://", "http://", 1)
            })
            .filter(|u| u.starts_with("http://") || u.starts_with("https://"))
            .unwrap_or_else(|| format!("{}/livekit", origin.trim_end_matches('/')));
        let referer = format!("{}/html5client/", origin.trim_end_matches('/'));
        let _ = tokio::time::timeout(
            std::time::Duration::from_secs(2),
            self.http
                .head(&target)
                .header("Referer", &referer)
                .header("Sec-Fetch-Site", "same-origin")
                .header("Sec-Fetch-Mode", "cors")
                .header("Sec-Fetch-Dest", "empty")
                .send(),
        )
        .await;
    }

    /// Announces a published camera or screenshare LiveKit/SFU stream to BBB 3.0/4.0 GraphQL.
    pub async fn camera_broadcast_start(
        &self,
        stream: &str,
        content_type: &str,
        has_audio: bool,
    ) -> Result<()> {
        self.execute_mutation(
            "mutation CameraBroadcastStart($stream: String!, $contentType: String!, $hasAudio: Boolean!) { cameraBroadcastStart(stream: $stream, contentType: $contentType, hasAudio: $hasAudio) }",
            json!({
                "stream": stream,
                "contentType": content_type,
                "hasAudio": has_audio,
            }),
        )
        .await?;
        Ok(())
    }

    /// Stops a previously announced camera or screenshare stream in BBB 3.0/4.0 GraphQL.
    pub async fn camera_broadcast_stop(&self, stream: &str) -> Result<()> {
        self.execute_mutation(
            "mutation CameraBroadcastStop($stream: String!) { cameraBroadcastStop(stream: $stream) }",
            json!({ "stream": stream }),
        )
        .await?;
        Ok(())
    }

    /// Returns `(ws_sfu_url, session_token)` once joined, for connecting [`crate::BbbSfuClient`].
    pub async fn sfu_connection_info(&self) -> Result<(String, String)> {
        let s = self.shared.read().await;
        match (&s.ws_sfu_url, &s.session_token) {
            (Some(u), Some(t)) => Ok((u.clone(), t.clone())),
            _ => Err(BbbError::NotConnected),
        }
    }

    pub async fn sfu_cookie(&self) -> Option<String> {
        self.shared.read().await.ws_cookie.clone()
    }

    /// Queries BigBlueButton's `/bigbluebutton/api/stuns?sessionToken=...` endpoint to obtain
    /// server-configured STUN and TURN (UDP/TCP/TLS) relay credentials for corporate firewall traversal.
    pub async fn fetch_turn_servers(&self) -> Vec<(String, String, String)> {
        let (ws_sfu_url, token) = {
            let s = self.shared.read().await;
            match (&s.ws_sfu_url, &s.session_token) {
                (Some(u), Some(t)) => (u.clone(), t.clone()),
                _ => return Vec::new(),
            }
        };
        let Ok(parsed) = url::Url::parse(&ws_sfu_url) else {
            return Vec::new();
        };
        let http_scheme = if parsed.scheme() == "wss" {
            "https"
        } else {
            "http"
        };
        let Some(host) = parsed.host_str() else {
            return Vec::new();
        };
        let port_part = parsed.port().map(|p| format!(":{p}")).unwrap_or_default();
        let stuns_url = format!(
            "{http_scheme}://{host}{port_part}/bigbluebutton/api/stuns?sessionToken={token}"
        );
        let html5_referer = format!("{http_scheme}://{host}{port_part}/html5client/");
        let Ok(Ok(resp)) = tokio::time::timeout(
            std::time::Duration::from_secs(2),
            self.http
                .get(&stuns_url)
                .header("Referer", &html5_referer)
                .header("Sec-Fetch-Site", "same-origin")
                .header("Sec-Fetch-Mode", "cors")
                .header("Sec-Fetch-Dest", "empty")
                .send(),
        )
        .await
        else {
            return Vec::new();
        };
        if !resp.status().is_success() {
            return Vec::new();
        }
        let Ok(val) = resp.json::<Value>().await else {
            return Vec::new();
        };
        let mut out = Vec::new();
        if let Some(arr) = val.get("turnServers").and_then(Value::as_array) {
            for item in arr {
                let url = item.get("url").and_then(Value::as_str).unwrap_or("");
                let user = item.get("username").and_then(Value::as_str).unwrap_or("");
                let pass = item
                    .get("password")
                    .or_else(|| item.get("credential"))
                    .and_then(Value::as_str)
                    .unwrap_or("");
                if !url.is_empty() && !user.is_empty() && !pass.is_empty() {
                    out.push((url.to_string(), user.to_string(), pass.to_string()));
                }
            }
        }
        out
    }

    /// Returns the detected BigBlueButton server version (3.0, 4.0+, etc.).
    pub async fn server_version(&self) -> BbbServerVersion {
        self.shared.read().await.server_version.clone()
    }

    /// Returns the active media bridges (`LiveKit` vs `bbb-webrtc-sfu`) for this meeting.
    pub async fn media_bridges(&self) -> BbbMediaBridges {
        self.shared.read().await.media_bridges.clone()
    }

    /// Returns `(ws_livekit_url, jwt_token, room_name)` once LiveKit credentials have been
    /// received from BBB 3.0 (`user_current.livekit.livekitToken`) or BBB 4.0 (`user_current.livekitRooms`).
    pub async fn livekit_connection_info(&self) -> Result<(String, String, Option<String>)> {
        let s = self.shared.read().await;
        match (&s.ws_livekit_url, &s.livekit_token) {
            (Some(url), Some(token)) => {
                Ok((url.clone(), token.clone(), s.livekit_room_name.clone()))
            }
            _ => Err(BbbError::GraphQl(
                "LiveKit credentials not yet available for this BigBlueButton session".into(),
            )),
        }
    }

    pub async fn list_breakout_rooms(&self) -> Result<Vec<BbbBreakoutRoom>> {
        Ok(self.shared.read().await.breakout_rooms.clone())
    }

    pub async fn create_breakout_rooms(&self, req: BbbCreateBreakoutRoomsRequest) -> Result<()> {
        let (is_v4, current_pres_id) = {
            let s = self.shared.read().await;
            (
                s.server_version.generation == BbbGeneration::V4,
                s.current_slide
                    .as_ref()
                    .map(|sl| sl.presentation_id.clone())
                    .unwrap_or_default(),
            )
        };
        let rooms: Vec<Value> = (1..=req.room_count.max(1))
            .map(|seq| {
                let short_name = req
                    .room_names
                    .get((seq - 1) as usize)
                    .cloned()
                    .unwrap_or_else(|| format!("Room {seq}"));
                let users: Vec<String> = req
                    .assignments
                    .iter()
                    .filter(|(s, _)| *s == seq)
                    .map(|(_, uid)| uid.clone())
                    .collect();
                json!({
                    "name": short_name,
                    "shortName": short_name,
                    "sequence": seq,
                    "isDefaultName": req.room_names.is_empty(),
                    "freeJoin": req.free_join,
                    "users": users,
                    "captureNotesFilename": format!("Room_{seq}_Notes"),
                    "captureSlidesFilename": format!("Room_{seq}_Slides"),
                    "allPages": false,
                    "presId": current_pres_id,
                })
            })
            .collect();

        if is_v4 {
            self.execute_mutation(
                "mutation BreakoutRoomCreate($record: Boolean!, $captureNotes: Boolean!, $captureSlides: Boolean!, $durationInSeconds: Int!, $sendInviteToModerators: Boolean!, $inheritLockSettings: Boolean!, $rooms: [BreakoutRoom]!) { breakoutRoomCreate(record: $record, captureNotes: $captureNotes, captureSlides: $captureSlides, durationInSeconds: $durationInSeconds, sendInviteToModerators: $sendInviteToModerators, inheritLockSettings: $inheritLockSettings, rooms: $rooms) }",
                json!({
                    "record": req.record,
                    "captureNotes": false,
                    "captureSlides": false,
                    "durationInSeconds": req.duration_minutes.saturating_mul(60),
                    "sendInviteToModerators": false,
                    "inheritLockSettings": false,
                    "rooms": rooms,
                }),
            )
            .await?;
        } else {
            self.execute_mutation(
                "mutation BreakoutRoomCreate($record: Boolean!, $captureNotes: Boolean!, $captureSlides: Boolean!, $durationInMinutes: Int!, $sendInviteToModerators: Boolean!, $inheritLockSettings: Boolean!, $rooms: [BreakoutRoom]!) { breakoutRoomCreate(record: $record, captureNotes: $captureNotes, captureSlides: $captureSlides, durationInMinutes: $durationInMinutes, sendInviteToModerators: $sendInviteToModerators, inheritLockSettings: $inheritLockSettings, rooms: $rooms) }",
                json!({
                    "record": req.record,
                    "captureNotes": false,
                    "captureSlides": false,
                    "durationInMinutes": req.duration_minutes,
                    "sendInviteToModerators": false,
                    "inheritLockSettings": false,
                    "rooms": rooms,
                }),
            )
            .await?;
        }
        Ok(())
    }

    pub async fn join_breakout_room(&self, room_id: &str) -> Result<(String, String)> {
        let resp = self
            .execute_mutation(
                "mutation BreakoutRoomRequestJoinUrl($breakoutRoomMeetingId: String!) { breakoutRoomRequestJoinUrl(breakoutRoomMeetingId: $breakoutRoomMeetingId) }",
                json!({ "breakoutRoomMeetingId": room_id }),
            )
            .await?;

        // Official BBB 3.0 & 4.0 return `Boolean` (`true`) from `breakoutRoomRequestJoinUrl`
        // and deliver the actual `joinURL` asynchronously on the `breakoutRoom` subscription.
        // Also support a direct string return for lightweight mocks.
        let mut join_url = resp
            .pointer("/data/breakoutRoomRequestJoinUrl")
            .and_then(Value::as_str)
            .filter(|s| !s.is_empty())
            .map(str::to_string);

        let mut room_name = room_id.to_string();
        for attempt in 0..30 {
            {
                let s = self.shared.read().await;
                if let Some(r) = s.breakout_rooms.iter().find(|r| r.id == room_id) {
                    room_name = r.name.clone();
                    if join_url.is_none() && r.join_url.is_some() {
                        join_url = r.join_url.clone();
                    }
                }
            }
            if join_url.is_some() || attempt == 29 {
                break;
            }
            tokio::time::sleep(std::time::Duration::from_millis(100)).await;
        }

        let url = join_url.ok_or_else(|| {
            BbbError::Breakout(format!("No join URL returned for room {room_id}"))
        })?;
        let url = {
            let origin = self.shared.read().await.origin.clone();
            if origin.is_empty() {
                url
            } else {
                normalize_bbb_resource_url(&url, &origin)
            }
        };

        self.shared.write().await.active_breakout_id = Some(room_id.to_string());
        let _ = self.events_tx.send(BbbEvent::BreakoutRoomJoined {
            room_id: room_id.to_string(),
            room_name: room_name.clone(),
        });
        Ok((room_name, url))
    }

    pub async fn leave_breakout_room(&self) -> Result<()> {
        let active = self.shared.write().await.active_breakout_id.take();
        if active.is_some() {
            let _ = self.events_tx.send(BbbEvent::BreakoutRoomLeft);
        }
        Ok(())
    }

    pub async fn close_all_breakout_rooms(&self) -> Result<()> {
        self.execute_mutation(
            "mutation BreakoutRoomEndAll { breakoutRoomEndAll }",
            json!({}),
        )
        .await?;
        self.shared.write().await.active_breakout_id = None;
        Ok(())
    }

    pub async fn extend_breakout_rooms(&self, extra_minutes: u32) -> Result<()> {
        let (is_v4, base_remaining_secs) = {
            let s = self.shared.read().await;
            let rem = s
                .breakout_rooms
                .first()
                .and_then(|r| r.remaining_secs)
                .or_else(|| {
                    compute_breakout_remaining_secs(s.breakout_duration_secs, s.breakout_started_at)
                })
                .or(s.breakout_duration_secs)
                .unwrap_or(15 * 60);
            (s.server_version.generation == BbbGeneration::V4, rem)
        };
        let new_total_secs = base_remaining_secs.saturating_add(extra_minutes.saturating_mul(60));
        if is_v4 {
            self.execute_mutation(
                "mutation BreakoutRoomSetTime($timeInSeconds: Int!) { breakoutRoomSetTime(timeInSeconds: $timeInSeconds) }",
                json!({ "timeInSeconds": new_total_secs }),
            )
            .await?;
        } else {
            let new_total_mins = new_total_secs.div_ceil(60).max(1);
            self.execute_mutation(
                "mutation BreakoutRoomSetTime($timeInMinutes: Int!) { breakoutRoomSetTime(timeInMinutes: $timeInMinutes) }",
                json!({ "timeInMinutes": new_total_mins }),
            )
            .await?;
        }
        Ok(())
    }

    pub async fn send_breakout_broadcast(&self, message: &str) -> Result<()> {
        self.execute_mutation(
            "mutation BreakoutRoomSendMessageToAll($message: String!) { breakoutRoomSendMessageToAll(message: $message) }",
            json!({ "message": message }),
        )
        .await?;
        Ok(())
    }

    async fn ensure_presenter_if_moderator(&self) {
        let maybe_uid = {
            let s = self.shared.read().await;
            if s.is_moderator && !s.is_presenter {
                s.self_user_id.clone()
            } else {
                None
            }
        };
        if let Some(uid) = maybe_uid {
            let _ = self.set_presenter(&uid).await;
        }
    }

    pub async fn create_poll(&self, question: &str, options: Vec<String>) -> Result<()> {
        self.ensure_presenter_if_moderator().await;
        self.execute_mutation(
            "mutation PollCreate($pollType: String!, $pollId: String!, $secretPoll: Boolean!, $question: String!, $multipleResponse: Boolean!, $quiz: Boolean!, $answers: [String]!, $correctAnswer: String) { pollCreate(pollType: $pollType, pollId: $pollId, secretPoll: $secretPoll, question: $question, multipleResponse: $multipleResponse, quiz: $quiz, answers: $answers, correctAnswer: $correctAnswer) }",
            json!({
                "pollType": "CUSTOM",
                "pollId": format!("poll-{}", Uuid::new_v4()),
                "secretPoll": false,
                "question": question,
                "multipleResponse": false,
                "quiz": false,
                "answers": options,
                "correctAnswer": "",
            }),
        )
        .await?;
        Ok(())
    }

    pub async fn vote_poll(&self, poll_id: &str, option_ids: Vec<u32>) -> Result<()> {
        self.execute_mutation(
            "mutation PollSubmitVote($pollId: String!, $answerIds: [Int]!) { pollSubmitUserVote(pollId: $pollId, answerIds: $answerIds) }",
            json!({
                "pollId": poll_id,
                "answerIds": option_ids,
            }),
        )
        .await?;
        Ok(())
    }

    pub async fn publish_poll_results(&self, poll_id: &str) -> Result<()> {
        self.ensure_presenter_if_moderator().await;
        self.execute_mutation(
            "mutation PollPublishResult($pollId: String!, $showAnswer: Boolean) { pollPublishResult(pollId: $pollId, showAnswer: $showAnswer) }",
            json!({ "pollId": poll_id, "showAnswer": false }),
        )
        .await?;
        Ok(())
    }

    pub async fn cancel_poll(&self) -> Result<()> {
        self.ensure_presenter_if_moderator().await;
        self.execute_mutation("mutation PollCancel { pollCancel }", json!({}))
            .await?;
        Ok(())
    }

    pub async fn current_slide(&self) -> Option<BbbPresentationSlide> {
        self.shared.read().await.current_slide.clone()
    }

    pub async fn leave(&self) -> Result<()> {
        {
            let mut s = self.shared.write().await;
            s.state = Some(BbbState::Left);
            if let Some(h) = s.slide_fetch_task.take() {
                h.abort();
            }
            if let Some(sl) = s.current_slide.take()
                && let Some(bytes) = sl.image_bytes
            {
                bytes.clear();
            }
            s.seen_chat_ids.clear();
            s.seen_chat_order.clear();
            s.participants.clear();
            s.active_cameras.clear();
            s.active_typers.clear();
        }
        if self.conn.lock().await.is_some() {
            let _ = self
                .execute_mutation("mutation UserLeaveMeeting { userLeaveMeeting }", json!({}))
                .await;
        }
        if let Some(mut c) = self.conn.lock().await.take() {
            // Send empty sentinel so the WS task transmits an RFC 6455 `1001 StatusGoingAway`
            // close frame (matching browser window close) before exiting cleanly.
            let _ = c.ws_tx.send(String::new()).await;
            if tokio::time::timeout(std::time::Duration::from_millis(120), &mut c.task)
                .await
                .is_err()
            {
                c.task.abort();
            }
        }
        let _ = self.events_tx.send(BbbEvent::StateChanged(BbbState::Left));
        Ok(())
    }
}

/// Normalizes BBB GraphQL resource/join URLs against the active meeting's public `origin`.
///
/// In containerized or Kubernetes BigBlueButton 3.0/4.0 deployments, `apps-akka` and `bbb-web`
/// sometimes emit relative paths (`/bigbluebutton/...`) or internal single-label container
/// hostnames (`http://bbb-web:8090/bigbluebutton/api/join?...`). Because BBB API checksums sign
/// only `call + query_string + secret` (never scheme/host/port), rewriting internal container
/// origins to `origin` makes breakout room joins and presentation downloads work seamlessly.
fn normalize_bbb_resource_url(raw: &str, origin: &str) -> String {
    let trimmed = raw.trim();
    if trimmed.starts_with('/') {
        return format!("{origin}{trimmed}");
    }
    if !(trimmed.starts_with("http://") || trimmed.starts_with("https://")) {
        return format!("{origin}/{trimmed}");
    }
    if let (Ok(parsed), Ok(base)) = (url::Url::parse(trimmed), url::Url::parse(origin))
        && let (Some(h), Some(bh)) = (parsed.host_str(), base.host_str())
        && h != bh
        && !h.contains('.')
        && h != "localhost"
        && h.parse::<std::net::IpAddr>().is_err()
    {
        let pq = match parsed.query() {
            Some(q) => format!("{}?{q}", parsed.path()),
            None => parsed.path().to_string(),
        };
        return format!("{origin}{pq}");
    }
    trimmed.to_string()
}

async fn handle_graphql_frame(
    frame: &Value,
    events_tx: &broadcast::Sender<BbbEvent>,
    shared: &Arc<RwLock<SharedBbbState>>,
    pending_mutations: &PendingMutations,
    http: &Client,
    origin: &str,
    out_frames: &mut Vec<String>,
) {
    let msg_type = frame.get("type").and_then(Value::as_str).unwrap_or("");
    let id = frame.get("id").and_then(Value::as_str).unwrap_or("");

    if msg_type == "next"
        && let Some(tx) = pending_mutations.lock().await.remove(id)
    {
        let payload = frame.get("payload").cloned().unwrap_or(Value::Null);
        if let Some(errs) = payload.get("errors").and_then(Value::as_array)
            && !errs.is_empty()
        {
            let _ = tx.send(Err(BbbError::GraphQl(errs[0].to_string())));
        } else {
            let _ = tx.send(Ok(payload));
        }
        return;
    }

    if msg_type == "error" {
        let err_preview = frame
            .get("payload")
            .map(ToString::to_string)
            .unwrap_or_else(|| "error".into());
        warn!(sub_id = id, error = %err_preview, "BBB GraphQL error frame");
        if let Some(tx) = pending_mutations.lock().await.remove(id) {
            let _ = tx.send(Err(BbbError::GraphQl(frame.to_string())));
            return;
        }
        // If BBB 4.0 `livekitRooms` field was rejected by a BBB 3.0 server, automatically
        // fall back to BBB 3.0's `user_current { livekit { livekitToken } }` query once.
        let send_v3_fallback = {
            let mut s = shared.write().await;
            if s.livekit_v4_sub_id.as_deref() == Some(id) && !s.livekit_v3_fallback_sent {
                s.livekit_v3_fallback_sent = true;
                true
            } else {
                false
            }
        };
        if send_v3_fallback {
            debug!(
                "BBB 4.0 livekitRooms unavailable; trying BBB 3.0 livekit.livekitToken fallback"
            );
            let fallback_msg = json!({
                "id": Uuid::new_v4().to_string(),
                "type": "subscribe",
                "payload": {
                    "operationName": "userCurrentSubscription",
                    "query": "subscription userCurrentSubscription { user_current { livekit { livekitToken } } }",
                    "variables": {},
                    "extensions": {}
                }
            });
            out_frames.push(fallback_msg.to_string());
        }
        return;
    }

    if msg_type != "next" {
        return;
    }

    let Some(data) = frame.pointer("/payload/data") else {
        return;
    };

    // 1. `user_current` -> LiveKit tokens (BBB 4.0 `livekitRooms` / BBB 3.0 `livekit`) +
    //    Lobby / Connected / Denied + Moderator status + auto `userJoinMeeting`
    if let Some(arr) = data.get("user_current").and_then(Value::as_array)
        && let Some(u) = arr.first()
    {
        // 1a. Extract LiveKit credentials if present in this frame
        let mut livekit_updated = false;
        if let Some(rooms) = u.get("livekitRooms").and_then(Value::as_array) {
            let primary = rooms
                .iter()
                .find(|r| r.get("purpose").and_then(Value::as_str) == Some("primary"))
                .or_else(|| rooms.first());
            if let Some(room) = primary
                && let Some(tok) = room
                    .get("token")
                    .and_then(Value::as_str)
                    .filter(|s| !s.is_empty())
            {
                let room_name = room
                    .get("roomName")
                    .and_then(Value::as_str)
                    .map(str::to_string);
                let mut s = shared.write().await;
                s.server_version.mark_v4_from_livekit_rooms();
                if let Some(jwt_bridges) = BbbMediaBridges::from_livekit_jwt(tok)
                    && !s.media_bridges.uses_livekit()
                    && !s.media_bridges.uses_sfu()
                {
                    s.media_bridges = jwt_bridges;
                }
                if s.livekit_token.as_deref() != Some(tok) {
                    s.livekit_token = Some(tok.to_string());
                    s.livekit_room_name = room_name;
                    livekit_updated = true;
                }
            }
        } else if let Some(tok) = u
            .pointer("/livekit/livekitToken")
            .and_then(Value::as_str)
            .filter(|s| !s.is_empty())
        {
            let mut s = shared.write().await;
            if let Some(jwt_bridges) = BbbMediaBridges::from_livekit_jwt(tok)
                && !s.media_bridges.uses_livekit()
                && !s.media_bridges.uses_sfu()
            {
                s.media_bridges = jwt_bridges;
            }
            if s.livekit_token.as_deref() != Some(tok) {
                s.livekit_token = Some(tok.to_string());
                livekit_updated = true;
            }
        }
        if livekit_updated {
            let (version, bridges, livekit_url) = {
                let s = shared.read().await;
                (
                    s.server_version.clone(),
                    s.media_bridges.clone(),
                    s.ws_livekit_url.clone(),
                )
            };
            info!(
                version = %version.label(),
                bridges = %bridges.summary(),
                livekit_url = ?livekit_url,
                "Received BigBlueButton LiveKit room token"
            );
            let _ = events_tx.send(BbbEvent::ServerInfo {
                version,
                bridges,
                livekit_url,
                livekit_ready: true,
            });
        }

        // 1b. Only drive meeting join/lobby state machine when core user fields are present
        let has_core_user_fields = u.get("userId").is_some()
            || u.get("guestStatus").is_some()
            || u.get("joined").is_some();
        if has_core_user_fields {
            let uid = u.get("userId").and_then(Value::as_str).map(str::to_string);
            let auth_tok = u
                .get("authToken")
                .and_then(Value::as_str)
                .map(str::to_string);
            let joined = u.get("joined").and_then(Value::as_bool).unwrap_or(true);
            let currently_in_meeting = u
                .get("currentlyInMeeting")
                .and_then(Value::as_bool)
                .unwrap_or(joined);
            let role = u.get("role").and_then(Value::as_str).unwrap_or("VIEWER");
            let guest_status = u
                .get("guestStatus")
                .and_then(Value::as_str)
                .unwrap_or("ALLOW");
            let logged_out = u.get("loggedOut").and_then(Value::as_bool).unwrap_or(false);

            if let Some(ref atok) = auth_tok
                && !joined
                && !guest_status.eq_ignore_ascii_case("WAIT")
                && !guest_status.eq_ignore_ascii_case("DENY")
            {
                let should_send_join = {
                    let mut s = shared.write().await;
                    if !s.join_sent {
                        s.join_sent = true;
                        true
                    } else {
                        false
                    }
                };
                if should_send_join {
                    info!("Sending BBB userJoinMeeting mutation with authToken");
                    let join_mut = json!({
                        "id": Uuid::new_v4().to_string(),
                        "type": "subscribe",
                        "payload": {
                            "operationName": "UserJoin",
                            "query": "mutation UserJoin($authToken: String!, $clientType: String!, $clientIsMobile: Boolean!) { userJoinMeeting(authToken: $authToken, clientType: $clientType, clientIsMobile: $clientIsMobile) }",
                            "variables": {
                                "authToken": atok,
                                "clientType": "HTML5",
                                "clientIsMobile": false
                            },
                            "extensions": {}
                        }
                    });
                    out_frames.push(join_mut.to_string());
                }
            }

            let new_state = if logged_out {
                BbbState::Left
            } else if guest_status.eq_ignore_ascii_case("WAIT") {
                BbbState::InLobby
            } else if guest_status.eq_ignore_ascii_case("DENY") {
                BbbState::Denied {
                    reason: "Denied by moderator in BigBlueButton waiting room".into(),
                }
            } else if joined || currently_in_meeting {
                BbbState::Connected
            } else {
                BbbState::Connecting
            };

            let (
                changed,
                should_subscribe_in_meeting,
                generation,
                role_update,
                client_session_uuid,
            ) = {
                let mut s = shared.write().await;
                s.self_user_id = uid;
                if let Some(name) = u.get("name").and_then(Value::as_str)
                    && !name.trim().is_empty()
                {
                    s.self_display_name = Some(name.to_string());
                }
                s.is_moderator = role.eq_ignore_ascii_case("MODERATOR")
                    || u.get("isModerator")
                        .and_then(Value::as_bool)
                        .unwrap_or(false);
                s.is_presenter = u.get("presenter").and_then(Value::as_bool).unwrap_or(false);
                let role_tuple = (s.is_moderator, s.is_presenter);
                let role_update = if s.last_self_role != Some(role_tuple) {
                    s.last_self_role = Some(role_tuple);
                    Some(role_tuple)
                } else {
                    None
                };
                let sub_now = new_state == BbbState::Connected && !s.in_meeting_subscribed;
                if sub_now {
                    s.in_meeting_subscribed = true;
                }
                let ch = if s.state.as_ref() != Some(&new_state) {
                    s.state = Some(new_state.clone());
                    true
                } else {
                    false
                };
                (
                    ch,
                    sub_now,
                    s.server_version.generation,
                    role_update,
                    s.client_session_uuid.clone(),
                )
            };
            if let Some((is_moderator, is_presenter)) = role_update {
                let _ = events_tx.send(BbbEvent::SelfRoleUpdated {
                    is_moderator,
                    is_presenter,
                });
            }
            if should_subscribe_in_meeting {
                // Emit official BBB 3.0/4.0 HTML5 post-join speech options + initial chat last-seen.
                out_frames.push(
                    json!({
                        "id": Uuid::new_v4().to_string(),
                        "type": "subscribe",
                        "payload": {
                            "operationName": "UserSetSpeechOptions",
                            "query": "mutation UserSetSpeechOptions($partialUtterances: Boolean!, $minUtteranceLength: Float!) { userSetSpeechOptions(partialUtterances: $partialUtterances, minUtteranceLength: $minUtteranceLength) }",
                            "variables": {
                                "partialUtterances": true,
                                "minUtteranceLength": 1
                            },
                            "extensions": {}
                        }
                    })
                    .to_string(),
                );
                out_frames.push(
                    json!({
                        "id": Uuid::new_v4().to_string(),
                        "type": "subscribe",
                        "payload": {
                            "operationName": "UpdateChatLastSeen",
                            "query": "mutation UpdateChatLastSeen($chatId: String, $lastSeenAt: String) { chatSetLastSeen(chatId: $chatId, lastSeenAt: $lastSeenAt) }",
                            "variables": {
                                "chatId": "MAIN-PUBLIC-GROUP-CHAT",
                                "lastSeenAt": Utc::now().to_rfc3339_opts(chrono::SecondsFormat::Millis, true),
                            },
                            "extensions": {}
                        }
                    })
                    .to_string(),
                );
                for (op_name, query, vars) in [
                    (
                        "ConnStatusWithTraceLog",
                        "subscription ConnStatusWithTraceLog($clientSessionUUID: String!) { user_connectionStatus(where: { clientSessionUUID: { _eq: $clientSessionUUID } }) { meetingId userId sessionToken connectionAliveAt traceLog networkRttInMs applicationRttInMs } }",
                        json!({ "clientSessionUUID": client_session_uuid }),
                    ),
                    (
                        "UserListSubscription",
                        "subscription UserListSubscription { user(limit: 100, order_by: [{nameSortable: asc}]) { userId name role presenter raiseHand reactionEmoji voice { joined listenOnly deafened muted } cameras { streamId } } }",
                        json!({}),
                    ),
                    (
                        "chatMessages",
                        "subscription chatMessages($limit: Int!, $offset: Int!) { chat_message_public(limit: $limit, offset: $offset, order_by: [{createdAt: asc}]) { messageId message messageType messageMetadata senderId senderName createdAt user { userId name } } }",
                        json!({ "limit": 50, "offset": 0 }),
                    ),
                    (
                        "PrivateChatsSubscription",
                        "subscription PrivateChatsSubscription { chat(where: { public: { _eq: false } }) { chatId participant { userId name } } }",
                        json!({}),
                    ),
                    (
                        "PrivateChatMessagesSubscription",
                        "subscription PrivateChatMessagesSubscription { chat_message_private(limit: 100, order_by: [{createdAt: asc}]) { messageId chatId message senderId senderName createdAt user { userId name } } }",
                        json!({}),
                    ),
                    (
                        "IsTyping",
                        "subscription IsTyping { user_typing_public(order_by: {startedTypingAt: asc}, limit: 4) { chatId userId user { name } } }",
                        json!({}),
                    ),
                    (
                        "CurrentPresentationPagesSubscription",
                        "subscription CurrentPresentationPagesSubscription { pres_page_curr { pageId presentationId presentationName num totalPages svgUrl: urlsJson(path: \"$.svg\") width height } }",
                        json!({}),
                    ),
                    (
                        "CurrentPageAnnotationsQuery",
                        "subscription CurrentPageAnnotationsQuery { pres_annotation_curr { annotationId annotationInfo } }",
                        json!({}),
                    ),
                    (
                        "CurrentPageAnnotationsStream",
                        "subscription CurrentPageAnnotationsStream($updatedAt: timestamptz!) { pres_annotation_history_curr_stream(batch_size: 1000, cursor: {initial_value: {updatedAt: $updatedAt}, ordering: ASC}) { annotationId annotationInfo pageId } }",
                        json!({ "updatedAt": "1970-01-01T00:00:00Z" }),
                    ),
                    (
                        "getBreakouts",
                        "subscription getBreakouts { breakoutRoom(order_by: {sequence: asc}) { breakoutRoomMeetingId shortName sequence joinURL isUserCurrentlyInRoom participants(order_by: {userId: asc}) { userId user { name } } } }",
                        json!({}),
                    ),
                    (
                        "MeetingSubscription",
                        "subscription MeetingSubscription { meeting { meetingId voiceSettings { voiceConf } audioBridge cameraBridge screenShareBridge breakoutRoomsCommonProperties { durationInSeconds freeJoin startedAt } } }",
                        json!({}),
                    ),
                    (
                        "Screenshare",
                        "subscription Screenshare { screenshare { contentType hasAudio screenshareConf screenshareId startedAt stoppedAt stream vidHeight vidWidth voiceConf } }",
                        json!({}),
                    ),
                    (
                        "MeetingClientSettings",
                        "query MeetingClientSettings { meeting_clientSettings { clientSettingsJson } }",
                        json!({}),
                    ),
                    (
                        "PollSubscription",
                        "subscription PollSubscription { poll(order_by: {createdAt: desc}, limit: 1) { pollId questionText multipleResponses ended published options(order_by: {optionId: asc}) { optionId optionDesc } responses(order_by: {optionId: asc}) { optionDesc optionResponsesCount } } }",
                        json!({}),
                    ),
                    (
                        "UserCameraSubscription",
                        "subscription UserCameraSubscription { user_camera { streamId userId user { name } } }",
                        json!({}),
                    ),
                ] {
                    let msg = json!({
                        "id": Uuid::new_v4().to_string(),
                        "type": "subscribe",
                        "payload": {
                            "operationName": op_name,
                            "query": query,
                            "variables": vars,
                            "extensions": {}
                        }
                    });
                    out_frames.push(msg.to_string());
                }

                // Subscribe to version-appropriate LiveKit token field (with V4->V3 auto-fallback on error)
                let lk_sub_id = Uuid::new_v4().to_string();
                let lk_query = if generation == BbbGeneration::V3 {
                    "subscription userCurrentSubscription { user_current { livekit { livekitToken } } }"
                } else {
                    shared.write().await.livekit_v4_sub_id = Some(lk_sub_id.clone());
                    "subscription userCurrentSubscription { user_current { livekitRooms(order_by: {roomName: asc}) { roomName purpose token } } }"
                };
                let lk_msg = json!({
                    "id": lk_sub_id,
                    "type": "subscribe",
                    "payload": {
                        "operationName": "userCurrentSubscription",
                        "query": lk_query,
                        "variables": {},
                        "extensions": {}
                    }
                });
                out_frames.push(lk_msg.to_string());
            }
            if changed {
                let _ = events_tx.send(BbbEvent::StateChanged(new_state));
            }
        }
    }

    // 1b. `user_connectionStatus` -> compute real Akka->PG->Hasura `applicationRttInMs` from `traceLog`
    if let Some(statuses) = data.get("user_connectionStatus").and_then(Value::as_array) {
        for st in statuses {
            if let Some(trace) = st.get("traceLog").and_then(Value::as_str)
                && let Some(app_rtt) = parse_tracelog_app_rtt_ms(trace, Utc::now())
            {
                shared.write().await.last_app_rtt_ms = Some(app_rtt);
            }
        }
    }

    // 2. `user` -> Participant roster diff
    if let Some(users) = data.get("user").and_then(Value::as_array) {
        let mut new_map = HashMap::new();
        let mut self_voice_joined_opt: Option<bool> = None;
        let current_self_uid = shared.read().await.self_user_id.clone();
        for u in users {
            let Some(uid) = u.get("userId").and_then(Value::as_str) else {
                continue;
            };
            if current_self_uid.as_deref() == Some(uid) {
                self_voice_joined_opt = Some(
                    u.pointer("/voice/joined")
                        .and_then(Value::as_bool)
                        .unwrap_or(false),
                );
            }
            let name = u.get("name").and_then(Value::as_str).unwrap_or("Guest");
            let role_str = u.get("role").and_then(Value::as_str).unwrap_or("VIEWER");
            let presenter = u.get("presenter").and_then(Value::as_bool).unwrap_or(false);
            let role = if role_str.eq_ignore_ascii_case("MODERATOR") {
                BbbRole::Moderator
            } else if presenter {
                BbbRole::Presenter
            } else {
                BbbRole::Viewer
            };
            let audio_muted = u
                .pointer("/voice/muted")
                .and_then(Value::as_bool)
                .unwrap_or_else(|| {
                    !u.pointer("/voice/joined")
                        .and_then(Value::as_bool)
                        .unwrap_or(false)
                        || u.pointer("/voice/listenOnly")
                            .and_then(Value::as_bool)
                            .unwrap_or(false)
                });
            let video_active = u
                .get("cameras")
                .and_then(Value::as_array)
                .is_some_and(|c| !c.is_empty());
            let hand_raised = u.get("raiseHand").and_then(Value::as_bool).unwrap_or(false);
            let reaction_emoji = u
                .get("reactionEmoji")
                .and_then(Value::as_str)
                .map(str::trim)
                .filter(|s| !s.is_empty() && !s.eq_ignore_ascii_case("none"))
                .map(str::to_string);
            new_map.insert(
                uid.to_string(),
                BbbParticipant {
                    id: uid.to_string(),
                    display_name: name.to_string(),
                    role,
                    audio_muted,
                    video_active,
                    hand_raised,
                    reaction_emoji,
                },
            );
        }

        let mut events_to_send = Vec::new();
        {
            let mut s = shared.write().await;
            if let Some(joined) = self_voice_joined_opt {
                s.self_voice_joined = joined;
                if joined {
                    s.voice_joined_notify.notify_waiters();
                }
            }
            let self_uid = s.self_user_id.clone();
            for old_id in s.participants.keys() {
                if !new_map.contains_key(old_id) {
                    events_to_send.push(BbbEvent::ParticipantLeft { id: old_id.clone() });
                }
            }
            for (uid, p) in &new_map {
                if self_uid.as_deref() == Some(uid.as_str()) {
                    if let Some(prev_muted) = s.last_self_muted
                        && !prev_muted
                        && p.audio_muted
                    {
                        events_to_send.push(BbbEvent::SelfForceMuted(true));
                    }
                    s.last_self_muted = Some(p.audio_muted);
                }
                match s.participants.get(uid) {
                    None => {
                        events_to_send.push(BbbEvent::ParticipantJoined(p.clone()));
                        if let Some(ref emoji) = p.reaction_emoji {
                            events_to_send.push(BbbEvent::ReactionReceived {
                                participant_id: p.id.clone(),
                                participant_name: p.display_name.clone(),
                                emoji: emoji.clone(),
                            });
                        }
                    }
                    Some(prev) if prev != p => {
                        if p.reaction_emoji.is_some()
                            && p.reaction_emoji != prev.reaction_emoji
                            && let Some(ref emoji) = p.reaction_emoji
                        {
                            events_to_send.push(BbbEvent::ReactionReceived {
                                participant_id: p.id.clone(),
                                participant_name: p.display_name.clone(),
                                emoji: emoji.clone(),
                            });
                        }
                        events_to_send.push(BbbEvent::ParticipantUpdated(p.clone()));
                    }
                    _ => {}
                }
            }
            s.participants = new_map;
        }
        for ev in events_to_send {
            let _ = events_tx.send(ev);
        }
    }

    // 3. `chat_message_public`
    if let Some(msgs) = data.get("chat_message_public").and_then(Value::as_array) {
        let mut to_emit = Vec::new();
        {
            let mut s = shared.write().await;
            let self_uid = s.self_user_id.clone();
            for m in msgs {
                let Some(mid) = m.get("messageId").and_then(Value::as_str) else {
                    continue;
                };
                if !s.seen_chat_ids.insert(mid.to_string()) {
                    continue;
                }
                s.seen_chat_order.push_back(mid.to_string());
                while s.seen_chat_order.len() > MAX_SEEN_CHAT_IDS {
                    if let Some(old) = s.seen_chat_order.pop_front() {
                        s.seen_chat_ids.remove(&old);
                    }
                }
                let sender_id = m
                    .get("senderId")
                    .or_else(|| m.pointer("/user/userId"))
                    .and_then(Value::as_str)
                    .unwrap_or("")
                    .to_string();
                let msg_type = m
                    .get("messageType")
                    .and_then(Value::as_str)
                    .unwrap_or("default");
                let mut text = m
                    .get("message")
                    .and_then(Value::as_str)
                    .unwrap_or("")
                    .to_string();
                let mut sender_name = m
                    .get("senderName")
                    .or_else(|| m.pointer("/user/name"))
                    .and_then(Value::as_str)
                    .unwrap_or("Participant")
                    .to_string();
                if text.trim().is_empty() && msg_type == "poll" {
                    let meta_val = m.get("messageMetadata").and_then(|v| {
                        v.as_str()
                            .and_then(|s| serde_json::from_str::<Value>(s).ok())
                            .or_else(|| v.is_object().then(|| v.clone()))
                    });
                    if let Some(meta) = meta_val {
                        let q = meta
                            .get("questionText")
                            .and_then(Value::as_str)
                            .unwrap_or("Poll");
                        let parts: Vec<String> = meta
                            .get("answers")
                            .and_then(Value::as_array)
                            .map(|arr| {
                                arr.iter()
                                    .filter_map(|a| {
                                        let key = a.get("key").and_then(Value::as_str)?;
                                        let votes =
                                            a.get("numVotes").and_then(Value::as_u64).unwrap_or(0);
                                        Some(format!("{key}: {votes}"))
                                    })
                                    .collect()
                            })
                            .unwrap_or_default();
                        if !parts.is_empty() {
                            text = format!("Poll results ({q}): {}", parts.join(", "));
                            if sender_name.trim().is_empty() || sender_name == "Participant" {
                                sender_name = "Poll".to_string();
                            }
                        }
                    }
                }
                if text.trim().is_empty() {
                    continue;
                }
                let ts = m
                    .get("createdAt")
                    .and_then(Value::as_str)
                    .and_then(|t| DateTime::parse_from_rfc3339(t).ok())
                    .map(|dt| dt.with_timezone(&Utc))
                    .unwrap_or_else(Utc::now);
                let is_self = self_uid.as_deref() == Some(sender_id.as_str());
                to_emit.push(BbbChatMessage {
                    id: mid.to_string(),
                    sender_id,
                    sender_name,
                    text,
                    timestamp: ts,
                    is_self,
                    recipient_id: None,
                    recipient_name: None,
                });
            }
        }
        let mut latest_seen_ts: Option<String> = None;
        for chat in to_emit {
            // Match JavaScript `Date.prototype.toISOString()` (`...Z` with millisecond precision).
            latest_seen_ts = Some(
                chat.timestamp
                    .to_rfc3339_opts(chrono::SecondsFormat::Millis, true),
            );
            let _ = events_tx.send(BbbEvent::ChatReceived(chat));
        }
        if let Some(last_seen_at) = latest_seen_ts {
            shared.write().await.pending_chat_last_seen =
                Some(("MAIN-PUBLIC-GROUP-CHAT".to_string(), last_seen_at));
        }
    }

    // 3b. `chat` -> Private 1:1 chat ID index (`chatId` <-> peer `(userId, name)`)
    if let Some(chats) = data.get("chat").and_then(Value::as_array) {
        let mut s = shared.write().await;
        for c in chats {
            let Some(cid) = c.get("chatId").and_then(Value::as_str) else {
                continue;
            };
            if let Some(uid) = c.pointer("/participant/userId").and_then(Value::as_str) {
                let name = c
                    .pointer("/participant/name")
                    .and_then(Value::as_str)
                    .unwrap_or("Participant")
                    .to_string();
                s.private_chats_by_user
                    .insert(uid.to_string(), cid.to_string());
                s.private_chat_peers
                    .insert(cid.to_string(), (uid.to_string(), name));
            }
        }
    }

    // 3c. `chat_message_private` -> Direct 1:1 chat messages
    if let Some(msgs) = data.get("chat_message_private").and_then(Value::as_array) {
        let mut to_emit = Vec::new();
        {
            let mut s = shared.write().await;
            let self_uid = s.self_user_id.clone();
            let self_name = s.self_display_name.clone();
            for m in msgs {
                let Some(mid) = m.get("messageId").and_then(Value::as_str) else {
                    continue;
                };
                if !s.seen_chat_ids.insert(mid.to_string()) {
                    continue;
                }
                s.seen_chat_order.push_back(mid.to_string());
                while s.seen_chat_order.len() > MAX_SEEN_CHAT_IDS {
                    if let Some(old) = s.seen_chat_order.pop_front() {
                        s.seen_chat_ids.remove(&old);
                    }
                }
                let text = m
                    .get("message")
                    .and_then(Value::as_str)
                    .unwrap_or("")
                    .to_string();
                if text.trim().is_empty() {
                    continue;
                }
                let chat_id = m.get("chatId").and_then(Value::as_str).unwrap_or("");
                let sender_id = m
                    .get("senderId")
                    .or_else(|| m.pointer("/user/userId"))
                    .and_then(Value::as_str)
                    .unwrap_or("")
                    .to_string();
                let sender_name = m
                    .get("senderName")
                    .or_else(|| m.pointer("/user/name"))
                    .and_then(Value::as_str)
                    .unwrap_or("Participant")
                    .to_string();
                let is_self = self_uid.as_deref() == Some(sender_id.as_str());
                let (recipient_id, recipient_name) = if is_self {
                    s.private_chat_peers
                        .get(chat_id)
                        .cloned()
                        .map(|(uid, nm)| (Some(uid), Some(nm)))
                        .unwrap_or((Some(chat_id.to_string()), Some("Direct".to_string())))
                } else {
                    (
                        self_uid.clone().or_else(|| Some("self".to_string())),
                        self_name.clone().or_else(|| Some("You".to_string())),
                    )
                };
                let ts = m
                    .get("createdAt")
                    .and_then(Value::as_str)
                    .and_then(|t| DateTime::parse_from_rfc3339(t).ok())
                    .map(|dt| dt.with_timezone(&Utc))
                    .unwrap_or_else(Utc::now);
                to_emit.push(BbbChatMessage {
                    id: mid.to_string(),
                    sender_id,
                    sender_name,
                    text,
                    timestamp: ts,
                    is_self,
                    recipient_id,
                    recipient_name,
                });
            }
        }
        let mut latest_seen_ts: Option<String> = None;
        for chat in to_emit {
            // Match JavaScript `Date.prototype.toISOString()` (`...Z` with millisecond precision).
            latest_seen_ts = Some(
                chat.timestamp
                    .to_rfc3339_opts(chrono::SecondsFormat::Millis, true),
            );
            let _ = events_tx.send(BbbEvent::ChatReceived(chat));
        }
        if let Some(last_seen_at) = latest_seen_ts {
            shared.write().await.pending_chat_last_seen =
                Some(("MAIN-PUBLIC-GROUP-CHAT".to_string(), last_seen_at));
        }
    }

    // 4. `user_typing_public` (official BBB `IsTyping` pushes active typers list without `isTyping` bool)
    if let Some(typers) = data.get("user_typing_public").and_then(Value::as_array) {
        let mut events_to_send = Vec::new();
        {
            let mut s = shared.write().await;
            let self_uid = s.self_user_id.clone();
            let mut current_typers: HashMap<String, String> = HashMap::new();
            for t in typers {
                let uid = t
                    .get("userId")
                    .and_then(Value::as_str)
                    .unwrap_or("")
                    .to_string();
                let name = t
                    .pointer("/user/name")
                    .and_then(Value::as_str)
                    .unwrap_or("Someone")
                    .to_string();
                if let Some(explicit) = t.get("isTyping").and_then(Value::as_bool) {
                    events_to_send.push(BbbEvent::TypingStatus {
                        participant_name: name,
                        is_typing: explicit,
                    });
                    continue;
                }
                if !uid.is_empty() && self_uid.as_deref() == Some(uid.as_str()) {
                    continue;
                }
                let key = if uid.is_empty() { name.clone() } else { uid };
                current_typers.insert(key, name);
            }
            for (k, prev_name) in &s.active_typers {
                if !current_typers.contains_key(k) {
                    events_to_send.push(BbbEvent::TypingStatus {
                        participant_name: prev_name.clone(),
                        is_typing: false,
                    });
                }
            }
            for (k, name) in &current_typers {
                if !s.active_typers.contains_key(k) {
                    events_to_send.push(BbbEvent::TypingStatus {
                        participant_name: name.clone(),
                        is_typing: true,
                    });
                }
            }
            s.active_typers = current_typers;
        }
        for ev in events_to_send {
            let _ = events_tx.send(ev);
        }
    }

    // 5. `pres_page_curr` (Read-only Presentation Slide)
    if let Some(pages) = data.get("pres_page_curr").and_then(Value::as_array) {
        if let Some(p) = pages.first() {
            let pres_id = p
                .get("presentationId")
                .and_then(Value::as_str)
                .unwrap_or("pres-1")
                .to_string();
            let page_id = p
                .get("pageId")
                .and_then(Value::as_str)
                .unwrap_or("")
                .to_string();
            let pres_name = p
                .get("presentationName")
                .and_then(Value::as_str)
                .unwrap_or("Presentation")
                .to_string();
            let page_num = p.get("num").and_then(Value::as_u64).unwrap_or(1) as u32;
            let total_pages = p.get("totalPages").and_then(Value::as_u64).unwrap_or(1) as u32;
            let width = p.get("width").and_then(Value::as_f64).unwrap_or(1280.0);
            let height = p.get("height").and_then(Value::as_f64).unwrap_or(720.0);
            let raw_url = p
                .get("svgUrl")
                .and_then(Value::as_str)
                .filter(|s| !s.is_empty())
                .map(|u| normalize_bbb_resource_url(u, origin));
            let session_tok = shared.read().await.session_token.clone();
            let (slide, need_fetch) = {
                let mut s = shared.write().await;
                let same_slide = s
                    .current_slide
                    .as_ref()
                    .is_some_and(|sl| sl.presentation_id == pres_id && sl.page_num == page_num);
                let (prev_ann, prev_bytes) = if same_slide {
                    let cur = s.current_slide.as_ref().unwrap();
                    let keep_bytes = if cur.image_url == raw_url {
                        cur.image_bytes.clone()
                    } else {
                        if let Some(ref old_b) = cur.image_bytes {
                            old_b.clear();
                        }
                        None
                    };
                    (cur.annotations.clone(), keep_bytes)
                } else {
                    if let Some(old_sl) = s.current_slide.take()
                        && let Some(old_b) = old_sl.image_bytes
                    {
                        // Immediately release superseded slide bytes across all broadcast rings.
                        old_b.clear();
                    }
                    (Vec::new(), None)
                };
                let need_fetch = raw_url.is_some() && prev_bytes.is_none();
                let sl = BbbPresentationSlide {
                    presentation_id: pres_id.clone(),
                    page_id,
                    presentation_name: pres_name,
                    page_num,
                    total_pages,
                    image_url: raw_url.clone(),
                    image_bytes: prev_bytes,
                    width,
                    height,
                    annotations: prev_ann,
                };
                s.current_slide = Some(sl.clone());
                (sl, need_fetch)
            };
            let _ = events_tx.send(BbbEvent::PresentationUpdated(slide));

            // Fetch slide SVG asynchronously so slow HTTP responses never stall GraphQL ping/pong.
            // Cancel any superseded in-flight slide download so rapid slide flipping never piles up HTTP buffers.
            if need_fetch && let Some(url) = raw_url {
                let is_same_origin = url::Url::parse(origin)
                    .ok()
                    .zip(url::Url::parse(&url).ok())
                    .is_some_and(|(base, target)| target.origin() == base.origin());
                let log_url = url.split(['?', '#']).next().unwrap_or(&url).to_string();
                if !is_same_origin {
                    warn!(url = %log_url, "Refusing cross-origin BBB slide fetch (SSRF protection)");
                } else {
                    let fetch_url = if let Some(ref tok) = session_tok
                        && !url.contains("sessionToken=")
                    {
                        if url.contains('?') {
                            format!("{url}&sessionToken={tok}")
                        } else {
                            format!("{url}?sessionToken={tok}")
                        }
                    } else {
                        url.clone()
                    };
                    let http_bg = http.clone();
                    let shared_bg = Arc::clone(shared);
                    let events_bg = events_tx.clone();
                    let pres_id_bg = pres_id;
                    let svg_referer = format!("{}/html5client/", origin.trim_end_matches('/'));
                    let fetch_handle = tokio::spawn(async move {
                        let fetched = match http_bg
                            .get(&fetch_url)
                            .header("Referer", &svg_referer)
                            .header("Sec-Fetch-Site", "same-origin")
                            .header("Sec-Fetch-Mode", "cors")
                            .header("Sec-Fetch-Dest", "image")
                            .send()
                            .await
                        {
                            Ok(mut resp) if resp.status().is_success() => {
                                const MAX_SLIDE_BYTES: usize = 16 * 1024 * 1024;
                                let mut buf = Vec::with_capacity(32 * 1024);
                                let mut ok = true;
                                while let Ok(Some(chunk)) = resp.chunk().await {
                                    if buf.len() + chunk.len() > MAX_SLIDE_BYTES {
                                        warn!(url = %log_url, "BBB slide image exceeded 16 MiB cap; dropping");
                                        ok = false;
                                        break;
                                    }
                                    buf.extend_from_slice(&chunk);
                                }
                                ok.then_some(buf)
                            }
                            Ok(resp) => {
                                warn!(status = %resp.status(), url = %log_url, "Failed to fetch BBB slide image");
                                None
                            }
                            Err(e) => {
                                warn!(error = %e.without_url(), url = %log_url, "Error fetching BBB slide image");
                                None
                            }
                        };
                        if let Some(bytes) = fetched {
                            let updated = {
                                let mut s = shared_bg.write().await;
                                if let Some(sl) = s.current_slide.as_mut()
                                    && sl.presentation_id == pres_id_bg
                                    && sl.page_num == page_num
                                {
                                    if let Some(ref old_b) = sl.image_bytes {
                                        old_b.clear();
                                    }
                                    sl.image_bytes = Some(SlideImageBytes::new(bytes));
                                    Some(sl.clone())
                                } else {
                                    None
                                }
                            };
                            if let Some(sl) = updated {
                                let _ = events_bg.send(BbbEvent::PresentationUpdated(sl));
                            }
                        }
                    });
                    let mut s = shared.write().await;
                    if let Some(prev) = s.slide_fetch_task.replace(fetch_handle) {
                        prev.abort();
                    }
                }
            }
        } else {
            let mut s = shared.write().await;
            if let Some(prev) = s.slide_fetch_task.take() {
                prev.abort();
            }
            if let Some(old_sl) = s.current_slide.take()
                && let Some(old_b) = old_sl.image_bytes
            {
                old_b.clear();
            }
            drop(s);
            let _ = events_tx.send(BbbEvent::PresentationCleared);
        }
    }

    // 6. `pres_annotation_curr` (snapshot) & `pres_annotation_history_curr_stream` (live BBB 3.0/4.0 delta stream)
    if let Some(anns) = data.get("pres_annotation_curr").and_then(Value::as_array) {
        let updated_slide = {
            let mut s = shared.write().await;
            if let Some(sl) = s.current_slide.as_mut() {
                let sw = sl.width;
                let sh = sl.height;
                let mut shapes = Vec::with_capacity(anns.len().min(MAX_WHITEBOARD_SHAPES));
                for a in anns.iter().take(MAX_WHITEBOARD_SHAPES) {
                    let aid = a.get("annotationId").and_then(Value::as_str).unwrap_or("");
                    if let Some(raw_info) = a.get("annotationInfo") {
                        let parsed_str;
                        let info = if let Some(s) = raw_info.as_str() {
                            match serde_json::from_str::<Value>(s) {
                                Ok(v) => {
                                    parsed_str = v;
                                    &parsed_str
                                }
                                Err(_) => raw_info,
                            }
                        } else {
                            raw_info
                        };
                        if let Some(shape) = parse_tldraw_annotation(aid, info, sw, sh) {
                            shapes.push(shape);
                        }
                    }
                }
                sl.annotations = shapes;
                Some(sl.clone())
            } else {
                None
            }
        };
        if let Some(sl) = updated_slide {
            let _ = events_tx.send(BbbEvent::PresentationUpdated(sl));
        }
    }
    if let Some(deltas) = data
        .get("pres_annotation_history_curr_stream")
        .and_then(Value::as_array)
        && !deltas.is_empty()
    {
        let updated_slide = {
            let mut s = shared.write().await;
            if let Some(sl) = s.current_slide.as_mut() {
                let sw = sl.width;
                let sh = sl.height;
                let mut changed = false;
                for a in deltas {
                    if let Some(delta_page) = a.get("pageId").and_then(Value::as_str)
                        && !sl.page_id.is_empty()
                        && delta_page != sl.page_id
                    {
                        continue;
                    }
                    let aid = a.get("annotationId").and_then(Value::as_str).unwrap_or("");
                    if aid.is_empty() {
                        continue;
                    }
                    let raw_info = a.get("annotationInfo");
                    if raw_info.is_none() || raw_info.is_some_and(Value::is_null) {
                        let before = sl.annotations.len();
                        sl.annotations.retain(|sh_item| sh_item.id != aid);
                        if sl.annotations.len() != before {
                            changed = true;
                        }
                    } else if let Some(raw) = raw_info {
                        let parsed_str;
                        let info = if let Some(st) = raw.as_str() {
                            match serde_json::from_str::<Value>(st) {
                                Ok(v) => {
                                    parsed_str = v;
                                    &parsed_str
                                }
                                Err(_) => raw,
                            }
                        } else {
                            raw
                        };
                        if let Some(shape) = parse_tldraw_annotation(aid, info, sw, sh) {
                            if let Some(existing) =
                                sl.annotations.iter_mut().find(|x| x.id == shape.id)
                            {
                                *existing = shape;
                            } else if sl.annotations.len() < MAX_WHITEBOARD_SHAPES {
                                sl.annotations.push(shape);
                            }
                            changed = true;
                        }
                    }
                }
                changed.then(|| sl.clone())
            } else {
                None
            }
        };
        if let Some(sl) = updated_slide {
            let _ = events_tx.send(BbbEvent::PresentationUpdated(sl));
        }
    }

    // 7. `breakoutRoom` (enriched with `meeting.breakoutRoomsCommonProperties`)
    if let Some(rooms_val) = data.get("breakoutRoom").and_then(Value::as_array) {
        let (common_dur, common_started, common_free) = {
            let mut s = shared.write().await;
            if rooms_val.is_empty() {
                s.breakout_started_at = None;
                s.breakout_duration_secs = None;
            }
            (
                s.breakout_duration_secs,
                s.breakout_started_at,
                s.breakout_free_join,
            )
        };
        let computed_rem = compute_breakout_remaining_secs(common_dur, common_started);
        let mut rooms = Vec::new();
        for r in rooms_val {
            let Some(rid) = r
                .get("breakoutRoomMeetingId")
                .or_else(|| r.get("breakoutRoomId"))
                .and_then(Value::as_str)
            else {
                continue;
            };
            let name = r
                .get("shortName")
                .and_then(Value::as_str)
                .unwrap_or("Breakout Room")
                .to_string();
            let sequence = r.get("sequence").and_then(Value::as_u64).unwrap_or(1) as u32;
            let duration_secs = r
                .get("durationInSeconds")
                .and_then(Value::as_u64)
                .map(|v| v as u32)
                .or(common_dur)
                .unwrap_or(900);
            let remaining_secs = r
                .get("timeRemaining")
                .and_then(Value::as_u64)
                .map(|v| v as u32)
                .or(computed_rem)
                .or(Some(duration_secs));
            let is_free_join = r
                .get("isFreeJoin")
                .and_then(Value::as_bool)
                .or(common_free)
                .unwrap_or(true);
            let join_url = r
                .get("joinURL")
                .and_then(Value::as_str)
                .filter(|s| !s.is_empty())
                .map(|u| normalize_bbb_resource_url(u, origin));
            let participants = r
                .get("participants")
                .and_then(Value::as_array)
                .map(|arr| {
                    arr.iter()
                        .filter_map(|p| {
                            let uid = p.get("userId").and_then(Value::as_str)?.to_string();
                            let pname = p
                                .pointer("/user/name")
                                .and_then(Value::as_str)
                                .unwrap_or("Participant")
                                .to_string();
                            Some(BbbBreakoutParticipant {
                                user_id: uid,
                                display_name: pname,
                            })
                        })
                        .collect()
                })
                .unwrap_or_default();
            rooms.push(BbbBreakoutRoom {
                id: rid.to_string(),
                name,
                sequence,
                duration_secs,
                remaining_secs,
                is_free_join,
                join_url,
                participants,
            });
        }
        shared.write().await.breakout_rooms = rooms.clone();
        let _ = events_tx.send(BbbEvent::BreakoutRoomsUpdated(rooms));
    }

    // 8. `meeting` bridges (`audioBridge`, `cameraBridge`, `screenShareBridge`)
    if let Some(m) = data.pointer("/meeting/0") {
        let mut updated = false;
        let snapshot = {
            let mut s = shared.write().await;
            if let Some(mid) = m.get("meetingId").and_then(Value::as_str)
                && !mid.is_empty()
            {
                s.meeting_id = Some(mid.to_string());
            }
            if let Some(vc) = m
                .pointer("/voiceSettings/voiceConf")
                .and_then(Value::as_str)
                && !vc.is_empty()
            {
                s.voice_conf = Some(vc.to_string());
            }
            if let Some(ab) = m.get("audioBridge").and_then(Value::as_str) {
                let b = BbbMediaBridge::parse(ab);
                if b != BbbMediaBridge::Unknown && s.media_bridges.audio != b {
                    s.media_bridges.audio = b;
                    updated = true;
                }
            }
            if let Some(cb) = m.get("cameraBridge").and_then(Value::as_str) {
                let b = BbbMediaBridge::parse(cb);
                if b != BbbMediaBridge::Unknown && s.media_bridges.camera != b {
                    s.media_bridges.camera = b;
                    updated = true;
                }
            }
            if let Some(sb) = m.get("screenShareBridge").and_then(Value::as_str) {
                let b = BbbMediaBridge::parse(sb);
                if b != BbbMediaBridge::Unknown && s.media_bridges.screenshare != b {
                    s.media_bridges.screenshare = b;
                    updated = true;
                }
            }
            let mut breakout_props_updated = false;
            if let Some(bcp) = m.get("breakoutRoomsCommonProperties")
                && !bcp.is_null()
            {
                if let Some(dur) = bcp.get("durationInSeconds").and_then(Value::as_u64) {
                    let dur_u32 = dur as u32;
                    if s.breakout_duration_secs != Some(dur_u32) {
                        s.breakout_duration_secs = Some(dur_u32);
                        breakout_props_updated = true;
                    }
                }
                if let Some(fj) = bcp.get("freeJoin").and_then(Value::as_bool)
                    && s.breakout_free_join != Some(fj)
                {
                    s.breakout_free_join = Some(fj);
                    breakout_props_updated = true;
                }
                if let Some(st) = bcp
                    .get("startedAt")
                    .and_then(Value::as_str)
                    .and_then(parse_bbb_timestamp)
                    && s.breakout_started_at != Some(st)
                {
                    s.breakout_started_at = Some(st);
                    breakout_props_updated = true;
                }
            }
            let updated_rooms = if breakout_props_updated && !s.breakout_rooms.is_empty() {
                let rem = compute_breakout_remaining_secs(
                    s.breakout_duration_secs,
                    s.breakout_started_at,
                );
                let dur = s.breakout_duration_secs;
                let fj = s.breakout_free_join;
                for room in &mut s.breakout_rooms {
                    if let Some(d) = dur {
                        room.duration_secs = d;
                    }
                    if let Some(r) = rem {
                        room.remaining_secs = Some(r);
                    }
                    if let Some(f) = fj {
                        room.is_free_join = f;
                    }
                }
                Some(s.breakout_rooms.clone())
            } else {
                None
            };
            (
                if updated {
                    Some((
                        s.server_version.clone(),
                        s.media_bridges.clone(),
                        s.ws_livekit_url.clone(),
                        s.livekit_token.is_some(),
                    ))
                } else {
                    None
                },
                updated_rooms,
            )
        };
        if let Some((version, bridges, livekit_url, livekit_ready)) = snapshot.0 {
            info!(bridges = %bridges.summary(), "Detected BigBlueButton media bridges");
            let _ = events_tx.send(BbbEvent::ServerInfo {
                version,
                bridges,
                livekit_url,
                livekit_ready,
            });
        }
        if let Some(rooms) = snapshot.1 {
            let _ = events_tx.send(BbbEvent::BreakoutRoomsUpdated(rooms));
        }
    }

    // 9. `meeting_clientSettings` -> exact `bbbServerVersion`, custom `public.media.livekit.url`,
    //    and BBB 3.0 `public.kurento.cameraQualityThresholds` + pagination policy.
    if let Some(cs) = data.pointer("/meeting_clientSettings/0/clientSettingsJson") {
        let mut updated = false;
        let parsed_policy = if cs.pointer("/public/kurento").is_some() {
            Some(BbbCameraQualityPolicy::parse_from_client_settings(cs))
        } else {
            None
        };
        let snapshot = {
            let mut s = shared.write().await;
            if let Some(ref pol) = parsed_policy {
                s.camera_quality_policy = pol.clone();
            }
            if let Some(ver) = cs
                .pointer("/public/app/bbbServerVersion")
                .and_then(Value::as_str)
                .filter(|v| !v.trim().is_empty())
            {
                s.server_version.refine_from_server_string(ver);
                updated = true;
            }
            if let Some(lk_url) = cs
                .pointer("/public/media/livekit/url")
                .and_then(Value::as_str)
                .filter(|u| !u.trim().is_empty())
            {
                s.ws_livekit_url = Some(lk_url.trim().to_string());
                updated = true;
            }
            if updated {
                Some((
                    s.server_version.clone(),
                    s.media_bridges.clone(),
                    s.ws_livekit_url.clone(),
                    s.livekit_token.is_some(),
                ))
            } else {
                None
            }
        };
        if let Some(pol) = parsed_policy {
            let _ = events_tx.send(BbbEvent::CameraQualityPolicyUpdated(pol));
        }
        if let Some((version, bridges, livekit_url, livekit_ready)) = snapshot {
            let _ = events_tx.send(BbbEvent::ServerInfo {
                version,
                bridges,
                livekit_url,
                livekit_ready,
            });
        }
    }

    // 10. `poll` -> Active BigBlueButton poll & live vote counts (BBB 3.0 stores counts in `responses`)
    if let Some(polls_arr) = data.get("poll").and_then(Value::as_array) {
        let parsed = polls_arr.first().and_then(|p| {
            let id = p.get("pollId").and_then(Value::as_str)?.to_string();
            let question = p
                .get("questionText")
                .and_then(Value::as_str)
                .unwrap_or("")
                .to_string();
            let multiple_response = p
                .get("multipleResponses")
                .and_then(Value::as_bool)
                .unwrap_or(false);
            let ended = p.get("ended").and_then(Value::as_bool).unwrap_or(false);
            let published = p.get("published").and_then(Value::as_bool).unwrap_or(false);
            let mut resp_counts: HashMap<String, u32> = HashMap::new();
            if let Some(resps) = p.get("responses").and_then(Value::as_array) {
                for r in resps {
                    if let Some(desc) = r.get("optionDesc").and_then(Value::as_str) {
                        let cnt = r
                            .get("optionResponsesCount")
                            .and_then(Value::as_u64)
                            .unwrap_or(0) as u32;
                        resp_counts.insert(desc.to_string(), cnt);
                    }
                }
            }
            let options = p
                .get("options")
                .and_then(Value::as_array)
                .map(|opts| {
                    opts.iter()
                        .filter_map(|o| {
                            let oid = o.get("optionId").and_then(Value::as_u64)? as u32;
                            let key = o
                                .get("optionDesc")
                                .and_then(Value::as_str)
                                .unwrap_or("Option")
                                .to_string();
                            let vote_count = resp_counts
                                .get(&key)
                                .copied()
                                .or_else(|| {
                                    o.get("optionResponsesCount")
                                        .or_else(|| o.get("pollResponsesCount"))
                                        .and_then(Value::as_u64)
                                        .map(|v| v as u32)
                                })
                                .unwrap_or(0);
                            Some(BbbPollOption {
                                id: oid,
                                key,
                                vote_count,
                            })
                        })
                        .collect()
                })
                .unwrap_or_default();
            Some(BbbPoll {
                id,
                question,
                multiple_response,
                ended,
                published,
                options,
            })
        });
        let _ = events_tx.send(BbbEvent::PollUpdated(parsed));
    }

    // 10b. `user_camera` -> Active BBB 3.0 camera streams (`streamId`, `userId`, `user.name`)
    if let Some(cams) = data.get("user_camera").and_then(Value::as_array) {
        let streams: Vec<(String, String, String)> = cams
            .iter()
            .filter_map(|c| {
                let sid = c.get("streamId").and_then(Value::as_str)?.to_string();
                let uid = c
                    .get("userId")
                    .and_then(Value::as_str)
                    .unwrap_or("")
                    .to_string();
                let uname = c
                    .pointer("/user/name")
                    .and_then(Value::as_str)
                    .unwrap_or("Participant")
                    .to_string();
                Some((sid, uid, uname))
            })
            .collect();
        shared.write().await.active_cameras = streams.clone();
        let _ = events_tx.send(BbbEvent::CameraStreamsUpdated(streams));
    }

    // 11. `screenshare` (official BBB 3.0 `Screenshare` subscription: active when `stoppedAt` is null)
    let ss_opt = data
        .get("screenshare")
        .and_then(Value::as_array)
        .or_else(|| {
            data.pointer("/meeting/0/screenshare")
                .and_then(Value::as_array)
        });
    if let Some(ss) = ss_opt {
        let active = ss.iter().find(|item| {
            let not_stopped = item.get("stoppedAt").is_none_or(Value::is_null);
            let has_stream = item
                .get("stream")
                .and_then(Value::as_str)
                .is_some_and(|st| !st.is_empty());
            not_stopped && (has_stream || item.get("presenterId").is_some())
        });
        let mut s = shared.write().await;
        if let Some(item) = active {
            s.screenshare_has_audio = item
                .get("hasAudio")
                .and_then(Value::as_bool)
                .unwrap_or(false);
            if !s.seen_screenshare {
                s.seen_screenshare = true;
                let presenter_id = item
                    .get("stream")
                    .or_else(|| item.get("screenshareId"))
                    .or_else(|| item.get("presenterId"))
                    .and_then(Value::as_str)
                    .unwrap_or("presenter")
                    .to_string();
                let presenter_name = item
                    .get("presenterName")
                    .and_then(Value::as_str)
                    .unwrap_or("Presenter")
                    .to_string();
                let _ = events_tx.send(BbbEvent::ScreenShareStarted {
                    presenter_id,
                    presenter_name,
                });
            }
        } else if s.seen_screenshare {
            s.seen_screenshare = false;
            s.screenshare_has_audio = false;
            let _ = events_tx.send(BbbEvent::ScreenShareStopped {
                presenter_id: "presenter".into(),
            });
        }
    }

    debug!(sub_id = id, "Processed BBB GraphQL frame");
}

type GraphQlWsStream =
    tokio_tungstenite::WebSocketStream<tokio_tungstenite::MaybeTlsStream<tokio::net::TcpStream>>;

async fn connect_graphql_ws(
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

    let (ws_stream, _) = tokio_tungstenite::connect_async(req)
        .await
        .map_err(|e| BbbError::WebSocket(format!("GraphQL WS connect failed: {e}")))?;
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
        ws_url = %ws_graphql_url,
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

async fn detect_server_version(http: &Client, origin: &str) -> BbbServerVersion {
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

fn parse_bbb_timestamp(ts: &str) -> Option<DateTime<Utc>> {
    let trimmed = ts.trim();
    if let Ok(dt) = DateTime::parse_from_rfc3339(trimmed) {
        return Some(dt.with_timezone(&Utc));
    }
    for fmt in [
        "%Y-%m-%dT%H:%M:%S%.f",
        "%Y-%m-%d %H:%M:%S%.f",
        "%Y-%m-%dT%H:%M:%S%.f%#z",
        "%Y-%m-%d %H:%M:%S%.f%#z",
    ] {
        if let Ok(dt) = DateTime::parse_from_str(trimmed, fmt) {
            return Some(dt.with_timezone(&Utc));
        }
        if let Ok(naive) = chrono::NaiveDateTime::parse_from_str(trimmed, fmt) {
            return Some(DateTime::<Utc>::from_naive_utc_and_offset(naive, Utc));
        }
    }
    None
}

fn compute_breakout_remaining_secs(
    duration_secs: Option<u32>,
    started_at: Option<DateTime<Utc>>,
) -> Option<u32> {
    let dur = duration_secs?;
    let Some(start) = started_at else {
        return Some(dur);
    };
    let elapsed = (Utc::now() - start).num_seconds().max(0) as u32;
    Some(dur.saturating_sub(elapsed))
}

fn build_connection_alive_variables(
    server_request_id: &str,
    client_session_uuid: &str,
    network_rtt_ms: f64,
    last_application_rtt_ms: Option<f64>,
    now: DateTime<Utc>,
) -> Value {
    let trace_log = format!(
        "traceLog@client|{}",
        now.to_rfc3339_opts(chrono::SecondsFormat::Millis, true)
    );
    json!({
        "serverRequestId": server_request_id,
        "clientSessionUUID": client_session_uuid,
        "networkRttInMs": network_rtt_ms,
        "applicationRttInMs": last_application_rtt_ms.unwrap_or(0.0),
        "traceLog": trace_log,
    })
}

fn parse_tracelog_app_rtt_ms(trace_log: &str, now: DateTime<Utc>) -> Option<f64> {
    let rest = trace_log.strip_prefix("traceLog@client|")?;
    let client_ts_str = rest.split('@').next()?.trim();
    let sent_at = parse_bbb_timestamp(client_ts_str)?;
    let elapsed_ms = (now - sent_at).num_milliseconds();
    if (0..=60_000).contains(&elapsed_ms) {
        Some(elapsed_ms.max(1) as f64)
    } else {
        None
    }
}

fn urlencoding_simple(s: &str) -> String {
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

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn parses_rfc3339_and_postgres_utc_breakout_timestamps() {
        assert!(parse_bbb_timestamp("2026-12-18T22:15:30Z").is_some());
        assert!(parse_bbb_timestamp("2026-12-18T22:15:30.123456+00:00").is_some());
        assert!(parse_bbb_timestamp("2026-12-18T22:15:30.123456").is_some());
        assert!(parse_bbb_timestamp("2026-12-18 22:15:30.123456").is_some());
        assert!(parse_bbb_timestamp("not-a-timestamp").is_none());

        let started = Utc::now() - chrono::Duration::seconds(90);
        let rem = compute_breakout_remaining_secs(Some(900), Some(started)).unwrap();
        assert!((808..=812).contains(&rem), "expected ~810s left, got {rem}");
    }

    #[test]
    fn parses_and_evaluates_bbb3_camera_quality_thresholds_and_pagination() {
        let cs = serde_json::json!({
            "public": {
                "kurento": {
                    "paginationEnabled": true,
                    "paginationThresholds": {
                        "desktopPageSizes": [6, 12]
                    },
                    "cameraProfiles": [
                        { "id": "low-u8", "bitrate": 140, "constraints": { "width": { "ideal": 320 }, "height": { "ideal": 240 }, "frameRate": { "max": 15 } } },
                        { "id": "low-u12", "bitrate": 90, "constraints": { "width": 160, "height": 120, "frameRate": 10 } }
                    ],
                    "cameraQualityThresholds": {
                        "enabled": true,
                        "debounceTime": 2500,
                        "privilegedStreams": true,
                        "thresholds": [
                            { "threshold": 8, "profile": "low-u8" },
                            { "threshold": 12, "profile": "low-u12" }
                        ]
                    }
                }
            }
        });
        let pol = BbbCameraQualityPolicy::parse_from_client_settings(&cs);
        assert!(pol.enabled);
        assert!(pol.pagination_enabled);
        assert_eq!(pol.max_visible_webcams, 6);
        assert_eq!(pol.resolve_bitrate_cap_bps(7, false), None);
        assert_eq!(pol.resolve_bitrate_cap_bps(8, false), Some(140_000));
        assert_eq!(pol.resolve_bitrate_cap_bps(12, false), Some(90_000));
        assert_eq!(pol.resolve_bitrate_cap_bps(15, true), None);
        assert_eq!(pol.resolve_max_height(7, false), None);
        assert_eq!(pol.resolve_max_height(8, false), Some(240));
        assert_eq!(pol.resolve_max_height(12, false), Some(120));
        assert_eq!(pol.resolve_max_height(15, true), None);
    }

    #[tokio::test]
    async fn bbb_join_subscribes_conn_status_tracelog_and_initial_chat_last_seen() {
        let server = crate::mock_server::start_bbb_mock_server(
            "127.0.0.1:0".parse().unwrap(),
            crate::mock_server::BbbMockConfig {
                mode: crate::mock_server::BbbMockServerMode::V4LiveKit,
                ..Default::default()
            },
        )
        .await
        .expect("start BBB mock server");

        let client = BbbClient::new().expect("create BbbClient");
        let mut rx = client.subscribe();
        client
            .join(&server.direct_url("tok-bbb4-tdd"), "Tester")
            .await
            .expect("join BBB4 mock");

        let deadline = tokio::time::Instant::now() + std::time::Duration::from_secs(3);
        while tokio::time::Instant::now() < deadline {
            if let Ok(Ok(BbbEvent::StateChanged(BbbState::Connected))) =
                tokio::time::timeout(std::time::Duration::from_millis(100), rx.recv()).await
            {
                break;
            }
        }
        tokio::time::sleep(std::time::Duration::from_millis(150)).await;

        let ops = server.subscribed_ops().await;
        assert!(
            ops.iter().any(|op| op == "ConnStatusWithTraceLog"),
            "BBB client must subscribe to ConnStatusWithTraceLog so traceLog round-trip & real applicationRttInMs work (ops={ops:?})"
        );

        let seen = server.chat_last_seen_calls().await;
        assert!(
            !seen.is_empty(),
            "BBB client must emit initial chatSetLastSeen on join like official BBB HTML5"
        );

        let _ = client.leave().await;
        server.shutdown();
    }

    #[test]
    fn connection_alive_tracelog_is_never_null_and_parses_real_app_rtt() {
        let now = parse_bbb_timestamp("2026-12-22T16:50:12.404Z").unwrap();
        let v1 = build_connection_alive_variables("req-1", "sess-1", 4.0, None, now);
        assert_eq!(v1["applicationRttInMs"], json!(0.0));
        assert_eq!(
            v1["traceLog"],
            json!("traceLog@client|2026-12-22T16:50:12.404Z")
        );

        let full_trace = "traceLog@client|2026-12-22T16:50:12.404Z@gqlmiddleware|2026-12-22T16:50:12.409Z@pg|2026-12-22T16:50:12.449+00:00";
        let recv_now = parse_bbb_timestamp("2026-12-22T16:50:12.589Z").unwrap();
        assert_eq!(parse_tracelog_app_rtt_ms(full_trace, recv_now), Some(185.0));

        let v2 = build_connection_alive_variables("req-2", "sess-1", 3.0, Some(185.0), recv_now);
        assert_eq!(v2["applicationRttInMs"], json!(185.0));
    }
}
