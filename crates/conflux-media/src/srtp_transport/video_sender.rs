use super::*;

///   - encode branch: `x264enc` -> `rtph264pay` -> `srtpenc` -> `udpsink`
///   - optional local preview branch: `queue` -> `videoconvert` -> `gtk4paintablesink`
pub struct SrtpVideoSender {
    pipeline: gst::Pipeline,
    #[allow(dead_code)]
    encoder_weak: gst::glib::WeakRef<gst::Element>,
    preview_sink: Option<gst::Element>,
    quality: Arc<std::sync::Mutex<Option<Arc<AdaptiveVideoQuality>>>>,
    applied_bitrate_bps: Arc<AtomicU32>,
    applied_height: Arc<AtomicU32>,
    encoder_name: String,
    is_hardware_encoder: bool,
    /// Retains the Wayland portal PipeWire FD (if any) until *after* `pipeline` is stopped.
    #[cfg(target_os = "linux")]
    #[allow(dead_code)]
    portal_fd_owner: std::sync::Mutex<Option<Arc<std::os::fd::OwnedFd>>>,
}

impl SrtpVideoSender {
    pub fn new_test_pattern(cfg: &SrtpEndpointConfig, payload_type: u32) -> Result<Self> {
        Self::new_test_pattern_named(cfg, payload_type, "ball")
    }

    pub fn new_test_pattern_named(
        cfg: &SrtpEndpointConfig,
        payload_type: u32,
        pattern: &str,
    ) -> Result<Self> {
        Self::new_test_pattern_with_preview(cfg, payload_type, pattern, false)
    }

    pub fn new_test_pattern_with_preview(
        cfg: &SrtpEndpointConfig,
        payload_type: u32,
        pattern: &str,
        with_preview: bool,
    ) -> Result<Self> {
        let src = gst::ElementFactory::make("videotestsrc")
            .property("is-live", true)
            .property_from_str("pattern", pattern)
            .build()
            .map_err(|_| MediaError::MissingElement("videotestsrc".into()))?;
        Self::new_with_preview(src, cfg, payload_type, with_preview)
    }

    /// Creates a synthetic SRTP H.264/X-H264UC test-pattern video sender with an explicit RTP SSRC.
    /// Useful for simulating multiple concurrent remote gallery participants over a single multiplexed port.
    pub fn new_test_pattern_with_ssrc(
        cfg: &SrtpEndpointConfig,
        payload_type: u32,
        pattern: &str,
        ssrc: u32,
    ) -> Result<Self> {
        let src = gst::ElementFactory::make("videotestsrc")
            .property("is-live", true)
            .property_from_str("pattern", pattern)
            .build()
            .map_err(|_| MediaError::MissingElement("videotestsrc".into()))?;
        Self::new_inner(
            src,
            cfg,
            payload_type,
            false,
            false,
            None,
            Some(ssrc),
            320,
            180,
            15,
            250_000,
        )
    }

    pub fn new_webcam(cfg: &SrtpEndpointConfig, payload_type: u32) -> Result<Self> {
        Self::new_webcam_with_preview(cfg, payload_type, false)
    }

    pub fn new_webcam_with_preview(
        cfg: &SrtpEndpointConfig,
        payload_type: u32,
        with_preview: bool,
    ) -> Result<Self> {
        Self::new_webcam_with_device(cfg, payload_type, with_preview, None)
    }

    pub fn new_webcam_with_device(
        cfg: &SrtpEndpointConfig,
        payload_type: u32,
        with_preview: bool,
        cam_target: Option<&str>,
    ) -> Result<Self> {
        Self::new_webcam_with_device_and_effect(cfg, payload_type, with_preview, cam_target, None)
    }

    pub fn new_webcam_with_device_and_effect(
        cfg: &SrtpEndpointConfig,
        payload_type: u32,
        with_preview: bool,
        cam_target: Option<&str>,
        effect: Option<crate::effects::SharedBackgroundEffect>,
    ) -> Result<Self> {
        Self::new_webcam_with_device_effect_and_ssrc(
            cfg,
            payload_type,
            with_preview,
            cam_target,
            effect,
            None,
        )
    }

    pub fn new_webcam_with_device_effect_and_ssrc(
        cfg: &SrtpEndpointConfig,
        payload_type: u32,
        with_preview: bool,
        cam_target: Option<&str>,
        effect: Option<crate::effects::SharedBackgroundEffect>,
        ssrc_override: Option<u32>,
    ) -> Result<Self> {
        let src = crate::platform::make_camera_source(cam_target)?;
        let preset = crate::quality::camera_resolution_preset();
        let (w, h) = preset.dimensions();
        Self::new_inner(
            src,
            cfg,
            payload_type,
            with_preview,
            true,
            effect,
            ssrc_override,
            w,
            h,
            preset.fps(),
            preset.bitrate_config().start_bps,
        )
    }

    pub fn new_pipewire_node(
        fd: i32,
        node_id: u32,
        cfg: &SrtpEndpointConfig,
        payload_type: u32,
    ) -> Result<Self> {
        Self::new_pipewire_node_with_preview(fd, node_id, cfg, payload_type, false)
    }

    pub fn new_pipewire_node_with_preview(
        fd: i32,
        node_id: u32,
        cfg: &SrtpEndpointConfig,
        payload_type: u32,
        with_preview: bool,
    ) -> Result<Self> {
        Self::new_pipewire_node_with_preview_and_ssrc(
            fd,
            node_id,
            cfg,
            payload_type,
            with_preview,
            None,
        )
    }

    pub fn new_pipewire_node_with_preview_and_ssrc(
        fd: i32,
        node_id: u32,
        cfg: &SrtpEndpointConfig,
        payload_type: u32,
        with_preview: bool,
        ssrc_override: Option<u32>,
    ) -> Result<Self> {
        Self::new_pipewire_node_with_preview_and_size(
            fd,
            node_id,
            cfg,
            payload_type,
            with_preview,
            ssrc_override,
            1920,
            1080,
        )
    }

    #[allow(clippy::too_many_arguments)]
    pub fn new_pipewire_node_with_preview_and_size(
        fd: i32,
        node_id: u32,
        cfg: &SrtpEndpointConfig,
        payload_type: u32,
        with_preview: bool,
        ssrc_override: Option<u32>,
        width: i32,
        height: i32,
    ) -> Result<Self> {
        let src = gst::ElementFactory::make("pipewiresrc")
            .property("fd", fd)
            .property("path", node_id.to_string())
            .property("do-timestamp", true)
            .build()
            .map_err(|_| MediaError::MissingElement("pipewiresrc".into()))?;
        // Never horizontally mirror desktop screen shares (`mirror_preview = false`)
        Self::new_inner(
            src,
            cfg,
            payload_type,
            with_preview,
            false,
            None,
            ssrc_override,
            width.clamp(320, 1920),
            height.clamp(240, 1080),
            15,
            1_800_000,
        )
    }

    pub fn new(src: gst::Element, cfg: &SrtpEndpointConfig, payload_type: u32) -> Result<Self> {
        Self::new_with_preview(src, cfg, payload_type, false)
    }

    pub fn new_with_preview(
        src: gst::Element,
        cfg: &SrtpEndpointConfig,
        payload_type: u32,
        with_preview: bool,
    ) -> Result<Self> {
        Self::new_with_preview_and_effect(src, cfg, payload_type, with_preview, None)
    }

    pub fn new_with_preview_and_effect(
        src: gst::Element,
        cfg: &SrtpEndpointConfig,
        payload_type: u32,
        with_preview: bool,
        effect: Option<crate::effects::SharedBackgroundEffect>,
    ) -> Result<Self> {
        let preset = crate::quality::camera_resolution_preset();
        let (w, h) = preset.dimensions();
        Self::new_inner(
            src,
            cfg,
            payload_type,
            with_preview,
            true,
            effect,
            None,
            w,
            h,
            preset.fps(),
            preset.bitrate_config().start_bps,
        )
    }

    #[allow(clippy::too_many_arguments)]
    pub fn new_webcam_with_resolution(
        cfg: &SrtpEndpointConfig,
        payload_type: u32,
        with_preview: bool,
        cam_target: Option<&str>,
        effect: Option<crate::effects::SharedBackgroundEffect>,
        width: i32,
        height: i32,
        fps: i32,
    ) -> Result<Self> {
        let src = crate::platform::make_camera_source(cam_target)?;
        let start_bps = if width >= 1600 {
            2_000_000
        } else if width >= 1100 {
            1_200_000
        } else {
            550_000
        };
        Self::new_inner(
            src,
            cfg,
            payload_type,
            with_preview,
            true,
            effect,
            None,
            width,
            height,
            fps,
            start_bps,
        )
    }

    #[allow(clippy::too_many_arguments)]
    pub(super) fn new_inner(
        src: gst::Element,
        cfg: &SrtpEndpointConfig,
        payload_type: u32,
        with_preview: bool,
        mirror_preview: bool,
        effect: Option<crate::effects::SharedBackgroundEffect>,
        ssrc_override: Option<u32>,
        width: i32,
        height: i32,
        fps: i32,
        initial_bitrate_bps: u32,
    ) -> Result<Self> {
        let pipeline = gst::Pipeline::with_name("sfb-srtp-video-tx");
        crate::pipeline::install_bus_drain_handler(&pipeline, "sfb-srtp-video-tx");

        let conv = make("videoconvert")?;
        let scale = make("videoscale")?;
        let rate = gst::ElementFactory::make("videorate")
            .property("drop-only", true)
            .property("max-rate", fps.max(10))
            .build()
            .map_err(|_| MediaError::MissingElement("videorate".into()))?;
        let effect_stage = if let Some(eff) = effect {
            let i420_caps = gst::Caps::builder("video/x-raw")
                .field("format", "I420")
                .field("width", width)
                .field("height", height)
                .build();
            let i420_filter = gst::ElementFactory::make("capsfilter")
                .property("caps", &i420_caps)
                .build()
                .map_err(|_| MediaError::MissingElement("capsfilter".into()))?;
            crate::effects::attach_rgba_effect_probe(&i420_filter, eff);
            let post_conv = make("videoconvert")?;
            Some((i420_filter, post_conv))
        } else {
            None
        };
        let built_enc = match crate::hwaccel::build_video_encoder(
            crate::hwaccel::VideoCodec::H264,
            initial_bitrate_bps,
            fps.max(15),
            crate::hwaccel::is_hw_accel_enabled(),
        ) {
            Ok(enc) => enc,
            Err(hw_err) if crate::hwaccel::is_hw_accel_enabled() => {
                tracing::warn!(
                    error = %hw_err,
                    "SrtpVideoSender HW H.264 encoder failed; falling back to CPU software encoder"
                );
                crate::hwaccel::build_video_encoder(
                    crate::hwaccel::VideoCodec::H264,
                    initial_bitrate_bps,
                    fps.max(15),
                    false,
                )?
            }
            Err(e) => return Err(e),
        };
        let encoder_name = built_enc.element_name.clone();
        let is_hardware_encoder = built_enc.is_hardware;
        let enc = built_enc.element.clone();
        let encoder_weak = enc.downgrade();
        let enc_label = built_enc.display_label();
        let raw_caps = gst::Caps::builder("video/x-raw")
            .field("format", built_enc.input_format)
            .field("width", width)
            .field("height", height)
            .build();
        let raw_capsfilter = gst::ElementFactory::make("capsfilter")
            .property("caps", &raw_caps)
            .build()
            .map_err(|_| MediaError::MissingElement("capsfilter".into()))?;
        let tee = make("tee")?;
        let enc_queue = make("queue")?;
        let quality: Arc<std::sync::Mutex<Option<Arc<AdaptiveVideoQuality>>>> =
            Arc::new(std::sync::Mutex::new(None));
        let applied_bitrate_bps = Arc::new(AtomicU32::new(initial_bitrate_bps));
        let applied_height = Arc::new(AtomicU32::new(height.max(90) as u32));
        // Install dynamic `[MS-RTP]` VSR resolution scaling synchronously on `videoscale`'s
        // sink pad (capture streaming thread) so caps renegotiation never races in-flight frames.
        // Note: VA-API hardware encoders (`va*enc`) cannot shrink their surface pool in-place
        // without hitting an upstream `gst_va_buffer_importer_import` assertion, so VA-API
        // adapts bitrate/QP dynamically while software encoders adapt both resolution and bitrate.
        let enc_ctrl_res = built_enc.downgrade();
        if enc_ctrl_res.supports_in_place_resolution_scaling()
            && let Some(scale_sink) = scale.static_pad("sink")
        {
            let q_res = Arc::clone(&quality);
            let applied_h_res = Arc::clone(&applied_height);
            let raw_cf_weak = raw_capsfilter.downgrade();
            let eff_cf_weak = effect_stage.as_ref().map(|(f, _)| f.downgrade());
            let input_fmt = built_enc.input_format;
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
        if let Some(enc_src) = enc.static_pad("src") {
            let quality_cb = Arc::clone(&quality);
            let applied_cb = Arc::clone(&applied_bitrate_bps);
            // Store a weak reference so the pad probe never forms an `enc -> pad -> probe -> enc`
            // strong GObject reference cycle that permanently leaks the H.264 encoder.
            let enc_ctrl = built_enc.downgrade();
            enc_src.add_probe(gst::PadProbeType::BUFFER, move |_, _| {
                if let Ok(guard) = quality_cb.try_lock()
                    && let Some(ref q) = *guard
                {
                    if q.take_keyframe_request() {
                        let _ = enc_ctrl.force_keyframe();
                    }
                    let desired = q.target_bps().clamp(50_000, 4_000_000);
                    let cur = applied_cb.load(Ordering::Relaxed);
                    if desired.abs_diff(cur) >= (cur / 20).max(15_000) {
                        enc_ctrl.set_bitrate_bps(desired);
                        applied_cb.store(desired, Ordering::Relaxed);
                        info!(
                            encoder = %enc_ctrl.element_name,
                            hw = enc_ctrl.is_hardware,
                            prev_kbps = cur / 1000,
                            new_kbps = desired / 1000,
                            tier = q.tier().label(),
                            "SrtpVideoSender adapted live H.264 encoder bitrate from RTCP feedback"
                        );
                    }
                }
                gst::PadProbeReturn::Ok
            });
        }

        let h264_caps = gst::Caps::builder("video/x-h264")
            .field("profile", "constrained-baseline")
            .field("stream-format", "byte-stream")
            .build();
        let capsfilter = gst::ElementFactory::make("capsfilter")
            .property("caps", &h264_caps)
            .build()
            .map_err(|_| MediaError::MissingElement("capsfilter".into()))?;
        let h264_parse = gst::ElementFactory::make("h264parse")
            .property("config-interval", -1i32)
            .build()
            .ok();

        // Allocate a fresh SSRC within our SDP `a=x-ssrc-range:1001-1100` on every sender start
        // so toggling Camera/ScreenShare off and back on never collides with RFC 3711 SRTP replay
        // protection or stale DONC/ref_frm_cnt state on the A/V MCU.
        static NEXT_VIDEO_SSRC_OFFSET: AtomicU64 = AtomicU64::new(0);
        let video_ssrc = ssrc_override.unwrap_or_else(|| {
            1001u32 + (NEXT_VIDEO_SSRC_OFFSET.fetch_add(1, Ordering::Relaxed) % 99) as u32
        });

        let pay = gst::ElementFactory::make("rtph264pay")
            .property("pt", payload_type)
            .property("ssrc", video_ssrc)
            .property("config-interval", 1i32)
            .build()
            .map_err(|_| MediaError::MissingElement("rtph264pay".into()))?;

        let srtpenc = gst::ElementFactory::make("srtpenc")
            .property("key", gst::Buffer::from_slice(cfg.local_key))
            .property("mki", gst::Buffer::from_slice([1u8]))
            .property_from_str("rtp-cipher", "aes-128-icm")
            .property_from_str("rtp-auth", "hmac-sha1-80")
            .property_from_str("rtcp-cipher", "aes-128-icm")
            .property_from_str("rtcp-auth", "hmac-sha1-80")
            .build()
            .map_err(|_| MediaError::MissingElement("srtpenc".into()))?;

        let udpsink = gst::ElementFactory::make("udpsink")
            .property("host", &cfg.remote_host)
            .property("port", i32::from(cfg.remote_port))
            .property("sync", false)
            .property("async", false)
            .build()
            .map_err(|_| MediaError::MissingElement("udpsink".into()))?;

        let mut preview_sink: Option<gst::Element> = None;

        if payload_type == 122 {
            // Native Skype for Business X-H264UC (PT 122) sends PACSI (NAL type 30, 0x7e)
            // as its own standalone RTP packet immediately before SPS/PPS/IDR with the same
            // RTP timestamp and monotonic sequence numbers.
            let handoff_sink = gst::ElementFactory::make("fakesink")
                .property("sync", false)
                .property("signal-handoffs", true)
                .build()
                .map_err(|_| MediaError::MissingElement("fakesink".into()))?;

            let rtp_caps = gst::Caps::builder("application/x-rtp")
                .field("media", "video")
                .field("clock-rate", 90000i32)
                .field("encoding-name", "H264")
                .field("payload", payload_type as i32)
                .build();
            let rtp_appsrc = gst::ElementFactory::make("appsrc")
                .property("is-live", true)
                .property("caps", &rtp_caps)
                .build()
                .map_err(|_| MediaError::MissingElement("appsrc".into()))?
                .downcast::<gst_app::AppSrc>()
                .map_err(|_| MediaError::Pipeline("rtp_appsrc is not AppSrc".into()))?;
            crate::pipeline::configure_live_appsrc(&rtp_appsrc, 64, 512 * 1024);

            pipeline
                .add_many([
                    &src,
                    &conv,
                    &scale,
                    &rate,
                    &raw_capsfilter,
                    &tee,
                    &enc_queue,
                    &enc,
                    &capsfilter,
                    &pay,
                    &handoff_sink,
                    rtp_appsrc.upcast_ref(),
                    &srtpenc,
                    &udpsink,
                ])
                .map_err(|e| MediaError::Pipeline(e.to_string()))?;

            if let Some((ref rgba_filter, ref post_conv)) = effect_stage {
                pipeline
                    .add_many([rgba_filter, post_conv])
                    .map_err(|e| MediaError::Pipeline(e.to_string()))?;
                gst::Element::link_many([
                    &src,
                    &rate,
                    &scale,
                    &conv,
                    rgba_filter,
                    post_conv,
                    &raw_capsfilter,
                    &tee,
                ])
                .map_err(|e| MediaError::Pipeline(e.to_string()))?;
            } else {
                gst::Element::link_many([&src, &rate, &scale, &conv, &raw_capsfilter, &tee])
                    .map_err(|e| MediaError::Pipeline(e.to_string()))?;
            }
            if let Some(ref parse) = h264_parse {
                pipeline
                    .add(parse)
                    .map_err(|e| MediaError::Pipeline(e.to_string()))?;
                gst::Element::link_many([
                    &tee,
                    &enc_queue,
                    &enc,
                    &capsfilter,
                    parse,
                    &pay,
                    &handoff_sink,
                ])
                .map_err(|e| MediaError::Pipeline(e.to_string()))?;
            } else {
                gst::Element::link_many([&tee, &enc_queue, &enc, &capsfilter, &pay, &handoff_sink])
                    .map_err(|e| MediaError::Pipeline(e.to_string()))?;
            }
            rtp_appsrc
                .link_pads(Some("src"), &srtpenc, Some("rtp_sink_0"))
                .map_err(|e| MediaError::Pipeline(format!("appsrc->srtpenc failed: {e}")))?;
            srtpenc
                .link_pads(Some("rtp_src_0"), &udpsink, Some("sink"))
                .map_err(|e| MediaError::Pipeline(format!("srtpenc->udpsink failed: {e}")))?;

            let seq_counter = Arc::new(AtomicU64::new(1000));
            let donc_counter = Arc::new(AtomicU64::new(0));
            let ref_frm_counter = Arc::new(AtomicU64::new(1));
            let pacsi_logged = Arc::new(AtomicU64::new(0));
            let idr_logged = Arc::new(AtomicU64::new(0));
            let applied_bps_pacsi = Arc::clone(&applied_bitrate_bps);
            let pacsi_w = width.clamp(160, 1920) as u16;
            let pacsi_h = height.clamp(90, 1080) as u16;
            let au_buf: Arc<std::sync::Mutex<Vec<Vec<u8>>>> =
                Arc::new(std::sync::Mutex::new(Vec::new()));
            let appsrc_weak = rtp_appsrc.downgrade();
            handoff_sink.connect("handoff", false, move |args| {
                let appsrc = appsrc_weak.upgrade()?;
                let Ok(buf) = args[1].get::<gst::Buffer>() else {
                    return None;
                };
                let Ok(map) = buf.map_readable() else {
                    return None;
                };
                let raw = map.as_slice();
                if raw.len() < 13 {
                    return None;
                }
                let marker = (raw[1] & 0x80) != 0;
                let rtp_ts = u32::from_be_bytes([raw[4], raw[5], raw[6], raw[7]]);
                let mut flush_batches: Vec<Vec<Vec<u8>>> = Vec::new();
                if let Ok(mut pending) = au_buf.lock() {
                    // If RTP timestamp changed unexpectedly without a marker bit, flush previous AU first
                    if let Some(first) = pending.first() {
                        let prev_ts = u32::from_be_bytes([first[4], first[5], first[6], first[7]]);
                        if prev_ts != rtp_ts {
                            flush_batches.push(std::mem::take(&mut *pending));
                        }
                    }
                    pending.push(raw.to_vec());
                    // Always flush immediately when marker == true (even if an un-markered previous AU
                    // was just flushed above!) so we never latch into a permanent 1-frame lag.
                    if marker {
                        flush_batches.push(std::mem::take(&mut *pending));
                    }
                }

                let rtp_payload_offset = |p: &[u8]| -> Option<usize> {
                    if p.len() < 12 {
                        return None;
                    }
                    let cc = (p[0] & 0x0F) as usize;
                    let has_ext = (p[0] & 0x10) != 0;
                    let mut off = 12 + cc * 4;
                    if has_ext {
                        if p.len() < off + 4 {
                            return None;
                        }
                        let ext_words = u16::from_be_bytes([p[off + 2], p[off + 3]]) as usize;
                        off += 4 + ext_words * 4;
                    }
                    (off < p.len()).then_some(off)
                };

                for mut au_pkts in flush_batches {
                    // Strip standalone SEI NAL units (type 6, e.g. x264 version string) so IDR AUs
                    // contain strictly [SPS, PPS, IDR] matching native Windows & Android SfB.
                    au_pkts
                        .retain(|p| rtp_payload_offset(p).is_some_and(|off| (p[off] & 0x1F) != 6));
                    if let Some(first) = au_pkts.first() {
                        // Count exact H.264 NAL units in this Access Unit (single NALs + FU-A start fragments)
                        let mut actual_nalus: u16 = 0;
                        let mut is_idr_au = false;
                        for p in &au_pkts {
                            let Some(off) = rtp_payload_offset(p) else {
                                continue;
                            };
                            let nt = p[off] & 0x1F;
                            if nt == 7
                                || nt == 5
                                || (nt == 28 && p.len() > off + 1 && (p[off + 1] & 0x1F) == 5)
                            {
                                is_idr_au = true;
                            }
                            if nt == 28 {
                                // FU-A: count only the start fragment (S bit = 0x80)
                                if p.len() > off + 1 && (p[off + 1] & 0x80) != 0 {
                                    actual_nalus += 1;
                                }
                            } else {
                                actual_nalus += 1;
                            }
                        }
                        if actual_nalus == 0 {
                            actual_nalus = 1;
                        }
                        let donc = (donc_counter.fetch_add(actual_nalus as u64, Ordering::Relaxed)
                            & 0xFFFF) as u16;
                        let ref_cnt =
                            (ref_frm_counter.fetch_add(1, Ordering::Relaxed) & 0xFF) as u8;
                        let num_nalus = actual_nalus.min(255) as u8;
                        let layout_bps = applied_bps_pacsi.load(Ordering::Relaxed).min(50_000);
                        let pacsi_nal = build_ms_h264pf_pacsi_nal_with_layout(
                            is_idr_au, is_idr_au, donc, ref_cnt, num_nalus, pacsi_w, pacsi_h,
                            layout_bps,
                        );
                        let pacsi_seq =
                            (seq_counter.fetch_add(1, Ordering::Relaxed) & 0xFFFF) as u16;
                        let mut pacsi_rtp = Vec::with_capacity(12 + pacsi_nal.len());
                        pacsi_rtp.push(0x80); // V=2, P=0, X=0, CC=0
                        pacsi_rtp.push((payload_type & 0x7F) as u8); // M=0, PT=122
                        pacsi_rtp.extend_from_slice(&pacsi_seq.to_be_bytes());
                        pacsi_rtp.extend_from_slice(&first[4..12]); // exact same timestamp + SSRC
                        pacsi_rtp.extend_from_slice(&pacsi_nal);
                        let n = pacsi_logged.fetch_add(1, Ordering::Relaxed);
                        if n < 5 || (is_idr_au && idr_logged.fetch_add(1, Ordering::Relaxed) < 8) {
                            info!(
                                idx = n,
                                is_idr_au,
                                pkts = au_pkts.len(),
                                num_nalus,
                                donc,
                                ref_cnt,
                                layout_bps,
                                len = pacsi_rtp.len(),
                                "Emitted exact per-AU MS-H264PF PACSI RTP packet"
                            );
                        }
                        let pbuf = gst::Buffer::from_slice(pacsi_rtp);
                        let _ = appsrc.push_buffer(pbuf);

                        // Forward all buffered H.264 RTP packets of this AU with monotonic sequence numbers
                        let last_idx = au_pkts.len().saturating_sub(1);
                        for (i, mut pkt) in au_pkts.into_iter().enumerate() {
                            let seq = (seq_counter.fetch_add(1, Ordering::Relaxed) & 0xFFFF) as u16;
                            pkt[2..4].copy_from_slice(&seq.to_be_bytes());
                            if i == last_idx {
                                pkt[1] |= 0x80; // Ensure RTP marker bit is set on final packet of AU
                            } else {
                                pkt[1] &= 0x7F;
                            }
                            let out_buf = gst::Buffer::from_slice(pkt);
                            let _ = appsrc.push_buffer(out_buf);
                        }
                    }
                }
                None
            });
        } else {
            pipeline
                .add_many([
                    &src,
                    &conv,
                    &scale,
                    &rate,
                    &raw_capsfilter,
                    &tee,
                    &enc_queue,
                    &enc,
                    &capsfilter,
                    &pay,
                    &srtpenc,
                    &udpsink,
                ])
                .map_err(|e| MediaError::Pipeline(e.to_string()))?;

            if let Some((ref rgba_filter, ref post_conv)) = effect_stage {
                pipeline
                    .add_many([rgba_filter, post_conv])
                    .map_err(|e| MediaError::Pipeline(e.to_string()))?;
                gst::Element::link_many([
                    &src,
                    &rate,
                    &scale,
                    &conv,
                    rgba_filter,
                    post_conv,
                    &raw_capsfilter,
                    &tee,
                ])
                .map_err(|e| MediaError::Pipeline(e.to_string()))?;
            } else {
                gst::Element::link_many([&src, &rate, &scale, &conv, &raw_capsfilter, &tee])
                    .map_err(|e| MediaError::Pipeline(e.to_string()))?;
            }
            if let Some(ref parse) = h264_parse {
                pipeline
                    .add(parse)
                    .map_err(|e| MediaError::Pipeline(e.to_string()))?;
                gst::Element::link_many([&tee, &enc_queue, &enc, &capsfilter, parse, &pay])
                    .map_err(|e| MediaError::Pipeline(e.to_string()))?;
            } else {
                gst::Element::link_many([&tee, &enc_queue, &enc, &capsfilter, &pay])
                    .map_err(|e| MediaError::Pipeline(e.to_string()))?;
            }
            pay.link_pads(Some("src"), &srtpenc, Some("rtp_sink_0"))
                .map_err(|e| MediaError::Pipeline(format!("h264pay->srtpenc failed: {e}")))?;
            srtpenc
                .link_pads(Some("rtp_src_0"), &udpsink, Some("sink"))
                .map_err(|e| MediaError::Pipeline(format!("srtpenc->udpsink failed: {e}")))?;
        }

        if with_preview
            && let Ok(gtk_sink) = gst::ElementFactory::make("gtk4paintablesink")
                .name("srtp-local-preview-sink")
                .property("sync", false)
                .property("enable-last-sample", false)
                .build()
        {
            let prev_queue = gst::ElementFactory::make("queue")
                .property_from_str("leaky", "downstream")
                .property("max-size-buffers", 2u32)
                .build()
                .map_err(|_| MediaError::MissingElement("queue".into()))?;
            let prev_conv = make("videoconvert")?;
            // Mirror only webcam self-view previews horizontally (never desktop screen shares)
            // while keeping the outbound H.264 stream un-mirrored for remote participants.
            if mirror_preview
                && let Ok(flip) = gst::ElementFactory::make("videoflip")
                    .property_from_str("video-direction", "horiz")
                    .build()
            {
                pipeline
                    .add_many([&prev_queue, &prev_conv, &flip, &gtk_sink])
                    .map_err(|e| MediaError::Pipeline(e.to_string()))?;
                gst::Element::link_many([&tee, &prev_queue, &prev_conv, &flip, &gtk_sink])
                    .map_err(|e| MediaError::Pipeline(e.to_string()))?;
            } else {
                pipeline
                    .add_many([&prev_queue, &prev_conv, &gtk_sink])
                    .map_err(|e| MediaError::Pipeline(e.to_string()))?;
                gst::Element::link_many([&tee, &prev_queue, &prev_conv, &gtk_sink])
                    .map_err(|e| MediaError::Pipeline(e.to_string()))?;
            }
            preview_sink = Some(gtk_sink);
        }

        info!(encoder = %enc_label, "Configured SDES-SRTP H.264 video sender");

        Ok(Self {
            pipeline,
            encoder_weak,
            preview_sink,
            quality,
            applied_bitrate_bps,
            applied_height,
            encoder_name,
            is_hardware_encoder,
            #[cfg(target_os = "linux")]
            portal_fd_owner: std::sync::Mutex::new(None),
        })
    }

    /// Retains ownership of the portal PipeWire FD until after `SrtpVideoSender` stops and drops.
    #[cfg(target_os = "linux")]
    pub fn set_portal_fd_owner(&self, fd: Arc<std::os::fd::OwnedFd>) {
        if let Ok(mut guard) = self.portal_fd_owner.lock() {
            *guard = Some(fd);
        }
    }

    pub fn current_encoded_height(&self) -> u32 {
        self.applied_height.load(Ordering::Relaxed)
    }

    #[cfg(test)]
    pub(crate) fn weak_refs(
        &self,
    ) -> (
        gst::glib::WeakRef<gst::Pipeline>,
        gst::glib::WeakRef<gst::Element>,
    ) {
        (self.pipeline.downgrade(), self.encoder_weak.clone())
    }

    pub fn encoder_name(&self) -> &str {
        &self.encoder_name
    }

    pub fn is_hardware_encoder(&self) -> bool {
        self.is_hardware_encoder
    }

    pub fn set_quality_controller(&self, q: Arc<AdaptiveVideoQuality>) {
        if let Ok(mut guard) = self.quality.lock() {
            *guard = Some(q);
        }
    }

    pub fn current_bitrate_bps(&self) -> u32 {
        self.applied_bitrate_bps.load(Ordering::Relaxed)
    }

    /// Returns the optional local preview `gtk4paintablesink` element for Picture-in-Picture display.
    pub fn preview_sink_element(&self) -> Option<&gst::Element> {
        self.preview_sink.as_ref()
    }

    pub fn start(&self) -> Result<()> {
        self.pipeline
            .set_state(gst::State::Playing)
            .map_err(|e| MediaError::StateChange(e.to_string()))?;
        info!("SDES-SRTP H.264 video/VbSS sender started");
        Ok(())
    }

    pub fn stop(&self) {
        let _ = self.pipeline.set_state(gst::State::Null);
    }
}

impl Drop for SrtpVideoSender {
    fn drop(&mut self) {
        self.stop();
    }
}
