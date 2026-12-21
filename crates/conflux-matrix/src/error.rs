use thiserror::Error;

pub type Result<T> = std::result::Result<T, MatrixError>;

#[derive(Debug, Error)]
pub enum MatrixError {
    #[error("invalid MatrixRTC / Element Call URL: {0}")]
    InvalidUrl(String),

    #[error("HTTP error: {0}")]
    Http(#[from] reqwest::Error),

    #[error("JSON parse error: {0}")]
    Json(#[from] serde_json::Error),

    #[error("Matrix authentication failed: {0}")]
    Auth(String),

    #[error("MatrixRTC protocol error: {0}")]
    Protocol(String),

    #[error("Matrix client is not connected")]
    NotConnected,
}
