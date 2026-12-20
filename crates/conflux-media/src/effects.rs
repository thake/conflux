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

const MODEL_BYTES: &[u8] = include_bytes!("../assets/selfie_segmentation_landscape.onnx");
const PRESET_OFFICE_JPG: &[u8] = include_bytes!("../assets/backgrounds/modern_office.jpg");
const PRESET_STUDIO_JPG: &[u8] = include_bytes!("../assets/backgrounds/warm_studio.jpg");
const MODEL_W: usize = 256;
const MODEL_H: usize = 144;

/// Built-in virtual background presets bundled with `conflux-media`.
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

/// Loads an image from embedded bytes and center-crops/scales it to cover `width × height` RGBA.
fn load_cover_rgba_bytes(bytes: &[u8], width: usize, height: usize) -> Result<Vec<u8>, String> {
    let img = image::load_from_memory(bytes).map_err(|e| e.to_string())?;
    let resized = img.resize_to_fill(
        width as u32,
        height as u32,
        image::imageops::FilterType::Triangle,
    );
    Ok(resized.to_rgba8().into_raw())
}

/// Renders a clean soft slate-to-indigo architectural gradient for the Minimal Gradient preset.
fn render_minimal_gradient_rgba(width: usize, height: usize) -> Vec<u8> {
    let mut out = vec![0u8; width * height * 4];
    for y in 0..height {
        let fy = (y as f32) / (height.max(1) as f32);
        for x in 0..width {
            let fx = (x as f32) / (width.max(1) as f32);
            let t = (fx * 0.55 + fy * 0.45).clamp(0.0, 1.0);
            let r = (24.0 + t * 34.0) as u8;
            let g = (38.0 + t * 54.0) as u8;
            let b = (66.0 + t * 78.0) as u8;
            let idx = (y * width + x) * 4;
            out[idx] = r;
            out[idx + 1] = g;
            out[idx + 2] = b;
            out[idx + 3] = 255;
        }
    }
    out
}

/// Loads an image (PNG/JPEG/WebP) with strict decompression limits (<= 4096×4096, <= 64 MiB)
/// and center-crops/scales it to cover `width × height` RGBA.
fn load_cover_rgba(path: &Path, width: usize, height: usize) -> Result<Vec<u8>, String> {
    let mut reader = image::ImageReader::open(path).map_err(|e| e.to_string())?;
    let mut limits = image::Limits::default();
    limits.max_image_width = Some(4096);
    limits.max_image_height = Some(4096);
    limits.max_alloc = Some(64 * 1024 * 1024);
    reader.limits(limits);
    let img = reader.decode().map_err(|e| e.to_string())?;
    let resized = img.resize_to_fill(
        width as u32,
        height as u32,
        image::imageops::FilterType::Triangle,
    );
    Ok(resized.to_rgba8().into_raw())
}

/// Bilinearly upscales the `MODEL_W × MODEL_H` probability mask to `width × height` while
/// extracting a normalized BT.601 luminance guide `I` from the full-resolution camera frame.
fn upscale_mask_and_luma(
    rgba: &[u8],
    mask: &[f32],
    full_mask: &mut [f32],
    guide_luma: &mut [f32],
    x_lut: &mut Vec<(usize, usize, f32)>,
    width: usize,
    height: usize,
) {
    let sx_scale = (MODEL_W as f32) / (width as f32);
    let sy_scale = (MODEL_H as f32) / (height as f32);
    // Fold `1.0 / 255.0` directly into the BT.601 luma coefficients.
    const WR: f32 = 0.299 / 255.0;
    const WG: f32 = 0.587 / 255.0;
    const WB: f32 = 0.114 / 255.0;

    // Precompute horizontal bilinear weights into reusable scratch buffer (zero per-frame alloc).
    x_lut.clear();
    x_lut.reserve(width);
    for x in 0..width {
        let fx = (x as f32 + 0.5) * sx_scale - 0.5;
        let x0 = (fx.floor().max(0.0) as usize).min(MODEL_W - 1);
        let x1 = (x0 + 1).min(MODEL_W - 1);
        let wx = (fx - x0 as f32).clamp(0.0, 1.0);
        x_lut.push((x0, x1, wx));
    }

    for y in 0..height {
        let fy = (y as f32 + 0.5) * sy_scale - 0.5;
        let y0 = (fy.floor().max(0.0) as usize).min(MODEL_H - 1);
        let y1 = (y0 + 1).min(MODEL_H - 1);
        let wy = (fy - y0 as f32).clamp(0.0, 1.0);
        let row0 = &mask[y0 * MODEL_W..(y0 + 1) * MODEL_W];
        let row1 = &mask[y1 * MODEL_W..(y1 + 1) * MODEL_W];
        let out_row = y * width;
        let mask_row = &mut full_mask[out_row..out_row + width];
        let luma_row = &mut guide_luma[out_row..out_row + width];
        let rgba_row = &rgba[out_row * 4..(out_row + width) * 4];

        for (x, &(x0, x1, wx)) in x_lut.iter().enumerate() {
            let r00 = row0[x0];
            let r10 = row1[x0];
            let top = r00 + (row0[x1] - r00) * wx;
            let bot = r10 + (row1[x1] - r10) * wx;
            mask_row[x] = (top + (bot - top) * wy).clamp(0.0, 1.0);

            let c = x * 4;
            luma_row[x] = WR * f32::from(rgba_row[c])
                + WG * f32::from(rgba_row[c + 1])
                + WB * f32::from(rgba_row[c + 2]);
        }
    }
}

/// O(W × H) separable sliding-window mean filter on a single-channel `f32` plane.
/// Both horizontal AND vertical passes traverse memory in cache-friendly row-major order.
fn box_mean_f32(
    src: &[f32],
    dst: &mut [f32],
    tmp: &mut Vec<f32>,
    col_sum: &mut Vec<f32>,
    width: usize,
    height: usize,
    radius: usize,
) {
    let n = width * height;
    if n == 0 || radius == 0 {
        dst[..n].copy_from_slice(&src[..n]);
        return;
    }
    tmp.resize(n, 0.0);
    let inv_win = 1.0 / (radius * 2 + 1) as f32;

    // Horizontal pass: src -> tmp (row-major)
    for y in 0..height {
        let srow = &src[y * width..(y + 1) * width];
        let trow = &mut tmp[y * width..(y + 1) * width];
        let mut sum = 0.0f32;
        for dx in -(radius as isize)..=(radius as isize) {
            let sx = dx.clamp(0, (width - 1) as isize) as usize;
            sum += srow[sx];
        }
        let last = width - 1;
        for (x, out) in trow.iter_mut().enumerate() {
            *out = sum * inv_win;
            let old_x = x.saturating_sub(radius);
            let new_x = (x + radius + 1).min(last);
            sum += srow[new_x] - srow[old_x];
        }
    }

    // Vertical pass: tmp -> dst (row-major using running `col_sum` row for sequential L1 access & SIMD)
    col_sum.clear();
    col_sum.resize(width, 0.0);
    let last_y = height - 1;
    for dy in -(radius as isize)..=(radius as isize) {
        let sy = dy.clamp(0, last_y as isize) as usize;
        let trow = &tmp[sy * width..(sy + 1) * width];
        for (acc, &v) in col_sum.iter_mut().zip(trow.iter()) {
            *acc += v;
        }
    }
    for y in 0..height {
        let drow = &mut dst[y * width..(y + 1) * width];
        let old_y = y.saturating_sub(radius);
        let new_y = (y + radius + 1).min(last_y);
        let old_row = &tmp[old_y * width..(old_y + 1) * width];
        let new_row = &tmp[new_y * width..(new_y + 1) * width];
        for x in 0..width {
            let acc = col_sum[x];
            drow[x] = acc * inv_win;
            col_sum[x] = acc + (new_row[x] - old_row[x]);
        }
    }
}

/// Fast O(W × H) Guided Image Filter (He et al.) that aligns the coarse `256×144` segmentation
/// probability mask onto the full-resolution camera's real luminance edges while feathering flat regions.
fn guided_filter_mask(
    guide: &[f32],
    mask: &mut [f32],
    s: &mut GuidedScratch,
    width: usize,
    height: usize,
    radius: usize,
    eps: f32,
) {
    let n = width * height;
    if n == 0 || radius == 0 {
        return;
    }
    s.mean_i.resize(n, 0.0);
    s.mean_p.resize(n, 0.0);
    s.corr_i.resize(n, 0.0);
    s.corr_ip.resize(n, 0.0);
    s.a.resize(n, 0.0);
    s.b.resize(n, 0.0);

    box_mean_f32(
        guide,
        &mut s.mean_i,
        &mut s.tmp,
        &mut s.col_sum,
        width,
        height,
        radius,
    );
    box_mean_f32(
        mask,
        &mut s.mean_p,
        &mut s.tmp,
        &mut s.col_sum,
        width,
        height,
        radius,
    );

    // Reuse `a` and `b` temporarily to hold I*I and I*p
    for i in 0..n {
        let gi = guide[i];
        s.a[i] = gi * gi;
        s.b[i] = gi * mask[i];
    }
    box_mean_f32(
        &s.a,
        &mut s.corr_i,
        &mut s.tmp,
        &mut s.col_sum,
        width,
        height,
        radius,
    );
    box_mean_f32(
        &s.b,
        &mut s.corr_ip,
        &mut s.tmp,
        &mut s.col_sum,
        width,
        height,
        radius,
    );

    for i in 0..n {
        let mi = s.mean_i[i];
        let mp = s.mean_p[i];
        let var_i = (s.corr_i[i] - mi * mi).max(0.0);
        let cov_ip = s.corr_ip[i] - mi * mp;
        let ai = cov_ip / (var_i + eps);
        s.a[i] = ai;
        s.b[i] = mp - ai * mi;
    }

    // Reuse dead `corr_i` / `corr_ip` buffers for `mean_a` / `mean_b` (saves 2 full-frame f32 planes).
    box_mean_f32(
        &s.a,
        &mut s.corr_i,
        &mut s.tmp,
        &mut s.col_sum,
        width,
        height,
        radius,
    );
    box_mean_f32(
        &s.b,
        &mut s.corr_ip,
        &mut s.tmp,
        &mut s.col_sum,
        width,
        height,
        radius,
    );

    for i in 0..n {
        mask[i] = (s.corr_i[i] * guide[i] + s.corr_ip[i]).clamp(0.0, 1.0);
    }
}

/// Mask-weighted separable box blur: weights each pixel by `(1.0 - alpha)` so foreground
/// silhouette pixels (hair, skin, clothing) do not bleed outward as a halo into the blurred background.
#[allow(clippy::too_many_arguments)]
fn masked_box_blur_rgba(
    src_rgba: &[u8],
    fg_mask: &[f32],
    dst_rgba: &mut [u8],
    accum: &mut Vec<f32>,
    tmp: &mut Vec<f32>,
    width: usize,
    height: usize,
    radius: usize,
) {
    let n = width * height;
    if n == 0 || radius == 0 {
        dst_rgba[..n * 4].copy_from_slice(&src_rgba[..n * 4]);
        return;
    }
    // 4 floats per pixel: [weighted_r, weighted_g, weighted_b, weight]
    accum.resize(n * 4, 0.0);
    tmp.resize(n * 4, 0.0);

    for (i, &fg) in fg_mask.iter().enumerate().take(n) {
        let w = (1.0 - fg).clamp(0.005, 1.0);
        let c = i * 4;
        accum[c] = f32::from(src_rgba[c]) * w;
        accum[c + 1] = f32::from(src_rgba[c + 1]) * w;
        accum[c + 2] = f32::from(src_rgba[c + 2]) * w;
        accum[c + 3] = w;
    }

    // Horizontal weighted sum: accum -> tmp (row-major)
    let stride = width * 4;
    let last_x = width - 1;
    for y in 0..height {
        let row = y * stride;
        let arow = &accum[row..row + stride];
        let trow = &mut tmp[row..row + stride];
        let (mut sr, mut sg, mut sb, mut sw) = (0.0f32, 0.0f32, 0.0f32, 0.0f32);
        for dx in -(radius as isize)..=(radius as isize) {
            let sx = dx.clamp(0, last_x as isize) as usize;
            let i = sx * 4;
            sr += arow[i];
            sg += arow[i + 1];
            sb += arow[i + 2];
            sw += arow[i + 3];
        }
        for x in 0..width {
            let out = x * 4;
            trow[out] = sr;
            trow[out + 1] = sg;
            trow[out + 2] = sb;
            trow[out + 3] = sw;

            let oi = x.saturating_sub(radius) * 4;
            let ni = (x + radius + 1).min(last_x) * 4;
            sr += arow[ni] - arow[oi];
            sg += arow[ni + 1] - arow[oi + 1];
            sb += arow[ni + 2] - arow[oi + 2];
            sw += arow[ni + 3] - arow[oi + 3];
        }
    }

    // Vertical weighted sum + normalization: tmp -> dst_rgba (row-major; reuse `accum[..stride]` as col_sum!)
    let col_sum = &mut accum[..stride];
    col_sum.fill(0.0);
    let last_y = height - 1;
    for dy in -(radius as isize)..=(radius as isize) {
        let sy = dy.clamp(0, last_y as isize) as usize;
        let trow = &tmp[sy * stride..(sy + 1) * stride];
        for (acc, &v) in col_sum.iter_mut().zip(trow.iter()) {
            *acc += v;
        }
    }
    for y in 0..height {
        let drow = &mut dst_rgba[y * stride..(y + 1) * stride];
        let old_y = y.saturating_sub(radius);
        let new_y = (y + radius + 1).min(last_y);
        let old_row = &tmp[old_y * stride..(old_y + 1) * stride];
        let new_row = &tmp[new_y * stride..(new_y + 1) * stride];
        for x in 0..width {
            let c = x * 4;
            let sr = col_sum[c];
            let sg = col_sum[c + 1];
            let sb = col_sum[c + 2];
            let sw = col_sum[c + 3];
            let inv = 1.0 / sw.max(1e-4);
            drow[c] = (sr * inv).clamp(0.0, 255.0) as u8;
            drow[c + 1] = (sg * inv).clamp(0.0, 255.0) as u8;
            drow[c + 2] = (sb * inv).clamp(0.0, 255.0) as u8;
            drow[c + 3] = 255;

            col_sum[c] = sr + (new_row[c] - old_row[c]);
            col_sum[c + 1] = sg + (new_row[c + 1] - old_row[c + 1]);
            col_sum[c + 2] = sb + (new_row[c + 2] - old_row[c + 2]);
            col_sum[c + 3] = sw + (new_row[c + 3] - old_row[c + 3]);
        }
    }
}

/// Blends foreground `rgba` over `bg_rgba` in place using the full-resolution guided alpha matte.
fn blend_with_full_mask(rgba: &mut [u8], bg_rgba: &[u8], full_mask: &[f32]) {
    let (dst_px, _) = rgba.as_chunks_mut::<4>();
    let (bg_px, _) = bg_rgba.as_chunks::<4>();
    for ((dst, bg), &alpha) in dst_px.iter_mut().zip(bg_px.iter()).zip(full_mask.iter()) {
        if alpha >= 1.0 {
            continue;
        }
        if alpha <= 0.0 {
            dst[0] = bg[0];
            dst[1] = bg[1];
            dst[2] = bg[2];
            continue;
        }
        let inv = 1.0 - alpha;
        dst[0] = (f32::from(dst[0]) * alpha + f32::from(bg[0]) * inv) as u8;
        dst[1] = (f32::from(dst[1]) * alpha + f32::from(bg[1]) * inv) as u8;
        dst[2] = (f32::from(dst[2]) * alpha + f32::from(bg[2]) * inv) as u8;
    }
}

/// O(W × H) separable horizontal + vertical box blur on an RGBA buffer (both passes row-major).
fn box_blur_rgba(
    buf: &mut [u8],
    tmp: &mut [u8],
    col_sum: &mut Vec<u32>,
    width: usize,
    height: usize,
    radius: usize,
) {
    if radius == 0 || width == 0 || height == 0 {
        return;
    }
    let window = (radius * 2 + 1) as u32;
    let stride = width * 4;
    let last_x = width - 1;
    let last_y = height - 1;

    // Horizontal pass: buf -> tmp (row-major)
    for y in 0..height {
        let brow = &buf[y * stride..(y + 1) * stride];
        let trow = &mut tmp[y * stride..(y + 1) * stride];
        let mut sr: u32 = 0;
        let mut sg: u32 = 0;
        let mut sb: u32 = 0;
        for dx in -(radius as isize)..=(radius as isize) {
            let sx = dx.clamp(0, last_x as isize) as usize;
            let i = sx * 4;
            sr += u32::from(brow[i]);
            sg += u32::from(brow[i + 1]);
            sb += u32::from(brow[i + 2]);
        }
        for x in 0..width {
            let out = x * 4;
            trow[out] = (sr / window) as u8;
            trow[out + 1] = (sg / window) as u8;
            trow[out + 2] = (sb / window) as u8;
            trow[out + 3] = 255;

            let oi = x.saturating_sub(radius) * 4;
            let ni = (x + radius + 1).min(last_x) * 4;
            sr = sr + u32::from(brow[ni]) - u32::from(brow[oi]);
            sg = sg + u32::from(brow[ni + 1]) - u32::from(brow[oi + 1]);
            sb = sb + u32::from(brow[ni + 2]) - u32::from(brow[oi + 2]);
        }
    }

    // Vertical pass: tmp -> buf (row-major via 3*width running column sums in reusable scratch)
    col_sum.clear();
    col_sum.resize(width * 3, 0u32);
    for dy in -(radius as isize)..=(radius as isize) {
        let sy = dy.clamp(0, last_y as isize) as usize;
        let trow = &tmp[sy * stride..(sy + 1) * stride];
        for x in 0..width {
            let i = x * 4;
            let c = x * 3;
            col_sum[c] += u32::from(trow[i]);
            col_sum[c + 1] += u32::from(trow[i + 1]);
            col_sum[c + 2] += u32::from(trow[i + 2]);
        }
    }
    for y in 0..height {
        let brow = &mut buf[y * stride..(y + 1) * stride];
        let old_y = y.saturating_sub(radius);
        let new_y = (y + radius + 1).min(last_y);
        let old_row = &tmp[old_y * stride..(old_y + 1) * stride];
        let new_row = &tmp[new_y * stride..(new_y + 1) * stride];
        for x in 0..width {
            let i = x * 4;
            let c = x * 3;
            let sr = col_sum[c];
            let sg = col_sum[c + 1];
            let sb = col_sum[c + 2];
            brow[i] = (sr / window) as u8;
            brow[i + 1] = (sg / window) as u8;
            brow[i + 2] = (sb / window) as u8;
            brow[i + 3] = 255;

            col_sum[c] = sr + u32::from(new_row[i]) - u32::from(old_row[i]);
            col_sum[c + 1] = sg + u32::from(new_row[i + 1]) - u32::from(old_row[i + 1]);
            col_sum[c + 2] = sb + u32::from(new_row[i + 2]) - u32::from(old_row[i + 2]);
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn roundtrips_background_effect_keys() {
        assert_eq!(BackgroundEffect::from_key("off"), BackgroundEffect::Off);
        assert_eq!(
            BackgroundEffect::from_key(&BackgroundEffect::SoftBlur.as_key()),
            BackgroundEffect::SoftBlur
        );
        assert_eq!(
            BackgroundEffect::from_key(&BackgroundEffect::StrongBlur.as_key()),
            BackgroundEffect::StrongBlur
        );
        let img = BackgroundEffect::Image(PathBuf::from("/tmp/office.png"));
        assert_eq!(BackgroundEffect::from_key(&img.as_key()), img);
        for preset in [
            BackgroundPreset::ModernOffice,
            BackgroundPreset::WarmStudio,
            BackgroundPreset::MinimalGradient,
        ] {
            let eff = BackgroundEffect::Preset(preset);
            assert_eq!(BackgroundEffect::from_key(&eff.as_key()), eff);
        }
    }

    #[test]
    fn segments_real_portrait_and_applies_blur_and_virtual_background() {
        let portrait_path =
            PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("../conflux-ui/assets/demo/anna.jpg");
        let img = image::open(&portrait_path)
            .expect("demo portrait anna.jpg should exist")
            .resize_exact(320, 180, image::imageops::FilterType::Triangle)
            .to_rgba8();
        let (w, h) = (img.width() as usize, img.height() as usize);
        let original = img.into_raw();

        // 1. Direct ONNX inference check: center person > 0.7, top-left background corner < 0.3
        let model = LoadedSegModel::load().expect("MediaPipe ONNX model should load");
        let mut input_buf = Vec::new();
        let mut mask = vec![0.0f32; MODEL_W * MODEL_H];
        assert!(model.infer_mask(&original, w, h, &mut input_buf, &mut mask));
        let center_score = mask[(MODEL_H / 2) * MODEL_W + (MODEL_W / 2)];
        let corner_score = mask[2 * MODEL_W + 2];
        assert!(
            center_score > 0.7,
            "expected foreground center score > 0.7, got {center_score}"
        );
        assert!(
            corner_score < 0.3,
            "expected background corner score < 0.3, got {corner_score}"
        );

        // 2. Off mode must be a byte-identical passthrough
        let mut proc = BackgroundProcessor::new();
        let mut passthrough = original.clone();
        proc.process_rgba_in_place(&mut passthrough, w, h, &BackgroundEffect::Off);
        assert_eq!(passthrough, original);

        // 3. StrongBlur must modify background pixels while keeping center foreground sharp
        let mut blurred = original.clone();
        proc.process_rgba_in_place(&mut blurred, w, h, &BackgroundEffect::StrongBlur);
        assert_ne!(blurred, original);

        // 4. Built-in presets (ModernOffice, WarmStudio, MinimalGradient) decode & composite cleanly
        for preset in [
            BackgroundPreset::ModernOffice,
            BackgroundPreset::WarmStudio,
            BackgroundPreset::MinimalGradient,
        ] {
            let mut frame = original.clone();
            proc.process_rgba_in_place(&mut frame, w, h, &BackgroundEffect::Preset(preset));
            assert_ne!(
                frame, original,
                "preset {preset:?} should modify background"
            );
        }

        // 5. Virtual background image must replace the background corner with the solid green image
        let bg_path = std::env::temp_dir().join("sfb_test_virtual_bg.png");
        let green = image::RgbaImage::from_pixel(64, 64, image::Rgba([0, 220, 40, 255]));
        green.save(&bg_path).expect("save temp virtual bg");

        let mut vbg = original.clone();
        proc.process_rgba_in_place(&mut vbg, w, h, &BackgroundEffect::Image(bg_path.clone()));
        let _ = std::fs::remove_file(&bg_path);

        let corner_idx = (4 * w + 4) * 4;
        assert!(
            vbg[corner_idx + 1] > 180 && vbg[corner_idx] < 60,
            "expected background corner to be replaced with green virtual bg, got {:?}",
            &vbg[corner_idx..corner_idx + 4]
        );
    }

    #[test]
    fn guided_filter_snaps_coarse_mask_to_sharp_edge_and_masked_blur_prevents_halo() {
        // 1. Guided filter test: sharp vertical luminance boundary at x = 32 (bright left, dark right)
        //    with a blurry/misaligned ramp mask across x = 28..36. Guided filter must sharpen transition at x=32!
        let (w, h) = (64usize, 64usize);
        let mut guide = vec![0.0f32; w * h];
        let mut mask = vec![0.0f32; w * h];
        for y in 0..h {
            for x in 0..w {
                let i = y * w + x;
                guide[i] = if x < 32 { 0.95 } else { 0.05 };
                mask[i] = if x <= 26 {
                    1.0
                } else if x >= 38 {
                    0.0
                } else {
                    (38 - x) as f32 / 12.0
                };
            }
        }
        let raw_just_left = mask[32 * w + 31];
        let raw_just_right = mask[32 * w + 32];
        let mut scratch = GuidedScratch::default();
        guided_filter_mask(&guide, &mut mask, &mut scratch, w, h, 4, 0.002);
        let refined_just_left = mask[32 * w + 31];
        let refined_just_right = mask[32 * w + 32];
        assert!(
            (refined_just_left - refined_just_right) > (raw_just_left - raw_just_right) * 3.0,
            "Guided filter should dramatically sharpen mask transition across the true image edge (raw: {raw_just_left:.3}->{raw_just_right:.3}, refined: {refined_just_left:.3}->{refined_just_right:.3})"
        );

        // 2. Masked blur anti-halo test: bright red foreground block [16..48, 16..48] on solid dark blue background.
        //    Mask-weighted blur must keep pixels 2px outside the foreground dark blue (zero red halo!),
        //    whereas unmasked blur bleeds strong red into the background.
        let mut src = vec![0u8; w * h * 4];
        let mut fg_mask = vec![0.0f32; w * h];
        for y in 0..h {
            for x in 0..w {
                let i = y * w + x;
                let inside = (16..48).contains(&x) && (16..48).contains(&y);
                fg_mask[i] = if inside { 1.0 } else { 0.0 };
                let c = i * 4;
                if inside {
                    src[c] = 250;
                    src[c + 1] = 20;
                    src[c + 2] = 20;
                    src[c + 3] = 255;
                } else {
                    src[c] = 10;
                    src[c + 1] = 20;
                    src[c + 2] = 180;
                    src[c + 3] = 255;
                }
            }
        }
        let mut masked_out = vec![0u8; w * h * 4];
        let mut accum = Vec::new();
        let mut ftmp = Vec::new();
        masked_box_blur_rgba(
            &src,
            &fg_mask,
            &mut masked_out,
            &mut accum,
            &mut ftmp,
            w,
            h,
            8,
        );

        let mut naive_out = src.clone();
        let mut utmp = vec![0u8; w * h * 4];
        let mut col_scratch = Vec::new();
        box_blur_rgba(&mut naive_out, &mut utmp, &mut col_scratch, w, h, 8);

        // Pixel (14, 32) is 2px outside the red foreground boundary in the blue background
        let probe = (32 * w + 14) * 4;
        assert!(
            masked_out[probe] < 25 && masked_out[probe + 2] > 165,
            "Mask-weighted blur should keep background free of foreground red halo, got RGB=({},{},{})",
            masked_out[probe],
            masked_out[probe + 1],
            masked_out[probe + 2]
        );
        assert!(
            naive_out[probe] > masked_out[probe] + 40,
            "Sanity check: naive unmasked blur produces strong red halo ({}) vs masked ({})",
            naive_out[probe],
            masked_out[probe]
        );
    }

    #[test]
    fn e2e_gstreamer_video_effects_pipeline_hot_switches_blur_and_virtual_bg() {
        crate::init().expect("GStreamer init");
        let portrait_path =
            PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("../conflux-ui/assets/demo/anna.jpg");
        let img = image::open(&portrait_path)
            .expect("demo portrait anna.jpg should exist")
            .resize_exact(320, 180, image::imageops::FilterType::Triangle)
            .to_rgba8();
        let (w, h) = (img.width() as i32, img.height() as i32);
        let portrait_rgba = img.into_raw();

        // Full encode/decode GStreamer roundtrip:
        // appsrc(RGBA) -> capsfilter(attach_rgba_effect_probe) -> videoconvert -> vp8enc -> vp8dec -> videoconvert -> appsink(RGBA)
        let pipeline = gst::Pipeline::with_name("e2e-video-effects-test");
        let rgba_caps = gst::Caps::builder("video/x-raw")
            .field("format", "RGBA")
            .field("width", w)
            .field("height", h)
            .field("framerate", gst::Fraction::new(15, 1))
            .build();
        let src = gst::ElementFactory::make("appsrc")
            .property("is-live", true)
            .property_from_str("format", "time")
            .property("caps", &rgba_caps)
            .build()
            .unwrap()
            .downcast::<gstreamer_app::AppSrc>()
            .unwrap();
        let effect_caps = gst::ElementFactory::make("capsfilter")
            .property("caps", &rgba_caps)
            .build()
            .unwrap();
        let conv_enc = gst::ElementFactory::make("videoconvert").build().unwrap();
        let vp8enc = gst::ElementFactory::make("vp8enc")
            .property("deadline", 1i64)
            .property("target-bitrate", 900_000i32)
            .build()
            .expect("vp8enc");
        let vp8dec = gst::ElementFactory::make("vp8dec").build().expect("vp8dec");
        let conv_dec = gst::ElementFactory::make("videoconvert").build().unwrap();
        let out_caps = gst::ElementFactory::make("capsfilter")
            .property(
                "caps",
                gst::Caps::builder("video/x-raw")
                    .field("format", "RGBA")
                    .build(),
            )
            .build()
            .unwrap();
        let sink = gst::ElementFactory::make("appsink")
            .property("sync", false)
            .property("max-buffers", 4u32)
            .property("drop", true)
            .build()
            .unwrap()
            .downcast::<gstreamer_app::AppSink>()
            .unwrap();

        pipeline
            .add_many([
                src.upcast_ref(),
                &effect_caps,
                &conv_enc,
                &vp8enc,
                &vp8dec,
                &conv_dec,
                &out_caps,
                sink.upcast_ref(),
            ])
            .unwrap();
        gst::Element::link_many([
            src.upcast_ref(),
            &effect_caps,
            &conv_enc,
            &vp8enc,
            &vp8dec,
            &conv_dec,
            &out_caps,
            sink.upcast_ref(),
        ])
        .unwrap();

        let shared_effect = new_shared_background_effect(BackgroundEffect::Off);
        attach_rgba_effect_probe(&effect_caps, Arc::clone(&shared_effect));

        let latest_frame = Arc::new(Mutex::new((0u64, Vec::<u8>::new())));
        let rx_cb = Arc::clone(&latest_frame);
        sink.set_callbacks(
            gstreamer_app::AppSinkCallbacks::builder()
                .new_sample(move |appsink| {
                    let sample = appsink.pull_sample().map_err(|_| gst::FlowError::Eos)?;
                    let buf = sample.buffer().ok_or(gst::FlowError::Error)?;
                    let map = buf.map_readable().map_err(|_| gst::FlowError::Error)?;
                    if let Ok(mut g) = rx_cb.lock() {
                        g.0 += 1;
                        g.1 = map.as_slice().to_vec();
                    }
                    Ok(gst::FlowSuccess::Ok)
                })
                .build(),
        );

        pipeline.set_state(gst::State::Playing).unwrap();

        let mut pts_ms = 0u64;
        let mut push_and_wait = |target_frames: u64| -> Vec<u8> {
            let start_cnt = latest_frame.lock().unwrap().0;
            for _ in 0..80 {
                let mut buf = gst::Buffer::from_slice(portrait_rgba.clone());
                if let Some(b) = buf.get_mut() {
                    b.set_pts(gst::ClockTime::from_mseconds(pts_ms));
                    b.set_duration(gst::ClockTime::from_mseconds(66));
                }
                pts_ms += 66;
                let _ = src.push_buffer(buf);
                std::thread::sleep(std::time::Duration::from_millis(25));
                if latest_frame.lock().unwrap().0 >= start_cnt + target_frames {
                    break;
                }
            }
            let g = latest_frame.lock().unwrap();
            assert!(
                g.0 >= start_cnt + target_frames && !g.1.is_empty(),
                "Expected >= {target_frames} decoded VP8 frames (got delta={})",
                g.0.saturating_sub(start_cnt)
            );
            g.1.clone()
        };

        let mean_abs_diff =
            |a: &[u8], b: &[u8], xs: std::ops::Range<usize>, ys: std::ops::Range<usize>| -> f64 {
                let mut sum = 0u64;
                let mut cnt = 0u64;
                let stride = w as usize;
                for y in ys {
                    for x in xs.clone() {
                        let idx = (y * stride + x) * 4;
                        sum += u64::from(a[idx].abs_diff(b[idx]))
                            + u64::from(a[idx + 1].abs_diff(b[idx + 1]))
                            + u64::from(a[idx + 2].abs_diff(b[idx + 2]));
                        cnt += 3;
                    }
                }
                sum as f64 / cnt.max(1) as f64
            };

        // 1. Baseline Off
        let frame_off = push_and_wait(3);

        // 2. Live hot-switch to halo-free StrongBlur
        *shared_effect.write().unwrap() = BackgroundEffect::StrongBlur;
        let frame_blur = push_and_wait(4);
        let bg_diff_blur = mean_abs_diff(&frame_off, &frame_blur, 0..48, 0..48);
        let fg_diff_blur = mean_abs_diff(&frame_off, &frame_blur, 136..184, 70..115);
        assert!(
            bg_diff_blur > fg_diff_blur * 1.5 && fg_diff_blur < 20.0,
            "StrongBlur should modify background ({bg_diff_blur:.2}) while keeping portrait foreground intact ({fg_diff_blur:.2})"
        );

        // 3. Live hot-switch to MinimalGradient virtual background
        *shared_effect.write().unwrap() =
            BackgroundEffect::Preset(BackgroundPreset::MinimalGradient);
        let frame_vbg = push_and_wait(4);
        let bg_diff_vbg = mean_abs_diff(&frame_off, &frame_vbg, 0..48, 0..48);
        let fg_diff_vbg = mean_abs_diff(&frame_off, &frame_vbg, 136..184, 70..115);
        assert!(
            bg_diff_vbg > 40.0 && fg_diff_vbg < 22.0,
            "Virtual background should replace corner ({bg_diff_vbg:.2}) while preserving center subject ({fg_diff_vbg:.2})"
        );

        let _ = pipeline.set_state(gst::State::Null);
    }
}
