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
use tract_gpu::sync::{DeviceSync, DeviceSyncKind};
use tract_gpu::tensor::{DeviceTensor, DeviceTensorExt, LazyHostStorage};
use tract_onnx::prelude::*;
use tract_onnx::tract_core::transform::{ModelTransform, get_transform};
use tract_onnx::tract_hir::infer::Factoid;
use tract_wgpu::{WgpuTransform, WgpuTurnHandler};

use super::gpu::GpuEffectEngine;
use super::rvm_download::rvm_model_path;

const FAST_MODEL_BYTES: &[u8] = include_bytes!("../../assets/selfie_segmentation_landscape.onnx");
const BALANCED_MODEL_BYTES: &[u8] = include_bytes!("../../assets/selfie_segmentation_256x256.onnx");

pub(super) const FAST_W: usize = 256;
pub(super) const FAST_H: usize = 144;
pub(super) const BALANCED_W: usize = 256;
pub(super) const BALANCED_H: usize = 256;
pub(super) const RVM_W: usize = 512;
pub(super) const RVM_H: usize = 288;
const RVM_DOWNSAMPLE_RATIO: f32 = 0.5;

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

/// Compiled `tract-wgpu` GPU plan along with precision metadata.
struct GpuPlan {
    plan: Arc<TypedRunnableModel>,
    is_f16: bool,
    /// For RVM: whether input 5 (`downsample_ratio`) expects `f16` (vs `f32`).
    dr_is_f16: bool,
}

/// Zero-readback GPU inference output keeping `tract-wgpu`'s `LazyHostStorage` tensors alive
/// while post-processing shaders read their VRAM `wgpu::Buffer`s directly.
pub(super) struct GpuInferenceOutput {
    pub(super) mask_w: usize,
    pub(super) mask_h: usize,
    pub(super) is_rvm: bool,
    pub(super) is_f16: bool,
    pub(super) is_two_ch: bool,
    _mask_tv: TValue,
    pub(super) mask_buf: wgpu::Buffer,
    _fgr_tv: Option<TValue>,
    pub(super) fgr_buf: Option<wgpu::Buffer>,
}

fn extract_device_tensor(tv: &TValue) -> Option<&DeviceTensor> {
    tv.as_device_tensor()
        .or_else(|| tv.storage_as::<LazyHostStorage>().and_then(|l| l.device()))
}

fn extract_wgpu_buffer(tv: &TValue) -> Option<(wgpu::Buffer, DatumType, usize)> {
    let dev = extract_device_tensor(tv)?;
    let wgpu_buf = dev
        .device_buffer()
        .downcast_ref::<tract_wgpu::WgpuBuffer>()?;
    Some((wgpu_buf.inner.clone(), dev.datum_type(), dev.len()))
}

/// Builds a `tract-wgpu` plan directly via [`WgpuTransform`] and strips trailing
/// `DeviceSync(ToHost)` output nodes so `plan.run()` returns owned GPU [`DeviceTensor`]s
/// directly without per-output `queue.synchronize()` stalls (eliminates 6 GPU stalls/frame on RVM!).
fn build_sync_free_wgpu_plan(mut model: TypedModel) -> TractResult<Arc<TypedRunnableModel>> {
    WgpuTransform.transform(&mut model)?;
    model = model.into_optimized()?;
    for i in 0..model.outputs.len() {
        let out_node = model.outputs[i].node;
        let replacement = {
            let node = model.node(out_node);
            if let Some(sync) = node.op_as::<DeviceSync>()
                && sync.kind == DeviceSyncKind::ToHost
                && !node.inputs.is_empty()
            {
                Some(node.inputs[0])
            } else {
                None
            }
        };
        if let Some(prev) = replacement {
            model.outputs[i] = prev;
        }
    }
    let options = RunOptions {
        skip_order_opt_ram: true,
        ..Default::default()
    };
    let mut runnable = TypedSimplePlan::build(model, &options)?;
    let handler = WgpuTurnHandler::for_plan(&runnable, None)?;
    runnable = runnable.with_turn_handler(handler);
    Ok(Arc::new(runnable))
}

/// Checks whether hardware Vulkan GPU inference should be used on the current frame.
fn gpu_inference_allowed() -> bool {
    crate::hwaccel::is_hw_accel_enabled()
        && !crate::platform::fake_media_enabled()
        && super::gpu::GpuEffectEngine::active_adapter_name().is_some()
}

/// Compiles a `TypedModel` into a sync-free `tract-wgpu` Vulkan GPU runnable plan, preferring FP16
/// (`into_decluttered()` + `f32-to-f16`) whenever the adapter supports `shader-f16`.
fn try_prepare_wgpu_plan(typed: &TypedModel, label: &str) -> Option<GpuPlan> {
    if !gpu_inference_allowed() {
        return None;
    }
    let ctx = match tract_wgpu::try_wgpu_context() {
        Ok(c) => c,
        Err(e) => {
            warn!(label, error = %e, "tract-wgpu context unavailable; using CPU inference");
            return None;
        }
    };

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
        match build_sync_free_wgpu_plan(decluttered) {
            Ok(plan) => {
                info!(
                    label,
                    precision = "f16",
                    "Compiled sync-free segmentation model for Vulkan GPU (tract-wgpu)"
                );
                return Some(GpuPlan {
                    plan,
                    is_f16: true,
                    dr_is_f16,
                });
            }
            Err(e) => {
                warn!(label, error = %e, "tract-wgpu FP16 prepare failed; retrying FP32");
            }
        }
    }

    match build_sync_free_wgpu_plan(typed.clone()) {
        Ok(plan) => {
            info!(
                label,
                precision = "f32",
                "Compiled sync-free segmentation model for Vulkan GPU (tract-wgpu)"
            );
            Some(GpuPlan {
                plan,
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

    /// Zero-readback GPU inference path: uploads `frame` (`RGBA8` or `I420`) via `gpu_engine`,
    /// runs `tract-wgpu`, and returns the VRAM output buffer directly without reading back to CPU.
    pub(super) fn infer_gpu(
        &self,
        gpu_engine: &mut GpuEffectEngine,
        frame: &[u8],
        width: usize,
        height: usize,
        is_i420: bool,
    ) -> Option<GpuInferenceOutput> {
        let gpu = self.ensure_gpu_plan()?;
        let src_tensor = gpu_engine.upload_and_ingest_tensor(
            frame,
            width,
            height,
            self.model_w,
            self.model_h,
            self.is_nchw,
            gpu.is_f16,
            is_i420,
        )?;
        let mut outputs = gpu.plan.run(tvec!(src_tensor.into())).ok()?;
        let _ = tract_wgpu::with_wgpu_queue(|q| {
            q.submit_before_copy();
            Ok(())
        });
        let mask_tv = outputs.drain(..).next()?;
        let (mask_buf, mask_dt, mask_len) = extract_wgpu_buffer(&mask_tv)?;
        let plane = self.model_w * self.model_h;
        let is_f16 = mask_dt == f16::datum_type();
        let is_two_ch = mask_len == plane * 2;
        Some(GpuInferenceOutput {
            mask_w: self.model_w,
            mask_h: self.model_h,
            is_rvm: false,
            is_f16,
            is_two_ch,
            _mask_tv: mask_tv,
            mask_buf,
            _fgr_tv: None,
            fgr_buf: None,
        })
    }

    /// Runs CPU fallback segmentation on an RGBA frame (`width × height`) and writes the
    /// `model_w × model_h` foreground probability mask (`0.0..=1.0`) into `mask_out`.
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

        let Some(cpu) = self.ensure_cpu_plan() else {
            return (false, false);
        };
        let Ok(tensor) = Tensor::from_shape(shape, &input[..3 * plane]) else {
            return (false, false);
        };
        let Ok(outputs) = cpu.run(tvec!(tensor.into())) else {
            return (false, false);
        };
        let Some(out_tensor) = outputs.first() else {
            return (false, false);
        };
        (
            extract_binary_mask_tensor(out_tensor, plane, mask_out),
            false,
        )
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

pub(super) fn invalidate_cached_rvm_model() {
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

    /// Zero-readback GPU RVM inference: ingests `frame` (`RGBA8` or `I420`) directly on GPU,
    /// runs `tract-wgpu` (keeping `r1..r4` resident in VRAM), and returns VRAM buffers for
    /// `pha` and optional `fgr` without any GPU->CPU readback.
    pub(super) fn infer_gpu(
        &mut self,
        gpu_engine: &mut GpuEffectEngine,
        frame: &[u8],
        width: usize,
        height: usize,
        need_decontam_fg: bool,
        is_i420: bool,
    ) -> Option<GpuInferenceOutput> {
        if self.model.is_none() {
            self.model = LoadedRvmModel::shared();
        }
        let model = self.model.clone()?;
        let gpu = model.ensure_gpu_plan()?;
        if self.state_is_f16 != gpu.is_f16 {
            self.reset_states_for_dtype(gpu.is_f16);
        }
        let src_tensor = gpu_engine.upload_and_ingest_tensor(
            frame, width, height, RVM_W, RVM_H, true, gpu.is_f16, is_i420,
        )?;
        let dr = if gpu.dr_is_f16 {
            self.dr_f16.clone()
        } else {
            self.dr_f32.clone()
        };
        let mut outputs = gpu
            .plan
            .run(tvec!(
                src_tensor.into(),
                self.r1.clone().into(),
                self.r2.clone().into(),
                self.r3.clone().into(),
                self.r4.clone().into(),
                dr.into(),
            ))
            .ok()?;
        let _ = tract_wgpu::with_wgpu_queue(|q| {
            q.submit_before_copy();
            Ok(())
        });
        if outputs.len() < 6 {
            return None;
        }
        self.r4 = outputs.pop().unwrap().into_tensor();
        self.r3 = outputs.pop().unwrap().into_tensor();
        self.r2 = outputs.pop().unwrap().into_tensor();
        self.r1 = outputs.pop().unwrap().into_tensor();
        let pha_tv = outputs.pop().unwrap();
        let fgr_tv = outputs.pop().unwrap();

        let (mask_buf, mask_dt, _) = extract_wgpu_buffer(&pha_tv)?;
        let is_f16 = mask_dt == f16::datum_type();
        let (fgr_tv_opt, fgr_buf) = if need_decontam_fg {
            let b = extract_wgpu_buffer(&fgr_tv).map(|(buf, _, _)| buf);
            (b.as_ref().map(|_| fgr_tv), b)
        } else {
            (None, None)
        };
        Some(GpuInferenceOutput {
            mask_w: RVM_W,
            mask_h: RVM_H,
            is_rvm: true,
            is_f16,
            is_two_ch: false,
            _mask_tv: pha_tv,
            mask_buf,
            _fgr_tv: fgr_tv_opt,
            fgr_buf,
        })
    }

    /// Runs one CPU fallback recurrent RVM frame at `512×288`, updating `r1..r4` in place and
    /// writing the continuous alpha matte `pha` into `mask_out` + optional foreground RGB into
    /// `decontam_fg_rgba`.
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
        let Some(cpu) = model.ensure_cpu_plan() else {
            return (false, false);
        };
        if self.state_is_f16 {
            self.reset_states_for_dtype(false);
        }
        let plane = RVM_W * RVM_H;
        downsample_rgba_to_rgb_f32(rgba, width, height, RVM_W, RVM_H, true, input);
        let Ok(src) = Tensor::from_shape(&[1, 3, RVM_H, RVM_W], &input[..3 * plane]) else {
            return (false, false);
        };
        let Ok(mut outputs) = cpu.run(tvec!(
            src.into(),
            self.r1.clone().into(),
            self.r2.clone().into(),
            self.r3.clone().into(),
            self.r4.clone().into(),
            self.dr_f32.clone().into(),
        )) else {
            return (false, false);
        };

        if outputs.len() < 6 {
            return (false, false);
        }
        self.r4 = outputs.pop().unwrap().into_tensor();
        self.r3 = outputs.pop().unwrap().into_tensor();
        self.r2 = outputs.pop().unwrap().into_tensor();
        self.r1 = outputs.pop().unwrap().into_tensor();
        let pha_tv = outputs.pop().unwrap();
        let fgr_tv = outputs.pop().unwrap();

        mask_out.resize(plane, 0.0);
        let Ok(pha_view) = pha_tv.to_plain_array_view::<f32>() else {
            return (false, false);
        };
        let Some(pha) = pha_view.as_slice() else {
            return (false, false);
        };
        if pha.len() < plane {
            return (false, false);
        }
        for (dst, &v) in mask_out.iter_mut().zip(pha.iter()) {
            *dst = v.clamp(0.0, 1.0);
        }
        if need_decontam_fg {
            pack_decontam_fg(&fgr_tv, plane, &mut self.decontam_fg_rgba);
        } else {
            self.decontam_fg_rgba.clear();
        }
        (true, false)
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
