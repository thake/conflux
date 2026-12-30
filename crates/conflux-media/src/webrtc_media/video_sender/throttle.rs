//! Chromium/`libwebrtc`-style pre-encoder screenshare throttling:
//!
//! 1. **CPU `OveruseFrameDetector` (`maintain-resolution`):** measures per-frame encoder wall-time
//!    duty cycle (`encode_ms / inter_frame_ms`, EMA-smoothed). When software encoding saturates the
//!    CPU (or the CPU thermally down-clocks), it steps down the admitted framerate along a smooth
//!    screenshare FPS ladder (`base_fps -> ... -> 7 -> 5 -> 4 -> 3 -> 2 fps`) while preserving
//!    full native resolution for crisp text, and steps back up once load clears.
//! 2. **Leaky-Bucket `BitrateFrameDropper`:** mirrors `libwebrtc`'s `FrameDropper`
//!    (`modules/video_coding/utility/frame_dropper.cc`). Accumulates actual encoded bits against
//!    `target_bitrate_bps` and drops excess raw frames *before* GPU `vapostproc` / CPU `vp8enc`
//!    whenever burst debt exceeds half a second of target bitrate, while guaranteeing a `1 fps`
//!    minimum floor and immediate admission when a PLI/FIR keyframe is pending.

use std::collections::VecDeque;
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

use gstreamer as gst;
use gstreamer::prelude::*;

/// Screenshare FPS rungs (strictly ascending); capped dynamically to the protocol's `base_fps`.
const FPS_LADDER: &[i32] = &[2, 3, 4, 5, 7, 10, 15, 20, 30];

/// EMA smoothing factor for encode duty cycle (`alpha = 0.2` reacts in ~5–8 frames).
const USAGE_EMA_ALPHA: f64 = 0.20;
/// Neutral midpoint EMA value at startup and immediately after stepping up/down.
const USAGE_EMA_NEUTRAL: f64 = 0.40;

/// Software encoder (`vp8enc`/`vp9enc`/`x264enc`) overuse/underuse duty-cycle thresholds scaled
/// to host CPU core count: stricter on 2–4 core laptops so audio DSP/compositor keep headroom,
/// slightly more relaxed on 12+ core workstations where 4 encoder threads are a smaller share.
fn sw_overuse_thresholds() -> (f64, f64) {
    let cpus = std::thread::available_parallelism()
        .map(std::num::NonZeroUsize::get)
        .unwrap_or(4);
    let over = match cpus {
        0..=2 => 0.45,
        3..=4 => 0.50,
        5..=11 => 0.55,
        _ => 0.65,
    };
    (over, over * 0.50)
}

/// Hardware encoder (`vah264enc`/`vavp9enc`) thresholds — GPU silicon does not starve CPU cores.
const HW_OVERUSE_THRESHOLD: f64 = 0.85;
const HW_UNDERUSE_THRESHOLD: f64 = 0.42;

/// Minimum dwell time and frame count before stepping FPS down on overuse.
const OVERUSE_HOLD: Duration = Duration::from_millis(1500);
const OVERUSE_MIN_FRAMES: u32 = 3;

/// Minimum dwell time and frame count before recovering FPS upward on underuse.
const UNDERUSE_HOLD: Duration = Duration::from_secs(5);
const UNDERUSE_MIN_FRAMES: u32 = 4;

/// Leaky-bucket drop threshold (seconds of `target_bitrate_bps` burst debt).
const BUCKET_DROP_SECS: f64 = 0.50;
/// Leaky-bucket ceiling so a single large keyframe never stalls the stream for multiple seconds.
const BUCKET_CAP_SECS: f64 = 1.50;
/// Maximum time between admitted frames when screen damage is occurring (`1 fps` safety floor).
const MIN_FLOOR_INTERVAL: Duration = Duration::from_millis(1000);
/// Small boundary jitter slack so PipeWire 60 Hz ticks aligned near `1000 / fps` aren't double-dropped.
const PACING_JITTER_SLACK: Duration = Duration::from_millis(5);
/// Periodic telemetry log interval when drops occur.
const STATS_LOG_INTERVAL: Duration = Duration::from_secs(10);

fn build_fps_ladder(base_fps: i32) -> Vec<i32> {
    let clamped_base = base_fps.clamp(2, 60);
    let mut ladder: Vec<i32> = FPS_LADDER
        .iter()
        .copied()
        .filter(|&r| r < clamped_base)
        .collect();
    if ladder.is_empty() {
        ladder.push(2.min(clamped_base));
    }
    if *ladder.last().unwrap_or(&0) != clamped_base {
        ladder.push(clamped_base);
    }
    ladder
}

/// Decision returned by [`ScreenshareEncoderThrottle::should_admit_frame`].
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(super) enum GateDecision {
    Admit,
    DropCpuPacing,
    DropBitrateBucket,
}

#[derive(Debug)]
struct ThrottleInner {
    encoder_name: String,
    is_hardware: bool,
    ladder: Vec<i32>,
    rung_idx: usize,

    // CPU OveruseFrameDetector state
    encode_starts: VecDeque<(Option<u64>, Instant)>,
    last_encoded_at: Option<Instant>,
    usage_ema: f64,
    last_step_at: Instant,
    frames_since_step: u32,

    // BitrateFrameDropper leaky-bucket state
    target_bps: u32,
    accumulator_bits: f64,
    last_leak_at: Instant,

    // Admission pacing & telemetry
    last_admitted_at: Option<Instant>,
    cpu_drops_window: u64,
    bitrate_drops_window: u64,
    admitted_window: u64,
    last_stats_log_at: Instant,
}

impl ThrottleInner {
    fn new(
        encoder_name: String,
        is_hardware: bool,
        base_fps: i32,
        initial_bitrate_bps: u32,
        now: Instant,
    ) -> Self {
        let ladder = build_fps_ladder(base_fps);
        let rung_idx = ladder.len().saturating_sub(1);
        Self {
            encoder_name,
            is_hardware,
            ladder,
            rung_idx,
            encode_starts: VecDeque::with_capacity(8),
            last_encoded_at: None,
            usage_ema: USAGE_EMA_NEUTRAL,
            last_step_at: now,
            frames_since_step: 0,
            target_bps: initial_bitrate_bps.max(100_000),
            accumulator_bits: 0.0,
            last_leak_at: now,
            last_admitted_at: None,
            cpu_drops_window: 0,
            bitrate_drops_window: 0,
            admitted_window: 0,
            last_stats_log_at: now,
        }
    }

    fn current_fps(&self) -> i32 {
        self.ladder[self.rung_idx]
    }

    fn leak_bucket(&mut self, now: Instant) {
        let dt_secs = now
            .saturating_duration_since(self.last_leak_at)
            .as_secs_f64();
        if dt_secs > 0.0 {
            self.accumulator_bits =
                (self.accumulator_bits - (self.target_bps as f64) * dt_secs).max(0.0);
            self.last_leak_at = now;
        }
    }

    fn should_admit_frame(&mut self, now: Instant) -> GateDecision {
        self.leak_bucket(now);

        let since_admitted = self
            .last_admitted_at
            .map(|prev| now.saturating_duration_since(prev));

        // Always admit the very first frame or once the 1 fps floor elapses.
        // Never bypass on `keyframe_flag` (which stays armed across the 2.5 s PLI cooldown and
        // would otherwise defeat both CPU pacing and the bitrate bucket under packet loss).
        let force_admit =
            since_admitted.is_none() || since_admitted.is_some_and(|dt| dt >= MIN_FLOOR_INTERVAL);

        if !force_admit && let Some(dt) = since_admitted {
            // 1. CPU OveruseFrameDetector FPS pacing
            let target_fps = self.current_fps().max(1) as u64;
            let min_interval =
                Duration::from_millis(1000 / target_fps).saturating_sub(PACING_JITTER_SLACK);
            if dt < min_interval {
                self.cpu_drops_window += 1;
                self.maybe_log_stats(now);
                return GateDecision::DropCpuPacing;
            }

            // 2. BitrateFrameDropper leaky-bucket congestion check
            let drop_limit_bits = (self.target_bps as f64) * BUCKET_DROP_SECS;
            if self.accumulator_bits > drop_limit_bits {
                self.bitrate_drops_window += 1;
                self.maybe_log_stats(now);
                return GateDecision::DropBitrateBucket;
            }
        }

        self.last_admitted_at = Some(now);
        self.admitted_window += 1;
        self.maybe_log_stats(now);
        GateDecision::Admit
    }

    fn on_encode_start(&mut self, pts_ns: Option<u64>, now: Instant) {
        if self.encode_starts.len() >= 8 {
            self.encode_starts.pop_front();
        }
        self.encode_starts.push_back((pts_ns, now));
    }

    fn take_encode_start(&mut self, pts_ns: Option<u64>) -> Option<Instant> {
        if let Some(target_pts) = pts_ns {
            let pos = self
                .encode_starts
                .iter()
                .position(|(p, _)| *p == Some(target_pts))?;
            for _ in 0..pos {
                self.encode_starts.pop_front();
            }
            return self.encode_starts.pop_front().map(|(_, ts)| ts);
        }
        self.encode_starts.pop_front().map(|(_, ts)| ts)
    }

    fn on_frame_encoded(
        &mut self,
        pts_ns: Option<u64>,
        now: Instant,
        encoded_bytes: usize,
        target_bps: u32,
    ) {
        self.target_bps = target_bps.max(100_000);
        self.leak_bucket(now);

        // Charge leaky bucket with actual encoded frame bits (capped so a keyframe never freezes).
        let cap_bits = (self.target_bps as f64) * BUCKET_CAP_SECS;
        self.accumulator_bits =
            (self.accumulator_bits + (encoded_bytes as f64) * 8.0).min(cap_bits);

        // Measure wall-clock encode latency & update OveruseFrameDetector duty cycle EMA.
        let encode_ms = self
            .take_encode_start(pts_ns)
            .map(|start| now.saturating_duration_since(start).as_secs_f64() * 1000.0);

        if let Some(enc_ms) = encode_ms {
            let default_interval_ms = 1000.0 / (self.current_fps().max(1) as f64);
            let delta_ms = self
                .last_encoded_at
                .map(|prev| now.saturating_duration_since(prev).as_secs_f64() * 1000.0)
                .unwrap_or(default_interval_ms)
                .clamp(10.0, 2000.0);

            let instant_usage = (enc_ms / delta_ms).clamp(0.0, 1.0);
            self.usage_ema =
                self.usage_ema * (1.0 - USAGE_EMA_ALPHA) + instant_usage * USAGE_EMA_ALPHA;
            self.frames_since_step = self.frames_since_step.saturating_add(1);

            let (over_thresh, under_thresh) = if self.is_hardware {
                (HW_OVERUSE_THRESHOLD, HW_UNDERUSE_THRESHOLD)
            } else {
                sw_overuse_thresholds()
            };
            let since_step = now.saturating_duration_since(self.last_step_at);

            let bitrate_throttling = self.bitrate_drops_window > 0
                || self.accumulator_bits > (self.target_bps as f64) * BUCKET_DROP_SECS;
            if self.usage_ema > over_thresh
                && self.rung_idx > 0
                && self.frames_since_step >= OVERUSE_MIN_FRAMES
                && since_step >= OVERUSE_HOLD
            {
                let prev_fps = self.current_fps();
                self.rung_idx -= 1;
                let new_fps = self.current_fps();
                let usage_pct = (self.usage_ema * 100.0).round() as u32;
                self.usage_ema = USAGE_EMA_NEUTRAL;
                self.last_step_at = now;
                self.frames_since_step = 0;
                tracing::info!(
                    encoder = %self.encoder_name,
                    prev_fps,
                    new_fps,
                    usage_pct,
                    last_encode_ms = enc_ms.round() as u32,
                    "Screenshare OveruseFrameDetector stepped down FPS (maintain-resolution)"
                );
            } else if !bitrate_throttling
                && self.usage_ema < under_thresh
                && self.rung_idx + 1 < self.ladder.len()
                && self.frames_since_step >= UNDERUSE_MIN_FRAMES
                && since_step >= UNDERUSE_HOLD
            {
                let prev_fps = self.current_fps();
                self.rung_idx += 1;
                let new_fps = self.current_fps();
                let usage_pct = (self.usage_ema * 100.0).round() as u32;
                self.usage_ema = USAGE_EMA_NEUTRAL;
                self.last_step_at = now;
                self.frames_since_step = 0;
                tracing::info!(
                    encoder = %self.encoder_name,
                    prev_fps,
                    new_fps,
                    usage_pct,
                    last_encode_ms = enc_ms.round() as u32,
                    "Screenshare OveruseFrameDetector recovered FPS upward"
                );
            }
        }

        self.last_encoded_at = Some(now);
    }

    fn maybe_log_stats(&mut self, now: Instant) {
        if now.saturating_duration_since(self.last_stats_log_at) < STATS_LOG_INTERVAL {
            return;
        }
        if self.cpu_drops_window > 0 || self.bitrate_drops_window > 0 {
            let bucket_ms =
                ((self.accumulator_bits / (self.target_bps.max(1) as f64)) * 1000.0).round() as u32;
            tracing::info!(
                encoder = %self.encoder_name,
                fps_cap = self.current_fps(),
                usage_pct = (self.usage_ema * 100.0).round() as u32,
                admitted = self.admitted_window,
                cpu_drops = self.cpu_drops_window,
                bitrate_drops = self.bitrate_drops_window,
                bucket_ms,
                target_kbps = self.target_bps / 1000,
                "Screenshare encoder throttle 10s summary"
            );
        }
        self.cpu_drops_window = 0;
        self.bitrate_drops_window = 0;
        self.admitted_window = 0;
        self.last_stats_log_at = now;
    }
}

/// Thread-safe handle to the screenshare `OveruseFrameDetector` + `BitrateFrameDropper`.
#[derive(Clone)]
pub(super) struct ScreenshareEncoderThrottle {
    inner: Arc<Mutex<ThrottleInner>>,
}

impl ScreenshareEncoderThrottle {
    pub(super) fn new(
        encoder_name: impl Into<String>,
        is_hardware: bool,
        base_fps: i32,
        initial_bitrate_bps: u32,
    ) -> Self {
        Self::new_at(
            encoder_name,
            is_hardware,
            base_fps,
            initial_bitrate_bps,
            Instant::now(),
        )
    }

    fn new_at(
        encoder_name: impl Into<String>,
        is_hardware: bool,
        base_fps: i32,
        initial_bitrate_bps: u32,
        now: Instant,
    ) -> Self {
        Self {
            inner: Arc::new(Mutex::new(ThrottleInner::new(
                encoder_name.into(),
                is_hardware,
                base_fps,
                initial_bitrate_bps,
                now,
            ))),
        }
    }

    pub(super) fn should_admit_frame(&self, now: Instant) -> GateDecision {
        self.inner
            .lock()
            .map(|mut g| g.should_admit_frame(now))
            .unwrap_or(GateDecision::Admit)
    }

    pub(super) fn on_encode_start(&self, pts_ns: Option<u64>, now: Instant) {
        if let Ok(mut g) = self.inner.lock() {
            g.on_encode_start(pts_ns, now);
        }
    }

    pub(super) fn on_frame_encoded(
        &self,
        pts_ns: Option<u64>,
        now: Instant,
        encoded_bytes: usize,
        target_bps: u32,
    ) {
        if let Ok(mut g) = self.inner.lock() {
            g.on_frame_encoded(pts_ns, now, encoded_bytes, target_bps);
        }
    }

    /// Installs the pre-encoder admission gate probe on `rate`'s `src` pad (before `vapostproc` /
    /// `videoscale` / `vp8enc`) and the encode-start timestamp probe on `encoder`'s `sink` pad.
    pub(super) fn attach_probes(&self, rate: &gst::Element, encoder: &gst::Element) {
        if let Some(rate_src) = rate.static_pad("src") {
            let throttle_gate = self.clone();
            rate_src.add_probe(gst::PadProbeType::BUFFER, move |_, _| {
                match throttle_gate.should_admit_frame(Instant::now()) {
                    GateDecision::Admit => gst::PadProbeReturn::Ok,
                    GateDecision::DropCpuPacing | GateDecision::DropBitrateBucket => {
                        gst::PadProbeReturn::Drop
                    }
                }
            });
        }

        if let Some(enc_sink) = encoder.static_pad("sink") {
            let throttle_start = self.clone();
            enc_sink.add_probe(gst::PadProbeType::BUFFER, move |_, info| {
                let pts_ns = info.buffer().and_then(|b| b.pts()).map(|p| p.nseconds());
                throttle_start.on_encode_start(pts_ns, Instant::now());
                gst::PadProbeReturn::Ok
            });
        }
    }

    #[cfg(test)]
    fn current_fps(&self) -> i32 {
        self.inner.lock().unwrap().current_fps()
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn overuse_detector_steps_down_fps_under_high_cpu_encode_load_and_recovers() {
        let t0 = Instant::now();
        let throttle = ScreenshareEncoderThrottle::new_at("vp8enc", false, 10, 2_500_000, t0);
        assert_eq!(throttle.current_fps(), 10);

        // Simulate saturated software vp8enc: 100 ms intervals, 80 ms per frame (80% duty cycle).
        let mut t = t0;
        for i in 0u64..25 {
            t += Duration::from_millis(100);
            throttle.on_encode_start(Some(i * 100_000_000), t);
            throttle.on_frame_encoded(
                Some(i * 100_000_000),
                t + Duration::from_millis(80),
                8_000,
                2_500_000,
            );
        }
        assert!(
            throttle.current_fps() < 10,
            "expected OveruseFrameDetector to step down from 10 fps under 80% encode load, got {}",
            throttle.current_fps()
        );

        // Sustained extreme throttling (160 ms per frame at 200 ms interval -> 80% duty cycle)
        // steps all the way down toward the lower rungs (<= 4 fps) without dropping below 2 fps.
        for i in 25u64..105 {
            t += Duration::from_millis(200);
            throttle.on_encode_start(Some(i * 200_000_000), t);
            throttle.on_frame_encoded(
                Some(i * 200_000_000),
                t + Duration::from_millis(160),
                8_000,
                2_500_000,
            );
        }
        assert!(
            (2..=4).contains(&throttle.current_fps()),
            "expected sustained saturation to step down to 2..=4 fps, got {}",
            throttle.current_fps()
        );
        let low_fps = throttle.current_fps();

        // Now CPU load clears: frames encode in 15 ms every 250 ms (6% duty cycle) for > 6 s.
        for i in 105u64..135 {
            t += Duration::from_millis(250);
            throttle.on_encode_start(Some(i * 250_000_000), t);
            throttle.on_frame_encoded(
                Some(i * 250_000_000),
                t + Duration::from_millis(15),
                5_000,
                2_500_000,
            );
        }
        assert!(
            throttle.current_fps() > low_fps,
            "expected OveruseFrameDetector to recover upward from {low_fps} fps, still {}",
            throttle.current_fps()
        );
    }

    #[test]
    fn hardware_encoder_stays_at_full_fps_when_encode_time_is_tiny() {
        let t0 = Instant::now();
        let throttle = ScreenshareEncoderThrottle::new_at("vah264enc", true, 15, 2_500_000, t0);
        assert_eq!(throttle.current_fps(), 15);

        let mut t = t0;
        for i in 0u64..60 {
            t += Duration::from_millis(66);
            throttle.on_encode_start(Some(i * 66_000_000), t);
            throttle.on_frame_encoded(
                Some(i * 66_000_000),
                t + Duration::from_millis(2),
                12_000,
                2_500_000,
            );
        }
        assert_eq!(throttle.current_fps(), 15);
    }

    #[test]
    fn static_screen_low_fps_does_not_trigger_false_overuse() {
        let t0 = Instant::now();
        let throttle = ScreenshareEncoderThrottle::new_at("vp8enc", false, 10, 2_500_000, t0);

        // Damage-driven idle screen: 1 frame per second taking 80 ms each -> 8% duty cycle.
        let mut t = t0;
        for i in 0u64..15 {
            t += Duration::from_secs(1);
            throttle.on_encode_start(Some(i * 1_000_000_000), t);
            throttle.on_frame_encoded(
                Some(i * 1_000_000_000),
                t + Duration::from_millis(80),
                10_000,
                2_500_000,
            );
        }
        assert_eq!(
            throttle.current_fps(),
            10,
            "idle 1 fps screen must not trigger false CPU overuse"
        );
    }

    #[test]
    fn bitrate_frame_dropper_drops_burst_frames_and_honors_floor() {
        let t0 = Instant::now();
        let target_bps = 1_500_000u32; // 1.5 Mbps (BBB 3.0 cap)
        let throttle = ScreenshareEncoderThrottle::new_at("vp8enc", false, 10, target_bps, t0);

        // First frame is always admitted.
        assert_eq!(throttle.should_admit_frame(t0), GateDecision::Admit);
        // Simulate a 200 KB keyframe (1.6 Mbits = 1.07 s of 1.5 Mbps budget -> exceeds 0.5 s drop threshold).
        throttle.on_encode_start(Some(0), t0);
        throttle.on_frame_encoded(Some(0), t0 + Duration::from_millis(40), 200_000, target_bps);

        // Next frame at +150 ms passes CPU pacing (10 fps = 100 ms), but MUST be dropped by bitrate bucket.
        assert_eq!(
            throttle.should_admit_frame(t0 + Duration::from_millis(150)),
            GateDecision::DropBitrateBucket
        );

        // 1 fps floor still admits at +1000 ms even while bucket was over threshold.
        assert_eq!(
            throttle.should_admit_frame(t0 + Duration::from_millis(1000)),
            GateDecision::Admit
        );

        // Charge bucket again to ceiling (1.5 s) and verify 1 fps floor still admits at +2000 ms.
        throttle.on_encode_start(Some(1_000_000_000), t0 + Duration::from_millis(1000));
        throttle.on_frame_encoded(
            Some(1_000_000_000),
            t0 + Duration::from_millis(1040),
            400_000,
            target_bps,
        );
        assert_eq!(
            throttle.should_admit_frame(t0 + Duration::from_millis(2000)),
            GateDecision::Admit
        );

        // Once bucket drains fully (+2000 ms more), normal frames pass cleanly again.
        assert_eq!(
            throttle.should_admit_frame(t0 + Duration::from_millis(4000)),
            GateDecision::Admit
        );
    }

    #[test]
    fn pts_matching_resyncs_if_encoder_skips_a_frame_internally() {
        let t0 = Instant::now();
        let throttle = ScreenshareEncoderThrottle::new_at("vp8enc", false, 10, 2_500_000, t0);
        // Frame 1 enters encoder, gets dropped internally, never outputs.
        throttle.on_encode_start(Some(100), t0);
        // Frame 2 enters 500 ms later and encodes quickly in 10 ms.
        throttle.on_encode_start(Some(200), t0 + Duration::from_millis(500));
        throttle.on_frame_encoded(Some(200), t0 + Duration::from_millis(510), 5_000, 2_500_000);
        // Queue must be empty (stale PTS 100 evicted) and usage must reflect 10 ms, not 510 ms.
        let inner = throttle.inner.lock().unwrap();
        assert!(inner.encode_starts.is_empty());
        assert!(
            inner.usage_ema < 0.45,
            "expected PTS-matched 10 ms encode to lower EMA, got {}",
            inner.usage_ema
        );
    }

    #[test]
    fn cpu_pacing_enforces_stepped_down_fps_with_jitter_tolerance() {
        let t0 = Instant::now();
        let throttle = ScreenshareEncoderThrottle::new_at("vp8enc", false, 5, 2_500_000, t0);
        assert_eq!(throttle.current_fps(), 5); // 200 ms interval (195 ms with 5 ms slack)

        assert_eq!(throttle.should_admit_frame(t0), GateDecision::Admit);
        // Frame arriving 100 ms later must be dropped by CPU pacing.
        assert_eq!(
            throttle.should_admit_frame(t0 + Duration::from_millis(100)),
            GateDecision::DropCpuPacing
        );
        // Frame arriving at 196 ms (within 5 ms jitter tolerance of 200 ms) is admitted.
        assert_eq!(
            throttle.should_admit_frame(t0 + Duration::from_millis(196)),
            GateDecision::Admit
        );
    }

    #[test]
    fn unmatched_pts_does_not_corrupt_later_frames_and_bitrate_drops_suppress_recovery() {
        let t0 = Instant::now();
        let throttle = ScreenshareEncoderThrottle::new_at("vp8enc", false, 10, 1_000_000, t0);
        throttle.on_encode_start(Some(500), t0);
        // Output with unknown PTS (e.g. duplicate/out-of-band) must NOT pop PTS 500.
        throttle.on_frame_encoded(Some(999), t0 + Duration::from_millis(5), 5_000, 1_000_000);
        {
            let inner = throttle.inner.lock().unwrap();
            assert_eq!(inner.encode_starts.len(), 1);
            assert_eq!(inner.encode_starts[0].0, Some(500));
        }
        // Step down FPS via CPU overuse, then trigger bitrate drop: fast encodes must NOT
        // immediately step FPS back up while bitrate throttling is active.
        {
            let mut inner = throttle.inner.lock().unwrap();
            inner.rung_idx = 1; // stepped down from max rung
            inner.usage_ema = 0.2;
            inner.bitrate_drops_window = 2;
            inner.frames_since_step = 20;
            inner.last_step_at = t0;
        }
        let t_later = t0 + Duration::from_secs(12);
        throttle.on_encode_start(Some(600), t_later);
        throttle.on_frame_encoded(
            Some(600),
            t_later + Duration::from_millis(5),
            10_000,
            1_000_000,
        );
        assert_eq!(
            throttle.inner.lock().unwrap().rung_idx,
            1,
            "FPS must not recover upward while bitrate throttling is active"
        );
    }
}
