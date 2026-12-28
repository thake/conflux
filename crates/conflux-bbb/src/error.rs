use thiserror::Error;

pub type Result<T> = std::result::Result<T, BbbError>;

#[derive(Debug, Error)]
pub enum BbbError {
    #[error("invalid BigBlueButton URL: {0}")]
    InvalidUrl(String),

    #[error("HTTP error: {0}")]
    Http(String),

    #[error("WebSocket error: {0}")]
    WebSocket(String),

    #[error("GraphQL protocol error: {0}")]
    GraphQl(String),

    #[error("not connected to a BigBlueButton 3.0 meeting")]
    NotConnected,

    #[error("breakout room error: {0}")]
    Breakout(String),

    #[error("presentation error: {0}")]
    Presentation(String),
}

impl From<reqwest::Error> for BbbError {
    fn from(e: reqwest::Error) -> Self {
        Self::Http(e.without_url().to_string())
    }
}
