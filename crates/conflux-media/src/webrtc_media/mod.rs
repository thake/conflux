//! Live GStreamer pipelines bridging GTK4 / local audio & camera hardware (with MediaPipe
//! background effects) to pure-Rust `str0m` WebRTC peers (used by BigBlueButton 3.0/4.0 LiveKit
//! and standalone LiveKit Meet).

use crate::audio_dsp::{
    AudioDspStats, AudioProcessingConfig, DSP_SAMPLE_RATE, SharedAudioProcessing, build_webrtc_dsp,
    build_webrtc_echo_probe, is_external_processed_audio_source, new_shared_audio_processing,
};
use crate::effects::SharedBackgroundEffect;
use crate::error::{MediaError, Result};
use crate::hwaccel::{self, BuiltVideoEncoder, VideoCodec};
use crate::platform;
use crate::quality::AdaptiveVideoQuality;
use crate::screen_audio::ScreenAudioMixer;
use crate::video::VideoSource;
use crate::webrtc::{WebRtcMediaKind, WebRtcOutboundSample};
use gstreamer as gst;
use gstreamer::prelude::*;
use gstreamer_app as gst_app;
use std::sync::atomic::{AtomicBool, AtomicU8, AtomicU32, AtomicU64, Ordering};
use std::sync::{Arc, OnceLock};
use tokio::sync::mpsc;

/// Process-monotonic 90 kHz video RTP timestamp clock so restarting a `WebRtcVideoSender`
/// (e.g. toggling camera OFF -> ON or screen share OFF -> ON on a persistent LiveKit/CMS
/// transceiver) never resets RTP timestamps back to zero or induces SFU clock skew.
fn monotonic_video_pts_90k() -> u64 {
    static VIDEO_PTS_EPOCH: OnceLock<std::time::Instant> = OnceLock::new();
    let epoch = VIDEO_PTS_EPOCH.get_or_init(std::time::Instant::now);
    ((epoch.elapsed().as_nanos() * 90_000) / 1_000_000_000) as u64
}

mod audio;
mod video_decoder;
mod video_sender;

pub use audio::*;
pub use video_decoder::*;
pub use video_sender::*;
