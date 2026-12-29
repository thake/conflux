//! Real-time AI background blur and virtual background replacement (static images,
//! seamlessly looping custom videos, and built-in animated presets) powered by:
//! - **3-tier AI segmentation** (`Fast` 256×144 Apache-2.0, `Balanced` 256×256 Apache-2.0,
//!   and optional user-downloaded `UltraRvm` 512×288 GPL-3.0 recurrent portrait matting).
//! - **`wgpu` / Vulkan GPU compute shaders** for chroma-aware RGB edge refinement, halo-free
//!   mask-weighted Gaussian blur, and compositing — with automatic CPU fallback when
//!   `--no-hw-accel` is enabled or no Vulkan GPU is present.

use gstreamer as gst;
use gstreamer::prelude::*;
use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex};
use tracing::warn;

const PRESET_OFFICE_JPG: &[u8] = include_bytes!("../../assets/backgrounds/modern_office.jpg");
const PRESET_STUDIO_JPG: &[u8] = include_bytes!("../../assets/backgrounds/warm_studio.jpg");

mod async_seg;
mod filters;
mod gpu;
mod rvm_download;
mod segmenter;
#[cfg(test)]
mod tests;
mod types;
mod video_bg;

use async_seg::{AsyncSegmenter, DEFAULT_CPU_DEADLINE, DEFAULT_GPU_DEADLINE};
use filters::*;
use gpu::{GpuEffectEngine, GpuZeroCopyRequest};
use segmenter::{RVM_H, RVM_W};
use video_bg::{VideoBackgroundPlayer, render_animated_aurora_rgba, render_animated_studio_rgba};

pub use filters::{
    MAX_BACKGROUND_IMAGE_BYTES, load_background_thumbnail_rgba, validate_background_image,
};
pub use rvm_download::{
    RVM_MODEL_EXPECTED_BYTES, RVM_MODEL_LICENSE_URL, RVM_MODEL_SHA256, RVM_MODEL_URL,
    delete_rvm_model, download_rvm_model, is_rvm_model_installed, model_cache_dir, rvm_model_path,
    sha256_file_hex,
};
pub use segmenter::{
    SegmentationQuality, SharedSegmentationQuality, new_shared_segmentation_quality,
};
pub use types::{
    BackgroundEffect, BackgroundPreset, SharedBackgroundEffect, global_segmentation_quality,
    new_shared_background_effect, set_global_segmentation_quality,
};
pub use video_bg::{
    MAX_BACKGROUND_VIDEO_BYTES, load_background_video_thumbnail_rgba, validate_background_video,
};

/// Returns the active Vulkan GPU adapter name used for virtual background post-processing,
/// or `None` when running on the CPU fallback (e.g. `--no-hw-accel` or no Vulkan GPU).
pub fn active_effects_gpu_adapter_name() -> Option<String> {
    GpuEffectEngine::active_adapter_name()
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
        let is_i420 = s.get::<&str>("format").ok() == Some("I420");
        if let Some(gst::PadProbeData::Buffer(buf)) = &mut info.data {
            let writable = buf.make_mut();
            if let Ok(mut map) = writable.map_writable()
                && let Ok(mut proc) = processor.lock()
            {
                if is_i420 {
                    proc.process_i420_in_place(
                        map.as_mut_slice(),
                        w as usize,
                        h as usize,
                        &current,
                    );
                } else {
                    proc.process_rgba_in_place(
                        map.as_mut_slice(),
                        w as usize,
                        h as usize,
                        &current,
                    );
                }
            }
        }
        gst::PadProbeReturn::Ok
    });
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

/// Stateful per-pipeline processor that applies AI background blur or static/video virtual
/// background replacement in-place on `RGBA` frames. Uses `wgpu`/Vulkan compute shaders when
/// hardware acceleration is enabled, with an automatic CPU fallback when `--no-hw-accel` is set.
pub struct BackgroundProcessor {
    async_seg: Option<AsyncSegmenter>,
    quality_override: Option<SegmentationQuality>,
    last_active_quality: Option<SegmentationQuality>,
    last_inference_used_gpu: bool,
    last_frame_reused_mask: bool,
    gpu_deadline: std::time::Duration,
    cpu_deadline: std::time::Duration,
    gpu_engine: Option<GpuEffectEngine>,
    gpu_probed: bool,
    bg_version: u64,
    start_instant: std::time::Instant,
    prev_mask: Vec<f32>,
    curr_mask: Vec<f32>,
    full_mask: Vec<f32>,
    guide_luma: Vec<f32>,
    guided_scratch: GuidedScratch,
    work_buf: Vec<u8>,
    tmp_buf: Vec<u8>,
    i420_cpu_rgba: Vec<u8>,
    anim_bg_buf: Vec<u8>,
    blur_accum: Vec<f32>,
    blur_tmp: Vec<f32>,
    x_lut: Vec<(usize, usize, f32)>,
    box_col_sum: Vec<u32>,
    cached_bg: Option<CachedBackground>,
    failed_bg_file: Option<(PathBuf, usize, usize)>,
    video_player: Option<VideoBackgroundPlayer>,
    failed_video_file: Option<(PathBuf, usize, usize)>,
}

#[derive(Default)]
struct GuidedScratch {
    sub_i: Vec<f32>,
    sub_p: Vec<f32>,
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
            async_seg: None,
            quality_override: None,
            last_active_quality: None,
            last_inference_used_gpu: false,
            last_frame_reused_mask: false,
            gpu_deadline: DEFAULT_GPU_DEADLINE,
            cpu_deadline: DEFAULT_CPU_DEADLINE,
            gpu_engine: None,
            gpu_probed: false,
            bg_version: 0,
            start_instant: std::time::Instant::now(),
            prev_mask: Vec::new(),
            curr_mask: Vec::new(),
            full_mask: Vec::new(),
            guide_luma: Vec::new(),
            guided_scratch: GuidedScratch::default(),
            work_buf: Vec::new(),
            tmp_buf: Vec::new(),
            i420_cpu_rgba: Vec::new(),
            anim_bg_buf: Vec::new(),
            blur_accum: Vec::new(),
            blur_tmp: Vec::new(),
            x_lut: Vec::new(),
            box_col_sum: Vec::new(),
            cached_bg: None,
            failed_bg_file: None,
            video_player: None,
            failed_video_file: None,
        }
    }

    /// Overrides the segmentation quality tier for this processor instance (primarily for tests
    /// and benchmarks; live pipelines follow [`global_segmentation_quality`]).
    pub fn set_segmentation_quality(&mut self, quality: SegmentationQuality) {
        self.quality_override = Some(quality);
    }

    /// Returns `true` if the `wgpu`/Vulkan GPU compute backend is active on this processor.
    pub fn is_using_gpu(&self) -> bool {
        self.gpu_engine.is_some() && crate::hwaccel::is_hw_accel_enabled()
    }

    /// Returns `true` if the last AI segmentation inference executed on the Vulkan GPU (`tract-wgpu`).
    pub fn is_inference_using_gpu(&self) -> bool {
        self.last_inference_used_gpu && crate::hwaccel::is_hw_accel_enabled()
    }

    /// Returns `true` if the last frame reused a cached mask because inference exceeded the
    /// 30 fps frame deadline (allowing smooth 30 fps output even under heavy CPU/GPU load).
    pub fn last_frame_reused_mask(&self) -> bool {
        self.last_frame_reused_mask
    }

    /// Returns `true` if any per-frame scratch buffers, background worker, or cached backgrounds
    /// are currently allocated.
    pub fn has_allocated_buffers(&self) -> bool {
        self.retained_buffer_bytes() > 0 || self.video_player.is_some() || self.async_seg.is_some()
    }

    #[cfg(test)]
    pub(crate) fn shares_model_with(&self, other: &Self) -> bool {
        if self.last_active_quality.is_none() || other.last_active_quality.is_none() {
            return false;
        }
        matches!(
            (
                segmenter::LoadedBinarySegModel::shared_balanced(),
                segmenter::LoadedBinarySegModel::shared_balanced(),
            ),
            (Some(a), Some(b)) if Arc::ptr_eq(&a, &b)
        )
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
        self.prev_mask.capacity() * std::mem::size_of::<f32>()
            + self.curr_mask.capacity() * std::mem::size_of::<f32>()
            + self.full_mask.capacity() * std::mem::size_of::<f32>()
            + self.guide_luma.capacity() * std::mem::size_of::<f32>()
            + (self.guided_scratch.sub_i.capacity()
                + self.guided_scratch.sub_p.capacity()
                + self.guided_scratch.mean_i.capacity()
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
            + self.i420_cpu_rgba.capacity()
            + self.anim_bg_buf.capacity()
            + (self.blur_accum.capacity() + self.blur_tmp.capacity()) * std::mem::size_of::<f32>()
            + self.x_lut.capacity() * std::mem::size_of::<(usize, usize, f32)>()
            + self.box_col_sum.capacity() * std::mem::size_of::<u32>()
            + self.cached_bg.as_ref().map_or(0, |b| b.rgba.capacity())
    }

    /// Releases all frame-sized CPU & GPU buffers, cached background images, shuts down the
    /// background segmentation worker, and stops any active looping background video decoder.
    pub fn release_buffers(&mut self) {
        self.async_seg = None;
        self.prev_mask = Vec::new();
        self.curr_mask = Vec::new();
        self.full_mask = Vec::new();
        self.guide_luma = Vec::new();
        self.guided_scratch = GuidedScratch::default();
        self.work_buf = Vec::new();
        self.tmp_buf = Vec::new();
        self.i420_cpu_rgba = Vec::new();
        self.anim_bg_buf = Vec::new();
        self.blur_accum = Vec::new();
        self.blur_tmp = Vec::new();
        self.x_lut = Vec::new();
        self.box_col_sum = Vec::new();
        self.cached_bg = None;
        self.failed_bg_file = None;
        self.video_player = None;
        self.failed_video_file = None;
        self.last_active_quality = None;
        self.last_frame_reused_mask = false;
        if let Some(ref mut gpu) = self.gpu_engine {
            gpu.release_buffers();
        }
    }

    /// Processes a mutable tight-packed `I420` frame (`width × height × 3 / 2`) in place.
    /// On Vulkan GPU (`width % 8 == 0 && height % 2 == 0`), uploads & reads back compact I420
    /// directly (2.67× less RAM bandwidth and zero CPU `videoconvert`!); falls back cleanly to CPU
    /// BT.601 conversion when `--no-hw-accel` is active or dimensions are non-multiple-of-8.
    pub fn process_i420_in_place(
        &mut self,
        i420: &mut [u8],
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
        let expected = (width * height * 3) / 2;
        if i420.len() < expected || !width.is_multiple_of(2) || !height.is_multiple_of(2) {
            return;
        }
        if width.is_multiple_of(8) && self.try_process_gpu_frame(i420, width, height, effect, true)
        {
            return;
        }
        // CPU fallback (or odd width): convert I420 -> RGBA -> process -> I420
        let mut rgba = std::mem::take(&mut self.i420_cpu_rgba);
        i420_to_rgba_cpu(i420, width, height, &mut rgba);
        self.process_rgba_in_place(&mut rgba, width, height, effect);
        rgba_to_i420_cpu(&rgba, width, height, i420);
        self.i420_cpu_rgba = rgba;
    }

    fn try_process_gpu_frame(
        &mut self,
        frame: &mut [u8],
        width: usize,
        height: usize,
        effect: &BackgroundEffect,
        is_i420: bool,
    ) -> bool {
        if !matches!(effect, BackgroundEffect::Video(_)) && self.video_player.is_some() {
            self.video_player = None;
        }
        if crate::hwaccel::is_hw_accel_enabled() {
            if !self.gpu_probed {
                self.gpu_engine = GpuEffectEngine::try_new();
                self.gpu_probed = true;
            }
        } else if self.gpu_engine.is_some() {
            self.gpu_engine = None;
            self.gpu_probed = false;
            self.last_inference_used_gpu = false;
        }
        if self.gpu_engine.is_none() {
            return false;
        }
        let is_blur = matches!(
            effect,
            BackgroundEffect::SoftBlur | BackgroundEffect::StrongBlur
        );
        let blur_radius_opt = match effect {
            BackgroundEffect::StrongBlur => Some(((18 * width) / 640).clamp(8, 30)),
            BackgroundEffect::SoftBlur => Some(((9 * width) / 640).clamp(4, 16)),
            _ => None,
        };
        let has_replacement_bg = self.prepare_replacement_bg(effect, width, height);
        if !is_blur && !has_replacement_bg {
            return true;
        }
        let requested_quality = self
            .quality_override
            .unwrap_or_else(global_segmentation_quality);
        let worker = self.async_seg.get_or_insert_with(AsyncSegmenter::spawn);
        let Some((eff_quality, mask_w, mask_h, is_nchw, is_f16, norm_neg1_1)) =
            worker.query_gpu_spec(requested_quality)
        else {
            return false;
        };
        if self.last_active_quality != Some(eff_quality) {
            if let Some(ref mut gpu) = self.gpu_engine {
                gpu.reset_ema();
            }
            worker.invalidate_cached_results();
            self.last_active_quality = Some(eff_quality);
        }
        let slot = worker.free_gpu_slot();
        let src_tensor = {
            let Some(ref mut gpu) = self.gpu_engine else {
                return false;
            };
            let Some(t) = gpu.upload_and_ingest_tensor(
                slot,
                frame,
                width,
                height,
                mask_w,
                mask_h,
                is_nchw,
                is_f16,
                norm_neg1_1,
                is_i420,
                |dt, shape| worker.alloc_ingest_tensor(dt, shape),
            ) else {
                return false;
            };
            t
        };
        let Some((gpu_out, is_stale)) =
            worker.submit_gpu_and_wait(slot, src_tensor, eff_quality, !is_blur, self.gpu_deadline)
        else {
            return false;
        };
        self.last_inference_used_gpu = true;
        self.last_frame_reused_mask = is_stale;

        let replacement_slice: Option<&[u8]> = if is_blur {
            None
        } else if matches!(
            effect,
            BackgroundEffect::Preset(
                BackgroundPreset::AnimatedAurora | BackgroundPreset::AnimatedStudio
            ) | BackgroundEffect::Video(_)
        ) {
            Some(&self.anim_bg_buf)
        } else {
            self.cached_bg.as_ref().map(|c| c.rgba.as_slice())
        };
        let (lo, hi) = if is_blur { (0.14, 0.86) } else { (0.20, 0.84) };
        let refine_radius = if gpu_out.is_rvm {
            if is_stale {
                ((3 * width) / 640).clamp(2, 4) as u32
            } else {
                0u32
            }
        } else {
            let base_r = if is_blur { 6usize } else { 4usize };
            ((base_r * width) / 640).clamp(2, 8) as u32
        };
        let req = GpuZeroCopyRequest {
            width,
            height,
            mask_w: gpu_out.mask_w,
            mask_h: gpu_out.mask_h,
            raw_mask_buf: &gpu_out.mask_buf,
            raw_fgr_buf: if is_stale {
                None
            } else {
                gpu_out.fgr_buf.as_ref()
            },
            raw_is_f16: gpu_out.is_f16,
            raw_is_two_ch: gpu_out.is_two_ch,
            raw_is_planar_two_ch: gpu_out.is_planar_two_ch,
            apply_ema: !gpu_out.is_rvm && !is_stale,
            refine_radius,
            lo,
            hi,
            sigma_color: if is_blur { 0.14 } else { 0.10 },
            blur_radius: blur_radius_opt.map(|r| r as u32),
            replacement_bg_rgba: replacement_slice,
            bg_version: self.bg_version,
            is_i420,
        };
        let mask_capture = if cfg!(test) && !is_i420 {
            Some(&mut self.full_mask)
        } else {
            None
        };
        self.gpu_engine
            .as_mut()
            .is_some_and(|gpu| gpu.process_gpu_outputs(frame, &req, mask_capture))
    }

    fn prepare_replacement_bg(
        &mut self,
        effect: &BackgroundEffect,
        width: usize,
        height: usize,
    ) -> bool {
        match effect {
            BackgroundEffect::Preset(BackgroundPreset::AnimatedAurora) => {
                let t = self.start_instant.elapsed().as_secs_f32();
                render_animated_aurora_rgba(&mut self.anim_bg_buf, width, height, t);
                self.bg_version = self.bg_version.wrapping_add(1);
                true
            }
            BackgroundEffect::Preset(BackgroundPreset::AnimatedStudio) => {
                let t = self.start_instant.elapsed().as_secs_f32();
                let mut anim = std::mem::take(&mut self.anim_bg_buf);
                let ok = if let Some(base) =
                    self.ensure_preset_bg(BackgroundPreset::WarmStudio, width, height)
                {
                    render_animated_studio_rgba(base, &mut anim, width, height, t);
                    true
                } else {
                    false
                };
                self.anim_bg_buf = anim;
                if ok {
                    self.bg_version = self.bg_version.wrapping_add(1);
                }
                ok
            }
            BackgroundEffect::Preset(preset) => {
                self.ensure_preset_bg(*preset, width, height).is_some()
            }
            BackgroundEffect::Image(path) => self.ensure_bg_image(path, width, height).is_some(),
            BackgroundEffect::Video(path) => {
                let ok = self.ensure_video_frame(path, width, height);
                if ok {
                    self.bg_version = self.bg_version.wrapping_add(1);
                }
                ok
            }
            BackgroundEffect::SoftBlur | BackgroundEffect::StrongBlur | BackgroundEffect::Off => {
                false
            }
        }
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
        if self.try_process_gpu_frame(rgba, width, height, effect, false) {
            return;
        }
        // --- CPU fallback path (when --no-hw-accel is active or no Vulkan GPU is available) ---
        if !matches!(effect, BackgroundEffect::Video(_)) && self.video_player.is_some() {
            self.video_player = None;
        }
        let is_blur = matches!(
            effect,
            BackgroundEffect::SoftBlur | BackgroundEffect::StrongBlur
        );
        let blur_radius_opt = match effect {
            BackgroundEffect::StrongBlur => Some(((18 * width) / 640).clamp(8, 30)),
            BackgroundEffect::SoftBlur => Some(((9 * width) / 640).clamp(4, 16)),
            _ => None,
        };
        let has_replacement_bg = self.prepare_replacement_bg(effect, width, height);
        if !is_blur && !has_replacement_bg {
            return;
        }
        let requested_quality = self
            .quality_override
            .unwrap_or_else(global_segmentation_quality);
        let worker = self.async_seg.get_or_insert_with(AsyncSegmenter::spawn);
        if self.last_active_quality != Some(requested_quality) {
            worker.invalidate_cached_results();
            self.last_active_quality = Some(requested_quality);
        }
        let Some((cpu_out, is_stale)) = worker.submit_cpu_and_wait(
            rgba,
            width,
            height,
            requested_quality,
            !is_blur,
            self.cpu_deadline,
        ) else {
            return;
        };
        self.last_inference_used_gpu = false;
        self.last_frame_reused_mask = is_stale;
        let (mask_w, mask_h, is_rvm) = (cpu_out.mask_w, cpu_out.mask_h, cpu_out.is_rvm);
        self.curr_mask.resize(cpu_out.mask.len(), 0.0);
        self.curr_mask.copy_from_slice(&cpu_out.mask);

        // Motion-adaptive temporal EMA for binary MediaPipe models (skip on RVM or reused frames).
        if !is_rvm && !is_stale {
            if self.prev_mask.len() == self.curr_mask.len() {
                for (c, p) in self.curr_mask.iter_mut().zip(self.prev_mask.iter_mut()) {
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
                self.prev_mask = self.curr_mask.clone();
            }
        }
        let px_count = width * height;
        self.full_mask.resize(px_count, 0.0);
        self.guide_luma.resize(px_count, 0.0);
        upscale_mask_and_luma(
            rgba,
            &self.curr_mask,
            mask_w,
            mask_h,
            &mut self.full_mask,
            &mut self.guide_luma,
            &mut self.x_lut,
            width,
            height,
        );

        if !is_rvm || is_stale {
            let base_r = if is_rvm {
                3usize
            } else if is_blur {
                6usize
            } else {
                4usize
            };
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
            if !is_rvm {
                let (lo, hi) = if is_blur { (0.14, 0.86) } else { (0.20, 0.84) };
                let inv_span = 1.0 / (hi - lo);
                for m in &mut self.full_mask {
                    let t = ((*m - lo) * inv_span).clamp(0.0, 1.0);
                    *m = t * t * (3.0 - 2.0 * t);
                }
            }
        }

        let decontam = if is_rvm && !is_stale {
            cpu_out
                .decontam_fg_rgba
                .as_deref()
                .map(|d| (d, RVM_W, RVM_H))
        } else {
            None
        };
        let frame_bytes = px_count * 4;
        if let Some(blur_r) = blur_radius_opt {
            self.work_buf.resize(frame_bytes, 0);
            self.tmp_buf.resize(frame_bytes, 0);
            masked_box_blur_rgba(
                rgba,
                &self.full_mask,
                &mut self.work_buf,
                &mut self.blur_accum,
                &mut self.blur_tmp,
                width,
                height,
                blur_r,
            );
            box_blur_rgba(
                &mut self.work_buf,
                &mut self.tmp_buf,
                &mut self.box_col_sum,
                width,
                height,
                (blur_r / 2).max(2),
            );
            blend_with_full_mask_and_decontam(
                rgba,
                &self.work_buf,
                &self.full_mask,
                decontam,
                width,
                height,
            );
        } else if has_replacement_bg {
            let bg_slice: Option<&[u8]> = if matches!(
                effect,
                BackgroundEffect::Preset(
                    BackgroundPreset::AnimatedAurora | BackgroundPreset::AnimatedStudio
                ) | BackgroundEffect::Video(_)
            ) {
                Some(&self.anim_bg_buf)
            } else {
                self.cached_bg.as_ref().map(|c| c.rgba.as_slice())
            };
            if let Some(bg_rgba) = bg_slice {
                blend_with_full_mask_and_decontam(
                    rgba,
                    bg_rgba,
                    &self.full_mask,
                    decontam,
                    width,
                    height,
                );
            }
        }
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
                BackgroundPreset::WarmStudio | BackgroundPreset::AnimatedStudio => {
                    load_cover_rgba_bytes(PRESET_STUDIO_JPG, width, height).ok()
                }
                BackgroundPreset::MinimalGradient => {
                    Some(render_minimal_gradient_rgba(width, height))
                }
                BackgroundPreset::AnimatedAurora => {
                    let mut buf = Vec::new();
                    render_animated_aurora_rgba(&mut buf, width, height, 0.0);
                    Some(buf)
                }
            };
            self.cached_bg = rgba.map(|rgba| CachedBackground {
                key,
                width,
                height,
                rgba,
            });
            self.bg_version = self.bg_version.wrapping_add(1);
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
            match load_cover_rgba(path, width, height) {
                Ok(rgba) => {
                    self.failed_bg_file = None;
                    self.cached_bg = Some(CachedBackground {
                        key: BgCacheKey::File(path.to_path_buf()),
                        width,
                        height,
                        rgba,
                    });
                    self.bg_version = self.bg_version.wrapping_add(1);
                }
                Err(e) => {
                    warn!(path = %path.display(), error = %e, "Failed to load custom virtual background image");
                    self.failed_bg_file = Some((path.to_path_buf(), width, height));
                    return None;
                }
            }
        }
        self.cached_bg.as_ref().map(|c| c.rgba.as_slice())
    }

    fn ensure_video_frame(&mut self, path: &Path, width: usize, height: usize) -> bool {
        if self
            .failed_video_file
            .as_ref()
            .is_some_and(|(fp, fw, fh)| fp.as_path() == path && *fw == width && *fh == height)
        {
            return false;
        }
        let needs_start = self
            .video_player
            .as_ref()
            .is_none_or(|vp| vp.path.as_path() != path || vp.width != width || vp.height != height);
        if needs_start {
            self.video_player = None;
            match VideoBackgroundPlayer::start(path, width, height) {
                Ok(player) => {
                    self.failed_video_file = None;
                    self.video_player = Some(player);
                }
                Err(e) => {
                    warn!(path = %path.display(), error = %e, "Failed to start looping background video");
                    self.failed_video_file = Some((path.to_path_buf(), width, height));
                    return false;
                }
            }
        }
        self.video_player
            .as_ref()
            .is_some_and(|vp| vp.copy_latest_frame(&mut self.anim_bg_buf))
    }
}
