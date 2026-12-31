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
//!
//! # Protocol Invariants
//! - **Cookie priming before join:** Always issue `GET /` with the shared cookie store before
//!   `POST /api/join` so Web Bridge 3 CSRF/session cookies are populated.
//! - **Server push ACKs:** Every server-initiated HTTP-over-WebSocket request on `/websockify/`
//!   must be answered with a `200 OK` frame promptly or CMS will tear down the signaling socket.
//! - **Subscription ordering:** Subscribe to `CmsClient::subscribe()` *before* establishing the
//!   WebRTC peer (`establish_cms_webrtc_peer`) so startup stream advertisements are never missed.
//! - **Secret redaction & headers:** Redact `secret`/`passcode` query parameters in logs and use
//!   `conflux-common` browser `User-Agent` / `Accept-Language` with no custom client tokens.

pub mod backend;
pub mod client;
pub mod error;
#[cfg(any(test, feature = "mock-server"))]
pub mod mock_server;
pub mod types;
pub mod url;

pub use backend::{CmsBackend, CmsProvider, cms_capabilities};

pub use client::{CmsClient, CmsProbeInfo};
pub use error::{CmsError, Result};
#[cfg(any(test, feature = "mock-server"))]
pub use mock_server::{MockCmsConfig, MockCmsServer};
pub use types::{
    CmsCallInfo, CmsChatMessage, CmsConfiguration, CmsEvent, CmsIceCandidate, CmsJoinResponse,
    CmsJwtClaims, CmsOfferStream, CmsParticipant, CmsSessionState, CmsStreamAdvertisement,
    CmsStreamPurpose, CmsStreamSelection, CmsStreamSizeHint, CmsTurnServer,
};
pub use url::CmsMeetingUrl;
