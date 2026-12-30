use jiff::Timestamp;
use serde::{Deserialize, Serialize};

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub enum MeetingState {
    Disconnected,
    Resolving,
    Joining,
    InLobby { message: String },
    Connected,
    Denied { reason: String },
    Left,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
pub enum ParticipantRole {
    Organizer,
    Presenter,
    Attendee,
    Guest,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct Participant {
    pub id: String,
    pub display_name: String,
    pub role: ParticipantRole,
    pub in_lobby: bool,
    pub audio_muted: bool,
    pub video_active: bool,
    pub screen_sharing: bool,
    /// `[MS-RTP]` Media Source ID (MSI) advertised by UCWA `participantVideo` for
    /// targeted Gallery View VSR subscriptions.
    #[serde(default)]
    pub video_msi: Option<u32>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct ChatMessage {
    pub id: String,
    pub sender_id: String,
    pub sender_name: String,
    pub text: String,
    pub timestamp: Timestamp,
    pub is_self: bool,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub enum MeetingEvent {
    StateChanged(MeetingState),
    ParticipantJoined(Participant),
    ParticipantUpdated(Participant),
    ParticipantLeft {
        participant_id: String,
    },
    /// Authoritative local participant href and conference role discovered from UCWA events.
    LocalParticipantUpdated {
        participant_id: String,
        role: ParticipantRole,
    },
    ParticipantVideoChanged {
        participant_id: String,
        display_name: Option<String>,
        video_msi: Option<u32>,
        active: bool,
    },
    ParticipantAudioChanged {
        participant_id: String,
        audio_muted: bool,
    },
    LocalAudioMuted(bool),
    ChatReceived(ChatMessage),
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
    ScreenShareFailed {
        reason: String,
    },
    MediaSessionReady {
        mras_relays: Vec<String>,
        remote_ip: Option<String>,
        remote_audio_port: Option<u16>,
        vbss_enabled: bool,
    },
    AudioVideoNegotiated {
        sdp_answer: String,
    },
    ApplicationSharingNegotiated {
        sdp_answer: String,
    },
    Error(String),
}
