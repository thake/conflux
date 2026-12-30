//! Public types and process-wide configuration for webcam background effects.

use std::path::PathBuf;
use std::sync::atomic::{AtomicU8, Ordering};
use std::sync::{Arc, RwLock};

use super::segmenter::SegmentationQuality;

static GLOBAL_SEG_QUALITY: AtomicU8 = AtomicU8::new(1); // 0=Fast, 1=Balanced, 2=UltraRvm

/// Updates the process-wide default [`SegmentationQuality`] used by all live camera pipelines.
pub fn set_global_segmentation_quality(quality: SegmentationQuality) {
    let code = match quality {
        SegmentationQuality::Fast => 0,
        SegmentationQuality::Balanced => 1,
        SegmentationQuality::UltraRvm => 2,
    };
    GLOBAL_SEG_QUALITY.store(code, Ordering::Relaxed);
}

/// Returns the active process-wide [`SegmentationQuality`].
pub fn global_segmentation_quality() -> SegmentationQuality {
    match GLOBAL_SEG_QUALITY.load(Ordering::Relaxed) {
        0 => SegmentationQuality::Fast,
        2 => SegmentationQuality::UltraRvm,
        _ => SegmentationQuality::Balanced,
    }
}

/// Built-in static and animated virtual background presets bundled with `conflux-media`.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum BackgroundPreset {
    ModernOffice,
    WarmStudio,
    MinimalGradient,
    AnimatedAurora,
    AnimatedStudio,
}

/// Selected webcam background effect.
#[derive(Debug, Clone, PartialEq, Eq, Default)]
pub enum BackgroundEffect {
    #[default]
    Off,
    SoftBlur,
    StrongBlur,
    Preset(BackgroundPreset),
    Image(PathBuf),
    Video(PathBuf),
}

impl BackgroundEffect {
    pub fn as_key(&self) -> String {
        match self {
            BackgroundEffect::Off => "off".into(),
            BackgroundEffect::SoftBlur => "blur_soft".into(),
            BackgroundEffect::StrongBlur => "blur_strong".into(),
            BackgroundEffect::Preset(BackgroundPreset::ModernOffice) => "preset:office".into(),
            BackgroundEffect::Preset(BackgroundPreset::WarmStudio) => "preset:studio".into(),
            BackgroundEffect::Preset(BackgroundPreset::MinimalGradient) => "preset:gradient".into(),
            BackgroundEffect::Preset(BackgroundPreset::AnimatedAurora) => "preset:aurora".into(),
            BackgroundEffect::Preset(BackgroundPreset::AnimatedStudio) => {
                "preset:studio_motion".into()
            }
            BackgroundEffect::Image(p) => format!("image:{}", p.display()),
            BackgroundEffect::Video(p) => format!("video:{}", p.display()),
        }
    }

    pub fn from_key(key: &str) -> Self {
        if let Some(rest) = key.strip_prefix("image:") {
            let trimmed = rest.trim();
            if !trimmed.is_empty() {
                return BackgroundEffect::Image(PathBuf::from(trimmed));
            }
        }
        if let Some(rest) = key.strip_prefix("video:") {
            let trimmed = rest.trim();
            if !trimmed.is_empty() {
                return BackgroundEffect::Video(PathBuf::from(trimmed));
            }
        }
        match key {
            "blur_soft" => BackgroundEffect::SoftBlur,
            "blur_strong" => BackgroundEffect::StrongBlur,
            "preset:office" => BackgroundEffect::Preset(BackgroundPreset::ModernOffice),
            "preset:studio" => BackgroundEffect::Preset(BackgroundPreset::WarmStudio),
            "preset:gradient" => BackgroundEffect::Preset(BackgroundPreset::MinimalGradient),
            "preset:aurora" => BackgroundEffect::Preset(BackgroundPreset::AnimatedAurora),
            "preset:studio_motion" => BackgroundEffect::Preset(BackgroundPreset::AnimatedStudio),
            _ => BackgroundEffect::Off,
        }
    }
}

/// Thread-safe handle shared between the GTK4 UI and live GStreamer camera pipelines
/// so background effects can be toggled instantaneously mid-call without restarting the camera.
pub type SharedBackgroundEffect = Arc<RwLock<BackgroundEffect>>;

pub fn new_shared_background_effect(initial: BackgroundEffect) -> SharedBackgroundEffect {
    Arc::new(RwLock::new(initial))
}
