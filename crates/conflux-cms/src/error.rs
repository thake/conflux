use thiserror::Error;

pub type Result<T> = std::result::Result<T, CmsError>;

#[derive(Debug, Error)]
pub enum CmsError {
    #[error("Invalid Cisco Meeting Server URL: {0}")]
    InvalidUrl(String),

    #[error("HTTP request failed: {0}")]
    Http(String),

    #[error("Authentication failed or invalid passcode/secret: {0}")]
    Unauthorized(String),

    #[error("Access forbidden: {0}")]
    Forbidden(String),

    #[error("Meeting not found or inactive: {0}")]
    NotFound(String),

    #[error("WebSocket transport error: {0}")]
    WebSocket(String),

    #[error("CMS signaling error (status {status}): {message}")]
    Signaling { status: u16, message: String },

    #[error("CMS protocol error: {0}")]
    Protocol(String),
}

impl From<reqwest::Error> for CmsError {
    fn from(e: reqwest::Error) -> Self {
        Self::Http(e.without_url().to_string())
    }
}
