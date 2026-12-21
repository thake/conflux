//! Pure-Rust Jitsi Meet signaling (RFC 7395 XMPP-over-WebSocket, XEP-0045 MUC, XEP-0166 Jingle)
//! client and SDP bridge for Conflux.

pub mod client;
pub mod error;
pub mod jingle;
pub mod url;

pub use client::{
    JitsiChatMessage, JitsiClient, JitsiEvent, JitsiParticipant, JitsiServerConfig, JitsiState,
};
pub use error::{JitsiError, Result};
pub use jingle::{
    JingleCandidate, JingleContent, JingleSsrc, JingleSsrcGroup, JingleStanza,
    UnifiedPlanRemoteTrack, jingle_to_sdp_offer, jingle_to_unified_plan_sdp, parse_jingle_iq,
    sdp_answer_to_jingle_accept,
};
pub use url::JitsiMeetingUrl;
