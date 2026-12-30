use crate::error::{MediaError, Result};
use crate::hwaccel::VideoCodec;
use crate::webrtc::{WebRtcMediaKind, WebRtcOutboundSample};
use gstreamer as gst;
use gstreamer::prelude::*;
use gstreamer_app as gst_app;
use std::path::Path;
use tokio::sync::mpsc;

/// Packetizes a raw VP8 encoded frame into RFC 7741 RTP payloads with a 4-byte
/// extended VP8 payload descriptor carrying a 15-bit PictureID (`X=1, I=1, M=1`).
///
/// Required for `mediasoup` 3.14.x (`bbb-webrtc-sfu` in BigBlueButton 3.0), whose
/// `VP8::Parse()` rejects non-extended (`X=0`) VP8 payload descriptors and drops
/// keyframes until `X=1` is present.
#[doc(hidden)]
pub fn packetize_vp8_extended(
    frame: &[u8],
    max_payload_bytes: usize,
    picture_id: u16,
) -> Vec<Vec<u8>> {
    if frame.is_empty() {
        return Vec::new();
    }
    const DESC_LEN: usize = 4;
    let chunk_size = max_payload_bytes.saturating_sub(DESC_LEN).max(64);
    let pic = picture_id & 0x7FFF;
    let pic_hi = 0x80 | ((pic >> 8) as u8 & 0x7F);
    let pic_lo = (pic & 0xFF) as u8;

    frame
        .chunks(chunk_size)
        .enumerate()
        .map(|(idx, chunk)| {
            let mut pkt = Vec::with_capacity(DESC_LEN + chunk.len());
            // Byte 0: X=1 (0x80), S=1 on first packet (0x10), PID=0
            pkt.push(if idx == 0 { 0x90 } else { 0x80 });
            // Byte 1: I=1 (PictureID present), L=0, T=0, K=0
            pkt.push(0x80);
            // Bytes 2-3: 15-bit PictureID (M=1)
            pkt.push(pic_hi);
            pkt.push(pic_lo);
            pkt.extend_from_slice(chunk);
            pkt
        })
        .collect()
}

/// Running GStreamer pipelines encoding synthetic 440Hz Opus audio & animated VP8 video frames
/// directly into a [`WebRtcHandle::outbound_tx`] channel (for live & headless WebRTC tests).
pub struct SyntheticWebRtcProducer {
    audio_pipeline: Option<gst::Pipeline>,
    video_pipeline: Option<gst::Pipeline>,
    appsinks: Vec<gst_app::AppSink>,
}

impl SyntheticWebRtcProducer {
    pub fn start(
        outbound_tx: mpsc::Sender<WebRtcOutboundSample>,
        audio: bool,
        video: bool,
        width: u32,
        height: u32,
        fps: u32,
    ) -> Result<Self> {
        Self::start_with_pattern(outbound_tx, audio, video, width, height, fps, "ball")
    }

    pub fn start_with_pattern(
        outbound_tx: mpsc::Sender<WebRtcOutboundSample>,
        audio: bool,
        video: bool,
        width: u32,
        height: u32,
        fps: u32,
        pattern: &str,
    ) -> Result<Self> {
        Self::start_with_pattern_and_kind(
            outbound_tx,
            audio,
            video,
            WebRtcMediaKind::Video,
            width,
            height,
            fps,
            pattern,
        )
    }

    pub fn start_screenshare_with_pattern(
        outbound_tx: mpsc::Sender<WebRtcOutboundSample>,
        width: u32,
        height: u32,
        fps: u32,
        pattern: &str,
    ) -> Result<Self> {
        Self::start_with_pattern_and_kind(
            outbound_tx,
            false,
            true,
            WebRtcMediaKind::ScreenVideo,
            width,
            height,
            fps,
            pattern,
        )
    }

    /// Starts a headless, thread-safe 3-layer VP8 simulcast producer (`q` 320×180, `h` 640×360,
    /// `f` 1280×720) plus optional 48 kHz Opus audio for integration & UI E2E tests (no GTK4
    /// paintable sink, safe to spawn and drop on any tokio worker thread).
    pub fn start_simulcast(
        outbound_tx: mpsc::Sender<WebRtcOutboundSample>,
        audio: bool,
        fps: u32,
    ) -> Result<Self> {
        let mut base = Self::start_with_pattern_and_kind(
            outbound_tx.clone(),
            audio,
            false,
            WebRtcMediaKind::Video,
            320,
            180,
            fps,
            "smpte",
        )?;
        let f = fps.max(10);
        let frame_ms = (1000 / f).max(1);
        let desc = format!(
            "videotestsrc is-live=true pattern=smpte ! video/x-raw,format=I420,width=1280,height=720,framerate={f}/1 ! tee name=t \
             t. ! queue leaky=downstream max-size-buffers=2 ! videoscale ! video/x-raw,width=320,height=180 ! vp8enc deadline=1 keyframe-max-dist={f} target-bitrate=150000 ! appsink name=sq sync=false async=false max-buffers=4 drop=true \
             t. ! queue leaky=downstream max-size-buffers=2 ! videoscale ! video/x-raw,width=640,height=360 ! vp8enc deadline=1 keyframe-max-dist={f} target-bitrate=300000 ! appsink name=sh sync=false async=false max-buffers=4 drop=true \
             t. ! queue leaky=downstream max-size-buffers=2 ! vp8enc deadline=1 keyframe-max-dist={f} target-bitrate=650000 ! appsink name=sf sync=false async=false max-buffers=4 drop=true"
        );
        let pipeline = gst::parse::launch(&desc)
            .map_err(|e| MediaError::Pipeline(format!("Simulcast VP8 producer error: {e}")))?
            .downcast::<gst::Pipeline>()
            .map_err(|_| MediaError::Pipeline("Simulcast VP8 producer is not a Pipeline".into()))?;
        let start_guard =
            crate::pipeline::PipelineStartGuard::new(&pipeline, "synthetic-webrtc-simulcast");
        let mut appsinks = std::mem::take(&mut base.appsinks);
        for (sink_name, rid) in [("sq", "q"), ("sh", "h"), ("sf", "f")] {
            let sink = pipeline
                .by_name(sink_name)
                .ok_or_else(|| MediaError::Pipeline(format!("Missing appsink {sink_name}")))?
                .downcast::<gst_app::AppSink>()
                .map_err(|_| MediaError::Pipeline("Simulcast sink is not AppSink".into()))?;
            let tx = outbound_tx.clone();
            let rid_s = rid.to_string();
            sink.set_callbacks(
                gst_app::AppSinkCallbacks::builder()
                    .new_sample(move |appsink| {
                        let sample = appsink.pull_sample().map_err(|_| gst::FlowError::Eos)?;
                        let buf = sample.buffer().ok_or(gst::FlowError::Error)?;
                        let map = buf.map_readable().map_err(|_| gst::FlowError::Error)?;
                        let _ = tx.try_send(WebRtcOutboundSample::video_with_rid(
                            WebRtcMediaKind::Video,
                            VideoCodec::Vp8,
                            rid_s.clone(),
                            map.as_slice().to_vec(),
                            frame_ms,
                        ));
                        Ok(gst::FlowSuccess::Ok)
                    })
                    .build(),
            );
            appsinks.push(sink);
        }
        pipeline
            .set_state(gst::State::Playing)
            .map_err(|e| MediaError::Pipeline(format!("Start simulcast producer failed: {e}")))?;
        start_guard.disarm();
        Ok(Self {
            audio_pipeline: base.audio_pipeline.take(),
            video_pipeline: Some(pipeline),
            appsinks,
        })
    }

    #[allow(clippy::too_many_arguments)]
    pub fn start_with_pattern_and_kind(
        outbound_tx: mpsc::Sender<WebRtcOutboundSample>,
        audio: bool,
        video: bool,
        video_kind: WebRtcMediaKind,
        width: u32,
        height: u32,
        fps: u32,
        pattern: &str,
    ) -> Result<Self> {
        let mut appsinks: Vec<gst_app::AppSink> = Vec::new();
        let audio_pipeline = if audio {
            let desc = "audiotestsrc is-live=true wave=sine freq=440 volume=0.25 ! \
                        audio/x-raw,format=S16LE,rate=48000,channels=2 ! \
                        opusenc bitrate=64000 frame-size=20 ! \
                        appsink name=sink sync=false max-buffers=8 drop=true";
            let pipeline = gst::parse::launch(desc)
                .map_err(|e| MediaError::Pipeline(format!("Opus producer pipeline error: {e}")))?
                .downcast::<gst::Pipeline>()
                .map_err(|_| MediaError::Pipeline("Opus producer is not a Pipeline".into()))?;
            crate::pipeline::install_bus_drain_handler(&pipeline, "synthetic-webrtc-audio");
            let sink = pipeline
                .by_name("sink")
                .ok_or_else(|| MediaError::Pipeline("Missing Opus appsink".into()))?
                .downcast::<gst_app::AppSink>()
                .map_err(|_| MediaError::Pipeline("Opus sink is not an AppSink".into()))?;
            let tx = outbound_tx.clone();
            sink.set_callbacks(
                gst_app::AppSinkCallbacks::builder()
                    .new_sample(move |appsink| {
                        let sample = appsink.pull_sample().map_err(|_| gst::FlowError::Eos)?;
                        let buf = sample.buffer().ok_or(gst::FlowError::Error)?;
                        let map = buf.map_readable().map_err(|_| gst::FlowError::Error)?;
                        let _ =
                            tx.try_send(WebRtcOutboundSample::audio(map.as_slice().to_vec(), 20));
                        Ok(gst::FlowSuccess::Ok)
                    })
                    .build(),
            );
            appsinks.push(sink);
            pipeline.set_state(gst::State::Playing).map_err(|e| {
                let _ = pipeline.set_state(gst::State::Null);
                MediaError::Pipeline(format!("Opus producer start failed: {e}"))
            })?;
            Some(pipeline)
        } else {
            None
        };

        let video_pipeline = if video {
            let frame_ms = (1000 / fps.max(1)).max(1);
            let overlay = if gst::ElementFactory::find("timeoverlay").is_some() {
                "timeoverlay shaded-background=true font-desc=\"Sans, 24\" ! "
            } else {
                ""
            };
            let desc = format!(
                "videotestsrc is-live=true pattern={pattern} ! \
                 video/x-raw,format=I420,width={width},height={height},framerate={fps}/1 ! \
                 {overlay}vp8enc deadline=1 keyframe-max-dist={fps} target-bitrate=650000 ! \
                 appsink name=sink sync=false max-buffers=4 drop=true"
            );
            let pipeline = match gst::parse::launch(&desc)
                .map_err(|e| MediaError::Pipeline(format!("VP8 producer pipeline error: {e}")))
                .and_then(|el| {
                    el.downcast::<gst::Pipeline>()
                        .map_err(|_| MediaError::Pipeline("VP8 producer is not a Pipeline".into()))
                }) {
                Ok(p) => p,
                Err(e) => {
                    if let Some(ref ap) = audio_pipeline {
                        let _ = ap.set_state(gst::State::Null);
                    }
                    return Err(e);
                }
            };
            crate::pipeline::install_bus_drain_handler(&pipeline, "synthetic-webrtc-video");
            let sink = match pipeline
                .by_name("sink")
                .ok_or_else(|| MediaError::Pipeline("Missing VP8 appsink".into()))
                .and_then(|el| {
                    el.downcast::<gst_app::AppSink>()
                        .map_err(|_| MediaError::Pipeline("VP8 sink is not an AppSink".into()))
                }) {
                Ok(s) => s,
                Err(e) => {
                    let _ = pipeline.set_state(gst::State::Null);
                    if let Some(ref ap) = audio_pipeline {
                        let _ = ap.set_state(gst::State::Null);
                    }
                    return Err(e);
                }
            };
            let tx = outbound_tx;
            sink.set_callbacks(
                gst_app::AppSinkCallbacks::builder()
                    .new_sample(move |appsink| {
                        let sample = appsink.pull_sample().map_err(|_| gst::FlowError::Eos)?;
                        let buf = sample.buffer().ok_or(gst::FlowError::Error)?;
                        let map = buf.map_readable().map_err(|_| gst::FlowError::Error)?;
                        let _ = tx.try_send(WebRtcOutboundSample::video(
                            video_kind,
                            VideoCodec::Vp8,
                            map.as_slice().to_vec(),
                            frame_ms,
                        ));
                        Ok(gst::FlowSuccess::Ok)
                    })
                    .build(),
            );
            appsinks.push(sink);
            if let Err(e) = pipeline.set_state(gst::State::Playing) {
                let _ = pipeline.set_state(gst::State::Null);
                if let Some(ref ap) = audio_pipeline {
                    let _ = ap.set_state(gst::State::Null);
                }
                return Err(MediaError::Pipeline(format!(
                    "VP8 producer start failed: {e}"
                )));
            }
            Some(pipeline)
        } else {
            None
        };

        Ok(Self {
            audio_pipeline,
            video_pipeline,
            appsinks,
        })
    }

    pub fn stop(&mut self) {
        if let Some(p) = self.audio_pipeline.take() {
            let _ = p.set_state(gst::State::Null);
        }
        if let Some(p) = self.video_pipeline.take() {
            let _ = p.set_state(gst::State::Null);
        }
        for sink in self.appsinks.drain(..) {
            sink.set_callbacks(gst_app::AppSinkCallbacks::builder().build());
        }
    }

    #[cfg(test)]
    pub(crate) fn weak_video_pipeline(&self) -> Option<gst::glib::WeakRef<gst::Pipeline>> {
        self.video_pipeline.as_ref().map(|p| p.downgrade())
    }
}

impl Drop for SyntheticWebRtcProducer {
    fn drop(&mut self) {
        self.stop();
    }
}

/// Decodes raw Opus audio packets received from WebRTC via GStreamer (`opusdec`) and returns
/// `(decoded_pcm_samples, normalized_rms)` so tests can mathematically verify non-silent audio.
pub fn decode_opus_packets_rms(packets: &[Vec<u8>]) -> Result<(usize, f64)> {
    if packets.is_empty() {
        return Ok((0, 0.0));
    }
    let desc = "appsrc name=src format=time caps=audio/x-opus,channel-mapping-family=0 ! \
                opusparse ! opusdec ! audioconvert ! \
                audio/x-raw,format=S16LE,channels=1,rate=48000 ! \
                appsink name=sink sync=false";
    let pipeline = gst::parse::launch(desc)
        .map_err(|e| MediaError::Pipeline(format!("Opus decode pipeline error: {e}")))?
        .downcast::<gst::Pipeline>()
        .map_err(|_| MediaError::Pipeline("Opus decode is not a Pipeline".into()))?;
    let src = pipeline
        .by_name("src")
        .ok_or_else(|| MediaError::Pipeline("Missing Opus appsrc".into()))?
        .downcast::<gst_app::AppSrc>()
        .map_err(|_| MediaError::Pipeline("Opus src is not an AppSrc".into()))?;
    let sink = pipeline
        .by_name("sink")
        .ok_or_else(|| MediaError::Pipeline("Missing Opus appsink".into()))?
        .downcast::<gst_app::AppSink>()
        .map_err(|_| MediaError::Pipeline("Opus sink is not an AppSink".into()))?;

    pipeline
        .set_state(gst::State::Playing)
        .map_err(|e| MediaError::Pipeline(format!("Opus decode start failed: {e}")))?;

    for (idx, pkt) in packets.iter().enumerate() {
        let mut buf = gst::Buffer::from_slice(pkt.clone());
        if let Some(b) = buf.get_mut() {
            b.set_pts(gst::ClockTime::from_mseconds(idx as u64 * 20));
            b.set_duration(gst::ClockTime::from_mseconds(20));
        }
        let _ = src.push_buffer(buf);
    }
    let _ = src.end_of_stream();

    let mut sum_sq = 0.0f64;
    let mut total_samples = 0usize;
    while let Some(sample) = sink.try_pull_sample(gst::ClockTime::from_mseconds(500)) {
        if let Some(buf) = sample.buffer()
            && let Ok(map) = buf.map_readable()
        {
            for &[lo, hi] in map.as_slice().as_chunks::<2>().0 {
                let s = i16::from_le_bytes([lo, hi]) as f64 / 32768.0;
                sum_sq += s * s;
                total_samples += 1;
            }
        }
    }
    let _ = pipeline.set_state(gst::State::Null);
    let rms = if total_samples > 0 {
        (sum_sq / total_samples as f64).sqrt()
    } else {
        0.0
    };
    Ok((total_samples, rms))
}

/// Decodes raw WebRTC video frames (`Vp8`, `Vp9`, or `H264`) via GStreamer, measures
/// decoded frame dimensions & mean brightness, and writes the sharpest non-black frame to `out_png`.
pub fn decode_video_frames_to_png(
    codec: &str,
    frames: &[Vec<u8>],
    out_png: &Path,
) -> Result<(u32, u32, usize, f64)> {
    if frames.is_empty() {
        return Ok((0, 0, 0, 0.0));
    }
    let h264_dec = if gst::ElementFactory::find("avdec_h264").is_some() {
        "h264parse ! avdec_h264"
    } else {
        "h264parse ! openh264dec"
    };
    let (caps, decoder) = match codec.to_ascii_lowercase().as_str() {
        s if s.contains("h264") => (
            "video/x-h264,stream-format=byte-stream,alignment=au",
            h264_dec,
        ),
        s if s.contains("vp9") => ("video/x-vp9", "vp9dec"),
        _ => ("video/x-vp8", "vp8dec"),
    };
    let desc = format!(
        "appsrc name=src format=time caps={caps} ! {decoder} ! videoconvert ! \
         video/x-raw,format=RGB ! appsink name=sink sync=false"
    );
    let pipeline = gst::parse::launch(&desc)
        .map_err(|e| MediaError::Pipeline(format!("Video decode pipeline ({codec}) error: {e}")))?
        .downcast::<gst::Pipeline>()
        .map_err(|_| MediaError::Pipeline("Video decode is not a Pipeline".into()))?;
    let src = pipeline
        .by_name("src")
        .ok_or_else(|| MediaError::Pipeline("Missing video appsrc".into()))?
        .downcast::<gst_app::AppSrc>()
        .map_err(|_| MediaError::Pipeline("Video src is not an AppSrc".into()))?;
    let sink = pipeline
        .by_name("sink")
        .ok_or_else(|| MediaError::Pipeline("Missing video appsink".into()))?
        .downcast::<gst_app::AppSink>()
        .map_err(|_| MediaError::Pipeline("Video sink is not an AppSink".into()))?;

    pipeline
        .set_state(gst::State::Playing)
        .map_err(|e| MediaError::Pipeline(format!("Video decode start failed: {e}")))?;

    for (idx, frame) in frames.iter().enumerate() {
        let mut buf = gst::Buffer::from_slice(frame.clone());
        if let Some(b) = buf.get_mut() {
            b.set_pts(gst::ClockTime::from_mseconds(idx as u64 * 50));
            b.set_duration(gst::ClockTime::from_mseconds(50));
        }
        let _ = src.push_buffer(buf);
    }
    let _ = src.end_of_stream();

    let mut decoded_count = 0usize;
    let mut best_w = 0u32;
    let mut best_h = 0u32;
    let mut best_luma = 0.0f64;
    let mut best_rgb: Option<Vec<u8>> = None;

    while let Some(sample) = sink.try_pull_sample(gst::ClockTime::from_mseconds(500)) {
        if let Some(caps) = sample.caps()
            && let Some(s) = caps.structure(0)
            && let (Ok(w), Ok(h)) = (s.get::<i32>("width"), s.get::<i32>("height"))
            && let Some(buf) = sample.buffer()
            && let Ok(map) = buf.map_readable()
        {
            decoded_count += 1;
            let bytes = map.as_slice();
            let mean: f64 = if !bytes.is_empty() {
                bytes.iter().map(|&b| b as f64).sum::<f64>() / bytes.len() as f64
            } else {
                0.0
            };
            if mean >= best_luma {
                best_luma = mean;
                best_w = w as u32;
                best_h = h as u32;
                best_rgb = Some(bytes.to_vec());
            }
        }
    }
    let _ = pipeline.set_state(gst::State::Null);

    if let Some(rgb) = best_rgb
        && best_w > 0
        && best_h > 0
    {
        if let Some(parent) = out_png.parent() {
            let _ = std::fs::create_dir_all(parent);
        }
        let expected_len = (best_w as usize)
            .saturating_mul(best_h as usize)
            .saturating_mul(3);
        if rgb.len() >= expected_len
            && let Some(img) =
                image::RgbImage::from_raw(best_w, best_h, rgb[..expected_len].to_vec())
        {
            let _ = img.save(out_png);
        }
    }

    Ok((best_w, best_h, decoded_count, best_luma))
}
