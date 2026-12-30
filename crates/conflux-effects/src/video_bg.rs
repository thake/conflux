//! Looping video virtual backgrounds (`.mp4` / `.webm` / `.mov` / `.mkv` via GStreamer)
//! plus 2 zero-bloat, seamlessly looping built-in animated background presets:
//! - **Ambient Aurora**: smooth deep twilight gradient with flowing northern-lights waves.
//! - **Soft Daylight Motion**: warm architectural studio backdrop with gently drifting sunlit bokeh orbs.

use gstreamer as gst;
use gstreamer::prelude::*;
use gstreamer_video::VideoFrameExt;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex};
use tracing::warn;

/// Maximum on-disk file size accepted for custom looping video backgrounds (100 MiB).
pub const MAX_BACKGROUND_VIDEO_BYTES: u64 = 100 * 1024 * 1024;

/// Local RAII teardown guard resetting a GStreamer pipeline to `Null` on drop unless disarmed.
struct NullOnDropGuard<'a>(Option<&'a gst::Pipeline>);

impl<'a> NullOnDropGuard<'a> {
    fn new(pipeline: &'a gst::Pipeline) -> Self {
        Self(Some(pipeline))
    }

    fn disarm(mut self) {
        self.0 = None;
    }
}

impl Drop for NullOnDropGuard<'_> {
    fn drop(&mut self) {
        if let Some(p) = self.0.take() {
            let _ = p.set_state(gst::State::Null);
        }
    }
}

/// Renders a seamlessly looping **Ambient Aurora** RGBA frame at any `(width, height)` for `t_secs`.
pub(super) fn render_animated_aurora_rgba(
    out: &mut Vec<u8>,
    width: usize,
    height: usize,
    t_secs: f32,
) {
    let n = width * height;
    out.resize(n * 4, 255);
    if n == 0 {
        return;
    }
    let inv_w = 1.0 / width.max(1) as f32;
    let inv_h = 1.0 / height.max(1) as f32;

    // Precompute horizontal wave terms once per frame (O(W) trig instead of O(W*H))
    let mut sin_x1 = Vec::with_capacity(width);
    let mut sin_x2 = Vec::with_capacity(width);
    let mut cos_x3 = Vec::with_capacity(width);
    for x in 0..width {
        let fx = x as f32 * inv_w;
        sin_x1.push((fx * 4.2 + t_secs * 0.45).sin());
        sin_x2.push((fx * 7.5 - t_secs * 0.32).sin());
        cos_x3.push((fx * 2.8 + t_secs * 0.22).cos());
    }

    for y in 0..height {
        let fy = y as f32 * inv_h;
        // Deep Nordic twilight base gradient
        let base_r = 10.0 + fy * 16.0;
        let base_g = 18.0 + fy * 24.0;
        let base_b = 38.0 + fy * 34.0;
        let row_off = y * width * 4;

        for x in 0..width {
            // Flowing ribbon curtain bands across upper-mid sky
            let ribbon1 = 0.34 + 0.14 * sin_x1[x] + 0.06 * sin_x2[x];
            let ribbon2 = 0.52 + 0.12 * cos_x3[x] - 0.07 * sin_x1[x];
            let d1 = (fy - ribbon1) * 5.2;
            let d2 = (fy - ribbon2) * 4.4;
            let glow1 = (-d1 * d1).exp();
            let glow2 = (-d2 * d2).exp();

            // Emerald/teal upper ribbon + violet/indigo lower ribbon
            let r = (base_r + glow1 * 28.0 + glow2 * 86.0).clamp(0.0, 255.0) as u8;
            let g = (base_g + glow1 * 158.0 + glow2 * 62.0).clamp(0.0, 255.0) as u8;
            let b = (base_b + glow1 * 134.0 + glow2 * 168.0).clamp(0.0, 255.0) as u8;
            let idx = row_off + x * 4;
            out[idx] = r;
            out[idx + 1] = g;
            out[idx + 2] = b;
            out[idx + 3] = 255;
        }
    }
}

/// Renders a seamlessly looping **Soft Daylight Motion** frame by layering gentle warm drifting
/// sunlight ribbons and floating soft bokeh orbs over the cover-scaled `WarmStudio` backdrop.
pub(super) fn render_animated_studio_rgba(
    base_studio_rgba: &[u8],
    out: &mut Vec<u8>,
    width: usize,
    height: usize,
    t_secs: f32,
) {
    let n = width * height;
    if n == 0 || base_studio_rgba.len() < n * 4 {
        return;
    }
    out.resize(n * 4, 255);
    out[..n * 4].copy_from_slice(&base_studio_rgba[..n * 4]);

    let w_f = width as f32;
    let h_f = height as f32;

    // 5 soft warm drifting sunlight bokeh orbs
    const ORB_SPECS: [(f32, f32, f32, f32, f32, f32); 5] = [
        // (cx0, cy0, speed_x, speed_y, radius_frac, intensity)
        (0.18, 0.28, 0.045, 0.025, 0.14, 0.22),
        (0.82, 0.24, -0.038, 0.030, 0.16, 0.20),
        (0.68, 0.65, 0.030, -0.028, 0.12, 0.17),
        (0.26, 0.70, -0.025, -0.022, 0.11, 0.16),
        (0.50, 0.18, 0.032, 0.018, 0.18, 0.14),
    ];

    for (k, &(cx0, cy0, sx, sy, rf, inten)) in ORB_SPECS.iter().enumerate() {
        let phase = k as f32 * 1.37;
        let cx = ((cx0 + 0.12 * (t_secs * sx * 6.0 + phase).sin()) * w_f).clamp(0.0, w_f);
        let cy = ((cy0 + 0.10 * (t_secs * sy * 6.0 + phase * 1.4).cos()) * h_f).clamp(0.0, h_f);
        let rad = (rf * h_f).max(16.0);
        let inv_r2 = 1.0 / (rad * rad);
        let pulse = 0.78 + 0.22 * (t_secs * 0.7 + phase).sin();
        let gain = inten * pulse;

        let x0 = ((cx - rad).floor().max(0.0)) as usize;
        let x1 = ((cx + rad).ceil().min(w_f)) as usize;
        let y0 = ((cy - rad).floor().max(0.0)) as usize;
        let y1 = ((cy + rad).ceil().min(h_f)) as usize;

        for y in y0..y1 {
            let dy = y as f32 - cy;
            let dy2 = dy * dy;
            let row = y * width * 4;
            for x in x0..x1 {
                let dx = x as f32 - cx;
                let d2 = (dx * dx + dy2) * inv_r2;
                if d2 >= 1.0 {
                    continue;
                }
                let falloff = (1.0 - d2) * (1.0 - d2) * gain;
                let idx = row + x * 4;
                // Warm golden daylight additive bloom
                out[idx] = (f32::from(out[idx]) + 255.0 * falloff).min(255.0) as u8;
                out[idx + 1] = (f32::from(out[idx + 1]) + 228.0 * falloff).min(255.0) as u8;
                out[idx + 2] = (f32::from(out[idx + 2]) + 178.0 * falloff).min(255.0) as u8;
            }
        }
    }
}

/// Validates a custom video file (`.mp4`/`.webm`/`.mov`/`.mkv`) and returns `(width, height)`.
pub fn validate_background_video(path: &Path) -> Result<(u32, u32), String> {
    let (_, w, h) = load_background_video_thumbnail_rgba(path, 96, 54)?;
    Ok((w, h))
}

/// Decodes the first video frame of a custom video file via GStreamer and cover-scales a thumbnail
/// `(rgba, orig_width, orig_height)` for Settings UI and auto-assign rule rows.
pub fn load_background_video_thumbnail_rgba(
    path: &Path,
    thumb_w: usize,
    thumb_h: usize,
) -> Result<(Vec<u8>, u32, u32), String> {
    let meta = std::fs::metadata(path).map_err(|e| format!("Cannot read video: {e}"))?;
    if meta.len() == 0 {
        return Err("Selected video file is empty".into());
    }
    if meta.len() > MAX_BACKGROUND_VIDEO_BYTES {
        return Err("Video exceeds the 100 MiB limit".into());
    }
    let _ = gst::init();

    let pipeline = gst::Pipeline::with_name("conflux-bg-video-thumb");
    let src = gst::ElementFactory::make("filesrc")
        .property("location", path.to_string_lossy().as_ref())
        .build()
        .map_err(|_| "GStreamer filesrc missing".to_string())?;
    let decode = gst::ElementFactory::make("decodebin")
        .build()
        .map_err(|_| "GStreamer decodebin missing".to_string())?;
    let conv = gst::ElementFactory::make("videoconvert")
        .build()
        .map_err(|_| "GStreamer videoconvert missing".to_string())?;
    let caps = gst::Caps::builder("video/x-raw")
        .field("format", "RGBA")
        .build();
    let capsfilter = gst::ElementFactory::make("capsfilter")
        .property("caps", &caps)
        .build()
        .map_err(|_| "GStreamer capsfilter missing".to_string())?;
    let sink = gst::ElementFactory::make("appsink")
        .property("sync", false)
        .property("max-buffers", 1u32)
        .build()
        .map_err(|_| "GStreamer appsink missing".to_string())?
        .downcast::<gstreamer_app::AppSink>()
        .map_err(|_| "not an AppSink".to_string())?;

    pipeline
        .add_many([&src, &decode, &conv, &capsfilter, sink.upcast_ref()])
        .map_err(|e| e.to_string())?;
    src.link(&decode).map_err(|e| e.to_string())?;
    gst::Element::link_many([&conv, &capsfilter, sink.upcast_ref()]).map_err(|e| e.to_string())?;

    let conv_weak = conv.downgrade();
    decode.connect_pad_added(move |_, src_pad| {
        let is_video = src_pad
            .current_caps()
            .or_else(|| Some(src_pad.query_caps(None)))
            .and_then(|c| c.structure(0).map(|s| s.name().starts_with("video/")))
            .unwrap_or(false);
        if !is_video {
            return;
        }
        if let Some(conv_el) = conv_weak.upgrade()
            && let Some(sink_pad) = conv_el.static_pad("sink")
            && !sink_pad.is_linked()
        {
            let _ = src_pad.link(&sink_pad);
        }
    });

    let _guard = NullOnDropGuard::new(&pipeline);
    pipeline
        .set_state(gst::State::Paused)
        .map_err(|e| format!("Cannot decode video: {e}"))?;
    let sample = sink
        .try_pull_preroll(gst::ClockTime::from_seconds(5))
        .ok_or_else(|| "No decodable video stream found in file".to_string())?;
    let caps = sample
        .caps()
        .ok_or_else(|| "Missing decoded video caps".to_string())?;
    let vinfo = gstreamer_video::VideoInfo::from_caps(caps)
        .map_err(|_| "Invalid decoded video caps".to_string())?;
    let orig_w = vinfo.width().max(1);
    let orig_h = vinfo.height().max(1);
    let buf = sample
        .buffer()
        .ok_or_else(|| "Missing decoded video buffer".to_string())?;
    let vframe = gstreamer_video::VideoFrameRef::from_buffer_ref_readable(buf, &vinfo)
        .map_err(|_| "Cannot map decoded video frame".to_string())?;
    let stride = vframe.plane_stride()[0];
    if stride <= 0 {
        return Err("Invalid decoded video row stride".to_string());
    }
    let stride = stride as usize;
    let row_bytes = (orig_w as usize) * 4;
    let plane = vframe
        .plane_data(0)
        .map_err(|_| "Missing decoded video RGBA plane".to_string())?;
    let mut tight = Vec::with_capacity(row_bytes * (orig_h as usize));
    for y in 0..(orig_h as usize) {
        let start = y * stride;
        let end = start + row_bytes;
        if end > plane.len() {
            return Err("Truncated decoded video frame".to_string());
        }
        tight.extend_from_slice(&plane[start..end]);
    }
    drop(vframe);
    drop(sample);
    drop(_guard);

    let img = image::RgbaImage::from_raw(orig_w, orig_h, tight)
        .ok_or_else(|| "Invalid decoded video frame dimensions".to_string())?;

    let dyn_img = image::DynamicImage::ImageRgba8(img);
    let resized = dyn_img.resize_to_fill(
        thumb_w.max(1) as u32,
        thumb_h.max(1) as u32,
        image::imageops::FilterType::Triangle,
    );
    Ok((resized.to_rgba8().into_raw(), orig_w, orig_h))
}

/// Seamless looping GStreamer video player providing non-blocking RGBA background frames
/// at the exact camera resolution `(width, height)`.
pub(super) struct VideoBackgroundPlayer {
    pub(super) path: PathBuf,
    pub(super) width: usize,
    pub(super) height: usize,
    pipeline: gst::Pipeline,
    latest_frame: Arc<Mutex<Vec<u8>>>,
    stop_flag: Arc<AtomicBool>,
    loop_thread: Option<std::thread::JoinHandle<()>>,
}

impl VideoBackgroundPlayer {
    pub(super) fn start(path: &Path, width: usize, height: usize) -> Result<Self, String> {
        let meta = std::fs::metadata(path).map_err(|e| format!("Cannot read video: {e}"))?;
        if meta.len() == 0 || meta.len() > MAX_BACKGROUND_VIDEO_BYTES {
            return Err("Video file is empty or exceeds 100 MiB".into());
        }
        let _ = gst::init();
        let pipeline = gst::Pipeline::with_name("conflux-bg-video-loop");
        let start_guard = NullOnDropGuard::new(&pipeline);
        let src = gst::ElementFactory::make("filesrc")
            .property("location", path.to_string_lossy().as_ref())
            .build()
            .map_err(|_| "filesrc missing".to_string())?;
        let decode = gst::ElementFactory::make("decodebin")
            .build()
            .map_err(|_| "decodebin missing".to_string())?;
        let queue = gst::ElementFactory::make("queue")
            .property("max-size-buffers", 3u32)
            .build()
            .map_err(|_| "queue missing".to_string())?;
        let conv = gst::ElementFactory::make("videoconvert")
            .build()
            .map_err(|_| "videoconvert missing".to_string())?;
        let scale = gst::ElementFactory::make("videoscale")
            .build()
            .map_err(|_| "videoscale missing".to_string())?;
        let out_caps = gst::Caps::builder("video/x-raw")
            .field("format", "RGBA")
            .field("width", width as i32)
            .field("height", height as i32)
            .build();
        let capsfilter = gst::ElementFactory::make("capsfilter")
            .property("caps", &out_caps)
            .build()
            .map_err(|_| "capsfilter missing".to_string())?;
        let sink = gst::ElementFactory::make("appsink")
            .property("sync", true)
            .property("max-buffers", 2u32)
            .property("drop", true)
            .build()
            .map_err(|_| "appsink missing".to_string())?
            .downcast::<gstreamer_app::AppSink>()
            .map_err(|_| "not AppSink".to_string())?;

        pipeline
            .add_many([
                &src,
                &decode,
                &queue,
                &conv,
                &scale,
                &capsfilter,
                sink.upcast_ref(),
            ])
            .map_err(|e| e.to_string())?;
        src.link(&decode).map_err(|e| e.to_string())?;
        gst::Element::link_many([&queue, &conv, &scale, &capsfilter, sink.upcast_ref()])
            .map_err(|e| e.to_string())?;

        let q_weak = queue.downgrade();
        decode.connect_pad_added(move |_, src_pad| {
            let is_video = src_pad
                .current_caps()
                .or_else(|| Some(src_pad.query_caps(None)))
                .and_then(|c| c.structure(0).map(|s| s.name().starts_with("video/")))
                .unwrap_or(false);
            if !is_video {
                return;
            }
            if let Some(q_el) = q_weak.upgrade()
                && let Some(sink_pad) = q_el.static_pad("sink")
                && !sink_pad.is_linked()
            {
                let _ = src_pad.link(&sink_pad);
            }
        });

        let expected_bytes = width * height * 4;
        let row_bytes = width * 4;
        let latest_frame = Arc::new(Mutex::new(Vec::<u8>::new()));
        let frame_cb = Arc::clone(&latest_frame);
        sink.set_callbacks(
            gstreamer_app::AppSinkCallbacks::builder()
                .new_sample(move |appsink| {
                    let sample = appsink.pull_sample().map_err(|_| gst::FlowError::Eos)?;
                    let caps = sample.caps().ok_or(gst::FlowError::Error)?;
                    let info = gstreamer_video::VideoInfo::from_caps(caps)
                        .map_err(|_| gst::FlowError::Error)?;
                    let buf = sample.buffer().ok_or(gst::FlowError::Error)?;
                    let vframe =
                        gstreamer_video::VideoFrameRef::from_buffer_ref_readable(buf, &info)
                            .map_err(|_| gst::FlowError::Error)?;
                    let Ok(stride) = usize::try_from(vframe.plane_stride()[0]) else {
                        return Ok(gst::FlowSuccess::Ok);
                    };
                    let src_data = vframe.plane_data(0).map_err(|_| gst::FlowError::Error)?;
                    if stride >= row_bytes
                        && src_data.len() >= (height.saturating_sub(1)) * stride + row_bytes
                        && let Ok(mut g) = frame_cb.lock()
                    {
                        g.resize(expected_bytes, 255);
                        if stride == row_bytes {
                            g.copy_from_slice(&src_data[..expected_bytes]);
                        } else {
                            for y in 0..height {
                                let s = y * stride;
                                let d = y * row_bytes;
                                g[d..d + row_bytes].copy_from_slice(&src_data[s..s + row_bytes]);
                            }
                        }
                    }
                    Ok(gst::FlowSuccess::Ok)
                })
                .build(),
        );

        pipeline
            .set_state(gst::State::Playing)
            .map_err(|e| format!("Failed to play background video: {e}"))?;
        start_guard.disarm();

        let stop_flag = Arc::new(AtomicBool::new(false));
        let stop_t = Arc::clone(&stop_flag);
        let pipe_weak = pipeline.downgrade();
        let loop_thread = std::thread::Builder::new()
            .name("conflux-bg-video-loop".into())
            .spawn(move || {
                while !stop_t.load(Ordering::Relaxed) {
                    let Some(p) = pipe_weak.upgrade() else {
                        break;
                    };
                    let Some(bus) = p.bus() else {
                        break;
                    };
                    if let Some(msg) = bus.timed_pop_filtered(
                        Some(gst::ClockTime::from_mseconds(200)),
                        &[gst::MessageType::Eos, gst::MessageType::Error],
                    ) {
                        match msg.view() {
                            gst::MessageView::Eos(_) => {
                                let _ = p.seek_simple(
                                    gst::SeekFlags::FLUSH | gst::SeekFlags::KEY_UNIT,
                                    gst::ClockTime::ZERO,
                                );
                            }
                            gst::MessageView::Error(err) => {
                                warn!(
                                    error = %err.error(),
                                    "Background video loop playback error"
                                );
                                break;
                            }
                            _ => {}
                        }
                    }
                }
            })
            .ok();

        Ok(Self {
            path: path.to_path_buf(),
            width,
            height,
            pipeline,
            latest_frame,
            stop_flag,
            loop_thread,
        })
    }

    /// Copies the latest decoded RGBA video frame into `dst`. Returns `true` if a frame is ready.
    pub(super) fn copy_latest_frame(&self, dst: &mut Vec<u8>) -> bool {
        let expected = self.width * self.height * 4;
        if let Ok(g) = self.latest_frame.lock()
            && g.len() == expected
        {
            dst.resize(expected, 255);
            dst.copy_from_slice(&g);
            return true;
        }
        false
    }
}

impl Drop for VideoBackgroundPlayer {
    fn drop(&mut self) {
        self.stop_flag.store(true, Ordering::Relaxed);
        let _ = self.pipeline.set_state(gst::State::Null);
        if let Some(h) = self.loop_thread.take() {
            let _ = h.join();
        }
    }
}
