//! Protocol-agnostic conferencing traits, unified command dispatch, and reconnect resilience
//! primitives shared across all Conflux protocol adapters, `conflux-ui`, and `conflux-cli`.
//!
//! # Architectural Invariants
//! - **Zero protocol-crate dependencies:** `conflux-core` defines ONLY the abstract contracts
//!   ([`protocol`]), unified commands ([`command`]), and generic WebRTC resilience helpers
//!   ([`resilience`]). Every protocol crate (`conflux-{sfb,bbb,livekit,cms,jitsi,matrix}`)
//!   depends downward on `conflux-core` and implements [`MeetingProvider`] + [`MeetingBackend`].
//! - **Zero GStreamer / GPU / GTK4 dependencies:** Depends solely on `conflux-common` and
//!   pure-Rust `conflux-rtc`.
//! - **Capability-driven contract:** Backends report accurate [`Capabilities`] (screenshare,
//!   polls, breakouts, raise hand, reactions, whiteboard) and update them dynamically on role or
//!   permission changes so the UI enforces server permissions without protocol-specific branching.

pub mod command;
pub mod protocol;
pub mod registry;
pub mod resilience;

pub use command::MeetingCommand;
pub use protocol::{
    BackendProbeReport, BreakoutController, BreakoutJoinTarget, BreakoutParticipant, BreakoutRoom,
    Capabilities, ConferenceChatMessage, ConferenceEvent, ConferenceMediaBridge,
    ConferenceParticipant, ConferencePoll, ConferenceRole, ConferenceState, CoreError, CoreResult,
    CreateBreakoutRoomsRequest, MeetingBackend, MeetingProvider, ModeratorController,
    PollController, PollOption, PresentationController, PresentationSlide, PresentationViewer,
    ProtocolRegistry, ReactionPalette, ScreenAudioMode, SlideImageBytes,
    WEBRTC_CMD_CHANNEL_CAPACITY, WebRtcBridgeStatus, WebRtcMediaCommand, WebRtcMediaMode,
    WhiteboardColor, WhiteboardController, WhiteboardShape, WhiteboardShapeKind,
};
