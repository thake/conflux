//! BigBlueButton 3.0+ protocol client for Conflux.
//!
//! Uses BBB 3.0's modern GraphQL-over-WebSocket (`graphql-transport-ws` / Hasura) signaling
//! for waiting room, roster, chat, typing, read-only presentation slides + `tldraw` v2 whiteboard
//! annotations, and full breakout room lifecycle & moderator controls.

pub mod client;
pub mod error;
pub mod livekit;
pub mod mock_server;
pub mod sfu;
pub mod url;
pub mod version;
pub mod whiteboard;

pub use client::{
    BbbBreakoutParticipant, BbbBreakoutRoom, BbbCameraProfile, BbbCameraQualityPolicy,
    BbbCameraQualityThreshold, BbbChatMessage, BbbClient, BbbCreateBreakoutRoomsRequest, BbbEvent,
    BbbParticipant, BbbPoll, BbbPollOption, BbbPresentationSlide, BbbProbeInfo, BbbRole, BbbState,
    MAX_SEEN_CHAT_IDS, MAX_WHITEBOARD_SHAPES, SlideImageBytes,
};
pub use error::{BbbError, Result};
pub use livekit::{
    BbbLiveKitClient, LiveKitEvent, LiveKitIceServer, LiveKitJoinInfo, LiveKitParticipant,
    LiveKitTarget, LiveKitTrackInfo, LiveKitTrackKind, LiveKitTrackSource,
};
pub use mock_server::{
    BbbMockConfig, BbbMockServerMode, RunningBbbMockServer, start_bbb_mock_server,
};
pub use sfu::{BbbSfuClient, SfuEvent, SfuMediaType, SfuRole, SfuScreenshareParams};
pub use url::BbbMeetingUrl;
pub use version::{BbbGeneration, BbbMediaBridge, BbbMediaBridges, BbbServerVersion};
pub use whiteboard::{
    BbbColor, BbbWhiteboardShape, BbbWhiteboardShapeKind, encode_tldraw_annotation,
};
