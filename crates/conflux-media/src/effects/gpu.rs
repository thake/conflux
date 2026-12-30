//! Unified `wgpu` / Vulkan GPU compute engine sharing `tract-wgpu`'s single `wgpu::Device` &
//! `wgpu::Queue` for zero-readback webcam virtual background processing:
//! 1. GPU-direct RGBA8 -> NCHW/NHWC F16/F32 downsample directly into `tract-wgpu`'s input tensor.
//! 2. Zero-readback unpack + motion-adaptive EMA directly from `tract-wgpu`'s output VRAM buffer.
//! 3. Chroma-aware full-RGB Joint Bilateral mask edge refinement.
//! 4. Half-resolution halo-free mask-weighted Gaussian blur (8x fewer GPU taps at 720p/1080p).
//! 5. Full-resolution alpha compositing with zero-readback RVM foreground color decontamination.
//!
//! Strictly respects [`crate::hwaccel::is_hw_accel_enabled`] (`--no-hw-accel` / Settings toggle):
//! when hardware acceleration is disabled or no hardware Vulkan GPU is available, returns `None`
//! so [`super::BackgroundProcessor`] seamlessly falls back to the CPU path.

use bytemuck::{Pod, Zeroable};
use std::sync::{Arc, OnceLock};
use tracing::{info, warn};
use tract_gpu::tensor::DeviceTensor;
use tract_onnx::prelude::{DatumType, Tensor};

const INGEST_WGSL: &str = include_str!("ingest.wgsl");
const SHADER_WGSL: &str = include_str!("shaders.wgsl");
const YUV_WGSL: &str = include_str!("yuv.wgsl");

#[repr(C)]
#[derive(Clone, Copy, Pod, Zeroable)]
struct YuvParams {
    width: u32,
    height: u32,
    _pad0: u32,
    _pad1: u32,
}

#[repr(C)]
#[derive(Clone, Copy, Pod, Zeroable)]
struct IngestParams {
    width: u32,
    height: u32,
    mask_w: u32,
    mask_h: u32,
    flags: u32,
    _pad0: u32,
    _pad1: u32,
    _pad2: u32,
}

#[repr(C)]
#[derive(Clone, Copy, Pod, Zeroable)]
struct GpuParams {
    width: u32,
    height: u32,
    mask_w: u32,
    mask_h: u32,
    radius: u32,
    blur_radius: u32,
    is_blur: u32,
    has_decontam_fg: u32,
    lo: f32,
    hi: f32,
    sigma_color: f32,
    blur_w: u32,
    blur_h: u32,
    flags: u32,
    _pad0: u32,
    _pad1: u32,
}

/// Process-wide unified Vulkan compute context sharing `tract-wgpu`'s `wgpu::Device` & `Queue`.
struct SharedGpuContext {
    device: wgpu::Device,
    queue: wgpu::Queue,
    adapter_name: String,
    ingest_bgl: wgpu::BindGroupLayout,
    ingest_pipeline: wgpu::ComputePipeline,
    yuv_bgl: wgpu::BindGroupLayout,
    i420_to_rgba_pipeline: wgpu::ComputePipeline,
    rgba_to_i420_y_pipeline: wgpu::ComputePipeline,
    rgba_to_i420_uv_pipeline: wgpu::ComputePipeline,
    post_bgl0: wgpu::BindGroupLayout,
    post_bgl1: wgpu::BindGroupLayout,
    ema_pipeline: wgpu::ComputePipeline,
    refine_h_pipeline: wgpu::ComputePipeline,
    refine_v_pipeline: wgpu::ComputePipeline,
    blur_h_pipeline: wgpu::ComputePipeline,
    blur_v_pipeline: wgpu::ComputePipeline,
    composite_pipeline: wgpu::ComputePipeline,
}

static SHARED_GPU: OnceLock<Option<Arc<SharedGpuContext>>> = OnceLock::new();

impl SharedGpuContext {
    fn get() -> Option<Arc<Self>> {
        if !crate::hwaccel::is_hw_accel_enabled() || crate::platform::fake_media_enabled() {
            return None;
        }
        SHARED_GPU
            .get_or_init(|| match Self::init() {
                Ok(ctx) => {
                    info!(
                        adapter = %ctx.adapter_name,
                        "Initialized unified Vulkan compute backend (shared tract-wgpu + effects shaders)"
                    );
                    Some(Arc::new(ctx))
                }
                Err(e) => {
                    warn!(error = %e, "Vulkan compute unavailable for effects; using CPU fallback");
                    None
                }
            })
            .clone()
    }

    fn init() -> Result<Self, String> {
        // 1. Probe Vulkan (preferred) then GLES and reject software CPU adapters (e.g. llvmpipe
        //    in headless CI/VMs) BEFORE initializing `tract-wgpu`'s global context so software
        //    rasterizers are never installed process-wide.
        let probe_backend = |backends: wgpu::Backends| {
            let mut desc = wgpu::InstanceDescriptor::new_without_display_handle();
            desc.backends = backends;
            let instance = wgpu::Instance::new(desc);
            pollster_block(instance.request_adapter(&wgpu::RequestAdapterOptions {
                power_preference: wgpu::PowerPreference::HighPerformance,
                compatible_surface: None,
                force_fallback_adapter: false,
                apply_limit_buckets: false,
            }))
            .ok()
            .map(|a| a.get_info())
        };
        let info = probe_backend(wgpu::Backends::VULKAN)
            .or_else(|| probe_backend(wgpu::Backends::GL))
            .ok_or_else(|| "no GPU compute adapter (Vulkan or GLES)".to_string())?;
        if info.device_type == wgpu::DeviceType::Cpu {
            return Err(format!(
                "refusing software GPU adapter '{}' (CPU fallback is faster)",
                info.name
            ));
        }
        let adapter_name = format!("{} ({:?})", info.name, info.backend);

        // 2. Initialize tract-wgpu's unified GPU context and verify device compute limits
        //    before compiling shaders/bind-groups so GLES 3.1 / downlevel GPUs fall back cleanly
        //    to CPU instead of panicking inside wgpu validation.
        let tract_ctx = tract_wgpu::try_wgpu_context()
            .map_err(|e| format!("tract-wgpu context init failed: {e}"))?;
        let device = tract_ctx.device().clone();
        let queue = tract_ctx.queue().clone();
        let limits = device.limits();
        if limits.max_storage_buffers_per_shader_stage < 8
            || limits.max_compute_invocations_per_workgroup < 256
            || limits.max_compute_workgroup_size_x < 16
            || limits.max_compute_workgroup_size_y < 16
        {
            return Err(format!(
                "GPU adapter '{}' compute limits below minimum (storage_buffers={}, workgroup_invocations={}, wg={}x{})",
                adapter_name,
                limits.max_storage_buffers_per_shader_stage,
                limits.max_compute_invocations_per_workgroup,
                limits.max_compute_workgroup_size_x,
                limits.max_compute_workgroup_size_y,
            ));
        }

        let entry = |binding: u32, ty: wgpu::BufferBindingType| wgpu::BindGroupLayoutEntry {
            binding,
            visibility: wgpu::ShaderStages::COMPUTE,
            ty: wgpu::BindingType::Buffer {
                ty,
                has_dynamic_offset: false,
                min_binding_size: None,
            },
            count: None,
        };
        let storage_ro = wgpu::BufferBindingType::Storage { read_only: true };
        let storage_rw = wgpu::BufferBindingType::Storage { read_only: false };

        // Ingest pipeline (only 2 storage buffers: src_rgba RO + model_input RW)
        let ingest_shader = device.create_shader_module(wgpu::ShaderModuleDescriptor {
            label: Some("conflux-effects-ingest-wgsl"),
            source: wgpu::ShaderSource::Wgsl(INGEST_WGSL.into()),
        });
        let ingest_bgl = device.create_bind_group_layout(&wgpu::BindGroupLayoutDescriptor {
            label: Some("conflux-ingest-bgl"),
            entries: &[
                entry(0, wgpu::BufferBindingType::Uniform),
                entry(1, storage_ro),
                entry(2, storage_rw),
            ],
        });
        let ingest_pl = device.create_pipeline_layout(&wgpu::PipelineLayoutDescriptor {
            label: Some("conflux-ingest-pl"),
            bind_group_layouts: &[Some(&ingest_bgl)],
            immediate_size: 0,
        });
        let ingest_pipeline = device.create_compute_pipeline(&wgpu::ComputePipelineDescriptor {
            label: Some("ingest_rgba"),
            layout: Some(&ingest_pl),
            module: &ingest_shader,
            entry_point: Some("ingest_rgba"),
            compilation_options: Default::default(),
            cache: None,
        });

        // GPU-native BT.601 I420 <-> RGBA8 pipelines (only 2 storage buffers)
        let yuv_shader = device.create_shader_module(wgpu::ShaderModuleDescriptor {
            label: Some("conflux-effects-yuv-wgsl"),
            source: wgpu::ShaderSource::Wgsl(YUV_WGSL.into()),
        });
        let yuv_bgl = device.create_bind_group_layout(&wgpu::BindGroupLayoutDescriptor {
            label: Some("conflux-yuv-bgl"),
            entries: &[
                entry(0, wgpu::BufferBindingType::Uniform),
                entry(1, storage_ro),
                entry(2, storage_rw),
            ],
        });
        let yuv_pl = device.create_pipeline_layout(&wgpu::PipelineLayoutDescriptor {
            label: Some("conflux-yuv-pl"),
            bind_group_layouts: &[Some(&yuv_bgl)],
            immediate_size: 0,
        });
        let make_yuv = |entry_point: &str| {
            device.create_compute_pipeline(&wgpu::ComputePipelineDescriptor {
                label: Some(entry_point),
                layout: Some(&yuv_pl),
                module: &yuv_shader,
                entry_point: Some(entry_point),
                compilation_options: Default::default(),
                cache: None,
            })
        };

        // Post-processing pipelines (6 + 2 = 8 storage buffers, within WebGPU base limit)
        let post_shader = device.create_shader_module(wgpu::ShaderModuleDescriptor {
            label: Some("conflux-effects-wgsl"),
            source: wgpu::ShaderSource::Wgsl(SHADER_WGSL.into()),
        });
        let post_bgl0 = device.create_bind_group_layout(&wgpu::BindGroupLayoutDescriptor {
            label: Some("conflux-effects-bgl0"),
            entries: &[
                entry(0, wgpu::BufferBindingType::Uniform),
                entry(1, storage_ro),
                entry(2, storage_rw),
                entry(3, storage_rw),
                entry(4, storage_rw),
                entry(5, storage_rw),
                entry(6, storage_rw),
            ],
        });
        let post_bgl1 = device.create_bind_group_layout(&wgpu::BindGroupLayoutDescriptor {
            label: Some("conflux-effects-bgl1"),
            entries: &[entry(0, storage_ro), entry(1, storage_ro)],
        });
        let post_pl = device.create_pipeline_layout(&wgpu::PipelineLayoutDescriptor {
            label: Some("conflux-effects-pl"),
            bind_group_layouts: &[Some(&post_bgl0), Some(&post_bgl1)],
            immediate_size: 0,
        });
        let make_post = |entry_point: &str| {
            device.create_compute_pipeline(&wgpu::ComputePipelineDescriptor {
                label: Some(entry_point),
                layout: Some(&post_pl),
                module: &post_shader,
                entry_point: Some(entry_point),
                compilation_options: Default::default(),
                cache: None,
            })
        };

        Ok(Self {
            ema_pipeline: make_post("ema_mask"),
            refine_h_pipeline: make_post("refine_mask_h"),
            refine_v_pipeline: make_post("refine_mask_v"),
            blur_h_pipeline: make_post("masked_blur_h"),
            blur_v_pipeline: make_post("masked_blur_v"),
            composite_pipeline: make_post("composite"),
            ingest_bgl,
            ingest_pipeline,
            yuv_bgl,
            i420_to_rgba_pipeline: make_yuv("i420_to_rgba"),
            rgba_to_i420_y_pipeline: make_yuv("rgba_to_i420_y"),
            rgba_to_i420_uv_pipeline: make_yuv("rgba_to_i420_uv"),
            post_bgl0,
            post_bgl1,
            device,
            queue,
            adapter_name,
        })
    }
}

/// Minimal single-future executor without pulling in another crate (`pollster`).
fn pollster_block<F: std::future::Future>(fut: F) -> F::Output {
    use std::task::{Context, Poll, Wake, Waker};
    struct ThreadWaker(std::thread::Thread);
    impl Wake for ThreadWaker {
        fn wake(self: Arc<Self>) {
            self.0.unpark();
        }
    }
    let waker = Waker::from(Arc::new(ThreadWaker(std::thread::current())));
    let mut cx = Context::from_waker(&waker);
    let mut fut = std::pin::pin!(fut);
    loop {
        match fut.as_mut().poll(&mut cx) {
            Poll::Ready(v) => return v,
            Poll::Pending => std::thread::park(),
        }
    }
}

struct GpuBuffers {
    width: usize,
    height: usize,
    mask_w: usize,
    mask_h: usize,
    last_bg_version: Option<u64>,
    ema_primed: bool,
    ingest_params_buf: wgpu::Buffer,
    _yuv_params_buf: wgpu::Buffer,
    params_buf: wgpu::Buffer,
    src_buf: wgpu::Buffer,
    i420_buf: wgpu::Buffer,
    _coarse_mask_buf: wgpu::Buffer,
    refined_mask_buf: wgpu::Buffer,
    _blur_tmp_buf: wgpu::Buffer,
    bg_buf: wgpu::Buffer,
    out_buf: wgpu::Buffer,
    dummy_buf: wgpu::Buffer,
    readback_buf: wgpu::Buffer,
    i420_readback_buf: wgpu::Buffer,
    mask_readback_buf: wgpu::Buffer,
    post_bg0: wgpu::BindGroup,
    i420_in_bg: wgpu::BindGroup,
    i420_out_bg: wgpu::BindGroup,
    ingest_slots: [Option<(bool, bool, DeviceTensor, wgpu::BindGroup)>; 2],
}

/// Per-pipeline Vulkan compute processor holding cached frame-sized GPU buffers.
pub(super) struct GpuEffectEngine {
    ctx: Arc<SharedGpuContext>,
    bufs: Option<GpuBuffers>,
}

/// Parameters for one zero-readback GPU post-processing frame pass.
pub(super) struct GpuZeroCopyRequest<'a> {
    pub(super) width: usize,
    pub(super) height: usize,
    pub(super) mask_w: usize,
    pub(super) mask_h: usize,
    pub(super) raw_mask_buf: &'a wgpu::Buffer,
    pub(super) raw_fgr_buf: Option<&'a wgpu::Buffer>,
    pub(super) raw_is_f16: bool,
    pub(super) raw_is_two_ch: bool,
    pub(super) raw_is_planar_two_ch: bool,
    pub(super) apply_ema: bool,
    pub(super) refine_radius: u32,
    pub(super) lo: f32,
    pub(super) hi: f32,
    pub(super) sigma_color: f32,
    pub(super) blur_radius: Option<u32>,
    pub(super) replacement_bg_rgba: Option<&'a [u8]>,
    pub(super) bg_version: u64,
    pub(super) is_i420: bool,
}

impl GpuEffectEngine {
    /// Tries to bind the shared unified Vulkan GPU compute backend. Returns `None` when
    /// `--no-hw-accel` is set or no hardware Vulkan adapter is available.
    pub(super) fn try_new() -> Option<Self> {
        SharedGpuContext::get().map(|ctx| Self { ctx, bufs: None })
    }

    /// Human-readable active Vulkan adapter name (for Settings / Diagnostics HUD).
    pub(super) fn active_adapter_name() -> Option<String> {
        SharedGpuContext::get().map(|c| c.adapter_name.clone())
    }

    pub(super) fn release_buffers(&mut self) {
        self.bufs = None;
    }

    pub(super) fn reset_ema(&mut self) {
        if let Some(ref mut b) = self.bufs {
            b.ema_primed = false;
        }
    }

    fn ensure_buffers(&mut self, width: usize, height: usize, mask_w: usize, mask_h: usize) {
        let needs = self.bufs.as_ref().is_none_or(|b| {
            b.width != width || b.height != height || b.mask_w != mask_w || b.mask_h != mask_h
        });
        if !needs {
            return;
        }
        let dev = &self.ctx.device;
        let frame_bytes = (width * height * 4).max(16) as u64;
        let i420_bytes = (((width * height * 3) / 2).max(16) as u64).next_multiple_of(4);
        let mask_bytes = (mask_w * mask_h * 4).max(16) as u64;
        let blur_w = width.div_ceil(2);
        let blur_h = height.div_ceil(2);
        let blur_tmp_bytes = (blur_w * blur_h * 16).max(16) as u64;

        let mk = |label: &str, size: u64, usage: wgpu::BufferUsages| {
            dev.create_buffer(&wgpu::BufferDescriptor {
                label: Some(label),
                size,
                usage,
                mapped_at_creation: false,
            })
        };

        let ingest_params_buf = mk(
            "ingest_params",
            std::mem::size_of::<IngestParams>() as u64,
            wgpu::BufferUsages::UNIFORM | wgpu::BufferUsages::COPY_DST,
        );
        let yuv_params_buf = mk(
            "yuv_params",
            std::mem::size_of::<YuvParams>() as u64,
            wgpu::BufferUsages::UNIFORM | wgpu::BufferUsages::COPY_DST,
        );
        let params_buf = mk(
            "params",
            std::mem::size_of::<GpuParams>() as u64,
            wgpu::BufferUsages::UNIFORM | wgpu::BufferUsages::COPY_DST,
        );
        let src_buf = mk(
            "src_rgba",
            frame_bytes,
            wgpu::BufferUsages::STORAGE | wgpu::BufferUsages::COPY_DST,
        );
        let i420_buf = mk(
            "i420_io",
            i420_bytes,
            wgpu::BufferUsages::STORAGE
                | wgpu::BufferUsages::COPY_DST
                | wgpu::BufferUsages::COPY_SRC,
        );
        let coarse_mask_buf = mk("coarse_mask", mask_bytes, wgpu::BufferUsages::STORAGE);
        let refined_mask_buf = mk(
            "refined_mask",
            frame_bytes,
            wgpu::BufferUsages::STORAGE | wgpu::BufferUsages::COPY_SRC,
        );
        let blur_tmp_buf = mk("blur_tmp_half", blur_tmp_bytes, wgpu::BufferUsages::STORAGE);
        let bg_buf = mk(
            "bg_rgba",
            frame_bytes,
            wgpu::BufferUsages::STORAGE | wgpu::BufferUsages::COPY_DST,
        );
        let out_buf = mk(
            "out_rgba",
            frame_bytes,
            wgpu::BufferUsages::STORAGE | wgpu::BufferUsages::COPY_SRC,
        );
        let dummy_buf = mk("dummy_ro", 16, wgpu::BufferUsages::STORAGE);
        let readback_buf = mk(
            "readback_rgba",
            frame_bytes,
            wgpu::BufferUsages::MAP_READ | wgpu::BufferUsages::COPY_DST,
        );
        let i420_readback_buf = mk(
            "readback_i420",
            i420_bytes,
            wgpu::BufferUsages::MAP_READ | wgpu::BufferUsages::COPY_DST,
        );
        let mask_readback_buf = mk(
            "readback_mask",
            frame_bytes,
            wgpu::BufferUsages::MAP_READ | wgpu::BufferUsages::COPY_DST,
        );

        let yuv_params = YuvParams {
            width: width as u32,
            height: height as u32,
            _pad0: 0,
            _pad1: 0,
        };
        self.ctx
            .queue
            .write_buffer(&yuv_params_buf, 0, bytemuck::bytes_of(&yuv_params));

        let i420_in_bg = dev.create_bind_group(&wgpu::BindGroupDescriptor {
            label: Some("conflux-i420-in-bg"),
            layout: &self.ctx.yuv_bgl,
            entries: &[
                wgpu::BindGroupEntry {
                    binding: 0,
                    resource: yuv_params_buf.as_entire_binding(),
                },
                wgpu::BindGroupEntry {
                    binding: 1,
                    resource: i420_buf.as_entire_binding(),
                },
                wgpu::BindGroupEntry {
                    binding: 2,
                    resource: src_buf.as_entire_binding(),
                },
            ],
        });
        let i420_out_bg = dev.create_bind_group(&wgpu::BindGroupDescriptor {
            label: Some("conflux-i420-out-bg"),
            layout: &self.ctx.yuv_bgl,
            entries: &[
                wgpu::BindGroupEntry {
                    binding: 0,
                    resource: yuv_params_buf.as_entire_binding(),
                },
                wgpu::BindGroupEntry {
                    binding: 1,
                    resource: out_buf.as_entire_binding(),
                },
                wgpu::BindGroupEntry {
                    binding: 2,
                    resource: i420_buf.as_entire_binding(),
                },
            ],
        });

        let post_bg0 = dev.create_bind_group(&wgpu::BindGroupDescriptor {
            label: Some("conflux-effects-bg0"),
            layout: &self.ctx.post_bgl0,
            entries: &[
                wgpu::BindGroupEntry {
                    binding: 0,
                    resource: params_buf.as_entire_binding(),
                },
                wgpu::BindGroupEntry {
                    binding: 1,
                    resource: src_buf.as_entire_binding(),
                },
                wgpu::BindGroupEntry {
                    binding: 2,
                    resource: coarse_mask_buf.as_entire_binding(),
                },
                wgpu::BindGroupEntry {
                    binding: 3,
                    resource: refined_mask_buf.as_entire_binding(),
                },
                wgpu::BindGroupEntry {
                    binding: 4,
                    resource: blur_tmp_buf.as_entire_binding(),
                },
                wgpu::BindGroupEntry {
                    binding: 5,
                    resource: bg_buf.as_entire_binding(),
                },
                wgpu::BindGroupEntry {
                    binding: 6,
                    resource: out_buf.as_entire_binding(),
                },
            ],
        });

        self.bufs = Some(GpuBuffers {
            width,
            height,
            mask_w,
            mask_h,
            last_bg_version: None,
            ema_primed: false,
            ingest_params_buf,
            _yuv_params_buf: yuv_params_buf,
            params_buf,
            src_buf,
            i420_buf,
            _coarse_mask_buf: coarse_mask_buf,
            refined_mask_buf,
            _blur_tmp_buf: blur_tmp_buf,
            bg_buf,
            out_buf,
            dummy_buf,
            readback_buf,
            i420_readback_buf,
            mask_readback_buf,
            post_bg0,
            i420_in_bg,
            i420_out_bg,
            ingest_slots: [None, None],
        });
    }

    /// Uploads the incoming frame (`RGBA8` or compact `I420` — 2.67× smaller!) **once** and runs
    /// lightweight WGSL compute passes (optional `i420_to_rgba` + `ingest_rgba`) directly into a
    /// cached ping-pong `slot` (`0` or `1`) GPU-resident `tract-wgpu` `DeviceTensor` (zero CPU
    /// downsample, zero `Vec<f16>` alloc, and zero data race with the async segmentation worker!).
    #[allow(clippy::too_many_arguments)]
    pub(super) fn upload_and_ingest_tensor(
        &mut self,
        slot: usize,
        frame_bytes_in: &[u8],
        width: usize,
        height: usize,
        mask_w: usize,
        mask_h: usize,
        is_nchw: bool,
        is_f16: bool,
        norm_neg1_1: bool,
        is_i420: bool,
        alloc_tensor: impl FnOnce(DatumType, [usize; 4]) -> Option<DeviceTensor>,
    ) -> Option<Tensor> {
        let required_bytes = if is_i420 {
            if !width.is_multiple_of(8) || !height.is_multiple_of(2) {
                return None;
            }
            (width * height * 3) / 2
        } else {
            width * height * 4
        };
        if frame_bytes_in.len() < required_bytes
            || mask_w == 0
            || !mask_w.is_multiple_of(2)
            || mask_h == 0
        {
            return None;
        }
        self.ensure_buffers(width, height, mask_w, mask_h);
        let bufs = self.bufs.as_mut()?;
        let slot_idx = slot & 1;

        let cache_hit = bufs.ingest_slots[slot_idx]
            .as_ref()
            .is_some_and(|(nchw, f16, _, _)| *nchw == is_nchw && *f16 == is_f16);
        if !cache_hit {
            let dt = if is_f16 {
                DatumType::F16
            } else {
                DatumType::F32
            };
            let shape: [usize; 4] = if is_nchw {
                [1, 3, mask_h, mask_w]
            } else {
                [1, mask_h, mask_w, 3]
            };
            let dev_tensor = alloc_tensor(dt, shape)?;
            let wgpu_buf = dev_tensor
                .device_buffer()
                .downcast_ref::<tract_wgpu::WgpuBuffer>()?;
            let ingest_bg = self
                .ctx
                .device
                .create_bind_group(&wgpu::BindGroupDescriptor {
                    label: Some("conflux-ingest-bg"),
                    layout: &self.ctx.ingest_bgl,
                    entries: &[
                        wgpu::BindGroupEntry {
                            binding: 0,
                            resource: bufs.ingest_params_buf.as_entire_binding(),
                        },
                        wgpu::BindGroupEntry {
                            binding: 1,
                            resource: bufs.src_buf.as_entire_binding(),
                        },
                        wgpu::BindGroupEntry {
                            binding: 2,
                            resource: wgpu_buf.inner.as_entire_binding(),
                        },
                    ],
                });
            bufs.ingest_slots[slot_idx] = Some((is_nchw, is_f16, dev_tensor, ingest_bg));
        }

        let (_, _, dev_tensor, ingest_bg) = bufs.ingest_slots[slot_idx].as_ref()?;
        let flags = u32::from(is_f16) | (u32::from(is_nchw) << 4) | (u32::from(norm_neg1_1) << 5);
        let ip = IngestParams {
            width: width as u32,
            height: height as u32,
            mask_w: mask_w as u32,
            mask_h: mask_h as u32,
            flags,
            _pad0: 0,
            _pad1: 0,
            _pad2: 0,
        };
        let q = &self.ctx.queue;
        if is_i420 {
            q.write_buffer(&bufs.i420_buf, 0, &frame_bytes_in[..required_bytes]);
        } else {
            q.write_buffer(&bufs.src_buf, 0, &frame_bytes_in[..required_bytes]);
        }
        q.write_buffer(&bufs.ingest_params_buf, 0, bytemuck::bytes_of(&ip));

        let mut enc = self
            .ctx
            .device
            .create_command_encoder(&wgpu::CommandEncoderDescriptor {
                label: Some("conflux-ingest-enc"),
            });
        {
            let mut pass = enc.begin_compute_pass(&wgpu::ComputePassDescriptor {
                label: Some("conflux-ingest-pass"),
                timestamp_writes: None,
            });
            if is_i420 {
                pass.set_pipeline(&self.ctx.i420_to_rgba_pipeline);
                pass.set_bind_group(0, &bufs.i420_in_bg, &[]);
                pass.dispatch_workgroups(
                    (width as u32).div_ceil(16),
                    (height as u32).div_ceil(16),
                    1,
                );
            }
            pass.set_pipeline(&self.ctx.ingest_pipeline);
            pass.set_bind_group(0, ingest_bg, &[]);
            pass.dispatch_workgroups(
                ((mask_w / 2) as u32).div_ceil(16),
                (mask_h as u32).div_ceil(16),
                1,
            );
        }
        q.submit(Some(enc.finish()));

        // Hand the GPU-resident DeviceTensor directly to tract-wgpu (DeviceSync::ToDevice takes
        // it immediately with zero copies and zero intermediate queue.synchronize() stalls!).
        Some(dev_tensor.clone().into_tensor())
    }

    /// Runs zero-readback GPU post-processing directly over `tract-wgpu`'s VRAM output buffers
    /// (`raw_mask_buf` + optional `raw_fgr_buf`), writing the final processed frame into `out_frame`
    /// (`RGBA8` or compact `I420`) with a single GPU->CPU readback.
    pub(super) fn process_gpu_outputs(
        &mut self,
        out_frame: &mut [u8],
        req: &GpuZeroCopyRequest<'_>,
        mut mask_out: Option<&mut Vec<f32>>,
    ) -> bool {
        let frame_bytes = req.width * req.height * 4;
        let out_bytes = if req.is_i420 {
            if !req.width.is_multiple_of(8) || !req.height.is_multiple_of(2) {
                return false;
            }
            (req.width * req.height * 3) / 2
        } else {
            frame_bytes
        };
        if out_frame.len() < out_bytes {
            return false;
        }
        self.ensure_buffers(req.width, req.height, req.mask_w, req.mask_h);
        let Some(bufs) = self.bufs.as_mut() else {
            return false;
        };

        let blur_w = req.width.div_ceil(2) as u32;
        let blur_h = req.height.div_ceil(2) as u32;
        let half_blur_r = req.blur_radius.map_or(0, |r| r.div_ceil(2).max(2));
        let has_prev = bufs.ema_primed;
        // RVM direct-mask fusion: when EMA and bilateral refinement are both off (and no test mask
        // readback is requested), blur & composite read `raw_model_mask` directly via bilinear F16/F32
        // sampling, skipping both `ema_mask` and `refine_mask_h` passes completely!
        let is_rvm_direct = !req.apply_ema && req.refine_radius == 0 && mask_out.is_none();
        let flags = u32::from(req.raw_is_f16)
            | (u32::from(req.raw_is_two_ch) << 1)
            | (u32::from(req.apply_ema) << 2)
            | (u32::from(has_prev) << 3)
            | (u32::from(is_rvm_direct) << 5)
            | (u32::from(req.raw_is_planar_two_ch) << 6);

        let params = GpuParams {
            width: req.width as u32,
            height: req.height as u32,
            mask_w: req.mask_w as u32,
            mask_h: req.mask_h as u32,
            radius: req.refine_radius,
            blur_radius: half_blur_r,
            is_blur: u32::from(req.blur_radius.is_some()),
            has_decontam_fg: u32::from(req.raw_fgr_buf.is_some()),
            lo: req.lo,
            hi: req.hi,
            sigma_color: req.sigma_color,
            blur_w,
            blur_h,
            flags,
            _pad0: 0,
            _pad1: 0,
        };

        let q = &self.ctx.queue;
        q.write_buffer(&bufs.params_buf, 0, bytemuck::bytes_of(&params));
        if let Some(bg) = req.replacement_bg_rgba
            && bg.len() >= frame_bytes
            && bufs.last_bg_version != Some(req.bg_version)
        {
            q.write_buffer(&bufs.bg_buf, 0, &bg[..frame_bytes]);
            bufs.last_bg_version = Some(req.bg_version);
        } else if req.blur_radius.is_some() {
            bufs.last_bg_version = None;
        }

        let post_bg1 = self
            .ctx
            .device
            .create_bind_group(&wgpu::BindGroupDescriptor {
                label: Some("conflux-effects-bg1"),
                layout: &self.ctx.post_bgl1,
                entries: &[
                    wgpu::BindGroupEntry {
                        binding: 0,
                        resource: req.raw_mask_buf.as_entire_binding(),
                    },
                    wgpu::BindGroupEntry {
                        binding: 1,
                        resource: req
                            .raw_fgr_buf
                            .unwrap_or(&bufs.dummy_buf)
                            .as_entire_binding(),
                    },
                ],
            });

        let mask_wg_x = (req.mask_w as u32).div_ceil(16);
        let mask_wg_y = (req.mask_h as u32).div_ceil(16);
        let wg_x = (req.width as u32).div_ceil(16);
        let wg_y = (req.height as u32).div_ceil(16);
        let blur_wg_x = blur_w.div_ceil(16);
        let blur_wg_y = blur_h.div_ceil(16);

        let mut encoder = self
            .ctx
            .device
            .create_command_encoder(&wgpu::CommandEncoderDescriptor {
                label: Some("conflux-effects-enc"),
            });
        {
            let mut pass = encoder.begin_compute_pass(&wgpu::ComputePassDescriptor {
                label: Some("conflux-effects-pass"),
                timestamp_writes: None,
            });
            pass.set_bind_group(0, &bufs.post_bg0, &[]);
            pass.set_bind_group(1, &post_bg1, &[]);

            if !is_rvm_direct {
                pass.set_pipeline(&self.ctx.ema_pipeline);
                pass.dispatch_workgroups(mask_wg_x, mask_wg_y, 1);

                pass.set_pipeline(&self.ctx.refine_h_pipeline);
                pass.dispatch_workgroups(wg_x, wg_y, 1);
                if req.refine_radius > 0 {
                    pass.set_pipeline(&self.ctx.refine_v_pipeline);
                    pass.dispatch_workgroups(wg_x, wg_y, 1);
                }
            }

            if req.blur_radius.is_some() {
                pass.set_pipeline(&self.ctx.blur_h_pipeline);
                pass.dispatch_workgroups(blur_wg_x, blur_wg_y, 1);
                pass.set_pipeline(&self.ctx.blur_v_pipeline);
                pass.dispatch_workgroups(blur_wg_x, blur_wg_y, 1);
            }

            pass.set_pipeline(&self.ctx.composite_pipeline);
            pass.dispatch_workgroups(wg_x, wg_y, 1);

            if req.is_i420 {
                pass.set_bind_group(0, &bufs.i420_out_bg, &[]);
                pass.set_pipeline(&self.ctx.rgba_to_i420_y_pipeline);
                pass.dispatch_workgroups(((req.width / 4) as u32).div_ceil(16), wg_y, 1);
                pass.set_pipeline(&self.ctx.rgba_to_i420_uv_pipeline);
                pass.dispatch_workgroups(
                    ((req.width / 8) as u32).div_ceil(16),
                    ((req.height / 2) as u32).div_ceil(16),
                    1,
                );
            }
        }

        let target_readback = if req.is_i420 {
            encoder.copy_buffer_to_buffer(
                &bufs.i420_buf,
                0,
                &bufs.i420_readback_buf,
                0,
                out_bytes as u64,
            );
            &bufs.i420_readback_buf
        } else {
            encoder.copy_buffer_to_buffer(
                &bufs.out_buf,
                0,
                &bufs.readback_buf,
                0,
                out_bytes as u64,
            );
            &bufs.readback_buf
        };
        if mask_out.is_some() {
            encoder.copy_buffer_to_buffer(
                &bufs.refined_mask_buf,
                0,
                &bufs.mask_readback_buf,
                0,
                frame_bytes as u64,
            );
        }
        q.submit(Some(encoder.finish()));
        bufs.ema_primed = req.apply_ema;

        let slice = target_readback.slice(..out_bytes as u64);
        let (tx, rx) = std::sync::mpsc::channel();
        slice.map_async(wgpu::MapMode::Read, move |res| {
            let _ = tx.send(res);
        });
        let mask_rx = mask_out.as_ref().map(|_| {
            let ms = bufs.mask_readback_buf.slice(..frame_bytes as u64);
            let (mtx, mrx) = std::sync::mpsc::channel();
            ms.map_async(wgpu::MapMode::Read, move |res| {
                let _ = mtx.send(res);
            });
            mrx
        });
        let poll_res = self.ctx.device.poll(wgpu::PollType::Wait {
            submission_index: None,
            timeout: Some(std::time::Duration::from_millis(500)),
        });
        let ok = poll_res.is_ok()
            && rx
                .recv_timeout(std::time::Duration::from_millis(500))
                .ok()
                .and_then(Result::ok)
                .is_some();
        let mut copied_ok = false;
        if ok && let Ok(mapped) = slice.get_mapped_range() {
            out_frame[..out_bytes].copy_from_slice(&mapped);
            copied_ok = true;
        } else if !ok {
            warn!("GPU effects readback timed out or device lost; falling back to CPU frame");
        }
        target_readback.unmap();

        if let (Some(mout), Some(mrx)) = (mask_out.as_mut(), mask_rx) {
            if ok
                && mrx
                    .recv_timeout(std::time::Duration::from_millis(200))
                    .ok()
                    .and_then(Result::ok)
                    .is_some()
                && let Ok(mapped) = bufs
                    .mask_readback_buf
                    .slice(..frame_bytes as u64)
                    .get_mapped_range()
            {
                let floats: &[f32] = bytemuck::cast_slice(&mapped);
                mout.resize(req.width * req.height, 0.0);
                mout.copy_from_slice(&floats[..req.width * req.height]);
            }
            bufs.mask_readback_buf.unmap();
        }
        copied_ok
    }
}
