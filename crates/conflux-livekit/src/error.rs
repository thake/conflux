use thiserror::Error;

pub type Result<T> = std::result::Result<T, LiveKitError>;

#[derive(Debug, Error)]
pub enum LiveKitError {
    #[error("invalid LiveKit URL: {0}")]
    InvalidUrl(String),

    #[error("missing LiveKit access token in URL")]
    MissingToken,

    #[error("LiveKit WebSocket error: {0}")]
    WebSocket(String),

    #[error("LiveKit protocol error: {0}")]
    Protocol(String),

    #[error("not connected to LiveKit room")]
    NotConnected,
}
