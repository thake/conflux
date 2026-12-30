use super::*;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum LiveKitTarget {
    Publisher,
    Subscriber,
}

impl LiveKitTarget {
    pub(super) fn to_proto(self) -> i32 {
        match self {
            Self::Publisher => lk::SignalTarget::Publisher as i32,
            Self::Subscriber => lk::SignalTarget::Subscriber as i32,
        }
    }

    pub(super) fn from_proto(raw: i32) -> Self {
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
    pub(super) fn to_proto(self) -> i32 {
        match self {
            Self::Audio => lk::TrackType::Audio as i32,
            Self::Video => lk::TrackType::Video as i32,
            Self::Data => lk::TrackType::Data as i32,
        }
    }

    pub(super) fn from_proto(raw: i32) -> Self {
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
    pub(super) fn to_proto(self) -> i32 {
        match self {
            Self::Microphone => lk::TrackSource::Microphone as i32,
            Self::Camera => lk::TrackSource::Camera as i32,
            Self::ScreenShare => lk::TrackSource::ScreenShare as i32,
            Self::ScreenShareAudio => lk::TrackSource::ScreenShareAudio as i32,
            Self::Unknown => lk::TrackSource::Unknown as i32,
        }
    }

    pub(super) fn from_proto(raw: i32) -> Self {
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
    pub can_publish: Option<bool>,
    pub can_publish_data: Option<bool>,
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
    pub can_publish: bool,
    pub can_publish_data: bool,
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

pub(super) type PendingTracks = Arc<Mutex<HashMap<String, oneshot::Sender<LiveKitTrackInfo>>>>;
