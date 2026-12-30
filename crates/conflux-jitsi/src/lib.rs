//! Pure-Rust Jitsi Meet signaling (RFC 7395 XMPP-over-WebSocket, XEP-0045 MUC, XEP-0166 Jingle)
//! client and SDP bridge for Conflux.
//!
//! # Protocol Invariants
//! - **Jicofo `json-encoded-sources` requirement:** Jicofo's `JingleSessionKt.toContents` omits
//!   `<content name="data">` (Colibri SCTP) unless our XEP-0115 `disco#info` advertises
//!   `http://jitsi.org/json-encoded-sources`. Always include it alongside canonical URIs
//!   `https://jitsi.org/meet/e2ee` and `http://jitsi.org/visitors-1`, and compute the SHA-1 `ver`
//!   hash dynamically over the sorted feature list.
//! - **DTLS role (`actpass` → `passive`):** Rewrite Jicofo's `a=setup:actpass` to `a=setup:passive`
//!   in the synthesized remote SDP offer so `str0m` negotiates `a=setup:active` and initiates the
//!   DTLS + SCTP association that JVB expects.
//! - **Colibri data channel label:** Open the SCTP data channel as `"JVB data channel"` via
//!   answerer DCEP (`create_data_channel`) so JVB routes Colibri JSON constraints & stats.
//! - **Endpoint ID & SSRC group ordering:** Use the bare MUC resource (8-hex Jitsi endpoint ID)
//!   as the source `name`/`msid` prefix and emit SSRC groups in JVB's canonical
//!   `[FID, SIM, FID, FID]` order when publishing 3-layer simulcast with RTX.
//! - **Browser headers:** Share Chrome `User-Agent`, `Accept-Language`, and derived `Origin`
//!   from `conflux-common` across HTTP (`config.js`) and XMPP/Colibri WebSockets.

pub mod backend;
pub mod client;
pub mod error;
pub mod jingle;
pub mod url;

pub use backend::{JitsiBackend, JitsiProvider, jitsi_capabilities};

pub use client::{
    JitsiBreakoutRoom, JitsiChatMessage, JitsiClient, JitsiEvent, JitsiParticipant, JitsiPoll,
    JitsiPollOption, JitsiServerConfig, JitsiState, apply_jitsi_poll_answer,
    build_colibri_receiver_constraints, parse_colibri_dominant_speaker,
    parse_colibri_sender_constraints, parse_jitsi_breakout_rooms, parse_jitsi_new_poll,
    snap_jvb_height,
};
pub use error::{JitsiError, Result};
pub use jingle::{
    JITSI_LOCAL_SCREEN_MID, JingleCandidate, JingleContent, JingleSsrc, JingleSsrcGroup,
    JingleStanza, UnifiedPlanRemoteTrack, build_jingle_source_stanza, extract_sdp_section_ssrcs,
    jingle_to_sdp_offer, jingle_to_unified_plan_sdp, jingle_to_unified_plan_sdp_full,
    jingle_to_unified_plan_sdp_with_simulcast, parse_jingle_iq, sdp_answer_to_jingle_accept,
};
pub use url::JitsiMeetingUrl;
