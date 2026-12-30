use crate::error::{MediaError, Result};
use gstreamer as gst;
use gstreamer::prelude::*;
use tracing::info;

/// Manages a GStreamer audio capture pipeline with live mute control.
///
/// Captures from PipeWire (`pipewiresrc`) with fallback to `autoaudiosrc`,
/// ready to feed an SRTP/MS-ICE2 RTP payloader once connected to an SfB A/V MCU.
pub struct AudioPipeline {
    pipeline: gst::Pipeline,
    volume: gst::Element,
    muted: bool,
}

impl AudioPipeline {
    pub fn new() -> Result<Self> {
        let pipeline = gst::Pipeline::with_name("sfb-audio-capture");
        crate::pipeline::install_bus_drain_handler(&pipeline, "sfb-audio-capture");

        let src = crate::platform::make_audio_source(None)?;

        let convert = gst::ElementFactory::make("audioconvert")
            .build()
            .map_err(|_| MediaError::MissingElement("audioconvert".into()))?;
        let resample = gst::ElementFactory::make("audioresample")
            .build()
            .map_err(|_| MediaError::MissingElement("audioresample".into()))?;
        let volume = gst::ElementFactory::make("volume")
            .name("mic-volume")
            .property("mute", true)
            .build()
            .map_err(|_| MediaError::MissingElement("volume".into()))?;
        let sink = gst::ElementFactory::make("fakesink")
            .property("sync", false)
            .build()
            .map_err(|_| MediaError::MissingElement("fakesink".into()))?;

        pipeline
            .add_many([&src, &convert, &resample, &volume, &sink])
            .map_err(|e| MediaError::Pipeline(e.to_string()))?;
        gst::Element::link_many([&src, &convert, &resample, &volume, &sink])
            .map_err(|e| MediaError::Pipeline(e.to_string()))?;

        Ok(Self {
            pipeline,
            volume,
            muted: true,
        })
    }

    pub fn start(&self) -> Result<()> {
        self.pipeline
            .set_state(gst::State::Playing)
            .map_err(|e| MediaError::StateChange(e.to_string()))?;
        info!("Audio capture pipeline started (muted={})", self.muted);
        Ok(())
    }

    pub fn set_muted(&mut self, muted: bool) {
        self.muted = muted;
        self.volume.set_property("mute", muted);
        info!(muted, "Microphone mute state updated");
    }

    pub fn is_muted(&self) -> bool {
        self.muted
    }

    pub fn stop(&self) {
        let _ = self.pipeline.set_state(gst::State::Null);
    }
}

impl Drop for AudioPipeline {
    fn drop(&mut self) {
        self.stop();
    }
}

/// Lightweight local microphone RMS level monitor for the Pre-Join Green Room
/// and Devices popover. Never transmits audio over the network.
pub struct MicLevelMonitor {
    pipeline: gst::Pipeline,
    level_bits: std::sync::Arc<std::sync::atomic::AtomicU32>,
    dsp_stats: std::sync::Arc<crate::audio_dsp::AudioDspStats>,
}

impl MicLevelMonitor {
    pub fn new(mic_target: Option<&str>) -> Result<Self> {
        Self::new_inner(mic_target, None)
    }

    /// Lightweight raw RMS level monitor with no neural speech denoiser weights loaded
    /// (ideal for the always-on Pre-Join start-screen meter without idle CPU/RAM overhead).
    pub fn new_raw(mic_target: Option<&str>) -> Result<Self> {
        Self::new_inner(mic_target, None)
    }

    pub fn new_with_dsp(
        mic_target: Option<&str>,
        audio_dsp: crate::audio_dsp::SharedAudioProcessing,
    ) -> Result<Self> {
        Self::new_inner(mic_target, Some(audio_dsp))
    }

    fn new_inner(
        mic_target: Option<&str>,
        audio_dsp: Option<crate::audio_dsp::SharedAudioProcessing>,
    ) -> Result<Self> {
        let pipeline = gst::Pipeline::with_name("sfb-mic-level-monitor");
        let start_guard =
            crate::pipeline::PipelineStartGuard::new(&pipeline, "sfb-mic-level-monitor");
        let src = crate::platform::make_audio_source(mic_target)?;
        let q_cap = gst::ElementFactory::make("queue")
            .property("max-size-buffers", 0u32)
            .property("max-size-bytes", 0u32)
            .property("max-size-time", 300_000_000u64)
            .property_from_str("leaky", "downstream")
            .build()
            .map_err(|_| MediaError::MissingElement("queue".into()))?;
        let convert = gst::ElementFactory::make("audioconvert")
            .build()
            .map_err(|_| MediaError::MissingElement("audioconvert".into()))?;
        let resample = gst::ElementFactory::make("audioresample")
            .build()
            .map_err(|_| MediaError::MissingElement("audioresample".into()))?;
        let capsfilter = gst::ElementFactory::make("capsfilter")
            .property(
                "caps",
                gst::Caps::builder("audio/x-raw")
                    .field("format", "S16LE")
                    .field("channels", 1i32)
                    .field("rate", crate::audio_dsp::DSP_SAMPLE_RATE)
                    .build(),
            )
            .build()
            .map_err(|_| MediaError::MissingElement("capsfilter".into()))?;
        let sink = gst::ElementFactory::make("fakesink")
            .property("sync", false)
            .build()
            .map_err(|_| MediaError::MissingElement("fakesink".into()))?;

        pipeline
            .add_many([&src, &q_cap, &convert, &resample, &capsfilter, &sink])
            .map_err(|e| MediaError::Pipeline(e.to_string()))?;
        gst::Element::link_many([&src, &q_cap, &convert, &resample, &capsfilter, &sink])
            .map_err(|e| MediaError::Pipeline(e.to_string()))?;

        let dsp_stats = std::sync::Arc::new(crate::audio_dsp::AudioDspStats::default());
        let track_raw_clip = audio_dsp.is_none();
        if let Some(dsp_cfg) = audio_dsp {
            let skip_external = crate::audio_dsp::is_external_processed_audio_source(mic_target);
            crate::audio_dsp::attach_s16le_mono_48k_denoiser_probe(
                &capsfilter,
                dsp_cfg,
                std::sync::Arc::clone(&dsp_stats),
                None,
                skip_external,
            );
        }

        let level_bits = std::sync::Arc::new(std::sync::atomic::AtomicU32::new(0));
        let slot = std::sync::Arc::clone(&level_bits);
        let stats_sink = std::sync::Arc::clone(&dsp_stats);
        if let Some(pad) = sink.static_pad("sink") {
            pad.add_probe(gst::PadProbeType::BUFFER, move |_, info| {
                if let Some(gst::PadProbeData::Buffer(buf)) = &info.data
                    && let Ok(map) = buf.map_readable()
                {
                    let bytes = map.as_slice();
                    let samples = bytes.len() / 2;
                    if samples > 0 {
                        let mut sum_sq: u64 = 0;
                        let mut peak: i32 = 0;
                        for chunk in bytes.as_chunks::<2>().0 {
                            let s = i16::from_le_bytes([chunk[0], chunk[1]]);
                            let si = i32::from(s);
                            let mag = si.abs();
                            if mag > peak {
                                peak = mag;
                            }
                            sum_sq += (si as i64 * si as i64) as u64;
                        }
                        if track_raw_clip {
                            let permille = ((peak as u64 * 1000) / 32_768).min(1000) as u32;
                            stats_sink
                                .input_peak_permille
                                .store(permille, std::sync::atomic::Ordering::Relaxed);
                            if peak >= crate::audio_dsp::MIC_CLIP_THRESHOLD_I16 {
                                stats_sink
                                    .clipped_frames
                                    .fetch_add(1, std::sync::atomic::Ordering::Relaxed);
                                let now_ms = std::time::SystemTime::now()
                                    .duration_since(std::time::UNIX_EPOCH)
                                    .map(|d| d.as_millis() as u64)
                                    .unwrap_or(0);
                                stats_sink
                                    .last_clip_unix_ms
                                    .store(now_ms, std::sync::atomic::Ordering::Relaxed);
                            }
                        }
                        let rms = ((sum_sq as f64) / (samples as f64)).sqrt();
                        let norm = ((rms / 8000.0).clamp(0.0, 1.0)) as f32;
                        slot.store(norm.to_bits(), std::sync::atomic::Ordering::Relaxed);
                    }
                }
                gst::PadProbeReturn::Ok
            });
        }

        pipeline
            .set_state(gst::State::Playing)
            .map_err(|e| MediaError::StateChange(e.to_string()))?;
        start_guard.disarm();
        Ok(Self {
            pipeline,
            level_bits,
            dsp_stats,
        })
    }

    /// Normalized microphone input level in `0.0..=1.0`.
    pub fn level(&self) -> f64 {
        f64::from(f32::from_bits(
            self.level_bits.load(std::sync::atomic::Ordering::Relaxed),
        ))
    }

    /// Returns `true` if raw microphone input clipped within the last `window_ms` milliseconds.
    pub fn is_clipping_recently(&self, window_ms: u64) -> bool {
        self.dsp_stats.is_clipping_recently(window_ms)
    }

    /// Live DSP/peak/clipping telemetry for this microphone monitor.
    pub fn dsp_stats(&self) -> std::sync::Arc<crate::audio_dsp::AudioDspStats> {
        std::sync::Arc::clone(&self.dsp_stats)
    }
}

impl Drop for MicLevelMonitor {
    fn drop(&mut self) {
        let _ = self.pipeline.set_state(gst::State::Null);
    }
}

pub use crate::audio_cues::{
    ChimeNote, NotificationSound, notification_sound_notes, notification_sound_theme_names,
    play_chime, play_melody, play_notification_chime, play_sound_cue, play_test_chime,
    synthesize_chime_pcm,
};
