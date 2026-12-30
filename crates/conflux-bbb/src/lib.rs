//! BigBlueButton 3.0+ protocol client for Conflux.
//!
//! Uses BBB 3.0's modern GraphQL-over-WebSocket (`graphql-transport-ws` / Hasura) signaling
//! for waiting room, roster, chat, typing, read-only presentation slides + `tldraw` v2 whiteboard
//! annotations, and full breakout room lifecycle & moderator controls.
//!
//! # Protocol Invariants
//! - **BBB 3.0 SFU vs BBB 4.0 LiveKit:** Auto-detected via `GET /bigbluebutton/api/enter` bridge
//!   metadata + `HEAD /livekit` probe. BBB 3.0 uses `bbb-webrtc-sfu` (`sfu.rs`); BBB 4.0 routes
//!   media through embedded LiveKit (`livekit.rs` → `conflux-livekit`).
//! - **`ConnStatusWithTraceLog` (`connectionAliveAt` required):** Hasura rejects or records null
//!   trace timestamps if `updateConnectionAliveAt` is called with null or omitted; always include
//!   a valid client timestamp and schedule the next 10s heartbeat *after* mutation completion to
//!   measure true application RTT.
//! - **Initial chat & `chatSetLastSeen`:** Debounce `chatSetLastSeen` updates and subscribe to
//!   `ConnStatusWithTraceLog` right after GraphQL `connection_ack` so server telemetry matches
//!   the official BBB HTML5 client.
//! - **LiveKit `subscriber_primary` ordering (BBB 4.0):** Wait for LiveKit subscriber ICE/DTLS
//!   `ACTIVE` before publishing local camera/mic tracks to avoid race drops on strict SFUs.
//! - **TURN discovery & browser headers:** Fetch `/bigbluebutton/api/stuns?sessionToken=...` with
//!   `Referer: <origin>/html5client/` and share Chrome `User-Agent` / `Accept-Language` via
//!   `conflux-common`. No custom client tokens are ever sent on the wire.

pub mod backend;
pub mod client;
pub mod error;
pub mod livekit;
#[cfg(any(test, feature = "mock-server"))]
pub mod mock_server;
pub mod sfu;
pub mod url;
pub mod version;
pub mod whiteboard;

pub use backend::{
    BbbBackend, BbbLiveKitSession, BbbMediaTransport, BbbProvider, bbb_capabilities,
    bbb_capabilities_for_roles,
};

pub use client::{
    BbbBreakoutParticipant, BbbBreakoutRoom, BbbCameraProfile, BbbCameraQualityPolicy,
    BbbCameraQualityThreshold, BbbChatMessage, BbbClient, BbbCreateBreakoutRoomsRequest, BbbEvent,
    BbbParticipant, BbbPoll, BbbPollOption, BbbPresentationSlide, BbbProbeInfo, BbbRole, BbbState,
    MAX_PRESENTATION_UPLOAD_BYTES, MAX_SEEN_CHAT_IDS, MAX_WHITEBOARD_SHAPES, SlideImageBytes,
};
pub use error::{BbbError, Result};
pub use livekit::{
    BbbLiveKitClient, LiveKitEvent, LiveKitIceServer, LiveKitJoinInfo, LiveKitParticipant,
    LiveKitTarget, LiveKitTrackInfo, LiveKitTrackKind, LiveKitTrackSource,
};
#[cfg(any(test, feature = "mock-server"))]
pub use mock_server::{
    BbbMockConfig, BbbMockServerMode, RunningBbbMockServer, start_bbb_mock_server,
};
pub use sfu::{BbbSfuClient, SfuEvent, SfuMediaType, SfuRole, SfuScreenshareParams};
pub use url::BbbMeetingUrl;
pub use version::{BbbGeneration, BbbMediaBridge, BbbMediaBridges, BbbServerVersion};
pub use whiteboard::{
    BbbColor, BbbWhiteboardShape, BbbWhiteboardShapeKind, encode_tldraw_annotation,
};
