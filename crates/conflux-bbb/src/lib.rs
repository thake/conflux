//! BigBlueButton 3.0+ protocol client for Conflux.
//!
//! Uses BBB 3.0's modern GraphQL-over-WebSocket (`graphql-transport-ws` / Hasura) signaling
//! for waiting room, roster, chat, typing, read-only presentation slides + `tldraw` v2 whiteboard
//! annotations, and full breakout room lifecycle & moderator controls.

pub mod client;
pub mod error;
pub mod mock_server;
pub mod sfu;
pub mod url;
pub mod whiteboard;

pub use client::{
    BbbBreakoutParticipant, BbbBreakoutRoom, BbbChatMessage, BbbClient,
    BbbCreateBreakoutRoomsRequest, BbbEvent, BbbParticipant, BbbPresentationSlide, BbbProbeInfo,
    BbbRole, BbbState,
};
pub use error::{BbbError, Result};
pub use mock_server::{start_bbb_mock_server, BbbMockConfig, RunningBbbMockServer};
pub use sfu::{BbbSfuClient, SfuEvent, SfuMediaType, SfuRole};
pub use url::BbbMeetingUrl;
pub use whiteboard::{BbbColor, BbbWhiteboardShape, BbbWhiteboardShapeKind};
