use super::*;

/// itself is enabled so browsers using `AdaptiveStream` `ResizeObserver` (which wait for the
/// first decoded frame before resizing a `0×0` loading `<video>` element) never deadlock on
/// camera `OFF → ON`, while upper layers (`"h"` and `"f"`, ~95% of encode CPU & bitrate) pause
/// cleanly at 0% encode CPU whenever unsubscribed.
mod screenshare;
mod simulcast;
mod throttle;
pub use screenshare::build_pipewire_screen_caps;
use simulcast::SimulcastLayerState;
pub use simulcast::{SimulcastLayerSpec, is_simulcast_env_disabled, sfu_mask_allows_layer};
use throttle::ScreenshareEncoderThrottle;

/// Live webcam / screen-capture -> optional MediaPipe background effect -> multi-branch `tee`:
/// 1) `gtk4paintablesink` for local PiP preview, and
/// 2) Single adaptive encoder OR 2–3 parallel RFC 8851/8853 simulcast encoders (`q` / `h` / `f`)
///    with automatic BWE congestion layer suspension & keyframe recovery -> `str0m` WebRTC.
pub struct WebRtcVideoSender {
    pipeline: gst::Pipeline,
    encoder: BuiltVideoEncoder,
    appsinks: Vec<gst_app::AppSink>,
    simulcast_layers: Vec<SimulcastLayerSpec>,
    layer_states: Vec<Arc<SimulcastLayerState>>,
    preview_sink: Option<gst::Element>,
    sent_frames: Arc<AtomicU64>,
    keyframe_flag: Arc<std::sync::Mutex<Option<Arc<AtomicBool>>>>,
    quality: Arc<std::sync::Mutex<Option<Arc<AdaptiveVideoQuality>>>>,
    sfu_subscribed_mask: Arc<std::sync::Mutex<Option<Arc<AtomicU8>>>>,
    applied_bitrate_bps: Arc<AtomicU32>,
    applied_height: Arc<AtomicU32>,
    on_stream_ended: crate::pipeline::StreamEndedCallbackSlot,
    #[cfg(target_os = "linux")]
    _portal_fd_owner: std::sync::Mutex<Option<Arc<std::os::fd::OwnedFd>>>,
}

impl WebRtcVideoSender {
    pub fn start(
        source: VideoSource,
        outbound_tx: mpsc::Sender<WebRtcOutboundSample>,
        camera_device: Option<&str>,
        effect: Option<SharedBackgroundEffect>,
        width: i32,
        height: i32,
        fps: i32,
    ) -> Result<Self> {
        Self::start_with_codec(
            source,
            outbound_tx,
            WebRtcMediaKind::Video,
            VideoCodec::Vp8,
            camera_device,
            effect,
            width,
            height,
            fps,
        )
    }

    pub fn start_screenshare(
        source: VideoSource,
        outbound_tx: mpsc::Sender<WebRtcOutboundSample>,
        width: i32,
        height: i32,
        fps: i32,
    ) -> Result<Self> {
        Self::start_with_codec(
            source,
            outbound_tx,
            WebRtcMediaKind::ScreenVideo,
            VideoCodec::Vp8,
            None,
            None,
            width,
            height,
            fps,
        )
    }

    #[allow(clippy::too_many_arguments)]
    pub fn start_with_kind(
        source: VideoSource,
        outbound_tx: mpsc::Sender<WebRtcOutboundSample>,
        media_kind: WebRtcMediaKind,
        camera_device: Option<&str>,
        effect: Option<SharedBackgroundEffect>,
        width: i32,
        height: i32,
        fps: i32,
    ) -> Result<Self> {
        Self::start_with_codec(
            source,
            outbound_tx,
            media_kind,
            VideoCodec::Vp8,
            camera_device,
            effect,
            width,
            height,
            fps,
        )
    }

    #[allow(clippy::too_many_arguments)]
    pub fn start_with_codec(
        source: VideoSource,
        outbound_tx: mpsc::Sender<WebRtcOutboundSample>,
        media_kind: WebRtcMediaKind,
        codec: VideoCodec,
        camera_device: Option<&str>,
        effect: Option<SharedBackgroundEffect>,
        width: i32,
        height: i32,
        fps: i32,
    ) -> Result<Self> {
        Self::start_with_simulcast(
            source,
            outbound_tx,
            media_kind,
            codec,
            &[],
            camera_device,
            effect,
            width,
            height,
            fps,
        )
    }

    #[allow(clippy::too_many_arguments)]
    pub fn start_with_simulcast(
        source: VideoSource,
        outbound_tx: mpsc::Sender<WebRtcOutboundSample>,
        media_kind: WebRtcMediaKind,
        codec: VideoCodec,
        simulcast_specs: &[SimulcastLayerSpec],
        camera_device: Option<&str>,
        effect: Option<SharedBackgroundEffect>,
        width: i32,
        height: i32,
        fps: i32,
    ) -> Result<Self> {
        let prefer_hw = hwaccel::is_hw_accel_enabled();
        match Self::start_with_simulcast_inner(
            source.clone(),
            outbound_tx.clone(),
            media_kind,
            codec,
            simulcast_specs,
            camera_device,
            effect.clone(),
            width,
            height,
            fps,
            prefer_hw,
        ) {
            Ok(sender) => Ok(sender),
            Err(hw_err) if prefer_hw => {
                tracing::warn!(
                    error = %hw_err,
                    codec = codec.as_str(),
                    "WebRtcVideoSender hardware pipeline start failed; falling back to CPU software encoder"
                );
                Self::start_with_simulcast_inner(
                    source,
                    outbound_tx,
                    media_kind,
                    codec,
                    simulcast_specs,
                    camera_device,
                    effect,
                    width,
                    height,
                    fps,
                    false,
                )
            }
            Err(e) => Err(e),
        }
    }

    #[allow(clippy::too_many_arguments)]
    fn start_with_simulcast_inner(
        source: VideoSource,
        outbound_tx: mpsc::Sender<WebRtcOutboundSample>,
        media_kind: WebRtcMediaKind,
        codec: VideoCodec,
        simulcast_specs: &[SimulcastLayerSpec],
        camera_device: Option<&str>,
        effect: Option<SharedBackgroundEffect>,
        width: i32,
        height: i32,
        fps: i32,
        allow_hw: bool,
    ) -> Result<Self> {
        let is_screenshare = media_kind == WebRtcMediaKind::ScreenVideo;
        let use_simulcast =
            !is_screenshare && simulcast_specs.len() >= 2 && !is_simulcast_env_disabled();
        let pipeline = gst::Pipeline::with_name(if is_screenshare {
            "conflux-webrtc-screen-tx"
        } else {
            "conflux-webrtc-video-tx"
        });
        let is_webcam_source = matches!(source, VideoSource::Webcam);
        let is_pipewire_screen = matches!(source, VideoSource::PipeWireNode { .. });
        let on_stream_ended = crate::pipeline::new_stream_ended_slot();
        let start_guard = if is_pipewire_screen {
            crate::pipeline::PipelineStartGuard::new_with_stream_end(
                &pipeline,
                "conflux-webrtc-screen-tx",
                Arc::clone(&on_stream_ended),
                true,
            )
        } else {
            crate::pipeline::PipelineStartGuard::new(&pipeline, "conflux-webrtc-video-tx")
        };
        let src = match source {
            VideoSource::Webcam => platform::make_camera_source(camera_device)?,
            VideoSource::PipeWireNode { fd, node_id } => {
                tracing::info!(
                    fd,
                    node_id,
                    width,
                    height,
                    fps,
                    codec = codec.as_str(),
                    "WebRtcVideoSender starting PipeWire screen share"
                );
                gst::ElementFactory::make("pipewiresrc")
                    .property("fd", fd)
                    .property("path", node_id.to_string())
                    .property("do-timestamp", true)
                    .property("keepalive-time", 1000i32)
                    .build()
                    .map_err(|_| MediaError::MissingElement("pipewiresrc".into()))?
            }
            VideoSource::X11Screen { crop } => {
                tracing::info!(
                    width,
                    height,
                    fps,
                    ?crop,
                    codec = codec.as_str(),
                    "WebRtcVideoSender starting X11 ximagesrc screen share"
                );
                let mut b = gst::ElementFactory::make("ximagesrc")
                    .property("use-damage", true)
                    .property("show-pointer", true)
                    .property("do-timestamp", true);
                if let Some((sx, sy, ex, ey)) = crop {
                    b = b
                        .property("startx", sx)
                        .property("starty", sy)
                        .property("endx", ex)
                        .property("endy", ey);
                }
                b.build()
                    .map_err(|_| MediaError::MissingElement("ximagesrc".into()))?
            }
            VideoSource::TestPattern => gst::ElementFactory::make("videotestsrc")
                .property("is-live", true)
                .property_from_str("pattern", "ball")
                .build()
                .map_err(|_| MediaError::MissingElement("videotestsrc".into()))?,
        };

        let csc_threads = if is_screenshare {
            std::thread::available_parallelism()
                .map(|n| (n.get() as u32).clamp(1, 4))
                .unwrap_or(2)
        } else {
            1
        };
        let max_fps = fps.clamp(5, 30);
        let rate = gst::ElementFactory::make("videorate")
            .property("drop-only", true)
            .property("max-rate", max_fps)
            .build()
            .map_err(|_| MediaError::MissingElement("videorate".into()))?;
        let has_effect = effect.is_some();
        // Single-chain fast path for outbound screen shares (no simulcast, no preview sink, no
        // background effect): collapses the unused `tee` + duplicate `videoconvert` into a direct
        // linear pipeline and enables zero-copy PipeWire `memory:DMABuf` -> GPU `vapostproc`
        // scaling & color conversion when VA-API hardware acceleration is available.
        let use_linear_screenshare = is_screenshare && !use_simulcast && !has_effect;
        let use_va_postproc = use_linear_screenshare
            && allow_hw
            && !hwaccel::is_hw_accel_force_disabled()
            && hwaccel::probe_capabilities().va_postproc;

        let mut scale_for_dynamic_res: Option<gst::Element> = None;
        let mut rgba_filter_for_dynamic_res: Option<gst::Element> = None;
        let mut tee_opt: Option<gst::Element> = None;

        if !use_linear_screenshare {
            let conv_in = gst::ElementFactory::make("videoconvert")
                .property("n-threads", csc_threads)
                .build()
                .map_err(|_| MediaError::MissingElement("videoconvert".into()))?;
            let scale = gst::ElementFactory::make("videoscale")
                .property("add-borders", is_screenshare)
                .build()
                .map_err(|_| MediaError::MissingElement("videoscale".into()))?;
            let mut rgba_caps_builder = gst::Caps::builder("video/x-raw")
                .field("width", width)
                .field("height", height);
            // Negotiate compact native I420 when background effects are attached (2.67x smaller
            // than RGBA -> eliminates both CPU videoconvert stages on capture & encode and cuts
            // GPU upload/readback bandwidth by 2.67x!).
            if has_effect {
                rgba_caps_builder = rgba_caps_builder.field("format", "I420");
            }
            let rgba_caps = rgba_caps_builder.build();
            let rgba_filter = gst::ElementFactory::make("capsfilter")
                .property("caps", &rgba_caps)
                .build()
                .map_err(|_| MediaError::MissingElement("capsfilter".into()))?;
            if let Some(eff) = effect {
                crate::effects::attach_rgba_effect_probe(&rgba_filter, eff);
            }
            let tee = gst::ElementFactory::make("tee")
                .build()
                .map_err(|_| MediaError::MissingElement("tee".into()))?;

            if is_pipewire_screen {
                let pw_caps = build_pipewire_screen_caps(max_fps, false);
                let pw_filter = gst::ElementFactory::make("capsfilter")
                    .property("caps", &pw_caps)
                    .build()
                    .map_err(|_| MediaError::MissingElement("capsfilter".into()))?;
                pipeline
                    .add_many([
                        &src,
                        &pw_filter,
                        &rate,
                        &scale,
                        &conv_in,
                        &rgba_filter,
                        &tee,
                    ])
                    .map_err(|e| MediaError::Pipeline(e.to_string()))?;
                gst::Element::link_many([
                    &src,
                    &pw_filter,
                    &rate,
                    &scale,
                    &conv_in,
                    &rgba_filter,
                    &tee,
                ])
            } else {
                pipeline
                    .add_many([&src, &conv_in, &scale, &rate, &rgba_filter, &tee])
                    .map_err(|e| MediaError::Pipeline(e.to_string()))?;
                gst::Element::link_many([&src, &rate, &scale, &conv_in, &rgba_filter, &tee])
            }
            .map_err(|e| MediaError::Pipeline(format!("WebRTC video input link failed: {e}")))?;

            scale_for_dynamic_res = Some(scale);
            rgba_filter_for_dynamic_res = Some(rgba_filter);
            tee_opt = Some(tee);
        }

        let sent_frames = Arc::new(AtomicU64::new(0));
        let start_complete_flag = start_guard.startup_complete_flag();
        let keyframe_flag: Arc<std::sync::Mutex<Option<Arc<AtomicBool>>>> =
            Arc::new(std::sync::Mutex::new(None));
        let quality: Arc<std::sync::Mutex<Option<Arc<AdaptiveVideoQuality>>>> =
            Arc::new(std::sync::Mutex::new(None));
        let sfu_subscribed_mask: Arc<std::sync::Mutex<Option<Arc<AtomicU8>>>> =
            Arc::new(std::sync::Mutex::new(None));
        let initial_bitrate_bps: u32 = if is_screenshare { 1_800_000 } else { 550_000 };
        let applied_bitrate_bps = Arc::new(AtomicU32::new(initial_bitrate_bps));
        let applied_height = Arc::new(AtomicU32::new(height.max(90) as u32));

        // Optional GTK4 paintable sink branch for live local PiP preview (webcam only, mirrored
        // horizontally for physical webcam sources while keeping outbound video un-mirrored).
        let preview_sink = if !is_pipewire_screen
            && !is_screenshare
            && let Some(ref tee) = tee_opt
            && let Ok(gtk_sink) = gst::ElementFactory::make("gtk4paintablesink")
                .property("sync", false)
                .property("enable-last-sample", false)
                .build()
            && let Ok(q_prev) = gst::ElementFactory::make("queue")
                .property_from_str("leaky", "downstream")
                .property("max-size-buffers", 2u32)
                .build()
            && let Ok(conv_prev) = gst::ElementFactory::make("videoconvert").build()
        {
            if is_webcam_source
                && let Ok(flip) = gst::ElementFactory::make("videoflip")
                    .property_from_str("video-direction", "horiz")
                    .build()
            {
                let _ = pipeline.add_many([&q_prev, &conv_prev, &flip, &gtk_sink]);
                if gst::Element::link_many([tee, &q_prev, &conv_prev, &flip, &gtk_sink]).is_ok() {
                    Some(gtk_sink)
                } else {
                    None
                }
            } else {
                let _ = pipeline.add_many([&q_prev, &conv_prev, &gtk_sink]);
                if gst::Element::link_many([tee, &q_prev, &conv_prev, &gtk_sink]).is_ok() {
                    Some(gtk_sink)
                } else {
                    None
                }
            }
        } else {
            None
        };

        let mut layer_states: Vec<Arc<SimulcastLayerState>> = Vec::new();
        let mut active_simulcast_specs: Vec<SimulcastLayerSpec> = Vec::new();
        let mut appsinks: Vec<gst_app::AppSink> = Vec::new();
        let primary_encoder: BuiltVideoEncoder;

        if use_simulcast {
            let tee = tee_opt.as_ref().expect("simulcast path creates tee");
            primary_encoder = simulcast::build_simulcast_branches(
                &pipeline,
                tee,
                simulcast_specs,
                codec,
                allow_hw,
                &outbound_tx,
                media_kind,
                &sent_frames,
                &keyframe_flag,
                &quality,
                &sfu_subscribed_mask,
                &applied_bitrate_bps,
                &applied_height,
                &mut layer_states,
                &mut active_simulcast_specs,
                &mut appsinks,
            )?;
        } else {
            // Single-layer adaptive encoder branch (screen share, MCU/non-simulcast SFU, or disabled)
            let q_enc = gst::ElementFactory::make("queue")
                .property_from_str("leaky", "downstream")
                .property("max-size-buffers", 2u32)
                .build()
                .map_err(|_| MediaError::MissingElement("queue".into()))?;
            let built_enc =
                hwaccel::build_video_encoder(codec, initial_bitrate_bps, fps.max(15), allow_hw)?;
            hwaccel::tune_vpx_encoder(&built_enc, is_screenshare, height);
            let h264_out_stage = if codec == VideoCodec::H264 {
                let mut h264_caps_b = gst::Caps::builder("video/x-h264")
                    .field("stream-format", "byte-stream")
                    .field("alignment", "au");
                if !built_enc.element_name.contains("v4l2") {
                    h264_caps_b = h264_caps_b.field("profile", "constrained-baseline");
                }
                let h264_caps = h264_caps_b.build();
                let cf = gst::ElementFactory::make("capsfilter")
                    .property("caps", &h264_caps)
                    .build()
                    .map_err(|_| MediaError::MissingElement("capsfilter".into()))?;
                let parse = gst::ElementFactory::make("h264parse")
                    .property("config-interval", -1i32)
                    .build()
                    .map_err(|_| MediaError::MissingElement("h264parse".into()))?;
                let out_au_caps = gst::Caps::builder("video/x-h264")
                    .field("stream-format", "byte-stream")
                    .field("alignment", "au")
                    .build();
                let out_cf = gst::ElementFactory::make("capsfilter")
                    .property("caps", &out_au_caps)
                    .build()
                    .map_err(|_| MediaError::MissingElement("capsfilter".into()))?;
                Some((cf, parse, out_cf))
            } else {
                None
            };
            let appsink = gst::ElementFactory::make("appsink")
                .property("sync", false)
                .property("max-buffers", 4u32)
                .property("drop", true)
                .build()
                .map_err(|_| MediaError::MissingElement("appsink".into()))?
                .downcast::<gst_app::AppSink>()
                .map_err(|_| MediaError::Pipeline("video tx sink is not AppSink".into()))?;

            if use_linear_screenshare {
                screenshare::link_linear_screenshare_frontend(
                    &pipeline,
                    &src,
                    &rate,
                    &q_enc,
                    is_pipewire_screen,
                    use_va_postproc,
                    max_fps,
                    width,
                    height,
                    csc_threads,
                    &built_enc,
                )?;
                pipeline
                    .add_many([&built_enc.element, appsink.upcast_ref()])
                    .map_err(|e| MediaError::Pipeline(e.to_string()))?;
                if let Some((ref h264_cf, ref h264_parse, ref out_cf)) = h264_out_stage {
                    pipeline
                        .add_many([h264_cf, h264_parse, out_cf])
                        .map_err(|e| MediaError::Pipeline(e.to_string()))?;
                    gst::Element::link_many([
                        &q_enc,
                        &built_enc.element,
                        h264_cf,
                        h264_parse,
                        out_cf,
                        appsink.upcast_ref(),
                    ])
                    .map_err(|e| {
                        MediaError::Pipeline(format!(
                            "WebRTC linear H.264 screenshare link failed: {e}"
                        ))
                    })?;
                } else {
                    gst::Element::link_many([&q_enc, &built_enc.element, appsink.upcast_ref()])
                        .map_err(|e| {
                            MediaError::Pipeline(format!(
                                "WebRTC linear screenshare link failed: {e}"
                            ))
                        })?;
                }
            } else {
                let tee = tee_opt.as_ref().expect("non-linear path creates tee");
                let conv_enc = gst::ElementFactory::make("videoconvert")
                    .property("n-threads", csc_threads)
                    .build()
                    .map_err(|_| MediaError::MissingElement("videoconvert".into()))?;
                let enc_fmt_caps = gst::Caps::builder("video/x-raw")
                    .field("format", built_enc.input_format)
                    .build();
                let enc_fmt_filter = gst::ElementFactory::make("capsfilter")
                    .property("caps", &enc_fmt_caps)
                    .build()
                    .map_err(|_| MediaError::MissingElement("capsfilter".into()))?;
                pipeline
                    .add_many([
                        &q_enc,
                        &conv_enc,
                        &enc_fmt_filter,
                        &built_enc.element,
                        appsink.upcast_ref(),
                    ])
                    .map_err(|e| MediaError::Pipeline(e.to_string()))?;

                if let Some((ref h264_cf, ref h264_parse, ref out_cf)) = h264_out_stage {
                    pipeline
                        .add_many([h264_cf, h264_parse, out_cf])
                        .map_err(|e| MediaError::Pipeline(e.to_string()))?;
                    gst::Element::link_many([
                        tee,
                        &q_enc,
                        &conv_enc,
                        &enc_fmt_filter,
                        &built_enc.element,
                        h264_cf,
                        h264_parse,
                        out_cf,
                        appsink.upcast_ref(),
                    ])
                    .map_err(|e| {
                        MediaError::Pipeline(format!("WebRTC H.264 branch link failed: {e}"))
                    })?;
                } else {
                    gst::Element::link_many([
                        tee,
                        &q_enc,
                        &conv_enc,
                        &enc_fmt_filter,
                        &built_enc.element,
                        appsink.upcast_ref(),
                    ])
                    .map_err(|e| {
                        MediaError::Pipeline(format!("WebRTC video branch link failed: {e}"))
                    })?;
                }
            }

            let sent_cb = Arc::clone(&sent_frames);
            let keyframe_cb = Arc::clone(&keyframe_flag);
            let quality_cb = Arc::clone(&quality);
            let applied_br_cb = Arc::clone(&applied_bitrate_bps);
            let enc_cb = built_enc.downgrade();
            let rate_cb = rate.downgrade();
            let base_fps = fps;
            let frame_ms = (1000 / fps.max(1)) as u32;
            let screen_throttle = if is_screenshare {
                let t = ScreenshareEncoderThrottle::new(
                    built_enc.element_name.clone(),
                    built_enc.is_hardware,
                    max_fps,
                    initial_bitrate_bps,
                );
                t.attach_probes(&rate, &built_enc.element);
                Some(t)
            } else {
                None
            };

            // Install dynamic resolution scaling synchronously on `videoscale`'s sink pad
            // (same streaming thread as capture!) so caps renegotiation NEVER races with
            // an in-flight buffer (`GST_FLOW_NOT_NEGOTIATED`).
            if !is_pipewire_screen
                && !is_screenshare
                && enc_cb.supports_in_place_resolution_scaling()
                && let (Some(scale), Some(rgba_filter)) = (
                    scale_for_dynamic_res.as_ref(),
                    rgba_filter_for_dynamic_res.as_ref(),
                )
                && let Some(scale_sink) = scale.static_pad("sink")
            {
                let q_res = Arc::clone(&quality);
                let applied_h_res = Arc::clone(&applied_height);
                let caps_res = rgba_filter.downgrade();
                let enc_res = built_enc.downgrade();
                let base_w = width;
                let base_h = height;
                scale_sink.add_probe(gst::PadProbeType::BUFFER, move |_, _| {
                    if let Ok(guard) = q_res.try_lock()
                        && let Some(ref q) = *guard
                    {
                        let max_h = q.external_max_height();
                        let (target_w, target_h) =
                            crate::quality::scale_dimensions_for_max_height(base_w, base_h, max_h);
                        let cur_h = applied_h_res.load(Ordering::Relaxed);
                        if target_h as u32 != cur_h
                            && let Some(cf) = caps_res.upgrade()
                        {
                            let mut cb = gst::Caps::builder("video/x-raw")
                                .field("width", target_w)
                                .field("height", target_h);
                            if has_effect {
                                cb = cb.field("format", "I420");
                            }
                            cf.set_property("caps", cb.build());
                            applied_h_res.store(target_h as u32, Ordering::Relaxed);
                            let _ = enc_res.force_keyframe();
                            tracing::info!(
                                encoder = %enc_res.element_name,
                                prev_height = cur_h,
                                new_width = target_w,
                                new_height = target_h,
                                "WebRtcVideoSender dynamically adapted outbound resolution"
                            );
                        }
                    }
                    gst::PadProbeReturn::Ok
                });
            }

            primary_encoder = built_enc;
            appsinks.push(appsink.clone());

            let last_pli_kf = Arc::new(std::sync::Mutex::new(None::<std::time::Instant>));
            screenshare::attach_pre_encode_pli_probe(
                &primary_encoder,
                is_screenshare,
                Arc::clone(&keyframe_cb),
                Arc::clone(&last_pli_kf),
            );
            let start_flag_cb = start_complete_flag.clone();
            appsink.set_callbacks(
                gst_app::AppSinkCallbacks::builder()
                    .new_sample(move |sink| {
                        let sample = sink.pull_sample().map_err(|_| gst::FlowError::Eos)?;
                        let buf = sample.buffer().ok_or(gst::FlowError::Error)?;
                        let map = buf.map_readable().map_err(|_| gst::FlowError::Error)?;
                        let bytes = map.as_slice();
                        if let Some(ref throttle) = screen_throttle {
                            let pts_ns = buf.pts().map(|p| p.nseconds());
                            throttle.on_frame_encoded(
                                pts_ns,
                                std::time::Instant::now(),
                                bytes.len(),
                                applied_br_cb.load(Ordering::Relaxed),
                            );
                        }
                        let n = sent_cb.fetch_add(1, Ordering::Relaxed) + 1;
                        if let Some(ref f) = start_flag_cb
                            && !f.load(Ordering::Relaxed)
                        {
                            f.store(true, Ordering::Release);
                        }
                        if n == 1 {
                            tracing::info!(
                                encoder = %enc_cb.display_label(),
                                bytes = bytes.len(),
                                "WebRtcVideoSender encoded first frame"
                            );
                        }
                        if let Ok(guard) = quality_cb.try_lock()
                            && let Some(ref q) = *guard
                        {
                            let raw_target = q.target_bps();
                            let desired = if is_screenshare {
                                raw_target.clamp(150_000, 4_000_000)
                            } else {
                                raw_target.clamp(100_000, 4_000_000)
                            };
                            let cur = applied_br_cb.load(Ordering::Relaxed);
                            if desired.abs_diff(cur) >= (cur / 20).max(15_000) {
                                enc_cb.set_bitrate_bps(desired);
                                if !is_pipewire_screen
                                    && !is_screenshare
                                    && let Some(r) = rate_cb.upgrade()
                                {
                                    let target_fps =
                                        q.tier().recommended_cam_fps().min(base_fps.max(5));
                                    r.set_property("max-rate", target_fps);
                                }
                                applied_br_cb.store(desired, Ordering::Relaxed);
                                tracing::info!(
                                    encoder = %enc_cb.element_name,
                                    hw = enc_cb.is_hardware,
                                    prev_kbps = cur / 1000,
                                    new_kbps = desired / 1000,
                                    tier = q.tier().label(),
                                    is_screenshare,
                                    "WebRtcVideoSender adapted live encoder target bitrate"
                                );
                            }
                        }
                        let is_keyframe_buf = !buf.flags().contains(gst::BufferFlags::DELTA_UNIT);
                        if is_keyframe_buf {
                            let now = std::time::Instant::now();
                            if let Ok(mut lp) = last_pli_kf.try_lock() {
                                *lp = Some(now);
                            }
                            if let Ok(guard) = keyframe_cb.try_lock()
                                && let Some(ref flag) = *guard
                            {
                                flag.store(false, Ordering::Relaxed);
                            }
                        } else if let Ok(guard) = keyframe_cb.try_lock()
                            && let Some(ref flag) = *guard
                            && flag.load(Ordering::Relaxed)
                        {
                            let now = std::time::Instant::now();
                            let can_emit = last_pli_kf.try_lock().ok().is_some_and(|g| {
                                screenshare::should_emit_pli_keyframe(is_screenshare, *g, now)
                            });
                            if can_emit && flag.swap(false, Ordering::Relaxed) {
                                if let Ok(mut lp) = last_pli_kf.try_lock() {
                                    *lp = Some(now);
                                }
                                let sent = enc_cb.force_keyframe();
                                tracing::info!(
                                    sent,
                                    encoder = %enc_cb.element_name,
                                    frame_num = n,
                                    is_screenshare,
                                    "WebRtcVideoSender forced keyframe (PLI/FIR)"
                                );
                            }
                        }
                        let rtp_pts_90k = monotonic_video_pts_90k();
                        if outbound_tx
                            .try_send(WebRtcOutboundSample::video_with_pts(
                                media_kind,
                                codec,
                                bytes.to_vec(),
                                frame_ms,
                                rtp_pts_90k,
                            ))
                            .is_err()
                        {
                            let now = std::time::Instant::now();
                            let can_emit = last_pli_kf.try_lock().ok().is_some_and(|g| {
                                screenshare::should_emit_pli_keyframe(is_screenshare, *g, now)
                            });
                            if can_emit {
                                if let Ok(mut lp) = last_pli_kf.try_lock() {
                                    *lp = Some(now);
                                }
                                let _ = enc_cb.force_keyframe();
                            }
                        }
                        Ok(gst::FlowSuccess::Ok)
                    })
                    .build(),
            );
        }

        let enc_label = primary_encoder.display_label();

        pipeline
            .set_state(gst::State::Playing)
            .map_err(|e| MediaError::Pipeline(format!("WebRTC video sender start failed: {e}")))?;

        // Wait briefly for hardware/PipeWire pipelines to complete async caps/DMA-BUF negotiation
        // (e.g. `pipewiresrc` -> `vapostproc` / `vah264enc`) so driver-specific modifier failures
        // trigger an automatic retry with `allow_hw = false` instead of stalling screensharing.
        if allow_hw && (is_pipewire_screen || primary_encoder.is_hardware) {
            let _ = pipeline.state(Some(gst::ClockTime::from_mseconds(450)));
        }

        // Check for any startup / caps-negotiation bus error (e.g. v4l2src EBUSY, DMA-BUF mismatch)
        if let Some(bus) = pipeline.bus() {
            while let Some(msg) = bus.pop_filtered(&[gst::MessageType::Error]) {
                if let gst::MessageView::Error(e) = msg.view() {
                    let _ = pipeline.set_state(gst::State::Null);
                    return Err(MediaError::Pipeline(format!(
                        "WebRTC video sender error: {} ({:?})",
                        e.error(),
                        e.debug()
                    )));
                }
            }
        }

        if is_pipewire_screen {
            let _ = start_guard.disarm_deferred();
        } else {
            start_guard.disarm();
        }
        tracing::info!(
            encoder = %enc_label,
            is_screenshare,
            simulcast_layers = active_simulcast_specs.len(),
            "Started WebRtcVideoSender"
        );

        Ok(Self {
            pipeline,
            encoder: primary_encoder,
            appsinks,
            simulcast_layers: active_simulcast_specs,
            layer_states,
            preview_sink,
            sent_frames,
            keyframe_flag,
            quality,
            sfu_subscribed_mask,
            applied_bitrate_bps,
            applied_height,
            on_stream_ended,
            #[cfg(target_os = "linux")]
            _portal_fd_owner: std::sync::Mutex::new(None),
        })
    }

    /// Retains a ref-counted handle to the Wayland portal PipeWire FD so `pipewiresrc` is
    /// structurally guaranteed to tear down before the underlying FD closes.
    #[cfg(target_os = "linux")]
    pub fn set_portal_fd_owner(&self, fd: Arc<std::os::fd::OwnedFd>) {
        if let Ok(mut guard) = self._portal_fd_owner.lock() {
            *guard = Some(fd);
        }
    }

    /// Registers a one-shot callback invoked when an external desktop-shell stop (e.g. GNOME
    /// top-bar "Stop Sharing" button) terminates a PipeWire screen-share stream.
    pub fn set_on_stream_ended<F: FnOnce() + Send + 'static>(&self, cb: F) {
        crate::pipeline::register_stream_ended_callback(&self.on_stream_ended, cb);
    }

    pub fn current_encoded_height(&self) -> u32 {
        self.applied_height.load(Ordering::Relaxed)
    }

    pub fn is_simulcast(&self) -> bool {
        self.layer_states.len() >= 2
    }

    pub fn simulcast_layer_specs(&self) -> &[SimulcastLayerSpec] {
        &self.simulcast_layers
    }

    /// Returns the RIDs of currently active (unsuspended by BWE) simulcast layers.
    pub fn active_simulcast_rids(&self) -> Vec<String> {
        self.layer_states
            .iter()
            .filter(|l| l.active.load(Ordering::Relaxed))
            .map(|l| l.spec.rid.clone())
            .collect()
    }

    /// Returns `(rid, sent_frames)` for each configured simulcast layer (`q`, `h`, `f`).
    pub fn layer_sent_frames(&self) -> Vec<(String, u64)> {
        self.layer_states
            .iter()
            .map(|l| (l.spec.rid.clone(), l.sent_frames.load(Ordering::Relaxed)))
            .collect()
    }

    pub fn codec(&self) -> VideoCodec {
        self.encoder.codec
    }
}

#[cfg(test)]
impl WebRtcVideoSender {
    pub(crate) fn weak_refs(
        &self,
    ) -> (
        gst::glib::WeakRef<gst::Pipeline>,
        gst::glib::WeakRef<gst::Element>,
    ) {
        (self.pipeline.downgrade(), self.encoder.element.downgrade())
    }
}
