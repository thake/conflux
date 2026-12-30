//! Pure-Rust MatrixRTC / Element Call (MSC4143 + MSC3401 + OpenID `lk-jwt-service`) client.
//!
//! # Protocol Invariants
//! - **Guest identity & device naming:** Generate Element Call-style `<color>-<adj>-<animal>`
//!   guest usernames and 10-uppercase-letter device IDs (no `"conflux"` prefix anywhere).
//! - **Room IDs & alias resolution:** Keep `!` unencoded in `/_matrix/client/v3/rooms/!id/...`
//!   paths (matching `matrix-js-sdk`), and resolve `#alias:server` room aliases via
//!   `GET /_matrix/client/v3/directory/room/...` before joining.
//! - **Startup handshake sequence:** Query `/_matrix/client/v1/rtc/transports` (if available),
//!   complete an initial `/sync` with `use_state_after=true` *before* calling `lk-jwt-service`
//!   `POST /sfu/get`, and send the derived homeserver `Origin` header on `/sfu/get`.
//! - **MSC3401/MSC4143 `call.member` schema:** Include `membershipID` and
//!   `focus_selection: "multi_sfu"` matching Element Call, format CS-API transaction IDs as
//!   `m<epoch_ms>.<seq>`, and always drain the HTTP response body on `/leave` so Synapse/Dendrite
//!   does not log premature client disconnects.

pub mod backend;
pub mod client;
pub mod error;
pub mod url;

pub use backend::{MatrixBackend, MatrixProvider, matrix_capabilities};

pub use client::{
    LiveKitSfuGrant, MatrixChatMessage, MatrixClient, MatrixEvent, MatrixParticipant, MatrixPoll,
    MatrixPollOption, MatrixServerConfig, MatrixState, apply_matrix_poll_response,
    parse_matrix_poll_start,
};
pub use error::{MatrixError, Result};
pub use url::MatrixCallUrl;
