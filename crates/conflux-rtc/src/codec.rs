//! Protocol-independent video codec types, hardware-acceleration toggle state, and runtime
//! codec-support callback bridge.
//!
//! Kept in `conflux-rtc` (zero GStreamer / GPU / `wgpu` dependencies) so pure protocol and
//! signaling crates can inspect negotiated codecs, simulcast plans, and `--no-hw-accel` state
//! without pulling in native GStreamer or graphics toolchains.

use std::sync::RwLock;
use std::sync::atomic::{AtomicBool, Ordering};

/// Supported video codecs across Conflux protocols (SfB 2019, BBB 3.0/4.0, LiveKit, CMS, Jitsi, Matrix).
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

static HW_ACCEL_ENABLED: AtomicBool = AtomicBool::new(true);
static HW_FORCE_DISABLED: AtomicBool = AtomicBool::new(false);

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

/// Snapshot of runtime local encoder/decoder codec availability supplied by `conflux-media`
/// (GStreamer + GPU probe) to `conflux-rtc` without introducing a GStreamer dependency in `conflux-rtc`.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct CodecRuntimeSupport {
    pub preferred_auto_codec: VideoCodec,
    pub av1_encode: bool,
    pub av1_decode: bool,
    pub h264_encode: bool,
    pub h264_decode: bool,
    pub hw_caps: HwAccelCapabilities,
}

impl Default for CodecRuntimeSupport {
    fn default() -> Self {
        Self {
            preferred_auto_codec: VideoCodec::Vp8,
            av1_encode: false,
            av1_decode: false,
            h264_encode: false,
            h264_decode: false,
            hw_caps: HwAccelCapabilities::default(),
        }
    }
}

impl CodecRuntimeSupport {
    pub fn av1_both(&self) -> bool {
        self.av1_encode && self.av1_decode
    }

    pub fn h264_both(&self) -> bool {
        self.h264_encode && self.h264_decode
    }

    /// Returns `true` when hardware encoding for `planned_codec` (`"h264"`, `"vp9"`, `"av1"`, `"vp8"`)
    /// is enabled and backed by a multi-session GPU encoder (non-V4L2-M2M).
    pub fn hw_multi_session_for_codec(&self, planned_codec: &str) -> bool {
        if !is_hw_accel_enabled() {
            return false;
        }
        let hw_enc = match planned_codec {
            "h264" => self.hw_caps.h264_enc.as_deref(),
            "vp9" => self.hw_caps.vp9_enc.as_deref(),
            "av1" => self.hw_caps.av1_enc.as_deref(),
            _ => self.hw_caps.vp8_enc.as_deref(),
        };
        hw_enc.is_some_and(|n| !n.contains("v4l2"))
    }
}

type CodecSupportProvider = fn() -> CodecRuntimeSupport;

static CODEC_SUPPORT_PROVIDER: RwLock<Option<CodecSupportProvider>> = RwLock::new(None);

/// Registers the process-wide codec-support probe callback (called by `conflux_media::init()`).
pub fn register_codec_support_provider(provider: CodecSupportProvider) {
    if let Ok(mut guard) = CODEC_SUPPORT_PROVIDER.write() {
        *guard = Some(provider);
    }
}

/// Queries the registered local codec-support provider, or falls back to safe CPU VP8 defaults
/// when running headless/pure-RTC without `conflux-media` initialized.
pub fn codec_runtime_support() -> CodecRuntimeSupport {
    let provider = CODEC_SUPPORT_PROVIDER.read().ok().and_then(|g| *g);
    match provider {
        Some(f) => f(),
        None => CodecRuntimeSupport::default(),
    }
}
