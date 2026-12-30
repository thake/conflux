use super::*;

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

    /// Adapts a webcam simulcast ladder to host CPU count and hardware-encode availability so
    /// 2–4 core CPU-only laptops or single-session ARM64 V4L2-M2M encoders are never oversubscribed.
    pub fn adapt_for_host_hardware(mut layers: Vec<Self>, hw_multi_session: bool) -> Vec<Self> {
        if hw_multi_session || layers.len() <= 1 {
            return layers;
        }
        let cpus = std::thread::available_parallelism()
            .map(std::num::NonZeroUsize::get)
            .unwrap_or(2);
        if cpus <= 2 {
            // 1–2 core CPU-only machine: keep single top layer only (no parallel encoders)
            if let Some(top) = layers.pop() {
                return vec![top];
            }
        } else if cpus <= 4 && layers.len() >= 3 {
            // 3–4 core CPU-only machine: drop middle `h` layer -> 2 encoders (`q` + `f`)
            layers.retain(|l| l.rid != "h");
        }
        layers
    }
}

/// Returns `true` when `CONFLUX_SIMULCAST=0` explicitly disables multi-layer simulcast encoding.
pub fn is_simulcast_env_disabled() -> bool {
    matches!(
        std::env::var("CONFLUX_SIMULCAST").ok().as_deref(),
        Some("0" | "false" | "off")
    )
}

pub(super) struct SimulcastLayerState {
    pub(super) spec: SimulcastLayerSpec,
    pub(super) valve: gst::glib::WeakRef<gst::Element>,
    pub(super) encoder: hwaccel::WeakVideoEncoder,
    pub(super) active: Arc<AtomicBool>,
    pub(super) force_kf: Arc<AtomicBool>,
    pub(super) awaiting_keyframe: Arc<AtomicBool>,
    pub(super) applied_bps: Arc<AtomicU32>,
    pub(super) sent_frames: Arc<AtomicU64>,
}

#[allow(clippy::too_many_arguments)]
pub(super) fn build_simulcast_branches(
    pipeline: &gst::Pipeline,
    tee: &gst::Element,
    simulcast_specs: &[SimulcastLayerSpec],
    codec: VideoCodec,
    allow_hw: bool,
    outbound_tx: &mpsc::Sender<WebRtcOutboundSample>,
    media_kind: WebRtcMediaKind,
    sent_frames: &Arc<AtomicU64>,
    keyframe_flag: &Arc<std::sync::Mutex<Option<Arc<AtomicBool>>>>,
    quality: &Arc<std::sync::Mutex<Option<Arc<AdaptiveVideoQuality>>>>,
    sfu_subscribed_mask: &Arc<std::sync::Mutex<Option<Arc<AtomicU8>>>>,
    applied_bitrate_bps: &Arc<AtomicU32>,
    _applied_height: &Arc<AtomicU32>,
    layer_states: &mut Vec<Arc<SimulcastLayerState>>,
    active_simulcast_specs: &mut Vec<SimulcastLayerSpec>,
    appsinks: &mut Vec<gst_app::AppSink>,
) -> Result<BuiltVideoEncoder> {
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
            .clamp(85_000, spec.max_bitrate_bps as u64) as u32;
        // Hardware encoders (e.g. VA-API min 128x128, NVENC min 145x49) reject tiny
        // sub-128px dimensions; fall back to CPU for any custom sub-128px layer.
        let allow_hw_for_layer = allow_hw && spec.width >= 128 && spec.height >= 128;
        let built_enc = hwaccel::build_video_encoder(
            codec,
            init_layer_bps,
            spec.max_fps.max(10),
            allow_hw_for_layer,
        )?;
        hwaccel::tune_vpx_encoder(&built_enc, false, spec.height);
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
            let mut h264_caps_b = gst::Caps::builder("video/x-h264")
                .field("stream-format", "byte-stream")
                .field("alignment", "au");
            if !built_enc.element_name.contains("v4l2") {
                h264_caps_b = h264_caps_b.field("profile", "constrained-baseline");
            }
            let h264_caps = h264_caps_b.build();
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
                tee,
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
                tee,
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

    let primary_encoder = top_enc.expect("simulcast has >= 2 layers");
    let all_layers = Arc::new(layer_states.clone());

    // Upstream pad probe on `tee` sink (BEFORE per-layer valves) evaluates BOTH:
    //   1) Server-driven LiveKit `SubscribedQualityUpdate` layer mask (pausing unused high
    //      layers to 0% encode CPU — and safely resuming even if ALL layers were paused!), and
    //   2) Congestion-driven BWE layer suspension & active-layer budget partitioning.
    if let Some(tee_sink) = tee.static_pad("sink") {
        let all_layers_probe = Arc::clone(&all_layers);
        let quality_probe = Arc::clone(quality);
        let sfu_mask_probe = Arc::clone(sfu_subscribed_mask);
        let applied_top_probe = Arc::clone(applied_bitrate_bps);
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
                let height_ok = li == 0 || ext_max_h == 0 || (l.spec.height as u32) <= ext_max_h;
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
        let sent_base_cb = Arc::clone(sent_frames);
        let keyframe_cb = Arc::clone(keyframe_flag);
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

    Ok(primary_encoder)
}
