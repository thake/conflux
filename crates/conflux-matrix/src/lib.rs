//! Pure-Rust MatrixRTC / Element Call (MSC4143 + MSC3401 + OpenID `lk-jwt-service`) client.

pub mod client;
pub mod error;
pub mod url;

pub use client::{
    LiveKitSfuGrant, MatrixChatMessage, MatrixClient, MatrixEvent, MatrixParticipant, MatrixPoll,
    MatrixPollOption, MatrixServerConfig, MatrixState, apply_matrix_poll_response,
    parse_matrix_poll_start,
};
pub use error::{MatrixError, Result};
pub use url::MatrixCallUrl;
