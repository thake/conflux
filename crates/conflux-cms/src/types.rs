use base64::Engine;
use jiff::Timestamp;
use serde::{Deserialize, Serialize};

/// Decoded CMS Web Bridge 3 server configuration returned by `GET /api/configuration` (base64 JSON).
#[derive(Debug, Clone, Default, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct CmsConfiguration {
    #[serde(default)]
    pub server_version: Option<String>,
    #[serde(default)]
    pub guest_access: Option<bool>,
    #[serde(default)]
    pub brand_title: Option<String>,
}

/// TURN relay server entry returned inside `POST /api/join`.
#[derive(Clone, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct CmsTurnServer {
    pub address: String,
    #[serde(default)]
    pub udp_port: Option<u16>,
    #[serde(default)]
    pub tcp_port: Option<u16>,
    #[serde(default)]
    pub tls_port: Option<u16>,
    #[serde(default)]
    pub tls: Option<bool>,
    #[serde(default)]
    pub username: String,
    #[serde(default)]
    pub password: String,
}

impl std::fmt::Debug for CmsTurnServer {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("CmsTurnServer")
            .field("address", &self.address)
            .field("udp_port", &self.udp_port)
            .field("tcp_port", &self.tcp_port)
            .field("username", &self.username)
            .field(
                "password",
                &if self.password.is_empty() {
                    ""
                } else {
                    "[REDACTED]"
                },
            )
            .finish()
    }
}

/// Claims extracted from the CMS call JWT payload.
#[derive(Debug, Clone, Default, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct CmsJwtClaims {
    #[serde(default)]
    pub participant_guid: String,
    #[serde(default)]
    pub call_guid: String,
    #[serde(default)]
    pub name: String,
    #[serde(default, alias = "sub")]
    pub username: String,
    #[serde(default)]
    pub exp: i64,
}

impl CmsJwtClaims {
    /// Decodes the unverified middle JSON payload segment of a JWT (`header.payload.sig`).
    pub fn decode_unverified(jwt: &str) -> Self {
        let Some(payload_b64) = jwt.split('.').nth(1) else {
            return Self::default();
        };
        let decoded = base64::engine::general_purpose::URL_SAFE_NO_PAD
            .decode(payload_b64)
            .or_else(|_| base64::engine::general_purpose::URL_SAFE.decode(payload_b64));
        match decoded {
            Ok(bytes) => serde_json::from_slice(&bytes).unwrap_or_default(),
            Err(_) => Self::default(),
        }
    }
}

/// Response from `POST /api/join`.
#[derive(Clone, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct CmsJoinResponse {
    pub jwt: String,
    #[serde(default)]
    pub turn_servers: Vec<CmsTurnServer>,
}

impl std::fmt::Debug for CmsJoinResponse {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("CmsJoinResponse")
            .field("jwt", &"[REDACTED]")
            .field("turn_servers", &self.turn_servers)
            .finish()
    }
}

/// CMS Web Bridge 3 media stream purpose (`Main` audio/camera vs `Extended` presentation).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
pub enum CmsStreamPurpose {
    Main,
    Extended,
}

/// Stream entry sent by the client in `POST /api/call/description/offer`.
#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct CmsOfferStream {
    pub purpose: CmsStreamPurpose,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub audio_stream_identifier: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub video_stream_identifier: Option<String>,
}

/// ICE candidate object serialized in `POST /api/call/description/offer` and `/candidates`.
#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct CmsIceCandidate {
    pub candidate: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub sdp_mid: Option<String>,
    #[serde(rename = "sdpMLineIndex", skip_serializing_if = "Option::is_none")]
    pub sdp_mline_index: Option<u16>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub username_fragment: Option<String>,
}

/// Stream advertisement pushed by CMS via `POST /api/call/streams/advertisement`.
#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct CmsStreamAdvertisement {
    pub purpose: CmsStreamPurpose,
    #[serde(default)]
    pub audio_stream_identifier: Option<String>,
    #[serde(default)]
    pub video_stream_identifier: Option<String>,
    #[serde(default)]
    pub layouts: Vec<String>,
    #[serde(default)]
    pub source_width: Option<u32>,
    #[serde(default)]
    pub source_height: Option<u32>,
}

/// Stream selection sent by client via `POST /api/call/streams/selection`.
///
/// Field order and `no_go` snake_case key match Cisco Meeting Server Web Bridge 3 SPA.
#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct CmsStreamSelection {
    pub audio: bool,
    #[serde(default = "default_bg_colour")]
    pub background_colour: String,
    pub height: u32,
    pub layout: String,
    pub purpose: CmsStreamPurpose,
    pub video: bool,
    pub width: u32,
    #[serde(rename = "no_go", alias = "noGo", default)]
    pub no_go: Vec<serde_json::Value>,
}

/// Stream size hint sent by client via `POST /api/call/streams/size_hint`.
///
/// Field order and `no_go` snake_case key match Cisco Meeting Server Web Bridge 3 SPA.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct CmsStreamSizeHint {
    pub purpose: CmsStreamPurpose,
    pub width: u32,
    pub height: u32,
    #[serde(rename = "no_go", alias = "noGo", default)]
    pub no_go: Vec<serde_json::Value>,
}

fn default_bg_colour() -> String {
    "F2F4F5".to_string()
}

/// Participant representation from `PUT /api/call/participants/{guid}`.
#[derive(Debug, Clone, Default, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct CmsParticipant {
    #[serde(default)]
    pub guid: String,
    #[serde(default)]
    pub display_name: String,
    #[serde(default)]
    pub uri: String,
    #[serde(default)]
    pub audio_muted: bool,
    #[serde(default)]
    pub audio_blocked: bool,
    #[serde(default)]
    pub video_blocked: bool,
    #[serde(default)]
    pub audio_only: bool,
    #[serde(default)]
    pub speaking: bool,
    #[serde(default)]
    pub sharing: bool,
    #[serde(default)]
    pub awaiting_activation: bool,
    #[serde(default)]
    pub guest: Option<bool>,
    #[serde(default)]
    pub is_host: bool,
    #[serde(default)]
    pub can_mute_others: bool,
    #[serde(default)]
    pub can_remove_others: bool,
    #[serde(default)]
    pub can_admit_others: bool,
    #[serde(default)]
    pub is_important: bool,
    #[serde(default)]
    pub hand_status: String,
    #[serde(default)]
    pub state: String,
}

impl CmsParticipant {
    pub fn hand_raised(&self) -> bool {
        self.hand_status.eq_ignore_ascii_case("raised")
    }

    /// Returns `true` when this participant holds CMS host/moderator privileges
    /// (authenticated non-guest member or explicit host/moderation permission flags).
    pub fn has_host_privileges(&self) -> bool {
        self.guest == Some(false)
            || self.is_host
            || self.can_mute_others
            || self.can_remove_others
            || self.can_admit_others
    }
}

/// Chat message from `PUT /api/call/messageBoard/{guid}` or `/directedmessage/{guid}`.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct CmsChatMessage {
    pub message_guid: String,
    pub participant_guid: String,
    pub username: String,
    pub display_name: String,
    pub body: String,
    pub timestamp: Timestamp,
    pub is_direct: bool,
}

/// Call-level metadata from `PUT /api/call/info/`.
#[derive(Debug, Clone, Default, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct CmsCallInfo {
    #[serde(default)]
    pub name: Option<String>,
    #[serde(default)]
    pub locked: bool,
    #[serde(default)]
    pub recording_active: bool,
    #[serde(default)]
    pub streaming_active: bool,
}

/// High-level CMS Web Bridge 3 connection state.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum CmsSessionState {
    Connecting,
    InLobby,
    Connected,
    Reconnecting,
    Disconnected { reason: Option<String> },
}

/// Events emitted by [`crate::CmsClient`] to higher layers (`conflux-core`).
#[derive(Clone)]
pub enum CmsEvent {
    StateChanged(CmsSessionState),
    RemoteSdpAnswer {
        sdp: String,
    },
    StreamsAdvertised {
        streams: Vec<CmsStreamAdvertisement>,
    },
    /// Server updated the active stream selection (e.g. stopping Extended screen share).
    ServerStreamSelection {
        extended_video_active: bool,
    },
    ParticipantUpsert(CmsParticipant),
    ParticipantRemoved {
        guid: String,
    },
    ChatMessage(CmsChatMessage),
    RemoteMediaBlocked {
        audio_blocked: bool,
        video_blocked: bool,
        awaiting_activation: bool,
    },
    CallInfoUpdated(CmsCallInfo),
    SessionEnded {
        reason: Option<String>,
    },
    CallMove {
        jwt: String,
    },
    /// Signaling WebSocket recovered after a transient drop, call move, or full JWT rejoin.
    Reconnected {
        call_moved: bool,
        rejoined: bool,
    },
}

impl std::fmt::Debug for CmsEvent {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            Self::StateChanged(s) => f.debug_tuple("StateChanged").field(s).finish(),
            Self::RemoteSdpAnswer { sdp } => f
                .debug_struct("RemoteSdpAnswer")
                .field("sdp_len", &sdp.len())
                .finish(),
            Self::StreamsAdvertised { streams } => f
                .debug_struct("StreamsAdvertised")
                .field("streams", streams)
                .finish(),
            Self::ServerStreamSelection {
                extended_video_active,
            } => f
                .debug_struct("ServerStreamSelection")
                .field("extended_video_active", extended_video_active)
                .finish(),
            Self::ParticipantUpsert(p) => f.debug_tuple("ParticipantUpsert").field(p).finish(),
            Self::ParticipantRemoved { guid } => f
                .debug_struct("ParticipantRemoved")
                .field("guid", guid)
                .finish(),
            Self::ChatMessage(m) => f.debug_tuple("ChatMessage").field(m).finish(),
            Self::RemoteMediaBlocked {
                audio_blocked,
                video_blocked,
                awaiting_activation,
            } => f
                .debug_struct("RemoteMediaBlocked")
                .field("audio_blocked", audio_blocked)
                .field("video_blocked", video_blocked)
                .field("awaiting_activation", awaiting_activation)
                .finish(),
            Self::CallInfoUpdated(i) => f.debug_tuple("CallInfoUpdated").field(i).finish(),
            Self::SessionEnded { reason } => f
                .debug_struct("SessionEnded")
                .field("reason", reason)
                .finish(),
            Self::CallMove { .. } => f
                .debug_struct("CallMove")
                .field("jwt", &"[REDACTED]")
                .finish(),
            Self::Reconnected {
                call_moved,
                rejoined,
            } => f
                .debug_struct("Reconnected")
                .field("call_moved", call_moved)
                .field("rejoined", rejoined)
                .finish(),
        }
    }
}
