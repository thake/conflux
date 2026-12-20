//! Pure-Rust LiveKit RTC signaling client, URL parser, and mock server for Conflux.
//!
//! Shared by both standalone LiveKit Meet rooms (`conflux-core::livekit_backend`) and
//! BigBlueButton 3.0+/4.0's embedded LiveKit media transport (`conflux-bbb`).

pub mod client;
pub mod error;
pub mod mock_server;
pub mod url;

pub use client::{
    LiveKitClient, LiveKitEvent, LiveKitIceServer, LiveKitJoinInfo, LiveKitParticipant,
    LiveKitParticipantState, LiveKitSimulcastLayer, LiveKitTarget, LiveKitTrackInfo,
    LiveKitTrackKind, LiveKitTrackSettings, LiveKitTrackSource, LiveKitVideoQuality,
};
pub use error::{LiveKitError, Result};
pub use mock_server::{LiveKitMockConfig, LiveKitMockServer, start_livekit_mock_server};
pub use url::LiveKitMeetingUrl;
