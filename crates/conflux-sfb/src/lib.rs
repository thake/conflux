//! Skype for Business Server 2019 (UCWA 2.0, AVMCU SRTP, `[MS-TURN]`, VBSS/RDP sharing) client.
//!
//! # Protocol Invariants
//! - **Proprietary `[MS-TURN]` (`turn.rs`):** SfB 2019 Edge servers speak Microsoft's `[MS-TURN]`
//!   (MRAS token auth, `MS-VERSION`, pseudo-TLS TCP framing), NOT standard RFC 5766/8656 WebRTC
//!   TURN (which lives in `conflux-media::turn`). Keep the two implementations strictly separate.
//! - **Multiplexed gallery video SDP:** SfB 2019 AVMCU negotiates multiple `m=video` sections with
//!   explicit `recvonly` / MSI source labels; preserve section ordering and rejected (`port 0`)
//!   sections verbatim when answering or re-inviting.
//! - **Application sharing (RDP over SRTP X-DATA):** Desktop sharing runs over ICE-TCP + RFC 3711
//!   SRTP carrying `X-DATA` RDP PDUs (`srtp_xdata.rs`), completely independent of WebRTC video.
//! - **UCWA 2.0 event channel:** Always advance the `p-next` URL sequentially and redact
//!   `MsRtcOAuth` / bearer tokens in diagnostic logs.

pub mod backend;
pub mod client;
pub mod conference;
pub mod error;
pub mod ice;
pub mod launcher;
#[cfg(feature = "media")]
pub mod media_bridge;
pub mod media_negotiation;
#[cfg(feature = "media")]
pub mod media_session;
pub mod meeting_url;
#[cfg(feature = "media")]
pub mod native_media;
pub mod nice_ice;
pub mod srtp_xdata;
pub mod stun;
pub mod turn;
pub mod ucwa;

pub use backend::{
    SfbBackend, SfbProvider, sfb_capabilities, sfb_capabilities_for_role, sfb_client_from_backend,
};
#[cfg(feature = "media")]
pub use media_bridge::{
    AudioBridgeEndpoint, AvBridgeResult, ParsedAvAnswerMedia, ParsedVideoAnswerMedia,
    SharerFrameSource, VbssBridgeResult, VideoBridgeEndpoint, activate_av_bridges,
    activate_vbss_bridge, parse_av_answer_media, parse_vbss_answer_media, renegotiate_av_video,
    renegotiate_av_video_rw, run_appsharing_session, start_av_negotiation, start_av_negotiation_rw,
    start_vbss_negotiation_rw,
};
#[cfg(feature = "media")]
pub use media_session::{SfbMediaSession, SharerFrameSlot};
#[cfg(feature = "media")]
pub use native_media::SfbNativeMediaSession;

pub use client::{AppSharingOffer, MeetingClient, ProbeReport, SfbModerationHandle};
pub use conference::{ChatMessage, MeetingEvent, MeetingState, Participant, ParticipantRole};
pub use error::{Result, SfbError};
pub use ice::{IceSrtpBridge, spawn_ice_srtp_bridge, spawn_ice_tcp_srtp_bridge};
pub use launcher::JoinLauncherInfo;
pub use media_negotiation::{
    AppSharingRole, IceCandidate, MediaModality, MediaNegotiationRequest, MediaNegotiationResponse,
    MediaPolicies, MediaRelayAccessToken, MediaRelayEndpoint, ParsedSdpAnswer,
    ParsedSdpMediaSection, SrtpKeyMaterial, TurnCredentials, build_application_sharing_sdp_offer,
    build_audio_sdp_offer, build_video_sdp_offer, parse_sdp_answer, parse_sdp_sections,
};
pub use meeting_url::MeetingUrl;
pub use nice_ice::NiceIceSession;
pub use srtp_xdata::{
    AppSharingXDataTransport, SrtpSession, accept_appsharing_xdata, connect_appsharing_xdata,
};
pub use turn::{
    MsTurnTcpBridge, TurnAllocation, TurnTransport, TurnUdpBridge, allocate_mras_turn,
    allocate_turn_pseudo_tls, allocate_turn_udp, spawn_ms_turn_tcp_srtp_bridge,
    spawn_turn_udp_bridge,
};
pub use ucwa::{AnonymousSession, OAuthChallenge};
