use super::*;

/// Builds the best available video encoder for `codec`, preferring verified GPU hardware
/// acceleration when `allow_hw` is `true`, and falling back transparently to CPU encoders.
pub fn build_video_encoder(
    codec: VideoCodec,
    initial_bitrate_bps: u32,
    keyframe_interval: i32,
    allow_hw: bool,
) -> Result<BuiltVideoEncoder> {
    if allow_hw && !is_hw_accel_force_disabled() {
        let caps = probe_capabilities();
        let hw_name = match codec {
            VideoCodec::H264 => caps.h264_enc.as_deref(),
            VideoCodec::Vp8 => caps.vp8_enc.as_deref(),
            VideoCodec::Vp9 => caps.vp9_enc.as_deref(),
            VideoCodec::Av1 => caps.av1_enc.as_deref(),
        };
        if let Some(name) = hw_name
            && let Ok(built) =
                make_configured_encoder(name, codec, initial_bitrate_bps, keyframe_interval, true)
        {
            return Ok(built);
        }
    }

    // Software fallbacks
    match codec {
        VideoCodec::H264 => {
            if let Ok(built) = make_configured_encoder(
                "x264enc",
                VideoCodec::H264,
                initial_bitrate_bps,
                keyframe_interval,
                false,
            ) {
                return Ok(built);
            }
            make_configured_encoder(
                "openh264enc",
                VideoCodec::H264,
                initial_bitrate_bps,
                keyframe_interval,
                false,
            )
        }
        VideoCodec::Vp8 => make_configured_encoder(
            "vp8enc",
            VideoCodec::Vp8,
            initial_bitrate_bps,
            keyframe_interval,
            false,
        ),
        VideoCodec::Vp9 => make_configured_encoder(
            "vp9enc",
            VideoCodec::Vp9,
            initial_bitrate_bps,
            keyframe_interval,
            false,
        ),
        VideoCodec::Av1 => {
            // Prefer `av1enc` (libaom `usage-profile=realtime, lag-in-frames=0`) for zero-lag
            // interactive WebRTC AV1, falling back to `svtav1enc` (capped CRF).
            if let Ok(built) = make_configured_encoder(
                "av1enc",
                VideoCodec::Av1,
                initial_bitrate_bps,
                keyframe_interval,
                false,
            ) {
                return Ok(built);
            }
            make_configured_encoder(
                "svtav1enc",
                VideoCodec::Av1,
                initial_bitrate_bps,
                keyframe_interval,
                false,
            )
        }
    }
}

pub(super) fn has_prop(elem: &gst::Element, name: &str) -> bool {
    elem.find_property(name).is_some()
}

/// Non-panicking replacement for `elem.set_property_from_str(prop, val)` so driver-dynamic
/// VA-API/NVENC `GEnum` properties (e.g. `rate-control=cbr` on drivers exposing only `cqp`/`vbr`,
/// or deprecated NVENC `preset=low-latency-hq` on SDK 11+) never panic and poison `OnceLock`.
pub(super) fn try_set_property_from_str(elem: &gst::Element, prop: &str, val_str: &str) -> bool {
    let Some(pspec) = elem.find_property(prop) else {
        return false;
    };
    let Ok(val) = gst::glib::Value::deserialize(val_str, pspec.value_type()) else {
        debug!(
            element = %elem.name(),
            prop,
            val_str,
            "Skipping unsupported GStreamer enum/string property value"
        );
        return false;
    };
    elem.set_property_from_value(prop, &val);
    true
}

/// Applies content- and resolution-aware software libvpx tuning matching Chromium/libwebrtc
/// (`libvpx_vp8_encoder.cc`) and GStreamer real-time WebRTC best practices, without affecting
/// hardware encoders or non-VPX codecs.
///
/// - **All real-time WebRTC VPX streams:** `end-usage = "cbr"`, `lag-in-frames = 0`,
///   `undershoot = 100`, `buffer-initial-size = 500`, `buffer-optimal-size = 600`,
///   `buffer-size = 1000`, `min-quantizer = 2`, `max-quantizer = 56`.
/// - **Screenshare (`is_screenshare == true`):** `cpu-used = 8`, `static-threshold = 100`
///   (skips unchanged desktop macroblocks), `token-partitions = "4"` (VP8) / `tile-columns = 2`
///   (VP9) across `threads = min(cpus, 4)`, `noise-sensitivity = 0` (crisp UI/text edges),
///   `keyframe-max-dist = 300`, `overshoot = 25`, `max-intra-bitrate = 600` (bounded sharp QHD
///   keyframes without UDP burst drops), and `dropframe-threshold = 0` (pre-encoder
///   `BitrateFrameDropper` handles drops cleanly).
/// - **Webcam / simulcast layers:** `cpu-used = 6`, `static-threshold = 1`, `overshoot = 15`,
///   `threads = 1` / `token-partitions = "2"` below 480p or `min(cpus, 2)` /
///   `token-partitions = "4"` at HD.
pub fn tune_vpx_encoder(built: &BuiltVideoEncoder, is_screenshare: bool, height: i32) {
    if built.is_hardware || !matches!(built.element_name.as_str(), "vp8enc" | "vp9enc") {
        return;
    }
    let cpus = std::thread::available_parallelism()
        .map(|n| n.get() as i32)
        .unwrap_or(2)
        .max(1);
    let (cpu_used, static_threshold, threads, token_partitions, overshoot) = if is_screenshare {
        (8i32, 100i32, cpus.min(4), "4", 25i32)
    } else if height < 480 {
        (6i32, 1i32, 1i32, "2", 15i32)
    } else {
        (6i32, 1i32, cpus.min(2), "4", 15i32)
    };
    if has_prop(&built.element, "cpu-used") {
        built.element.set_property("cpu-used", cpu_used);
    }
    if has_prop(&built.element, "static-threshold") {
        built
            .element
            .set_property("static-threshold", static_threshold);
    }
    if has_prop(&built.element, "threads") {
        built.element.set_property("threads", threads);
    }
    try_set_property_from_str(&built.element, "token-partitions", token_partitions);
    if built.element_name == "vp9enc" && has_prop(&built.element, "tile-columns") {
        let tile_cols = if threads >= 4 { 2i32 } else { 1i32 };
        built.element.set_property("tile-columns", tile_cols);
    }
    try_set_property_from_str(&built.element, "end-usage", "cbr");
    if has_prop(&built.element, "lag-in-frames") {
        built.element.set_property("lag-in-frames", 0i32);
    }
    for (prop, val) in [
        ("undershoot", 100i32),
        ("overshoot", overshoot),
        ("buffer-initial-size", 500i32),
        ("buffer-optimal-size", 600i32),
        ("buffer-size", 1000i32),
        ("min-quantizer", 2i32),
        ("max-quantizer", 56i32),
    ] {
        if has_prop(&built.element, prop) {
            built.element.set_property(prop, val);
        }
    }
    if is_screenshare {
        for (prop, val) in [
            ("noise-sensitivity", 0i32),
            ("keyframe-max-dist", 300i32),
            ("max-intra-bitrate", 600i32),
            ("dropframe-threshold", 0i32),
        ] {
            if has_prop(&built.element, prop) {
                built.element.set_property(prop, val);
            }
        }
    }
}

#[cfg(test)]
mod vpx_tune_tests {
    use super::*;

    #[test]
    fn tune_vpx_encoder_distinguishes_screenshare_sd_and_hd_webcams() {
        let _ = gst::init();
        let Ok(enc) = make_configured_encoder("vp8enc", VideoCodec::Vp8, 2_500_000, 30, false)
        else {
            return;
        };
        tune_vpx_encoder(&enc, true, 1440);
        assert_eq!(enc.element.property::<i32>("cpu-used"), 8);
        assert_eq!(enc.element.property::<i32>("static-threshold"), 100);
        assert_eq!(enc.element.property::<i32>("noise-sensitivity"), 0);
        assert_eq!(enc.element.property::<i32>("keyframe-max-dist"), 300);
        assert_eq!(enc.element.property::<i32>("lag-in-frames"), 0);
        assert_eq!(enc.element.property::<i32>("overshoot"), 25);
        assert_eq!(enc.element.property::<i32>("undershoot"), 100);
        assert_eq!(enc.element.property::<i32>("buffer-initial-size"), 500);
        assert_eq!(enc.element.property::<i32>("buffer-optimal-size"), 600);
        assert_eq!(enc.element.property::<i32>("buffer-size"), 1000);
        assert_eq!(enc.element.property::<i32>("min-quantizer"), 2);
        assert_eq!(enc.element.property::<i32>("max-quantizer"), 56);
        assert_eq!(enc.element.property::<i32>("max-intra-bitrate"), 600);
        assert_eq!(enc.element.property::<i32>("dropframe-threshold"), 0);
        let ss_threads = enc.element.property::<i32>("threads");
        assert!((1..=4).contains(&ss_threads));

        tune_vpx_encoder(&enc, false, 360);
        assert_eq!(enc.element.property::<i32>("cpu-used"), 6);
        assert_eq!(enc.element.property::<i32>("static-threshold"), 1);
        assert_eq!(enc.element.property::<i32>("overshoot"), 15);
        assert_eq!(enc.element.property::<i32>("threads"), 1);

        tune_vpx_encoder(&enc, false, 720);
        assert_eq!(enc.element.property::<i32>("cpu-used"), 6);
        assert_eq!(enc.element.property::<i32>("static-threshold"), 1);
        assert_eq!(enc.element.property::<i32>("overshoot"), 15);
        let hd_threads = enc.element.property::<i32>("threads");
        assert!((1..=2).contains(&hd_threads));
    }

    #[test]
    fn software_encoder_and_decoder_builders_succeed_and_prop_helper_is_type_safe() {
        let _ = gst::init();
        // Software VP8 encode/decode must always work with hardware acceleration disabled
        if gst::ElementFactory::find("vp8enc").is_some() {
            let enc = build_video_encoder(VideoCodec::Vp8, 1_000_000, 30, false)
                .expect("software VP8 encoder must build when hw_accel=false");
            assert!(!enc.is_hardware);
            // `set_prop_u32_or_i32` handles i32 properties (`cpu-used`) and ignores missing props
            set_prop_u32_or_i32(&enc.element, "cpu-used", 5);
            set_prop_u32_or_i32(&enc.element, "nonexistent-prop-xyz", 1);
            assert_eq!(enc.element.property::<i32>("cpu-used"), 5);
        }
        if gst::ElementFactory::find("vp8dec").is_some() {
            let dec = build_video_decoder(VideoCodec::Vp8, false)
                .expect("software VP8 decoder must build when hw_accel=false");
            assert!(!dec.is_hardware);
        }
    }
}

pub(super) fn set_prop_u32_or_i32(elem: &gst::Element, prop: &str, val: u32) {
    let Some(pspec) = elem.find_property(prop) else {
        return;
    };
    let ty = pspec.value_type();
    if ty == gst::glib::Type::U32 {
        elem.set_property(prop, val);
    } else if ty == gst::glib::Type::I32 {
        elem.set_property(prop, val.min(i32::MAX as u32) as i32);
    } else if ty == gst::glib::Type::U64 {
        elem.set_property(prop, u64::from(val));
    } else if ty == gst::glib::Type::I64 {
        elem.set_property(prop, i64::from(val));
    }
}

pub(super) fn make_configured_encoder(
    name: &str,
    codec: VideoCodec,
    initial_bitrate_bps: u32,
    keyframe_interval: i32,
    is_hardware: bool,
) -> Result<BuiltVideoEncoder> {
    let elem = gst::ElementFactory::make(name)
        .build()
        .map_err(|_| MediaError::MissingElement(name.to_string()))?;

    let kbps = (initial_bitrate_bps / 1000).clamp(64, 12_000);
    let gop = keyframe_interval.max(15) as u32;
    let host_cpus = std::thread::available_parallelism()
        .map(|n| n.get() as u32)
        .unwrap_or(2);
    let sw_threads = host_cpus.clamp(1, 4);

    let (input_format, bitrate_ctrl) = match name {
        "x264enc" => {
            try_set_property_from_str(&elem, "tune", "zerolatency");
            try_set_property_from_str(&elem, "speed-preset", "ultrafast");
            set_prop_u32_or_i32(&elem, "bitrate", kbps);
            set_prop_u32_or_i32(&elem, "key-int-max", gop);
            set_prop_u32_or_i32(&elem, "threads", sw_threads);
            if has_prop(&elem, "sliced-threads") {
                elem.set_property("sliced-threads", sw_threads > 1);
            }
            if has_prop(&elem, "aud") {
                elem.set_property("aud", false);
            }
            set_prop_u32_or_i32(&elem, "bframes", 0);
            if has_prop(&elem, "option-string") {
                elem.set_property("option-string", "ref=1:rc-lookahead=0:b-pyramid=none");
            }
            ("I420", BitrateControl::KbpsU32("bitrate"))
        }
        "openh264enc" => {
            set_prop_u32_or_i32(
                &elem,
                "bitrate",
                initial_bitrate_bps.clamp(64_000, 12_000_000),
            );
            set_prop_u32_or_i32(&elem, "gop-size", gop);
            try_set_property_from_str(&elem, "usage-type", "camera");
            ("I420", BitrateControl::BpsU32("bitrate"))
        }
        "vp8enc" | "vp9enc" => {
            elem.set_property("deadline", 1i64);
            set_prop_u32_or_i32(&elem, "cpu-used", 6);
            set_prop_u32_or_i32(&elem, "keyframe-max-dist", gop);
            if name == "vp9enc" && has_prop(&elem, "row-mt") {
                elem.set_property("row-mt", true);
            }
            let init_vpx_bps = if name == "vp9enc" {
                initial_bitrate_bps.clamp(90_000, 12_000_000)
            } else {
                initial_bitrate_bps.clamp(64_000, 12_000_000)
            };
            set_prop_u32_or_i32(&elem, "target-bitrate", init_vpx_bps);
            try_set_property_from_str(&elem, "error-resilient", "default");
            // Enable 3-layer Temporal Scalability (L1T3 SVC) on VP9 with strict per-frame
            // reference/update flags so SFUs can drop T2/T1 frames cleanly without corrupting T0.
            if name == "vp9enc" && has_prop(&elem, "temporal-scalability-number-layers") {
                elem.set_property("temporal-scalability-number-layers", 3i32);
                if has_prop(&elem, "temporal-scalability-periodicity") {
                    elem.set_property("temporal-scalability-periodicity", 4i32);
                }
                if has_prop(&elem, "temporal-scalability-rate-decimator") {
                    let dec = gst::glib::ValueArray::new([
                        4i32.to_value(),
                        2i32.to_value(),
                        1i32.to_value(),
                    ]);
                    elem.set_property("temporal-scalability-rate-decimator", dec);
                }
                if has_prop(&elem, "temporal-scalability-layer-id") {
                    let lids = gst::glib::ValueArray::new([
                        0i32.to_value(),
                        2i32.to_value(),
                        1i32.to_value(),
                        2i32.to_value(),
                    ]);
                    elem.set_property("temporal-scalability-layer-id", lids);
                }
                if let Some(pspec) = elem.find_property("temporal-scalability-layer-flags") {
                    let flags_str = "<(GstVPXEncTsLayerFlags)no-ref-golden+no-ref-alt+no-upd-golden+no-upd-alt,(GstVPXEncTsLayerFlags)no-ref-golden+no-ref-alt+no-upd-last+no-upd-golden+no-upd-alt+no-upd-entropy,(GstVPXEncTsLayerFlags)no-ref-golden+no-ref-alt+no-upd-last+no-upd-alt,(GstVPXEncTsLayerFlags)no-ref-alt+no-upd-last+no-upd-golden+no-upd-alt+no-upd-entropy>";
                    if let Ok(val) = gst::glib::Value::deserialize(flags_str, pspec.value_type()) {
                        elem.set_property_from_value("temporal-scalability-layer-flags", &val);
                    }
                }
                if has_prop(&elem, "temporal-scalability-layer-sync-flags") {
                    let syncs = gst::Array::new([true, true, true, false]);
                    elem.set_property("temporal-scalability-layer-sync-flags", syncs);
                }
                apply_vp9_svc_bitrates(&elem, initial_bitrate_bps);
            }
            ("I420", BitrateControl::BpsI32("target-bitrate"))
        }
        "svtav1enc" => {
            set_prop_u32_or_i32(&elem, "preset", 10);
            set_prop_u32_or_i32(&elem, "logical-processors", sw_threads);
            set_prop_u32_or_i32(&elem, "intra-period-length", gop);
            // Capped CRF (`crf=30` + `max-bitrate`) avoids `pred-struct=1` live-source stalls in
            // SVT-AV1 2.3 while supporting `GST_PARAM_MUTABLE_PLAYING` live BWE `max-bitrate`.
            if has_prop(&elem, "max-bitrate") {
                set_prop_u32_or_i32(&elem, "crf", 30);
                set_prop_u32_or_i32(&elem, "max-bitrate", kbps);
                ("I420", BitrateControl::KbpsU32("max-bitrate"))
            } else {
                set_prop_u32_or_i32(&elem, "target-bitrate", kbps);
                ("I420", BitrateControl::KbpsU32("target-bitrate"))
            }
        }
        "av1enc" => {
            try_set_property_from_str(&elem, "usage-profile", "realtime");
            set_prop_u32_or_i32(&elem, "cpu-used", 8);
            set_prop_u32_or_i32(&elem, "threads", sw_threads);
            try_set_property_from_str(&elem, "end-usage", "cbr");
            set_prop_u32_or_i32(&elem, "lag-in-frames", 0);
            set_prop_u32_or_i32(&elem, "keyframe-max-dist", gop);
            set_prop_u32_or_i32(&elem, "target-bitrate", kbps);
            ("I420", BitrateControl::KbpsU32("target-bitrate"))
        }
        "vah264enc" | "vah264lpenc" | "vaapih264enc" | "qsvh264enc" => {
            try_set_property_from_str(&elem, "rate-control", "cbr");
            set_prop_u32_or_i32(&elem, "bitrate", kbps);
            if has_prop(&elem, "key-int-max") {
                set_prop_u32_or_i32(&elem, "key-int-max", gop);
            } else if has_prop(&elem, "keyframe-period") {
                set_prop_u32_or_i32(&elem, "keyframe-period", gop);
            }
            if has_prop(&elem, "b-frames") {
                set_prop_u32_or_i32(&elem, "b-frames", 0);
            } else if has_prop(&elem, "max-bframes") {
                set_prop_u32_or_i32(&elem, "max-bframes", 0);
            }
            // Single reference frame (`max_dec_frame_buffering=1`) eliminates decoder DPB
            // latency and prevents Chromium's `SpsVuiRewriter` from mutating SPS VUI bits
            // before WebRTC Insertable Streams SFrame E2EE decryption.
            for ref_prop in ["ref-frames", "refs", "num-ref-frames"] {
                if has_prop(&elem, ref_prop) {
                    set_prop_u32_or_i32(&elem, ref_prop, 1);
                    break;
                }
            }
            if has_prop(&elem, "aud") {
                elem.set_property("aud", false);
            }
            set_prop_u32_or_i32(&elem, "target-usage", 4);
            ("NV12", BitrateControl::KbpsU32("bitrate"))
        }
        "nvautogpuh264enc" | "nvcudah264enc" | "nvh264enc" => {
            try_set_property_from_str(&elem, "rc-mode", "cbr");
            try_set_property_from_str(&elem, "tune", "low-latency");
            if !try_set_property_from_str(&elem, "preset", "p4") {
                try_set_property_from_str(&elem, "preset", "low-latency-hq");
            }
            if has_prop(&elem, "zerolatency") {
                elem.set_property("zerolatency", true);
            }
            set_prop_u32_or_i32(&elem, "bitrate", kbps);
            set_prop_u32_or_i32(&elem, "gop-size", gop);
            set_prop_u32_or_i32(&elem, "bframes", 0);
            set_prop_u32_or_i32(&elem, "dpb-size", 1);
            set_prop_u32_or_i32(&elem, "num-ref-frames", 1);
            ("NV12", BitrateControl::KbpsU32("bitrate"))
        }
        "v4l2h264enc" | "nvv4l2h264enc" => {
            if has_prop(&elem, "extra-controls") {
                let bps_i32 = initial_bitrate_bps.clamp(64_000, 12_000_000) as i32;
                let ctrl = gst::Structure::builder("controls")
                    .field("video_bitrate", bps_i32)
                    .field("h264_i_frame_period", gop as i32)
                    .build();
                elem.set_property("extra-controls", ctrl);
                ("NV12", BitrateControl::V4l2ExtraControls)
            } else if has_prop(&elem, "bitrate") {
                set_prop_u32_or_i32(
                    &elem,
                    "bitrate",
                    initial_bitrate_bps.clamp(64_000, 12_000_000),
                );
                ("NV12", BitrateControl::BpsU32("bitrate"))
            } else {
                ("NV12", BitrateControl::None)
            }
        }
        "vtenc_h264_hw" | "vtenc_h264" => {
            if has_prop(&elem, "realtime") {
                elem.set_property("realtime", true);
            }
            if has_prop(&elem, "allow-frame-reordering") {
                elem.set_property("allow-frame-reordering", false);
            }
            set_prop_u32_or_i32(&elem, "bitrate", kbps);
            set_prop_u32_or_i32(&elem, "max-keyframe-interval", gop);
            ("NV12", BitrateControl::KbpsU32("bitrate"))
        }
        "mfh264enc" => {
            if has_prop(&elem, "low-latency") {
                elem.set_property("low-latency", true);
            }
            try_set_property_from_str(&elem, "rc-mode", "cbr");
            set_prop_u32_or_i32(&elem, "bitrate", kbps);
            set_prop_u32_or_i32(&elem, "gop-size", gop);
            set_prop_u32_or_i32(&elem, "bframes", 0);
            ("NV12", BitrateControl::KbpsU32("bitrate"))
        }
        "vavp8enc" | "vavp8lpenc" | "vaapivp8enc" | "vavp9enc" | "vavp9lpenc" | "vaapivp9enc"
        | "qsvvp9enc" | "vaav1enc" | "vaav1lpenc" | "qsvav1enc" => {
            try_set_property_from_str(&elem, "rate-control", "cbr");
            set_prop_u32_or_i32(&elem, "bitrate", kbps);
            if has_prop(&elem, "key-int-max") {
                set_prop_u32_or_i32(&elem, "key-int-max", gop);
            } else if has_prop(&elem, "keyframe-period") {
                set_prop_u32_or_i32(&elem, "keyframe-period", gop);
            } else if has_prop(&elem, "gop-size") {
                set_prop_u32_or_i32(&elem, "gop-size", gop);
            }
            set_prop_u32_or_i32(&elem, "b-frames", 0);
            set_prop_u32_or_i32(&elem, "target-usage", 4);
            ("NV12", BitrateControl::KbpsU32("bitrate"))
        }
        "nvautogpuav1enc" | "nvcudaav1enc" | "nvav1enc" => {
            try_set_property_from_str(&elem, "rc-mode", "cbr");
            try_set_property_from_str(&elem, "tune", "low-latency");
            if !try_set_property_from_str(&elem, "preset", "p4") {
                try_set_property_from_str(&elem, "preset", "low-latency-hq");
            }
            if has_prop(&elem, "zerolatency") {
                elem.set_property("zerolatency", true);
            }
            set_prop_u32_or_i32(&elem, "bitrate", kbps);
            set_prop_u32_or_i32(&elem, "gop-size", gop);
            set_prop_u32_or_i32(&elem, "bframes", 0);
            ("NV12", BitrateControl::KbpsU32("bitrate"))
        }
        "vtenc_av1" | "mfav1enc" => {
            if has_prop(&elem, "realtime") {
                elem.set_property("realtime", true);
            }
            if has_prop(&elem, "low-latency") {
                elem.set_property("low-latency", true);
            }
            set_prop_u32_or_i32(&elem, "bitrate", kbps);
            set_prop_u32_or_i32(&elem, "gop-size", gop);
            ("NV12", BitrateControl::KbpsU32("bitrate"))
        }
        _ => {
            // Generic fallback — never select an unsupported property name
            if has_prop(&elem, "bitrate") {
                set_prop_u32_or_i32(&elem, "bitrate", kbps);
                ("NV12", BitrateControl::KbpsU32("bitrate"))
            } else if has_prop(&elem, "target-bitrate") {
                set_prop_u32_or_i32(
                    &elem,
                    "target-bitrate",
                    initial_bitrate_bps.clamp(64_000, 12_000_000),
                );
                ("I420", BitrateControl::BpsI32("target-bitrate"))
            } else {
                ("I420", BitrateControl::None)
            }
        }
    };

    Ok(BuiltVideoEncoder {
        element: elem,
        element_name: name.to_string(),
        codec,
        is_hardware,
        input_format,
        bitrate_ctrl,
    })
}

/// Caps software video decoder worker threads scaled to host CPU count so multi-tile galleries
/// don't oversubscribe low-core hosts or spawn 8+ idle threads per tile, while keeping up to 4
/// threads for high-resolution QHD/4K remote screen shares.
pub fn tune_software_video_decoder(built: &BuiltVideoDecoder, is_screenshare: bool) {
    if built.is_hardware {
        return;
    }
    let host_cpus = std::thread::available_parallelism()
        .map(|n| n.get() as u32)
        .unwrap_or(2);
    let threads = if is_screenshare {
        host_cpus.clamp(1, 4)
    } else {
        host_cpus.clamp(1, 2)
    };
    match built.element_name.as_str() {
        "vp8dec" | "vp9dec" | "av1dec" if has_prop(&built.element, "threads") => {
            set_prop_u32_or_i32(&built.element, "threads", threads);
        }
        "avdec_h264" | "avdec_vp8" | "avdec_vp9" => {
            if has_prop(&built.element, "max-threads") {
                set_prop_u32_or_i32(&built.element, "max-threads", threads);
            }
            // Force slice-level threading so libavcodec never activates `FF_THREAD_FRAME`
            // multi-frame lookahead (which buffers 3–4 frames and stalls 1–2 fps screenshares).
            try_set_property_from_str(&built.element, "thread-type", "slice");
        }
        "dav1ddec" if has_prop(&built.element, "n-threads") => {
            set_prop_u32_or_i32(&built.element, "n-threads", threads);
        }
        "openh264dec" if has_prop(&built.element, "num-threads") => {
            set_prop_u32_or_i32(&built.element, "num-threads", threads);
        }
        _ => {}
    }
}

/// Builds the best available video decoder for `codec`, preferring verified GPU hardware
/// acceleration when `allow_hw` is `true`, and falling back transparently to CPU decoders.
pub fn build_video_decoder(codec: VideoCodec, allow_hw: bool) -> Result<BuiltVideoDecoder> {
    if allow_hw && !is_hw_accel_force_disabled() {
        let caps = probe_capabilities();
        let hw_name = match codec {
            VideoCodec::H264 => caps.h264_dec.as_deref(),
            VideoCodec::Vp8 => caps.vp8_dec.as_deref(),
            VideoCodec::Vp9 => caps.vp9_dec.as_deref(),
            VideoCodec::Av1 => caps.av1_dec.as_deref(),
        };
        if let Some(name) = hw_name
            && let Ok(element) = gst::ElementFactory::make(name).build()
        {
            let parser_name = match codec {
                VideoCodec::H264 => Some("h264parse"),
                VideoCodec::Vp9 => Some("vp9parse"),
                VideoCodec::Av1 => Some("av1parse"),
                VideoCodec::Vp8 => None,
            };
            return Ok(BuiltVideoDecoder {
                element,
                element_name: name.to_string(),
                codec,
                is_hardware: true,
                parser_name,
            });
        }
    }

    let (candidates, parser_name): (&[&str], Option<&'static str>) = match codec {
        VideoCodec::H264 => (&["avdec_h264", "openh264dec"], Some("h264parse")),
        VideoCodec::Vp8 => (&["vp8dec", "avdec_vp8"], None),
        VideoCodec::Vp9 => (&["vp9dec", "avdec_vp9"], None),
        VideoCodec::Av1 => (&["dav1ddec", "av1dec"], Some("av1parse")),
    };
    for &name in candidates {
        if let Ok(element) = gst::ElementFactory::make(name).build() {
            let built = BuiltVideoDecoder {
                element,
                element_name: name.to_string(),
                codec,
                is_hardware: false,
                parser_name,
            };
            tune_software_video_decoder(&built, false);
            return Ok(built);
        }
    }
    Err(MediaError::MissingElement(candidates.join(" / ")))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn probe_and_software_fallback_builders_succeed() {
        let _ = gst::init();
        let caps = probe_capabilities();
        let summary = caps.summary_label();
        assert!(!summary.is_empty());

        // Forced software fallback must always work cleanly (even on GPU machines)
        let sw_h264_enc =
            build_video_encoder(VideoCodec::H264, 550_000, 15, false).expect("SW H.264 enc");
        assert!(!sw_h264_enc.is_hardware);
        sw_h264_enc.set_bitrate_bps(300_000);

        let sw_vp8_enc =
            build_video_encoder(VideoCodec::Vp8, 550_000, 15, false).expect("SW VP8 enc");
        assert!(!sw_vp8_enc.is_hardware);
        sw_vp8_enc.set_bitrate_bps(300_000);

        let sw_vp9_enc =
            build_video_encoder(VideoCodec::Vp9, 650_000, 15, false).expect("SW VP9 enc");
        assert!(!sw_vp9_enc.is_hardware);
        sw_vp9_enc.set_bitrate_bps(250_000);

        if has_av1_support()
            && let Ok(sw_av1_enc) = build_video_encoder(VideoCodec::Av1, 600_000, 15, false)
        {
            assert!(!sw_av1_enc.is_hardware);
            sw_av1_enc.set_bitrate_bps(300_000);
        }

        // Verify summary_label covers all 4 codec families including HW AV1 enc/dec
        let full_caps = HwAccelCapabilities {
            h264_enc: Some("vah264enc".into()),
            h264_dec: Some("vah264dec".into()),
            vp8_enc: Some("vavp8enc".into()),
            vp8_dec: Some("vavp8dec".into()),
            vp9_enc: Some("vavp9enc".into()),
            vp9_dec: Some("vavp9dec".into()),
            av1_enc: Some("vaav1enc".into()),
            av1_dec: Some("vaav1dec".into()),
            va_postproc: true,
        };
        assert_eq!(
            full_caps.summary_label(),
            "VA-API (H.264 enc/dec, VP8 enc/dec, VP9 enc/dec, AV1 enc/dec)"
        );

        let sw_h264_dec = build_video_decoder(VideoCodec::H264, false).expect("SW H.264 dec");
        assert!(!sw_h264_dec.is_hardware);
        assert_eq!(sw_h264_dec.parser_name, Some("h264parse"));

        let sw_vp8_dec = build_video_decoder(VideoCodec::Vp8, false).expect("SW VP8 dec");
        if sw_vp8_dec.element_name == "vp8dec" {
            let host_cpus = std::thread::available_parallelism()
                .map(|n| n.get() as u32)
                .unwrap_or(2);
            assert_eq!(
                sw_vp8_dec.element.property::<u32>("threads"),
                host_cpus.clamp(1, 2)
            );
            tune_software_video_decoder(&sw_vp8_dec, true);
            assert_eq!(
                sw_vp8_dec.element.property::<u32>("threads"),
                host_cpus.clamp(1, 4)
            );
        }
        assert!(!sw_vp8_dec.is_hardware);

        // When hardware is detected, allow_hw=true must select the verified hardware elements
        if let Some(ref hw_enc_name) = caps.h264_enc {
            let hw_enc =
                build_video_encoder(VideoCodec::H264, 550_000, 15, true).expect("HW H.264 enc");
            assert!(hw_enc.is_hardware);
            assert_eq!(&hw_enc.element_name, hw_enc_name);
            hw_enc.set_bitrate_bps(900_000);
        }
        if let Some(ref hw_dec_name) = caps.h264_dec {
            let hw_dec = build_video_decoder(VideoCodec::H264, true).expect("HW H.264 dec");
            assert!(hw_dec.is_hardware);
            assert_eq!(&hw_dec.element_name, hw_dec_name);
        }
    }
}
