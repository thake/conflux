use thiserror::Error;

#[derive(Debug, Error)]
pub enum SfbError {
    #[error("invalid meeting URL: {0}")]
    InvalidMeetingUrl(String),

    #[error("HTTP request failed: {0}")]
    Http(String),

    #[error("URL parse error: {0}")]
    UrlParse(#[from] url::ParseError),

    #[error("server reported invalid or expired meeting (code {code:?}): {detail}")]
    InvalidMeeting {
        code: Option<String>,
        detail: String,
    },

    #[error("failed to parse Join Launcher response: {0}")]
    LauncherParse(String),

    #[error("UCWA / anonymous join failed: {0}")]
    Ucwa(String),

    #[error("admittance denied from lobby: {0}")]
    LobbyDenied(String),

    #[error("not currently connected to a meeting")]
    NotConnected,

    #[error("media negotiation failed: {0}")]
    MediaNegotiation(String),
}

pub type Result<T> = std::result::Result<T, SfbError>;

impl From<reqwest::Error> for SfbError {
    fn from(e: reqwest::Error) -> Self {
        // Strip URLs (which may contain UCWA `key=`/`ack=` tokens or meeting passcodes).
        Self::Http(e.without_url().to_string())
    }
}
