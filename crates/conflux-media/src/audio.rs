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

/// A single note in a polyphonic harmonic notification chime.
#[derive(Debug, Clone, Copy)]
pub struct ChimeNote {
    /// Fundamental frequency in Hz.
    pub freq_hz: f64,
    /// Start offset from the beginning of the chime in milliseconds.
    pub start_ms: u64,
    /// Ringing duration of this note in milliseconds.
    pub duration_ms: u64,
    /// Exponential decay time constant in milliseconds.
    pub decay_ms: f64,
    /// Relative note gain (`0.0..=1.0`).
    pub gain: f64,
}

const CHIME_SAMPLE_RATE: u32 = 48_000;

/// Synthesizes a rich, bright, click-free polyphonic bell/marimba PCM buffer (`48 kHz`, mono `S16LE`).
///
/// Each note layers fundamental + harmonic partials (2×, 3×, 4×, 5.04× shimmer) with faster
/// upper-partial decay, a 5 ms raised-cosine attack, natural exponential decay, and gentle
/// `tanh` soft-limiting so chimes sound crisp and clearly audible without ever clipping.
pub fn synthesize_chime_pcm(notes: &[ChimeNote], master_gain: f64) -> Vec<i16> {
    if notes.is_empty() {
        return Vec::new();
    }
    let total_ms = notes
        .iter()
        .map(|n| n.start_ms.saturating_add(n.duration_ms))
        .max()
        .unwrap_or(0)
        .saturating_add(25);
    let total_samples = ((total_ms as usize) * (CHIME_SAMPLE_RATE as usize)) / 1000;
    if total_samples == 0 {
        return Vec::new();
    }

    let mut mix = vec![0.0f64; total_samples];
    let sr = CHIME_SAMPLE_RATE as f64;
    let two_pi = std::f64::consts::TAU;

    for note in notes {
        let start_idx = ((note.start_ms as usize) * (CHIME_SAMPLE_RATE as usize)) / 1000;
        let len_samples = ((note.duration_ms as usize) * (CHIME_SAMPLE_RATE as usize)) / 1000;
        if len_samples == 0 || start_idx >= total_samples {
            continue;
        }
        let end_idx = (start_idx + len_samples).min(total_samples);
        let attack_s = 0.005;
        let release_s = 0.015;
        let dur_s = (end_idx - start_idx) as f64 / sr;
        let decay_s = (note.decay_ms / 1000.0).max(0.025);

        for (i, slot) in mix[start_idx..end_idx].iter_mut().enumerate() {
            let t = i as f64 / sr;
            let attack = if t < attack_s {
                0.5 * (1.0 - (std::f64::consts::PI * t / attack_s).cos())
            } else {
                1.0
            };
            let rem = dur_s - t;
            let release = if rem < release_s {
                0.5 * (1.0 - (std::f64::consts::PI * rem.max(0.0) / release_s).cos())
            } else {
                1.0
            };
            let env_base = (-t / decay_s).exp();
            let env_upper = (-t / (decay_s * 0.45)).exp();
            let env_shimmer = (-t / (decay_s * 0.22)).exp();

            let w = two_pi * note.freq_hz * t;
            let sample = (1.00 * w.sin() * env_base
                + 0.42 * (2.0 * w).sin() * env_upper
                + 0.20 * (3.0 * w).sin() * env_upper
                + 0.10 * (4.0 * w).sin() * env_shimmer
                + 0.06 * (5.04 * w).sin() * env_shimmer)
                * attack
                * release
                * note.gain;
            *slot += sample;
        }
    }

    let gain = master_gain.clamp(0.0, 1.0);
    mix.into_iter()
        .map(|s| {
            // Smooth saturation prevents hard clipping while keeping chimes punchy & full
            let shaped = (s * gain * 1.15).tanh() * 0.92;
            (shaped * f64::from(i16::MAX))
                .round()
                .clamp(f64::from(i16::MIN), f64::from(i16::MAX)) as i16
        })
        .collect()
}

static LAST_CHIME_MS: std::sync::atomic::AtomicU64 = std::sync::atomic::AtomicU64::new(0);

/// Atomically claims the 150 ms global notification chime slot so concurrent events cannot flood
/// audio sinks.
fn try_acquire_chime_slot() -> bool {
    let now_ms = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map(|d| d.as_millis() as u64)
        .unwrap_or(0);
    let mut prev = LAST_CHIME_MS.load(std::sync::atomic::Ordering::Acquire);
    loop {
        if now_ms.saturating_sub(prev) < 150 {
            return false;
        }
        match LAST_CHIME_MS.compare_exchange_weak(
            prev,
            now_ms,
            std::sync::atomic::Ordering::AcqRel,
            std::sync::atomic::Ordering::Acquire,
        ) {
            Ok(_) => return true,
            Err(cur) => prev = cur,
        }
    }
}

/// Plays a non-blocking polyphonic harmonic chime melody on the chosen speaker.
/// Rate-limited to at most one chime every 150 ms so rapid meeting events never flood audio sinks.
pub fn play_melody(speaker_target: Option<&str>, notes: &'static [ChimeNote], master_gain: f64) {
    if !try_acquire_chime_slot() {
        return;
    }

    let pcm = synthesize_chime_pcm(notes, master_gain);
    if pcm.is_empty() {
        return;
    }
    let target = speaker_target.map(ToOwned::to_owned);
    std::thread::spawn(move || {
        let pipeline = gst::Pipeline::new();
        let guard = crate::pipeline::PipelineStartGuard::new_null_on_drop(&pipeline);
        let Ok(src_elem) = gst::ElementFactory::make("appsrc").build() else {
            return;
        };
        let Ok(appsrc) = src_elem.clone().downcast::<gstreamer_app::AppSrc>() else {
            return;
        };
        let caps = gst::Caps::builder("audio/x-raw")
            .field("format", "S16LE")
            .field("layout", "interleaved")
            .field("rate", CHIME_SAMPLE_RATE as i32)
            .field("channels", 1i32)
            .build();
        appsrc.set_caps(Some(&caps));
        appsrc.set_format(gst::Format::Time);
        appsrc.set_is_live(false);

        let Ok(conv) = gst::ElementFactory::make("audioconvert").build() else {
            return;
        };
        let Ok(resamp) = gst::ElementFactory::make("audioresample").build() else {
            return;
        };
        let Ok(sink) = crate::platform::make_audio_sink(target.as_deref(), true) else {
            return;
        };
        if pipeline
            .add_many([&src_elem, &conv, &resamp, &sink])
            .is_err()
        {
            return;
        }
        if gst::Element::link_many([&src_elem, &conv, &resamp, &sink]).is_err() {
            return;
        }

        let mut bytes = Vec::with_capacity(pcm.len() * 2);
        for s in &pcm {
            bytes.extend_from_slice(&s.to_le_bytes());
        }
        let duration_ns =
            (pcm.len() as u64).saturating_mul(1_000_000_000) / u64::from(CHIME_SAMPLE_RATE);
        let mut buf = gst::Buffer::from_slice(bytes);
        if let Some(buf_mut) = buf.get_mut() {
            buf_mut.set_pts(gst::ClockTime::ZERO);
            buf_mut.set_duration(gst::ClockTime::from_nseconds(duration_ns));
        }

        if pipeline.set_state(gst::State::Playing).is_ok() {
            let _ = appsrc.push_buffer(buf);
            let _ = appsrc.end_of_stream();
            if let Some(bus) = pipeline.bus() {
                let wait_ns = duration_ns.saturating_add(450_000_000);
                let _ = bus.timed_pop_filtered(
                    Some(gst::ClockTime::from_nseconds(wait_ns)),
                    &[gst::MessageType::Eos, gst::MessageType::Error],
                );
            } else {
                std::thread::sleep(std::time::Duration::from_nanos(duration_ns + 80_000_000));
            }
        }
        drop(guard);
    });
}

/// Plays a short non-blocking harmonic chime on the chosen speaker (backward-compatible helper).
pub fn play_chime(speaker_target: Option<&str>, freq_hz: f64, duration_ms: u64, volume: f64) {
    if !try_acquire_chime_slot() {
        return;
    }
    let notes = [ChimeNote {
        freq_hz,
        start_ms: 0,
        duration_ms: duration_ms.max(120),
        decay_ms: (duration_ms as f64 * 0.55).max(80.0),
        gain: 1.0,
    }];
    let pcm = synthesize_chime_pcm(&notes, (volume * 2.4).clamp(0.25, 0.72));
    if pcm.is_empty() {
        return;
    }
    let target = speaker_target.map(ToOwned::to_owned);
    std::thread::spawn(move || {
        let pipeline = gst::Pipeline::new();
        let guard = crate::pipeline::PipelineStartGuard::new_null_on_drop(&pipeline);
        let Ok(src_elem) = gst::ElementFactory::make("appsrc").build() else {
            return;
        };
        let Ok(appsrc) = src_elem.clone().downcast::<gstreamer_app::AppSrc>() else {
            return;
        };
        let caps = gst::Caps::builder("audio/x-raw")
            .field("format", "S16LE")
            .field("layout", "interleaved")
            .field("rate", CHIME_SAMPLE_RATE as i32)
            .field("channels", 1i32)
            .build();
        appsrc.set_caps(Some(&caps));
        appsrc.set_format(gst::Format::Time);
        appsrc.set_is_live(false);
        let Ok(conv) = gst::ElementFactory::make("audioconvert").build() else {
            return;
        };
        let Ok(resamp) = gst::ElementFactory::make("audioresample").build() else {
            return;
        };
        let Ok(sink) = crate::platform::make_audio_sink(target.as_deref(), true) else {
            return;
        };
        if pipeline
            .add_many([&src_elem, &conv, &resamp, &sink])
            .is_err()
            || gst::Element::link_many([&src_elem, &conv, &resamp, &sink]).is_err()
        {
            return;
        }
        let mut bytes = Vec::with_capacity(pcm.len() * 2);
        for s in &pcm {
            bytes.extend_from_slice(&s.to_le_bytes());
        }
        let duration_ns =
            (pcm.len() as u64).saturating_mul(1_000_000_000) / u64::from(CHIME_SAMPLE_RATE);
        let mut buf = gst::Buffer::from_slice(bytes);
        if let Some(buf_mut) = buf.get_mut() {
            buf_mut.set_pts(gst::ClockTime::ZERO);
            buf_mut.set_duration(gst::ClockTime::from_nseconds(duration_ns));
        }
        if pipeline.set_state(gst::State::Playing).is_ok() {
            let _ = appsrc.push_buffer(buf);
            let _ = appsrc.end_of_stream();
            if let Some(bus) = pipeline.bus() {
                let _ = bus.timed_pop_filtered(
                    Some(gst::ClockTime::from_nseconds(duration_ns + 400_000_000)),
                    &[gst::MessageType::Eos, gst::MessageType::Error],
                );
            }
        }
        drop(guard);
    });
}

/// Distinct pleasant harmonic audio cues for configurable meeting notifications.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum NotificationSound {
    Chat,
    ParticipantJoined,
    ParticipantLeft,
    HandRaised,
    LobbyAdmitted,
    ConnectionAlert,
}

const TEST_CHIME_NOTES: &[ChimeNote] = &[
    ChimeNote {
        freq_hz: 587.33,
        start_ms: 0,
        duration_ms: 280,
        decay_ms: 170.0,
        gain: 0.85,
    }, // D5
    ChimeNote {
        freq_hz: 739.99,
        start_ms: 85,
        duration_ms: 300,
        decay_ms: 185.0,
        gain: 0.90,
    }, // F#5
    ChimeNote {
        freq_hz: 880.00,
        start_ms: 170,
        duration_ms: 340,
        decay_ms: 210.0,
        gain: 0.95,
    }, // A5
    ChimeNote {
        freq_hz: 1174.66,
        start_ms: 255,
        duration_ms: 380,
        decay_ms: 240.0,
        gain: 1.0,
    }, // D6
];

const CHAT_NOTES: &[ChimeNote] = &[
    ChimeNote {
        freq_hz: 659.25,
        start_ms: 0,
        duration_ms: 170,
        decay_ms: 95.0,
        gain: 0.92,
    }, // E5
    ChimeNote {
        freq_hz: 987.77,
        start_ms: 75,
        duration_ms: 240,
        decay_ms: 145.0,
        gain: 1.0,
    }, // B5
];

const JOIN_NOTES: &[ChimeNote] = &[
    ChimeNote {
        freq_hz: 523.25,
        start_ms: 0,
        duration_ms: 220,
        decay_ms: 130.0,
        gain: 0.85,
    }, // C5
    ChimeNote {
        freq_hz: 659.25,
        start_ms: 80,
        duration_ms: 240,
        decay_ms: 145.0,
        gain: 0.92,
    }, // E5
    ChimeNote {
        freq_hz: 783.99,
        start_ms: 160,
        duration_ms: 300,
        decay_ms: 185.0,
        gain: 1.0,
    }, // G5
];

const LEAVE_NOTES: &[ChimeNote] = &[
    ChimeNote {
        freq_hz: 783.99,
        start_ms: 0,
        duration_ms: 190,
        decay_ms: 115.0,
        gain: 0.90,
    }, // G5
    ChimeNote {
        freq_hz: 587.33,
        start_ms: 95,
        duration_ms: 260,
        decay_ms: 160.0,
        gain: 0.92,
    }, // D5
];

const HAND_RAISED_NOTES: &[ChimeNote] = &[
    ChimeNote {
        freq_hz: 880.00,
        start_ms: 0,
        duration_ms: 210,
        decay_ms: 120.0,
        gain: 0.95,
    }, // A5
    ChimeNote {
        freq_hz: 1318.51,
        start_ms: 90,
        duration_ms: 310,
        decay_ms: 185.0,
        gain: 1.0,
    }, // E6
];

const LOBBY_ADMITTED_NOTES: &[ChimeNote] = &[
    ChimeNote {
        freq_hz: 739.99,
        start_ms: 0,
        duration_ms: 220,
        decay_ms: 135.0,
        gain: 0.88,
    }, // F#5
    ChimeNote {
        freq_hz: 932.33,
        start_ms: 90,
        duration_ms: 250,
        decay_ms: 155.0,
        gain: 0.94,
    }, // A#5
    ChimeNote {
        freq_hz: 1108.73,
        start_ms: 180,
        duration_ms: 340,
        decay_ms: 210.0,
        gain: 1.0,
    }, // C#6
];

const CONNECTION_ALERT_NOTES: &[ChimeNote] = &[
    ChimeNote {
        freq_hz: 587.33,
        start_ms: 0,
        duration_ms: 190,
        decay_ms: 110.0,
        gain: 0.95,
    }, // D5
    ChimeNote {
        freq_hz: 440.00,
        start_ms: 140,
        duration_ms: 280,
        decay_ms: 165.0,
        gain: 1.0,
    }, // A4
];

/// Returns the musical motif notes and master gain for a [`NotificationSound`].
pub fn notification_sound_notes(cue: NotificationSound) -> (&'static [ChimeNote], f64) {
    match cue {
        NotificationSound::Chat => (CHAT_NOTES, 0.56),
        NotificationSound::ParticipantJoined => (JOIN_NOTES, 0.52),
        NotificationSound::ParticipantLeft => (LEAVE_NOTES, 0.48),
        NotificationSound::HandRaised => (HAND_RAISED_NOTES, 0.58),
        NotificationSound::LobbyAdmitted => (LOBBY_ADMITTED_NOTES, 0.60),
        NotificationSound::ConnectionAlert => (CONNECTION_ALERT_NOTES, 0.62),
    }
}

/// Resolves a native open-source Linux desktop sound-theme audio file (e.g. `Yaru` or
/// `sound-theme-freedesktop` `.oga`/`.ogg`/`.wav`) matching the requested cue names.
fn resolve_sound_theme_file(candidates: &[&str]) -> Option<std::path::PathBuf> {
    if crate::platform::fake_media_enabled() {
        return None;
    }
    let mut base_dirs: Vec<std::path::PathBuf> = Vec::new();
    if let Ok(xdg) = std::env::var("XDG_DATA_HOME")
        && !xdg.trim().is_empty()
    {
        base_dirs.push(std::path::PathBuf::from(xdg).join("sounds"));
    } else if let Ok(home) = std::env::var("HOME")
        && !home.trim().is_empty()
    {
        base_dirs.push(std::path::PathBuf::from(home).join(".local/share/sounds"));
    }
    if let Ok(xdg_dirs) = std::env::var("XDG_DATA_DIRS") {
        for d in xdg_dirs.split(':').filter(|s| !s.trim().is_empty()) {
            base_dirs.push(std::path::PathBuf::from(d).join("sounds"));
        }
    }
    for fallback in ["/usr/local/share/sounds", "/usr/share/sounds"] {
        let p = std::path::PathBuf::from(fallback);
        if !base_dirs.contains(&p) {
            base_dirs.push(p);
        }
    }
    // Prefer the active desktop/user sound theme if configured, then Freedesktop & cross-DE fallbacks.
    let mut themes: Vec<String> = Vec::with_capacity(6);
    if let Ok(env_theme) = std::env::var("CONFLUX_SOUND_THEME")
        && !env_theme.trim().is_empty()
    {
        themes.push(env_theme.trim().to_string());
    }
    for t in ["freedesktop", "ocean", "oxygen", "Yaru", "gnome"] {
        if !themes.iter().any(|x| x == t) {
            themes.push(t.to_string());
        }
    }
    let exts = ["oga", "ogg", "wav"];
    for theme in &themes {
        for dir in &base_dirs {
            let stereo = dir.join(theme).join("stereo");
            if !stereo.is_dir() {
                continue;
            }
            for name in candidates {
                for ext in exts {
                    let path = stereo.join(format!("{name}.{ext}"));
                    if path.is_file() {
                        return Some(path);
                    }
                }
            }
        }
    }
    None
}

/// Returns the freedesktop sound-theme event names for a [`NotificationSound`].
pub fn notification_sound_theme_names(cue: NotificationSound) -> &'static [&'static str] {
    match cue {
        NotificationSound::Chat => &["message-new-instant", "message", "dialog-information"],
        NotificationSound::ParticipantJoined => &["device-added", "service-login", "complete"],
        NotificationSound::ParticipantLeft => &["device-removed", "service-logout"],
        NotificationSound::HandRaised => &["bell", "dialog-question", "dialog-information"],
        NotificationSound::LobbyAdmitted => &["complete", "dialog-information"],
        NotificationSound::ConnectionAlert => &["dialog-warning", "dialog-error", "bell"],
    }
}

/// Plays an audio file (e.g. `.oga` / `.ogg` / `.wav` from `Yaru` or `sound-theme-freedesktop`)
/// on the user's selected Conflux speaker device via GStreamer. Returns `true` if spawned cleanly.
fn try_play_sound_file(speaker_target: Option<&str>, path: std::path::PathBuf) -> bool {
    if !try_acquire_chime_slot() {
        return true;
    }
    let target = speaker_target.map(ToOwned::to_owned);
    std::thread::spawn(move || {
        let pipeline = gst::Pipeline::new();
        let guard = crate::pipeline::PipelineStartGuard::new_null_on_drop(&pipeline);
        let Ok(src) = gst::ElementFactory::make("filesrc")
            .property("location", path.to_string_lossy().as_ref())
            .build()
        else {
            return;
        };
        let Ok(decode) = gst::ElementFactory::make("decodebin").build() else {
            return;
        };
        let Ok(conv) = gst::ElementFactory::make("audioconvert").build() else {
            return;
        };
        let Ok(resamp) = gst::ElementFactory::make("audioresample").build() else {
            return;
        };
        let Ok(sink) = crate::platform::make_audio_sink(target.as_deref(), true) else {
            return;
        };
        if pipeline
            .add_many([&src, &decode, &conv, &resamp, &sink])
            .is_err()
            || src.link(&decode).is_err()
            || gst::Element::link_many([&conv, &resamp, &sink]).is_err()
        {
            return;
        }
        let conv_weak = conv.downgrade();
        decode.connect_pad_added(move |_, src_pad| {
            let Some(conv_el) = conv_weak.upgrade() else {
                return;
            };
            if let Some(sink_pad) = conv_el.static_pad("sink")
                && !sink_pad.is_linked()
            {
                let _ = src_pad.link(&sink_pad);
            }
        });
        if pipeline.set_state(gst::State::Playing).is_ok()
            && let Some(bus) = pipeline.bus()
        {
            let _ = bus.timed_pop_filtered(
                Some(gst::ClockTime::from_seconds(4)),
                &[gst::MessageType::Eos, gst::MessageType::Error],
            );
        }
        drop(guard);
    });
    true
}

/// Plays a crisp open-source desktop speaker test sound (`complete.oga` / `audio-channel-front-center.oga`),
/// falling back to the synthesized arpeggio only when no system sound theme is installed.
pub fn play_test_chime(speaker_target: Option<&str>) {
    if let Some(path) =
        resolve_sound_theme_file(&["complete", "audio-channel-front-center", "bell"])
    {
        let _ = try_play_sound_file(speaker_target, path);
        return;
    }
    play_melody(speaker_target, TEST_CHIME_NOTES, 0.62);
}

/// Plays a crisp notification sound from the active open-source desktop sound theme
/// (`Yaru` / `sound-theme-freedesktop`), falling back to a synthesized chime if unavailable.
pub fn play_notification_chime(speaker_target: Option<&str>) {
    play_sound_cue(speaker_target, NotificationSound::Chat);
}

/// Plays a distinct open-source desktop notification sound for a specific meeting event on the
/// selected Conflux speaker, falling back to a synthesized chime only if no theme is installed.
pub fn play_sound_cue(speaker_target: Option<&str>, cue: NotificationSound) {
    if let Some(path) = resolve_sound_theme_file(notification_sound_theme_names(cue)) {
        let _ = try_play_sound_file(speaker_target, path);
        return;
    }
    let (notes, gain) = notification_sound_notes(cue);
    play_melody(speaker_target, notes, gain);
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn synthesize_notification_chimes_produce_rich_click_free_pcm() {
        let cues = [
            NotificationSound::Chat,
            NotificationSound::ParticipantJoined,
            NotificationSound::ParticipantLeft,
            NotificationSound::HandRaised,
            NotificationSound::LobbyAdmitted,
            NotificationSound::ConnectionAlert,
        ];
        for cue in cues {
            let (notes, gain) = notification_sound_notes(cue);
            let pcm = synthesize_chime_pcm(notes, gain);
            assert!(
                pcm.len() >= 10_000,
                "chime {cue:?} too short ({} samples)",
                pcm.len()
            );
            // Smooth attack/release guarantees near-zero boundary samples (zero click)
            assert!(pcm[0].abs() < 64, "click at start of {cue:?}: {}", pcm[0]);
            assert!(
                pcm[pcm.len() - 1].abs() < 64,
                "click at end of {cue:?}: {}",
                pcm[pcm.len() - 1]
            );
            let peak = pcm.iter().map(|s| s.unsigned_abs()).max().unwrap_or(0);
            let rms = (pcm
                .iter()
                .map(|s| f64::from(*s) * f64::from(*s))
                .sum::<f64>()
                / pcm.len() as f64)
                .sqrt();
            // Must be clearly audible (ramped-up peak & RMS) yet never hard-clip at i16::MAX
            assert!(
                peak > 10_000 && peak < 32_000,
                "unexpected peak for {cue:?}: {peak}"
            );
            assert!(
                rms > 2_000.0,
                "chime {cue:?} still too quiet (rms={rms:.1})"
            );
        }
        let test_pcm = synthesize_chime_pcm(TEST_CHIME_NOTES, 0.62);
        assert!(test_pcm.len() > 25_000);
    }

    #[test]
    fn notification_sound_theme_names_cover_all_cues() {
        for cue in [
            NotificationSound::Chat,
            NotificationSound::ParticipantJoined,
            NotificationSound::ParticipantLeft,
            NotificationSound::HandRaised,
            NotificationSound::LobbyAdmitted,
            NotificationSound::ConnectionAlert,
        ] {
            let names = notification_sound_theme_names(cue);
            assert!(!names.is_empty(), "empty sound theme names for {cue:?}");
            if let Some(path) = resolve_sound_theme_file(names) {
                assert!(
                    path.is_file(),
                    "resolved sound theme path must exist: {}",
                    path.display()
                );
            }
        }
    }
}
