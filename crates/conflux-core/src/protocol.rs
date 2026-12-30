//! Protocol-agnostic conferencing abstractions for Conflux.
//!
//! New conferencing backends (Skype for Business, BigBlueButton 3.0+, Jitsi, LiveKit, etc.)
//! implement [`MeetingProvider`] + [`MeetingBackend`], declare their runtime [`Capabilities`],
//! and optionally expose sub-trait controllers such as [`BreakoutController`] and
//! [`PresentationViewer`]. The UI adapts dynamically from [`Capabilities`] without protocol-specific
//! branching.

use async_trait::async_trait;
use jiff::Timestamp;
use serde::{Deserialize, Serialize};
use std::sync::Arc;
use tokio::sync::broadcast;

pub type CoreResult<T> = std::result::Result<T, CoreError>;

#[derive(Debug, thiserror::Error)]
pub enum CoreError {
    #[error("unsupported protocol or unrecognized meeting URL: {0}")]
    UnsupportedUrl(String),

    #[error("capability not supported by backend '{backend}': {capability}")]
    UnsupportedCapability {
        backend: &'static str,
        capability: &'static str,
    },

    #[error("authentication / join failed: {0}")]
    Auth(String),

    #[error("meeting passcode required: {0}")]
    PasscodeRequired(String),

    #[error("protocol error: {0}")]
    Protocol(String),

    #[error("not connected to a meeting")]
    NotConnected,

    #[error("media error: {0}")]
    Media(String),
}

impl CoreError {
    /// Returns `true` when this error specifically indicates that the meeting server requires
    /// a room passcode / access code / PIN before admission.
    pub fn requires_passcode(&self) -> bool {
        matches!(self, Self::PasscodeRequired(_))
    }
}

/// Protocol-native clickable reaction emoji palette matching each protocol's official client.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum ReactionPalette {
    /// Protocol's official client has no clickable reaction picker (SfB, CMS, Standalone LiveKit Meet).
    #[default]
    None,
    /// BigBlueButton 3.0 / 4.0 official HTML5 `userReaction.reactions` (`😃 😐 🙁 👎 👍 👏`).
    Bbb,
    /// Jitsi Meet official `REACTIONS` toolbar (`👍 👏 😀 😮 🙁 😶`).
    Jitsi,
    /// MatrixRTC / Element Call official `FX` reaction picker.
    ElementCall,
}

impl ReactionPalette {
    /// Returns the exact clickable emojis supported by this protocol's official client.
    pub const fn emojis(self) -> &'static [&'static str] {
        match self {
            Self::None => &[],
            Self::Bbb => &["😃", "😐", "🙁", "👎", "👍", "👏"],
            Self::Jitsi => &["👍", "👏", "😀", "😮", "🙁", "😶"],
            Self::ElementCall => &[
                "👍",
                "🎉",
                "👏",
                "🐶",
                "🐱",
                "💡",
                "🦗",
                "👎",
                "😵‍💫",
                "👌",
                "🥰",
                "😄",
                "🦌",
                "🤘",
                "👋",
                "🥁",
                "🛎️",
            ],
        }
    }
}

/// Runtime capability flags advertised by a [`MeetingBackend`].
///
/// The UI uses these flags to show/hide tabs, buttons, and controls cleanly for each protocol.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct Capabilities {
    pub audio: bool,
    pub video: bool,
    pub screenshare: bool,
    pub share_screen_audio: bool,
    pub chat: bool,
    pub private_chat: bool,
    pub typing_indicator: bool,
    pub breakout_rooms: bool,
    pub breakout_control: bool,
    #[serde(default)]
    pub breakout_duration: bool,
    #[serde(default)]
    pub breakout_free_join: bool,
    #[serde(default)]
    pub breakout_broadcast: bool,
    pub presentation_view: bool,
    pub whiteboard_draw: bool,
    pub raise_hand: bool,
    pub reactions: bool,
    #[serde(default)]
    pub reaction_palette: ReactionPalette,
    pub polls: bool,
    pub poll_control: bool,
    pub poll_publish: bool,
    pub poll_cancel: bool,
    pub moderator_controls: bool,
    pub assign_presenter: bool,
}

impl Capabilities {
    /// Returns the clickable reaction emojis supported by this backend's official client.
    ///
    /// Returns an empty slice whenever `reactions` is `false`. If `reactions` is `true` on a
    /// mock/synthetic capability struct that did not specify a palette, falls back to the BBB set.
    pub const fn reaction_emojis(&self) -> &'static [&'static str] {
        if !self.reactions {
            return &[];
        }
        match self.reaction_palette {
            ReactionPalette::None => ReactionPalette::Bbb.emojis(),
            palette => palette.emojis(),
        }
    }
}

/// How a WebRTC backend transports desktop / system audio during screen sharing.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub enum ScreenAudioMode {
    /// Protocol supports a dedicated outbound `WebRtcMediaKind::ScreenAudio` track
    /// (BBB 4.0 LiveKit, Standalone LiveKit, BBB 3.0 SFU `hasAudio: true`).
    #[default]
    DedicatedTrack,
    /// Protocol carries a single bidirectional main audio track (e.g. Cisco Meeting Server
    /// Web Bridge 3); desktop audio is injected via the post-DSP, post-mic-mute PCM mixer.
    MixIntoMainAudio,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub enum ConferenceState {
    Idle,
    Connecting,
    InLobby,
    Connected,
    Denied { reason: String },
    Left,
    Failed(String),
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
pub enum ConferenceRole {
    Organizer,
    Presenter,
    Attendee,
    Guest,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct ConferenceParticipant {
    pub id: String,
    pub display_name: String,
    pub role: ConferenceRole,
    pub in_lobby: bool,
    pub audio_muted: bool,
    pub video_active: bool,
    pub screen_sharing: bool,
    pub hand_raised: bool,
    #[serde(default)]
    pub reaction_emoji: Option<String>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct ConferenceChatMessage {
    pub id: String,
    pub sender_id: String,
    pub sender_name: String,
    pub text: String,
    pub timestamp: Timestamp,
    pub is_self: bool,
    /// When `Some`, this message is a private / direct 1:1 message rather than public room chat.
    #[serde(default)]
    pub recipient_id: Option<String>,
    #[serde(default)]
    pub recipient_name: Option<String>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct BackendProbeReport {
    pub protocol_id: String,
    pub protocol_name: String,
    pub normalized_url: String,
    pub server_host: String,
    pub summary: String,
    pub capabilities: Capabilities,
}

// ---------------------------------------------------------------------------
// Abstracted Breakout Rooms & Breakout Control
// ---------------------------------------------------------------------------

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct BreakoutParticipant {
    pub user_id: String,
    pub display_name: String,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct BreakoutRoom {
    pub id: String,
    pub name: String,
    pub sequence: u32,
    pub duration_secs: u32,
    pub remaining_secs: Option<u32>,
    pub is_free_join: bool,
    pub join_url: Option<String>,
    pub participants: Vec<BreakoutParticipant>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct CreateBreakoutRoomsRequest {
    pub room_count: u32,
    pub duration_minutes: u32,
    pub free_join: bool,
    pub record: bool,
    /// Optional custom names per room (defaults to `"Room 1"`, `"Room 2"`, ...).
    pub room_names: Vec<String>,
    /// Optional pre-assignments: `(room_sequence_1_based, user_id)`.
    pub assignments: Vec<(u32, String)>,
}

impl Default for CreateBreakoutRoomsRequest {
    fn default() -> Self {
        Self {
            room_count: 2,
            duration_minutes: 0,
            free_join: true,
            record: false,
            room_names: Vec::new(),
            assignments: Vec::new(),
        }
    }
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct BreakoutJoinTarget {
    pub room_id: String,
    pub room_name: String,
    pub join_url: String,
}

/// Optional sub-trait for backends supporting breakout rooms and moderator breakout control.
#[async_trait]
pub trait BreakoutController: Send + Sync {
    async fn list_rooms(&self) -> CoreResult<Vec<BreakoutRoom>>;
    async fn create_rooms(&self, req: CreateBreakoutRoomsRequest) -> CoreResult<()>;
    async fn join_room(&self, room_id: &str) -> CoreResult<BreakoutJoinTarget>;
    async fn leave_room(&self) -> CoreResult<()>;
    async fn close_all_rooms(&self) -> CoreResult<()>;
    async fn extend_rooms(&self, extra_minutes: u32) -> CoreResult<()>;
    async fn send_broadcast_message(&self, message: &str) -> CoreResult<()>;
    /// Moves or invites an attendee (`user_id`) to `target_room_id` (or back to the main room
    /// when `target_room_id` is empty `""`).
    async fn move_participant(&self, user_id: &str, target_room_id: &str) -> CoreResult<()> {
        let _ = (user_id, target_room_id);
        Err(CoreError::UnsupportedCapability {
            backend: "breakouts",
            capability: "move_participant",
        })
    }
}

// ---------------------------------------------------------------------------
// Abstracted Read-Only Presentation & Whiteboard View
// ---------------------------------------------------------------------------

#[derive(Debug, Clone, Copy, PartialEq, Serialize, Deserialize)]
pub struct WhiteboardColor {
    pub r: f64,
    pub g: f64,
    pub b: f64,
    pub a: f64,
}

impl WhiteboardColor {
    pub const RED: Self = Self {
        r: 0.88,
        g: 0.19,
        b: 0.19,
        a: 1.0,
    };
    pub const BLUE: Self = Self {
        r: 0.16,
        g: 0.45,
        b: 0.90,
        a: 1.0,
    };
    pub const BLACK: Self = Self {
        r: 0.10,
        g: 0.10,
        b: 0.12,
        a: 1.0,
    };
}

/// Protocol-agnostic read-only whiteboard annotation primitive in normalized `0.0..=1.0` slide coordinates.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub enum WhiteboardShapeKind {
    Line { x1: f64, y1: f64, x2: f64, y2: f64 },
    Rectangle { x: f64, y: f64, w: f64, h: f64 },
    Ellipse { cx: f64, cy: f64, rx: f64, ry: f64 },
    Polyline { points: Vec<(f64, f64)> },
    Text { x: f64, y: f64, text: String },
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct WhiteboardShape {
    pub id: String,
    pub color: WhiteboardColor,
    pub stroke_width: f64,
    pub kind: WhiteboardShapeKind,
}

/// Revocable shared slide image buffer.
///
/// Stored inside [`PresentationSlide`] (and protocol slide caches) so that when a newer slide
/// replaces the current one or when a meeting ends, calling [`Self::clear`] immediately releases
/// the underlying `Arc<[u8]>` even if older `PresentationUpdated` events are still sitting inside
/// `broadcast` ring buffers.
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

mod opt_slide_bytes {
    use super::SlideImageBytes;
    use serde::{Deserialize, Deserializer, Serialize, Serializer};

    pub fn serialize<S: Serializer>(
        val: &Option<SlideImageBytes>,
        serializer: S,
    ) -> Result<S::Ok, S::Error> {
        let arc = val.as_ref().and_then(SlideImageBytes::as_arc);
        arc.as_deref().serialize(serializer)
    }

    pub fn deserialize<'de, D: Deserializer<'de>>(
        deserializer: D,
    ) -> Result<Option<SlideImageBytes>, D::Error> {
        let opt = Option::<Vec<u8>>::deserialize(deserializer)?;
        Ok(opt.map(SlideImageBytes::new))
    }
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct PresentationSlide {
    pub presentation_id: String,
    #[serde(default)]
    pub page_id: String,
    pub presentation_name: String,
    pub page_num: u32,
    pub total_pages: u32,
    pub image_url: Option<String>,
    #[serde(with = "opt_slide_bytes")]
    pub image_bytes: Option<SlideImageBytes>,
    pub width: f64,
    pub height: f64,
    pub annotations: Vec<WhiteboardShape>,
}

/// Optional sub-trait for backends that expose read-only presentation slides & whiteboard overlays.
#[async_trait]
pub trait PresentationViewer: Send + Sync {
    async fn current_slide(&self) -> CoreResult<Option<PresentationSlide>>;
}

/// Optional sub-trait for presenter slide navigation and presentation deck uploads (BBB 3.0/4.0).
#[async_trait]
pub trait PresentationController: Send + Sync {
    async fn set_slide_page(&self, page_num: u32) -> CoreResult<()>;
    async fn upload_presentation(&self, filename: String, data: Vec<u8>) -> CoreResult<()>;
}

/// Optional sub-trait for presenter interactive whiteboard drawing & annotation removal.
#[async_trait]
pub trait WhiteboardController: Send + Sync {
    async fn submit_annotation(&self, page_id: &str, shape: WhiteboardShape) -> CoreResult<()>;
    async fn delete_annotations(
        &self,
        page_id: &str,
        annotation_ids: Vec<String>,
    ) -> CoreResult<()>;
}

/// Optional sub-trait for moderator / host room controls (mute, mute-all, admit/deny lobby guests,
/// kick participant, and assign presenter).
#[async_trait]
pub trait ModeratorController: Send + Sync {
    async fn mute_participant(&self, user_id: &str, muted: bool) -> CoreResult<()>;
    async fn mute_all(&self, except_presenters: bool) -> CoreResult<()>;
    async fn admit_guest(&self, user_id: &str, allow: bool) -> CoreResult<()>;
    async fn kick_participant(&self, user_id: &str) -> CoreResult<()>;
    async fn assign_presenter(&self, user_id: &str) -> CoreResult<()>;
}

// ---------------------------------------------------------------------------
// Abstracted Live Polls (Voting & Moderator Controls)
// ---------------------------------------------------------------------------

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct PollOption {
    pub id: u32,
    pub key: String,
    pub vote_count: u32,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct ConferencePoll {
    pub id: String,
    pub question: String,
    pub multiple_response: bool,
    pub ended: bool,
    pub published: bool,
    pub options: Vec<PollOption>,
}

/// Optional sub-trait for backends supporting live in-meeting polls.
#[async_trait]
pub trait PollController: Send + Sync {
    async fn create_poll(&self, question: &str, options: Vec<String>) -> CoreResult<()>;
    async fn vote(&self, poll_id: &str, option_ids: Vec<u32>) -> CoreResult<()>;
    async fn publish_results(&self, poll_id: &str) -> CoreResult<()>;
    async fn cancel_poll(&self) -> CoreResult<()>;
}

// ---------------------------------------------------------------------------
// Unified Event Stream & Core Backend Trait
// ---------------------------------------------------------------------------

#[derive(Debug, Clone)]
pub enum ConferenceEvent {
    StateChanged(ConferenceState),
    ParticipantJoined(ConferenceParticipant),
    ParticipantUpdated(ConferenceParticipant),
    ParticipantLeft {
        id: String,
    },
    ChatReceived(ConferenceChatMessage),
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
    /// Server rejected or failed a local outbound screen-share / takeover request.
    ScreenShareFailed {
        reason: String,
    },
    BreakoutRoomsUpdated(Vec<BreakoutRoom>),
    BreakoutRoomJoined {
        room_id: String,
        room_name: String,
    },
    BreakoutRoomLeft,
    /// Moderator moved/directed the local participant to a breakout room (or back to the main
    /// room when `join_url` is `None`).
    BreakoutRoomMoveRequested {
        room_id: String,
        room_name: String,
        join_url: Option<String>,
    },
    PresentationUpdated(PresentationSlide),
    PresentationCleared,
    PollUpdated(Option<ConferencePoll>),
    CapabilitiesChanged(Capabilities),
    /// Authoritative protocol-level participant ID for the local user (prevents display-name
    /// collisions when another attendee shares the same name or the server rewrites self name).
    SelfParticipantId(String),
    LocalAudioMuted(bool),
    ServerInfo {
        detail: String,
        /// Optional concise protocol-formatted header badge (e.g. `"BBB 4.0 · LiveKit"`).
        /// When `None`, the UI falls back to truncating `detail`.
        compact_badge: Option<String>,
        media_ready: bool,
    },
    /// SfB / UCWA participant video MSI availability change (drives gallery VSR subscriptions).
    ParticipantVideoChanged {
        participant_id: String,
        display_name: Option<String>,
        video_msi: Option<u32>,
        active: bool,
    },
    /// SfB / UCWA audio/video SDP answer negotiated (activates SRTP audio/video bridges).
    AudioVideoNegotiated {
        sdp_answer: String,
    },
    /// SfB / UCWA application sharing SDP answer negotiated (starts RDP screen-sharing bridge).
    ApplicationSharingNegotiated {
        sdp_answer: String,
    },
    Error(String),
}

/// Default bounded capacity for [`ConferenceMediaBridge::cmd_tx`], large enough to absorb
/// multi-page viewport bursts (e.g. 40+ tiles across rapid layout switches) without dropping.
pub const WEBRTC_CMD_CHANNEL_CAPACITY: usize = 128;

/// WebRTC media transport mode requested for a conference session.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum WebRtcMediaMode {
    /// Full interactive participant (bidirectional audio, camera, remote viewers, screenshare).
    #[default]
    FullDuplex,
    /// Lightweight headless publisher (e.g. `conflux-cli bots`): disables remote video
    /// subscriptions and unnecessary inbound audio transports to avoid N×N download load.
    PublishOnly,
}

/// Typed outcome of [`MeetingBackend::start_webrtc_media_with_mode`], cleanly separating
/// "protocol has no WebRTC media" from "signaling metadata is still pending".
pub enum WebRtcBridgeStatus {
    /// WebRTC media bridge is live and ready to pump audio/video/screenshare frames.
    Ready(ConferenceMediaBridge),
    /// Protocol supports WebRTC media, but server metadata (e.g. BBB GraphQL media bridges)
    /// has not been delivered yet; caller may retry after the next signaling event.
    PendingMetadata,
    /// Backend does not use WebRTC media bridges (e.g. Skype for Business SRTP/RDP).
    Unsupported,
}

/// Control commands sent from the UI to an active WebRTC media bridge (LiveKit / SFU).
#[derive(Debug, Clone)]
pub enum WebRtcMediaCommand {
    SetMicMuted(bool),
    SetCameraActive {
        active: bool,
        width: u32,
        height: u32,
    },
    SetScreenShareActive {
        active: bool,
        width: u32,
        height: u32,
        has_audio: bool,
    },
    /// Reports a remote video tile's rendered viewport dimensions and visibility so
    /// SFU backends with receive-side simulcast (LiveKit / BBB 4.0 Adaptive Stream)
    /// request the optimal spatial layer (`q`/`h`/`f`) or pause hidden tiles (`disabled=true`).
    SetRemoteVideoViewport {
        mid: String,
        width: u32,
        height: u32,
        visible: bool,
        /// Subscription priority (`1` = spotlight/pinned, `2` = gallery/filmstrip, `0` = default).
        priority: u32,
    },
    Close,
}

/// Protocol-agnostic live WebRTC media channels bridging `conflux-media` pipelines to any
/// WebRTC backend (BigBlueButton 3.0/4.0 LiveKit, standalone LiveKit Meet, CMS, Jitsi, MatrixRTC).
pub struct ConferenceMediaBridge {
    pub outbound_tx: tokio::sync::mpsc::Sender<conflux_rtc::webrtc::WebRtcOutboundSample>,
    pub inbound_rx: tokio::sync::broadcast::Receiver<conflux_rtc::webrtc::WebRtcInboundSample>,
    pub speakers_rx: tokio::sync::broadcast::Receiver<Vec<(String, f32)>>,
    pub cmd_tx: tokio::sync::mpsc::Sender<WebRtcMediaCommand>,
    /// Shared flag set by WebRTC peers when the remote SFU requests a camera keyframe (RTCP PLI/FIR).
    pub keyframe_requested: std::sync::Arc<std::sync::atomic::AtomicBool>,
    /// Dedicated flag set when the remote SFU requests a screen-share keyframe (RTCP PLI/FIR) so
    /// concurrent webcam and screen-share encoders never steal each other's PLI requests.
    pub screen_keyframe_requested: std::sync::Arc<std::sync::atomic::AtomicBool>,
    /// Shared adaptive outbound video quality controller driven by `str0m` BWE (TWCC / REMB).
    pub quality: std::sync::Arc<conflux_rtc::AdaptiveVideoQuality>,
    /// Optional dedicated adaptive quality controller for outbound screen share (e.g. BBB 3.0 SFU
    /// where webcam `cameraQualityThresholds` caps must NOT throttle concurrent screenshare).
    pub screen_quality: Option<std::sync::Arc<conflux_rtc::AdaptiveVideoQuality>>,
    /// Live SDP-negotiated outbound video codec (`H.264` when GPU HW encode + server agree, else `VP8`/`VP9`).
    pub negotiated_video_codec: tokio::sync::watch::Receiver<conflux_rtc::VideoCodec>,
    /// Live SDP-negotiated outbound simulcast send RIDs (e.g. `["q", "h", "f"]` on LiveKit / BBB 4.0; empty on single-stream backends).
    pub negotiated_simulcast_rids: tokio::sync::watch::Receiver<Vec<String>>,
    /// Lock-free bitmask of outbound simulcast layers currently requested by the SFU
    /// (`SIMULCAST_MASK_Q | SIMULCAST_MASK_H | SIMULCAST_MASK_F`, updated via LiveKit
    /// `SubscribedQualityUpdate` so unused high layers pause at 0% encode CPU).
    pub sfu_subscribed_simulcast_mask: std::sync::Arc<std::sync::atomic::AtomicU8>,
    /// How this backend transports shared desktop audio (dedicated WebRTC track vs. post-DSP mix).
    pub screen_audio_mode: ScreenAudioMode,
    /// Protocol-native outbound screen-share target FPS matching each protocol's official client
    /// (BBB 3.0 SFU: 10, BBB 4.0 LiveKit: 15, Jitsi Meet: 5, CMS Web Bridge 3: 15,
    /// Standalone LiveKit Meet: 15, MatrixRTC / Element Call: 30).
    pub screenshare_fps: u32,
    /// Optional active frame-level End-to-End Encryption (SFrame / AES-128-GCM) cryptor for
    /// LiveKit (BBB 4.0, Standalone LiveKit, MatrixRTC) and Jitsi Meet rooms.
    pub e2ee: Option<conflux_rtc::SharedFrameCryptor>,
}

impl std::fmt::Debug for ConferenceMediaBridge {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("ConferenceMediaBridge")
            .finish_non_exhaustive()
    }
}

#[async_trait]
pub trait MeetingBackend: Send + Sync {
    fn protocol_id(&self) -> &'static str;
    fn display_name(&self) -> &'static str;
    fn capabilities(&self) -> Capabilities;
    fn subscribe(&self) -> broadcast::Receiver<ConferenceEvent>;

    async fn probe(&self, url: &str) -> CoreResult<BackendProbeReport>;
    async fn join(&mut self, url: &str, display_name: &str) -> CoreResult<()>;
    async fn send_chat(&self, text: &str) -> CoreResult<()>;
    async fn send_private_chat(&self, _recipient_id: &str, _text: &str) -> CoreResult<()> {
        Err(CoreError::UnsupportedCapability {
            backend: self.protocol_id(),
            capability: "private_chat",
        })
    }
    async fn send_typing(&self) -> CoreResult<()>;
    async fn leave(&mut self) -> CoreResult<()>;

    async fn set_raise_hand(&self, _raised: bool) -> CoreResult<()> {
        Err(CoreError::UnsupportedCapability {
            backend: self.protocol_id(),
            capability: "raise_hand",
        })
    }

    async fn send_reaction(&self, _emoji: &str) -> CoreResult<()> {
        Err(CoreError::UnsupportedCapability {
            backend: self.protocol_id(),
            capability: "reactions",
        })
    }

    fn breakouts(&self) -> Option<Arc<dyn BreakoutController>> {
        None
    }

    fn presentation(&self) -> Option<Arc<dyn PresentationViewer>> {
        None
    }

    fn presentation_controller(&self) -> Option<Arc<dyn PresentationController>> {
        None
    }

    fn whiteboard(&self) -> Option<Arc<dyn WhiteboardController>> {
        None
    }

    fn moderation(&self) -> Option<Arc<dyn ModeratorController>> {
        None
    }

    fn polls(&self) -> Option<Arc<dyn PollController>> {
        None
    }

    /// Unified in-meeting command entry point that routes chat, reactions, polls, moderation,
    /// presentation, whiteboard, and breakout actions without requiring callers to manage 6
    /// separate optional controller locks.
    async fn send_command(&self, cmd: crate::command::MeetingCommand) -> CoreResult<()> {
        crate::command::dispatch_meeting_command(self, cmd).await
    }

    /// Returns a snapshot of currently known participants (used when restoring main room UI after breakouts).
    async fn participants(&self) -> Vec<ConferenceParticipant> {
        Vec::new()
    }

    /// Configures the desired WebRTC transport mode before [`Self::join`] so protocols that
    /// connect their SFU during `join()` (LiveKit Meet, MatrixRTC) can opt into
    /// [`WebRtcMediaMode::PublishOnly`] without subscribing to N×N remote video tracks.
    fn set_webrtc_media_mode(&self, _mode: WebRtcMediaMode) {}

    /// Connects a protocol-agnostic WebRTC media session (LiveKit / SFU) in the requested
    /// [`WebRtcMediaMode`], distinguishing [`WebRtcBridgeStatus::PendingMetadata`] from
    /// [`WebRtcBridgeStatus::Unsupported`].
    async fn start_webrtc_media_with_mode(
        &self,
        _mode: WebRtcMediaMode,
    ) -> CoreResult<WebRtcBridgeStatus> {
        Ok(WebRtcBridgeStatus::Unsupported)
    }

    /// Convenience wrapper starting a full-duplex WebRTC media bridge for interactive UI use.
    /// Returns `Ok(None)` when metadata is pending or the backend has no WebRTC bridge.
    async fn start_webrtc_media(&self) -> CoreResult<Option<ConferenceMediaBridge>> {
        match self
            .start_webrtc_media_with_mode(WebRtcMediaMode::FullDuplex)
            .await?
        {
            WebRtcBridgeStatus::Ready(bridge) => Ok(Some(bridge)),
            WebRtcBridgeStatus::PendingMetadata | WebRtcBridgeStatus::Unsupported => Ok(None),
        }
    }

    /// Optional type-erased controller for backends that run native media pipelines directly
    /// (downcast to `conflux_media::NativeMediaController` by the host application without
    /// coupling `conflux-core` to GStreamer or `conflux-ui` to any specific protocol crate).
    fn native_media_controller(&self) -> Option<Box<dyn std::any::Any + Send + Sync>> {
        None
    }

    /// Optional type-safe downcast hook reserved strictly for diagnostic CLI tools & tests.
    fn as_any(&self) -> Option<&dyn std::any::Any> {
        None
    }
}

/// Factory & URL matcher registered in [`ProtocolRegistry`] for each compiled-in protocol.
pub trait MeetingProvider: Send + Sync {
    fn protocol_id(&self) -> &'static str;
    fn display_name(&self) -> &'static str;
    /// Short header badge label displayed immediately on join before `ServerInfo` arrives.
    fn initial_badge(&self) -> &'static str {
        self.display_name()
    }
    /// Returns `true` when `raw_url` already carries a custom non-`scheme://` URI prefix owned
    /// by this protocol so generic URL normalization leaves it intact without prepending `https://`.
    fn owns_custom_scheme(&self, _raw_url: &str) -> bool {
        false
    }
    /// Optionally unwraps a protocol-specific launcher/wrapper URI into the underlying HTTP/HTTPS
    /// or host-bearing URL for stable host-key grouping (e.g. auto-background rules).
    fn unwrap_url_for_host_key(&self, _raw_url: &str) -> Option<String> {
        None
    }
    /// Optionally extracts an authoritative user display name embedded in a cryptographically
    /// signed join link (e.g., BBB `/bigbluebutton/api/join?fullName=...&checksum=...`).
    fn extract_signed_display_name(&self, _raw_url: &str) -> Option<String> {
        None
    }
    /// Returns `true` when `raw_url` indicates end-to-end encryption should be enabled upfront.
    fn url_requests_e2ee(&self, raw_url: &str) -> bool {
        conflux_common::has_generic_e2ee_url_flag(raw_url)
    }
    /// Appends or updates a user-entered meeting passcode on `raw_url` for this protocol.
    fn apply_passcode_to_url(&self, raw_url: &str, passcode: &str) -> String {
        conflux_common::append_passcode_query_param(raw_url, passcode)
    }
    /// Returns `true` when a protocol-specific error or denial reason string indicates the
    /// server requires a room passcode / access code / password.
    fn error_requests_passcode(&self, _err: &str) -> bool {
        false
    }
    fn capabilities(&self) -> Capabilities;
    /// Returns `0` if this provider cannot handle `url`, or `1..=100` confidence score.
    fn matches_url(&self, url: &str) -> u8;
    fn create_backend(&self) -> CoreResult<Box<dyn MeetingBackend>>;
}

pub use crate::registry::{ProtocolRegistry, redact_sdp};
pub use conflux_common::{is_sensitive_url_key, redact_url_secrets};

#[cfg(test)]
mod reaction_palette_tests {
    use super::*;

    #[test]
    fn protocol_reaction_palettes_match_official_clients() {
        assert_eq!(
            ReactionPalette::Bbb.emojis(),
            &["😃", "😐", "🙁", "👎", "👍", "👏"]
        );
        assert_eq!(
            ReactionPalette::Jitsi.emojis(),
            &["👍", "👏", "😀", "😮", "🙁", "😶"]
        );
        assert_eq!(ReactionPalette::ElementCall.emojis().len(), 17);
        assert!(ReactionPalette::None.emojis().is_empty());

        let disabled = Capabilities {
            reactions: false,
            reaction_palette: ReactionPalette::Bbb,
            ..Default::default()
        };
        assert!(disabled.reaction_emojis().is_empty());
    }
}
