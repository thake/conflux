//! Cross-platform hardware video acceleration prober & GStreamer codec factory.
//!
//! Probes available GPU encoders and decoders (Linux VA-API `va*`/`vaapi*`, NVIDIA NVENC/NVDEC,
//! ARM V4L2-M2M, macOS VideoToolbox, Windows MediaFoundation/D3D11/QSV) using a fast 1-frame live
//! pipeline smoke test (not just plugin discovery) so broken drivers or headless CI containers
//! transparently fall back to software (`x264enc`, `vp8enc`, `avdec_h264`, `vp8dec`, `vp9dec`).

mod builders;
mod probe;

pub use builders::{
    build_video_decoder, build_video_encoder, tune_software_video_decoder, tune_vpx_encoder,
};
use builders::{has_prop, make_configured_encoder};
use probe::run_live_hardware_probe;

use crate::error::{MediaError, Result};
use gstreamer as gst;
use gstreamer::prelude::*;
use std::sync::OnceLock;
use std::sync::atomic::{AtomicBool, Ordering};
use std::time::Duration;
use tracing::{debug, info};

/// Supported video codecs across Conflux protocols (SfB 2019, BBB 3.0/4.0, LiveKit, CMS).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
#[repr(u8)]
pub enum VideoCodec {
    Vp8 = 0,
    H264 = 1,
    Vp9 = 2,
    Av1 = 3,
}

impl VideoCodec {
    pub fn as_str(self) -> &'static str {
        match self {
            Self::Vp8 => "VP8",
            Self::H264 => "H.264",
            Self::Vp9 => "VP9",
            Self::Av1 => "AV1",
        }
    }

    pub fn sdp_name(self) -> &'static str {
        match self {
            Self::Vp8 => "VP8",
            Self::H264 => "H264",
            Self::Vp9 => "VP9",
            Self::Av1 => "AV1",
        }
    }

    pub fn from_sdp_name(name: &str) -> Self {
        let lower = name.to_ascii_lowercase();
        if lower.contains("h264") || lower.contains("avc") {
            Self::H264
        } else if lower.contains("vp9") {
            Self::Vp9
        } else if lower.contains("av1") {
            Self::Av1
        } else {
            Self::Vp8
        }
    }

    pub fn from_u8(v: u8) -> Self {
        match v {
            1 => Self::H264,
            2 => Self::Vp9,
            3 => Self::Av1,
            _ => Self::Vp8,
        }
    }
}

/// How live target bitrate updates are applied to a given GStreamer video encoder element.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum BitrateControl {
    /// Unsigned 32-bit `bitrate` property in kbps (e.g. `vah264enc`, `x264enc`, `nvh264enc`,
    /// `vaapih264enc`, `vtenc_h264`, `mfh264enc`, `vavp8enc`).
    KbpsU32(&'static str),
    /// Signed 32-bit `target-bitrate` property in bps (e.g. `vp8enc`, `vp9enc`).
    BpsI32(&'static str),
    /// Unsigned 32-bit `bitrate` property in bps (e.g. `openh264enc`).
    BpsU32(&'static str),
    /// V4L2-M2M `extra-controls` structure (`controls,video_bitrate=<bps>`) used by `v4l2h264enc`.
    V4l2ExtraControls,
    /// Encoder does not expose a mutable live bitrate property.
    None,
}

/// Hardware video acceleration capabilities verified on this machine at runtime.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct HwAccelCapabilities {
    pub h264_enc: Option<String>,
    pub h264_dec: Option<String>,
    pub vp8_enc: Option<String>,
    pub vp8_dec: Option<String>,
    pub vp9_enc: Option<String>,
    pub vp9_dec: Option<String>,
    pub av1_enc: Option<String>,
    pub av1_dec: Option<String>,
    /// True when GStreamer VA-API `vapostproc` passed a live 1-frame GPU scale/CSC smoke test
    /// (enables zero-copy PipeWire `memory:DMABuf` capture and GPU scaling/BGRA->I420/NV12).
    pub va_postproc: bool,
}

impl HwAccelCapabilities {
    pub fn any_available(&self) -> bool {
        self.h264_enc.is_some()
            || self.h264_dec.is_some()
            || self.vp8_enc.is_some()
            || self.vp8_dec.is_some()
            || self.vp9_enc.is_some()
            || self.vp9_dec.is_some()
            || self.av1_enc.is_some()
            || self.av1_dec.is_some()
    }

    pub fn backend_family(&self) -> &'static str {
        let first = self
            .h264_enc
            .as_deref()
            .or(self.h264_dec.as_deref())
            .or(self.vp8_enc.as_deref())
            .or(self.vp8_dec.as_deref())
            .or(self.vp9_enc.as_deref())
            .or(self.vp9_dec.as_deref())
            .or(self.av1_enc.as_deref())
            .or(self.av1_dec.as_deref());
        match first {
            Some(name) if name.starts_with("vaapi") => "VA-API",
            Some(name) if name.starts_with("va") => "VA-API",
            Some(name) if name.starts_with("nv") => "NVENC/NVDEC",
            Some(name) if name.starts_with("v4l2") => "V4L2-M2M",
            Some(name) if name.starts_with("vt") => "VideoToolbox",
            Some(name) if name.starts_with("d3d11") || name.starts_with("mf") => "D3D11/MF",
            Some(name) if name.starts_with("qsv") => "Intel QSV",
            _ => "Software",
        }
    }

    /// Compact human-readable summary for the Settings UI and call diagnostics tooltip,
    /// e.g. `"VA-API (H.264 enc/dec, VP9 dec)"` or `"Software (CPU)"`.
    pub fn summary_label(&self) -> String {
        if !self.any_available() {
            return "Software (CPU)".to_string();
        }
        let mut codecs = Vec::new();
        match (self.h264_enc.is_some(), self.h264_dec.is_some()) {
            (true, true) => codecs.push("H.264 enc/dec"),
            (true, false) => codecs.push("H.264 enc"),
            (false, true) => codecs.push("H.264 dec"),
            (false, false) => {}
        }
        match (self.vp8_enc.is_some(), self.vp8_dec.is_some()) {
            (true, true) => codecs.push("VP8 enc/dec"),
            (true, false) => codecs.push("VP8 enc"),
            (false, true) => codecs.push("VP8 dec"),
            (false, false) => {}
        }
        match (self.vp9_enc.is_some(), self.vp9_dec.is_some()) {
            (true, true) => codecs.push("VP9 enc/dec"),
            (true, false) => codecs.push("VP9 enc"),
            (false, true) => codecs.push("VP9 dec"),
            (false, false) => {}
        }
        match (self.av1_enc.is_some(), self.av1_dec.is_some()) {
            (true, true) => codecs.push("AV1 enc/dec"),
            (true, false) => codecs.push("AV1 enc"),
            (false, true) => codecs.push("AV1 dec"),
            (false, false) => {}
        }
        format!("{} ({})", self.backend_family(), codecs.join(", "))
    }
}

/// Constructed GStreamer video encoder together with its metadata & live control helpers.
#[derive(Debug, Clone)]
pub struct BuiltVideoEncoder {
    pub element: gst::Element,
    pub element_name: String,
    pub codec: VideoCodec,
    pub is_hardware: bool,
    pub input_format: &'static str,
    pub bitrate_ctrl: BitrateControl,
}

impl BuiltVideoEncoder {
    /// Updates live encoder target bitrate (called from BWE / RTCP adaptive-quality loops).
    pub fn set_bitrate_bps(&self, bps: u32) {
        apply_encoder_bitrate(&self.element, &self.element_name, self.bitrate_ctrl, bps);
    }

    /// Requests an immediate keyframe (IDR / VP8 keyframe) via upstream `GstForceKeyUnit`.
    pub fn force_keyframe(&self) -> bool {
        if let Some(src_pad) = self.element.static_pad("src") {
            let ev = gst::event::CustomUpstream::new(
                gst::Structure::builder("GstForceKeyUnit")
                    .field("all-headers", true)
                    .build(),
            );
            src_pad.send_event(ev)
        } else {
            false
        }
    }

    /// Human-readable label for logs/tooltips, e.g. `"H.264 (vah264enc, GPU)"` or `"VP8 (vp8enc, CPU)"`.
    pub fn display_label(&self) -> String {
        let mode = if self.is_hardware { "GPU" } else { "CPU" };
        format!("{} ({}, {})", self.codec.as_str(), self.element_name, mode)
    }

    /// Creates a weak handle suitable for GStreamer pad probes and `AppSink` callbacks so
    /// callbacks never form strong GObject reference cycles back to the encoder element.
    pub fn downgrade(&self) -> WeakVideoEncoder {
        WeakVideoEncoder {
            element: self.element.downgrade(),
            element_name: self.element_name.clone(),
            codec: self.codec,
            is_hardware: self.is_hardware,
            bitrate_ctrl: self.bitrate_ctrl,
        }
    }
}

/// Weak reference counterpart to [`BuiltVideoEncoder`] for use inside GStreamer callbacks and
/// pad probes so no strong `GstElement` reference cycle prevents encoder finalization.
#[derive(Debug, Clone)]
pub struct WeakVideoEncoder {
    element: gst::glib::WeakRef<gst::Element>,
    pub element_name: String,
    pub codec: VideoCodec,
    pub is_hardware: bool,
    pub bitrate_ctrl: BitrateControl,
}

fn apply_vp9_svc_bitrates(element: &gst::Element, total_bps: u32) {
    if !has_prop(element, "temporal-scalability-target-bitrate") {
        return;
    }
    let total = total_bps.clamp(90_000, 12_000_000) as i32;
    let t0 = ((total as i64 * 45) / 100).max(40_000) as i32;
    let t1 = ((total as i64 * 70) / 100).max(t0 as i64 + 10_000) as i32;
    let t2 = total.max(t1 + 10_000);
    let arr = gst::glib::ValueArray::new([t0.to_value(), t1.to_value(), t2.to_value()]);
    element.set_property("temporal-scalability-target-bitrate", arr);
}

fn apply_encoder_bitrate(
    element: &gst::Element,
    element_name: &str,
    bitrate_ctrl: BitrateControl,
    bps: u32,
) {
    let effective_bps = if element_name == "vp9enc" {
        let min_svc = bps.max(90_000);
        apply_vp9_svc_bitrates(element, min_svc);
        min_svc
    } else {
        bps
    };
    match bitrate_ctrl {
        BitrateControl::KbpsU32(prop) => {
            if has_prop(element, prop) {
                let kbps = (effective_bps / 1000).clamp(64, 12_000);
                builders::set_prop_u32_or_i32(element, prop, kbps);
            }
        }
        BitrateControl::BpsI32(prop) => {
            if has_prop(element, prop) {
                let clamped = effective_bps.clamp(64_000, 12_000_000);
                builders::set_prop_u32_or_i32(element, prop, clamped);
            }
        }
        BitrateControl::BpsU32(prop) => {
            if has_prop(element, prop) {
                let clamped = effective_bps.clamp(64_000, 12_000_000);
                builders::set_prop_u32_or_i32(element, prop, clamped);
            }
        }
        BitrateControl::V4l2ExtraControls => {
            if has_prop(element, "extra-controls") {
                let clamped = effective_bps.clamp(64_000, 12_000_000) as i32;
                let ctrl = gst::Structure::builder("controls")
                    .field("video_bitrate", clamped)
                    .build();
                element.set_property("extra-controls", ctrl);
            }
        }
        BitrateControl::None => {}
    }
}

impl WeakVideoEncoder {
    pub fn set_bitrate_bps(&self, bps: u32) {
        let Some(element) = self.element.upgrade() else {
            return;
        };
        apply_encoder_bitrate(&element, &self.element_name, self.bitrate_ctrl, bps);
    }

    pub fn force_keyframe(&self) -> bool {
        let Some(element) = self.element.upgrade() else {
            return false;
        };
        if let Some(src_pad) = element.static_pad("src") {
            let ev = gst::event::CustomUpstream::new(
                gst::Structure::builder("GstForceKeyUnit")
                    .field("all-headers", true)
                    .build(),
            );
            src_pad.send_event(ev)
        } else {
            false
        }
    }

    pub fn display_label(&self) -> String {
        let mode = if self.is_hardware { "GPU" } else { "CPU" };
        format!("{} ({}, {})", self.codec.as_str(), self.element_name, mode)
    }

    /// Returns `true` when this encoder supports live in-place mid-stream resolution changes
    /// via upstream `videoscale ! capsfilter` renegotiation.
    ///
    /// Software encoders (`x264enc`, `vp8enc`, `vp9enc`, `openh264enc`, `svtav1enc`) support
    /// in-place resolution changes cleanly. Hardware encoders (`va*`, `v4l2*`, `qsv*`, `nv*`)
    /// frequently reject in-place surface-pool shrinks (`GST_FLOW_NOT_NEGOTIATED` or VA import
    /// assertions), so hardware encoders adapt bitrate/QP dynamically instead.
    pub fn supports_in_place_resolution_scaling(&self) -> bool {
        !self.is_hardware
    }
}

/// Constructed GStreamer video decoder together with its metadata & parser requirements.
#[derive(Debug, Clone)]
pub struct BuiltVideoDecoder {
    pub element: gst::Element,
    pub element_name: String,
    pub codec: VideoCodec,
    pub is_hardware: bool,
    pub parser_name: Option<&'static str>,
}

impl BuiltVideoDecoder {
    pub fn display_label(&self) -> String {
        let mode = if self.is_hardware { "GPU" } else { "CPU" };
        format!("{} ({}, {})", self.codec.as_str(), self.element_name, mode)
    }
}

static HW_ACCEL_ENABLED: AtomicBool = AtomicBool::new(true);
static HW_FORCE_DISABLED: AtomicBool = AtomicBool::new(false);
static HW_CAPS_CACHE: OnceLock<HwAccelCapabilities> = OnceLock::new();
static EMPTY_HW_CAPS: HwAccelCapabilities = HwAccelCapabilities {
    h264_enc: None,
    h264_dec: None,
    vp8_enc: None,
    vp8_dec: None,
    vp9_enc: None,
    vp9_dec: None,
    av1_enc: None,
    av1_dec: None,
    va_postproc: false,
};

fn env_disables_hw_accel() -> bool {
    std::env::var("CONFLUX_HW_ACCEL").ok().is_some_and(|v| {
        matches!(
            v.trim().to_ascii_lowercase().as_str(),
            "0" | "false" | "off" | "no"
        )
    })
}

/// Permanently disables hardware video acceleration for this process (e.g. `--no-hw-accel` CLI flag)
/// and guarantees GPU drivers are never probed.
pub fn force_disable_hw_accel() {
    HW_FORCE_DISABLED.store(true, Ordering::Relaxed);
    HW_ACCEL_ENABLED.store(false, Ordering::Relaxed);
}

/// Returns `true` when hardware acceleration was force-disabled via `--no-hw-accel` or `CONFLUX_HW_ACCEL=0`.
pub fn is_hw_accel_force_disabled() -> bool {
    HW_FORCE_DISABLED.load(Ordering::Relaxed) || env_disables_hw_accel()
}

/// Enables or disables hardware video acceleration globally (persisted via UI settings).
pub fn set_hw_accel_enabled(enabled: bool) {
    HW_ACCEL_ENABLED.store(enabled, Ordering::Relaxed);
}

/// Returns `true` when hardware video acceleration is enabled by settings and not force-disabled
/// by `--no-hw-accel` or `CONFLUX_HW_ACCEL=0`.
pub fn is_hw_accel_enabled() -> bool {
    !is_hw_accel_force_disabled() && HW_ACCEL_ENABLED.load(Ordering::Relaxed)
}

/// Selects the preferred outbound video codec from verified hardware encoder capabilities.
///
/// Priority when hardware acceleration is enabled:
/// 1. `H264` — broadest WebRTC/SFU/MCU interoperability and GPU silicon support (`vah264enc`,
///    `nvh264enc`, `qsvh264enc`, `vtenc_h264`, `mfh264enc`, `v4l2h264enc`).
/// 2. `Vp9` — hardware VP9 (`vavp9enc`, `nvvp9enc`, `qsvvp9enc`) for spatial/SVC efficiency.
/// 3. `Vp8` — hardware VP8 (`vavp8enc`, `nvvp8enc`, `qsvvp8enc`).
/// 4. `Av1` — hardware AV1 (`vaav1enc`, `nvav1enc`, `qsvav1enc`, `vtenc_av1`, `mfav1enc`).
/// 5. `Vp8` — software CPU fallback when hardware acceleration is disabled (`--no-hw-accel`)
///    or no verified hardware video encoder is available.
pub fn preferred_hw_encode_codec(caps: &HwAccelCapabilities, hw_enabled: bool) -> VideoCodec {
    if !hw_enabled {
        return VideoCodec::Vp8;
    }
    if caps.h264_enc.is_some() {
        VideoCodec::H264
    } else if caps.vp9_enc.is_some() {
        VideoCodec::Vp9
    } else if caps.vp8_enc.is_some() {
        VideoCodec::Vp8
    } else if caps.av1_enc.is_some() {
        VideoCodec::Av1
    } else {
        VideoCodec::Vp8
    }
}

/// Resolves the auto-selected outbound video codec for this machine using the active
/// `--no-hw-accel` / Settings toggle and cached GPU probe results.
pub fn preferred_auto_video_codec() -> VideoCodec {
    if !is_hw_accel_enabled() {
        return VideoCodec::Vp8;
    }
    let caps = probe_capabilities();
    if caps.h264_enc.is_some() && gst::ElementFactory::find("h264parse").is_none() {
        // WebRTC H.264 publishing requires `h264parse` (`gst-plugins-bad`) for AU alignment &
        // SPS/PPS insertion; skip H.264 auto-selection so VP9/VP8/AV1 HW or CPU VP8 is chosen.
        let mut without_h264 = caps.clone();
        without_h264.h264_enc = None;
        return preferred_hw_encode_codec(&without_h264, true);
    }
    preferred_hw_encode_codec(caps, true)
}

/// Returns `true` when hardware H.264 encoding is both enabled and verified working on this GPU.
/// Used by WebRTC backends to prefer H.264 (with VP8 fallback) over software VP8.
pub fn should_prefer_h264_encode() -> bool {
    is_hw_accel_enabled()
        && probe_capabilities().h264_enc.is_some()
        && gst::ElementFactory::find("h264parse").is_some()
}

/// Returns `true` when at least one usable local GStreamer AV1 **encoder** is available
/// (honoring `--no-hw-accel` / Settings toggle and live-verified GPU capabilities).
pub fn has_av1_encode_support() -> bool {
    if gst::ElementFactory::find("av1enc").is_some()
        || gst::ElementFactory::find("svtav1enc").is_some()
    {
        return true;
    }
    is_hw_accel_enabled() && probe_capabilities().av1_enc.is_some()
}

/// Returns `true` when at least one usable local GStreamer AV1 **decoder** is available
/// (honoring `--no-hw-accel` / Settings toggle and live-verified GPU capabilities).
pub fn has_av1_decode_support() -> bool {
    if gst::ElementFactory::find("av1parse").is_none() {
        return false;
    }
    if gst::ElementFactory::find("dav1ddec").is_some()
        || gst::ElementFactory::find("av1dec").is_some()
    {
        return true;
    }
    is_hw_accel_enabled() && probe_capabilities().av1_dec.is_some()
}

/// Returns `true` when BOTH AV1 encode and decode are available on this host.
pub fn has_av1_support() -> bool {
    has_av1_encode_support() && has_av1_decode_support()
}

/// Returns `true` when at least one usable local GStreamer H.264 **encoder** is available
/// for WebRTC publishing (honoring `--no-hw-accel` / Settings toggle, live-verified GPU
/// capabilities, and required `h264parse` AU framing element).
pub fn has_h264_encode_support() -> bool {
    if gst::ElementFactory::find("h264parse").is_none() {
        return false;
    }
    if gst::ElementFactory::find("x264enc").is_some()
        || gst::ElementFactory::find("openh264enc").is_some()
    {
        return true;
    }
    is_hw_accel_enabled() && probe_capabilities().h264_enc.is_some()
}

/// Returns `true` when at least one usable local GStreamer H.264 **decoder** is available
/// (honoring `--no-hw-accel` / Settings toggle and live-verified GPU capabilities).
pub fn has_h264_decode_support() -> bool {
    if gst::ElementFactory::find("avdec_h264").is_some()
        || gst::ElementFactory::find("openh264dec").is_some()
    {
        return true;
    }
    is_hw_accel_enabled() && probe_capabilities().h264_dec.is_some()
}

/// Returns `true` when BOTH H.264 encode and decode are available on this host.
pub fn has_h264_support() -> bool {
    has_h264_encode_support() && has_h264_decode_support()
}

/// Returns a display summary of the active acceleration state without probing GPU drivers when
/// hardware acceleration is disabled.
pub fn active_summary_label() -> String {
    if !is_hw_accel_enabled() {
        return "Disabled (Software CPU)".to_string();
    }
    probe_capabilities().summary_label()
}

/// Non-blocking variant of [`active_summary_label`] for UI startup: returns `None` when hardware
/// acceleration is enabled but the background GPU probe has not finished yet.
pub fn try_cached_active_summary_label() -> Option<String> {
    if !is_hw_accel_enabled() {
        return Some("Disabled (Software CPU)".to_string());
    }
    HW_CAPS_CACHE.get().map(HwAccelCapabilities::summary_label)
}

/// Returns the cached hardware video acceleration capabilities verified on this machine.
/// Must be called after `gstreamer::init()`. Returns empty capabilities without touching GPU
/// drivers when disabled via `--no-hw-accel`, `CONFLUX_HW_ACCEL=0`, or persisted Settings.
pub fn probe_capabilities() -> &'static HwAccelCapabilities {
    if !is_hw_accel_enabled() {
        return &EMPTY_HW_CAPS;
    }
    HW_CAPS_CACHE.get_or_init(|| {
        let _ = gst::init();
        let caps = run_live_hardware_probe();
        info!(
            summary = %caps.summary_label(),
            h264_enc = ?caps.h264_enc,
            h264_dec = ?caps.h264_dec,
            vp8_enc = ?caps.vp8_enc,
            vp8_dec = ?caps.vp8_dec,
            vp9_enc = ?caps.vp9_enc,
            vp9_dec = ?caps.vp9_dec,
            av1_enc = ?caps.av1_enc,
            av1_dec = ?caps.av1_dec,
            "Probed GPU hardware video acceleration capabilities"
        );
        caps
    })
}
