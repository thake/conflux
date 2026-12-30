use thiserror::Error;

#[derive(Debug, Error)]
pub enum MediaError {
    #[error("GStreamer initialization failed: {0}")]
    GstInit(#[from] gstreamer::glib::Error),

    #[error("GStreamer element missing: {0} (check installed gstreamer1.0-* plugins)")]
    MissingElement(String),

    #[error("GStreamer state change failed: {0}")]
    StateChange(String),

    #[error("GStreamer pipeline error: {0}")]
    Pipeline(String),

    #[error("Wayland ScreenCast portal error: {0}")]
    ScreenCast(String),

    #[error(transparent)]
    Rtc(#[from] conflux_rtc::RtcError),
}

pub type Result<T> = std::result::Result<T, MediaError>;
