use super::*;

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
    pub in_lobby: bool,
    pub audio_muted: bool,
    pub talking: bool,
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
    pub timestamp: Timestamp,
    pub is_self: bool,
    pub recipient_id: Option<String>,
    pub recipient_name: Option<String>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct BbbBreakoutParticipant {
    pub user_id: String,
    pub display_name: String,
}

#[derive(Clone, PartialEq, Eq, Serialize, Deserialize)]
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

impl std::fmt::Debug for BbbBreakoutRoom {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("BbbBreakoutRoom")
            .field("id", &self.id)
            .field("name", &self.name)
            .field("sequence", &self.sequence)
            .field("duration_secs", &self.duration_secs)
            .field("remaining_secs", &self.remaining_secs)
            .field("is_free_join", &self.is_free_join)
            .field(
                "join_url",
                &self
                    .join_url
                    .as_deref()
                    .map(conflux_common::redact_url_query),
            )
            .field("participants", &self.participants)
            .finish()
    }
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
                let bitrate_kbps = p
                    .get("bitrate")
                    .and_then(Value::as_u64)
                    .map(|n| u32::try_from(n).unwrap_or(u32::MAX))
                    .unwrap_or(150);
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
                        let threshold =
                            usize::try_from(t.get("threshold").and_then(Value::as_u64)?).ok()?;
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

    /// Shared threshold lookup matching stock BBB 3.0 `cameraQualityThresholds`.
    /// Returns `None` when disabled, exempted as a privileged stream, below all thresholds,
    /// or mapped to `"original"`.
    fn matched_threshold_profile(
        &self,
        active_camera_count: usize,
        is_privileged: bool,
    ) -> Option<&str> {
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
        Some(matched.profile.as_str())
    }

    /// Resolves the outbound camera bitrate cap in bits/sec for `active_camera_count` streams,
    /// matching stock BBB 3.0 `cameraQualityThresholds`. Returns `None` when uncapped (below all
    /// thresholds, disabled, or exempted as a privileged/presenter stream).
    pub fn resolve_bitrate_cap_bps(
        &self,
        active_camera_count: usize,
        is_privileged: bool,
    ) -> Option<u32> {
        let profile = self.matched_threshold_profile(active_camera_count, is_privileged)?;
        let kbps = self
            .profiles
            .iter()
            .find(|p| p.id.eq_ignore_ascii_case(profile))
            .map(|p| p.bitrate_kbps)
            .unwrap_or_else(|| {
                if profile.contains("12") || profile.contains("16") {
                    100
                } else if profile.contains("low") {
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
        let profile = self.matched_threshold_profile(active_camera_count, is_privileged)?;
        let height = self
            .profiles
            .iter()
            .find(|p| p.id.eq_ignore_ascii_case(profile))
            .map(|p| p.height)
            .filter(|&h| h > 0)
            .unwrap_or_else(|| {
                let tier_users: Option<u32> = profile
                    .rsplit_once('u')
                    .and_then(|(_, n)| n.parse::<u32>().ok());
                if tier_users.is_some_and(|n| n >= 12) {
                    180
                } else if profile.contains("low") {
                    240
                } else {
                    480
                }
            });
        Some(height.clamp(120, 1080))
    }
}

/// Bounded FIFO deduplication ring (`HashSet` + `VecDeque`) preventing unbounded memory growth
/// across long-lived meetings while deduplicating re-delivered GraphQL subscription snapshots.
#[derive(Debug)]
pub(super) struct BoundedSeenSet {
    set: std::collections::HashSet<String>,
    order: std::collections::VecDeque<String>,
    max_len: usize,
}

impl BoundedSeenSet {
    pub(super) fn new(max_len: usize) -> Self {
        Self {
            set: std::collections::HashSet::new(),
            order: std::collections::VecDeque::new(),
            max_len: max_len.max(1),
        }
    }

    /// Inserts `key` and returns `true` if it was not already present, evicting the oldest entry
    /// once the ring exceeds `max_len`.
    pub(super) fn insert(&mut self, key: String) -> bool {
        if !self.set.insert(key.clone()) {
            return false;
        }
        self.order.push_back(key);
        while self.order.len() > self.max_len {
            if let Some(old) = self.order.pop_front() {
                self.set.remove(&old);
            }
        }
        true
    }

    pub(super) fn clear(&mut self) {
        self.set.clear();
        self.order.clear();
    }
}

/// Parses a WebRTC `MediaTrackConstraints` numeric field accepting either a bare integer (`240`)
/// or an object constraint (`{ "ideal": 240 }` / `{ "max": 240 }` / `{ "exact": 240 }`).
pub(super) fn parse_media_constraint_u32(val: Option<&Value>) -> Option<u32> {
    let v = val?;
    v.as_u64()
        .or_else(|| v.get("ideal").and_then(Value::as_u64))
        .or_else(|| v.get("max").and_then(Value::as_u64))
        .or_else(|| v.get("exact").and_then(Value::as_u64))
        .map(|n| u32::try_from(n).unwrap_or(u32::MAX))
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
    ActiveSpeakersChanged(Vec<(String, f32)>),
    SelfRoleUpdated {
        is_moderator: bool,
        is_presenter: bool,
    },
    SelfUserId(String),
    /// Official BBB 3.0 `cameraQualityThresholds.privilegedStreams` signal:
    /// true iff local user holds voice floor (`voice.floor`) or is pinned (`user.pinned`).
    SelfCameraPrivilegeUpdated {
        privileged: bool,
        pinned: bool,
        floor: bool,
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

#[derive(Clone)]
pub struct BbbProbeInfo {
    pub url: BbbMeetingUrl,
    pub server_reachable: bool,
    pub resolved_session_token: Option<String>,
    pub server_version: BbbServerVersion,
}

impl std::fmt::Debug for BbbProbeInfo {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("BbbProbeInfo")
            .field("url", &self.url)
            .field("server_reachable", &self.server_reachable)
            .field(
                "resolved_session_token",
                &self.resolved_session_token.as_ref().map(|_| "[REDACTED]"),
            )
            .field("server_version", &self.server_version)
            .finish()
    }
}

pub(super) type PendingMutations = Arc<Mutex<HashMap<String, oneshot::Sender<Result<Value>>>>>;

pub(super) struct SharedBbbState {
    pub(super) origin: String,
    pub(super) client_session_uuid: String,
    pub(super) self_user_id: Option<String>,
    pub(super) self_display_name: Option<String>,
    pub(super) is_moderator: bool,
    pub(super) is_presenter: bool,
    pub(super) meeting_id: Option<String>,
    pub(super) voice_conf: Option<String>,
    pub(super) join_sent: bool,
    pub(super) in_meeting_subscribed: bool,
    pub(super) guest_sub_sent: bool,
    pub(super) livekit_v4_sub_id: Option<String>,
    pub(super) livekit_v3_fallback_sent: bool,
    pub(super) user_list_sub_id: Option<String>,
    pub(super) user_list_no_deafened_sent: bool,
    pub(super) user_current_state_sub_id: Option<String>,
    pub(super) user_current_no_deafened_sent: bool,
    pub(super) session_token: Option<String>,
    pub(super) ws_cookie: Option<String>,
    pub(super) ws_sfu_url: Option<String>,
    pub(super) ws_livekit_url: Option<String>,
    pub(super) livekit_token: Option<String>,
    pub(super) livekit_room_name: Option<String>,
    pub(super) server_version: BbbServerVersion,
    pub(super) media_bridges: BbbMediaBridges,
    pub(super) state: Option<BbbState>,
    pub(super) breakout_rooms: Vec<BbbBreakoutRoom>,
    pub(super) breakout_duration_secs: Option<u32>,
    pub(super) breakout_started_at: Option<Timestamp>,
    pub(super) breakout_free_join: Option<bool>,
    pub(super) active_breakout_id: Option<String>,
    pub(super) current_slide: Option<BbbPresentationSlide>,
    pub(super) slide_fetch_task: Option<tokio::task::JoinHandle<()>>,
    pub(super) participants: HashMap<String, BbbParticipant>,
    pub(super) lobby_guests: HashMap<String, BbbParticipant>,
    pub(super) roster_initialized: bool,
    pub(super) joined_at: Timestamp,
    pub(super) active_cameras: Vec<(String, String, String)>,
    pub(super) camera_quality_policy: BbbCameraQualityPolicy,
    pub(super) last_self_role: Option<(bool, bool)>,
    pub(super) last_self_muted: Option<bool>,
    pub(super) self_camera_privileged: bool,
    pub(super) self_voice_joined: bool,
    pub(super) voice_joined_notify: Arc<tokio::sync::Notify>,
    pub(super) last_app_rtt_ms: Option<f64>,
    pub(super) pending_chat_last_seen: Option<(String, String)>,
    pub(super) seen_chat_ids: BoundedSeenSet,
    pub(super) seen_reaction_events: BoundedSeenSet,
    pub(super) reactions_stream_active: bool,
    pub(super) private_chats_by_user: HashMap<String, String>,
    pub(super) private_chat_peers: HashMap<String, (String, String)>,
    pub(super) active_typers: HashMap<String, String>,
    pub(super) active_screenshare_stream: Option<String>,
    pub(super) screenshare_has_audio: bool,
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
            guest_sub_sent: false,
            livekit_v4_sub_id: None,
            livekit_v3_fallback_sent: false,
            user_list_sub_id: None,
            user_list_no_deafened_sent: false,
            user_current_state_sub_id: None,
            user_current_no_deafened_sent: false,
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
            lobby_guests: HashMap::new(),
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
