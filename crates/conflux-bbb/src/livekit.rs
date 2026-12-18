//! Re-exports of Conflux's pure-Rust LiveKit RTC signaling client (`conflux-livekit`)
//! used by BigBlueButton 3.0+/4.0's embedded LiveKit media transport.

pub use conflux_livekit::{
    LiveKitClient as BbbLiveKitClient, LiveKitError, LiveKitEvent, LiveKitIceServer,
    LiveKitJoinInfo, LiveKitParticipant, LiveKitParticipantState, LiveKitTarget, LiveKitTrackInfo,
    LiveKitTrackKind, LiveKitTrackSource,
};
