use thiserror::Error;

pub type Result<T> = std::result::Result<T, MatrixError>;

#[derive(Debug, Error)]
pub enum MatrixError {
    #[error("invalid MatrixRTC / Element Call URL: {0}")]
    InvalidUrl(String),

    #[error("HTTP error: {message}")]
    Http {
        status: Option<u16>,
        message: String,
    },

    #[error("JSON parse error: {0}")]
    Json(#[from] serde_json::Error),

    #[error("Matrix authentication failed: {0}")]
    Auth(String),

    #[error("MatrixRTC protocol error: {0}")]
    Protocol(String),

    #[error("Matrix client is not connected")]
    NotConnected,
}

impl From<reqwest::Error> for MatrixError {
    fn from(e: reqwest::Error) -> Self {
        Self::Http {
            status: e.status().map(|s| s.as_u16()),
            message: e.without_url().to_string(),
        }
    }
}
