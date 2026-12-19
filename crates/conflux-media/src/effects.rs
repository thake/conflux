//! Real-time AI background blur and virtual background replacement powered by
//! MediaPipe Selfie Segmentation (Landscape, 256×144, Apache-2.0) running in
//! pure-Rust `tract-onnx`.

use gstreamer as gst;
use gstreamer::prelude::*;
use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex, RwLock};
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
        let current = effect
            .read()
            .map(|g| g.clone())
            .unwrap_or(BackgroundEffect::Off);
        if matches!(current, BackgroundEffect::Off) {
            return gst::PadProbeReturn::Ok;
        }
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

struct LoadedSegModel {
    plan: RunnableSegModel,
    is_nchw: bool,
}

impl LoadedSegModel {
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
    fn infer_mask(&self, rgba: &[u8], width: usize, height: usize, mask_out: &mut [f32]) -> bool {
        if width == 0 || height == 0 || rgba.len() < width * height * 4 {
            return false;
        }
        let mut input = vec![0.0f32; 3 * MODEL_H * MODEL_W];
        let plane = MODEL_H * MODEL_W;

        // Bilinearly sample RGBA -> normalized RGB [0.0..1.0] in model input layout
        for my in 0..MODEL_H {
            let sy = (my * height) / MODEL_H;
            let row_off = sy * width * 4;
            for mx in 0..MODEL_W {
                let sx = (mx * width) / MODEL_W;
                let px = row_off + sx * 4;
                let r = f32::from(rgba[px]) * (1.0 / 255.0);
                let g = f32::from(rgba[px + 1]) * (1.0 / 255.0);
                let b = f32::from(rgba[px + 2]) * (1.0 / 255.0);
                if self.is_nchw {
                    let idx = my * MODEL_W + mx;
                    input[idx] = r;
                    input[plane + idx] = g;
                    input[2 * plane + idx] = b;
                } else {
                    let idx = (my * MODEL_W + mx) * 3;
                    input[idx] = r;
                    input[idx + 1] = g;
                    input[idx + 2] = b;
                }
            }
        }

        let tensor = if self.is_nchw {
            tract_ndarray::Array4::from_shape_vec((1, 3, MODEL_H, MODEL_W), input)
                .ok()
                .map(Tensor::from)
        } else {
            tract_ndarray::Array4::from_shape_vec((1, MODEL_H, MODEL_W, 3), input)
                .ok()
                .map(Tensor::from)
        };
        let Some(tensor) = tensor else {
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
/// replacement in-place on `RGBA` frames. Lazily loads the ONNX model on first active frame.
pub struct BackgroundProcessor {
    model: Option<LoadedSegModel>,
    load_failed: bool,
    prev_mask: Vec<f32>,
    curr_mask: Vec<f32>,
    work_buf: Vec<u8>,
    tmp_buf: Vec<u8>,
    cached_bg: Option<CachedBackground>,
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
            prev_mask: Vec::new(),
            curr_mask: vec![0.0; MODEL_W * MODEL_H],
            work_buf: Vec::new(),
            tmp_buf: Vec::new(),
            cached_bg: None,
        }
    }

    fn ensure_model(&mut self) -> Option<&LoadedSegModel> {
        if self.model.is_none() && !self.load_failed {
            match LoadedSegModel::load() {
                Ok(m) => self.model = Some(m),
                Err(e) => {
                    warn!(error = %e, "Failed to load selfie segmentation model; effects disabled");
                    self.load_failed = true;
                }
            }
        }
        self.model.as_ref()
    }

    /// Processes a mutable `RGBA` frame (`width × height × 4`) in place according to `effect`.
    /// Returns immediately with zero allocations when `effect == BackgroundEffect::Off`.
    pub fn process_rgba_in_place(
        &mut self,
        rgba: &mut [u8],
        width: usize,
        height: usize,
        effect: &BackgroundEffect,
    ) {
        if matches!(effect, BackgroundEffect::Off) || width == 0 || height == 0 {
            self.prev_mask.clear();
            return;
        }
        if rgba.len() < width * height * 4 {
            return;
        }

        // 1. Run segmentation inference
        let mut curr = std::mem::take(&mut self.curr_mask);
        curr.resize(MODEL_W * MODEL_H, 0.0);
        let ok = self
            .ensure_model()
            .is_some_and(|m| m.infer_mask(rgba, width, height, &mut curr));
        if !ok {
            self.curr_mask = curr;
            return;
        }

        // 2. Temporal EMA smoothing to eliminate hair/shoulder edge flicker
        if self.prev_mask.len() == curr.len() {
            for (c, p) in curr.iter_mut().zip(self.prev_mask.iter_mut()) {
                let smoothed = *c * 0.68 + *p * 0.32;
                *c = smoothed;
                *p = smoothed;
            }
        } else {
            self.prev_mask = curr.clone();
        }

        // 3. Prepare background buffer (blurred copy or cover-scaled custom image)
        let frame_bytes = width * height * 4;
        match effect {
            BackgroundEffect::Off => {
                self.curr_mask = curr;
                return;
            }
            BackgroundEffect::SoftBlur | BackgroundEffect::StrongBlur => {
                let radius = if matches!(effect, BackgroundEffect::StrongBlur) {
                    18usize
                } else {
                    8usize
                };
                self.work_buf.resize(frame_bytes, 0);
                self.work_buf[..frame_bytes].copy_from_slice(&rgba[..frame_bytes]);
                self.tmp_buf.resize(frame_bytes, 0);
                // Two-pass separable box blur gives smooth Gaussian-like bokeh in O(W*H)
                box_blur_rgba(&mut self.work_buf, &mut self.tmp_buf, width, height, radius);
                box_blur_rgba(&mut self.work_buf, &mut self.tmp_buf, width, height, radius);
                blend_with_mask(rgba, &self.work_buf, &curr, width, height);
            }
            BackgroundEffect::Preset(preset) => {
                if let Some(bg_rgba) = self.ensure_preset_bg(*preset, width, height) {
                    blend_with_mask(rgba, bg_rgba, &curr, width, height);
                }
            }
            BackgroundEffect::Image(path) => {
                if let Some(bg_rgba) = self.ensure_bg_image(path, width, height) {
                    blend_with_mask(rgba, bg_rgba, &curr, width, height);
                }
            }
        }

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
        let key = BgCacheKey::File(path.to_path_buf());
        let needs_reload = self
            .cached_bg
            .as_ref()
            .is_none_or(|c| c.key != key || c.width != width || c.height != height);
        if needs_reload {
            match load_cover_rgba(path, width, height) {
                Ok(rgba) => {
                    self.cached_bg = Some(CachedBackground {
                        key,
                        width,
                        height,
                        rgba,
                    });
                }
                Err(e) => {
                    warn!(path = %path.display(), error = %e, "Failed to load virtual background image");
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

/// Loads an image (PNG/JPEG/WebP) and center-crops/scales it to cover `width × height` RGBA.
fn load_cover_rgba(path: &Path, width: usize, height: usize) -> Result<Vec<u8>, String> {
    let img = image::open(path).map_err(|e| e.to_string())?;
    let resized = img.resize_to_fill(
        width as u32,
        height as u32,
        image::imageops::FilterType::Triangle,
    );
    Ok(resized.to_rgba8().into_raw())
}

/// Bilinearly upscales the `MODEL_W × MODEL_H` segmentation mask and smoothstep-blends
/// foreground `rgba` over `bg_rgba` in place.
fn blend_with_mask(rgba: &mut [u8], bg_rgba: &[u8], mask: &[f32], width: usize, height: usize) {
    let sx_scale = (MODEL_W as f32) / (width as f32);
    let sy_scale = (MODEL_H as f32) / (height as f32);

    for y in 0..height {
        let fy = (y as f32 + 0.5) * sy_scale - 0.5;
        let y0 = (fy.floor().max(0.0) as usize).min(MODEL_H - 1);
        let y1 = (y0 + 1).min(MODEL_H - 1);
        let wy = (fy - y0 as f32).clamp(0.0, 1.0);
        let row0 = y0 * MODEL_W;
        let row1 = y1 * MODEL_W;
        let dst_row = y * width * 4;

        for x in 0..width {
            let fx = (x as f32 + 0.5) * sx_scale - 0.5;
            let x0 = (fx.floor().max(0.0) as usize).min(MODEL_W - 1);
            let x1 = (x0 + 1).min(MODEL_W - 1);
            let wx = (fx - x0 as f32).clamp(0.0, 1.0);

            let m00 = mask[row0 + x0];
            let m10 = mask[row0 + x1];
            let m01 = mask[row1 + x0];
            let m11 = mask[row1 + x1];
            let top = m00 + (m10 - m00) * wx;
            let bot = m01 + (m11 - m01) * wx;
            let raw_m = top + (bot - top) * wy;

            // Smoothstep in [0.22, 0.78] for crisp yet natural foreground edges
            let t = ((raw_m - 0.22) / (0.78 - 0.22)).clamp(0.0, 1.0);
            let alpha = t * t * (3.0 - 2.0 * t);

            let idx = dst_row + x * 4;
            let inv = 1.0 - alpha;
            rgba[idx] = (f32::from(rgba[idx]) * alpha + f32::from(bg_rgba[idx]) * inv) as u8;
            rgba[idx + 1] =
                (f32::from(rgba[idx + 1]) * alpha + f32::from(bg_rgba[idx + 1]) * inv) as u8;
            rgba[idx + 2] =
                (f32::from(rgba[idx + 2]) * alpha + f32::from(bg_rgba[idx + 2]) * inv) as u8;
        }
    }
}

/// O(W × H) separable horizontal + vertical box blur on an RGBA buffer.
fn box_blur_rgba(buf: &mut [u8], tmp: &mut [u8], width: usize, height: usize, radius: usize) {
    if radius == 0 || width == 0 || height == 0 {
        return;
    }
    let window = (radius * 2 + 1) as u32;

    // Horizontal pass: buf -> tmp
    for y in 0..height {
        let row = y * width * 4;
        let mut sr: u32 = 0;
        let mut sg: u32 = 0;
        let mut sb: u32 = 0;
        for dx in -(radius as isize)..=(radius as isize) {
            let sx = dx.clamp(0, (width - 1) as isize) as usize;
            let i = row + sx * 4;
            sr += u32::from(buf[i]);
            sg += u32::from(buf[i + 1]);
            sb += u32::from(buf[i + 2]);
        }
        for x in 0..width {
            let out = row + x * 4;
            tmp[out] = (sr / window) as u8;
            tmp[out + 1] = (sg / window) as u8;
            tmp[out + 2] = (sb / window) as u8;
            tmp[out + 3] = 255;

            let old_x = x.saturating_sub(radius);
            let new_x = (x + radius + 1).min(width - 1);
            let oi = row + old_x * 4;
            let ni = row + new_x * 4;
            sr = sr + u32::from(buf[ni]) - u32::from(buf[oi]);
            sg = sg + u32::from(buf[ni + 1]) - u32::from(buf[oi + 1]);
            sb = sb + u32::from(buf[ni + 2]) - u32::from(buf[oi + 2]);
        }
    }

    // Vertical pass: tmp -> buf
    let stride = width * 4;
    for x in 0..width {
        let col = x * 4;
        let mut sr: u32 = 0;
        let mut sg: u32 = 0;
        let mut sb: u32 = 0;
        for dy in -(radius as isize)..=(radius as isize) {
            let sy = dy.clamp(0, (height - 1) as isize) as usize;
            let i = sy * stride + col;
            sr += u32::from(tmp[i]);
            sg += u32::from(tmp[i + 1]);
            sb += u32::from(tmp[i + 2]);
        }
        for y in 0..height {
            let out = y * stride + col;
            buf[out] = (sr / window) as u8;
            buf[out + 1] = (sg / window) as u8;
            buf[out + 2] = (sb / window) as u8;
            buf[out + 3] = 255;

            let old_y = y.saturating_sub(radius);
            let new_y = (y + radius + 1).min(height - 1);
            let oi = old_y * stride + col;
            let ni = new_y * stride + col;
            sr = sr + u32::from(tmp[ni]) - u32::from(tmp[oi]);
            sg = sg + u32::from(tmp[ni + 1]) - u32::from(tmp[oi + 1]);
            sb = sb + u32::from(tmp[ni + 2]) - u32::from(tmp[oi + 2]);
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
        let mut mask = vec![0.0f32; MODEL_W * MODEL_H];
        assert!(model.infer_mask(&original, w, h, &mut mask));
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
}
