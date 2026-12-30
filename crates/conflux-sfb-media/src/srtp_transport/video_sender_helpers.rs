use super::*;

/// Attaches the optional local `gtk4paintablesink` self-view preview branch to `tee`,
/// mirroring horizontally for physical webcams while keeping screen shares un-mirrored.
pub(super) fn attach_preview_branch(
    pipeline: &gst::Pipeline,
    tee: &gst::Element,
    mirror_preview: bool,
) -> Result<Option<gst::Element>> {
    let Ok(gtk_sink) = gst::ElementFactory::make("gtk4paintablesink")
        .name("srtp-local-preview-sink")
        .property("sync", false)
        .property("enable-last-sample", false)
        .build()
    else {
        return Ok(None);
    };
    let prev_queue = gst::ElementFactory::make("queue")
        .property_from_str("leaky", "downstream")
        .property("max-size-buffers", 2u32)
        .build()
        .map_err(|_| MediaError::MissingElement("queue".into()))?;
    let prev_conv = make("videoconvert")?;
    if mirror_preview
        && let Ok(flip) = gst::ElementFactory::make("videoflip")
            .property_from_str("video-direction", "horiz")
            .build()
    {
        pipeline
            .add_many([&prev_queue, &prev_conv, &flip, &gtk_sink])
            .map_err(|e| MediaError::Pipeline(e.to_string()))?;
        gst::Element::link_many([tee, &prev_queue, &prev_conv, &flip, &gtk_sink])
            .map_err(|e| MediaError::Pipeline(e.to_string()))?;
    } else {
        pipeline
            .add_many([&prev_queue, &prev_conv, &gtk_sink])
            .map_err(|e| MediaError::Pipeline(e.to_string()))?;
        gst::Element::link_many([tee, &prev_queue, &prev_conv, &gtk_sink])
            .map_err(|e| MediaError::Pipeline(e.to_string()))?;
    }
    Ok(Some(gtk_sink))
}

/// Installs dynamic `[MS-RTP]` VSR resolution scaling synchronously on `videoscale`'s sink pad
/// for software encoders (hardware VA/NV/V4L2 encoders adapt bitrate/QP dynamically instead).
#[allow(clippy::too_many_arguments)]
pub(super) fn install_dynamic_resolution_probe(
    built_enc: &conflux_media::hwaccel::BuiltVideoEncoder,
    scale: &gst::Element,
    raw_capsfilter: &gst::Element,
    effect_stage: Option<&(gst::Element, gst::Element)>,
    quality: &Arc<std::sync::Mutex<Option<Arc<AdaptiveVideoQuality>>>>,
    applied_height: &Arc<AtomicU32>,
    base_w: i32,
    base_h: i32,
) {
    let enc_ctrl_res = built_enc.downgrade();
    if !enc_ctrl_res.supports_in_place_resolution_scaling() {
        return;
    }
    let Some(scale_sink) = scale.static_pad("sink") else {
        return;
    };
    let q_res = Arc::clone(quality);
    let applied_h_res = Arc::clone(applied_height);
    let raw_cf_weak = raw_capsfilter.downgrade();
    let eff_cf_weak = effect_stage.map(|(f, _)| f.downgrade());
    let input_fmt = built_enc.input_format;
    scale_sink.add_probe(gst::PadProbeType::BUFFER, move |_, _| {
        if let Ok(guard) = q_res.try_lock()
            && let Some(ref q) = *guard
        {
            let max_h = q.external_max_height();
            let (target_w, target_h) =
                conflux_rtc::quality::scale_dimensions_for_max_height(base_w, base_h, max_h);
            let cur_h = applied_h_res.load(Ordering::Relaxed);
            if target_h as u32 != cur_h {
                if let Some(ref ef) = eff_cf_weak
                    && let Some(ef_el) = ef.upgrade()
                {
                    let new_i420 = gst::Caps::builder("video/x-raw")
                        .field("format", "I420")
                        .field("width", target_w)
                        .field("height", target_h)
                        .build();
                    ef_el.set_property("caps", new_i420);
                }
                if let Some(rcf) = raw_cf_weak.upgrade() {
                    let new_raw = gst::Caps::builder("video/x-raw")
                        .field("format", input_fmt)
                        .field("width", target_w)
                        .field("height", target_h)
                        .build();
                    rcf.set_property("caps", new_raw);
                }
                applied_h_res.store(target_h as u32, Ordering::Relaxed);
                let _ = enc_ctrl_res.force_keyframe();
                info!(
                    encoder = %enc_ctrl_res.element_name,
                    prev_height = cur_h,
                    new_width = target_w,
                    new_height = target_h,
                    "SrtpVideoSender dynamically adapted H.264 resolution from [MS-RTP] VSR"
                );
            }
        }
        gst::PadProbeReturn::Ok
    });
}
