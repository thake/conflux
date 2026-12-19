//! Pure-Rust Cisco Meeting Server (CMS) Web Bridge 3 protocol client and local mock server.
//!
//! Implements the real CMS Web Bridge 3 REST + HTTP-over-WebSocket (`/websockify/`) wire
//! protocol:
//! - URL parsing for `/invited.sf?id=...&secret=...`, `/<locale>/meeting/<id>?passcode=...`,
//!   `/meeting/<id>`, SIP URI paths, and `cms://` aliases
//! - Server configuration probing (`GET /api/configuration`) and session cookie priming (`GET /`)
//! - Guest meeting join (`POST /api/join`) returning a call JWT + TURN server configuration
//! - HTTP-over-WebSocket JSON-RPC signaling (`wss://<host>/websockify/`) with automatic 200 OK
//!   acknowledgements for server-initiated pushes
//! - Unified Plan WebRTC SDP offer/answer & Trickle ICE exchange, stream advertisement/selection,
//!   participant roster, public & direct chat, raise/lower hand, waiting-room (lobby) status,
//!   and call-move / session-end handling.

pub mod client;
pub mod error;
pub mod mock_server;
pub mod types;
pub mod url;

pub use client::{CmsClient, CmsProbeInfo};
pub use error::{CmsError, Result};
pub use mock_server::{MockCmsConfig, MockCmsServer};
pub use types::{
    CmsCallInfo, CmsChatMessage, CmsConfiguration, CmsEvent, CmsIceCandidate, CmsJoinResponse,
    CmsJwtClaims, CmsOfferStream, CmsParticipant, CmsSessionState, CmsStreamAdvertisement,
    CmsStreamPurpose, CmsStreamSelection, CmsTurnServer,
};
pub use url::CmsMeetingUrl;
