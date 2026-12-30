//! Automatic outbound video quality adaptation shared across WebRTC (`str0m` TWCC/REMB BWE
//! for BBB 3.0 SFU, BBB 4.0 LiveKit, Standalone LiveKit) and Skype for Business 2019
//! (encrypted SDES-SRTCP Receiver Reports, REMB, and `[MS-RTP]` VSR bitrate ceilings).

use std::sync::atomic::{AtomicBool, AtomicU8, AtomicU32, AtomicU64, Ordering};

/// Outbound webcam resolution & framerate preset shared across all 5 protocols
/// (BigBlueButton 3.0 SFU, BigBlueButton 4.0 LiveKit, Standalone LiveKit, Cisco Meeting Server,
/// and Skype for Business 2019).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
#[repr(u8)]
pub enum CameraResolutionPreset {
    /// 640×360 @ 20 fps (16:9 bandwidth saver)
    P360 = 0,
    /// 640×480 @ 24 fps (4:3 standard definition)
    P480 = 1,
    /// 1280×720 @ 30 fps (16:9 HD — default across modern conferencing protocols)
    P720 = 2,
    /// 1920×1080 @ 30 fps (16:9 Full HD)
    P1080 = 3,
}

impl CameraResolutionPreset {
    pub const ALL: [Self; 4] = [Self::P360, Self::P480, Self::P720, Self::P1080];

    pub const fn as_key(self) -> &'static str {
        match self {
            Self::P360 => "360p",
            Self::P480 => "480p",
            Self::P720 => "720p",
            Self::P1080 => "1080p",
        }
    }

    pub fn from_key(key: &str) -> Self {
        match key.trim().to_ascii_lowercase().as_str() {
            "360p" | "low" => Self::P360,
            "480p" | "sd" | "medium" => Self::P480,
            "1080p" | "fhd" | "fullhd" | "full_hd" => Self::P1080,
            _ => Self::P720,
        }
    }

    pub const fn from_u8(v: u8) -> Self {
        match v {
            0 => Self::P360,
            1 => Self::P480,
            3 => Self::P1080,
            _ => Self::P720,
        }
    }

    pub const fn dimensions(self) -> (i32, i32) {
        match self {
            Self::P360 => (640, 360),
            Self::P480 => (640, 480),
            Self::P720 => (1280, 720),
            Self::P1080 => (1920, 1080),
        }
    }

    pub const fn fps(self) -> i32 {
        match self {
            Self::P360 => 20,
            Self::P480 => 24,
            Self::P720 => 30,
            Self::P1080 => 30,
        }
    }

    pub const fn bitrate_config(self) -> AdaptiveBitrateConfig {
        match self {
            Self::P360 => AdaptiveBitrateConfig {
                min_bps: 100_000,
                start_bps: 350_000,
                max_bps: 750_000,
                audio_reserve_bps: 64_000,
            },
            Self::P480 => AdaptiveBitrateConfig {
                min_bps: 120_000,
                start_bps: 550_000,
                max_bps: 1_200_000,
                audio_reserve_bps: 64_000,
            },
            Self::P720 => AdaptiveBitrateConfig {
                min_bps: 150_000,
                start_bps: 1_200_000,
                max_bps: 2_500_000,
                audio_reserve_bps: 64_000,
            },
            Self::P1080 => AdaptiveBitrateConfig {
                min_bps: 200_000,
                start_bps: 2_000_000,
                max_bps: 4_000_000,
                audio_reserve_bps: 64_000,
            },
        }
    }
}

static CAMERA_RESOLUTION_PRESET: AtomicU8 = AtomicU8::new(CameraResolutionPreset::P720 as u8);

/// Sets the process-wide preferred outbound camera resolution preset (persisted in UI settings).
pub fn set_camera_resolution_preset(preset: CameraResolutionPreset) {
    CAMERA_RESOLUTION_PRESET.store(preset as u8, Ordering::Relaxed);
}

/// Returns the active outbound camera resolution preset (honoring `CONFLUX_CAMERA_RESOLUTION`
/// override when set, otherwise the UI-configured preset; defaults to `720p` `1280×720 @ 30 fps`).
pub fn camera_resolution_preset() -> CameraResolutionPreset {
    if let Ok(env_val) = std::env::var("CONFLUX_CAMERA_RESOLUTION")
        && !env_val.trim().is_empty()
    {
        return CameraResolutionPreset::from_key(&env_val);
    }
    CameraResolutionPreset::from_u8(CAMERA_RESOLUTION_PRESET.load(Ordering::Relaxed))
}

/// Discrete visual quality tier derived from the current adapted video target bitrate.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum VideoQualityTier {
    High,
    Medium,
    Low,
}

impl VideoQualityTier {
    pub fn label(self) -> &'static str {
        match self {
            Self::High => "HD",
            Self::Medium => "SD",
            Self::Low => "Low",
        }
    }

    /// Recommended webcam framerate ceiling so low-bandwidth links preserve per-frame sharpness.
    pub fn recommended_cam_fps(self) -> i32 {
        match self {
            Self::High => 30,
            Self::Medium => 20,
            Self::Low => 12,
        }
    }
}

/// Bitrate bounds and audio headroom reservation for an adaptive video sender.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct AdaptiveBitrateConfig {
    pub min_bps: u32,
    pub start_bps: u32,
    pub max_bps: u32,
    pub audio_reserve_bps: u32,
}

impl AdaptiveBitrateConfig {
    /// Default bounds for WebRTC webcam streams up to 1080p Full HD (BBB 3.0 SFU, BBB 4.0 LiveKit,
    /// Standalone LiveKit, CMS Web Bridge 3).
    pub const fn webrtc_camera() -> Self {
        Self {
            min_bps: 120_000,
            start_bps: 1_000_000,
            max_bps: 4_000_000,
            audio_reserve_bps: 64_000,
        }
    }

    /// Default bounds for WebRTC screen share streams up to QHD (`2560×1600`).
    /// Starts at `2.5 Mbps` for crisp text on 1440p+ monitors while damage-driven capture and
    /// `static-threshold=100` keep static slides down around 100–200 kbps.
    pub const fn webrtc_screenshare() -> Self {
        Self {
            min_bps: 250_000,
            start_bps: 1_800_000,
            max_bps: 4_000_000,
            audio_reserve_bps: 64_000,
        }
    }

    /// Default bounds for Skype for Business 2019/SE H.264 / X-H264UC webcam & VbSS streams.
    /// Floor (`50 kbps`) matches `[MS-RTP]` `RTCASMCU` VbSS initial VSR minimum bitrate.
    pub const fn sfb_camera() -> Self {
        Self {
            min_bps: 50_000,
            start_bps: 600_000,
            max_bps: 3_000_000,
            audio_reserve_bps: 48_000,
        }
    }
}

/// Parsed video quality feedback extracted from a decrypted RTCP compound packet.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum RtcpVideoFeedback {
    /// RFC 3550 Receiver Report (`PT=201`) or Sender Report (`PT=200`) report block.
    ReceiverReport {
        /// Loss fraction in 1/256ths (`26` ≈ 10%, `64` = 25%).
        fraction_lost: u8,
        /// Interarrival jitter in RTP timestamp units.
        jitter: u32,
    },
    /// RFC 4585 / Google REMB (`PT=206, FMT=15`, `"REMB"` 4CC).
    Remb { bitrate_bps: u64 },
    /// Microsoft `[MS-RTP]` 2.2.12.2 Video Source Request (`PT=206, FMT=15`, AFB Type `0x0001`).
    MsRtpVsr {
        max_bitrate_bps: u32,
        max_width: u16,
        max_height: u16,
    },
    /// Explicit keyframe request (RFC 4585 PLI `PT=206, FMT=1`, FIR `PT=206, FMT=4`, or
    /// `[MS-RTP]` VSR `K=1` keyframe flag).
    KeyframeRequest,
}

/// Lock-free adaptive outbound video bitrate controller.
///
/// Transport layers (`WebRtcPeer` via `str0m` TWCC/REMB BWE, or `SrtpRtcpBridge` via decrypted
/// SDES-SRTCP RR/REMB/VSR packets) feed observations into this controller; live GStreamer video
/// encoders (`vp8enc`, `x264enc`, `openh264enc`) poll [`Self::target_bps`] and adjust encoding
/// bitrate & framerate dynamically without restarting pipelines.
#[derive(Debug)]
pub struct AdaptiveVideoQuality {
    config: AdaptiveBitrateConfig,
    target_bps: AtomicU32,
    vsr_cap_bps: AtomicU32,
    external_max_height: AtomicU32,
    last_loss_pct_x10: AtomicU32,
    adaptations: AtomicU64,
    keyframe_pending: AtomicBool,
}

impl AdaptiveVideoQuality {
    pub fn new(config: AdaptiveBitrateConfig) -> Self {
        let clamped_start = config.start_bps.clamp(config.min_bps, config.max_bps);
        Self {
            config,
            target_bps: AtomicU32::new(clamped_start),
            vsr_cap_bps: AtomicU32::new(0),
            external_max_height: AtomicU32::new(0),
            last_loss_pct_x10: AtomicU32::new(0),
            adaptations: AtomicU64::new(0),
            keyframe_pending: AtomicBool::new(false),
        }
    }

    /// Signals that an upstream RTCP PLI/FIR or `[MS-RTP]` VSR `K=1` requested an IDR keyframe.
    pub fn request_keyframe(&self) {
        self.keyframe_pending.store(true, Ordering::Relaxed);
    }

    /// Atomically consumes any pending RTCP keyframe request.
    pub fn take_keyframe_request(&self) -> bool {
        self.keyframe_pending.swap(false, Ordering::Relaxed)
    }

    pub fn config(&self) -> AdaptiveBitrateConfig {
        self.config
    }

    pub fn target_bps(&self) -> u32 {
        self.target_bps.load(Ordering::Relaxed)
    }

    pub fn adaptation_count(&self) -> u64 {
        self.adaptations.load(Ordering::Relaxed)
    }

    pub fn last_loss_percent(&self) -> f32 {
        self.last_loss_pct_x10.load(Ordering::Relaxed) as f32 / 10.0
    }

    pub fn tier(&self) -> VideoQualityTier {
        let bps = self.target_bps();
        let mid_thresh =
            self.config.min_bps + (self.config.start_bps.saturating_sub(self.config.min_bps)) / 2;
        if bps < mid_thresh.max(180_000) {
            VideoQualityTier::Low
        } else if bps < self.config.start_bps.saturating_mul(85) / 100 {
            VideoQualityTier::Medium
        } else {
            VideoQualityTier::High
        }
    }

    /// Formats a short diagnostic summary (e.g. `"HD (550 kbps)"` or `"Low (140 kbps · 15% loss)"`).
    pub fn summary(&self) -> String {
        let kbps = self.target_bps() / 1000;
        let tier = self.tier().label();
        let loss_x10 = self.last_loss_pct_x10.load(Ordering::Relaxed);
        if loss_x10 >= 20 {
            format!("{tier} ({kbps} kbps · {:.1}% loss)", loss_x10 as f32 / 10.0)
        } else {
            format!("{tier} ({kbps} kbps)")
        }
    }

    fn effective_max_bps(&self) -> u32 {
        let cap = self.vsr_cap_bps.load(Ordering::Relaxed);
        if cap > 0 {
            self.config.max_bps.min(cap).max(self.config.min_bps)
        } else {
            self.config.max_bps
        }
    }

    /// Sets or clears an external upper bitrate cap (e.g. `[MS-RTP]` VSR or BBB 3.0
    /// `cameraQualityThresholds` room-size step-down). Pass `0` to lift the cap and restore
    /// normal BWE-governed quality.
    pub fn set_external_cap_bps(&self, cap_bps: u32) -> u32 {
        let prev_cap = self.vsr_cap_bps.swap(cap_bps, Ordering::Relaxed);
        let eff_prev_cap = prev_cap.max(self.config.min_bps);
        let cur = self.target_bps();
        if cap_bps > 0 {
            if prev_cap > 0 && cap_bps > prev_cap && cur <= eff_prev_cap {
                // Cap was raised (e.g. Jitsi 180p -> 360p, BBB 3.0 100k -> 400k, or SfB VSR):
                // restore bitrate toward `min(start_bps, cap_bps)` instead of staying stuck low.
                self.apply_target(self.config.start_bps.min(cap_bps).max(cur))
            } else {
                self.apply_target(cur.min(cap_bps))
            }
        } else if prev_cap > 0 && cur <= eff_prev_cap {
            self.apply_target(self.config.start_bps.max(cur))
        } else {
            cur
        }
    }

    /// Returns the currently active external bitrate cap (`0` if uncapped).
    pub fn external_cap_bps(&self) -> u32 {
        self.vsr_cap_bps.load(Ordering::Relaxed)
    }

    /// Sets or clears an external upper video height ceiling (e.g. BBB 3.0
    /// `cameraQualityThresholds`, Jitsi Colibri `SenderVideoConstraints.idealHeight`, or SfB 2019
    /// `[MS-RTP]` VSR `max_height`). Pass `0` to lift the cap and restore the preset height.
    pub fn set_external_max_height(&self, max_height: u32) -> u32 {
        let normalized = if max_height > 0 {
            max_height.clamp(90, 2160)
        } else {
            0
        };
        let prev = self.external_max_height.swap(normalized, Ordering::Relaxed);
        if prev != normalized {
            self.adaptations.fetch_add(1, Ordering::Relaxed);
            self.request_keyframe();
        }
        normalized
    }

    /// Returns the currently active external video height ceiling (`0` if uncapped).
    pub fn external_max_height(&self) -> u32 {
        self.external_max_height.load(Ordering::Relaxed)
    }

    fn apply_target(&self, next: u32) -> u32 {
        let clamped = next.clamp(self.config.min_bps, self.effective_max_bps());
        let prev = self.target_bps.swap(clamped, Ordering::Relaxed);
        let diff = clamped.abs_diff(prev);
        if diff >= (prev / 20).max(10_000) {
            self.adaptations.fetch_add(1, Ordering::Relaxed);
        }
        clamped
    }

    /// Feeds a transport-level egress bandwidth estimate (from `str0m` TWCC `goog_cc` or REMB).
    /// Reserves audio headroom, reacts immediately to drops, and ramps up smoothly on recovery.
    pub fn on_bwe_estimate(&self, total_egress_bps: u64) -> u32 {
        let usable = total_egress_bps
            .saturating_sub(u64::from(self.config.audio_reserve_bps))
            .saturating_mul(85)
            / 100;
        let desired = usable.min(u64::from(u32::MAX)) as u32;
        let cur = self.target_bps();
        let next = if desired <= cur {
            // Immediate backoff on congestion so packet queues drain quickly
            desired
        } else {
            // Smooth upward ramp (up to +25% + 40 kbps per update) to prevent oscillation
            let max_step = cur.saturating_add((cur / 4).max(40_000));
            desired.min(max_step)
        };
        self.apply_target(next)
    }

    /// Feeds a decrypted RTCP feedback observation (RFC 3550 RR/SR, REMB, or `[MS-RTP]` VSR)
    /// using AIMD (Additive Increase / Multiplicative Decrease) for loss-based control.
    pub fn on_rtcp_feedback(&self, feedback: RtcpVideoFeedback) -> u32 {
        match feedback {
            RtcpVideoFeedback::KeyframeRequest => {
                self.request_keyframe();
                self.target_bps()
            }
            RtcpVideoFeedback::Remb { bitrate_bps } => self.on_bwe_estimate(bitrate_bps),
            RtcpVideoFeedback::MsRtpVsr {
                max_bitrate_bps,
                max_height,
                ..
            } => {
                if max_height > 0 {
                    self.set_external_max_height(u32::from(max_height));
                }
                if max_bitrate_bps > 0 {
                    self.set_external_cap_bps(max_bitrate_bps)
                } else {
                    self.target_bps()
                }
            }
            RtcpVideoFeedback::ReceiverReport { fraction_lost, .. } => {
                let loss_pct_x10 = ((u32::from(fraction_lost) * 1000) / 256).min(1000);
                self.last_loss_pct_x10
                    .store(loss_pct_x10, Ordering::Relaxed);
                let cur = self.target_bps();
                let next = if fraction_lost >= 26 {
                    // >= 10% packet loss: aggressive multiplicative decrease (0.65x)
                    (cur.saturating_mul(65)) / 100
                } else if fraction_lost >= 5 {
                    // 2%..10% packet loss: moderate multiplicative decrease (0.85x)
                    (cur.saturating_mul(85)) / 100
                } else {
                    // < 2% loss: smooth additive increase toward ceiling
                    cur.saturating_add((cur / 6).max(35_000))
                };
                self.apply_target(next)
            }
        }
    }
}

/// Computes aspect-preserving even `(width, height)` clamped to `max_height` (no-op if
/// `max_height == 0` or `max_height >= base_h`). Used for live resolution scaling on BBB 3.0
/// `cameraQualityThresholds`, Jitsi `SenderVideoConstraints`, and SfB 2019 `[MS-RTP]` VSR.
pub fn scale_dimensions_for_max_height(base_w: i32, base_h: i32, max_height: u32) -> (i32, i32) {
    let bw = base_w.max(160);
    let bh = base_h.max(90);
    if max_height == 0 || max_height as i32 >= bh {
        return (bw, bh);
    }
    let th = ((max_height as i32).max(90) / 2) * 2;
    let raw_w = ((bw as i64 * th as i64) / bh as i64) as i32;
    let tw = ((raw_w.max(160) + 4) / 8) * 8;
    (tw, th)
}

/// Parses a decrypted RFC 3550 compound RTCP packet for video quality feedback:
/// - RFC 3550 Receiver Report (`PT=201`) & Sender Report (`PT=200`) loss/jitter blocks
/// - Google REMB (`PT=206, FMT=15`, `"REMB"`)
/// - Microsoft `[MS-RTP]` VSR (`PT=206, FMT=15`, AFB Type `0x0001`) bitrate ceilings.
pub fn parse_rtcp_video_feedback(compound_rtcp: &[u8]) -> Vec<RtcpVideoFeedback> {
    let mut out = Vec::new();
    let mut off = 0usize;
    while off + 4 <= compound_rtcp.len() {
        let first = compound_rtcp[off];
        if (first >> 6) != 2 {
            break;
        }
        let rc_or_fmt = first & 0x1F;
        let pt = compound_rtcp[off + 1];
        let words = u16::from_be_bytes([compound_rtcp[off + 2], compound_rtcp[off + 3]]) as usize;
        let sub_len = (words + 1) * 4;
        if sub_len < 4 || off + sub_len > compound_rtcp.len() {
            break;
        }
        let sub = &compound_rtcp[off..off + sub_len];
        match pt {
            // RTCP Receiver Report (PT=201): 8B header + N * 24B report blocks
            201 if rc_or_fmt >= 1 && sub.len() >= 32 => {
                for blk in 0..(rc_or_fmt as usize) {
                    let b = 8 + blk * 24;
                    if b + 24 > sub.len() {
                        break;
                    }
                    let fraction_lost = sub[b + 4];
                    let jitter =
                        u32::from_be_bytes([sub[b + 12], sub[b + 13], sub[b + 14], sub[b + 15]]);
                    out.push(RtcpVideoFeedback::ReceiverReport {
                        fraction_lost,
                        jitter,
                    });
                }
            }
            // RTCP Sender Report (PT=200): 28B header + N * 24B report blocks
            200 if rc_or_fmt >= 1 && sub.len() >= 52 => {
                for blk in 0..(rc_or_fmt as usize) {
                    let b = 28 + blk * 24;
                    if b + 24 > sub.len() {
                        break;
                    }
                    let fraction_lost = sub[b + 4];
                    let jitter =
                        u32::from_be_bytes([sub[b + 12], sub[b + 13], sub[b + 14], sub[b + 15]]);
                    out.push(RtcpVideoFeedback::ReceiverReport {
                        fraction_lost,
                        jitter,
                    });
                }
            }
            // RFC 4585 PSFB PLI (FMT=1) or FIR (FMT=4)
            206 if (rc_or_fmt == 1 || rc_or_fmt == 4) && sub.len() >= 12 => {
                out.push(RtcpVideoFeedback::KeyframeRequest);
            }
            // RFC 4585 PSFB Application Layer Feedback (PT=206, FMT=15)
            206 if rc_or_fmt == 15 && sub.len() >= 20 => {
                if &sub[12..16] == b"REMB" {
                    let exp = (sub[17] >> 2) & 0x3F;
                    let mantissa = ((u64::from(sub[17] & 0x03)) << 16)
                        | ((u64::from(sub[18])) << 8)
                        | u64::from(sub[19]);
                    let bitrate_bps = mantissa.checked_shl(u32::from(exp)).unwrap_or(u64::MAX);
                    out.push(RtcpVideoFeedback::Remb { bitrate_bps });
                } else if sub[12..14] == [0x00, 0x01] && sub.len() >= 32 + 68 {
                    // [MS-RTP] 2.2.12.2 VSR Header (20B at off 12..32):
                    // Byte 25 carries the `K` keyframe flag (`0x01` on real SfB RTCASMCU/RTCAVMCU;
                    // also accept `0x80` for backward compatibility). Byte 26 is entry count.
                    if (sub[25] & 0x81) != 0 {
                        out.push(RtcpVideoFeedback::KeyframeRequest);
                    }
                    let num_entries = (sub[26] as usize).max(1);
                    let mut agg_bitrate: u32 = 0;
                    let mut agg_width: u16 = 0;
                    let mut agg_height: u16 = 0;
                    for ei in 0..num_entries {
                        let e_off = 32 + ei * 68;
                        if e_off + 68 > sub.len() {
                            break;
                        }
                        let entry = &sub[e_off..e_off + 68];
                        let max_width = u16::from_be_bytes([entry[4], entry[5]]);
                        let max_height = u16::from_be_bytes([entry[6], entry[7]]);
                        let min_bitrate =
                            u32::from_be_bytes([entry[8], entry[9], entry[10], entry[11]]);
                        let bpl = u32::from_be_bytes([entry[16], entry[17], entry[18], entry[19]]);
                        let mut highest_bin: Option<u32> = None;
                        for bin in 0..10u32 {
                            let b_off = 20 + (bin as usize) * 2;
                            let count = u16::from_be_bytes([entry[b_off], entry[b_off + 1]]);
                            if count > 0 {
                                highest_bin = Some(bin);
                            }
                        }
                        let max_bitrate_bps = match highest_bin {
                            Some(bin) if bpl > 0 => {
                                min_bitrate.saturating_add(bpl.saturating_mul(bin + 1))
                            }
                            _ => bpl.max(min_bitrate),
                        };
                        agg_bitrate = agg_bitrate.max(max_bitrate_bps);
                        agg_width = agg_width.max(max_width);
                        agg_height = agg_height.max(max_height);
                    }
                    if agg_bitrate > 0 {
                        out.push(RtcpVideoFeedback::MsRtpVsr {
                            max_bitrate_bps: agg_bitrate,
                            max_width: agg_width,
                            max_height: agg_height,
                        });
                    }
                }
            }
            _ => {}
        }
        off += sub_len;
    }
    out
}

/// Builds a valid 32-byte RFC 3550 RTCP Receiver Report (`PT=201, RC=1`) carrying
/// packet loss (`fraction_lost` in 1/256ths) and `jitter` for adaptive video feedback.
pub fn build_rtcp_receiver_report(
    sender_ssrc: u32,
    media_ssrc: u32,
    fraction_lost: u8,
    cumulative_lost: u32,
    jitter: u32,
) -> Vec<u8> {
    let mut pkt = Vec::with_capacity(32);
    pkt.push(0x81); // V=2, P=0, RC=1
    pkt.push(201); // PT=201 (RR)
    pkt.extend_from_slice(&7u16.to_be_bytes()); // length = 7 (32 bytes)
    pkt.extend_from_slice(&sender_ssrc.to_be_bytes());
    // 24-byte report block
    pkt.extend_from_slice(&media_ssrc.to_be_bytes());
    let lost_word = ((u32::from(fraction_lost)) << 24) | (cumulative_lost & 0x00FF_FFFF);
    pkt.extend_from_slice(&lost_word.to_be_bytes());
    pkt.extend_from_slice(&100u32.to_be_bytes()); // extended highest seq received
    pkt.extend_from_slice(&jitter.to_be_bytes());
    pkt.extend_from_slice(&0u32.to_be_bytes()); // LSR
    pkt.extend_from_slice(&0u32.to_be_bytes()); // DLSR
    debug_assert_eq!(pkt.len(), 32);
    pkt
}

/// Builds a valid 24-byte RFC 4585 / Google REMB (`PT=206, FMT=15`) RTCP feedback packet.
pub fn build_rtcp_remb(sender_ssrc: u32, media_ssrc: u32, bitrate_bps: u64) -> Vec<u8> {
    let mut mantissa = bitrate_bps;
    let mut exp: u8 = 0;
    while mantissa > 0x3FFFF && exp < 63 {
        mantissa >>= 1;
        exp += 1;
    }
    let mut pkt = Vec::with_capacity(24);
    pkt.push(0x8F); // V=2, P=0, FMT=15 (AFB)
    pkt.push(206); // PT=206 (PSFB)
    pkt.extend_from_slice(&5u16.to_be_bytes()); // length = 5 (24 bytes)
    pkt.extend_from_slice(&sender_ssrc.to_be_bytes());
    pkt.extend_from_slice(&0u32.to_be_bytes()); // media source SSRC = 0 per draft-alvestrand-rmcat-remb
    pkt.extend_from_slice(b"REMB");
    pkt.push(1); // Num SSRCs = 1
    pkt.push((exp << 2) | (((mantissa >> 16) as u8) & 0x03));
    pkt.push((mantissa >> 8) as u8);
    pkt.push(mantissa as u8);
    pkt.extend_from_slice(&media_ssrc.to_be_bytes());
    debug_assert_eq!(pkt.len(), 24);
    pkt
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn bwe_reserves_audio_steps_down_immediately_and_recovers_smoothly() {
        let q = AdaptiveVideoQuality::new(AdaptiveBitrateConfig::webrtc_camera());
        assert_eq!(q.target_bps(), 1_000_000);
        assert_eq!(q.tier(), VideoQualityTier::High);

        // Severe congestion: 240 kbps total egress -> minus 64k audio = 176k * 0.85 = 149.6k
        let dropped = q.on_bwe_estimate(240_000);
        assert!(
            (120_000..=160_000).contains(&dropped),
            "expected immediate drop to Low tier, got {dropped}"
        );
        assert_eq!(q.tier(), VideoQualityTier::Low);
        assert_eq!(q.tier().recommended_cam_fps(), 12);

        // Recovery to 2 Mbps: ramps up smoothly rather than jumping straight to 1.5 Mbps
        let step1 = q.on_bwe_estimate(2_000_000);
        assert!(
            step1 > dropped && step1 < 400_000,
            "expected smooth ramp, got {step1}"
        );
        for _ in 0..10 {
            q.on_bwe_estimate(2_000_000);
        }
        assert!(q.target_bps() >= 1_000_000);
        assert_eq!(q.tier(), VideoQualityTier::High);
    }

    #[test]
    fn aimd_rtcp_loss_remb_and_ms_rtp_vsr_roundtrip() {
        let q = AdaptiveVideoQuality::new(AdaptiveBitrateConfig::sfb_camera());
        let start = q.target_bps();
        assert_eq!(start, 600_000);

        // 1. Parse & apply 25% packet loss RTCP Receiver Report (fraction_lost = 64)
        let rr_loss = build_rtcp_receiver_report(999, 1001, 64, 50, 1200);
        let parsed = parse_rtcp_video_feedback(&rr_loss);
        assert_eq!(
            parsed,
            vec![RtcpVideoFeedback::ReceiverReport {
                fraction_lost: 64,
                jitter: 1200,
            }]
        );
        for fb in &parsed {
            q.on_rtcp_feedback(*fb);
        }
        let after_loss = q.target_bps();
        assert!(
            after_loss < start,
            "expected bitrate drop on 25% loss: {after_loss} < {start}"
        );
        assert!(q.last_loss_percent() > 20.0);

        // 2. Clean 0% loss reports recover upward
        let rr_clean = build_rtcp_receiver_report(999, 1001, 0, 50, 100);
        for _ in 0..10 {
            for fb in parse_rtcp_video_feedback(&rr_clean) {
                q.on_rtcp_feedback(fb);
            }
        }
        assert!(
            q.target_bps() > start,
            "expected recovery above start: {}",
            q.target_bps()
        );

        // 3. REMB packet roundtrip caps bitrate immediately
        let remb = build_rtcp_remb(999, 1001, 180_000);
        let parsed_remb = parse_rtcp_video_feedback(&remb);
        assert_eq!(parsed_remb.len(), 1);
        for fb in parsed_remb {
            q.on_rtcp_feedback(fb);
        }
        assert!(
            q.target_bps() <= 140_000,
            "expected REMB backoff, got {}",
            q.target_bps()
        );

        // 4. [MS-RTP] VSR parser extracts 1080p ceiling AND K=1 keyframe bit from a compound VSR packet
        // (Builder roundtrip with `build_ms_rtp_vsr_rtcp` is also verified in `conflux-sfb-media`.)
        let mut vsr = Vec::with_capacity(100);
        vsr.push(0x8F); // V=2, FMT=15 (AFB)
        vsr.push(206); // PT=206 (PSFB)
        vsr.extend_from_slice(&24u16.to_be_bytes()); // 25*4 = 100 bytes
        vsr.extend_from_slice(&1001u32.to_be_bytes());
        vsr.extend_from_slice(&2001u32.to_be_bytes());
        // 20-byte VSR header
        vsr.extend_from_slice(&1u16.to_be_bytes()); // AFB=1
        vsr.extend_from_slice(&88u16.to_be_bytes()); // 20 + 68
        vsr.extend_from_slice(&10u32.to_be_bytes()); // MSI
        vsr.extend_from_slice(&1u16.to_be_bytes()); // req id
        vsr.extend_from_slice(&0u16.to_be_bytes());
        vsr.push(0); // ver
        vsr.push(0x80); // K=1 keyframe flag
        vsr.push(1); // 1 entry
        vsr.push(68); // entry len
        vsr.extend_from_slice(&0u32.to_be_bytes());
        let mut entry = [0u8; 68];
        entry[0] = 122; // payload type
        entry[4..6].copy_from_slice(&1920u16.to_be_bytes());
        entry[6..8].copy_from_slice(&1080u16.to_be_bytes());
        entry[8..12].copy_from_slice(&50_000u32.to_be_bytes());
        entry[16..20].copy_from_slice(&200_000u32.to_be_bytes());
        entry[38..40].copy_from_slice(&1u16.to_be_bytes()); // bin 9 => 50k + 10*200k = 2.05 Mbps
        vsr.extend_from_slice(&entry);
        let parsed_vsr = parse_rtcp_video_feedback(&vsr);
        assert!(
            parsed_vsr.iter().any(|fb| matches!(
                fb,
                RtcpVideoFeedback::MsRtpVsr {
                    max_bitrate_bps: 2_050_000,
                    max_width: 1920,
                    max_height: 1080,
                }
            )),
            "expected parsed 1080p MS-RTP VSR ceiling, got {parsed_vsr:?}"
        );
        assert!(
            parsed_vsr.contains(&RtcpVideoFeedback::KeyframeRequest),
            "expected VSR K=1 bit to emit KeyframeRequest, got {parsed_vsr:?}"
        );
        for fb in parsed_vsr {
            q.on_rtcp_feedback(fb);
        }
        assert!(q.take_keyframe_request());
        assert!(!q.take_keyframe_request());

        // 5. RFC 4585 PLI (PT=206, FMT=1) emits KeyframeRequest
        let pli = [0x81u8, 206, 0x00, 0x02, 0, 0, 0, 1, 0, 0, 0, 2];
        assert_eq!(
            parse_rtcp_video_feedback(&pli),
            vec![RtcpVideoFeedback::KeyframeRequest]
        );
    }

    #[test]
    fn camera_resolution_presets_scale_dimensions_fps_and_bitrates() {
        assert_eq!(
            CameraResolutionPreset::from_key("360p").dimensions(),
            (640, 360)
        );
        assert_eq!(
            CameraResolutionPreset::from_key("480p").dimensions(),
            (640, 480)
        );
        assert_eq!(
            CameraResolutionPreset::from_key("720p").dimensions(),
            (1280, 720)
        );
        assert_eq!(
            CameraResolutionPreset::from_key("1080p").dimensions(),
            (1920, 1080)
        );
        assert_eq!(
            CameraResolutionPreset::from_key("unknown"),
            CameraResolutionPreset::P720
        );
        assert_eq!(CameraResolutionPreset::P1080.fps(), 30);
        assert!(
            CameraResolutionPreset::P1080.bitrate_config().max_bps
                > CameraResolutionPreset::P720.bitrate_config().max_bps
        );
    }

    #[test]
    fn raising_external_cap_restores_bitrate_and_multi_entry_vsr_takes_max() {
        let q = AdaptiveVideoQuality::new(AdaptiveBitrateConfig::webrtc_camera());
        let cap_low = q.set_external_cap_bps(150_000);
        assert_eq!(cap_low, 150_000);
        // Step up cap 150k -> 600k: target must rebound instead of staying stuck at 150k
        let cap_mid = q.set_external_cap_bps(600_000);
        assert!(
            cap_mid >= 500_000,
            "raising external cap 150k->600k must rebound target_bps, got {cap_mid}"
        );

        // Multi-entry [MS-RTP] VSR (entry 0: 720p @ 1.25 Mbps, entry 1: 180p @ 150 kbps)
        // must aggregate to maximum across entries instead of last-entry-wins.
        let mut pkt = Vec::new();
        pkt.push(0x8F); // V=2, FMT=15
        pkt.push(206); // PSFB
        let total_words = (32 + 2 * 68) / 4 - 1;
        pkt.extend_from_slice(&(total_words as u16).to_be_bytes());
        pkt.extend_from_slice(&1u32.to_be_bytes());
        pkt.extend_from_slice(&2u32.to_be_bytes());
        // 20-byte VSR header
        pkt.extend_from_slice(&1u16.to_be_bytes()); // AFB=1
        pkt.extend_from_slice(&((20 + 2 * 68) as u16).to_be_bytes());
        pkt.extend_from_slice(&0xFFFF_FFFEu32.to_be_bytes());
        pkt.extend_from_slice(&1u16.to_be_bytes());
        pkt.extend_from_slice(&0u16.to_be_bytes());
        pkt.push(0); // ver
        pkt.push(0); // flags
        pkt.push(2); // 2 entries
        pkt.push(68); // entry len
        pkt.extend_from_slice(&0u32.to_be_bytes());
        // Entry 0: 1280x720, min=50k, bpl=200k, bin 5 => 1.25 Mbps
        let mut e0 = [0u8; 68];
        e0[4..6].copy_from_slice(&1280u16.to_be_bytes());
        e0[6..8].copy_from_slice(&720u16.to_be_bytes());
        e0[8..12].copy_from_slice(&50_000u32.to_be_bytes());
        e0[16..20].copy_from_slice(&200_000u32.to_be_bytes());
        e0[30..32].copy_from_slice(&1u16.to_be_bytes()); // bin 5
        pkt.extend_from_slice(&e0);
        // Entry 1: 320x180, min=50k, bpl=100k, bin 0 => 150 kbps
        let mut e1 = [0u8; 68];
        e1[4..6].copy_from_slice(&320u16.to_be_bytes());
        e1[6..8].copy_from_slice(&180u16.to_be_bytes());
        e1[8..12].copy_from_slice(&50_000u32.to_be_bytes());
        e1[16..20].copy_from_slice(&100_000u32.to_be_bytes());
        e1[20..22].copy_from_slice(&1u16.to_be_bytes()); // bin 0
        pkt.extend_from_slice(&e1);

        let parsed = parse_rtcp_video_feedback(&pkt);
        assert_eq!(
            parsed,
            vec![RtcpVideoFeedback::MsRtpVsr {
                max_bitrate_bps: 1_250_000,
                max_width: 1280,
                max_height: 720,
            }]
        );
    }

    #[test]
    fn parse_rtcp_vsr_handles_lsb_keyframe_flag_from_real_rtcasmcu() {
        // Exact 100-byte PSFB VSR captured live from real SfB Server SE RTCASMCU (flags=0x01, UCConfig=1)
        let hex = "8fce001800000b540000001400010058000000140001000200010144000000007a01003f078004380000c350000000000000271000010000000000000000000000000000000000000000001f0001000000000000000000000000000000010000000e1000";
        let bytes: Vec<u8> = (0..hex.len())
            .step_by(2)
            .map(|i| u8::from_str_radix(&hex[i..i + 2], 16).unwrap())
            .collect();
        let parsed = parse_rtcp_video_feedback(&bytes);
        assert!(
            parsed.contains(&RtcpVideoFeedback::KeyframeRequest),
            "RTCASMCU VSR with flags=0x01 must trigger KeyframeRequest, got {parsed:?}"
        );
        assert!(
            parsed.contains(&RtcpVideoFeedback::MsRtpVsr {
                max_bitrate_bps: 60_000,
                max_width: 1920,
                max_height: 1080,
            }),
            "unexpected VSR parsed ceiling: {parsed:?}"
        );
    }

    #[test]
    fn lifting_sub_floor_external_cap_restores_bitrate_to_start_bps() {
        // Regression for BBB 3.0 `cameraQualityThresholds` (cap=100 kbps < min_bps=120 kbps):
        // when the user becomes presenter and the cap is lifted (`0`) or raised (`400 kbps`),
        // `target_bps` must rebound instead of staying permanently stuck at `120 kbps (Low)`.
        let cfg = AdaptiveBitrateConfig::webrtc_camera();
        let q = AdaptiveVideoQuality::new(cfg);
        assert_eq!(q.set_external_cap_bps(100_000), cfg.min_bps);

        let raised = q.set_external_cap_bps(400_000);
        assert_eq!(
            raised, 400_000,
            "raising sub-floor external cap 100k->400k must rebound target_bps"
        );

        assert_eq!(q.set_external_cap_bps(100_000), cfg.min_bps);
        let lifted = q.set_external_cap_bps(0);
        assert_eq!(
            lifted, cfg.start_bps,
            "lifting sub-floor external cap 100k->0 must restore start_bps"
        );
    }
}
