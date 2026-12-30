use super::*;

pub(super) const H264_HW_ENCODERS: &[&str] = &[
    "vah264enc",
    "vah264lpenc",
    "nvautogpuh264enc",
    "nvcudah264enc",
    "nvh264enc",
    "vaapih264enc",
    "nvv4l2h264enc",
    "v4l2h264enc",
    "vtenc_h264_hw",
    "vtenc_h264",
    "mfh264enc",
    "qsvh264enc",
];

pub(super) const H264_HW_DECODERS: &[&str] = &[
    "vah264dec",
    "nvautogpuh264dec",
    "nvh264dec",
    "nvh264sldec",
    "vaapih264dec",
    "nvv4l2decoder",
    "v4l2h264dec",
    "vtdec_hw",
    "vtdec",
    "d3d11h264dec",
    "qsvh264dec",
];

pub(super) const VP8_HW_ENCODERS: &[&str] = &["vavp8enc", "vavp8lpenc", "vaapivp8enc"];
pub(super) const VP8_HW_DECODERS: &[&str] = &[
    "vavp8dec",
    "nvvp8dec",
    "nvvp8sldec",
    "vaapivp8dec",
    "v4l2vp8dec",
    "d3d11vp8dec",
];

pub(super) const VP9_HW_ENCODERS: &[&str] = &["vavp9enc", "vavp9lpenc", "vaapivp9enc", "qsvvp9enc"];
pub(super) const VP9_HW_DECODERS: &[&str] = &[
    "vavp9dec",
    "nvvp9dec",
    "nvvp9sldec",
    "vaapivp9dec",
    "v4l2vp9dec",
    "d3d11vp9dec",
    "qsvvp9dec",
];

pub(super) const AV1_HW_ENCODERS: &[&str] = &[
    "vaav1enc",
    "vaav1lpenc",
    "nvautogpuav1enc",
    "nvcudaav1enc",
    "nvav1enc",
    "qsvav1enc",
    "vtenc_av1",
    "mfav1enc",
];
pub(super) const AV1_HW_DECODERS: &[&str] = &[
    "vaav1dec",
    "nvautogpuav1dec",
    "nvav1dec",
    "d3d11av1dec",
    "qsvav1dec",
];

pub(super) fn run_live_hardware_probe() -> HwAccelCapabilities {
    let mut caps = HwAccelCapabilities::default();

    for &name in H264_HW_ENCODERS {
        if probe_encoder_element(name, VideoCodec::H264) {
            caps.h264_enc = Some(name.to_string());
            break;
        }
    }
    for &name in H264_HW_DECODERS {
        if probe_decoder_element(name, VideoCodec::H264, caps.h264_enc.as_deref()) {
            caps.h264_dec = Some(name.to_string());
            break;
        }
    }
    for &name in VP8_HW_ENCODERS {
        if probe_encoder_element(name, VideoCodec::Vp8) {
            caps.vp8_enc = Some(name.to_string());
            break;
        }
    }
    for &name in VP8_HW_DECODERS {
        if probe_decoder_element(name, VideoCodec::Vp8, caps.vp8_enc.as_deref()) {
            caps.vp8_dec = Some(name.to_string());
            break;
        }
    }
    for &name in VP9_HW_ENCODERS {
        if probe_encoder_element(name, VideoCodec::Vp9) {
            caps.vp9_enc = Some(name.to_string());
            break;
        }
    }
    for &name in VP9_HW_DECODERS {
        if probe_decoder_element(name, VideoCodec::Vp9, caps.vp9_enc.as_deref()) {
            caps.vp9_dec = Some(name.to_string());
            break;
        }
    }
    for &name in AV1_HW_ENCODERS {
        if probe_encoder_element(name, VideoCodec::Av1) {
            caps.av1_enc = Some(name.to_string());
            break;
        }
    }
    for &name in AV1_HW_DECODERS {
        if probe_decoder_element(name, VideoCodec::Av1, caps.av1_enc.as_deref()) {
            caps.av1_dec = Some(name.to_string());
            break;
        }
    }
    caps.va_postproc = probe_va_postproc();

    caps
}

/// Runs a tiny 1-frame pipeline (`videotestsrc -> BGRA -> vapostproc -> I420 -> fakesink`)
/// to verify VA-API GPU color conversion & scaling works on this machine before enabling
/// PipeWire DMA-BUF + `vapostproc` screenshare acceleration.
fn probe_va_postproc() -> bool {
    if gst::ElementFactory::find("vapostproc").is_none() {
        return false;
    }
    let pipe = gst::Pipeline::new();
    let Ok(src) = gst::ElementFactory::make("videotestsrc")
        .property("num-buffers", 1i32)
        .build()
    else {
        return false;
    };
    let in_caps = gst::Caps::builder("video/x-raw")
        .field("format", "BGRA")
        .field("width", 320i32)
        .field("height", 180i32)
        .build();
    let Ok(in_cf) = gst::ElementFactory::make("capsfilter")
        .property("caps", &in_caps)
        .build()
    else {
        return false;
    };
    let Ok(vpp) = gst::ElementFactory::make("vapostproc").build() else {
        return false;
    };
    let out_caps = gst::Caps::builder("video/x-raw")
        .field("format", "I420")
        .field("width", 320i32)
        .field("height", 180i32)
        .build();
    let Ok(out_cf) = gst::ElementFactory::make("capsfilter")
        .property("caps", &out_caps)
        .build()
    else {
        return false;
    };
    let Ok(sink) = gst::ElementFactory::make("fakesink")
        .property("sync", false)
        .build()
    else {
        return false;
    };
    if pipe.add_many([&src, &in_cf, &vpp, &out_cf, &sink]).is_err()
        || gst::Element::link_many([&src, &in_cf, &vpp, &out_cf, &sink]).is_err()
    {
        return false;
    }
    if pipe.set_state(gst::State::Playing).is_err() {
        let _ = pipe.set_state(gst::State::Null);
        return false;
    }
    let ok = pipe.bus().is_some_and(|bus| {
        let mut got_eos = false;
        while let Some(msg) = bus.timed_pop(gst::ClockTime::from_mseconds(800)) {
            match msg.view() {
                gst::MessageView::Eos(_) => {
                    got_eos = true;
                    break;
                }
                gst::MessageView::Error(_) => break,
                _ => {}
            }
        }
        got_eos
    });
    let _ = pipe.set_state(gst::State::Null);
    ok
}

/// Runs a tiny 1-frame pipeline (`videotestsrc -> videoconvert -> enc -> fakesink`)
/// to verify that a hardware encoder actually opens the GPU device and produces output.
pub(super) fn probe_encoder_element(name: &str, codec: VideoCodec) -> bool {
    if gst::ElementFactory::find(name).is_none() {
        return false;
    }
    let Ok(built) = make_configured_encoder(name, codec, 400_000, 15, true) else {
        return false;
    };
    let pipe = gst::Pipeline::new();
    let Ok(src) = gst::ElementFactory::make("videotestsrc")
        .property("num-buffers", 2i32)
        .build()
    else {
        return false;
    };
    let raw_caps = gst::Caps::builder("video/x-raw")
        .field("format", built.input_format)
        .field("width", 320i32)
        .field("height", 180i32)
        .field("framerate", gst::Fraction::new(15, 1))
        .build();
    let Ok(conv) = gst::ElementFactory::make("videoconvert").build() else {
        return false;
    };
    let Ok(cf) = gst::ElementFactory::make("capsfilter")
        .property("caps", &raw_caps)
        .build()
    else {
        return false;
    };
    let Ok(sink) = gst::ElementFactory::make("fakesink")
        .property("sync", false)
        .build()
    else {
        return false;
    };

    let out_cf = if codec == VideoCodec::H264 {
        let mut h264_caps_b =
            gst::Caps::builder("video/x-h264").field("stream-format", "byte-stream");
        // V4L2-M2M ARM64 drivers often expose `baseline`/`main` rather than `constrained-baseline`.
        if !name.contains("v4l2") {
            h264_caps_b = h264_caps_b.field("profile", "constrained-baseline");
        }
        let h264_caps = h264_caps_b.build();
        gst::ElementFactory::make("capsfilter")
            .property("caps", &h264_caps)
            .build()
            .ok()
    } else {
        None
    };

    let ok = if let Some(ref ocf) = out_cf {
        pipe.add_many([&src, &conv, &cf, &built.element, ocf, &sink])
            .is_ok()
            && gst::Element::link_many([&src, &conv, &cf, &built.element, ocf, &sink]).is_ok()
    } else {
        pipe.add_many([&src, &conv, &cf, &built.element, &sink])
            .is_ok()
            && gst::Element::link_many([&src, &conv, &cf, &built.element, &sink]).is_ok()
    };
    if !ok {
        return false;
    }

    let success = run_probe_pipeline_to_eos(&pipe);
    debug!(
        element = name,
        ?codec,
        success,
        "HW encoder live probe result"
    );
    success
}

/// Verifies a hardware decoder with a 1-frame encode -> parse -> hw-decode -> fakesink roundtrip
/// (or READY state transition if no matching encoder is installed to feed it).
pub(super) fn probe_decoder_element(
    name: &str,
    codec: VideoCodec,
    hw_enc_hint: Option<&str>,
) -> bool {
    if gst::ElementFactory::find(name).is_none() {
        return false;
    }
    let Ok(dec) = gst::ElementFactory::make(name).build() else {
        return false;
    };

    // Pick a fast feeder encoder (prefer already-verified HW encoder or SW encoder)
    let feeder_name = match codec {
        VideoCodec::H264 => hw_enc_hint
            .filter(|n| gst::ElementFactory::find(n).is_some())
            .or_else(|| {
                ["x264enc", "openh264enc"]
                    .into_iter()
                    .find(|n| gst::ElementFactory::find(n).is_some())
            }),
        VideoCodec::Vp8 => hw_enc_hint
            .filter(|n| gst::ElementFactory::find(n).is_some())
            .or_else(|| gst::ElementFactory::find("vp8enc").map(|_| "vp8enc")),
        VideoCodec::Vp9 => hw_enc_hint
            .filter(|n| gst::ElementFactory::find(n).is_some())
            .or_else(|| gst::ElementFactory::find("vp9enc").map(|_| "vp9enc")),
        VideoCodec::Av1 => hw_enc_hint
            .filter(|n| gst::ElementFactory::find(n).is_some())
            .or_else(|| {
                ["av1enc", "svtav1enc"]
                    .into_iter()
                    .find(|n| gst::ElementFactory::find(n).is_some())
            }),
    };

    let Some(enc_name) = feeder_name else {
        // Fallback when no encoder for that codec is available (e.g. AV1): verify READY state
        let ok = dec.set_state(gst::State::Ready).is_ok();
        let _ = dec.set_state(gst::State::Null);
        debug!(element = name, ?codec, ok, "HW decoder READY probe result");
        return ok;
    };

    let is_hw_feeder = hw_enc_hint.is_some_and(|h| h == enc_name);
    let Ok(built_enc) = make_configured_encoder(enc_name, codec, 400_000, 15, is_hw_feeder) else {
        return false;
    };

    let pipe = gst::Pipeline::new();
    let Ok(src) = gst::ElementFactory::make("videotestsrc")
        .property("num-buffers", 2i32)
        .build()
    else {
        return false;
    };
    let raw_caps = gst::Caps::builder("video/x-raw")
        .field("format", built_enc.input_format)
        .field("width", 320i32)
        .field("height", 180i32)
        .field("framerate", gst::Fraction::new(15, 1))
        .build();
    let Ok(conv_in) = gst::ElementFactory::make("videoconvert").build() else {
        return false;
    };
    let Ok(cf) = gst::ElementFactory::make("capsfilter")
        .property("caps", &raw_caps)
        .build()
    else {
        return false;
    };
    let parser = match codec {
        VideoCodec::H264 => gst::ElementFactory::make("h264parse").build().ok(),
        VideoCodec::Vp9 => gst::ElementFactory::make("vp9parse").build().ok(),
        VideoCodec::Av1 => gst::ElementFactory::make("av1parse").build().ok(),
        _ => None,
    };
    let Ok(conv_out) = gst::ElementFactory::make("videoconvert").build() else {
        return false;
    };
    let Ok(sink) = gst::ElementFactory::make("fakesink")
        .property("sync", false)
        .build()
    else {
        return false;
    };

    let linked = if let Some(ref p) = parser {
        pipe.add_many([
            &src,
            &conv_in,
            &cf,
            &built_enc.element,
            p,
            &dec,
            &conv_out,
            &sink,
        ])
        .is_ok()
            && gst::Element::link_many([
                &src,
                &conv_in,
                &cf,
                &built_enc.element,
                p,
                &dec,
                &conv_out,
                &sink,
            ])
            .is_ok()
    } else {
        pipe.add_many([
            &src,
            &conv_in,
            &cf,
            &built_enc.element,
            &dec,
            &conv_out,
            &sink,
        ])
        .is_ok()
            && gst::Element::link_many([
                &src,
                &conv_in,
                &cf,
                &built_enc.element,
                &dec,
                &conv_out,
                &sink,
            ])
            .is_ok()
    };
    if !linked {
        return false;
    }

    let success = run_probe_pipeline_to_eos(&pipe);
    debug!(
        element = name,
        ?codec,
        success,
        "HW decoder live probe result"
    );
    success
}

pub(super) fn run_probe_pipeline_to_eos(pipe: &gst::Pipeline) -> bool {
    if pipe.set_state(gst::State::Playing).is_err() {
        let _ = pipe.set_state(gst::State::Null);
        return false;
    }
    let success = if let Some(bus) = pipe.bus() {
        match bus.timed_pop_filtered(
            gst::ClockTime::from_mseconds(Duration::from_secs(2).as_millis() as u64),
            &[gst::MessageType::Eos, gst::MessageType::Error],
        ) {
            Some(msg) => matches!(msg.view(), gst::MessageView::Eos(_)),
            None => false,
        }
    } else {
        false
    };
    let _ = pipe.set_state(gst::State::Null);
    success
}
