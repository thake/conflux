//! 3-tier AI segmentation engine for webcam virtual backgrounds:
//! - [`SegmentationQuality::Fast`]: bundled Apache-2.0 MediaPipe Selfie Segmentation Landscape (`256×144`, 444 KB).
//! - [`SegmentationQuality::Balanced`]: bundled Apache-2.0 MediaPipe Selfie Segmentation General (`256×256`, 452 KB).
//! - [`SegmentationQuality::UltraRvm`]: optional user-downloaded Robust Video Matting MobileNetV3 (`512×288`,
//!   14.3 MB, GPL-3.0, NEVER bundled in repo/binary; stored in `$XDG_CACHE_HOME/conflux/models/` with strict
//!   SHA-256 verification and 4 recurrent ConvGRU temporal hidden states + foreground color decontamination).
//!
//! All three tiers run neural-network inference on the **Vulkan GPU via `tract-wgpu`** (using FP16 when the GPU
//! supports `shader-f16`, falling back to FP32) whenever hardware acceleration is enabled and a hardware Vulkan
//! adapter is present, with automatic CPU `tract-onnx` fallback when `--no-hw-accel` is active.

use std::path::{Path, PathBuf};
use std::sync::{Arc, OnceLock, RwLock};
use tracing::{info, warn};
use tract_onnx::prelude::*;
use tract_onnx::tract_core::runtime::runtime_for_name;
use tract_onnx::tract_core::transform::get_transform;
use tract_onnx::tract_hir::infer::Factoid;

const FAST_MODEL_BYTES: &[u8] = include_bytes!("../../assets/selfie_segmentation_landscape.onnx");
const BALANCED_MODEL_BYTES: &[u8] = include_bytes!("../../assets/selfie_segmentation_256x256.onnx");

pub(super) const FAST_W: usize = 256;
pub(super) const FAST_H: usize = 144;
pub(super) const BALANCED_W: usize = 256;
pub(super) const BALANCED_H: usize = 256;
pub(super) const RVM_W: usize = 512;
pub(super) const RVM_H: usize = 288;
const RVM_DOWNSAMPLE_RATIO: f32 = 0.5;

/// Official upstream release URL for optional user-downloaded Robust Video Matting (GPL-3.0).
pub const RVM_MODEL_URL: &str = "https://github.com/PeterL1n/RobustVideoMatting/releases/download/v1.0.0/rvm_mobilenetv3_fp32.onnx";
/// Expected SHA-256 digest of `rvm_mobilenetv3_fp32.onnx` v1.0.0.
pub const RVM_MODEL_SHA256: &str =
    "88d4531297118f595bf2fd60f6f566aec2e559393802d1f436c380f0cbbd2828";
/// Official GPL-3.0 license URL shown to the user before downloading RVM.
pub const RVM_MODEL_LICENSE_URL: &str =
    "https://github.com/PeterL1n/RobustVideoMatting/blob/master/LICENSE";
/// Expected approximate download size in bytes (~14.3 MiB).
pub const RVM_MODEL_EXPECTED_BYTES: u64 = 14_972_000;

/// User-selectable AI segmentation quality tier.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum SegmentationQuality {
    /// Bundled Apache-2.0 MediaPipe Landscape `256×144` (~3.5 ms GPU / ~15 ms CPU).
    Fast,
    /// Bundled Apache-2.0 MediaPipe General `256×256` (~3.5 ms GPU / ~26 ms CPU, default).
    #[default]
    Balanced,
    /// Optional user-downloaded RVM MobileNetV3 `512×288` (GPL-3.0, ~18 ms FP16 GPU / ~165 ms CPU).
    UltraRvm,
}

impl SegmentationQuality {
    pub fn as_key(self) -> &'static str {
        match self {
            Self::Fast => "fast",
            Self::Balanced => "balanced",
            Self::UltraRvm => "ultra_rvm",
        }
    }

    pub fn from_key(key: &str) -> Self {
        match key.trim() {
            "fast" => Self::Fast,
            "ultra_rvm" | "rvm" | "ultra" => Self::UltraRvm,
            _ => Self::Balanced,
        }
    }
}

/// Shared handle allowing live mid-call switching of segmentation quality without restarting the camera.
pub type SharedSegmentationQuality = Arc<RwLock<SegmentationQuality>>;

pub fn new_shared_segmentation_quality(initial: SegmentationQuality) -> SharedSegmentationQuality {
    Arc::new(RwLock::new(initial))
}

/// Returns the user-local cache directory for optional downloaded ML models
/// (`$XDG_CACHE_HOME/conflux/models` or `$HOME/.cache/conflux/models`).
pub fn model_cache_dir() -> PathBuf {
    if let Ok(xdg) = std::env::var("XDG_CACHE_HOME")
        && !xdg.trim().is_empty()
    {
        return PathBuf::from(xdg).join("conflux").join("models");
    }
    if let Ok(home) = std::env::var("HOME")
        && !home.trim().is_empty()
    {
        return PathBuf::from(home)
            .join(".cache")
            .join("conflux")
            .join("models");
    }
    std::env::temp_dir().join("conflux-models")
}

/// Returns the on-disk path where the optional user-downloaded RVM ONNX model is stored.
pub fn rvm_model_path() -> PathBuf {
    model_cache_dir().join("rvm_mobilenetv3_fp32.onnx")
}

/// Fast presence check for the optional user-downloaded RVM model file.
pub fn is_rvm_model_installed() -> bool {
    std::fs::metadata(rvm_model_path()).is_ok_and(|m| m.is_file() && m.len() > 10 * 1024 * 1024)
}

/// Computes the lowercase hex SHA-256 digest of a file on disk.
pub fn sha256_file_hex(path: &Path) -> Result<String, String> {
    use std::io::Read;
    let mut file = std::fs::File::open(path).map_err(|e| format!("open failed: {e}"))?;
    let mut ctx = ring::digest::Context::new(&ring::digest::SHA256);
    let mut buf = [0u8; 64 * 1024];
    loop {
        let n = file
            .read(&mut buf)
            .map_err(|e| format!("read failed: {e}"))?;
        if n == 0 {
            break;
        }
        ctx.update(&buf[..n]);
    }
    let digest = ctx.finish();
    Ok(digest.as_ref().iter().map(|b| format!("{b:02x}")).collect())
}

/// Downloads the optional GPL-3.0 Robust Video Matting MobileNetV3 ONNX model on explicit user
/// request, verifies its exact SHA-256 checksum, and atomically installs it into
/// [`rvm_model_path`]. Never called automatically.
pub async fn download_rvm_model<F>(on_progress: F) -> Result<PathBuf, String>
where
    F: Fn(u64, u64) + Send + 'static,
{
    use std::io::Write;
    let dest = rvm_model_path();
    let Some(parent) = dest.parent() else {
        return Err("invalid model cache path".into());
    };
    std::fs::create_dir_all(parent).map_err(|e| format!("failed to create cache dir: {e}"))?;
    let tmp = dest.with_extension("onnx.part");
    let _ = std::fs::remove_file(&tmp);

    let client = reqwest::Client::builder()
        .timeout(std::time::Duration::from_secs(180))
        .build()
        .map_err(|e| format!("HTTP client error: {e}"))?;
    let mut resp = client
        .get(RVM_MODEL_URL)
        .send()
        .await
        .map_err(|e| format!("download failed: {e}"))?;
    if !resp.status().is_success() {
        return Err(format!("download failed with HTTP {}", resp.status()));
    }
    let total = resp.content_length().unwrap_or(RVM_MODEL_EXPECTED_BYTES);
    let mut file =
        std::fs::File::create(&tmp).map_err(|e| format!("failed to create temp file: {e}"))?;
    let mut hasher = ring::digest::Context::new(&ring::digest::SHA256);
    let mut received = 0u64;

    while let Some(chunk) = resp
        .chunk()
        .await
        .map_err(|e| format!("download stream error: {e}"))?
    {
        if file.write_all(&chunk).is_err() {
            let _ = std::fs::remove_file(&tmp);
            return Err("disk write error while saving RVM model".into());
        }
        hasher.update(&chunk);
        received += chunk.len() as u64;
        on_progress(received, total);
    }
    let _ = file.flush();
    drop(file);

    let digest = hasher.finish();
    let hex: String = digest.as_ref().iter().map(|b| format!("{b:02x}")).collect();
    if hex != RVM_MODEL_SHA256 {
        let _ = std::fs::remove_file(&tmp);
        return Err(format!(
            "SHA-256 verification failed for RVM model (expected {RVM_MODEL_SHA256}, got {hex})"
        ));
    }

    std::fs::rename(&tmp, &dest).map_err(|e| {
        let _ = std::fs::remove_file(&tmp);
        format!("failed to finalize model file: {e}")
    })?;
    invalidate_cached_rvm_model();
    info!(path = %dest.display(), bytes = received, "Installed verified RVM MobileNetV3 model");
    Ok(dest)
}

/// Deletes the user-downloaded RVM model file from cache and releases its cached runtime plan.
pub fn delete_rvm_model() -> Result<(), String> {
    invalidate_cached_rvm_model();
    let path = rvm_model_path();
    if path.exists() {
        std::fs::remove_file(&path).map_err(|e| format!("failed to remove RVM model: {e}"))?;
    }
    Ok(())
}

/// Compiled `tract-wgpu` GPU plan along with precision metadata.
struct GpuPlan {
    plan: Arc<dyn Runnable>,
    is_f16: bool,
    /// For RVM: whether input 5 (`downsample_ratio`) expects `f16` (vs `f32`).
    dr_is_f16: bool,
}

/// Checks whether hardware Vulkan GPU inference should be used on the current frame.
fn gpu_inference_allowed() -> bool {
    crate::hwaccel::is_hw_accel_enabled()
        && !crate::platform::fake_media_enabled()
        && super::gpu::GpuEffectEngine::active_adapter_name().is_some()
}

/// Compiles a `TypedModel` into a `tract-wgpu` Vulkan GPU runnable plan, preferring FP16
/// (`into_decluttered()` + `f32-to-f16`) whenever the adapter supports `shader-f16` (~5–10× faster).
fn try_prepare_wgpu_plan(typed: &TypedModel, label: &str) -> Option<GpuPlan> {
    if !gpu_inference_allowed() {
        return None;
    }
    // Calling try_wgpu_context also ensures the `tract-wgpu` crate is linked and its
    // `inventory`-registered `"wgpu"` runtime is available.
    let ctx = match tract_wgpu::try_wgpu_context() {
        Ok(c) => c,
        Err(e) => {
            warn!(label, error = %e, "tract-wgpu context unavailable; using CPU inference");
            return None;
        }
    };
    let rt = runtime_for_name("wgpu").ok().flatten()?;

    if ctx.shader_f16()
        && let Ok(mut decluttered) = typed.clone().into_decluttered()
        && let Ok(Some(tx)) = get_transform("f32-to-f16")
        && tx.transform(&mut decluttered).is_ok()
    {
        let dr_is_f16 = decluttered.inputs.len() > 5
            && decluttered
                .input_fact(5)
                .ok()
                .is_some_and(|f| f.datum_type == f16::datum_type());
        match rt.prepare(decluttered) {
            Ok(plan) => {
                info!(
                    label,
                    precision = "f16",
                    "Compiled segmentation model for Vulkan GPU (tract-wgpu)"
                );
                return Some(GpuPlan {
                    plan: Arc::from(plan),
                    is_f16: true,
                    dr_is_f16,
                });
            }
            Err(e) => {
                warn!(label, error = %e, "tract-wgpu FP16 prepare failed; retrying FP32");
            }
        }
    }

    match rt.prepare(typed.clone()) {
        Ok(plan) => {
            info!(
                label,
                precision = "f32",
                "Compiled segmentation model for Vulkan GPU (tract-wgpu)"
            );
            Some(GpuPlan {
                plan: Arc::from(plan),
                is_f16: false,
                dr_is_f16: false,
            })
        }
        Err(e) => {
            warn!(label, error = %e, "tract-wgpu FP32 prepare failed; using CPU inference");
            None
        }
    }
}

pub(super) struct LoadedBinarySegModel {
    bytes: &'static [u8],
    label: &'static str,
    is_nchw: bool,
    pub(super) model_w: usize,
    pub(super) model_h: usize,
    gpu_plan: OnceLock<Option<GpuPlan>>,
    cpu_plan: OnceLock<Option<Arc<TypedRunnableModel>>>,
}

static SHARED_FAST_MODEL: OnceLock<Option<Arc<LoadedBinarySegModel>>> = OnceLock::new();
static SHARED_BALANCED_MODEL: OnceLock<Option<Arc<LoadedBinarySegModel>>> = OnceLock::new();

impl LoadedBinarySegModel {
    pub(super) fn shared_fast() -> Option<Arc<Self>> {
        SHARED_FAST_MODEL
            .get_or_init(
                || match Self::new(FAST_MODEL_BYTES, FAST_W, FAST_H, "Fast 256x144") {
                    Ok(m) => Some(Arc::new(m)),
                    Err(e) => {
                        warn!(error = %e, "Failed to load Fast 256x144 segmentation model");
                        None
                    }
                },
            )
            .clone()
    }

    pub(super) fn shared_balanced() -> Option<Arc<Self>> {
        SHARED_BALANCED_MODEL
            .get_or_init(|| {
                match Self::new(
                    BALANCED_MODEL_BYTES,
                    BALANCED_W,
                    BALANCED_H,
                    "Balanced 256x256",
                ) {
                    Ok(m) => Some(Arc::new(m)),
                    Err(e) => {
                        warn!(error = %e, "Failed to load Balanced 256x256 segmentation model");
                        None
                    }
                }
            })
            .clone()
    }

    fn new(
        bytes: &'static [u8],
        model_w: usize,
        model_h: usize,
        label: &'static str,
    ) -> Result<Self, String> {
        let (typed, is_nchw) = Self::parse_typed(bytes, model_w, model_h)?;
        let gpu_lock = OnceLock::new();
        let cpu_lock = OnceLock::new();
        if let Some(gpu) = try_prepare_wgpu_plan(&typed, label) {
            let _ = gpu_lock.set(Some(gpu));
        } else {
            let cpu = typed
                .into_optimized()
                .map_err(|e| format!("onnx optimize failed: {e}"))?
                .into_runnable()
                .map_err(|e| format!("onnx runnable failed: {e}"))?;
            info!(
                label,
                is_nchw, model_w, model_h, "Loaded MediaPipe Selfie Segmentation ONNX model (CPU)"
            );
            let _ = cpu_lock.set(Some(cpu));
        }
        Ok(Self {
            bytes,
            label,
            is_nchw,
            model_w,
            model_h,
            gpu_plan: gpu_lock,
            cpu_plan: cpu_lock,
        })
    }

    fn parse_typed(
        bytes: &[u8],
        model_w: usize,
        model_h: usize,
    ) -> Result<(TypedModel, bool), String> {
        let mut reader = std::io::Cursor::new(bytes);
        let raw = tract_onnx::onnx()
            .with_ignore_value_info(true)
            .model_for_read(&mut reader)
            .map_err(|e| format!("onnx read failed: {e}"))?;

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
            &[1, 3, model_h, model_w]
        } else {
            &[1, model_h, model_w, 3]
        };

        let typed = raw
            .with_input_fact(0, InferenceFact::dt_shape(f32::datum_type(), input_shape))
            .map_err(|e| format!("input fact failed: {e}"))?
            .into_typed()
            .map_err(|e| format!("onnx typed failed: {e}"))?;
        Ok((typed, is_nchw))
    }

    fn ensure_gpu_plan(&self) -> Option<&GpuPlan> {
        if !gpu_inference_allowed() {
            return None;
        }
        self.gpu_plan
            .get_or_init(|| {
                Self::parse_typed(self.bytes, self.model_w, self.model_h)
                    .ok()
                    .and_then(|(typed, _)| try_prepare_wgpu_plan(&typed, self.label))
            })
            .as_ref()
    }

    fn ensure_cpu_plan(&self) -> Option<&Arc<TypedRunnableModel>> {
        self.cpu_plan
            .get_or_init(|| {
                let (typed, _) = Self::parse_typed(self.bytes, self.model_w, self.model_h).ok()?;
                let plan = typed.into_optimized().ok()?.into_runnable().ok()?;
                info!(
                    label = self.label,
                    "Initialized CPU fallback plan for MediaPipe segmentation"
                );
                Some(plan)
            })
            .as_ref()
    }

    /// Runs segmentation on an RGBA frame (`width × height`) and writes the `model_w × model_h`
    /// foreground probability mask (`0.0..=1.0`) into `mask_out`. Returns `(ok, used_gpu)`.
    pub(super) fn infer_mask(
        &self,
        rgba: &[u8],
        width: usize,
        height: usize,
        input: &mut Vec<f32>,
        mask_out: &mut Vec<f32>,
    ) -> (bool, bool) {
        let mw = self.model_w;
        let mh = self.model_h;
        let plane = mw * mh;
        if width == 0 || height == 0 || rgba.len() < width * height * 4 {
            return (false, false);
        }
        downsample_rgba_to_rgb_f32(rgba, width, height, mw, mh, self.is_nchw, input);
        mask_out.resize(plane, 0.0);

        let shape: &[usize] = if self.is_nchw {
            &[1, 3, mh, mw]
        } else {
            &[1, mh, mw, 3]
        };

        let (outputs, used_gpu) = if let Some(gpu) = self.ensure_gpu_plan() {
            let tensor_res = if gpu.is_f16 {
                let f16_in: Vec<f16> = input[..3 * plane]
                    .iter()
                    .map(|&v| f16::from_f32(v))
                    .collect();
                Tensor::from_shape(shape, &f16_in)
            } else {
                Tensor::from_shape(shape, &input[..3 * plane])
            };
            match tensor_res.and_then(|t| gpu.plan.run(tvec!(t.into()))) {
                Ok(out) => (out, true),
                Err(_) => return (false, false),
            }
        } else if let Some(cpu) = self.ensure_cpu_plan() {
            let Ok(tensor) = Tensor::from_shape(shape, &input[..3 * plane]) else {
                return (false, false);
            };
            let Ok(out) = cpu.run(tvec!(tensor.into())) else {
                return (false, false);
            };
            (out, false)
        } else {
            return (false, false);
        };

        let Some(out_tensor) = outputs.first() else {
            return (false, used_gpu);
        };
        let ok = extract_binary_mask_tensor(out_tensor, plane, mask_out);
        (ok, used_gpu)
    }
}

fn extract_binary_mask_tensor(out_tensor: &TValue, plane: usize, mask_out: &mut [f32]) -> bool {
    if out_tensor.datum_type() == f16::datum_type() {
        let Ok(view) = out_tensor.to_plain_array_view::<f16>() else {
            return false;
        };
        let Some(slice) = view.as_slice() else {
            return false;
        };
        return write_mask_from_iter(slice.len(), plane, mask_out, |i| slice[i].to_f32());
    }
    let Ok(view) = out_tensor.to_plain_array_view::<f32>() else {
        return false;
    };
    let Some(slice) = view.as_slice() else {
        return false;
    };
    write_mask_from_iter(slice.len(), plane, mask_out, |i| slice[i])
}

fn write_mask_from_iter(
    len: usize,
    plane: usize,
    mask_out: &mut [f32],
    get: impl Fn(usize) -> f32,
) -> bool {
    if len == plane {
        for (i, dst) in mask_out.iter_mut().enumerate().take(plane) {
            *dst = get(i).clamp(0.0, 1.0);
        }
        true
    } else if len == plane * 2 {
        for (i, dst) in mask_out.iter_mut().enumerate().take(plane) {
            let bg = get(i * 2);
            let fg = get(i * 2 + 1);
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

/// Shared runtime plan for the optional user-downloaded RVM MobileNetV3 model.
struct LoadedRvmModel {
    path: PathBuf,
    gpu_plan: OnceLock<Option<GpuPlan>>,
    cpu_plan: OnceLock<Option<Arc<TypedRunnableModel>>>,
}

static SHARED_RVM_MODEL: OnceLock<RwLock<Option<Arc<LoadedRvmModel>>>> = OnceLock::new();

fn rvm_slot() -> &'static RwLock<Option<Arc<LoadedRvmModel>>> {
    SHARED_RVM_MODEL.get_or_init(|| RwLock::new(None))
}

fn invalidate_cached_rvm_model() {
    if let Ok(mut g) = rvm_slot().write() {
        *g = None;
    }
}

impl LoadedRvmModel {
    fn parse_typed(path: &Path) -> Result<TypedModel, String> {
        let raw = tract_onnx::onnx()
            .with_ignore_value_info(true)
            .model_for_path(path)
            .map_err(|e| format!("RVM onnx read failed: {e}"))?;
        let dr = Tensor::from_shape(&[1], &[RVM_DOWNSAMPLE_RATIO]).map_err(|e| e.to_string())?;
        // With downsample_ratio = 0.5 on 512x288 -> backbone 256x144 -> r1=128x72, r2=64x36, r3=32x18, r4=16x9
        raw.with_input_fact(
            0,
            InferenceFact::dt_shape(f32::datum_type(), [1, 3, RVM_H, RVM_W]),
        )
        .map_err(|e| format!("RVM in0: {e}"))?
        .with_input_fact(
            1,
            InferenceFact::dt_shape(f32::datum_type(), [1, 16, RVM_H / 4, RVM_W / 4]),
        )
        .map_err(|e| format!("RVM in1: {e}"))?
        .with_input_fact(
            2,
            InferenceFact::dt_shape(f32::datum_type(), [1, 20, RVM_H / 8, RVM_W / 8]),
        )
        .map_err(|e| format!("RVM in2: {e}"))?
        .with_input_fact(
            3,
            InferenceFact::dt_shape(f32::datum_type(), [1, 40, RVM_H / 16, RVM_W / 16]),
        )
        .map_err(|e| format!("RVM in3: {e}"))?
        .with_input_fact(
            4,
            InferenceFact::dt_shape(f32::datum_type(), [1, 64, RVM_H / 32, RVM_W / 32]),
        )
        .map_err(|e| format!("RVM in4: {e}"))?
        .with_input_fact(5, InferenceFact::from(dr))
        .map_err(|e| format!("RVM in5: {e}"))?
        .into_typed()
        .map_err(|e| format!("RVM typed failed: {e}"))
    }

    fn load_from_path(path: &Path) -> Result<Self, String> {
        let typed = Self::parse_typed(path)?;
        let gpu_lock = OnceLock::new();
        let cpu_lock = OnceLock::new();
        if let Some(gpu) = try_prepare_wgpu_plan(&typed, "Ultra RVM 512x288") {
            let _ = gpu_lock.set(Some(gpu));
        } else {
            let cpu = typed
                .into_optimized()
                .map_err(|e| format!("RVM optimize failed: {e}"))?
                .into_runnable()
                .map_err(|e| format!("RVM runnable failed: {e}"))?;
            info!(path = %path.display(), RVM_W, RVM_H, "Loaded user-installed RVM MobileNetV3 ONNX model (CPU)");
            let _ = cpu_lock.set(Some(cpu));
        }
        Ok(Self {
            path: path.to_path_buf(),
            gpu_plan: gpu_lock,
            cpu_plan: cpu_lock,
        })
    }

    fn ensure_gpu_plan(&self) -> Option<&GpuPlan> {
        if !gpu_inference_allowed() {
            return None;
        }
        self.gpu_plan
            .get_or_init(|| {
                Self::parse_typed(&self.path)
                    .ok()
                    .and_then(|typed| try_prepare_wgpu_plan(&typed, "Ultra RVM 512x288"))
            })
            .as_ref()
    }

    fn ensure_cpu_plan(&self) -> Option<&Arc<TypedRunnableModel>> {
        self.cpu_plan
            .get_or_init(|| {
                let typed = Self::parse_typed(&self.path).ok()?;
                let plan = typed.into_optimized().ok()?.into_runnable().ok()?;
                info!(path = %self.path.display(), "Initialized CPU fallback plan for RVM MobileNetV3");
                Some(plan)
            })
            .as_ref()
    }

    fn shared() -> Option<Arc<Self>> {
        let path = rvm_model_path();
        if !path.is_file() {
            return None;
        }
        if let Ok(g) = rvm_slot().read()
            && let Some(ref m) = *g
            && m.path == path
        {
            return Some(Arc::clone(m));
        }
        match Self::load_from_path(&path) {
            Ok(loaded) => {
                let arc = Arc::new(loaded);
                if let Ok(mut g) = rvm_slot().write() {
                    *g = Some(Arc::clone(&arc));
                }
                Some(arc)
            }
            Err(e) => {
                warn!(error = %e, "Failed to load user-installed RVM model; falling back to Balanced");
                None
            }
        }
    }
}

/// Per-pipeline recurrent state for Robust Video Matting (`r1..r4` ConvGRU hidden tensors).
pub(super) struct RvmSession {
    model: Option<Arc<LoadedRvmModel>>,
    state_is_f16: bool,
    r1: Tensor,
    r2: Tensor,
    r3: Tensor,
    r4: Tensor,
    dr_f32: Tensor,
    dr_f16: Tensor,
    decontam_fg_rgba: Vec<u8>,
}

impl RvmSession {
    pub(super) fn new() -> Self {
        Self {
            model: None,
            state_is_f16: false,
            r1: Self::zero_tensor(&[1, 16, RVM_H / 4, RVM_W / 4], false),
            r2: Self::zero_tensor(&[1, 20, RVM_H / 8, RVM_W / 8], false),
            r3: Self::zero_tensor(&[1, 40, RVM_H / 16, RVM_W / 16], false),
            r4: Self::zero_tensor(&[1, 64, RVM_H / 32, RVM_W / 32], false),
            dr_f32: Tensor::from_shape(&[1], &[RVM_DOWNSAMPLE_RATIO]).expect("1-element f32"),
            dr_f16: Tensor::from_shape(&[1], &[f16::from_f32(RVM_DOWNSAMPLE_RATIO)])
                .expect("1-element f16"),
            decontam_fg_rgba: Vec::new(),
        }
    }

    fn zero_tensor(shape: &[usize], is_f16: bool) -> Tensor {
        let len: usize = shape.iter().product();
        if is_f16 {
            Tensor::from_shape(shape, &vec![f16::from_f32(0.0); len]).expect("zero f16 tensor")
        } else {
            Tensor::from_shape(shape, &vec![0.0f32; len]).expect("zero f32 tensor")
        }
    }

    pub(super) fn reset_states(&mut self) {
        self.reset_states_for_dtype(self.state_is_f16);
    }

    fn reset_states_for_dtype(&mut self, is_f16: bool) {
        self.state_is_f16 = is_f16;
        self.r1 = Self::zero_tensor(&[1, 16, RVM_H / 4, RVM_W / 4], is_f16);
        self.r2 = Self::zero_tensor(&[1, 20, RVM_H / 8, RVM_W / 8], is_f16);
        self.r3 = Self::zero_tensor(&[1, 40, RVM_H / 16, RVM_W / 16], is_f16);
        self.r4 = Self::zero_tensor(&[1, 64, RVM_H / 32, RVM_W / 32], is_f16);
        self.decontam_fg_rgba = Vec::new();
    }

    pub(super) fn decontam_fg_rgba(&self) -> Option<&[u8]> {
        if self.decontam_fg_rgba.len() == RVM_W * RVM_H * 4 {
            Some(&self.decontam_fg_rgba)
        } else {
            None
        }
    }

    /// Runs one recurrent RVM frame at `512×288`, updating `r1..r4` in place and writing
    /// the continuous alpha matte `pha` into `mask_out` + optional foreground RGB into
    /// `decontam_fg_rgba`. Returns `(ok, used_gpu)`.
    pub(super) fn infer_frame(
        &mut self,
        rgba: &[u8],
        width: usize,
        height: usize,
        need_decontam_fg: bool,
        input: &mut Vec<f32>,
        mask_out: &mut Vec<f32>,
    ) -> (bool, bool) {
        if self.model.is_none() {
            self.model = LoadedRvmModel::shared();
        }
        let Some(model) = self.model.clone() else {
            return (false, false);
        };
        let plane = RVM_W * RVM_H;
        downsample_rgba_to_rgb_f32(rgba, width, height, RVM_W, RVM_H, true, input);

        let (mut outputs, used_gpu) = if let Some(gpu) = model.ensure_gpu_plan() {
            if self.state_is_f16 != gpu.is_f16 {
                self.reset_states_for_dtype(gpu.is_f16);
            }
            let src_res = if gpu.is_f16 {
                let f16_in: Vec<f16> = input[..3 * plane]
                    .iter()
                    .map(|&v| f16::from_f32(v))
                    .collect();
                Tensor::from_shape(&[1, 3, RVM_H, RVM_W], &f16_in)
            } else {
                Tensor::from_shape(&[1, 3, RVM_H, RVM_W], &input[..3 * plane])
            };
            let Ok(src) = src_res else {
                return (false, false);
            };
            let dr = if gpu.dr_is_f16 {
                self.dr_f16.clone()
            } else {
                self.dr_f32.clone()
            };
            let Ok(out) = gpu.plan.run(tvec!(
                src.into(),
                self.r1.clone().into(),
                self.r2.clone().into(),
                self.r3.clone().into(),
                self.r4.clone().into(),
                dr.into(),
            )) else {
                return (false, false);
            };
            (out, true)
        } else if let Some(cpu) = model.ensure_cpu_plan() {
            if self.state_is_f16 {
                self.reset_states_for_dtype(false);
            }
            let Ok(src) = Tensor::from_shape(&[1, 3, RVM_H, RVM_W], &input[..3 * plane]) else {
                return (false, false);
            };
            let Ok(out) = cpu.run(tvec!(
                src.into(),
                self.r1.clone().into(),
                self.r2.clone().into(),
                self.r3.clone().into(),
                self.r4.clone().into(),
                self.dr_f32.clone().into(),
            )) else {
                return (false, false);
            };
            (out, false)
        } else {
            return (false, false);
        };

        if outputs.len() < 6 {
            return (false, used_gpu);
        }
        self.r4 = outputs.pop().unwrap().into_tensor();
        self.r3 = outputs.pop().unwrap().into_tensor();
        self.r2 = outputs.pop().unwrap().into_tensor();
        self.r1 = outputs.pop().unwrap().into_tensor();
        let pha_tv = outputs.pop().unwrap();
        let fgr_tv = outputs.pop().unwrap();

        mask_out.resize(plane, 0.0);
        if pha_tv.datum_type() == f16::datum_type() {
            let Ok(pha_view) = pha_tv.to_plain_array_view::<f16>() else {
                return (false, used_gpu);
            };
            let Some(pha) = pha_view.as_slice() else {
                return (false, used_gpu);
            };
            if pha.len() < plane {
                return (false, used_gpu);
            }
            for (dst, &v) in mask_out.iter_mut().zip(pha.iter()) {
                *dst = v.to_f32().clamp(0.0, 1.0);
            }
        } else {
            let Ok(pha_view) = pha_tv.to_plain_array_view::<f32>() else {
                return (false, used_gpu);
            };
            let Some(pha) = pha_view.as_slice() else {
                return (false, used_gpu);
            };
            if pha.len() < plane {
                return (false, used_gpu);
            }
            for (dst, &v) in mask_out.iter_mut().zip(pha.iter()) {
                *dst = v.clamp(0.0, 1.0);
            }
        }

        if need_decontam_fg {
            pack_decontam_fg(&fgr_tv, plane, &mut self.decontam_fg_rgba);
        } else {
            self.decontam_fg_rgba.clear();
        }
        (true, used_gpu)
    }
}

fn pack_decontam_fg(fgr_tv: &TValue, plane: usize, dst: &mut Vec<u8>) {
    if fgr_tv.datum_type() == f16::datum_type() {
        if let Ok(view) = fgr_tv.to_plain_array_view::<f16>()
            && let Some(fgr) = view.as_slice()
            && fgr.len() >= 3 * plane
        {
            dst.resize(plane * 4, 255);
            for i in 0..plane {
                let c = i * 4;
                dst[c] = (fgr[i].to_f32().clamp(0.0, 1.0) * 255.0 + 0.5) as u8;
                dst[c + 1] = (fgr[plane + i].to_f32().clamp(0.0, 1.0) * 255.0 + 0.5) as u8;
                dst[c + 2] = (fgr[2 * plane + i].to_f32().clamp(0.0, 1.0) * 255.0 + 0.5) as u8;
                dst[c + 3] = 255;
            }
        }
    } else if let Ok(view) = fgr_tv.to_plain_array_view::<f32>()
        && let Some(fgr) = view.as_slice()
        && fgr.len() >= 3 * plane
    {
        dst.resize(plane * 4, 255);
        for i in 0..plane {
            let c = i * 4;
            dst[c] = (fgr[i].clamp(0.0, 1.0) * 255.0 + 0.5) as u8;
            dst[c + 1] = (fgr[plane + i].clamp(0.0, 1.0) * 255.0 + 0.5) as u8;
            dst[c + 2] = (fgr[2 * plane + i].clamp(0.0, 1.0) * 255.0 + 0.5) as u8;
            dst[c + 3] = 255;
        }
    }
}

/// Area-averaged box downsampling from RGBA `[0..255]` -> normalized RGB `[0.0..1.0]`
/// in either NCHW `[1, 3, mh, mw]` or NHWC `[1, mh, mw, 3]` layout.
pub(super) fn downsample_rgba_to_rgb_f32(
    rgba: &[u8],
    width: usize,
    height: usize,
    mw: usize,
    mh: usize,
    is_nchw: bool,
    input: &mut Vec<f32>,
) {
    let plane = mw * mh;
    input.resize(3 * plane, 0.0f32);
    let scale_x = width as f32 / mw as f32;
    let scale_y = height as f32 / mh as f32;
    let mut x_ranges = Vec::with_capacity(mw);
    for mx in 0..mw {
        let x_start = ((mx as f32) * scale_x).floor() as usize;
        let x_end = ((((mx + 1) as f32) * scale_x)
            .ceil()
            .min(width as f32)
            .max((x_start + 1) as f32) as usize)
            .min(width);
        x_ranges.push((x_start, x_end));
    }
    for my in 0..mh {
        let y_start = ((my as f32) * scale_y).floor() as usize;
        let y_end = ((((my + 1) as f32) * scale_y)
            .ceil()
            .min(height as f32)
            .max((y_start + 1) as f32) as usize)
            .min(height);
        let y_cnt = (y_end.saturating_sub(y_start)).max(1);
        let out_row = my * mw;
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
}
