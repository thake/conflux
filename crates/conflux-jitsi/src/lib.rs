//! Pure-Rust Jitsi Meet signaling (RFC 7395 XMPP-over-WebSocket, XEP-0045 MUC, XEP-0166 Jingle)
//! client and SDP bridge for Conflux.

pub mod client;
pub mod error;
pub mod jingle;
pub mod url;

pub use client::{
    JitsiBreakoutRoom, JitsiChatMessage, JitsiClient, JitsiEvent, JitsiParticipant, JitsiPoll,
    JitsiPollOption, JitsiServerConfig, JitsiState, apply_jitsi_poll_answer,
    build_colibri_receiver_constraints, parse_colibri_sender_constraints,
    parse_jitsi_breakout_rooms, parse_jitsi_new_poll, snap_jvb_height,
};
pub use error::{JitsiError, Result};
pub use jingle::{
    JITSI_LOCAL_SCREEN_MID, JingleCandidate, JingleContent, JingleSsrc, JingleSsrcGroup,
    JingleStanza, UnifiedPlanRemoteTrack, build_jingle_source_stanza, extract_sdp_section_ssrcs,
    jingle_to_sdp_offer, jingle_to_unified_plan_sdp, jingle_to_unified_plan_sdp_full,
    jingle_to_unified_plan_sdp_with_simulcast, parse_jingle_iq, sdp_answer_to_jingle_accept,
};
pub use url::JitsiMeetingUrl;
