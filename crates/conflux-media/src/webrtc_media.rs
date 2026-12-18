//! Live GStreamer pipelines bridging GTK4 / local audio & camera hardware (with MediaPipe
//! background effects) to pure-Rust `str0m` WebRTC peers (used by BigBlueButton 3.0/4.0 LiveKit
//! and standalone LiveKit Meet).

use crate::effects::SharedBackgroundEffect;
use crate::error::{MediaError, Result};
use crate::platform;
use crate::video::VideoSource;
use crate::webrtc::{WebRtcMediaKind, WebRtcOutboundSample};
use gstreamer as gst;
use gstreamer::prelude::*;
use gstreamer_app as gst_app;
use std::sync::atomic::{AtomicBool, AtomicU32, AtomicU64, Ordering};
use std::sync::Arc;
use tokio::sync::mpsc;

/// Live microphone capture -> Opus 48 kHz encoder -> `str0m` WebRTC outbound channel.
pub struct WebRtcMicSender {
    pipeline: gst::Pipeline,
    muted: Arc<AtomicBool>,
    sent_packets: Arc<AtomicU64>,
    mic_level_milli: Arc<AtomicU32>,
}

impl WebRtcMicSender {
    pub fn start(
        outbound_tx: mpsc::Sender<WebRtcOutboundSample>,
        mic_device: Option<&str>,
        initially_muted: bool,
    ) -> Result<Self> {
        let pipeline = gst::Pipeline::with_name("conflux-webrtc-mic-tx");
        let src = platform::make_audio_source(mic_device)?;
        let conv = gst::ElementFactory::make("audioconvert")
            .build()
            .map_err(|_| MediaError::MissingElement("audioconvert".into()))?;
        let resample = gst::ElementFactory::make("audioresample")
            .build()
            .map_err(|_| MediaError::MissingElement("audioresample".into()))?;
        let caps = gst::Caps::builder("audio/x-raw")
            .field("format", "S16LE")
            .field("rate", 48_000i32)
            .field("channels", 2i32)
            .build();
        let capsfilter = gst::ElementFactory::make("capsfilter")
            .property("caps", &caps)
            .build()
            .map_err(|_| MediaError::MissingElement("capsfilter".into()))?;
        let enc = gst::ElementFactory::make("opusenc")
            .property("bitrate", 64_000i32)
            .property_from_str("frame-size", "20")
            .build()
            .map_err(|_| MediaError::MissingElement("opusenc".into()))?;
        let sink = gst::ElementFactory::make("appsink")
            .property("sync", false)
            .property("max-buffers", 8u32)
            .property("drop", true)
            .build()
            .map_err(|_| MediaError::MissingElement("appsink".into()))?
            .downcast::<gst_app::AppSink>()
            .map_err(|_| MediaError::Pipeline("mic sink is not AppSink".into()))?;

        pipeline
            .add_many([&src, &conv, &resample, &capsfilter, &enc, sink.upcast_ref()])
            .map_err(|e| MediaError::Pipeline(e.to_string()))?;
        gst::Element::link_many([&src, &conv, &resample, &capsfilter, &enc, sink.upcast_ref()])
            .map_err(|e| MediaError::Pipeline(format!("WebRTC mic link failed: {e}")))?;

        let muted = Arc::new(AtomicBool::new(initially_muted));
        let muted_cb = Arc::clone(&muted);
        let muted_probe = Arc::clone(&muted);
        let sent_packets = Arc::new(AtomicU64::new(0));
        let sent_cb = Arc::clone(&sent_packets);
        let mic_level_milli = Arc::new(AtomicU32::new(0));
        let level_probe = Arc::clone(&mic_level_milli);

        if let Some(pad) = capsfilter.static_pad("src") {
            pad.add_probe(gst::PadProbeType::BUFFER, move |_, info| {
                if muted_probe.load(Ordering::Relaxed) {
                    level_probe.store(0, Ordering::Relaxed);
                    return gst::PadProbeReturn::Ok;
                }
                if let Some(gst::PadProbeData::Buffer(ref buf)) = info.data
                    && let Ok(map) = buf.map_readable()
                {
                    let (chunks, _) = map.as_slice().as_chunks::<2>();
                    if !chunks.is_empty() {
                        let sum_sq: f64 = chunks
                            .iter()
                            .map(|c| {
                                let s = f64::from(i16::from_le_bytes(*c)) / 32768.0;
                                s * s
                            })
                            .sum();
                        let rms = (sum_sq / chunks.len() as f64).sqrt();
                        // Scale slightly so normal speech lands clearly on 0.0..=1.0 meter
                        let norm = (rms * 3.5).clamp(0.0, 1.0);
                        level_probe.store((norm * 1000.0) as u32, Ordering::Relaxed);
                    }
                }
                gst::PadProbeReturn::Ok
            });
        }

        sink.set_callbacks(
            gst_app::AppSinkCallbacks::builder()
                .new_sample(move |appsink| {
                    let sample = appsink.pull_sample().map_err(|_| gst::FlowError::Eos)?;
                    if muted_cb.load(Ordering::Relaxed) {
                        return Ok(gst::FlowSuccess::Ok);
                    }
                    let buf = sample.buffer().ok_or(gst::FlowError::Error)?;
                    let map = buf.map_readable().map_err(|_| gst::FlowError::Error)?;
                    sent_cb.fetch_add(1, Ordering::Relaxed);
                    let _ = outbound_tx.try_send(WebRtcOutboundSample {
                        kind: WebRtcMediaKind::Audio,
                        data: map.as_slice().to_vec(),
                        duration_ms: 20,
                    });
                    Ok(gst::FlowSuccess::Ok)
                })
                .build(),
        );

        pipeline
            .set_state(gst::State::Playing)
            .map_err(|e| MediaError::Pipeline(format!("WebRTC mic start failed: {e}")))?;

        Ok(Self {
            pipeline,
            muted,
            sent_packets,
            mic_level_milli,
        })
    }

    pub fn set_muted(&self, muted: bool) {
        self.muted.store(muted, Ordering::Relaxed);
        if muted {
            self.mic_level_milli.store(0, Ordering::Relaxed);
        }
    }

    pub fn is_muted(&self) -> bool {
        self.muted.load(Ordering::Relaxed)
    }

    pub fn sent_packet_count(&self) -> u64 {
        self.sent_packets.load(Ordering::Relaxed)
    }

    pub fn local_mic_level(&self) -> f64 {
        if self.is_muted() {
            return 0.0;
        }
        f64::from(self.mic_level_milli.load(Ordering::Relaxed)) / 1000.0
    }

    pub fn is_local_speaking(&self) -> bool {
        !self.is_muted() && self.local_mic_level() > 0.06
    }
}

impl Drop for WebRtcMicSender {
    fn drop(&mut self) {
        let _ = self.pipeline.set_state(gst::State::Null);
    }
}

/// Live Opus decoder -> speaker audio playback for incoming WebRTC audio tracks.
pub struct WebRtcAudioPlayer {
    pipeline: gst::Pipeline,
    appsrc: gst_app::AppSrc,
    pts_ms: AtomicU64,
    muted: Arc<AtomicBool>,
}

impl WebRtcAudioPlayer {
    pub fn start(speaker_device: Option<&str>) -> Result<Self> {
        Self::start_with_mute(speaker_device, Arc::new(AtomicBool::new(false)))
    }

    pub fn start_with_mute(speaker_device: Option<&str>, muted: Arc<AtomicBool>) -> Result<Self> {
        let pipeline = gst::Pipeline::with_name("conflux-webrtc-audio-rx");
        let caps = gst::Caps::builder("audio/x-opus")
            .field("channel-mapping-family", 0i32)
            .build();
        let src = gst::ElementFactory::make("appsrc")
            .property("is-live", true)
            .property("do-timestamp", true)
            .property_from_str("format", "time")
            .property("caps", &caps)
            .build()
            .map_err(|_| MediaError::MissingElement("appsrc".into()))?
            .downcast::<gst_app::AppSrc>()
            .map_err(|_| MediaError::Pipeline("audio rx src is not AppSrc".into()))?;
        let parse = gst::ElementFactory::make("opusparse")
            .build()
            .map_err(|_| MediaError::MissingElement("opusparse".into()))?;
        let dec = gst::ElementFactory::make("opusdec")
            .build()
            .map_err(|_| MediaError::MissingElement("opusdec".into()))?;
        let conv = gst::ElementFactory::make("audioconvert")
            .build()
            .map_err(|_| MediaError::MissingElement("audioconvert".into()))?;
        let resample = gst::ElementFactory::make("audioresample")
            .build()
            .map_err(|_| MediaError::MissingElement("audioresample".into()))?;
        let sink = platform::make_audio_sink(speaker_device, false)?;

        pipeline
            .add_many([src.upcast_ref(), &parse, &dec, &conv, &resample, &sink])
            .map_err(|e| MediaError::Pipeline(e.to_string()))?;
        gst::Element::link_many([src.upcast_ref(), &parse, &dec, &conv, &resample, &sink])
            .map_err(|e| MediaError::Pipeline(format!("WebRTC audio rx link failed: {e}")))?;

        pipeline
            .set_state(gst::State::Playing)
            .map_err(|e| MediaError::Pipeline(format!("WebRTC audio rx start failed: {e}")))?;

        Ok(Self {
            pipeline,
            appsrc: src,
            pts_ms: AtomicU64::new(0),
            muted,
        })
    }

    pub fn set_muted(&self, muted: bool) {
        self.muted.store(muted, Ordering::Relaxed);
    }

    pub fn is_muted(&self) -> bool {
        self.muted.load(Ordering::Relaxed)
    }

    pub fn push_opus(&self, packet: Vec<u8>) {
        if self.muted.load(Ordering::Relaxed) {
            return;
        }
        let pts = self.pts_ms.fetch_add(20, Ordering::Relaxed);
        let mut buf = gst::Buffer::from_slice(packet);
        if let Some(b) = buf.get_mut() {
            b.set_pts(gst::ClockTime::from_mseconds(pts));
            b.set_duration(gst::ClockTime::from_mseconds(20));
        }
        let _ = self.appsrc.push_buffer(buf);
    }
}

impl Drop for WebRtcAudioPlayer {
    fn drop(&mut self) {
        let _ = self.pipeline.set_state(gst::State::Null);
    }
}

/// Live webcam / screen-capture -> optional MediaPipe background effect -> dual branch:
/// 1) `gtk4paintablesink` for local PiP preview, and
/// 2) `vp8enc` -> `str0m` WebRTC outbound video channel.
pub struct WebRtcVideoSender {
    pipeline: gst::Pipeline,
    preview_sink: Option<gst::Element>,
    sent_frames: Arc<AtomicU64>,
}

impl WebRtcVideoSender {
    pub fn start(
        source: VideoSource,
        outbound_tx: mpsc::Sender<WebRtcOutboundSample>,
        camera_device: Option<&str>,
        effect: Option<SharedBackgroundEffect>,
        width: i32,
        height: i32,
        fps: i32,
    ) -> Result<Self> {
        let pipeline = gst::Pipeline::with_name("conflux-webrtc-video-tx");
        let is_pipewire_screen = matches!(source, VideoSource::PipeWireNode { .. });
        let src = match source {
            VideoSource::Webcam => platform::make_camera_source(camera_device)?,
            VideoSource::PipeWireNode { fd, node_id } => gst::ElementFactory::make("pipewiresrc")
                .property("fd", fd)
                .property("path", node_id.to_string())
                .property("do-timestamp", true)
                .property("keepalive-time", 500i32)
                .build()
                .map_err(|_| MediaError::MissingElement("pipewiresrc".into()))?,
            VideoSource::TestPattern => gst::ElementFactory::make("videotestsrc")
                .property("is-live", true)
                .property_from_str("pattern", "ball")
                .build()
                .map_err(|_| MediaError::MissingElement("videotestsrc".into()))?,
        };

        let conv_in = gst::ElementFactory::make("videoconvert")
            .build()
            .map_err(|_| MediaError::MissingElement("videoconvert".into()))?;
        let scale = gst::ElementFactory::make("videoscale")
            .build()
            .map_err(|_| MediaError::MissingElement("videoscale".into()))?;
        let rate = gst::ElementFactory::make("videorate")
            .property("drop-only", true)
            .property("max-rate", fps.max(5))
            .build()
            .map_err(|_| MediaError::MissingElement("videorate".into()))?;
        let rgba_caps = gst::Caps::builder("video/x-raw")
            .field("format", "RGBA")
            .field("width", width)
            .field("height", height)
            .build();
        let rgba_filter = gst::ElementFactory::make("capsfilter")
            .property("caps", &rgba_caps)
            .build()
            .map_err(|_| MediaError::MissingElement("capsfilter".into()))?;
        if let Some(eff) = effect {
            crate::effects::attach_rgba_effect_probe(&rgba_filter, eff);
        }

        let tee = gst::ElementFactory::make("tee")
            .build()
            .map_err(|_| MediaError::MissingElement("tee".into()))?;

        // Branch 1: VP8 encoder -> appsink -> WebRTC outbound_tx
        let q_enc = gst::ElementFactory::make("queue")
            .property_from_str("leaky", "downstream")
            .property("max-size-buffers", 2u32)
            .build()
            .map_err(|_| MediaError::MissingElement("queue".into()))?;
        let conv_enc = gst::ElementFactory::make("videoconvert")
            .build()
            .map_err(|_| MediaError::MissingElement("videoconvert".into()))?;
        let i420_caps = gst::Caps::builder("video/x-raw")
            .field("format", "I420")
            .build();
        let i420_filter = gst::ElementFactory::make("capsfilter")
            .property("caps", &i420_caps)
            .build()
            .map_err(|_| MediaError::MissingElement("capsfilter".into()))?;
        let vp8 = gst::ElementFactory::make("vp8enc")
            .property("deadline", 1i64)
            .property("cpu-used", 4i32)
            .property("keyframe-max-dist", fps.max(15))
            .property("target-bitrate", 550_000i32)
            .property_from_str("error-resilient", "default")
            .build()
            .map_err(|_| MediaError::MissingElement("vp8enc".into()))?;
        let appsink = gst::ElementFactory::make("appsink")
            .property("sync", false)
            .property("max-buffers", 4u32)
            .property("drop", true)
            .build()
            .map_err(|_| MediaError::MissingElement("appsink".into()))?
            .downcast::<gst_app::AppSink>()
            .map_err(|_| MediaError::Pipeline("video tx sink is not AppSink".into()))?;

        pipeline
            .add_many([
                &src,
                &conv_in,
                &scale,
                &rate,
                &rgba_filter,
                &tee,
                &q_enc,
                &conv_enc,
                &i420_filter,
                &vp8,
                appsink.upcast_ref(),
            ])
            .map_err(|e| MediaError::Pipeline(e.to_string()))?;
        gst::Element::link_many([&src, &conv_in, &scale, &rate, &rgba_filter, &tee])
            .map_err(|e| MediaError::Pipeline(format!("WebRTC video input link failed: {e}")))?;
        gst::Element::link_many([
            &tee,
            &q_enc,
            &conv_enc,
            &i420_filter,
            &vp8,
            appsink.upcast_ref(),
        ])
        .map_err(|e| MediaError::Pipeline(format!("WebRTC VP8 branch link failed: {e}")))?;

        // Branch 2 (optional): GTK4 paintable sink for live local PiP preview (webcam only)
        let preview_sink = if !is_pipewire_screen
            && let Ok(gtk_sink) = gst::ElementFactory::make("gtk4paintablesink")
                .property("sync", false)
                .build()
            && let Ok(q_prev) = gst::ElementFactory::make("queue")
                .property_from_str("leaky", "downstream")
                .property("max-size-buffers", 2u32)
                .build()
            && let Ok(conv_prev) = gst::ElementFactory::make("videoconvert").build()
        {
            let _ = pipeline.add_many([&q_prev, &conv_prev, &gtk_sink]);
            if gst::Element::link_many([&tee, &q_prev, &conv_prev, &gtk_sink]).is_ok() {
                Some(gtk_sink)
            } else {
                None
            }
        } else {
            None
        };

        let sent_frames = Arc::new(AtomicU64::new(0));
        let sent_cb = Arc::clone(&sent_frames);
        let frame_ms = (1000 / fps.max(1)) as u32;
        appsink.set_callbacks(
            gst_app::AppSinkCallbacks::builder()
                .new_sample(move |sink| {
                    let sample = sink.pull_sample().map_err(|_| gst::FlowError::Eos)?;
                    let buf = sample.buffer().ok_or(gst::FlowError::Error)?;
                    let map = buf.map_readable().map_err(|_| gst::FlowError::Error)?;
                    sent_cb.fetch_add(1, Ordering::Relaxed);
                    let _ = outbound_tx.try_send(WebRtcOutboundSample {
                        kind: WebRtcMediaKind::Video,
                        data: map.as_slice().to_vec(),
                        duration_ms: frame_ms,
                    });
                    Ok(gst::FlowSuccess::Ok)
                })
                .build(),
        );

        pipeline
            .set_state(gst::State::Playing)
            .map_err(|e| MediaError::Pipeline(format!("WebRTC video sender start failed: {e}")))?;

        Ok(Self {
            pipeline,
            preview_sink,
            sent_frames,
        })
    }

    pub fn preview_sink_element(&self) -> Option<&gst::Element> {
        self.preview_sink.as_ref()
    }

    pub fn sent_frame_count(&self) -> u64 {
        self.sent_frames.load(Ordering::Relaxed)
    }
}

impl Drop for WebRtcVideoSender {
    fn drop(&mut self) {
        let _ = self.pipeline.set_state(gst::State::Null);
    }
}

/// Live VP8/VP9/H.264 decoder -> `gtk4paintablesink` for a single incoming WebRTC video track (`mid`).
pub struct WebRtcVideoDecoderTile {
    pipeline: gst::Pipeline,
    appsrc: gst_app::AppSrc,
    sink: gst::Element,
    pts_ms: AtomicU64,
}

impl WebRtcVideoDecoderTile {
    pub fn start(codec: &str) -> Result<Self> {
        let pipeline = gst::Pipeline::with_name("conflux-webrtc-video-rx");
        let (caps_str, is_h264, is_vp9) = match codec.to_ascii_lowercase().as_str() {
            s if s.contains("h264") => (
                "video/x-h264,stream-format=byte-stream,alignment=au",
                true,
                false,
            ),
            s if s.contains("vp9") => ("video/x-vp9", false, true),
            _ => ("video/x-vp8", false, false),
        };
        let caps = caps_str
            .parse::<gst::Caps>()
            .map_err(|e| MediaError::Pipeline(format!("Invalid video caps '{caps_str}': {e}")))?;
        let src = gst::ElementFactory::make("appsrc")
            .property("is-live", true)
            .property("do-timestamp", true)
            .property_from_str("format", "time")
            .property("caps", &caps)
            .build()
            .map_err(|_| MediaError::MissingElement("appsrc".into()))?
            .downcast::<gst_app::AppSrc>()
            .map_err(|_| MediaError::Pipeline("video rx src is not AppSrc".into()))?;
        let conv = gst::ElementFactory::make("videoconvert")
            .build()
            .map_err(|_| MediaError::MissingElement("videoconvert".into()))?;
        let sink = gst::ElementFactory::make("gtk4paintablesink")
            .build()
            .map_err(|_| MediaError::MissingElement("gtk4paintablesink".into()))?;

        if is_h264 {
            let parse = gst::ElementFactory::make("h264parse")
                .build()
                .map_err(|_| MediaError::MissingElement("h264parse".into()))?;
            let dec = gst::ElementFactory::make("avdec_h264")
                .build()
                .map_err(|_| MediaError::MissingElement("avdec_h264".into()))?;
            pipeline
                .add_many([src.upcast_ref(), &parse, &dec, &conv, &sink])
                .map_err(|e| MediaError::Pipeline(e.to_string()))?;
            gst::Element::link_many([src.upcast_ref(), &parse, &dec, &conv, &sink])
                .map_err(|e| MediaError::Pipeline(format!("WebRTC H264 rx link failed: {e}")))?;
        } else {
            let dec_name = if is_vp9 { "vp9dec" } else { "vp8dec" };
            let dec = gst::ElementFactory::make(dec_name)
                .build()
                .map_err(|_| MediaError::MissingElement(dec_name.into()))?;
            pipeline
                .add_many([src.upcast_ref(), &dec, &conv, &sink])
                .map_err(|e| MediaError::Pipeline(e.to_string()))?;
            gst::Element::link_many([src.upcast_ref(), &dec, &conv, &sink])
                .map_err(|e| MediaError::Pipeline(format!("WebRTC {dec_name} rx link failed: {e}")))?;
        }

        pipeline
            .set_state(gst::State::Playing)
            .map_err(|e| MediaError::Pipeline(format!("WebRTC video rx start failed: {e}")))?;

        Ok(Self {
            pipeline,
            appsrc: src,
            sink,
            pts_ms: AtomicU64::new(0),
        })
    }

    pub fn push_frame(&self, frame: Vec<u8>) {
        let pts = self.pts_ms.fetch_add(40, Ordering::Relaxed);
        let mut buf = gst::Buffer::from_slice(frame);
        if let Some(b) = buf.get_mut() {
            b.set_pts(gst::ClockTime::from_mseconds(pts));
            b.set_duration(gst::ClockTime::from_mseconds(40));
        }
        let _ = self.appsrc.push_buffer(buf);
    }

    pub fn sink_element(&self) -> &gst::Element {
        &self.sink
    }
}

impl Drop for WebRtcVideoDecoderTile {
    fn drop(&mut self) {
        let _ = self.pipeline.set_state(gst::State::Null);
    }
}
