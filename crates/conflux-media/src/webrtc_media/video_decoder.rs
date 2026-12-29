use super::*;

/// Live hardware/software VP8/VP9/H.264/AV1 decoder -> `gtk4paintablesink` for a single
/// incoming WebRTC video track (`mid`).
pub struct WebRtcVideoDecoderTile {
    pipeline: gst::Pipeline,
    appsrc: gst_app::AppSrc,
    sink: gst::Element,
    decoder_name: String,
    is_hardware_decoder: bool,
    runtime_error: Arc<AtomicBool>,
}

impl WebRtcVideoDecoderTile {
    pub fn start(codec: &str) -> Result<Self> {
        Self::start_with_mode(codec, false)
    }

    pub fn start_with_mode(codec: &str, is_screenshare: bool) -> Result<Self> {
        let prefer_hw = hwaccel::is_hw_accel_enabled();
        match Self::start_with_hw(codec, prefer_hw, is_screenshare) {
            Ok(tile) => Ok(tile),
            Err(hw_err) if prefer_hw => {
                tracing::warn!(
                    error = %hw_err,
                    %codec,
                    "WebRtcVideoDecoderTile hardware decoder start failed; falling back to CPU software decoder"
                );
                Self::start_with_hw(codec, false, is_screenshare)
            }
            Err(e) => Err(e),
        }
    }

    /// Starts a CPU-only software decoder tile (used as a one-shot runtime fallback when a GPU
    /// hardware decoder reports an asynchronous frame-1 bus error).
    pub fn start_software_only(codec: &str, is_screenshare: bool) -> Result<Self> {
        Self::start_with_hw(codec, false, is_screenshare)
    }

    fn start_with_hw(codec: &str, allow_hw: bool, is_screenshare: bool) -> Result<Self> {
        let pipeline = gst::Pipeline::with_name("conflux-webrtc-video-rx");
        let start_guard =
            crate::pipeline::PipelineStartGuard::new(&pipeline, "conflux-webrtc-video-rx");
        let parsed_codec = VideoCodec::from_sdp_name(codec);
        let caps_str = match parsed_codec {
            VideoCodec::H264 => "video/x-h264,stream-format=byte-stream,alignment=au",
            VideoCodec::Vp9 => "video/x-vp9",
            VideoCodec::Av1 => "video/x-av1",
            VideoCodec::Vp8 => "video/x-vp8",
        };
        let caps = caps_str
            .parse::<gst::Caps>()
            .map_err(|e| MediaError::Pipeline(format!("Invalid video caps '{caps_str}': {e}")))?;
        let src = gst::ElementFactory::make("appsrc")
            .property("is-live", true)
            .property("do-timestamp", true)
            .property_from_str("format", "time")
            .property("caps", &caps)
            .build()
            .map_err(|_| MediaError::MissingElement("appsrc".into()))?
            .downcast::<gst_app::AppSrc>()
            .map_err(|_| MediaError::Pipeline("video rx src is not AppSrc".into()))?;
        crate::pipeline::configure_live_appsrc(&src, 16, 4 * 1024 * 1024);
        let built_dec = hwaccel::build_video_decoder(parsed_codec, allow_hw)?;
        hwaccel::tune_software_video_decoder(&built_dec, is_screenshare);
        let decoder_name = built_dec.element_name.clone();
        let is_hardware_decoder = built_dec.is_hardware;
        let dec_label = built_dec.display_label();
        let parser = built_dec
            .parser_name
            .and_then(|p| gst::ElementFactory::make(p).build().ok());
        let dec = built_dec.element;
        let conv = gst::ElementFactory::make("videoconvert")
            .build()
            .map_err(|_| MediaError::MissingElement("videoconvert".into()))?;
        let sink = gst::ElementFactory::make("gtk4paintablesink")
            .property("sync", false)
            .property("enable-last-sample", false)
            .build()
            .map_err(|_| MediaError::MissingElement("gtk4paintablesink".into()))?;

        if let Some(ref parse) = parser {
            pipeline
                .add_many([src.upcast_ref(), parse, &dec, &conv, &sink])
                .map_err(|e| MediaError::Pipeline(e.to_string()))?;
            gst::Element::link_many([src.upcast_ref(), parse, &dec, &conv, &sink]).map_err(
                |e| MediaError::Pipeline(format!("WebRTC {dec_label} rx link failed: {e}")),
            )?;
        } else {
            pipeline
                .add_many([src.upcast_ref(), &dec, &conv, &sink])
                .map_err(|e| MediaError::Pipeline(e.to_string()))?;
            gst::Element::link_many([src.upcast_ref(), &dec, &conv, &sink]).map_err(|e| {
                MediaError::Pipeline(format!("WebRTC {dec_label} rx link failed: {e}"))
            })?;
        }

        pipeline
            .set_state(gst::State::Playing)
            .map_err(|e| MediaError::Pipeline(format!("WebRTC video rx start failed: {e}")))?;
        let runtime_error = Arc::new(AtomicBool::new(false));
        if let Some(bus) = pipeline.bus() {
            while let Some(msg) = bus.pop_filtered(&[gst::MessageType::Error]) {
                if let gst::MessageView::Error(e) = msg.view() {
                    let _ = pipeline.set_state(gst::State::Null);
                    return Err(MediaError::Pipeline(format!(
                        "WebRTC video rx startup error: {} ({:?})",
                        e.error(),
                        e.debug()
                    )));
                }
            }
            let err_flag = Arc::clone(&runtime_error);
            bus.set_sync_handler(move |_, msg| {
                if let gst::MessageView::Error(e) = msg.view() {
                    err_flag.store(true, Ordering::Release);
                    tracing::error!(
                        pipeline = "conflux-webrtc-video-rx",
                        error = %e.error(),
                        debug = ?e.debug(),
                        "WebRtcVideoDecoderTile runtime bus error"
                    );
                }
                gst::BusSyncReply::Drop
            });
        }
        start_guard.disarm();

        tracing::info!(decoder = %dec_label, "Started WebRtcVideoDecoderTile");

        Ok(Self {
            pipeline,
            appsrc: src,
            sink,
            decoder_name,
            is_hardware_decoder,
            runtime_error,
        })
    }

    /// Returns `true` if the GStreamer pipeline reported an asynchronous bus error (e.g., VA-API
    /// hardware decoder surface/profile rejection on frame 1), allowing callers to fall back to SW.
    pub fn has_runtime_error(&self) -> bool {
        self.runtime_error.load(Ordering::Acquire)
    }

    pub fn decoder_name(&self) -> &str {
        &self.decoder_name
    }

    pub fn is_hardware_decoder(&self) -> bool {
        self.is_hardware_decoder
    }

    pub fn push_frame<T: AsRef<[u8]> + Send + 'static>(&self, frame: T) {
        // Leave PTS unset so `appsrc` (`is-live=true, do-timestamp=true`) stamps real arrival
        // running-time and `gtk4paintablesink` (`sync=false`) renders immediately (`C1`).
        let buf = gst::Buffer::from_slice(frame);
        let _ = self.appsrc.push_buffer(buf);
    }

    pub fn sink_element(&self) -> &gst::Element {
        &self.sink
    }
}

impl Drop for WebRtcVideoDecoderTile {
    fn drop(&mut self) {
        let _ = self.pipeline.set_state(gst::State::Null);
    }
}
