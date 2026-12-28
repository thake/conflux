//! Real-time AI background blur and virtual background replacement powered by
//! MediaPipe Selfie Segmentation (Landscape, 256×144, Apache-2.0) running in
//! pure-Rust `tract-onnx`.

use gstreamer as gst;
use gstreamer::prelude::*;
use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex, OnceLock, RwLock};
use tracing::{info, warn};
use tract_onnx::prelude::*;
use tract_onnx::tract_hir::infer::Factoid;

const MODEL_BYTES: &[u8] = include_bytes!("../../assets/selfie_segmentation_landscape.onnx");
const PRESET_OFFICE_JPG: &[u8] = include_bytes!("../../assets/backgrounds/modern_office.jpg");
const PRESET_STUDIO_JPG: &[u8] = include_bytes!("../../assets/backgrounds/warm_studio.jpg");
const MODEL_W: usize = 256;
const MODEL_H: usize = 144;

/// Built-in virtual background presets bundled with `conflux-media`.
mod filters;
#[cfg(test)]
mod tests;
use filters::*;
pub use filters::{
    MAX_BACKGROUND_IMAGE_BYTES, load_background_thumbnail_rgba, validate_background_image,
};

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum BackgroundPreset {
    ModernOffice,
    WarmStudio,
    MinimalGradient,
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
            BackgroundEffect::Image(p) => format!("image:{}", p.display()),
        }
    }

    pub fn from_key(key: &str) -> Self {
        if let Some(rest) = key.strip_prefix("image:") {
            let trimmed = rest.trim();
            if !trimmed.is_empty() {
                return BackgroundEffect::Image(PathBuf::from(trimmed));
            }
        }
        match key {
            "blur_soft" => BackgroundEffect::SoftBlur,
            "blur_strong" => BackgroundEffect::StrongBlur,
            "preset:office" => BackgroundEffect::Preset(BackgroundPreset::ModernOffice),
            "preset:studio" => BackgroundEffect::Preset(BackgroundPreset::WarmStudio),
            "preset:gradient" => BackgroundEffect::Preset(BackgroundPreset::MinimalGradient),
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

/// Attaches an in-place `RGBA` pad probe onto `capsfilter`'s `"src"` pad that applies
/// the live [`SharedBackgroundEffect`] to every frame. When `BackgroundEffect::Off`,
/// the probe returns immediately with zero allocations or copies.
pub fn attach_rgba_effect_probe(capsfilter: &gst::Element, effect: SharedBackgroundEffect) {
    let Some(pad) = capsfilter.static_pad("src") else {
        return;
    };
    let processor = Arc::new(Mutex::new(BackgroundProcessor::new()));
    pad.add_probe(gst::PadProbeType::BUFFER, move |pad, info| {
        let current = match effect.read() {
            Ok(g) => {
                if matches!(&*g, BackgroundEffect::Off) {
                    if let Ok(mut proc) = processor.try_lock()
                        && proc.has_allocated_buffers()
                    {
                        proc.release_buffers();
                    }
                    return gst::PadProbeReturn::Ok;
                }
                g.clone()
            }
            Err(_) => return gst::PadProbeReturn::Ok,
        };
        let Some(caps) = pad.current_caps() else {
            return gst::PadProbeReturn::Ok;
        };
        let Some(s) = caps.structure(0) else {
            return gst::PadProbeReturn::Ok;
        };
        let (Ok(w), Ok(h)) = (s.get::<i32>("width"), s.get::<i32>("height")) else {
            return gst::PadProbeReturn::Ok;
        };
        if w <= 0 || h <= 0 {
            return gst::PadProbeReturn::Ok;
        }
        if let Some(gst::PadProbeData::Buffer(buf)) = &mut info.data {
            let writable = buf.make_mut();
            if let Ok(mut map) = writable.map_writable()
                && let Ok(mut proc) = processor.lock()
            {
                proc.process_rgba_in_place(map.as_mut_slice(), w as usize, h as usize, &current);
            }
        }
        gst::PadProbeReturn::Ok
    });
}

type RunnableSegModel = Arc<TypedRunnableModel>;

static SHARED_SEG_MODEL: OnceLock<Option<Arc<LoadedSegModel>>> = OnceLock::new();

struct LoadedSegModel {
    plan: RunnableSegModel,
    is_nchw: bool,
}

impl LoadedSegModel {
    fn shared() -> Option<Arc<Self>> {
        SHARED_SEG_MODEL
            .get_or_init(|| match Self::load() {
                Ok(m) => Some(Arc::new(m)),
                Err(e) => {
                    warn!(error = %e, "Failed to load selfie segmentation model; effects disabled");
                    None
                }
            })
            .clone()
    }
    fn load() -> Result<Self, String> {
        let mut reader = std::io::Cursor::new(MODEL_BYTES);
        let raw = tract_onnx::onnx()
            .model_for_read(&mut reader)
            .map_err(|e| format!("onnx read failed: {e}"))?;

        // Detect whether the ONNX export expects NCHW [1, 3, 144, 256] or NHWC [1, 144, 256, 3].
        let is_nchw = raw
            .input_fact(0)
            .ok()
            .and_then(|f| {
                f.shape
                    .dims()
                    .nth(1)
                    .and_then(|d| d.concretize())
                    .and_then(|t| t.to_i64().ok())
            })
            .is_some_and(|d1| d1 == 3);

        let input_shape: &[usize] = if is_nchw {
            &[1, 3, MODEL_H, MODEL_W]
        } else {
            &[1, MODEL_H, MODEL_W, 3]
        };

        let plan = raw
            .with_input_fact(0, InferenceFact::dt_shape(f32::datum_type(), input_shape))
            .map_err(|e| format!("input fact failed: {e}"))?
            .into_optimized()
            .map_err(|e| format!("onnx optimize failed: {e}"))?
            .into_runnable()
            .map_err(|e| format!("onnx runnable failed: {e}"))?;

        info!(is_nchw, "Loaded MediaPipe Selfie Segmentation ONNX model");
        Ok(Self { plan, is_nchw })
    }

    /// Runs segmentation on an RGBA frame (`width × height`) and writes the `MODEL_W × MODEL_H`
    /// foreground probability mask (`0.0..=1.0`) into `mask_out`.
    fn infer_mask(
        &self,
        rgba: &[u8],
        width: usize,
        height: usize,
        input: &mut Vec<f32>,
        mask_out: &mut [f32],
    ) -> bool {
        if width == 0 || height == 0 || rgba.len() < width * height * 4 {
            return false;
        }
        let plane = MODEL_H * MODEL_W;
        input.resize(3 * plane, 0.0f32);

        // Area-averaged downsampling from RGBA -> normalized RGB [0.0..1.0].
        // Precompute the horizontal source ranges once per frame (saves MODEL_H redundant passes).
        let scale_x = width as f32 / MODEL_W as f32;
        let scale_y = height as f32 / MODEL_H as f32;
        let mut x_ranges = [(0usize, 1usize); MODEL_W];
        for (mx, slot) in x_ranges.iter_mut().enumerate() {
            let x_start = ((mx as f32) * scale_x).floor() as usize;
            let x_end = ((((mx + 1) as f32) * scale_x)
                .ceil()
                .min(width as f32)
                .max((x_start + 1) as f32) as usize)
                .min(width);
            *slot = (x_start, x_end);
        }

        let is_nchw = self.is_nchw;
        for my in 0..MODEL_H {
            let y_start = ((my as f32) * scale_y).floor() as usize;
            let y_end = ((((my + 1) as f32) * scale_y)
                .ceil()
                .min(height as f32)
                .max((y_start + 1) as f32) as usize)
                .min(height);
            let y_cnt = (y_end.saturating_sub(y_start)).max(1);
            let out_row = my * MODEL_W;
            for (mx, &(x_start, x_end)) in x_ranges.iter().enumerate() {
                let mut sr = 0u32;
                let mut sg = 0u32;
                let mut sb = 0u32;
                for sy in y_start..y_end {
                    let row_off = sy * width * 4;
                    for sx in x_start..x_end {
                        let px = row_off + sx * 4;
                        sr += u32::from(rgba[px]);
                        sg += u32::from(rgba[px + 1]);
                        sb += u32::from(rgba[px + 2]);
                    }
                }
                let cnt = (y_cnt * (x_end.saturating_sub(x_start)).max(1)) as f32;
                let inv = 1.0 / (255.0 * cnt);
                let r = sr as f32 * inv;
                let g = sg as f32 * inv;
                let b = sb as f32 * inv;
                if is_nchw {
                    let idx = out_row + mx;
                    input[idx] = r;
                    input[plane + idx] = g;
                    input[2 * plane + idx] = b;
                } else {
                    let idx = (out_row + mx) * 3;
                    input[idx] = r;
                    input[idx + 1] = g;
                    input[idx + 2] = b;
                }
            }
        }

        let shape: &[usize] = if self.is_nchw {
            &[1, 3, MODEL_H, MODEL_W]
        } else {
            &[1, MODEL_H, MODEL_W, 3]
        };
        let Ok(tensor) = Tensor::from_shape(shape, &input[..3 * plane]) else {
            return false;
        };

        let Ok(outputs) = self.plan.run(tvec!(tensor.into())) else {
            return false;
        };
        let Some(out_tensor) = outputs.first() else {
            return false;
        };
        let Ok(view) = out_tensor.to_plain_array_view::<f32>() else {
            return false;
        };
        let Some(slice) = view.as_slice() else {
            return false;
        };

        if slice.len() == plane {
            for (dst, &v) in mask_out.iter_mut().zip(slice.iter()) {
                *dst = v.clamp(0.0, 1.0);
            }
            true
        } else if slice.len() == plane * 2 {
            // 2-channel softmax/logit output [bg, fg]
            for (i, dst) in mask_out.iter_mut().enumerate().take(plane) {
                let bg = slice[i * 2];
                let fg = slice[i * 2 + 1];
                let prob = if (0.0..=1.0).contains(&fg) && (bg + fg - 1.0).abs() < 0.05 {
                    fg
                } else {
                    let max_v = bg.max(fg);
                    let ef = (fg - max_v).exp();
                    let eb = (bg - max_v).exp();
                    ef / (ef + eb)
                };
                *dst = prob.clamp(0.0, 1.0);
            }
            true
        } else {
            false
        }
    }
}

#[derive(PartialEq, Eq)]
enum BgCacheKey {
    Preset(BackgroundPreset),
    File(PathBuf),
}

struct CachedBackground {
    key: BgCacheKey,
    width: usize,
    height: usize,
    rgba: Vec<u8>,
}

/// Stateful per-pipeline processor that applies AI background blur or virtual image
/// replacement in-place on `RGBA` frames. Lazily binds the shared process-wide ONNX model on
/// first active frame and releases all scratch framebuffers when switched to `Off`.
pub struct BackgroundProcessor {
    model: Option<Arc<LoadedSegModel>>,
    load_failed: bool,
    input_buf: Vec<f32>,
    prev_mask: Vec<f32>,
    curr_mask: Vec<f32>,
    full_mask: Vec<f32>,
    guide_luma: Vec<f32>,
    guided_scratch: GuidedScratch,
    work_buf: Vec<u8>,
    tmp_buf: Vec<u8>,
    blur_accum: Vec<f32>,
    blur_tmp: Vec<f32>,
    x_lut: Vec<(usize, usize, f32)>,
    box_col_sum: Vec<u32>,
    cached_bg: Option<CachedBackground>,
    failed_bg_file: Option<(PathBuf, usize, usize)>,
}

#[derive(Default)]
struct GuidedScratch {
    mean_i: Vec<f32>,
    mean_p: Vec<f32>,
    corr_i: Vec<f32>,
    corr_ip: Vec<f32>,
    a: Vec<f32>,
    b: Vec<f32>,
    tmp: Vec<f32>,
    col_sum: Vec<f32>,
}

impl Default for BackgroundProcessor {
    fn default() -> Self {
        Self::new()
    }
}

impl BackgroundProcessor {
    pub fn new() -> Self {
        Self {
            model: None,
            load_failed: false,
            input_buf: Vec::new(),
            prev_mask: Vec::new(),
            curr_mask: Vec::new(),
            full_mask: Vec::new(),
            guide_luma: Vec::new(),
            guided_scratch: GuidedScratch::default(),
            work_buf: Vec::new(),
            tmp_buf: Vec::new(),
            blur_accum: Vec::new(),
            blur_tmp: Vec::new(),
            x_lut: Vec::new(),
            box_col_sum: Vec::new(),
            cached_bg: None,
            failed_bg_file: None,
        }
    }

    /// Returns `true` if any per-frame scratch buffers or cached backgrounds are currently allocated.
    pub fn has_allocated_buffers(&self) -> bool {
        self.retained_buffer_bytes() > 0
    }

    #[cfg(test)]
    pub(crate) fn shares_model_with(&self, other: &Self) -> bool {
        match (&self.model, &other.model) {
            (Some(a), Some(b)) => Arc::ptr_eq(a, b),
            _ => false,
        }
    }

    #[cfg(test)]
    pub(crate) fn load_cover_rgba_for_test(
        path: &Path,
        width: usize,
        height: usize,
    ) -> Result<Vec<u8>, String> {
        load_cover_rgba(path, width, height)
    }

    /// Approximate heap bytes currently retained by scratch buffers and cached virtual background.
    pub fn retained_buffer_bytes(&self) -> usize {
        self.input_buf.capacity() * std::mem::size_of::<f32>()
            + self.prev_mask.capacity() * std::mem::size_of::<f32>()
            + self.curr_mask.capacity() * std::mem::size_of::<f32>()
            + self.full_mask.capacity() * std::mem::size_of::<f32>()
            + self.guide_luma.capacity() * std::mem::size_of::<f32>()
            + (self.guided_scratch.mean_i.capacity()
                + self.guided_scratch.mean_p.capacity()
                + self.guided_scratch.corr_i.capacity()
                + self.guided_scratch.corr_ip.capacity()
                + self.guided_scratch.a.capacity()
                + self.guided_scratch.b.capacity()
                + self.guided_scratch.tmp.capacity()
                + self.guided_scratch.col_sum.capacity())
                * std::mem::size_of::<f32>()
            + self.work_buf.capacity()
            + self.tmp_buf.capacity()
            + (self.blur_accum.capacity() + self.blur_tmp.capacity()) * std::mem::size_of::<f32>()
            + self.x_lut.capacity() * std::mem::size_of::<(usize, usize, f32)>()
            + self.box_col_sum.capacity() * std::mem::size_of::<u32>()
            + self.cached_bg.as_ref().map_or(0, |b| b.rgba.capacity())
    }

    /// Releases all frame-sized scratch buffers and cached background images (~160+ MB at 1080p)
    /// while keeping the process-wide shared ONNX model reference lightweight.
    pub fn release_buffers(&mut self) {
        self.input_buf = Vec::new();
        self.prev_mask = Vec::new();
        self.curr_mask = Vec::new();
        self.full_mask = Vec::new();
        self.guide_luma = Vec::new();
        self.guided_scratch = GuidedScratch::default();
        self.work_buf = Vec::new();
        self.tmp_buf = Vec::new();
        self.blur_accum = Vec::new();
        self.blur_tmp = Vec::new();
        self.x_lut = Vec::new();
        self.box_col_sum = Vec::new();
        self.cached_bg = None;
        self.failed_bg_file = None;
    }

    fn ensure_model(&mut self) -> Option<Arc<LoadedSegModel>> {
        if self.model.is_none() && !self.load_failed {
            match LoadedSegModel::shared() {
                Some(m) => self.model = Some(m),
                None => self.load_failed = true,
            }
        }
        self.model.clone()
    }

    /// Processes a mutable `RGBA` frame (`width × height × 4`) in place according to `effect`.
    /// Releases scratch buffers and returns immediately when `effect == BackgroundEffect::Off`.
    pub fn process_rgba_in_place(
        &mut self,
        rgba: &mut [u8],
        width: usize,
        height: usize,
        effect: &BackgroundEffect,
    ) {
        if matches!(effect, BackgroundEffect::Off) || width == 0 || height == 0 {
            if self.has_allocated_buffers() {
                self.release_buffers();
            }
            return;
        }
        if rgba.len() < width * height * 4 {
            return;
        }

        // 1. Run segmentation inference with area-averaged downsampling
        let mut curr = std::mem::take(&mut self.curr_mask);
        curr.resize(MODEL_W * MODEL_H, 0.0);
        let model = self.ensure_model();
        let ok = model
            .as_ref()
            .is_some_and(|m| m.infer_mask(rgba, width, height, &mut self.input_buf, &mut curr));
        if !ok {
            self.curr_mask = curr;
            return;
        }

        // 2. Motion-adaptive temporal smoothing: rock-steady on static edges, fast response on motion
        if self.prev_mask.len() == curr.len() {
            for (c, p) in curr.iter_mut().zip(self.prev_mask.iter_mut()) {
                let delta = (*c - *p).abs();
                let w_curr = if delta > 0.35 {
                    0.92
                } else if delta > 0.15 {
                    0.75
                } else {
                    0.55
                };
                let smoothed = *c * w_curr + *p * (1.0 - w_curr);
                *c = smoothed;
                *p = smoothed;
            }
        } else {
            self.prev_mask = curr.clone();
        }

        // 3. Upscale mask & snap silhouette onto full-resolution camera RGB edges via Guided Filter
        let is_blur = matches!(
            effect,
            BackgroundEffect::SoftBlur | BackgroundEffect::StrongBlur
        );
        let px_count = width * height;
        self.full_mask.resize(px_count, 0.0);
        self.guide_luma.resize(px_count, 0.0);
        upscale_mask_and_luma(
            rgba,
            &curr,
            &mut self.full_mask,
            &mut self.guide_luma,
            &mut self.x_lut,
            width,
            height,
        );

        // Scale guided filter radius proportionally to resolution (e.g. ~4-6px at 640x480)
        let base_r = if is_blur { 6usize } else { 4usize };
        let radius = ((base_r * width) / 640).clamp(2, 10);
        let eps = if is_blur { 0.008 } else { 0.003 };
        guided_filter_mask(
            &self.guide_luma,
            &mut self.full_mask,
            &mut self.guided_scratch,
            width,
            height,
            radius,
            eps,
        );

        // Shape the refined alpha matte: gentle feathering for blur, tighter anti-fringe for virtual BG
        let (lo, hi) = if is_blur { (0.14, 0.86) } else { (0.22, 0.84) };
        let inv_span = 1.0 / (hi - lo);
        for m in &mut self.full_mask {
            let t = ((*m - lo) * inv_span).clamp(0.0, 1.0);
            *m = t * t * (3.0 - 2.0 * t);
        }

        // 4. Prepare background buffer (halo-free mask-weighted blur or cover-scaled virtual image)
        let frame_bytes = px_count * 4;
        let full_mask = std::mem::take(&mut self.full_mask);
        match effect {
            BackgroundEffect::Off => {
                self.full_mask = full_mask;
                self.curr_mask = curr;
                return;
            }
            BackgroundEffect::SoftBlur | BackgroundEffect::StrongBlur => {
                let blur_r = if matches!(effect, BackgroundEffect::StrongBlur) {
                    ((18 * width) / 640).clamp(8, 30)
                } else {
                    ((9 * width) / 640).clamp(4, 16)
                };
                self.work_buf.resize(frame_bytes, 0);
                self.tmp_buf.resize(frame_bytes, 0);
                // Two-pass mask-weighted separable blur prevents foreground colors from bleeding
                // outward into the blurred background (eliminating the glowing silhouette halo).
                masked_box_blur_rgba(
                    rgba,
                    &full_mask,
                    &mut self.work_buf,
                    &mut self.blur_accum,
                    &mut self.blur_tmp,
                    width,
                    height,
                    blur_r,
                );
                // Second light smoothing pass on the already foreground-free background buffer
                box_blur_rgba(
                    &mut self.work_buf,
                    &mut self.tmp_buf,
                    &mut self.box_col_sum,
                    width,
                    height,
                    (blur_r / 2).max(2),
                );
                blend_with_full_mask(rgba, &self.work_buf, &full_mask);
            }
            BackgroundEffect::Preset(preset) => {
                if let Some(bg_rgba) = self.ensure_preset_bg(*preset, width, height) {
                    blend_with_full_mask(rgba, bg_rgba, &full_mask);
                }
            }
            BackgroundEffect::Image(path) => {
                if let Some(bg_rgba) = self.ensure_bg_image(path, width, height) {
                    blend_with_full_mask(rgba, bg_rgba, &full_mask);
                }
            }
        }
        self.full_mask = full_mask;

        self.curr_mask = curr;
    }

    fn ensure_preset_bg(
        &mut self,
        preset: BackgroundPreset,
        width: usize,
        height: usize,
    ) -> Option<&[u8]> {
        let key = BgCacheKey::Preset(preset);
        let needs_reload = self
            .cached_bg
            .as_ref()
            .is_none_or(|c| c.key != key || c.width != width || c.height != height);
        if needs_reload {
            let rgba = match preset {
                BackgroundPreset::ModernOffice => {
                    load_cover_rgba_bytes(PRESET_OFFICE_JPG, width, height).ok()
                }
                BackgroundPreset::WarmStudio => {
                    load_cover_rgba_bytes(PRESET_STUDIO_JPG, width, height).ok()
                }
                BackgroundPreset::MinimalGradient => {
                    Some(render_minimal_gradient_rgba(width, height))
                }
            };
            self.cached_bg = rgba.map(|rgba| CachedBackground {
                key,
                width,
                height,
                rgba,
            });
        }
        self.cached_bg.as_ref().map(|c| c.rgba.as_slice())
    }

    fn ensure_bg_image(&mut self, path: &Path, width: usize, height: usize) -> Option<&[u8]> {
        if self
            .failed_bg_file
            .as_ref()
            .is_some_and(|(fp, fw, fh)| fp.as_path() == path && *fw == width && *fh == height)
        {
            return None;
        }
        let needs_reload = self.cached_bg.as_ref().is_none_or(|c| {
            !matches!(&c.key, BgCacheKey::File(p) if p.as_path() == path)
                || c.width != width
                || c.height != height
        });
        if needs_reload {
            let key = BgCacheKey::File(path.to_path_buf());
            match load_cover_rgba(path, width, height) {
                Ok(rgba) => {
                    self.failed_bg_file = None;
                    self.cached_bg = Some(CachedBackground {
                        key,
                        width,
                        height,
                        rgba,
                    });
                }
                Err(e) => {
                    warn!(path = %path.display(), error = %e, "Failed to load virtual background image");
                    self.failed_bg_file = Some((path.to_path_buf(), width, height));
                    self.cached_bg = None;
                }
            }
        }
        self.cached_bg.as_ref().map(|c| c.rgba.as_slice())
    }
}
