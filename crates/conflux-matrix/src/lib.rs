//! Pure-Rust MatrixRTC / Element Call (MSC4143 + MSC3401 + OpenID `lk-jwt-service`) client.

pub mod client;
pub mod error;
pub mod url;

pub use client::{
    LiveKitSfuGrant, MatrixChatMessage, MatrixClient, MatrixEvent, MatrixParticipant,
    MatrixServerConfig, MatrixState,
};
pub use error::{MatrixError, Result};
pub use url::MatrixCallUrl;
