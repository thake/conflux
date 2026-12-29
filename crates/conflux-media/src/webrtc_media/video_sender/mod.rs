use super::*;

/// itself is enabled so browsers using `AdaptiveStream` `ResizeObserver` (which wait for the
/// first decoded frame before resizing a `0×0` loading `<video>` element) never deadlock on
/// camera `OFF → ON`, while upper layers (`"h"` and `"f"`, ~95% of encode CPU & bitrate) pause
/// cleanly at 0% encode CPU whenever unsubscribed.
mod simulcast;
use simulcast::SimulcastLayerState;
pub use simulcast::{SimulcastLayerSpec, is_simulcast_env_disabled, sfu_mask_allows_layer};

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
        let on_stream_ended: crate::pipeline::StreamEndedCallbackSlot =
            Arc::new(std::sync::Mutex::new(None));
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
        let conv_in = gst::ElementFactory::make("videoconvert")
            .property("n-threads", csc_threads)
            .build()
            .map_err(|_| MediaError::MissingElement("videoconvert".into()))?;
        let scale = gst::ElementFactory::make("videoscale")
            .build()
            .map_err(|_| MediaError::MissingElement("videoscale".into()))?;
        // Cap both webcam and PipeWire screen share with a `drop-only` `videorate` BEFORE scaling
        // & color conversion. For PipeWire Wayland screencasts, we intentionally preserve variable
        // damage-driven `0/1` fps (with `keepalive-time=1000` giving 1 fps on static slides and up
        // to `fps` during motion) rather than duplicating static 1440p frames into CPU `vp8enc`.
        let max_fps = fps.clamp(5, 30);
        let rate = gst::ElementFactory::make("videorate")
            .property("drop-only", true)
            .property("max-rate", max_fps)
            .build()
            .map_err(|_| MediaError::MissingElement("videorate".into()))?;
        let mut rgba_caps_builder = gst::Caps::builder("video/x-raw")
            .field("width", width)
            .field("height", height);
        let has_effect = effect.is_some();
        // Negotiate compact native I420 when background effects are attached (2.67x smaller than
        // RGBA -> eliminates both CPU videoconvert stages on capture & encode and cuts GPU upload/
        // readback bandwidth by 2.67x!).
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

        // For PipeWire Wayland screencasts, negotiate `max-framerate` directly upstream with
        // GNOME Shell / KWin via a `capsfilter` right after `pipewiresrc` so the compositor itself
        // caps capture rate to the protocol's native screenshare FPS instead of doing 60 Hz readbacks!
        if is_pipewire_screen {
            let pw_caps = build_pipewire_screen_caps(max_fps);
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

        let sent_frames = Arc::new(AtomicU64::new(0));
        let keyframe_flag: Arc<std::sync::Mutex<Option<Arc<AtomicBool>>>> =
            Arc::new(std::sync::Mutex::new(None));
        let quality: Arc<std::sync::Mutex<Option<Arc<AdaptiveVideoQuality>>>> =
            Arc::new(std::sync::Mutex::new(None));
        let sfu_subscribed_mask: Arc<std::sync::Mutex<Option<Arc<AtomicU8>>>> =
            Arc::new(std::sync::Mutex::new(None));
        let initial_bitrate_bps: u32 = if is_screenshare { 1_500_000 } else { 550_000 };
        let applied_bitrate_bps = Arc::new(AtomicU32::new(initial_bitrate_bps));
        let applied_height = Arc::new(AtomicU32::new(height.max(90) as u32));

        // Optional GTK4 paintable sink branch for live local PiP preview (webcam only, mirrored
        // horizontally for physical webcam sources while keeping outbound video un-mirrored).
        let preview_sink = if !is_pipewire_screen
            && !is_screenshare
            && let Ok(gtk_sink) = gst::ElementFactory::make("gtk4paintablesink")
                .property("sync", false)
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
                if gst::Element::link_many([&tee, &q_prev, &conv_prev, &flip, &gtk_sink]).is_ok() {
                    Some(gtk_sink)
                } else {
                    None
                }
            } else {
                let _ = pipeline.add_many([&q_prev, &conv_prev, &gtk_sink]);
                if gst::Element::link_many([&tee, &q_prev, &conv_prev, &gtk_sink]).is_ok() {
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
            primary_encoder = simulcast::build_simulcast_branches(
                &pipeline,
                &tee,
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
            let conv_enc = gst::ElementFactory::make("videoconvert")
                .property("n-threads", csc_threads)
                .build()
                .map_err(|_| MediaError::MissingElement("videoconvert".into()))?;
            let built_enc =
                hwaccel::build_video_encoder(codec, initial_bitrate_bps, fps.max(15), allow_hw)?;
            hwaccel::tune_vpx_encoder(&built_enc, is_screenshare, height);
            let enc_fmt_caps = gst::Caps::builder("video/x-raw")
                .field("format", built_enc.input_format)
                .build();
            let enc_fmt_filter = gst::ElementFactory::make("capsfilter")
                .property("caps", &enc_fmt_caps)
                .build()
                .map_err(|_| MediaError::MissingElement("capsfilter".into()))?;
            let h264_out_stage = if codec == VideoCodec::H264 {
                let h264_caps = gst::Caps::builder("video/x-h264")
                    .field("profile", "constrained-baseline")
                    .field("stream-format", "byte-stream")
                    .field("alignment", "au")
                    .build();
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
                    &tee,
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
                    &tee,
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

            let sent_cb = Arc::clone(&sent_frames);
            let keyframe_cb = Arc::clone(&keyframe_flag);
            let quality_cb = Arc::clone(&quality);
            let applied_br_cb = Arc::clone(&applied_bitrate_bps);
            let enc_cb = built_enc.downgrade();
            let rate_cb = rate.downgrade();
            let base_fps = fps;
            let frame_ms = (1000 / fps.max(1)) as u32;

            // Install dynamic resolution scaling synchronously on `videoscale`'s sink pad
            // (same streaming thread as capture!) so caps renegotiation NEVER races with
            // an in-flight buffer (`GST_FLOW_NOT_NEGOTIATED`).
            if !is_pipewire_screen
                && !is_screenshare
                && enc_cb.supports_in_place_resolution_scaling()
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

            appsink.set_callbacks(
                gst_app::AppSinkCallbacks::builder()
                    .new_sample(move |sink| {
                        let sample = sink.pull_sample().map_err(|_| gst::FlowError::Eos)?;
                        let buf = sample.buffer().ok_or(gst::FlowError::Error)?;
                        let map = buf.map_readable().map_err(|_| gst::FlowError::Error)?;
                        let bytes = map.as_slice();
                        let n = sent_cb.fetch_add(1, Ordering::Relaxed) + 1;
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
                        if let Ok(guard) = keyframe_cb.try_lock()
                            && let Some(ref flag) = *guard
                            && flag.swap(false, Ordering::Relaxed)
                        {
                            let sent = enc_cb.force_keyframe();
                            tracing::info!(
                                sent,
                                encoder = %enc_cb.element_name,
                                frame_num = n,
                                "WebRtcVideoSender forced keyframe (PLI/FIR)"
                            );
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
                            let _ = enc_cb.force_keyframe();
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

        // Check immediately for any synchronous startup bus error (e.g. v4l2src EBUSY)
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

        start_guard.disarm();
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
        })
    }

    /// Registers a one-shot callback invoked when an external desktop-shell stop (e.g. GNOME
    /// top-bar "Stop Sharing" button) terminates a PipeWire screen-share stream.
    pub fn set_on_stream_ended<F: FnOnce() + Send + 'static>(&self, cb: F) {
        if let Ok(mut guard) = self.on_stream_ended.lock() {
            *guard = Some(Box::new(cb));
        }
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

    pub fn encoder_name(&self) -> &str {
        &self.encoder.element_name
    }

    pub fn is_hardware_encoder(&self) -> bool {
        self.encoder.is_hardware
    }

    pub fn encoder_label(&self) -> String {
        self.encoder.display_label()
    }

    pub fn set_keyframe_flag(&self, flag: Arc<AtomicBool>) {
        if let Ok(mut guard) = self.keyframe_flag.lock() {
            *guard = Some(flag);
        }
    }

    pub fn set_quality_controller(&self, q: Arc<AdaptiveVideoQuality>) {
        if let Ok(mut guard) = self.quality.lock() {
            *guard = Some(q);
        }
    }

    /// Attaches a lock-free SFU subscribed-layer bitmask (driven by LiveKit
    /// `SubscribedQualityUpdate`) so unsubscribed spatial layers pause at 0% encode CPU.
    pub fn set_sfu_subscribed_mask(&self, mask: Arc<AtomicU8>) {
        if let Ok(mut guard) = self.sfu_subscribed_mask.lock() {
            *guard = Some(mask);
        }
    }

    pub fn current_bitrate_bps(&self) -> u32 {
        self.applied_bitrate_bps.load(Ordering::Relaxed)
    }

    pub fn force_keyframe(&self) {
        if self.layer_states.is_empty() {
            let _ = self.encoder.force_keyframe();
        } else {
            for l in &self.layer_states {
                l.force_kf.store(true, Ordering::Relaxed);
                let _ = l.encoder.force_keyframe();
            }
        }
    }

    pub fn preview_sink_element(&self) -> Option<&gst::Element> {
        self.preview_sink.as_ref()
    }

    pub fn sent_frame_count(&self) -> u64 {
        self.sent_frames.load(Ordering::Relaxed)
    }
}

impl Drop for WebRtcVideoSender {
    fn drop(&mut self) {
        for sink in &self.appsinks {
            sink.set_callbacks(gst_app::AppSinkCallbacks::builder().build());
        }
        let _ = self.pipeline.set_state(gst::State::Null);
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

/// Builds upstream `capsfilter` caps for `pipewiresrc` screen capture.
///
/// Structure 1 requests variable damage-driven framing (`framerate=0/1`) with an **exact**
/// `max-framerate={max_fps}/1` so `gst_caps_fixate()` negotiates exact `{max_fps}/1` with
/// GNOME Shell / KWin instead of fixating a `[1/1, max_fps/1]` range down to its minimum `1/1`.
/// Range & fixed-rate structures are appended only as lower-priority fallbacks for compositors
/// advertising a lower maximum refresh rate or fixed-rate streams.
pub fn build_pipewire_screen_caps(max_fps: i32) -> gst::Caps {
    let clamped = max_fps.clamp(1, 60);
    let max_frac = gst::Fraction::new(clamped, 1);
    let one_frac = gst::Fraction::new(1, 1);
    let zero_frac = gst::Fraction::new(0, 1);

    let var_exact = gst::Structure::builder("video/x-raw")
        .field("framerate", zero_frac)
        .field("max-framerate", max_frac)
        .build();
    let var_range = gst::Structure::builder("video/x-raw")
        .field("framerate", zero_frac)
        .field("max-framerate", gst::FractionRange::new(one_frac, max_frac))
        .build();
    let fixed_exact = gst::Structure::builder("video/x-raw")
        .field("framerate", max_frac)
        .build();
    let fixed_range = gst::Structure::builder("video/x-raw")
        .field("framerate", gst::FractionRange::new(one_frac, max_frac))
        .build();

    let mut caps = gst::Caps::new_empty();
    {
        let caps_mut = caps.make_mut();
        caps_mut.append_structure(var_exact);
        caps_mut.append_structure(var_range);
        caps_mut.append_structure(fixed_exact);
        caps_mut.append_structure(fixed_range);
    }
    caps
}

#[cfg(test)]
mod pipewire_caps_tests {
    use super::*;

    #[test]
    fn pipewire_screen_caps_fixate_to_exact_protocol_fps_not_1fps() {
        let _ = gst::init();
        let gnome_shell_caps = gst::Caps::builder("video/x-raw")
            .field("format", "BGRA")
            .field("width", 2560i32)
            .field("height", 1440i32)
            .field("framerate", gst::Fraction::new(0, 1))
            .field(
                "max-framerate",
                gst::FractionRange::new(gst::Fraction::new(1, 1), gst::Fraction::new(60, 1)),
            )
            .build();

        for target_fps in [5, 10, 15, 30] {
            let pw_caps = build_pipewire_screen_caps(target_fps);
            let mut intersected = gnome_shell_caps.intersect(&pw_caps);
            intersected.fixate();
            let s = intersected.structure(0).expect("fixated structure");
            assert_eq!(
                s.get::<gst::Fraction>("framerate").unwrap(),
                gst::Fraction::new(0, 1),
                "must preserve damage-driven 0/1 framerate for {target_fps} fps"
            );
            assert_eq!(
                s.get::<gst::Fraction>("max-framerate").unwrap(),
                gst::Fraction::new(target_fps, 1),
                "max-framerate must fixate to exact {target_fps}/1, NOT 1/1"
            );
        }
    }
}
