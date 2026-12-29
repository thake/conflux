//! GStreamer pad-probe bridge for [`BackgroundProcessor`], with full `GstVideoMeta` plane-stride
//! and offset support.
//!
//! Downstream video encoders (especially `vp8enc` / `x264enc` / VA-API pools) negotiate aligned
//! buffer pools via `PROPOSE_ALLOCATION` whose row strides or plane offsets are padded to 16/32
//! bytes (for example `424×240` I420 padded to stride `432` or `448`, or `1080p` vertically
//! padded to `1088`). Mapping raw `GstBuffer` bytes directly without consulting `GstVideoMeta`
//! shears every scanline and shifts chroma planes. This module uses `gst_video::VideoFrameRef`
//! to preserve the zero-copy tight-packed fast path when strides & offsets match tightly while
//! cleanly gathering/scattering strided frames so GPU & CPU effects always receive exact pixels.

use std::sync::{Arc, Mutex};

use gstreamer as gst;
use gstreamer::prelude::*;
use gstreamer_video as gst_video;
use gstreamer_video::prelude::*;

use super::{BackgroundEffect, BackgroundProcessor, SharedBackgroundEffect};

struct ProbeState {
    proc: BackgroundProcessor,
    tight_scratch: Vec<u8>,
}

/// Attaches an in-place pad probe onto `capsfilter`'s `"src"` pad that applies the live
/// [`SharedBackgroundEffect`] to every `I420` or `RGBA` frame, honoring any `GstVideoMeta`
/// row strides and plane offsets. When `BackgroundEffect::Off`, releases scratch buffers and
/// returns immediately with zero allocations or copies.
pub fn attach_rgba_effect_probe(capsfilter: &gst::Element, effect: SharedBackgroundEffect) {
    let Some(pad) = capsfilter.static_pad("src") else {
        return;
    };
    let state = Arc::new(Mutex::new(ProbeState {
        proc: BackgroundProcessor::new(),
        tight_scratch: Vec::new(),
    }));
    pad.add_probe(gst::PadProbeType::BUFFER, move |pad, info| {
        let current = match effect.read() {
            Ok(g) => {
                if matches!(&*g, BackgroundEffect::Off) {
                    if let Ok(mut st) = state.try_lock() {
                        if st.proc.has_allocated_buffers() {
                            st.proc.release_buffers();
                        }
                        if !st.tight_scratch.is_empty() {
                            st.tight_scratch = Vec::new();
                        }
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
        let Ok(vinfo) = gst_video::VideoInfo::from_caps(&caps) else {
            return gst::PadProbeReturn::Ok;
        };
        if let Some(gst::PadProbeData::Buffer(buf)) = &mut info.data {
            let writable = buf.make_mut();
            if let Ok(mut st) = state.lock() {
                let ProbeState {
                    proc,
                    tight_scratch,
                } = &mut *st;
                process_video_buffer_in_place(proc, tight_scratch, &vinfo, writable, &current);
            }
        }
        gst::PadProbeReturn::Ok
    });
}

fn process_video_buffer_in_place(
    proc: &mut BackgroundProcessor,
    tight_scratch: &mut Vec<u8>,
    vinfo: &gst_video::VideoInfo,
    writable: &mut gst::BufferRef,
    effect: &BackgroundEffect,
) {
    let is_single_mem = writable.n_memory() == 1;
    let has_video_meta = writable.meta::<gst_video::VideoMeta>().is_some();

    // Fast zero-copy path for plain tight-packed system I420 buffers without custom GstVideoMeta
    // (maps the buffer only once instead of mapping/unmapping via VideoFrameRef first).
    if is_single_mem && !has_video_meta && vinfo.format() == gst_video::VideoFormat::I420 {
        let w = vinfo.width() as usize;
        let h = vinfo.height() as usize;
        if w > 0 && h > 0 && w.is_multiple_of(2) && h.is_multiple_of(2) {
            let cw = w / 2;
            let ch = h / 2;
            let y_size = w * h;
            let uv_size = cw * ch;
            let expected = y_size + 2 * uv_size;
            let strides = vinfo.stride();
            let offsets = vinfo.offset();
            if strides[0] == w as i32
                && strides[1] == cw as i32
                && strides[2] == cw as i32
                && offsets[0] == 0
                && offsets[1] == y_size
                && offsets[2] == y_size + uv_size
                && let Ok(mut map) = writable.map_writable()
                && map.len() >= expected
            {
                proc.process_i420_in_place(&mut map.as_mut_slice()[..expected], w, h, effect);
                return;
            }
        }
    }

    let Ok(mut frame) = gst_video::VideoFrameRef::from_buffer_ref_writable(writable, vinfo) else {
        return;
    };
    let w = frame.width() as usize;
    let h = frame.height() as usize;
    if w == 0 || h == 0 {
        return;
    }

    match frame.format() {
        gst_video::VideoFormat::I420 => {
            if !w.is_multiple_of(2) || !h.is_multiple_of(2) {
                return;
            }
            let cw = w / 2;
            let ch = h / 2;
            let y_size = w * h;
            let uv_size = cw * ch;
            let expected = y_size + 2 * uv_size;

            let strides = frame.info().stride();
            if strides[0] <= 0 || strides[1] <= 0 || strides[2] <= 0 {
                return;
            }
            let y_stride = strides[0] as usize;
            let u_stride = strides[1] as usize;
            let v_stride = strides[2] as usize;

            // Strided/padded GstVideoMeta path: gather tight I420 -> process -> scatter back.
            tight_scratch.resize(expected, 0);
            if let Ok(y_src) = frame.plane_data(0) {
                for row in 0..h {
                    let s = row * y_stride;
                    let d = row * w;
                    if s + w <= y_src.len() {
                        tight_scratch[d..d + w].copy_from_slice(&y_src[s..s + w]);
                    }
                }
            }
            if let Ok(u_src) = frame.plane_data(1) {
                for row in 0..ch {
                    let s = row * u_stride;
                    let d = y_size + row * cw;
                    if s + cw <= u_src.len() {
                        tight_scratch[d..d + cw].copy_from_slice(&u_src[s..s + cw]);
                    }
                }
            }
            if let Ok(v_src) = frame.plane_data(2) {
                for row in 0..ch {
                    let s = row * v_stride;
                    let d = y_size + uv_size + row * cw;
                    if s + cw <= v_src.len() {
                        tight_scratch[d..d + cw].copy_from_slice(&v_src[s..s + cw]);
                    }
                }
            }

            proc.process_i420_in_place(&mut tight_scratch[..expected], w, h, effect);

            if let Ok(y_dst) = frame.plane_data_mut(0) {
                for row in 0..h {
                    let s = row * w;
                    let d = row * y_stride;
                    if d + w <= y_dst.len() {
                        y_dst[d..d + w].copy_from_slice(&tight_scratch[s..s + w]);
                    }
                }
            }
            if let Ok(u_dst) = frame.plane_data_mut(1) {
                for row in 0..ch {
                    let s = y_size + row * cw;
                    let d = row * u_stride;
                    if d + cw <= u_dst.len() {
                        u_dst[d..d + cw].copy_from_slice(&tight_scratch[s..s + cw]);
                    }
                }
            }
            if let Ok(v_dst) = frame.plane_data_mut(2) {
                for row in 0..ch {
                    let s = y_size + uv_size + row * cw;
                    let d = row * v_stride;
                    if d + cw <= v_dst.len() {
                        v_dst[d..d + cw].copy_from_slice(&tight_scratch[s..s + cw]);
                    }
                }
            }
        }
        gst_video::VideoFormat::Rgba => {
            let row_bytes = w * 4;
            let expected = row_bytes * h;
            let raw_stride = frame.info().stride()[0];
            if raw_stride <= 0 {
                return;
            }
            let stride = raw_stride as usize;

            if stride == row_bytes {
                if let Ok(dst) = frame.plane_data_mut(0)
                    && dst.len() >= expected
                {
                    proc.process_rgba_in_place(&mut dst[..expected], w, h, effect);
                }
                return;
            }

            tight_scratch.resize(expected, 0);
            if let Ok(src) = frame.plane_data(0) {
                for row in 0..h {
                    let s = row * stride;
                    let d = row * row_bytes;
                    if s + row_bytes <= src.len() {
                        tight_scratch[d..d + row_bytes].copy_from_slice(&src[s..s + row_bytes]);
                    }
                }
            }

            proc.process_rgba_in_place(&mut tight_scratch[..expected], w, h, effect);

            if let Ok(dst) = frame.plane_data_mut(0) {
                for row in 0..h {
                    let s = row * row_bytes;
                    let d = row * stride;
                    if d + row_bytes <= dst.len() {
                        dst[d..d + row_bytes].copy_from_slice(&tight_scratch[s..s + row_bytes]);
                    }
                }
            }
        }
        _ => {}
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// Regression test for dynamically scaled BBB 3.0 `424×240` I420 webcam frames whose
    /// downstream `vp8enc` buffer pool attaches `GstVideoMeta` with 32-byte-aligned strides
    /// (`448`, `224`, `224`) and vertically padded plane offsets.
    #[test]
    fn strided_424x240_i420_with_video_meta_preserves_uncorrupted_vertical_stripes() {
        let _ = gst::init();
        let w = 424usize;
        let h = 240usize;
        let y_stride = 448usize; // 24 bytes right padding per Y row
        let uv_stride = 224usize; // 12 bytes right padding per U/V row
        let padded_h = 256usize; // 16 rows vertical padding before U plane
        let u_offset = y_stride * padded_h;
        let v_offset = u_offset + uv_stride * (padded_h / 2);
        let total_bytes = v_offset + uv_stride * (padded_h / 2);

        let vinfo = gst_video::VideoInfo::builder(gst_video::VideoFormat::I420, w as u32, h as u32)
            .build()
            .expect("valid I420 VideoInfo");

        let mut buf = gst::Buffer::with_size(total_bytes).expect("alloc buffer");
        {
            let buf_mut = buf.get_mut().unwrap();
            gst_video::VideoMeta::add_full(
                buf_mut,
                gst_video::VideoFrameFlags::empty(),
                gst_video::VideoFormat::I420,
                w as u32,
                h as u32,
                &[0, u_offset, v_offset],
                &[y_stride as i32, uv_stride as i32, uv_stride as i32],
            )
            .expect("attach GstVideoMeta");

            // Paint a clean high-contrast vertical split: left half bright (Y=220), right half dark (Y=30),
            // neutral chroma (U=128, V=128). Any stride bug turns a vertical split into diagonal shear!
            let mut vf =
                gst_video::VideoFrameRef::from_buffer_ref_writable(buf_mut, &vinfo).unwrap();
            let y_plane = vf.plane_data_mut(0).unwrap();
            for row in 0..h {
                for col in 0..w {
                    y_plane[row * y_stride + col] = if col < w / 2 { 220 } else { 30 };
                }
            }
            vf.plane_data_mut(1).unwrap().fill(128);
            vf.plane_data_mut(2).unwrap().fill(128);
        }

        let mut proc = BackgroundProcessor::new();
        let mut scratch = Vec::new();
        process_video_buffer_in_place(
            &mut proc,
            &mut scratch,
            &vinfo,
            buf.get_mut().unwrap(),
            &BackgroundEffect::SoftBlur,
        );

        // Verify top and bottom rows still have the exact vertical split (bright left, dark right)
        // with zero diagonal shear across all 240 rows.
        let vf = gst_video::VideoFrameRef::from_buffer_ref_readable(buf.as_ref(), &vinfo).unwrap();
        let y_plane = vf.plane_data(0).unwrap();
        for &row in &[10usize, 120, 230] {
            let left_y = y_plane[row * y_stride + 40];
            let right_y = y_plane[row * y_stride + (w - 40)];
            assert!(
                left_y > 170 && right_y < 80,
                "row {row} lost vertical split (left_y={left_y}, right_y={right_y}) — stride mismatch!"
            );
        }
    }
}
