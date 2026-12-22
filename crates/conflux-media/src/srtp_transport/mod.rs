use crate::error::{MediaError, Result};
use crate::quality::{AdaptiveBitrateConfig, AdaptiveVideoQuality, parse_rtcp_video_feedback};
use gstreamer as gst;
use gstreamer::prelude::*;
use gstreamer_app as gst_app;
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, AtomicU32, AtomicU64, Ordering};
use tracing::info;

/// Configuration for a bidirectional SDES-SRTP (`AES_CM_128_HMAC_SHA1_80`) media stream.
#[derive(Debug, Clone)]
pub struct SrtpEndpointConfig {
    pub local_bind_port: u16,
    pub remote_host: String,
    pub remote_port: u16,
    /// 30-byte local master key + salt for outbound `srtpenc`.
    pub local_key: [u8; 30],
    /// 30-byte remote master key + salt for inbound `srtpdec`.
    pub remote_key: [u8; 30],
}

/// Full-duplex SDES-SRTP G.722 Audio transport:
mod audio;
mod rtcp;
#[cfg(test)]
mod tests;
mod video_receiver;
mod video_sender;

pub use audio::*;
pub use rtcp::*;
pub use video_receiver::*;
pub use video_sender::*;

fn make(factory: &str) -> Result<gst::Element> {
    gst::ElementFactory::make(factory)
        .build()
        .map_err(|_| MediaError::MissingElement(factory.into()))
}
