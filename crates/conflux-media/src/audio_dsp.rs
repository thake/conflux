//! Protocol-independent real-time voice processing shared across all conferencing protocols
//! (SfB 2019 G.722, BBB 3.0 SFU Opus, BBB 4.0 LiveKit Opus, Standalone LiveKit Opus, and local
//! microphone test):
//!
//! 1. **Acoustic Echo Cancellation (AEC3) + Auto Gain Control (AGC) + High-Pass Filter** via
//!    GStreamer's `webrtcdsp` + `webrtcechoprobe` (with automatic skip when the user selects an
//!    already-processed PipeWire virtual source like EasyEffects or `module-echo-cancel`).
//! 2. **AI Noise Suppression** at 48 kHz mono `S16LE` (before protocol-specific encoding):
//!    - **`AiStudio` (Default):** Pure-Rust **DeepFilterNet3** (`deep-filter-rt`, `tract` CPU)
//!    - **`AiFast`:** Pure-Rust **RNNoise** (`nnnoiseless`, <1% CPU)
//!    - **`Standard`:** Built-in WebRTC noise suppression inside `webrtcdsp`
//!    - **`Off`:** Bit-exact passthrough

use deep_filter_rt::tract::{DfParams, DfTract, RuntimeParams};
use gstreamer as gst;
use gstreamer::prelude::*;
use ndarray::Array2;
use nnnoiseless::DenoiseState;
use std::collections::VecDeque;
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::sync::{Arc, Mutex, RwLock};
use tracing::{info, warn};

/// Fixed 10 ms frame length at 48 kHz shared by both DeepFilterNet3 and RNNoise.
pub const DSP_SAMPLE_RATE: i32 = 48_000;
pub const DSP_FRAME_SAMPLES: usize = 480;

/// Selectable microphone noise suppression engine.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum NoiseSuppressionMode {
    /// No noise suppression (raw microphone signal).
    Off,
    /// Classic WebRTC spectral noise suppression inside `webrtcdsp`.
    Standard,
    /// Lightweight pure-Rust RNNoise (`nnnoiseless`, <1% CPU, 10 ms latency).
    AiFast,
    /// Studio-grade pure-Rust DeepFilterNet3 (`deep-filter-rt`, 48 kHz full-band).
    #[default]
    AiStudio,
}

impl NoiseSuppressionMode {
    pub fn as_key(self) -> &'static str {
        match self {
            Self::Off => "off",
            Self::Standard => "standard",
            Self::AiFast => "ai_fast",
            Self::AiStudio => "ai_studio",
        }
    }

    pub fn from_key(key: &str) -> Self {
        match key.trim().to_ascii_lowercase().as_str() {
            "off" | "none" => Self::Off,
            "standard" | "webrtc" => Self::Standard,
            "ai_fast" | "rnnoise" | "fast" => Self::AiFast,
            "ai_studio" | "deepfilternet" | "studio" => Self::AiStudio,
            _ => Self::AiStudio,
        }
    }
}

/// Protocol-independent microphone voice processing configuration.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct AudioProcessingConfig {
    pub echo_cancellation: bool,
    pub auto_gain_control: bool,
    pub high_pass_filter: bool,
    pub noise_suppression: NoiseSuppressionMode,
}

impl Default for AudioProcessingConfig {
    fn default() -> Self {
        Self {
            echo_cancellation: true,
            auto_gain_control: true,
            high_pass_filter: true,
            noise_suppression: NoiseSuppressionMode::AiStudio,
        }
    }
}

/// Thread-safe handle shared between the GTK4 UI and live GStreamer audio pipelines so
/// noise suppression modes can be hot-switched mid-call without restarting the audio stream.
pub type SharedAudioProcessing = Arc<RwLock<AudioProcessingConfig>>;

pub fn new_shared_audio_processing(initial: AudioProcessingConfig) -> SharedAudioProcessing {
    Arc::new(RwLock::new(initial))
}

/// Live atomic telemetry counters for verifying active audio DSP engines at runtime and in E2E tests.
#[derive(Debug, Default)]
pub struct AudioDspStats {
    pub webrtcdsp_active: AtomicBool,
    pub bypassed_for_external_source: AtomicBool,
    pub df3_frames: AtomicU64,
    pub rnnoise_frames: AtomicU64,
    pub passthrough_frames: AtomicU64,
}

impl AudioDspStats {
    pub fn df3_frame_count(&self) -> u64 {
        self.df3_frames.load(Ordering::Relaxed)
    }

    pub fn rnnoise_frame_count(&self) -> u64 {
        self.rnnoise_frames.load(Ordering::Relaxed)
    }

    pub fn passthrough_frame_count(&self) -> u64 {
        self.passthrough_frames.load(Ordering::Relaxed)
    }

    pub fn is_webrtcdsp_active(&self) -> bool {
        self.webrtcdsp_active.load(Ordering::Relaxed)
    }
}

/// Returns `true` when the selected microphone appears to be an already-processed PipeWire /
/// PulseAudio virtual source (such as EasyEffects or `module-echo-cancel`), so Conflux skips
/// redundant in-app AEC/NS and avoids double-processing artifacts.
pub fn is_external_processed_audio_source(device_name: Option<&str>) -> bool {
    let Some(name) = device_name else {
        return false;
    };
    let lower = name.to_ascii_lowercase();
    [
        "easyeffects",
        "easy effects",
        "echo_cancel",
        "echo-cancel",
        "echo cancellation",
        "rnnoise",
        "deepfilter",
        "deep_filter",
        "noise_suppress",
        "noise-suppress",
    ]
    .iter()
    .any(|needle| lower.contains(needle))
}

/// Builds a configured GStreamer `webrtcdsp` element when any WebRTC DSP stage is enabled and
/// `gst-plugins-bad`'s `webrtcdsp` plugin is available.
///
/// Notice that `noise-suppression` inside `webrtcdsp` is enabled **only** when
/// `config.noise_suppression == NoiseSuppressionMode::Standard` so we never double-suppress audio
/// when DeepFilterNet3 (`AiStudio`) or RNNoise (`AiFast`) runs right after `webrtcdsp`.
pub fn build_webrtc_dsp(
    config: &AudioProcessingConfig,
    echo_probe_name: Option<&str>,
    skip_external: bool,
) -> Option<gst::Element> {
    if skip_external {
        return None;
    }
    let want_ns = config.noise_suppression == NoiseSuppressionMode::Standard;
    let want_aec = config.echo_cancellation && echo_probe_name.is_some();

    let mut builder = gst::ElementFactory::make("webrtcdsp")
        .property("echo-cancel", want_aec)
        .property("gain-control", config.auto_gain_control)
        .property("high-pass-filter", config.high_pass_filter)
        .property("noise-suppression", want_ns);
    if let Some(probe) = echo_probe_name {
        builder = builder.property("probe", probe);
    }
    match builder.build() {
        Ok(el) => {
            info!(
                aec = want_aec,
                agc = config.auto_gain_control,
                hpf = config.high_pass_filter,
                webrtc_ns = want_ns,
                probe = ?echo_probe_name,
                "Enabled GStreamer webrtcdsp voice preprocessing"
            );
            Some(el)
        }
        Err(e) => {
            warn!(error = %e, "GStreamer webrtcdsp unavailable; continuing without WebRTC AEC/AGC");
            None
        }
    }
}

/// Builds a GStreamer `webrtcechoprobe` element registered under `probe_name` so `webrtcdsp`
/// captures the far-end playback reference for Acoustic Echo Cancellation.
pub fn build_webrtc_echo_probe(probe_name: &str) -> Option<gst::Element> {
    match gst::ElementFactory::make("webrtcechoprobe")
        .name(probe_name)
        .build()
    {
        Ok(el) => Some(el),
        Err(e) => {
            warn!(error = %e, probe = probe_name, "GStreamer webrtcechoprobe unavailable");
            None
        }
    }
}

/// Stateful 48 kHz mono `S16LE` neural speech denoiser supporting live hot-switching between
/// DeepFilterNet3 (`AiStudio`), RNNoise (`AiFast`), and passthrough (`Off` / `Standard`).
pub struct SpeechDenoiser {
    df3: Option<DfTract>,
    df3_failed: bool,
    rnnoise: Option<Box<DenoiseState<'static>>>,
    last_mode: NoiseSuppressionMode,
    in_queue: VecDeque<i16>,
    out_queue: VecDeque<i16>,
    df_in: Array2<f32>,
    df_out: Array2<f32>,
    rnn_in: [f32; DSP_FRAME_SAMPLES],
    rnn_out: [f32; DSP_FRAME_SAMPLES],
}

impl Default for SpeechDenoiser {
    fn default() -> Self {
        Self::new()
    }
}

impl SpeechDenoiser {
    pub fn new() -> Self {
        Self {
            df3: None,
            df3_failed: false,
            rnnoise: None,
            last_mode: NoiseSuppressionMode::Off,
            in_queue: VecDeque::with_capacity(DSP_FRAME_SAMPLES * 2),
            out_queue: VecDeque::with_capacity(DSP_FRAME_SAMPLES * 2),
            df_in: Array2::zeros((1, DSP_FRAME_SAMPLES)),
            df_out: Array2::zeros((1, DSP_FRAME_SAMPLES)),
            rnn_in: [0.0; DSP_FRAME_SAMPLES],
            rnn_out: [0.0; DSP_FRAME_SAMPLES],
        }
    }

    fn ensure_df3(&mut self) {
        if self.df3.is_none() && !self.df3_failed {
            let init = std::panic::catch_unwind(|| {
                let rp = RuntimeParams::default_with_ch(1).with_post_filter(0.02);
                DfTract::new(DfParams::default(), &rp)
            });
            match init {
                Ok(Ok(model)) => {
                    info!(
                        hop_size = model.hop_size,
                        delay_samples = model.delay(),
                        "Loaded DeepFilterNet3 (AI Studio) neural speech denoiser"
                    );
                    self.df3 = Some(model);
                }
                Ok(Err(e)) => {
                    warn!(error = %e, "DeepFilterNet3 initialization failed; falling back to RNNoise");
                    self.df3_failed = true;
                }
                Err(_) => {
                    warn!("DeepFilterNet3 initialization panicked; falling back to RNNoise");
                    self.df3_failed = true;
                }
            }
        }
    }

    /// Pre-loads the neural model weights for `mode` ahead of the first captured PCM buffer.
    pub fn prewarm(&mut self, mode: NoiseSuppressionMode) {
        match mode {
            NoiseSuppressionMode::AiStudio => self.ensure_df3(),
            NoiseSuppressionMode::AiFast => self.ensure_rnnoise(),
            NoiseSuppressionMode::Off | NoiseSuppressionMode::Standard => {}
        }
    }

    fn ensure_rnnoise(&mut self) {
        if self.rnnoise.is_none() {
            info!("Loaded RNNoise (AI Fast) neural speech denoiser");
            self.rnnoise = Some(DenoiseState::new());
        }
    }

    /// Processes one exact 480-sample (`10 ms`) frame from `src` into `dst`.
    fn process_hop(
        &mut self,
        src: &[i16; DSP_FRAME_SAMPLES],
        dst: &mut [i16; DSP_FRAME_SAMPLES],
        mode: NoiseSuppressionMode,
        stats: Option<&AudioDspStats>,
    ) {
        let effective_mode = if mode == NoiseSuppressionMode::AiStudio && self.df3_failed {
            NoiseSuppressionMode::AiFast
        } else {
            mode
        };

        match effective_mode {
            NoiseSuppressionMode::AiStudio => {
                if let Some(row) = self.df_in.as_slice_mut() {
                    for (d, &s) in row.iter_mut().zip(src.iter()) {
                        *d = normalize_s16_for_df3(s);
                    }
                }
                self.ensure_df3();
                let ok = if let Some(df) = self.df3.as_mut() {
                    df.process(self.df_in.view(), self.df_out.view_mut())
                        .is_ok()
                } else {
                    false
                };
                if ok {
                    if let Some(row) = self.df_out.as_slice() {
                        for (d, &v) in dst.iter_mut().zip(row.iter()) {
                            *d = (v * 32768.0).clamp(-32768.0, 32767.0) as i16;
                        }
                    }
                    if let Some(s) = stats {
                        s.df3_frames.fetch_add(1, Ordering::Relaxed);
                    }
                } else {
                    dst.copy_from_slice(src);
                }
            }
            NoiseSuppressionMode::AiFast => {
                for (d, &s) in self.rnn_in.iter_mut().zip(src.iter()) {
                    *d = f32::from(s);
                }
                self.ensure_rnnoise();
                if let Some(rnn) = self.rnnoise.as_mut() {
                    let _vad = rnn.process_frame(&mut self.rnn_out, &self.rnn_in);
                }
                for (d, &v) in dst.iter_mut().zip(self.rnn_out.iter()) {
                    *d = v.clamp(-32768.0, 32767.0) as i16;
                }
                if let Some(s) = stats {
                    s.rnnoise_frames.fetch_add(1, Ordering::Relaxed);
                }
            }
            NoiseSuppressionMode::Off | NoiseSuppressionMode::Standard => {
                dst.copy_from_slice(src);
            }
        }
    }

    /// Clears buffered input/output frame queues (e.g. when the microphone is muted so stale
    /// pre-mute voice samples are not flushed after unmuting).
    pub fn reset_queues(&mut self) {
        self.in_queue.clear();
        self.out_queue.clear();
    }

    #[cfg(test)]
    pub(crate) fn has_df3_loaded(&self) -> bool {
        self.df3.is_some()
    }

    #[cfg(test)]
    pub(crate) fn has_rnnoise_loaded(&self) -> bool {
        self.rnnoise.is_some()
    }

    /// Processes an in-place slice of 48 kHz mono `S16LE` samples according to `mode`,
    /// preserving exact buffer length across arbitrary chunk sizes.
    pub fn process_i16_in_place(
        &mut self,
        samples: &mut [i16],
        mode: NoiseSuppressionMode,
        stats: Option<&AudioDspStats>,
    ) {
        if samples.is_empty() {
            return;
        }
        if matches!(
            mode,
            NoiseSuppressionMode::Off | NoiseSuppressionMode::Standard
        ) {
            if self.last_mode != mode {
                self.in_queue.clear();
                self.out_queue.clear();
                // Release heavy neural model weights (~20-40 MB for DeepFilterNet3) immediately
                // when switching to passthrough / Standard WebRTC NS.
                self.df3 = None;
                self.rnnoise = None;
                self.last_mode = mode;
            }
            if let Some(s) = stats {
                s.passthrough_frames.fetch_add(1, Ordering::Relaxed);
            }
            return;
        }

        if self.last_mode != mode {
            self.in_queue.clear();
            self.out_queue.clear();
            if mode != NoiseSuppressionMode::AiStudio {
                self.df3 = None;
            }
            if mode != NoiseSuppressionMode::AiFast {
                self.rnnoise = None;
            }
            self.last_mode = mode;
        }

        // Zero-copy, zero-queue fast path for exact 10 ms / 20 ms GStreamer buffers (multiples of 480).
        if self.in_queue.is_empty()
            && self.out_queue.is_empty()
            && samples.len().is_multiple_of(DSP_FRAME_SAMPLES)
        {
            let mut out_hop = [0i16; DSP_FRAME_SAMPLES];
            let (hops, _) = samples.as_chunks_mut::<DSP_FRAME_SAMPLES>();
            for chunk in hops {
                self.process_hop(chunk, &mut out_hop, mode, stats);
                chunk.copy_from_slice(&out_hop);
            }
            return;
        }

        self.in_queue.extend(samples.iter().copied());

        let mut in_hop = [0i16; DSP_FRAME_SAMPLES];
        let mut out_hop = [0i16; DSP_FRAME_SAMPLES];
        while self.in_queue.len() >= DSP_FRAME_SAMPLES {
            for slot in &mut in_hop {
                *slot = self.in_queue.pop_front().unwrap_or(0);
            }
            self.process_hop(&in_hop, &mut out_hop, mode, stats);
            self.out_queue.extend(out_hop);
        }

        // Preserve exact output sample count even when GStreamer delivers non-multiples of 480.
        if self.out_queue.len() >= samples.len() {
            for dst in samples.iter_mut() {
                *dst = self.out_queue.pop_front().unwrap_or(0);
            }
        } else {
            let pad = samples.len() - self.out_queue.len();
            for dst in samples.iter_mut().take(pad) {
                *dst = 0;
            }
            for dst in samples.iter_mut().skip(pad) {
                *dst = self.out_queue.pop_front().unwrap_or(0);
            }
        }
    }
}

/// Attaches the protocol-independent neural speech denoiser pad probe onto the `"src"` pad of a
/// `capsfilter` producing `audio/x-raw,format=S16LE,rate=48000,channels=1`.
///
/// When `skip_for_external_source` is `true` (e.g. EasyEffects / PipeWire virtual AEC mic),
/// or when `muted` is `true`, the probe returns immediately with zero CPU overhead.
pub fn attach_s16le_mono_48k_denoiser_probe(
    capsfilter: &gst::Element,
    config: SharedAudioProcessing,
    stats: Arc<AudioDspStats>,
    muted: Option<Arc<AtomicBool>>,
    skip_for_external_source: bool,
) {
    attach_s16le_mono_48k_denoiser_probe_with_dsp(
        capsfilter,
        config,
        stats,
        muted,
        skip_for_external_source,
        None,
        false,
    );
}

/// Attaches the neural speech denoiser pad probe AND dynamically synchronizes an upstream
/// `webrtcdsp` element's properties (`noise-suppression`, `echo-cancel`, `gain-control`,
/// `high-pass-filter`) whenever [`SharedAudioProcessing`] changes mid-call.
pub fn attach_s16le_mono_48k_denoiser_probe_with_dsp(
    capsfilter: &gst::Element,
    config: SharedAudioProcessing,
    stats: Arc<AudioDspStats>,
    muted: Option<Arc<AtomicBool>>,
    skip_for_external_source: bool,
    webrtc_dsp: Option<&gst::Element>,
    has_echo_probe: bool,
) {
    let Some(pad) = capsfilter.static_pad("src") else {
        return;
    };
    if skip_for_external_source {
        stats
            .bypassed_for_external_source
            .store(true, Ordering::Relaxed);
        return;
    }

    let dsp_weak = webrtc_dsp.map(|el| el.downgrade());
    let initial_cfg = config.read().map(|c| c.clone()).unwrap_or_default();
    let mut initial_denoiser = SpeechDenoiser::new();
    // Pre-warm neural weights on worker threads (call audio start) so the first live PCM buffer
    // never stalls capture; keep GTK main thread (pre-join monitor) non-blocking via queue.
    if std::thread::current().name() != Some("main") {
        initial_denoiser.prewarm(initial_cfg.noise_suppression);
    }
    let denoiser = Arc::new(Mutex::new((
        initial_denoiser,
        Vec::<i16>::with_capacity(DSP_FRAME_SAMPLES * 2),
        initial_cfg,
        false,
    )));
    pad.add_probe(gst::PadProbeType::BUFFER, move |_, info| {
        let is_muted = muted.as_ref().is_some_and(|m| m.load(Ordering::Relaxed));
        let cur_cfg = config.read().map(|c| c.clone()).unwrap_or_default();
        let mode = cur_cfg.noise_suppression;

        if let Ok(mut guard) = denoiser.lock() {
            let (proc, pcm, last_cfg, was_muted) = &mut *guard;
            if *last_cfg != cur_cfg {
                if let Some(ref weak) = dsp_weak
                    && let Some(el) = weak.upgrade()
                {
                    let want_ns = cur_cfg.noise_suppression == NoiseSuppressionMode::Standard;
                    let want_aec = cur_cfg.echo_cancellation && has_echo_probe;
                    el.set_property("noise-suppression", want_ns);
                    el.set_property("echo-cancel", want_aec);
                    el.set_property("gain-control", cur_cfg.auto_gain_control);
                    el.set_property("high-pass-filter", cur_cfg.high_pass_filter);
                }
                *last_cfg = cur_cfg;
            }
            if is_muted {
                if !*was_muted {
                    proc.reset_queues();
                    *was_muted = true;
                }
                return gst::PadProbeReturn::Ok;
            }
            *was_muted = false;

            if matches!(
                mode,
                NoiseSuppressionMode::Off | NoiseSuppressionMode::Standard
            ) {
                stats.passthrough_frames.fetch_add(1, Ordering::Relaxed);
                return gst::PadProbeReturn::Ok;
            }
            if let Some(gst::PadProbeData::Buffer(buf)) = &mut info.data {
                let writable = buf.make_mut();
                if let Ok(mut map) = writable.map_writable() {
                    let raw = map.as_mut_slice();
                    let (chunks, _) = raw.as_chunks::<2>();
                    pcm.clear();
                    pcm.reserve(chunks.len());
                    for chunk in chunks {
                        pcm.push(i16::from_le_bytes(*chunk));
                    }
                    proc.process_i16_in_place(pcm, mode, Some(&stats));
                    for (dst, &s) in raw.as_chunks_mut::<2>().0.iter_mut().zip(pcm.iter()) {
                        *dst = s.to_le_bytes();
                    }
                }
            }
        }
        gst::PadProbeReturn::Ok
    });
}

/// Normalizes an `S16LE` sample for DeepFilterNet3 with ~0.17 dB headroom (`±0.98`) so
/// full-scale AGC peaks (`-32768` / `32767`) never trigger `deep_filter_rt::tract` clipping logs.
#[inline]
pub(crate) fn normalize_s16_for_df3(sample: i16) -> f32 {
    (f32::from(sample) * (1.0 / 32768.0)).clamp(-0.98, 0.98)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn rms(samples: &[i16]) -> f64 {
        if samples.is_empty() {
            return 0.0;
        }
        let sum_sq: f64 = samples
            .iter()
            .map(|&s| {
                let f = f64::from(s) / 32768.0;
                f * f
            })
            .sum();
        (sum_sq / samples.len() as f64).sqrt()
    }

    /// Deterministic realistic room/fan background noise (1-pole low-pass filtered broadband noise) at 48 kHz.
    fn make_broadband_noise(len: usize, amplitude: f64) -> Vec<i16> {
        let mut state: u64 = 0x9E37_79B9_7F4A_7C15;
        let mut lp = 0.0f64;
        let mut out = Vec::with_capacity(len);
        for _ in 0..len {
            state = state.wrapping_mul(6364136223846793005).wrapping_add(1);
            let u = ((state >> 32) as f64) / f64::from(u32::MAX) * 2.0 - 1.0;
            // Gentle pink/fan tilt (~3 kHz roll-off) + subtle 120 Hz fan hum
            lp = 0.72 * lp + 0.28 * u;
            out.push((lp * amplitude * 32767.0).clamp(-32768.0, 32767.0) as i16);
        }
        out
    }

    /// Deterministic synthetic speech-like voiced formant bursts (fundamental ~165 Hz + harmonics
    /// with 4 Hz syllabic envelope) at 48 kHz.
    fn make_synthetic_speech(len: usize, amplitude: f64) -> Vec<i16> {
        let sr = DSP_SAMPLE_RATE as f64;
        let mut out = Vec::with_capacity(len);
        for i in 0..len {
            let t = i as f64 / sr;
            let env = (0.5 + 0.5 * (2.0 * std::f64::consts::PI * 3.5 * t).sin()).powf(0.6);
            let f0 = 155.0 + 25.0 * (2.0 * std::f64::consts::PI * 1.3 * t).sin();
            let s = 0.50 * (2.0 * std::f64::consts::PI * f0 * t).sin()
                + 0.30 * (2.0 * std::f64::consts::PI * (f0 * 2.0) * t).sin()
                + 0.18 * (2.0 * std::f64::consts::PI * (f0 * 3.0) * t).sin()
                + 0.12 * (2.0 * std::f64::consts::PI * (f0 * 5.0) * t).sin();
            out.push((s * env * amplitude * 32767.0).clamp(-32768.0, 32767.0) as i16);
        }
        out
    }

    #[test]
    fn roundtrips_noise_suppression_keys_and_defaults_to_ai_studio() {
        assert_eq!(
            AudioProcessingConfig::default().noise_suppression,
            NoiseSuppressionMode::AiStudio
        );
        for mode in [
            NoiseSuppressionMode::Off,
            NoiseSuppressionMode::Standard,
            NoiseSuppressionMode::AiFast,
            NoiseSuppressionMode::AiStudio,
        ] {
            assert_eq!(NoiseSuppressionMode::from_key(mode.as_key()), mode);
        }
        // Unknown values fall back safely to the default AI Studio engine
        assert_eq!(
            NoiseSuppressionMode::from_key("unknown_future_mode"),
            NoiseSuppressionMode::AiStudio
        );
    }

    #[test]
    fn detects_external_pipewire_processed_sources() {
        assert!(is_external_processed_audio_source(Some(
            "EasyEffects Source"
        )));
        assert!(is_external_processed_audio_source(Some(
            "effect_input.echo_cancel"
        )));
        assert!(is_external_processed_audio_source(Some(
            "DeepFilterNet Mic"
        )));
        assert!(is_external_processed_audio_source(Some("RNNoise Source")));
        assert!(!is_external_processed_audio_source(Some(
            "alsa_input.usb-Logitech_BRIO-02.analog-stereo"
        )));
        assert!(!is_external_processed_audio_source(None));
    }

    #[test]
    fn deepfilternet3_ai_studio_and_rnnoise_ai_fast_suppress_noise_and_preserve_speech() {
        // 2.0 seconds of 48 kHz audio (200 frames of 10 ms) so ERB norm trackers fully converge
        let n = DSP_SAMPLE_RATE as usize * 2;
        let noise_only = make_broadband_noise(n, 0.25);
        let speech_clean = make_synthetic_speech(n, 0.35);
        let mut noisy_speech = Vec::with_capacity(n);
        for i in 0..n {
            let mixed = i32::from(speech_clean[i]) + i32::from(noise_only[i]) / 2;
            noisy_speech.push(mixed.clamp(i32::from(i16::MIN), i32::from(i16::MAX)) as i16);
        }

        // Measure on the trailing 1.0s after model warmup
        let tail = DSP_SAMPLE_RATE as usize;
        let input_noise_rms = rms(&noise_only[tail..]);

        // 1. Off mode: bit-exact passthrough
        let mut off_denoiser = SpeechDenoiser::new();
        let mut off_buf = noise_only.clone();
        let off_stats = AudioDspStats::default();
        off_denoiser.process_i16_in_place(
            &mut off_buf,
            NoiseSuppressionMode::Off,
            Some(&off_stats),
        );
        assert_eq!(off_buf, noise_only);
        assert!(off_stats.passthrough_frame_count() >= 1);

        // 2. AI Studio (DeepFilterNet3): must strongly attenuate pure broadband noise (>= 10 dB)
        //    while preserving real speech signal energy!
        let mut df_denoiser = SpeechDenoiser::new();
        let df_stats = AudioDspStats::default();
        let mut df_noise_out = noise_only.clone();
        for chunk in df_noise_out.chunks_mut(960) {
            df_denoiser.process_i16_in_place(
                chunk,
                NoiseSuppressionMode::AiStudio,
                Some(&df_stats),
            );
        }
        let df_noise_rms = rms(&df_noise_out[tail..]);
        let df_atten_db = 20.0 * (input_noise_rms / df_noise_rms.max(1e-9)).log10();
        assert!(
            df_stats.df3_frame_count() >= 180 && df_atten_db >= 10.0,
            "DeepFilterNet3 (AI Studio) should attenuate broadband noise by >= 10 dB (got {df_atten_db:.1} dB, frames={})",
            df_stats.df3_frame_count()
        );

        let mut df_speech_denoiser = SpeechDenoiser::new();
        let mut df_speech_out = noisy_speech.clone();
        for chunk in df_speech_out.chunks_mut(960) {
            df_speech_denoiser.process_i16_in_place(chunk, NoiseSuppressionMode::AiStudio, None);
        }
        let df_speech_rms = rms(&df_speech_out[tail..]);
        assert!(
            df_speech_rms > df_noise_rms * 3.0 && df_speech_rms > 0.05,
            "DeepFilterNet3 should preserve speech energy ({df_speech_rms:.4}) well above residual noise ({df_noise_rms:.4})"
        );

        // 3. AI Fast (RNNoise): must strongly attenuate room/fan noise (>= 8 dB) & preserve speech
        let mut rnn_denoiser = SpeechDenoiser::new();
        let rnn_stats = AudioDspStats::default();
        let mut rnn_noise_out = noise_only.clone();
        for chunk in rnn_noise_out.chunks_mut(960) {
            rnn_denoiser.process_i16_in_place(
                chunk,
                NoiseSuppressionMode::AiFast,
                Some(&rnn_stats),
            );
        }
        let rnn_noise_rms = rms(&rnn_noise_out[tail..]);
        let rnn_atten_db = 20.0 * (input_noise_rms / rnn_noise_rms.max(1e-9)).log10();
        assert!(
            rnn_stats.rnnoise_frame_count() >= 180 && rnn_atten_db >= 8.0,
            "RNNoise (AI Fast) should attenuate room/fan noise by >= 8 dB (got {rnn_atten_db:.1} dB, frames={})",
            rnn_stats.rnnoise_frame_count()
        );

        let mut rnn_speech_denoiser = SpeechDenoiser::new();
        let mut rnn_speech_out = noisy_speech.clone();
        for chunk in rnn_speech_out.chunks_mut(960) {
            rnn_speech_denoiser.process_i16_in_place(chunk, NoiseSuppressionMode::AiFast, None);
        }
        let rnn_speech_rms = rms(&rnn_speech_out[tail..]);
        assert!(
            rnn_speech_rms > rnn_noise_rms * 3.0 && rnn_speech_rms > 0.04,
            "RNNoise should preserve speech energy ({rnn_speech_rms:.4}) well above residual noise ({rnn_noise_rms:.4})"
        );
    }

    #[test]
    fn e2e_gstreamer_audio_dsp_pipeline_runs_deepfilternet3_default_and_hot_switches() {
        crate::init().expect("GStreamer init");
        // Real live GStreamer pipeline: pink-noise source -> 48kHz mono -> [webrtcdsp] ->
        // [attach_s16le_mono_48k_denoiser_probe] -> opusenc -> opusdec -> appsink!
        // Verifies decoded far-end Opus audio RMS drops significantly when hot-switching
        // Off -> AI Studio (DeepFilterNet3) -> AI Fast (RNNoise), AND verifies PipeWire
        // external source auto-bypass!
        let pipeline = gst::Pipeline::with_name("e2e-audio-dsp-test");
        let src = gst::ElementFactory::make("audiotestsrc")
            .property("is-live", true)
            .property_from_str("wave", "pink-noise")
            .property("volume", 0.40f64)
            .property("samplesperbuffer", 960i32)
            .build()
            .expect("audiotestsrc");
        let conv1 = gst::ElementFactory::make("audioconvert").build().unwrap();
        let resamp1 = gst::ElementFactory::make("audioresample").build().unwrap();
        let mono_caps = gst::Caps::builder("audio/x-raw")
            .field("format", "S16LE")
            .field("rate", DSP_SAMPLE_RATE)
            .field("channels", 1i32)
            .build();
        let caps_pre = gst::ElementFactory::make("capsfilter")
            .property("caps", &mono_caps)
            .build()
            .unwrap();
        let caps_post = gst::ElementFactory::make("capsfilter")
            .property("caps", &mono_caps)
            .build()
            .unwrap();
        let enc = gst::ElementFactory::make("opusenc")
            .property("bitrate", 64_000i32)
            .property_from_str("frame-size", "20")
            .build()
            .expect("opusenc");
        let dec = gst::ElementFactory::make("opusdec")
            .build()
            .expect("opusdec");
        let conv2 = gst::ElementFactory::make("audioconvert").build().unwrap();
        let caps_rx = gst::ElementFactory::make("capsfilter")
            .property("caps", &mono_caps)
            .build()
            .unwrap();
        let sink = gst::ElementFactory::make("appsink")
            .property("sync", false)
            .property("max-buffers", 16u32)
            .property("drop", true)
            .build()
            .unwrap()
            .downcast::<gstreamer_app::AppSink>()
            .unwrap();

        let cfg = new_shared_audio_processing(AudioProcessingConfig {
            echo_cancellation: false,
            auto_gain_control: false,
            high_pass_filter: true,
            noise_suppression: NoiseSuppressionMode::Off,
        });
        let stats = Arc::new(AudioDspStats::default());

        pipeline
            .add_many([
                &src,
                &conv1,
                &resamp1,
                &caps_pre,
                &caps_post,
                &enc,
                &dec,
                &conv2,
                &caps_rx,
                sink.upcast_ref(),
            ])
            .unwrap();
        gst::Element::link_many([
            &src,
            &conv1,
            &resamp1,
            &caps_pre,
            &caps_post,
            &enc,
            &dec,
            &conv2,
            &caps_rx,
            sink.upcast_ref(),
        ])
        .unwrap();

        attach_s16le_mono_48k_denoiser_probe(
            &caps_post,
            Arc::clone(&cfg),
            Arc::clone(&stats),
            None,
            false,
        );

        let rx_samples = Arc::new(Mutex::new(Vec::<i16>::new()));
        let rx_cb = Arc::clone(&rx_samples);
        sink.set_callbacks(
            gstreamer_app::AppSinkCallbacks::builder()
                .new_sample(move |appsink| {
                    let sample = appsink.pull_sample().map_err(|_| gst::FlowError::Eos)?;
                    let buf = sample.buffer().ok_or(gst::FlowError::Error)?;
                    let map = buf.map_readable().map_err(|_| gst::FlowError::Error)?;
                    if let Ok(mut out) = rx_cb.lock() {
                        for chunk in map.as_slice().as_chunks::<2>().0 {
                            out.push(i16::from_le_bytes(*chunk));
                        }
                    }
                    Ok(gst::FlowSuccess::Ok)
                })
                .build(),
        );

        pipeline.set_state(gst::State::Playing).unwrap();

        // Phase 1: Off baseline on decoded far-end Opus audio
        std::thread::sleep(std::time::Duration::from_millis(700));
        let off_pcm = std::mem::take(&mut *rx_samples.lock().unwrap());
        let off_rms = rms(&off_pcm);
        assert!(
            off_pcm.len() > 10_000 && off_rms > 0.04,
            "Phase 1 (Off): expected decoded Opus pink noise RMS > 0.04, got {off_rms:.4} ({} samples)",
            off_pcm.len()
        );

        // Phase 2: Live hot-switch to AI Studio (DeepFilterNet3)
        cfg.write().unwrap().noise_suppression = NoiseSuppressionMode::AiStudio;
        std::thread::sleep(std::time::Duration::from_millis(900));
        rx_samples.lock().unwrap().clear();
        std::thread::sleep(std::time::Duration::from_millis(900));
        let df_pcm = std::mem::take(&mut *rx_samples.lock().unwrap());
        let df_rms = rms(&df_pcm);
        let df_atten_db = 20.0 * (off_rms / df_rms.max(1e-9)).log10();
        assert!(
            stats.df3_frame_count() >= 40 && df_atten_db >= 10.0,
            "Phase 2 (AI Studio DeepFilterNet3 E2E): expected >= 10 dB far-end Opus noise attenuation (got {df_atten_db:.1} dB, df3_frames={})",
            stats.df3_frame_count()
        );

        // Phase 3: Live hot-switch to AI Fast (RNNoise)
        cfg.write().unwrap().noise_suppression = NoiseSuppressionMode::AiFast;
        std::thread::sleep(std::time::Duration::from_millis(900));
        rx_samples.lock().unwrap().clear();
        std::thread::sleep(std::time::Duration::from_millis(900));
        let rnn_pcm = std::mem::take(&mut *rx_samples.lock().unwrap());
        let rnn_rms = rms(&rnn_pcm);
        let rnn_atten_db = 20.0 * (off_rms / rnn_rms.max(1e-9)).log10();
        assert!(
            stats.rnnoise_frame_count() >= 40 && rnn_atten_db >= 5.0,
            "Phase 3 (AI Fast RNNoise E2E): expected >= 5 dB far-end Opus noise attenuation (got {rnn_atten_db:.1} dB, rnnoise_frames={})",
            stats.rnnoise_frame_count()
        );

        let _ = pipeline.set_state(gst::State::Null);

        // Phase 4: Verify external PipeWire virtual source skips in-app double processing
        let ext_stats = Arc::new(AudioDspStats::default());
        let dummy_caps = gst::ElementFactory::make("capsfilter").build().unwrap();
        attach_s16le_mono_48k_denoiser_probe(
            &dummy_caps,
            Arc::clone(&cfg),
            Arc::clone(&ext_stats),
            None,
            is_external_processed_audio_source(Some("EasyEffects Source")),
        );
        assert!(
            ext_stats
                .bypassed_for_external_source
                .load(Ordering::Relaxed)
        );
        assert!(
            build_webrtc_dsp(
                &AudioProcessingConfig::default(),
                Some("probe"),
                is_external_processed_audio_source(Some("EasyEffects Source")),
            )
            .is_none()
        );
    }

    #[test]
    fn df3_normalizer_avoids_clipping_and_prewarm_loads_model() {
        assert!((normalize_s16_for_df3(i16::MIN) - (-0.98)).abs() < 1e-6);
        assert!((normalize_s16_for_df3(i16::MAX) - 0.98).abs() < 1e-6);
        assert!(normalize_s16_for_df3(0).abs() < 1e-6);
        let mut d = SpeechDenoiser::new();
        assert!(!d.has_df3_loaded());
        d.prewarm(NoiseSuppressionMode::AiStudio);
        assert!(d.has_df3_loaded());
    }
}
