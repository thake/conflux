//! Cross-platform hardware video acceleration prober & GStreamer codec factory.
//!
//! Probes available GPU encoders and decoders (Linux VA-API `va*`/`vaapi*`, NVIDIA NVENC/NVDEC,
//! ARM V4L2-M2M, macOS VideoToolbox, Windows MediaFoundation/D3D11/QSV) using a fast 1-frame live
//! pipeline smoke test (not just plugin discovery) so broken drivers or headless CI containers
//! transparently fall back to software (`x264enc`, `vp8enc`, `avdec_h264`, `vp8dec`, `vp9dec`).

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
    pub av1_dec: Option<String>,
}

impl HwAccelCapabilities {
    pub fn any_available(&self) -> bool {
        self.h264_enc.is_some()
            || self.h264_dec.is_some()
            || self.vp8_enc.is_some()
            || self.vp8_dec.is_some()
            || self.vp9_enc.is_some()
            || self.vp9_dec.is_some()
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
        if self.av1_dec.is_some() {
            codecs.push("AV1 dec");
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
            let kbps = (effective_bps / 1000).clamp(64, 12_000);
            element.set_property(prop, kbps);
        }
        BitrateControl::BpsI32(prop) => {
            let clamped = effective_bps.clamp(64_000, 12_000_000) as i32;
            element.set_property(prop, clamped);
        }
        BitrateControl::BpsU32(prop) => {
            let clamped = effective_bps.clamp(64_000, 12_000_000);
            element.set_property(prop, clamped);
        }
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
    /// Software encoders (`x264enc`, `vp8enc`, `vp9enc`, `openh264enc`, `svtav1enc`) and non-VA
    /// encoders support in-place resolution changes cleanly. GStreamer's `va*enc` (`vah264enc`,
    /// `vavp8enc`, `vavp9enc`) fails `gst_va_buffer_importer_import` (`dinfo->width <= sinfo->width`)
    /// when input resolution shrinks in-place without destroying the VA surface pool.
    pub fn supports_in_place_resolution_scaling(&self) -> bool {
        !self.element_name.starts_with("va")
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
    av1_dec: None,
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

/// Returns `true` when hardware H.264 encoding is both enabled and verified working on this GPU.
/// Used by WebRTC backends to prefer H.264 (with VP8 fallback) over software VP8.
pub fn should_prefer_h264_encode() -> bool {
    is_hw_accel_enabled() && probe_capabilities().h264_enc.is_some()
}

/// Returns `true` when at least one local GStreamer AV1 encoder or decoder plugin is available
/// so WebRTC SDP offers only advertise AV1 when the host can actually encode/decode it.
pub fn has_av1_support() -> bool {
    gst::ElementFactory::find("svtav1enc").is_some()
        || gst::ElementFactory::find("av1enc").is_some()
        || gst::ElementFactory::find("dav1ddec").is_some()
        || gst::ElementFactory::find("av1dec").is_some()
}

/// Returns a display summary of the active acceleration state without probing GPU drivers when
/// hardware acceleration is disabled.
pub fn active_summary_label() -> String {
    if !is_hw_accel_enabled() {
        return "Disabled (Software CPU)".to_string();
    }
    probe_capabilities().summary_label()
}

/// Returns the cached hardware video acceleration capabilities verified on this machine.
/// Must be called after `gstreamer::init()`. Returns empty capabilities without touching GPU
/// drivers when force-disabled via `--no-hw-accel` or `CONFLUX_HW_ACCEL=0`.
pub fn probe_capabilities() -> &'static HwAccelCapabilities {
    if is_hw_accel_force_disabled() {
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
            av1_dec = ?caps.av1_dec,
            "Probed GPU hardware video acceleration capabilities"
        );
        caps
    })
}

const H264_HW_ENCODERS: &[&str] = &[
    "vah264enc",
    "nvh264enc",
    "vaapih264enc",
    "v4l2h264enc",
    "vtenc_h264_hw",
    "vtenc_h264",
    "mfh264enc",
    "qsvh264enc",
];

const H264_HW_DECODERS: &[&str] = &[
    "vah264dec",
    "nvh264dec",
    "nvh264sldec",
    "vaapih264dec",
    "v4l2h264dec",
    "vtdec_hw",
    "vtdec",
    "d3d11h264dec",
    "qsvh264dec",
];

const VP8_HW_ENCODERS: &[&str] = &["vavp8enc", "vaapivp8enc"];
const VP8_HW_DECODERS: &[&str] = &[
    "vavp8dec",
    "nvvp8dec",
    "nvvp8sldec",
    "vaapivp8dec",
    "v4l2vp8dec",
    "d3d11vp8dec",
];

const VP9_HW_ENCODERS: &[&str] = &["vavp9enc", "vaapivp9enc", "qsvvp9enc"];
const VP9_HW_DECODERS: &[&str] = &[
    "vavp9dec",
    "nvvp9dec",
    "nvvp9sldec",
    "vaapivp9dec",
    "v4l2vp9dec",
    "d3d11vp9dec",
    "qsvvp9dec",
];

const AV1_HW_DECODERS: &[&str] = &["vaav1dec", "nvav1dec", "d3d11av1dec", "qsvav1dec"];

fn run_live_hardware_probe() -> HwAccelCapabilities {
    let mut caps = HwAccelCapabilities::default();

    for &name in H264_HW_ENCODERS {
        if probe_encoder_element(name, VideoCodec::H264) {
            caps.h264_enc = Some(name.to_string());
            break;
        }
    }
    for &name in H264_HW_DECODERS {
        if probe_decoder_element(name, VideoCodec::H264, caps.h264_enc.as_deref()) {
            caps.h264_dec = Some(name.to_string());
            break;
        }
    }
    for &name in VP8_HW_ENCODERS {
        if probe_encoder_element(name, VideoCodec::Vp8) {
            caps.vp8_enc = Some(name.to_string());
            break;
        }
    }
    for &name in VP8_HW_DECODERS {
        if probe_decoder_element(name, VideoCodec::Vp8, caps.vp8_enc.as_deref()) {
            caps.vp8_dec = Some(name.to_string());
            break;
        }
    }
    for &name in VP9_HW_ENCODERS {
        if probe_encoder_element(name, VideoCodec::Vp9) {
            caps.vp9_enc = Some(name.to_string());
            break;
        }
    }
    for &name in VP9_HW_DECODERS {
        if probe_decoder_element(name, VideoCodec::Vp9, caps.vp9_enc.as_deref()) {
            caps.vp9_dec = Some(name.to_string());
            break;
        }
    }
    for &name in AV1_HW_DECODERS {
        if probe_decoder_element(name, VideoCodec::Av1, None) {
            caps.av1_dec = Some(name.to_string());
            break;
        }
    }

    caps
}

/// Runs a tiny 1-frame pipeline (`videotestsrc -> videoconvert -> enc -> fakesink`)
/// to verify that a hardware encoder actually opens the GPU device and produces output.
fn probe_encoder_element(name: &str, codec: VideoCodec) -> bool {
    if gst::ElementFactory::find(name).is_none() {
        return false;
    }
    let Ok(built) = make_configured_encoder(name, codec, 400_000, 15, true) else {
        return false;
    };
    let pipe = gst::Pipeline::new();
    let Ok(src) = gst::ElementFactory::make("videotestsrc")
        .property("num-buffers", 2i32)
        .build()
    else {
        return false;
    };
    let raw_caps = gst::Caps::builder("video/x-raw")
        .field("format", built.input_format)
        .field("width", 320i32)
        .field("height", 180i32)
        .field("framerate", gst::Fraction::new(15, 1))
        .build();
    let Ok(conv) = gst::ElementFactory::make("videoconvert").build() else {
        return false;
    };
    let Ok(cf) = gst::ElementFactory::make("capsfilter")
        .property("caps", &raw_caps)
        .build()
    else {
        return false;
    };
    let Ok(sink) = gst::ElementFactory::make("fakesink")
        .property("sync", false)
        .build()
    else {
        return false;
    };

    let out_cf = if codec == VideoCodec::H264 {
        let h264_caps = gst::Caps::builder("video/x-h264")
            .field("profile", "constrained-baseline")
            .field("stream-format", "byte-stream")
            .build();
        gst::ElementFactory::make("capsfilter")
            .property("caps", &h264_caps)
            .build()
            .ok()
    } else {
        None
    };

    let ok = if let Some(ref ocf) = out_cf {
        pipe.add_many([&src, &conv, &cf, &built.element, ocf, &sink])
            .is_ok()
            && gst::Element::link_many([&src, &conv, &cf, &built.element, ocf, &sink]).is_ok()
    } else {
        pipe.add_many([&src, &conv, &cf, &built.element, &sink])
            .is_ok()
            && gst::Element::link_many([&src, &conv, &cf, &built.element, &sink]).is_ok()
    };
    if !ok {
        return false;
    }

    let success = run_probe_pipeline_to_eos(&pipe);
    debug!(
        element = name,
        ?codec,
        success,
        "HW encoder live probe result"
    );
    success
}

/// Verifies a hardware decoder with a 1-frame encode -> parse -> hw-decode -> fakesink roundtrip
/// (or READY state transition if no matching encoder is installed to feed it).
fn probe_decoder_element(name: &str, codec: VideoCodec, hw_enc_hint: Option<&str>) -> bool {
    if gst::ElementFactory::find(name).is_none() {
        return false;
    }
    let Ok(dec) = gst::ElementFactory::make(name).build() else {
        return false;
    };

    // Pick a fast feeder encoder (prefer already-verified HW encoder or SW encoder)
    let feeder_name = match codec {
        VideoCodec::H264 => hw_enc_hint
            .filter(|n| gst::ElementFactory::find(n).is_some())
            .or_else(|| {
                ["x264enc", "openh264enc"]
                    .into_iter()
                    .find(|n| gst::ElementFactory::find(n).is_some())
            }),
        VideoCodec::Vp8 => hw_enc_hint
            .filter(|n| gst::ElementFactory::find(n).is_some())
            .or_else(|| gst::ElementFactory::find("vp8enc").map(|_| "vp8enc")),
        VideoCodec::Vp9 => hw_enc_hint
            .filter(|n| gst::ElementFactory::find(n).is_some())
            .or_else(|| gst::ElementFactory::find("vp9enc").map(|_| "vp9enc")),
        VideoCodec::Av1 => None,
    };

    let Some(enc_name) = feeder_name else {
        // Fallback when no encoder for that codec is available (e.g. AV1): verify READY state
        let ok = dec.set_state(gst::State::Ready).is_ok();
        let _ = dec.set_state(gst::State::Null);
        debug!(element = name, ?codec, ok, "HW decoder READY probe result");
        return ok;
    };

    let is_hw_feeder = hw_enc_hint.is_some_and(|h| h == enc_name);
    let Ok(built_enc) = make_configured_encoder(enc_name, codec, 400_000, 15, is_hw_feeder) else {
        return false;
    };

    let pipe = gst::Pipeline::new();
    let Ok(src) = gst::ElementFactory::make("videotestsrc")
        .property("num-buffers", 2i32)
        .build()
    else {
        return false;
    };
    let raw_caps = gst::Caps::builder("video/x-raw")
        .field("format", built_enc.input_format)
        .field("width", 320i32)
        .field("height", 180i32)
        .field("framerate", gst::Fraction::new(15, 1))
        .build();
    let Ok(conv_in) = gst::ElementFactory::make("videoconvert").build() else {
        return false;
    };
    let Ok(cf) = gst::ElementFactory::make("capsfilter")
        .property("caps", &raw_caps)
        .build()
    else {
        return false;
    };
    let parser = match codec {
        VideoCodec::H264 => gst::ElementFactory::make("h264parse").build().ok(),
        VideoCodec::Vp9 => gst::ElementFactory::make("vp9parse").build().ok(),
        _ => None,
    };
    let Ok(conv_out) = gst::ElementFactory::make("videoconvert").build() else {
        return false;
    };
    let Ok(sink) = gst::ElementFactory::make("fakesink")
        .property("sync", false)
        .build()
    else {
        return false;
    };

    let linked = if let Some(ref p) = parser {
        pipe.add_many([
            &src,
            &conv_in,
            &cf,
            &built_enc.element,
            p,
            &dec,
            &conv_out,
            &sink,
        ])
        .is_ok()
            && gst::Element::link_many([
                &src,
                &conv_in,
                &cf,
                &built_enc.element,
                p,
                &dec,
                &conv_out,
                &sink,
            ])
            .is_ok()
    } else {
        pipe.add_many([
            &src,
            &conv_in,
            &cf,
            &built_enc.element,
            &dec,
            &conv_out,
            &sink,
        ])
        .is_ok()
            && gst::Element::link_many([
                &src,
                &conv_in,
                &cf,
                &built_enc.element,
                &dec,
                &conv_out,
                &sink,
            ])
            .is_ok()
    };
    if !linked {
        return false;
    }

    let success = run_probe_pipeline_to_eos(&pipe);
    debug!(
        element = name,
        ?codec,
        success,
        "HW decoder live probe result"
    );
    success
}

fn run_probe_pipeline_to_eos(pipe: &gst::Pipeline) -> bool {
    if pipe.set_state(gst::State::Playing).is_err() {
        let _ = pipe.set_state(gst::State::Null);
        return false;
    }
    let success = if let Some(bus) = pipe.bus() {
        match bus.timed_pop_filtered(
            gst::ClockTime::from_mseconds(Duration::from_secs(2).as_millis() as u64),
            &[gst::MessageType::Eos, gst::MessageType::Error],
        ) {
            Some(msg) => matches!(msg.view(), gst::MessageView::Eos(_)),
            None => false,
        }
    } else {
        false
    };
    let _ = pipe.set_state(gst::State::Null);
    success
}

/// Builds the best available video encoder for `codec`, preferring verified GPU hardware
/// acceleration when `allow_hw` is `true`, and falling back transparently to CPU encoders.
pub fn build_video_encoder(
    codec: VideoCodec,
    initial_bitrate_bps: u32,
    keyframe_interval: i32,
    allow_hw: bool,
) -> Result<BuiltVideoEncoder> {
    if allow_hw && !is_hw_accel_force_disabled() {
        let caps = probe_capabilities();
        let hw_name = match codec {
            VideoCodec::H264 => caps.h264_enc.as_deref(),
            VideoCodec::Vp8 => caps.vp8_enc.as_deref(),
            VideoCodec::Vp9 => caps.vp9_enc.as_deref(),
            VideoCodec::Av1 => None,
        };
        if let Some(name) = hw_name
            && let Ok(built) =
                make_configured_encoder(name, codec, initial_bitrate_bps, keyframe_interval, true)
        {
            return Ok(built);
        }
    }

    // Software fallbacks
    match codec {
        VideoCodec::H264 => {
            if let Ok(built) = make_configured_encoder(
                "x264enc",
                VideoCodec::H264,
                initial_bitrate_bps,
                keyframe_interval,
                false,
            ) {
                return Ok(built);
            }
            make_configured_encoder(
                "openh264enc",
                VideoCodec::H264,
                initial_bitrate_bps,
                keyframe_interval,
                false,
            )
        }
        VideoCodec::Vp8 => make_configured_encoder(
            "vp8enc",
            VideoCodec::Vp8,
            initial_bitrate_bps,
            keyframe_interval,
            false,
        ),
        VideoCodec::Vp9 => make_configured_encoder(
            "vp9enc",
            VideoCodec::Vp9,
            initial_bitrate_bps,
            keyframe_interval,
            false,
        ),
        VideoCodec::Av1 => {
            // Prefer `av1enc` (libaom `usage-profile=realtime, lag-in-frames=0`) for zero-lag
            // interactive WebRTC AV1, falling back to `svtav1enc` (capped CRF).
            if let Ok(built) = make_configured_encoder(
                "av1enc",
                VideoCodec::Av1,
                initial_bitrate_bps,
                keyframe_interval,
                false,
            ) {
                return Ok(built);
            }
            make_configured_encoder(
                "svtav1enc",
                VideoCodec::Av1,
                initial_bitrate_bps,
                keyframe_interval,
                false,
            )
        }
    }
}

fn has_prop(elem: &gst::Element, name: &str) -> bool {
    elem.find_property(name).is_some()
}

fn make_configured_encoder(
    name: &str,
    codec: VideoCodec,
    initial_bitrate_bps: u32,
    keyframe_interval: i32,
    is_hardware: bool,
) -> Result<BuiltVideoEncoder> {
    let elem = gst::ElementFactory::make(name)
        .build()
        .map_err(|_| MediaError::MissingElement(name.to_string()))?;

    let kbps = (initial_bitrate_bps / 1000).clamp(64, 12_000);
    let gop = keyframe_interval.max(15) as u32;

    let (input_format, bitrate_ctrl) = match name {
        "x264enc" => {
            elem.set_property_from_str("tune", "zerolatency");
            elem.set_property_from_str("speed-preset", "ultrafast");
            elem.set_property("bitrate", kbps);
            elem.set_property("key-int-max", gop);
            elem.set_property("threads", 1u32);
            elem.set_property("sliced-threads", false);
            elem.set_property("aud", false);
            if has_prop(&elem, "bframes") {
                elem.set_property("bframes", 0u32);
            }
            if has_prop(&elem, "option-string") {
                elem.set_property("option-string", "ref=1:rc-lookahead=0:b-pyramid=none");
            }
            ("I420", BitrateControl::KbpsU32("bitrate"))
        }
        "openh264enc" => {
            if has_prop(&elem, "bitrate") {
                elem.set_property("bitrate", initial_bitrate_bps.clamp(64_000, 12_000_000));
            }
            if has_prop(&elem, "gop-size") {
                elem.set_property("gop-size", gop);
            }
            if has_prop(&elem, "usage-type") {
                elem.set_property_from_str("usage-type", "camera");
            }
            ("I420", BitrateControl::BpsU32("bitrate"))
        }
        "vp8enc" | "vp9enc" => {
            elem.set_property("deadline", 1i64);
            elem.set_property("cpu-used", if name == "vp9enc" { 6i32 } else { 4i32 });
            elem.set_property("keyframe-max-dist", keyframe_interval.max(15));
            let init_vpx_bps = if name == "vp9enc" {
                initial_bitrate_bps.clamp(90_000, 12_000_000) as i32
            } else {
                initial_bitrate_bps.clamp(64_000, 12_000_000) as i32
            };
            elem.set_property("target-bitrate", init_vpx_bps);
            if has_prop(&elem, "error-resilient") {
                elem.set_property_from_str("error-resilient", "default");
            }
            // Enable 3-layer Temporal Scalability (L1T3 SVC) on VP9 with strict per-frame
            // reference/update flags so SFUs can drop T2/T1 frames cleanly without corrupting T0.
            if name == "vp9enc" && has_prop(&elem, "temporal-scalability-number-layers") {
                elem.set_property("temporal-scalability-number-layers", 3i32);
                if has_prop(&elem, "temporal-scalability-periodicity") {
                    elem.set_property("temporal-scalability-periodicity", 4i32);
                }
                if has_prop(&elem, "temporal-scalability-rate-decimator") {
                    let dec = gst::glib::ValueArray::new([
                        4i32.to_value(),
                        2i32.to_value(),
                        1i32.to_value(),
                    ]);
                    elem.set_property("temporal-scalability-rate-decimator", dec);
                }
                if has_prop(&elem, "temporal-scalability-layer-id") {
                    let lids = gst::glib::ValueArray::new([
                        0i32.to_value(),
                        2i32.to_value(),
                        1i32.to_value(),
                        2i32.to_value(),
                    ]);
                    elem.set_property("temporal-scalability-layer-id", lids);
                }
                if let Some(pspec) = elem.find_property("temporal-scalability-layer-flags") {
                    let flags_str = "<(GstVPXEncTsLayerFlags)no-ref-golden+no-ref-alt+no-upd-golden+no-upd-alt,(GstVPXEncTsLayerFlags)no-ref-golden+no-ref-alt+no-upd-last+no-upd-golden+no-upd-alt+no-upd-entropy,(GstVPXEncTsLayerFlags)no-ref-golden+no-ref-alt+no-upd-last+no-upd-alt,(GstVPXEncTsLayerFlags)no-ref-alt+no-upd-last+no-upd-golden+no-upd-alt+no-upd-entropy>";
                    if let Ok(val) = gst::glib::Value::deserialize(flags_str, pspec.value_type()) {
                        elem.set_property_from_value("temporal-scalability-layer-flags", &val);
                    }
                }
                if has_prop(&elem, "temporal-scalability-layer-sync-flags") {
                    let syncs = gst::Array::new([true, true, true, false]);
                    elem.set_property("temporal-scalability-layer-sync-flags", syncs);
                }
                apply_vp9_svc_bitrates(&elem, initial_bitrate_bps);
            }
            ("I420", BitrateControl::BpsI32("target-bitrate"))
        }
        "svtav1enc" => {
            if has_prop(&elem, "preset") {
                elem.set_property("preset", 10u32);
            }
            if has_prop(&elem, "intra-period-length") {
                elem.set_property("intra-period-length", gop as i32);
            }
            // Capped CRF (`crf=30` + `max-bitrate`) avoids `pred-struct=1` live-source stalls in
            // SVT-AV1 2.3 while supporting `GST_PARAM_MUTABLE_PLAYING` live BWE `max-bitrate`.
            if has_prop(&elem, "max-bitrate") {
                if has_prop(&elem, "crf") {
                    elem.set_property("crf", 30i32);
                }
                elem.set_property("max-bitrate", kbps);
                ("I420", BitrateControl::KbpsU32("max-bitrate"))
            } else {
                if has_prop(&elem, "target-bitrate") {
                    elem.set_property("target-bitrate", kbps);
                }
                ("I420", BitrateControl::KbpsU32("target-bitrate"))
            }
        }
        "av1enc" => {
            if has_prop(&elem, "usage-profile") {
                elem.set_property_from_str("usage-profile", "realtime");
            }
            if has_prop(&elem, "cpu-used") {
                elem.set_property("cpu-used", 8i32);
            }
            if has_prop(&elem, "end-usage") {
                elem.set_property_from_str("end-usage", "cbr");
            }
            if has_prop(&elem, "lag-in-frames") {
                elem.set_property("lag-in-frames", 0u32);
            }
            if has_prop(&elem, "keyframe-max-dist") {
                elem.set_property("keyframe-max-dist", gop as i32);
            }
            if has_prop(&elem, "target-bitrate") {
                elem.set_property("target-bitrate", kbps);
            }
            ("I420", BitrateControl::KbpsU32("target-bitrate"))
        }
        "vah264enc" | "vaapih264enc" | "qsvh264enc" => {
            if has_prop(&elem, "rate-control") {
                elem.set_property_from_str("rate-control", "cbr");
            }
            if has_prop(&elem, "bitrate") {
                elem.set_property("bitrate", kbps);
            }
            if has_prop(&elem, "key-int-max") {
                elem.set_property("key-int-max", gop);
            } else if has_prop(&elem, "keyframe-period") {
                elem.set_property("keyframe-period", gop);
            }
            if has_prop(&elem, "b-frames") {
                elem.set_property("b-frames", 0u32);
            } else if has_prop(&elem, "max-bframes") {
                elem.set_property("max-bframes", 0u32);
            }
            if has_prop(&elem, "aud") {
                elem.set_property("aud", false);
            }
            if has_prop(&elem, "target-usage") {
                elem.set_property("target-usage", 4u32);
            }
            ("NV12", BitrateControl::KbpsU32("bitrate"))
        }
        "nvh264enc" => {
            if has_prop(&elem, "rc-mode") {
                elem.set_property_from_str("rc-mode", "cbr");
            }
            if has_prop(&elem, "preset") {
                elem.set_property_from_str("preset", "low-latency-hq");
            }
            if has_prop(&elem, "zerolatency") {
                elem.set_property("zerolatency", true);
            }
            if has_prop(&elem, "bitrate") {
                elem.set_property("bitrate", kbps);
            }
            if has_prop(&elem, "gop-size") {
                elem.set_property("gop-size", gop as i32);
            }
            if has_prop(&elem, "bframes") {
                elem.set_property("bframes", 0u32);
            }
            ("NV12", BitrateControl::KbpsU32("bitrate"))
        }
        "vtenc_h264_hw" | "vtenc_h264" => {
            if has_prop(&elem, "realtime") {
                elem.set_property("realtime", true);
            }
            if has_prop(&elem, "allow-frame-reordering") {
                elem.set_property("allow-frame-reordering", false);
            }
            if has_prop(&elem, "bitrate") {
                elem.set_property("bitrate", kbps);
            }
            if has_prop(&elem, "max-keyframe-interval") {
                elem.set_property("max-keyframe-interval", gop as i32);
            }
            ("NV12", BitrateControl::KbpsU32("bitrate"))
        }
        "mfh264enc" => {
            if has_prop(&elem, "low-latency") {
                elem.set_property("low-latency", true);
            }
            if has_prop(&elem, "rc-mode") {
                elem.set_property_from_str("rc-mode", "cbr");
            }
            if has_prop(&elem, "bitrate") {
                elem.set_property("bitrate", kbps);
            }
            if has_prop(&elem, "gop-size") {
                elem.set_property("gop-size", gop as i32);
            }
            if has_prop(&elem, "bframes") {
                elem.set_property("bframes", 0u32);
            }
            ("NV12", BitrateControl::KbpsU32("bitrate"))
        }
        "vavp8enc" | "vaapivp8enc" | "vavp9enc" | "vaapivp9enc" | "qsvvp9enc" => {
            if has_prop(&elem, "rate-control") {
                elem.set_property_from_str("rate-control", "cbr");
            }
            if has_prop(&elem, "bitrate") {
                elem.set_property("bitrate", kbps);
            }
            if has_prop(&elem, "key-int-max") {
                elem.set_property("key-int-max", gop);
            } else if has_prop(&elem, "keyframe-period") {
                elem.set_property("keyframe-period", gop);
            }
            ("NV12", BitrateControl::KbpsU32("bitrate"))
        }
        _ => {
            // Generic V4L2 / AV1 fallback
            if has_prop(&elem, "bitrate") {
                elem.set_property("bitrate", kbps);
                ("NV12", BitrateControl::KbpsU32("bitrate"))
            } else {
                ("I420", BitrateControl::BpsI32("target-bitrate"))
            }
        }
    };

    Ok(BuiltVideoEncoder {
        element: elem,
        element_name: name.to_string(),
        codec,
        is_hardware,
        input_format,
        bitrate_ctrl,
    })
}

/// Builds the best available video decoder for `codec`, preferring verified GPU hardware
/// acceleration when `allow_hw` is `true`, and falling back transparently to CPU decoders.
pub fn build_video_decoder(codec: VideoCodec, allow_hw: bool) -> Result<BuiltVideoDecoder> {
    if allow_hw && !is_hw_accel_force_disabled() {
        let caps = probe_capabilities();
        let hw_name = match codec {
            VideoCodec::H264 => caps.h264_dec.as_deref(),
            VideoCodec::Vp8 => caps.vp8_dec.as_deref(),
            VideoCodec::Vp9 => caps.vp9_dec.as_deref(),
            VideoCodec::Av1 => caps.av1_dec.as_deref(),
        };
        if let Some(name) = hw_name
            && let Ok(element) = gst::ElementFactory::make(name).build()
        {
            let parser_name = match codec {
                VideoCodec::H264 => Some("h264parse"),
                VideoCodec::Vp9 => Some("vp9parse"),
                VideoCodec::Av1 => Some("av1parse"),
                VideoCodec::Vp8 => None,
            };
            return Ok(BuiltVideoDecoder {
                element,
                element_name: name.to_string(),
                codec,
                is_hardware: true,
                parser_name,
            });
        }
    }

    let (candidates, parser_name): (&[&str], Option<&'static str>) = match codec {
        VideoCodec::H264 => (&["avdec_h264", "openh264dec"], Some("h264parse")),
        VideoCodec::Vp8 => (&["vp8dec", "avdec_vp8"], None),
        VideoCodec::Vp9 => (&["vp9dec", "avdec_vp9"], None),
        VideoCodec::Av1 => (&["dav1ddec", "av1dec"], Some("av1parse")),
    };
    for &name in candidates {
        if let Ok(element) = gst::ElementFactory::make(name).build() {
            return Ok(BuiltVideoDecoder {
                element,
                element_name: name.to_string(),
                codec,
                is_hardware: false,
                parser_name,
            });
        }
    }
    Err(MediaError::MissingElement(candidates.join(" / ")))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn probe_and_software_fallback_builders_succeed() {
        let _ = gst::init();
        let caps = probe_capabilities();
        let summary = caps.summary_label();
        assert!(!summary.is_empty());

        // Forced software fallback must always work cleanly (even on GPU machines)
        let sw_h264_enc =
            build_video_encoder(VideoCodec::H264, 550_000, 15, false).expect("SW H.264 enc");
        assert!(!sw_h264_enc.is_hardware);
        sw_h264_enc.set_bitrate_bps(300_000);

        let sw_vp8_enc =
            build_video_encoder(VideoCodec::Vp8, 550_000, 15, false).expect("SW VP8 enc");
        assert!(!sw_vp8_enc.is_hardware);
        sw_vp8_enc.set_bitrate_bps(300_000);

        let sw_h264_dec = build_video_decoder(VideoCodec::H264, false).expect("SW H.264 dec");
        assert!(!sw_h264_dec.is_hardware);
        assert_eq!(sw_h264_dec.parser_name, Some("h264parse"));

        let sw_vp8_dec = build_video_decoder(VideoCodec::Vp8, false).expect("SW VP8 dec");
        assert!(!sw_vp8_dec.is_hardware);

        // When hardware is detected, allow_hw=true must select the verified hardware elements
        if let Some(ref hw_enc_name) = caps.h264_enc {
            let hw_enc =
                build_video_encoder(VideoCodec::H264, 550_000, 15, true).expect("HW H.264 enc");
            assert!(hw_enc.is_hardware);
            assert_eq!(&hw_enc.element_name, hw_enc_name);
            hw_enc.set_bitrate_bps(900_000);
        }
        if let Some(ref hw_dec_name) = caps.h264_dec {
            let hw_dec = build_video_decoder(VideoCodec::H264, true).expect("HW H.264 dec");
            assert!(hw_dec.is_hardware);
            assert_eq!(&hw_dec.element_name, hw_dec_name);
        }
    }
}
