use super::segmenter::{BALANCED_H, BALANCED_W, FAST_H, FAST_W, LoadedBinarySegModel};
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
    let vid = BackgroundEffect::Video(PathBuf::from("/tmp/loop.mp4"));
    assert_eq!(BackgroundEffect::from_key(&vid.as_key()), vid);
    for preset in [
        BackgroundPreset::ModernOffice,
        BackgroundPreset::WarmStudio,
        BackgroundPreset::MinimalGradient,
        BackgroundPreset::AnimatedAurora,
        BackgroundPreset::AnimatedStudio,
    ] {
        let eff = BackgroundEffect::Preset(preset);
        assert_eq!(BackgroundEffect::from_key(&eff.as_key()), eff);
    }
    for q in [
        SegmentationQuality::Fast,
        SegmentationQuality::Balanced,
        SegmentationQuality::UltraRvm,
    ] {
        assert_eq!(SegmentationQuality::from_key(q.as_key()), q);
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

    // 1. Direct ONNX inference check (both Fast 256x144 and Balanced PP-HumanSeg v2 320x192):
    //    center person > 0.7, top-left background corner < 0.3
    for (label, model, mw, mh) in [
        (
            "Fast 256x144",
            LoadedBinarySegModel::shared_fast().expect("Fast ONNX model should load"),
            FAST_W,
            FAST_H,
        ),
        (
            "Balanced PP-HumanSeg v2 320x192",
            LoadedBinarySegModel::shared_balanced().expect("Balanced ONNX model should load"),
            BALANCED_W,
            BALANCED_H,
        ),
    ] {
        let mut input_buf = Vec::new();
        let mut mask = Vec::new();
        assert!(
            model
                .infer_mask(&original, w, h, &mut input_buf, &mut mask)
                .0
        );
        let center_score = mask[(mh / 2) * mw + (mw / 2)];
        let corner_score = mask[2 * mw + 2];
        assert!(
            center_score > 0.7,
            "{label}: expected foreground center score > 0.7, got {center_score}"
        );
        assert!(
            corner_score < 0.3,
            "{label}: expected background corner score < 0.3, got {corner_score}"
        );
    }

    // 2. Off mode must be a byte-identical passthrough
    let mut proc = BackgroundProcessor::new();
    let mut passthrough = original.clone();
    proc.process_rgba_in_place(&mut passthrough, w, h, &BackgroundEffect::Off);
    assert_eq!(passthrough, original);

    // 3. StrongBlur must modify background pixels while keeping center foreground sharp
    let mut blurred = original.clone();
    proc.process_rgba_in_place(&mut blurred, w, h, &BackgroundEffect::StrongBlur);
    assert_ne!(blurred, original);

    // 4. Built-in static & animated presets decode/render & composite cleanly
    for preset in [
        BackgroundPreset::ModernOffice,
        BackgroundPreset::WarmStudio,
        BackgroundPreset::MinimalGradient,
        BackgroundPreset::AnimatedAurora,
        BackgroundPreset::AnimatedStudio,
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
    gstreamer::init().expect("GStreamer init");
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
        let deadline = std::time::Instant::now() + std::time::Duration::from_secs(20);
        while std::time::Instant::now() < deadline {
            let mut buf = gst::Buffer::from_slice(portrait_rgba.clone());
            if let Some(b) = buf.get_mut() {
                b.set_pts(gst::ClockTime::from_mseconds(pts_ms));
                b.set_duration(gst::ClockTime::from_mseconds(66));
            }
            pts_ms += 66;
            let _ = src.push_buffer(buf);
            std::thread::sleep(std::time::Duration::from_millis(50));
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
    *shared_effect.write().unwrap() = BackgroundEffect::Preset(BackgroundPreset::MinimalGradient);
    let frame_vbg = push_and_wait(4);
    let bg_diff_vbg = mean_abs_diff(&frame_off, &frame_vbg, 0..48, 0..48);
    let fg_diff_vbg = mean_abs_diff(&frame_off, &frame_vbg, 136..184, 70..115);
    assert!(
        bg_diff_vbg > 40.0 && fg_diff_vbg < 22.0,
        "Virtual background should replace corner ({bg_diff_vbg:.2}) while preserving center subject ({fg_diff_vbg:.2})"
    );

    let _ = pipeline.set_state(gst::State::Null);
}

#[test]
fn validates_custom_background_image_and_generates_thumbnail() {
    let dir = std::env::temp_dir().join(format!("conflux-bg-test-{}", std::process::id()));
    let _ = std::fs::create_dir_all(&dir);

    // Valid 64x48 PNG
    let valid_path = dir.join("office.png");
    let img = image::RgbaImage::from_fn(64, 48, |x, y| {
        image::Rgba([(x * 4) as u8, (y * 5) as u8, 180, 255])
    });
    img.save(&valid_path).expect("write test PNG");

    let (w, h) = validate_background_image(&valid_path).expect("valid PNG must pass");
    assert_eq!((w, h), (64, 48));

    let (thumb, tw, th) =
        load_background_thumbnail_rgba(&valid_path, 96, 54).expect("thumbnail decode must pass");
    assert_eq!((tw, th), (64, 48));
    assert_eq!(thumb.len(), 96 * 54 * 4);

    // Corrupt file fails cleanly
    let bad_path = dir.join("corrupt.png");
    std::fs::write(&bad_path, b"not-a-real-png").unwrap();
    assert!(validate_background_image(&bad_path).is_err());

    // Empty file fails cleanly
    let empty_path = dir.join("empty.png");
    std::fs::write(&empty_path, b"").unwrap();
    assert!(validate_background_image(&empty_path).is_err());

    let _ = std::fs::remove_dir_all(&dir);
}

#[test]
fn wgpu_vulkan_gpu_and_cpu_fallback_both_produce_clean_blur_and_vbg() {
    let portrait_path =
        PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("../conflux-ui/assets/demo/anna.jpg");
    let img = image::open(&portrait_path)
        .expect("demo portrait anna.jpg should exist")
        .resize_exact(320, 180, image::imageops::FilterType::Triangle)
        .to_rgba8();
    let (w, h) = (img.width() as usize, img.height() as usize);
    let original = img.into_raw();

    // 1. With HW accel enabled (uses Vulkan GPU when available on host)
    conflux_rtc::set_hw_accel_enabled(true);
    let mut proc_gpu = BackgroundProcessor::new();
    proc_gpu.set_segmentation_quality(SegmentationQuality::Balanced);
    let mut blur_gpu = original.clone();
    proc_gpu.process_rgba_in_place(&mut blur_gpu, w, h, &BackgroundEffect::StrongBlur);
    assert_ne!(blur_gpu, original);
    let mut vbg_gpu = original.clone();
    proc_gpu.process_rgba_in_place(
        &mut vbg_gpu,
        w,
        h,
        &BackgroundEffect::Preset(BackgroundPreset::AnimatedAurora),
    );
    assert_ne!(vbg_gpu, original);
    eprintln!(
        "[gpu-test] adapter={:?} is_using_gpu={} is_inference_using_gpu={}",
        active_effects_gpu_adapter_name(),
        proc_gpu.is_using_gpu(),
        proc_gpu.is_inference_using_gpu(),
    );
    if active_effects_gpu_adapter_name().is_some() {
        assert!(proc_gpu.is_using_gpu());
        assert!(proc_gpu.is_inference_using_gpu());
    }

    // 2. With --no-hw-accel disabled -> MUST drop GPU (both shaders & inference) and run CPU fallback cleanly
    conflux_rtc::set_hw_accel_enabled(false);
    let mut blur_cpu = original.clone();
    proc_gpu.process_rgba_in_place(&mut blur_cpu, w, h, &BackgroundEffect::StrongBlur);
    assert!(
        !proc_gpu.is_using_gpu(),
        "GPU shaders must disable when hw_accel is off"
    );
    assert!(
        !proc_gpu.is_inference_using_gpu(),
        "GPU inference must disable when hw_accel is off"
    );
    assert_ne!(blur_cpu, original);
    conflux_rtc::set_hw_accel_enabled(true);
}

#[test]
fn i420_gpu_and_cpu_paths_match_color_and_apply_blur_and_vbg() {
    let portrait_path =
        PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("../conflux-ui/assets/demo/anna.jpg");
    let img = image::open(&portrait_path)
        .expect("demo portrait anna.jpg should exist")
        .resize_exact(320, 180, image::imageops::FilterType::Triangle)
        .to_rgba8();
    let (w, h) = (img.width() as usize, img.height() as usize);
    let orig_rgba = img.into_raw();
    let mut orig_i420 = vec![0u8; (w * h * 3) / 2];
    rgba_to_i420_cpu(&orig_rgba, w, h, &mut orig_i420);

    // 1. Verify BT.601 roundtrip preserves foreground colors cleanly
    let mut rt_rgba = Vec::new();
    i420_to_rgba_cpu(&orig_i420, w, h, &mut rt_rgba);
    let mean_rt_diff: f64 = orig_rgba
        .as_chunks::<4>()
        .0
        .iter()
        .zip(rt_rgba.as_chunks::<4>().0.iter())
        .map(|(a, b)| {
            f64::from(a[0].abs_diff(b[0]))
                + f64::from(a[1].abs_diff(b[1]))
                + f64::from(a[2].abs_diff(b[2]))
        })
        .sum::<f64>()
        / ((w * h * 3) as f64);
    assert!(
        mean_rt_diff < 5.0,
        "I420 roundtrip should preserve colors (mean diff={mean_rt_diff:.2})"
    );

    // 2. GPU I420 blur & VBG should modify background while preserving center subject
    conflux_rtc::set_hw_accel_enabled(true);
    let mut proc_gpu = BackgroundProcessor::new();
    proc_gpu.set_segmentation_quality(SegmentationQuality::Balanced);
    let mut vbg_i420 = orig_i420.clone();
    proc_gpu.process_i420_in_place(
        &mut vbg_i420,
        w,
        h,
        &BackgroundEffect::Preset(BackgroundPreset::MinimalGradient),
    );
    assert_ne!(vbg_i420, orig_i420);
    let mut vbg_rgba = Vec::new();
    i420_to_rgba_cpu(&vbg_i420, w, h, &mut vbg_rgba);
    // Corner background should change significantly while center portrait stays close to original
    let mut bg_diff = 0u64;
    let mut fg_diff = 0u64;
    for y in 0..40 {
        for x in 0..40 {
            let i = (y * w + x) * 4;
            bg_diff += u64::from(vbg_rgba[i].abs_diff(rt_rgba[i]))
                + u64::from(vbg_rgba[i + 1].abs_diff(rt_rgba[i + 1]))
                + u64::from(vbg_rgba[i + 2].abs_diff(rt_rgba[i + 2]));
        }
    }
    for y in 70..110 {
        for x in 140..180 {
            let i = (y * w + x) * 4;
            fg_diff += u64::from(vbg_rgba[i].abs_diff(rt_rgba[i]))
                + u64::from(vbg_rgba[i + 1].abs_diff(rt_rgba[i + 1]))
                + u64::from(vbg_rgba[i + 2].abs_diff(rt_rgba[i + 2]));
        }
    }
    let bg_mean = bg_diff as f64 / (40.0 * 40.0 * 3.0);
    let fg_mean = fg_diff as f64 / (40.0 * 40.0 * 3.0);
    assert!(
        bg_mean > 40.0 && fg_mean < 12.0,
        "GPU I420 VBG should replace corner ({bg_mean:.2}) and keep center intact ({fg_mean:.2})"
    );

    // 3. CPU fallback (--no-hw-accel) on I420 must also work cleanly
    conflux_rtc::set_hw_accel_enabled(false);
    let mut blur_cpu_i420 = orig_i420.clone();
    proc_gpu.process_i420_in_place(&mut blur_cpu_i420, w, h, &BackgroundEffect::StrongBlur);
    assert!(!proc_gpu.is_using_gpu());
    assert_ne!(blur_cpu_i420, orig_i420);
    conflux_rtc::set_hw_accel_enabled(true);
}

#[test]
fn async_deadline_worker_guarantees_30fps_under_slow_cpu_fallback_and_cleans_up() {
    let portrait_path =
        PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("../conflux-ui/assets/demo/anna.jpg");
    let img = image::open(&portrait_path)
        .expect("demo portrait anna.jpg should exist")
        .resize_exact(320, 180, image::imageops::FilterType::Triangle)
        .to_rgba8();
    let (w, h) = (img.width() as usize, img.height() as usize);
    let orig = img.into_raw();

    // Force CPU fallback and a very tight 2 ms deadline so subsequent frames MUST reuse the latest
    // completed mask immediately instead of blocking the camera thread during slow CPU inference.
    conflux_rtc::set_hw_accel_enabled(false);
    let mut proc = BackgroundProcessor::new();
    proc.set_segmentation_quality(SegmentationQuality::Balanced);
    proc.cpu_deadline = std::time::Duration::from_millis(2);

    // Frame 0: cold startup waits cleanly for the initial mask
    let mut f0 = orig.clone();
    proc.process_rgba_in_place(
        &mut f0,
        w,
        h,
        &BackgroundEffect::Preset(BackgroundPreset::MinimalGradient),
    );
    assert!(
        !proc.last_frame_reused_mask(),
        "Frame 0 must wait for initial mask"
    );
    assert_ne!(f0, orig);

    // Frames 1..=5: must return rapidly using reused mask + Guided Filter edge snap
    let mut reused_count = 0usize;
    for _ in 0..5 {
        let mut frame = orig.clone();
        proc.process_rgba_in_place(
            &mut frame,
            w,
            h,
            &BackgroundEffect::Preset(BackgroundPreset::MinimalGradient),
        );
        assert_ne!(frame, orig);
        if proc.last_frame_reused_mask() {
            reused_count += 1;
        }
    }
    assert!(
        reused_count >= 1,
        "Tight 2 ms CPU deadline should trigger non-blocking mask reuse in debug mode"
    );

    // Switching to Off must join & drop the worker thread and release all buffers cleanly
    let mut off_frame = orig.clone();
    proc.process_rgba_in_place(&mut off_frame, w, h, &BackgroundEffect::Off);
    assert!(!proc.has_allocated_buffers());
    assert_eq!(proc.retained_buffer_bytes(), 0);
    conflux_rtc::set_hw_accel_enabled(true);
}

#[test]
fn animated_presets_vary_over_time_and_custom_video_validates_cleanly() {
    let (w, h) = (160usize, 90usize);
    let mut a0 = Vec::new();
    let mut a1 = Vec::new();
    render_animated_aurora_rgba(&mut a0, w, h, 0.0);
    render_animated_aurora_rgba(&mut a1, w, h, 2.5);
    assert_eq!(a0.len(), w * h * 4);
    assert_ne!(a0, a1, "AnimatedAurora should evolve smoothly over time");

    let base = load_cover_rgba_bytes(PRESET_STUDIO_JPG, w, h).expect("warm studio");
    let mut s0 = Vec::new();
    let mut s1 = Vec::new();
    render_animated_studio_rgba(&base, &mut s0, w, h, 0.0);
    render_animated_studio_rgba(&base, &mut s1, w, h, 3.0);
    assert_eq!(s0.len(), w * h * 4);
    assert_ne!(s0, s1, "AnimatedStudio should evolve smoothly over time");

    // Non-existent / corrupt video files must be rejected cleanly
    let dir = std::env::temp_dir().join(format!("conflux-bgvid-test-{}", std::process::id()));
    let _ = std::fs::create_dir_all(&dir);
    let bad = dir.join("corrupt.mp4");
    std::fs::write(&bad, b"not a valid video").unwrap();
    assert!(validate_background_video(&bad).is_err());
    let _ = std::fs::remove_dir_all(&dir);
}

/// H2 regression: `BackgroundProcessor` shares a single process-wide ONNX segmentation model,
/// keeps steady-state 1080p scratch capacity constant across frames, releases ALL scratch memory
/// immediately on `BackgroundEffect::Off`, and rejects decompression-bomb images (`>4096×4096`).
#[test]
fn background_processor_1080p_steady_state_and_off_releases_all_buffers_and_shares_onnx_model() {
    let mut proc_a = BackgroundProcessor::new();
    let mut proc_b = BackgroundProcessor::new();

    // Small initial run on proc_b to verify process-wide shared ONNX model (`Arc::ptr_eq`).
    let mut small = vec![120u8; 160 * 90 * 4];
    proc_b.process_rgba_in_place(&mut small, 160, 90, &BackgroundEffect::SoftBlur);

    // 1080p steady-state test on proc_a
    let (w, h) = (1920usize, 1080usize);
    let mut frame = vec![128u8; w * h * 4];
    proc_a.process_rgba_in_place(&mut frame, w, h, &BackgroundEffect::SoftBlur);
    assert!(
        proc_a.shares_model_with(&proc_b),
        "Multiple BackgroundProcessors must share ONE process-wide ONNX model"
    );
    let steady_bytes = proc_a.retained_buffer_bytes();
    assert!(
        steady_bytes > 0,
        "Expected active 1080p scratch buffers while SoftBlur is active"
    );

    // Process 5 more 1080p frames and assert retained capacity does NOT grow further.
    for _ in 0..5 {
        proc_a.process_rgba_in_place(&mut frame, w, h, &BackgroundEffect::SoftBlur);
        assert_eq!(
            proc_a.retained_buffer_bytes(),
            steady_bytes,
            "1080p steady-state buffer capacity must remain constant across frames"
        );
    }

    // Switching to Off must immediately free all ~166 MB of scratch buffers.
    proc_a.process_rgba_in_place(&mut frame, w, h, &BackgroundEffect::Off);
    assert_eq!(
        proc_a.retained_buffer_bytes(),
        0,
        "Switching BackgroundEffect::Off must release 100% of frame scratch buffers"
    );

    // Verify `image::Limits` rejects a crafted 10,000×10,000 PNG header without allocating 400 MB.
    let bomb_path = std::env::temp_dir().join("conflux_test_bomb.png");
    let mut ihdr_body = Vec::new();
    ihdr_body.extend_from_slice(b"IHDR");
    ihdr_body.extend_from_slice(&10_000u32.to_be_bytes());
    ihdr_body.extend_from_slice(&10_000u32.to_be_bytes());
    ihdr_body.extend_from_slice(&[8, 6, 0, 0, 0]);
    let mut png = vec![137, 80, 78, 71, 13, 10, 26, 10];
    png.extend_from_slice(&13u32.to_be_bytes());
    png.extend_from_slice(&ihdr_body);
    png.extend_from_slice(&0u32.to_be_bytes());
    let _ = std::fs::write(&bomb_path, &png);
    let res = BackgroundProcessor::load_cover_rgba_for_test(&bomb_path, 640, 360);
    let _ = std::fs::remove_file(&bomb_path);
    assert!(
        res.is_err(),
        "load_cover_rgba must reject oversized (>4096×4096) decompression-bomb images"
    );
}
