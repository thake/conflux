//! Pure-Rust LiveKit RTC signaling client, URL parser, and mock server for Conflux.
//!
//! Shared by both standalone LiveKit Meet rooms (`conflux-core::livekit_backend`),
//! MatrixRTC / Element Call (`conflux-core::matrix_backend`), and BigBlueButton 3.0+/4.0's
//! embedded LiveKit media transport (`conflux-bbb`).
//!
//! # Protocol Invariants
//! - **Codec agreement (`AddTrackRequest` vs SDP):** `AddTrackRequest` advertises
//!   `SimulcastCodec { codec: "vp8", .. }`; therefore `conflux-core::livekit_session` MUST pass
//!   `WebRtcVideoCodecPolicy::PreferVp8` so the published SDP offer puts VP8 first and matches
//!   what LiveKit SFU binds for simulcast layers.
//! - **Metadata grant check:** Only send `UpdateParticipantMetadata` when the `JoinResponse`
//!   JWT permission grants `can_update_own_metadata`; otherwise LiveKit logs a permission error.
//! - **Explicit subscription (`auto_subscribe=false`):** Connect with `auto_subscribe=0` (matching
//!   `livekit-client` JS SDK) and emit explicit `UpdateSubscription` requests per remote track.
//! - **Track fields & CIDs:** Set `disable_red: true` on video tracks, use standard UUIDv4 client
//!   track IDs (`cid`), and include JS SDK query parameters (`sdk=js`, `version=...`, `protocol=15`)
//!   with Chrome browser headers from `conflux-common`.

pub mod backend;
pub mod client;
pub mod error;
#[cfg(any(test, feature = "mock-server"))]
pub mod mock_server;
pub mod session;
pub mod url;

pub use backend::{LiveKitBackend, LiveKitProvider, livekit_capabilities};
pub use session::LiveKitSession;

pub use client::{
    LiveKitClient, LiveKitDataMessage, LiveKitEvent, LiveKitIceServer, LiveKitJoinInfo,
    LiveKitParticipant, LiveKitParticipantState, LiveKitSimulcastLayer, LiveKitTarget,
    LiveKitTrackInfo, LiveKitTrackKind, LiveKitTrackSettings, LiveKitTrackSource,
    LiveKitVideoQuality, decode_livekit_data_packet, encode_livekit_chat_packet,
    encode_livekit_user_packet,
};
pub use error::{LiveKitError, Result};
#[cfg(any(test, feature = "mock-server"))]
pub use mock_server::{LiveKitMockConfig, LiveKitMockServer, start_livekit_mock_server};
pub use url::LiveKitMeetingUrl;
