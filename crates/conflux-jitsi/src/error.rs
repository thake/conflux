use thiserror::Error;

pub type Result<T> = std::result::Result<T, JitsiError>;

#[derive(Debug, Error)]
pub enum JitsiError {
    #[error("invalid Jitsi meeting URL: {0}")]
    InvalidUrl(String),

    #[error("HTTP error: {0}")]
    Http(String),

    #[error("XMPP WebSocket error: {0}")]
    WebSocket(String),

    #[error("XMPP signaling error: {0}")]
    Xmpp(String),

    #[error("Jingle SDP error: {0}")]
    Jingle(String),

    #[error("not connected to a Jitsi room")]
    NotConnected,
}

impl From<reqwest::Error> for JitsiError {
    fn from(e: reqwest::Error) -> Self {
        Self::Http(e.without_url().to_string())
    }
}
