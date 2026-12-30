use thiserror::Error;

/// Error type for pure-Rust WebRTC (`str0m`), RFC 5766/8656 TURN, and SFrame E2EE operations.
#[derive(Debug, Error)]
pub enum RtcError {
    #[error("WebRTC / RTC error: {0}")]
    Pipeline(String),
}

pub type Result<T> = std::result::Result<T, RtcError>;
