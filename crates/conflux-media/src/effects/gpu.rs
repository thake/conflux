//! `wgpu` / Vulkan GPU compute engine for webcam virtual background post-processing:
//! chroma-aware RGB Joint Bilateral mask refinement, halo-free mask-weighted Gaussian blur,
//! and alpha compositing (with optional RVM foreground color decontamination).
//!
//! Strictly respects [`crate::hwaccel::is_hw_accel_enabled`] (`--no-hw-accel` / Settings toggle):
//! when hardware acceleration is disabled or no Vulkan GPU is available, returns `None` so
//! [`super::BackgroundProcessor`] seamlessly falls back to the optimized CPU path.

use bytemuck::{Pod, Zeroable};
use std::sync::{Arc, OnceLock};
use tracing::{info, warn};

const SHADER_WGSL: &str = include_str!("shaders.wgsl");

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
    _pad: f32,
}

/// Process-wide shared Vulkan compute device & compiled pipelines.
struct SharedGpuContext {
    device: wgpu::Device,
    queue: wgpu::Queue,
    adapter_name: String,
    bind_group_layout: wgpu::BindGroupLayout,
    refine_pipeline: wgpu::ComputePipeline,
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
                        "Initialized wgpu/Vulkan compute backend for virtual background effects"
                    );
                    Some(Arc::new(ctx))
                }
                Err(e) => {
                    warn!(error = %e, "wgpu/Vulkan compute unavailable for effects; using CPU fallback");
                    None
                }
            })
            .clone()
    }

    fn init() -> Result<Self, String> {
        let mut desc = wgpu::InstanceDescriptor::new_without_display_handle();
        desc.backends = wgpu::Backends::VULKAN;
        let instance = wgpu::Instance::new(desc);
        let adapter = pollster_block(instance.request_adapter(&wgpu::RequestAdapterOptions {
            power_preference: wgpu::PowerPreference::LowPower,
            compatible_surface: None,
            force_fallback_adapter: false,
            apply_limit_buckets: false,
        }))
        .map_err(|e| format!("no Vulkan adapter: {e}"))?;

        let info = adapter.get_info();
        if info.device_type == wgpu::DeviceType::Cpu {
            return Err(format!(
                "refusing software Vulkan adapter '{}' (CPU fallback is faster)",
                info.name
            ));
        }
        let adapter_name = format!("{} ({:?})", info.name, info.backend);

        let (device, queue) = pollster_block(adapter.request_device(&wgpu::DeviceDescriptor {
            label: Some("conflux-effects-vulkan"),
            required_features: wgpu::Features::empty(),
            required_limits: wgpu::Limits::default().using_resolution(adapter.limits()),
            ..Default::default()
        }))
        .map_err(|e| format!("request_device failed: {e}"))?;

        let shader = device.create_shader_module(wgpu::ShaderModuleDescriptor {
            label: Some("conflux-effects-wgsl"),
            source: wgpu::ShaderSource::Wgsl(SHADER_WGSL.into()),
        });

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
        let bind_group_layout = device.create_bind_group_layout(&wgpu::BindGroupLayoutDescriptor {
            label: Some("conflux-effects-bgl"),
            entries: &[
                entry(0, wgpu::BufferBindingType::Uniform),
                entry(1, storage_ro),
                entry(2, storage_ro),
                entry(3, storage_rw),
                entry(4, storage_rw),
                entry(5, storage_rw),
                entry(6, storage_rw),
                entry(7, storage_ro),
            ],
        });

        let pipeline_layout = device.create_pipeline_layout(&wgpu::PipelineLayoutDescriptor {
            label: Some("conflux-effects-pl"),
            bind_group_layouts: &[Some(&bind_group_layout)],
            immediate_size: 0,
        });

        let make_pipeline = |entry_point: &str| {
            device.create_compute_pipeline(&wgpu::ComputePipelineDescriptor {
                label: Some(entry_point),
                layout: Some(&pipeline_layout),
                module: &shader,
                entry_point: Some(entry_point),
                compilation_options: Default::default(),
                cache: None,
            })
        };

        Ok(Self {
            refine_pipeline: make_pipeline("refine_mask"),
            blur_h_pipeline: make_pipeline("masked_blur_h"),
            blur_v_pipeline: make_pipeline("masked_blur_v"),
            composite_pipeline: make_pipeline("composite"),
            device,
            queue,
            adapter_name,
            bind_group_layout,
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
    params_buf: wgpu::Buffer,
    src_buf: wgpu::Buffer,
    coarse_mask_buf: wgpu::Buffer,
    refined_mask_buf: wgpu::Buffer,
    _blur_tmp_buf: wgpu::Buffer,
    bg_buf: wgpu::Buffer,
    out_buf: wgpu::Buffer,
    decontam_buf: wgpu::Buffer,
    readback_buf: wgpu::Buffer,
    mask_readback_buf: wgpu::Buffer,
    bind_group: wgpu::BindGroup,
}

/// Per-pipeline Vulkan compute processor holding cached frame-sized GPU buffers.
pub(super) struct GpuEffectEngine {
    ctx: Arc<SharedGpuContext>,
    bufs: Option<GpuBuffers>,
}

/// Parameters for one GPU post-processing frame pass.
pub(super) struct GpuFrameRequest<'a> {
    pub(super) width: usize,
    pub(super) height: usize,
    pub(super) mask_w: usize,
    pub(super) mask_h: usize,
    pub(super) coarse_mask: &'a [f32],
    pub(super) decontam_fg_rgba: Option<&'a [u8]>,
    pub(super) refine_radius: u32,
    pub(super) lo: f32,
    pub(super) hi: f32,
    pub(super) sigma_color: f32,
    pub(super) blur_radius: Option<u32>,
    pub(super) replacement_bg_rgba: Option<&'a [u8]>,
    pub(super) bg_version: u64,
}

impl GpuEffectEngine {
    /// Tries to bind the shared Vulkan GPU compute backend. Returns `None` when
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

    fn ensure_buffers(&mut self, width: usize, height: usize, mask_w: usize, mask_h: usize) {
        let needs = self.bufs.as_ref().is_none_or(|b| {
            b.width != width || b.height != height || b.mask_w != mask_w || b.mask_h != mask_h
        });
        if !needs {
            return;
        }
        let dev = &self.ctx.device;
        let frame_bytes = (width * height * 4).max(16) as u64;
        let mask_bytes = (mask_w * mask_h * 4).max(16) as u64;
        let blur_tmp_bytes = (width * height * 16).max(16) as u64;

        let mk = |label: &str, size: u64, usage: wgpu::BufferUsages| {
            dev.create_buffer(&wgpu::BufferDescriptor {
                label: Some(label),
                size,
                usage,
                mapped_at_creation: false,
            })
        };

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
        let coarse_mask_buf = mk(
            "coarse_mask",
            mask_bytes,
            wgpu::BufferUsages::STORAGE | wgpu::BufferUsages::COPY_DST,
        );
        let refined_mask_buf = mk(
            "refined_mask",
            frame_bytes,
            wgpu::BufferUsages::STORAGE | wgpu::BufferUsages::COPY_SRC,
        );
        let blur_tmp_buf = mk("blur_tmp", blur_tmp_bytes, wgpu::BufferUsages::STORAGE);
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
        let decontam_buf = mk(
            "decontam_fg",
            mask_bytes,
            wgpu::BufferUsages::STORAGE | wgpu::BufferUsages::COPY_DST,
        );
        let readback_buf = mk(
            "readback_rgba",
            frame_bytes,
            wgpu::BufferUsages::MAP_READ | wgpu::BufferUsages::COPY_DST,
        );
        let mask_readback_buf = mk(
            "readback_mask",
            frame_bytes,
            wgpu::BufferUsages::MAP_READ | wgpu::BufferUsages::COPY_DST,
        );

        let bind_group = dev.create_bind_group(&wgpu::BindGroupDescriptor {
            label: Some("conflux-effects-bg"),
            layout: &self.ctx.bind_group_layout,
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
                wgpu::BindGroupEntry {
                    binding: 7,
                    resource: decontam_buf.as_entire_binding(),
                },
            ],
        });

        self.bufs = Some(GpuBuffers {
            width,
            height,
            mask_w,
            mask_h,
            last_bg_version: None,
            params_buf,
            src_buf,
            coarse_mask_buf,
            refined_mask_buf,
            _blur_tmp_buf: blur_tmp_buf,
            bg_buf,
            out_buf,
            decontam_buf,
            readback_buf,
            mask_readback_buf,
            bind_group,
        });
    }

    /// Executes mask edge refinement + optional GPU mask-weighted blur + compositing on Vulkan,
    /// writing the processed RGBA frame in place. Optionally writes the refined mask for tests.
    pub(super) fn process_frame(
        &mut self,
        rgba: &mut [u8],
        req: &GpuFrameRequest<'_>,
        mut mask_out: Option<&mut Vec<f32>>,
    ) -> bool {
        let frame_bytes = req.width * req.height * 4;
        if rgba.len() < frame_bytes || req.coarse_mask.len() < req.mask_w * req.mask_h {
            return false;
        }
        self.ensure_buffers(req.width, req.height, req.mask_w, req.mask_h);
        let Some(bufs) = self.bufs.as_mut() else {
            return false;
        };

        let has_decontam = req
            .decontam_fg_rgba
            .is_some_and(|d| d.len() >= req.mask_w * req.mask_h * 4);
        let params = GpuParams {
            width: req.width as u32,
            height: req.height as u32,
            mask_w: req.mask_w as u32,
            mask_h: req.mask_h as u32,
            radius: req.refine_radius,
            blur_radius: req.blur_radius.unwrap_or(0),
            is_blur: u32::from(req.blur_radius.is_some()),
            has_decontam_fg: u32::from(has_decontam),
            lo: req.lo,
            hi: req.hi,
            sigma_color: req.sigma_color,
            _pad: 0.0,
        };

        let q = &self.ctx.queue;
        q.write_buffer(&bufs.params_buf, 0, bytemuck::bytes_of(&params));
        q.write_buffer(&bufs.src_buf, 0, &rgba[..frame_bytes]);
        q.write_buffer(
            &bufs.coarse_mask_buf,
            0,
            bytemuck::cast_slice(&req.coarse_mask[..req.mask_w * req.mask_h]),
        );
        if let Some(bg) = req.replacement_bg_rgba
            && bg.len() >= frame_bytes
            && bufs.last_bg_version != Some(req.bg_version)
        {
            q.write_buffer(&bufs.bg_buf, 0, &bg[..frame_bytes]);
            bufs.last_bg_version = Some(req.bg_version);
        } else if req.blur_radius.is_some() {
            // Blur pass overwrites bg_buf on GPU, so invalidate static BG cache.
            bufs.last_bg_version = None;
        }
        if has_decontam && let Some(dfg) = req.decontam_fg_rgba {
            q.write_buffer(&bufs.decontam_buf, 0, &dfg[..req.mask_w * req.mask_h * 4]);
        }

        let wg_x = (req.width as u32).div_ceil(16);
        let wg_y = (req.height as u32).div_ceil(16);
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
            pass.set_bind_group(0, &bufs.bind_group, &[]);
            pass.set_pipeline(&self.ctx.refine_pipeline);
            pass.dispatch_workgroups(wg_x, wg_y, 1);

            if req.blur_radius.is_some() {
                pass.set_pipeline(&self.ctx.blur_h_pipeline);
                pass.dispatch_workgroups(wg_x, wg_y, 1);
                pass.set_pipeline(&self.ctx.blur_v_pipeline);
                pass.dispatch_workgroups(wg_x, wg_y, 1);
            }

            pass.set_pipeline(&self.ctx.composite_pipeline);
            pass.dispatch_workgroups(wg_x, wg_y, 1);
        }

        encoder.copy_buffer_to_buffer(&bufs.out_buf, 0, &bufs.readback_buf, 0, frame_bytes as u64);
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

        // Map & copy back processed RGBA frame
        let slice = bufs.readback_buf.slice(..frame_bytes as u64);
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
        let _ = self.ctx.device.poll(wgpu::PollType::wait_indefinitely());
        let ok = rx.recv().ok().and_then(Result::ok).is_some();
        let mut copied_ok = false;
        if ok && let Ok(mapped) = slice.get_mapped_range() {
            rgba[..frame_bytes].copy_from_slice(&mapped);
            copied_ok = true;
        }
        bufs.readback_buf.unmap();

        if let (Some(mout), Some(mrx)) = (mask_out.as_mut(), mask_rx) {
            if mrx.recv().ok().and_then(Result::ok).is_some()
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
