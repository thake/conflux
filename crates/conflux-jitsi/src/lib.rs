//! Pure-Rust Jitsi Meet signaling (RFC 7395 XMPP-over-WebSocket, XEP-0045 MUC, XEP-0166 Jingle)
//! client and SDP bridge for Conflux.

pub mod client;
pub mod error;
pub mod jingle;
pub mod url;

pub use client::{
    JitsiChatMessage, JitsiClient, JitsiEvent, JitsiParticipant, JitsiServerConfig, JitsiState,
    build_colibri_receiver_constraints, parse_colibri_sender_constraints, snap_jvb_height,
};
pub use error::{JitsiError, Result};
pub use jingle::{
    JingleCandidate, JingleContent, JingleSsrc, JingleSsrcGroup, JingleStanza,
    UnifiedPlanRemoteTrack, jingle_to_sdp_offer, jingle_to_unified_plan_sdp,
    jingle_to_unified_plan_sdp_with_simulcast, parse_jingle_iq, sdp_answer_to_jingle_accept,
};
pub use url::JitsiMeetingUrl;
