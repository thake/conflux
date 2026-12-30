//! Protocol-independent real-time voice processing shared across all conferencing protocols
//! (SfB 2019 G.722, BBB 3.0 SFU Opus, BBB 4.0 LiveKit Opus, Standalone LiveKit Opus, and local
//! microphone test):
//!
//! 1. **Acoustic Echo Cancellation (AEC3), Auto Gain Control (AGC, 6 dB headroom + limiter),
//!    and High-Pass Filter** via GStreamer's `webrtcdsp` + `webrtcechoprobe` (skipping
//!    already-processed PipeWire virtual sources like EasyEffects or `module-echo-cancel`).
//! 2. **Smooth Tanh Soft-Limiter + Peak/Clipping Telemetry** preventing full-scale mic peaks from
//!    triggering DeepFilterNet3 overshoot/clipping distortion while surfacing clipping warnings
//!    to the UI.
//! 3. **AI Noise Suppression** at 48 kHz mono `S16LE` (before protocol-specific encoding):
//!    - **`AiStudio` (Default):** Pure-Rust **DeepFilterNet3** (`deep-filter-rt`, `tract` CPU)
//!    - **`AiFast`:** Pure-Rust **RNNoise** (`nnnoiseless`, <1% CPU)
//!    - **`Standard`:** Built-in WebRTC noise suppression inside `webrtcdsp`
//!    - **`Off`:** Bit-exact passthrough (with passive input peak/clipping metering)

use deep_filter_rt::tract::{DfParams, DfTract, RuntimeParams};
use gstreamer as gst;
use gstreamer::prelude::*;
use ndarray::Array2;
use nnnoiseless::DenoiseState;
use std::collections::VecDeque;
use std::sync::atomic::{AtomicBool, AtomicU32, AtomicU64, Ordering};
use std::sync::{Arc, Mutex, RwLock};
use tracing::{info, warn};

/// Fixed 10 ms frame length at 48 kHz shared by both DeepFilterNet3 and RNNoise.
pub const DSP_SAMPLE_RATE: i32 = 48_000;
pub const DSP_FRAME_SAMPLES: usize = 480;

/// Soft-limiter knee (`-1.94 dBFS`): linear below `0.80`, smooth `tanh` saturation above.
const SOFT_LIMIT_KNEE: f32 = 0.80;
/// Soft-limiter asymptotic ceiling (`-0.54 dBFS`): leaves headroom for DeepFilterNet3 post-filter.
const SOFT_LIMIT_CEILING: f32 = 0.94;
/// Raw `i16` peak threshold (`>= 99%` full-scale) counted as hardware/OS microphone input clipping.
pub const MIC_CLIP_THRESHOLD_I16: i32 = 32_440;
/// Raw `i16` threshold (`> 80%` full-scale) above which the soft-knee limiter actively compresses.
const MIC_LIMITER_KNEE_I16: i32 = 26_214;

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

fn unix_now_ms() -> u64 {
    std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map(|d| d.as_millis() as u64)
        .unwrap_or(0)
}

/// Live atomic telemetry counters for verifying active audio DSP engines, soft-limiter activity,
/// and raw microphone clipping at runtime and in E2E tests.
#[derive(Debug, Default)]
pub struct AudioDspStats {
    pub webrtcdsp_active: AtomicBool,
    pub bypassed_for_external_source: AtomicBool,
    pub df3_frames: AtomicU64,
    pub rnnoise_frames: AtomicU64,
    pub passthrough_frames: AtomicU64,
    /// Latest raw pre-limiter peak level in permille (`0..=1000`).
    pub input_peak_permille: AtomicU32,
    /// Total frames where raw microphone input hit `>= MIC_CLIP_THRESHOLD_I16`.
    pub clipped_frames: AtomicU64,
    /// Total frames where the tanh soft-limiter actively attenuated peaks above `-1.9 dBFS`.
    pub limiter_engaged_frames: AtomicU64,
    /// Unix epoch timestamp (ms) of the most recent raw input clip event (`0` = never clipped).
    pub last_clip_unix_ms: AtomicU64,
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

    pub fn input_peak_level(&self) -> f32 {
        (self.input_peak_permille.load(Ordering::Relaxed) as f32 / 1000.0).clamp(0.0, 1.0)
    }

    pub fn clipped_frame_count(&self) -> u64 {
        self.clipped_frames.load(Ordering::Relaxed)
    }

    pub fn limiter_engaged_count(&self) -> u64 {
        self.limiter_engaged_frames.load(Ordering::Relaxed)
    }

    /// Returns `true` if raw microphone input clipped within the last `window_ms` milliseconds.
    pub fn is_clipping_recently(&self, window_ms: u64) -> bool {
        let last = self.last_clip_unix_ms.load(Ordering::Relaxed);
        last > 0 && unix_now_ms().saturating_sub(last) <= window_ms
    }

    /// Scans a raw `S16LE` PCM buffer and updates peak, soft-limiter engagement, and clipping
    /// telemetry atomically.
    pub fn record_input_peak_and_clipping(&self, samples: &[i16]) {
        if samples.is_empty() {
            return;
        }
        let mut peak: i32 = 0;
        for &s in samples {
            let mag = i32::from(s).abs();
            if mag > peak {
                peak = mag;
            }
        }
        let permille = ((peak as u64 * 1000) / 32_768).min(1000) as u32;
        self.input_peak_permille.store(permille, Ordering::Relaxed);
        if peak >= MIC_LIMITER_KNEE_I16 {
            self.limiter_engaged_frames.fetch_add(1, Ordering::Relaxed);
        }
        if peak >= MIC_CLIP_THRESHOLD_I16 {
            self.clipped_frames.fetch_add(1, Ordering::Relaxed);
            self.last_clip_unix_ms
                .store(unix_now_ms(), Ordering::Relaxed);
        }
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
/// AGC headroom is tuned to `6 dBFS` (`compression-gain-db = 6`, `limiter = true`) so hot USB
/// microphones stay cleanly below digital full-scale before entering DeepFilterNet3.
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
            if el.find_property("target-level-dbfs").is_some() {
                el.set_property("target-level-dbfs", 6i32);
            }
            if el.find_property("compression-gain-db").is_some() {
                el.set_property("compression-gain-db", 6i32);
            }
            if el.find_property("limiter").is_some() {
                el.set_property("limiter", true);
            }
            if el.find_property("noise-suppression-level").is_some() {
                el.set_property_from_str("noise-suppression-level", "moderate");
            }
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
    df3_hop_ema_ms: f64,
    df3_overrun_streak: u32,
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
            df3_hop_ema_ms: 0.0,
            df3_overrun_streak: 0,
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
                let t0 = std::time::Instant::now();
                let ok = if let Some(df) = self.df3.as_mut() {
                    df.process(self.df_in.view(), self.df_out.view_mut())
                        .is_ok()
                } else {
                    false
                };
                if ok {
                    let hop_ms = t0.elapsed().as_secs_f64() * 1000.0;
                    if self.df3_hop_ema_ms == 0.0 {
                        self.df3_hop_ema_ms = hop_ms;
                    } else {
                        self.df3_hop_ema_ms = self.df3_hop_ema_ms * 0.85 + hop_ms * 0.15;
                    }
                    // Each hop represents 10 ms of real-time 48 kHz audio; if sustained inference
                    // exceeds 7.5 ms on slow/low-core CPUs, automatically downgrade to RNNoise
                    // (<1 ms) so microphone audio never chops or drops frames.
                    if self.df3_hop_ema_ms > 7.5 {
                        self.df3_overrun_streak = self.df3_overrun_streak.saturating_add(1);
                        if self.df3_overrun_streak >= 20 {
                            warn!(
                                ema_ms = format!("{:.2}", self.df3_hop_ema_ms),
                                "DeepFilterNet3 exceeded 10 ms real-time CPU budget; auto-downgrading to RNNoise (AI Fast)"
                            );
                            self.df3 = None;
                            self.df3_failed = true;
                        }
                    } else {
                        self.df3_overrun_streak = 0;
                    }
                    if let Some(row) = self.df_out.as_slice() {
                        for (d, &v) in dst.iter_mut().zip(row.iter()) {
                            *d = (soft_limit_f32(v) * 32767.0).round() as i16;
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
                    *d = soft_limit_f32(f32::from(s) * (1.0 / 32768.0)) * 32768.0;
                }
                self.ensure_rnnoise();
                if let Some(rnn) = self.rnnoise.as_mut() {
                    let _vad = rnn.process_frame(&mut self.rnn_out, &self.rnn_in);
                }
                for (d, &v) in dst.iter_mut().zip(self.rnn_out.iter()) {
                    *d = (soft_limit_f32(v * (1.0 / 32768.0)) * 32767.0).round() as i16;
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
    /// Releases neural denoiser weights (~20–40 MB) and clears buffered PCM when the live pad
    /// probe switches into `Off` or `Standard` passthrough mode.
    pub fn release_models_for_passthrough(&mut self, mode: NoiseSuppressionMode) {
        if self.last_mode != mode || self.df3.is_some() || self.rnnoise.is_some() {
            self.in_queue.clear();
            self.out_queue.clear();
            self.df3 = None;
            self.rnnoise = None;
            self.last_mode = mode;
        }
    }

    pub fn process_i16_in_place(
        &mut self,
        samples: &mut [i16],
        mode: NoiseSuppressionMode,
        stats: Option<&AudioDspStats>,
    ) {
        if samples.is_empty() {
            return;
        }
        if let Some(s) = stats {
            s.record_input_peak_and_clipping(samples);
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
                proc.release_models_for_passthrough(mode);
                if let Some(gst::PadProbeData::Buffer(buf)) = &info.data
                    && let Ok(map) = buf.map_readable()
                {
                    pcm.clear();
                    for chunk in map.as_slice().as_chunks::<2>().0 {
                        pcm.push(i16::from_le_bytes(*chunk));
                    }
                    stats.record_input_peak_and_clipping(pcm);
                }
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

/// Smooth soft-knee `tanh` peak limiter: bit-exact linear for `|x| <= 0.80` (`-1.94 dBFS`),
/// smoothly compressing loud peaks asymptotically toward `±0.94` (`-0.54 dBFS`) so neither
/// DeepFilterNet3 STFT synthesis nor final `S16LE` conversion hard-clips.
#[inline]
pub fn soft_limit_f32(x: f32) -> f32 {
    if !x.is_finite() {
        return 0.0;
    }
    let ax = x.abs();
    if ax <= SOFT_LIMIT_KNEE {
        return x;
    }
    let headroom = SOFT_LIMIT_CEILING - SOFT_LIMIT_KNEE;
    let compressed = SOFT_LIMIT_KNEE + headroom * ((ax - SOFT_LIMIT_KNEE) / headroom).tanh();
    compressed.copysign(x)
}

/// Normalizes an `S16LE` sample through the smooth tanh soft-limiter for DeepFilterNet3 so
/// hot microphone / AGC peaks never trigger `deep_filter_rt::tract` clipping warnings or harsh
/// flat-top harmonics.
#[inline]
pub(crate) fn normalize_s16_for_df3(sample: i16) -> f32 {
    soft_limit_f32(f32::from(sample) * (1.0 / 32768.0))
}

#[cfg(test)]
mod tests;
