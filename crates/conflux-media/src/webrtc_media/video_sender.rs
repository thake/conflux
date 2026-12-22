use super::*;

/// itself is enabled so browsers using `AdaptiveStream` `ResizeObserver` (which wait for the
/// first decoded frame before resizing a `0×0` loading `<video>` element) never deadlock on
/// camera `OFF → ON`, while upper layers (`"h"` and `"f"`, ~95% of encode CPU & bitrate) pause
/// cleanly at 0% encode CPU whenever unsubscribed.
pub fn sfu_mask_allows_layer(mask: u8, rid: &str, layer_count: usize) -> bool {
    match rid {
        "q" => true,
        "h" => (mask & SIMULCAST_MASK_H) != 0,
        "f" => {
            if layer_count <= 2 {
                // On 2-layer SD ladders (`q` + `f`), either Medium or High SFU demand maps to `f`.
                (mask & (SIMULCAST_MASK_F | SIMULCAST_MASK_H)) != 0
            } else {
                (mask & SIMULCAST_MASK_F) != 0
            }
        }
        _ => mask != 0,
    }
}

/// Spatial and bitrate specification for one outbound RFC 8851/8853 simulcast video layer.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct SimulcastLayerSpec {
    pub rid: String,
    pub width: i32,
    pub height: i32,
    pub max_bitrate_bps: u32,
    pub max_fps: i32,
}

impl SimulcastLayerSpec {
    /// Resolution-adaptive SFU webcam simulcast ladder matching LiveKit's official JS/Chrome SDK:
    /// - **360p / 480p SD (`< 1100w && < 640h`):** **2 layers** (`"q"` thumbnail + `"f"` full) —
    ///   eliminates the redundant middle encoder branch for ~20% lower encode CPU & bitrate.
    /// - **720p HD (`1280×720`) & 1080p Full HD (`1920×1080`):** **3 layers** (`"q"` / `"h"` / `"f"`:
    ///   `320×180`/`640×360`/`1280×720` at 720p; `480×270`/`960×540`/`1920×1080` at 1080p).
    pub fn default_webcam_layers(width: i32, height: i32, fps: i32) -> Vec<Self> {
        let even = |v: i32| ((v.max(64)) / 2) * 2;
        let fw = even(width);
        let fh = even(height);
        let top_fps = fps.max(15);

        // 720p HD & 1080p Full HD: full 3-layer spatial ladder (`q` / `h` / `f`)
        if fw >= 1100 || fh >= 640 {
            let hw = even((fw / 2).max(240));
            let hh = even((fh / 2).max(180));
            // Keep quarter-layer >= 176x132 so hardware encoders (VA-API min 128x128, NVENC min 145x49) link cleanly.
            let qw = even((fw / 4).max(176));
            let qh = even((fh / 4).max(132));
            let (q_bps, h_bps, f_bps) = if fw >= 1600 || fh >= 900 {
                // 1080p Full HD ladder (480x270 / 960x540 / 1920x1080)
                (250_000, 900_000, 3_200_000)
            } else {
                // 720p HD ladder (320x180 / 640x360 / 1280x720)
                (150_000, 500_000, 1_700_000)
            };
            return vec![
                Self {
                    rid: "q".to_string(),
                    width: qw,
                    height: qh,
                    max_bitrate_bps: q_bps,
                    max_fps: top_fps.min(15),
                },
                Self {
                    rid: "h".to_string(),
                    width: hw,
                    height: hh,
                    max_bitrate_bps: h_bps,
                    max_fps: top_fps.min(24),
                },
                Self {
                    rid: "f".to_string(),
                    width: fw,
                    height: fh,
                    max_bitrate_bps: f_bps,
                    max_fps: top_fps,
                },
            ];
        }

        // 360p / 480p SD: 2-layer ladder (`q` half-scale thumbnail + `f` full), matching Chrome & LiveKit JS SDK
        let qw = even((fw / 2).max(176));
        let qh = even((fh / 2).max(132));
        let (q_bps, f_bps) = if fh >= 440 {
            // 480p ladder (320x240 / 640x480)
            (150_000, 750_000)
        } else {
            // 360p ladder (320x180 / 640x360)
            (140_000, 650_000)
        };
        vec![
            Self {
                rid: "q".to_string(),
                width: qw,
                height: qh,
                max_bitrate_bps: q_bps,
                max_fps: top_fps.min(15),
            },
            Self {
                rid: "f".to_string(),
                width: fw,
                height: fh,
                max_bitrate_bps: f_bps,
                max_fps: top_fps,
            },
        ]
    }
}

/// Returns `true` when `CONFLUX_SIMULCAST=0` explicitly disables multi-layer simulcast encoding.
pub fn is_simulcast_env_disabled() -> bool {
    matches!(
        std::env::var("CONFLUX_SIMULCAST").ok().as_deref(),
        Some("0" | "false" | "off")
    )
}

struct SimulcastLayerState {
    spec: SimulcastLayerSpec,
    valve: gst::glib::WeakRef<gst::Element>,
    encoder: hwaccel::WeakVideoEncoder,
    active: Arc<AtomicBool>,
    force_kf: Arc<AtomicBool>,
    awaiting_keyframe: Arc<AtomicBool>,
    applied_bps: Arc<AtomicU32>,
    sent_frames: Arc<AtomicU64>,
}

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
        let start_guard =
            crate::pipeline::PipelineStartGuard::new(&pipeline, "conflux-webrtc-video-tx");
        let is_webcam_source = matches!(source, VideoSource::Webcam);
        let is_pipewire_screen = matches!(source, VideoSource::PipeWireNode { .. });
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
                    .property("keepalive-time", 500i32)
                    .build()
                    .map_err(|_| MediaError::MissingElement("pipewiresrc".into()))?
            }
            VideoSource::TestPattern => gst::ElementFactory::make("videotestsrc")
                .property("is-live", true)
                .property_from_str("pattern", "ball")
                .build()
                .map_err(|_| MediaError::MissingElement("videotestsrc".into()))?,
        };

        let conv_in = gst::ElementFactory::make("videoconvert")
            .build()
            .map_err(|_| MediaError::MissingElement("videoconvert".into()))?;
        let scale = gst::ElementFactory::make("videoscale")
            .build()
            .map_err(|_| MediaError::MissingElement("videoscale".into()))?;
        // For PipeWire screen shares (variable 0/1 fps on static Wayland desktops), let videorate
        // duplicate frames to a steady constant framerate so the encoder continuously produces frames & keyframes.
        let rate = if is_pipewire_screen {
            gst::ElementFactory::make("videorate")
                .build()
                .map_err(|_| MediaError::MissingElement("videorate".into()))?
        } else {
            gst::ElementFactory::make("videorate")
                .property("drop-only", true)
                .property("max-rate", fps.max(5))
                .build()
                .map_err(|_| MediaError::MissingElement("videorate".into()))?
        };
        let mut rgba_caps_builder = gst::Caps::builder("video/x-raw")
            .field("width", width)
            .field("height", height);
        let has_rgba_effect = effect.is_some();
        // Only force RGBA when the background-effects pad probe is attached; otherwise let
        // GStreamer negotiate native YUV (NV12/I420) directly to the encoder.
        if has_rgba_effect {
            rgba_caps_builder = rgba_caps_builder.field("format", "RGBA");
        }
        if is_pipewire_screen {
            rgba_caps_builder =
                rgba_caps_builder.field("framerate", gst::Fraction::new(fps.max(5), 1));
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

        pipeline
            .add_many([&src, &conv_in, &scale, &rate, &rgba_filter, &tee])
            .map_err(|e| MediaError::Pipeline(e.to_string()))?;
        // Webcam (`drop-only=true`): drop excess frames BEFORE scaling/CSC, and scale BEFORE CSC.
        // PipeWire screenshare (variable 0/1 fps): scale BEFORE CSC, keep `videorate` after so
        // duplicated static desktop frames are not re-scaled/re-converted 15x/sec.
        if is_pipewire_screen {
            gst::Element::link_many([&src, &scale, &conv_in, &rate, &rgba_filter, &tee])
        } else {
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
        let initial_bitrate_bps: u32 = if is_screenshare { 1_200_000 } else { 550_000 };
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
            // Multi-layer RFC 8851/8853 Simulcast (`q` / `h` / `f`):
            // Camera capture + background blur/virtual-bg run ONCE upstream of `tee`,
            // then fan out into parallel spatial/bitrate encoder branches.
            let mut appsinks_and_layers: Vec<(gst_app::AppSink, usize)> = Vec::new();
            let mut top_enc: Option<BuiltVideoEncoder> = None;

            for (idx, spec) in simulcast_specs.iter().cloned().enumerate() {
                let q_enc = gst::ElementFactory::make("queue")
                    .property_from_str("leaky", "downstream")
                    .property("max-size-buffers", 2u32)
                    .build()
                    .map_err(|_| MediaError::MissingElement("queue".into()))?;
                // Upstream valve (`M5`) stops scaling/CSC/encoding completely whenever BWE
                // suspends a higher spatial layer (`h` or `f`)!
                let valve = gst::ElementFactory::make("valve")
                    .property("drop", false)
                    .build()
                    .map_err(|_| MediaError::MissingElement("valve".into()))?;
                let layer_rate = gst::ElementFactory::make("videorate")
                    .property("drop-only", true)
                    .property("max-rate", spec.max_fps.max(5))
                    .build()
                    .map_err(|_| MediaError::MissingElement("videorate".into()))?;
                let layer_scale = gst::ElementFactory::make("videoscale")
                    .build()
                    .map_err(|_| MediaError::MissingElement("videoscale".into()))?;
                let conv_enc = gst::ElementFactory::make("videoconvert")
                    .build()
                    .map_err(|_| MediaError::MissingElement("videoconvert".into()))?;
                let init_layer_bps = ((spec.max_bitrate_bps as u64 * 2) / 3)
                    .clamp(85_000, spec.max_bitrate_bps as u64)
                    as u32;
                // Hardware encoders (e.g. VA-API min 128x128, NVENC min 145x49) reject tiny
                // sub-128px dimensions; fall back to CPU for any custom sub-128px layer.
                let allow_hw_for_layer = allow_hw && spec.width >= 128 && spec.height >= 128;
                let built_enc = hwaccel::build_video_encoder(
                    codec,
                    init_layer_bps,
                    spec.max_fps.max(10),
                    allow_hw_for_layer,
                )?;
                let enc_fmt_caps = gst::Caps::builder("video/x-raw")
                    .field("format", built_enc.input_format)
                    .field("width", spec.width)
                    .field("height", spec.height)
                    .build();
                let enc_fmt_filter = gst::ElementFactory::make("capsfilter")
                    .property("caps", &enc_fmt_caps)
                    .build()
                    .map_err(|_| MediaError::MissingElement("capsfilter".into()))?;
                let appsink = gst::ElementFactory::make("appsink")
                    .property("sync", false)
                    .property("async", false)
                    .property("max-buffers", 4u32)
                    .property("drop", true)
                    .build()
                    .map_err(|_| MediaError::MissingElement("appsink".into()))?
                    .downcast::<gst_app::AppSink>()
                    .map_err(|_| MediaError::Pipeline("simulcast sink is not AppSink".into()))?;

                pipeline
                    .add_many([
                        &q_enc,
                        &valve,
                        &layer_rate,
                        &layer_scale,
                        &conv_enc,
                        &enc_fmt_filter,
                        &built_enc.element,
                        appsink.upcast_ref(),
                    ])
                    .map_err(|e| MediaError::Pipeline(e.to_string()))?;

                if codec == VideoCodec::H264 {
                    let h264_caps = gst::Caps::builder("video/x-h264")
                        .field("profile", "constrained-baseline")
                        .field("stream-format", "byte-stream")
                        .field("alignment", "au")
                        .build();
                    let h264_cf = gst::ElementFactory::make("capsfilter")
                        .property("caps", &h264_caps)
                        .build()
                        .map_err(|_| MediaError::MissingElement("capsfilter".into()))?;
                    let h264_parse = gst::ElementFactory::make("h264parse")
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
                    pipeline
                        .add_many([&h264_cf, &h264_parse, &out_cf])
                        .map_err(|e| MediaError::Pipeline(e.to_string()))?;
                    gst::Element::link_many([
                        &tee,
                        &q_enc,
                        &valve,
                        &layer_rate,
                        &layer_scale,
                        &conv_enc,
                        &enc_fmt_filter,
                        &built_enc.element,
                        &h264_cf,
                        &h264_parse,
                        &out_cf,
                        appsink.upcast_ref(),
                    ])
                    .map_err(|e| {
                        MediaError::Pipeline(format!(
                            "WebRTC H.264 simulcast layer '{}' link failed: {e}",
                            spec.rid
                        ))
                    })?;
                } else {
                    gst::Element::link_many([
                        &tee,
                        &q_enc,
                        &valve,
                        &layer_rate,
                        &layer_scale,
                        &conv_enc,
                        &enc_fmt_filter,
                        &built_enc.element,
                        appsink.upcast_ref(),
                    ])
                    .map_err(|e| {
                        MediaError::Pipeline(format!(
                            "WebRTC simulcast layer '{}' link failed: {e}",
                            spec.rid
                        ))
                    })?;
                }

                top_enc = Some(built_enc.clone());
                active_simulcast_specs.push(spec.clone());
                layer_states.push(Arc::new(SimulcastLayerState {
                    applied_bps: Arc::new(AtomicU32::new(init_layer_bps)),
                    spec,
                    valve: valve.downgrade(),
                    encoder: built_enc.downgrade(),
                    active: Arc::new(AtomicBool::new(true)),
                    force_kf: Arc::new(AtomicBool::new(false)),
                    awaiting_keyframe: Arc::new(AtomicBool::new(false)),
                    sent_frames: Arc::new(AtomicU64::new(0)),
                }));
                appsinks.push(appsink.clone());
                appsinks_and_layers.push((appsink, idx));
            }

            primary_encoder = top_enc.expect("simulcast has >= 2 layers");
            let all_layers = Arc::new(layer_states.clone());

            // Upstream pad probe on `tee` sink (BEFORE per-layer valves) evaluates BOTH:
            //   1) Server-driven LiveKit `SubscribedQualityUpdate` layer mask (pausing unused high
            //      layers to 0% encode CPU — and safely resuming even if ALL layers were paused!), and
            //   2) Congestion-driven BWE layer suspension & active-layer budget partitioning.
            if let Some(tee_sink) = tee.static_pad("sink") {
                let all_layers_probe = Arc::clone(&all_layers);
                let quality_probe = Arc::clone(&quality);
                let sfu_mask_probe = Arc::clone(&sfu_subscribed_mask);
                let applied_top_probe = Arc::clone(&applied_bitrate_bps);
                tee_sink.add_probe(gst::PadProbeType::BUFFER, move |_, _| {
                    let sfu_mask = sfu_mask_probe
                        .try_lock()
                        .ok()
                        .and_then(|g| g.as_ref().map(|a| a.load(Ordering::Relaxed)))
                        .unwrap_or(SIMULCAST_MASK_ALL);
                    let (raw_target_opt, ext_max_h) = quality_probe
                        .try_lock()
                        .ok()
                        .and_then(|g| {
                            g.as_ref().map(|q| {
                                (
                                    Some(q.target_bps().clamp(80_000, 4_000_000)),
                                    q.external_max_height(),
                                )
                            })
                        })
                        .unwrap_or((None, 0));
                    let layer_count = all_layers_probe.len();
                    let mut should_enable: Vec<bool> = Vec::with_capacity(layer_count);

                    for (li, l) in all_layers_probe.iter().enumerate() {
                        let was_active = l.active.load(Ordering::Relaxed);
                        let sfu_ok = sfu_mask_allows_layer(sfu_mask, &l.spec.rid, layer_count);
                        let height_ok =
                            li == 0 || ext_max_h == 0 || (l.spec.height as u32) <= ext_max_h;
                        let bwe_ok = match raw_target_opt {
                            None => true,
                            Some(raw_target) => {
                                if layer_count <= 2 {
                                    match li {
                                        0 => true,
                                        _ => {
                                            if was_active {
                                                raw_target >= 240_000
                                            } else {
                                                raw_target >= 280_000
                                            }
                                        }
                                    }
                                } else {
                                    match li {
                                        0 => true,
                                        1 => {
                                            if was_active {
                                                raw_target >= 210_000
                                            } else {
                                                raw_target >= 250_000
                                            }
                                        }
                                        _ => {
                                            if was_active {
                                                raw_target >= 460_000
                                            } else {
                                                raw_target >= 520_000
                                            }
                                        }
                                    }
                                }
                            }
                        };
                        should_enable.push(sfu_ok && height_ok && bwe_ok);
                    }

                    let active_cnt = should_enable.iter().filter(|&&b| b).count();
                    let mut active_seen = 0usize;
                    let mut total_active_bps: u32 = 0;

                    for (li, l) in all_layers_probe.iter().enumerate() {
                        let was_active = l.active.load(Ordering::Relaxed);
                        let should_be_active = should_enable[li];
                        if should_be_active != was_active {
                            l.active.store(should_be_active, Ordering::Relaxed);
                            if let Some(v) = l.valve.upgrade() {
                                v.set_property("drop", !should_be_active);
                            }
                            if should_be_active {
                                l.awaiting_keyframe.store(true, Ordering::Relaxed);
                                l.force_kf.store(true, Ordering::Relaxed);
                                let _ = l.encoder.force_keyframe();
                            }
                            tracing::info!(
                                rid = %l.spec.rid,
                                active = should_be_active,
                                sfu_mask,
                                bwe_target_kbps = raw_target_opt.unwrap_or(0) / 1000,
                                "Simulcast updated layer active state (BWE + SFU SubscribedQualityUpdate)"
                            );
                        }
                        if should_be_active {
                            if let Some(raw_target) = raw_target_opt {
                                // Partition `raw_target` strictly across currently active layers so
                                // paused layers never steal bitrate budget from active ones.
                                let share = match (active_cnt, active_seen) {
                                    (1, _) => raw_target,
                                    (2, 0) => raw_target * 30 / 100,
                                    (2, _) => raw_target.saturating_sub(total_active_bps),
                                    (_, 0) => raw_target * 15 / 100,
                                    (_, 1) => raw_target * 30 / 100,
                                    _ => raw_target.saturating_sub(total_active_bps),
                                };
                                let min_bps = match li {
                                    0 => 60_000,
                                    1 => 120_000,
                                    _ => 220_000,
                                };
                                let desired = share.clamp(min_bps, l.spec.max_bitrate_bps);
                                let cur = l.applied_bps.load(Ordering::Relaxed);
                                if desired.abs_diff(cur) >= (cur / 20).max(12_000) {
                                    l.encoder.set_bitrate_bps(desired);
                                    l.applied_bps.store(desired, Ordering::Relaxed);
                                }
                            }
                            active_seen += 1;
                            total_active_bps =
                                total_active_bps.saturating_add(l.applied_bps.load(Ordering::Relaxed));
                        }
                    }
                    applied_top_probe.store(total_active_bps, Ordering::Relaxed);
                    gst::PadProbeReturn::Ok
                });
            }

            for (appsink, idx) in appsinks_and_layers {
                let layer = Arc::clone(&all_layers[idx]);
                let all_layers_cb = Arc::clone(&all_layers);
                let out_tx_cb = outbound_tx.clone();
                let sent_base_cb = Arc::clone(&sent_frames);
                let keyframe_cb = Arc::clone(&keyframe_flag);
                let frame_ms = (1000 / layer.spec.max_fps.max(1)) as u32;

                appsink.set_callbacks(
                    gst_app::AppSinkCallbacks::builder()
                        .new_sample(move |sink| {
                            let sample = sink.pull_sample().map_err(|_| gst::FlowError::Eos)?;

                            // Fan out remote PLI/FIR keyframe requests to EVERY simulcast layer!
                            if let Ok(guard) = keyframe_cb.try_lock()
                                && let Some(ref flag) = *guard
                                && flag.swap(false, Ordering::Relaxed)
                            {
                                for l in all_layers_cb.iter() {
                                    l.force_kf.store(true, Ordering::Relaxed);
                                }
                            }

                            if !layer.active.load(Ordering::Relaxed) {
                                return Ok(gst::FlowSuccess::Ok);
                            }

                            if layer.force_kf.swap(false, Ordering::Relaxed) {
                                let _ = layer.encoder.force_keyframe();
                            }

                            let buf = sample.buffer().ok_or(gst::FlowError::Error)?;
                            // After resuming a suspended layer (`C3.2`), drop any stale buffered
                            // delta P-frames until the encoder emits a clean IDR keyframe!
                            if layer.awaiting_keyframe.load(Ordering::Relaxed) {
                                let is_delta = buf.flags().contains(gst::BufferFlags::DELTA_UNIT);
                                if is_delta {
                                    let _ = layer.encoder.force_keyframe();
                                    return Ok(gst::FlowSuccess::Ok);
                                }
                                layer.awaiting_keyframe.store(false, Ordering::Relaxed);
                            }
                            let map = buf.map_readable().map_err(|_| gst::FlowError::Error)?;
                            let bytes = map.as_slice();
                            let ln = layer.sent_frames.fetch_add(1, Ordering::Relaxed) + 1;
                            // Count frames on the lowest currently-active layer so `sent_frame_count`
                            // stays accurate even if the SFU pauses `q` while `h`/`f` remain active.
                            let is_lowest_active = all_layers_cb
                                .iter()
                                .position(|l| l.active.load(Ordering::Relaxed))
                                == Some(idx);
                            if is_lowest_active {
                                sent_base_cb.fetch_add(1, Ordering::Relaxed);
                            }
                            if ln == 1 {
                                tracing::info!(
                                    rid = %layer.spec.rid,
                                    width = layer.spec.width,
                                    height = layer.spec.height,
                                    kbps = layer.applied_bps.load(Ordering::Relaxed) / 1000,
                                    encoder = %layer.encoder.display_label(),
                                    bytes = bytes.len(),
                                    "WebRtcVideoSender encoded first simulcast layer frame"
                                );
                            }
                            let rtp_pts_90k = monotonic_video_pts_90k();
                            if out_tx_cb
                                .try_send(WebRtcOutboundSample::video_with_rid_and_pts(
                                    media_kind,
                                    codec,
                                    layer.spec.rid.clone(),
                                    bytes.to_vec(),
                                    frame_ms,
                                    rtp_pts_90k,
                                ))
                                .is_err()
                            {
                                layer.force_kf.store(true, Ordering::Relaxed);
                            }
                            Ok(gst::FlowSuccess::Ok)
                        })
                        .build(),
                );
            }
        } else {
            // Single-layer adaptive encoder branch (screen share, MCU/non-simulcast SFU, or disabled)
            let q_enc = gst::ElementFactory::make("queue")
                .property_from_str("leaky", "downstream")
                .property("max-size-buffers", 2u32)
                .build()
                .map_err(|_| MediaError::MissingElement("queue".into()))?;
            let conv_enc = gst::ElementFactory::make("videoconvert")
                .build()
                .map_err(|_| MediaError::MissingElement("videoconvert".into()))?;
            let built_enc =
                hwaccel::build_video_encoder(codec, initial_bitrate_bps, fps.max(15), allow_hw)?;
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
                            if has_rgba_effect {
                                cb = cb.field("format", "RGBA");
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
        })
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
        let _ = self.pipeline.set_state(gst::State::Null);
        for sink in &self.appsinks {
            sink.set_callbacks(gst_app::AppSinkCallbacks::builder().build());
        }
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
