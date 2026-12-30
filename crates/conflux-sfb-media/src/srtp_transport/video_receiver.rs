use super::*;

/// Returns true if an RTP packet carries a Microsoft `[MS-H264PF]` PACSI metadata payload
/// (NALU type 30), which `rtph264depay` does not understand and warns on.
fn is_ms_h264pf_pacsi_rtp(bytes: &[u8]) -> bool {
    if bytes.len() < 13 {
        return false;
    }
    let csrc_len = usize::from(bytes[0] & 0x0F) * 4;
    let has_ext = (bytes[0] & 0x10) != 0;
    let mut hdr_len = 12 + csrc_len;
    if has_ext && bytes.len() >= hdr_len + 4 {
        let ext_words = usize::from(u16::from_be_bytes([bytes[hdr_len + 2], bytes[hdr_len + 3]]));
        hdr_len += 4 + ext_words * 4;
    }
    bytes.len() > hdr_len && (bytes[hdr_len] & 0x1F) == 30
}

/// Inbound SDES-SRTP H.264 Video / VbSS Screen Share receiver rendered directly into `gtk4paintablesink` (or `fakesink` in tests).
pub struct SrtpVideoReceiver {
    pipeline: gst::Pipeline,
    sink: gst::Element,
    rx_decoded_frames: Arc<AtomicU64>,
    decoder_name: String,
    is_hardware_decoder: bool,
}

impl SrtpVideoReceiver {
    pub fn new(cfg: &SrtpEndpointConfig, payload_type: i32, headless_test: bool) -> Result<Self> {
        Self::new_with_frame_dump(cfg, payload_type, headless_test, None)
    }

    pub fn new_with_frame_dump(
        cfg: &SrtpEndpointConfig,
        payload_type: i32,
        headless_test: bool,
        dump_ppm_path: Option<String>,
    ) -> Result<Self> {
        let hw_enabled = conflux_media::hwaccel::is_hw_accel_enabled();
        match Self::new_with_frame_dump_hw(
            cfg,
            payload_type,
            headless_test,
            dump_ppm_path.clone(),
            hw_enabled,
        ) {
            Ok(rx) => Ok(rx),
            Err(hw_err) if hw_enabled => {
                tracing::warn!(
                    error = %hw_err,
                    "SrtpVideoReceiver HW pipeline build/link failed; retrying with CPU software decoder"
                );
                Self::new_with_frame_dump_hw(cfg, payload_type, headless_test, dump_ppm_path, false)
            }
            Err(e) => Err(e),
        }
    }

    fn new_with_frame_dump_hw(
        cfg: &SrtpEndpointConfig,
        payload_type: i32,
        headless_test: bool,
        dump_ppm_path: Option<String>,
        allow_hw: bool,
    ) -> Result<Self> {
        let pipeline = gst::Pipeline::with_name("sfb-srtp-video-rx");
        conflux_media::pipeline::install_bus_drain_handler(&pipeline, "sfb-srtp-video-rx");

        let srtp_caps = gst::Caps::builder("application/x-srtp")
            .field("media", "video")
            .field("clock-rate", 90000i32)
            .field("encoding-name", "H264")
            .field("payload", payload_type)
            .field("srtp-key", gst::Buffer::from_slice(cfg.remote_key))
            .field("mki", gst::Buffer::from_slice([1u8]))
            .field("srtp-cipher", "aes-128-icm")
            .field("srtp-auth", "hmac-sha1-80")
            .field("srtcp-cipher", "aes-128-icm")
            .field("srtcp-auth", "hmac-sha1-80")
            .field("roc", 0u32)
            .build();

        let udpsrc = gst::ElementFactory::make("udpsrc")
            .property("address", "127.0.0.1")
            .property("port", i32::from(cfg.local_bind_port))
            .property("caps", &srtp_caps)
            .build()
            .map_err(|_| MediaError::MissingElement("udpsrc".into()))?;

        let srtpdec = make("srtpdec")?;
        let caps_for_key = srtp_caps.clone();
        srtpdec.connect("request-key", false, move |_args| {
            Some(caps_for_key.to_value())
        });
        let depay = make("rtph264depay")?;
        let built_dec = conflux_media::hwaccel::build_video_decoder(
            conflux_media::hwaccel::VideoCodec::H264,
            allow_hw,
        )?;
        conflux_media::hwaccel::tune_software_video_decoder(&built_dec, false);
        let decoder_name = built_dec.element_name.clone();
        let is_hardware_decoder = built_dec.is_hardware;
        let dec_label = built_dec.display_label();
        let parse = gst::ElementFactory::make("h264parse").build().ok();
        let dec = built_dec.element;
        let conv = make("videoconvert")?;

        let sink = if headless_test {
            gst::ElementFactory::make("fakesink")
                .property("sync", false)
                .build()
                .map_err(|_| MediaError::MissingElement("fakesink".into()))?
        } else {
            gst::ElementFactory::make("gtk4paintablesink")
                .name("gtk4-srtp-video-sink")
                .property("sync", false)
                .property("enable-last-sample", false)
                .build()
                .map_err(|_| MediaError::MissingElement("gtk4paintablesink".into()))?
        };

        let rgb_filter = if headless_test && dump_ppm_path.is_some() {
            let rgb_caps = gst::Caps::builder("video/x-raw")
                .field("format", "RGB")
                .build();
            Some(
                gst::ElementFactory::make("capsfilter")
                    .property("caps", &rgb_caps)
                    .build()
                    .map_err(|_| MediaError::MissingElement("capsfilter".into()))?,
            )
        } else {
            None
        };

        pipeline
            .add_many([&udpsrc, &srtpdec, &depay, &dec, &conv, &sink])
            .map_err(|e| MediaError::Pipeline(e.to_string()))?;
        if let Some(ref p) = parse {
            pipeline
                .add(p)
                .map_err(|e| MediaError::Pipeline(e.to_string()))?;
        }
        if let Some(ref rf) = rgb_filter {
            pipeline
                .add(rf)
                .map_err(|e| MediaError::Pipeline(e.to_string()))?;
        }

        udpsrc
            .link_pads(Some("src"), &srtpdec, Some("rtp_sink"))
            .map_err(|e| MediaError::Pipeline(format!("udpsrc->srtpdec failed: {e}")))?;
        srtpdec
            .link_pads(Some("rtp_src"), &depay, Some("sink"))
            .map_err(|e| MediaError::Pipeline(format!("srtpdec->h264depay failed: {e}")))?;
        if let Some(ref rf) = rgb_filter {
            if let Some(ref p) = parse {
                gst::Element::link_many([&depay, p, &dec, &conv, rf, &sink])
                    .map_err(|e| MediaError::Pipeline(e.to_string()))?;
            } else {
                gst::Element::link_many([&depay, &dec, &conv, rf, &sink])
                    .map_err(|e| MediaError::Pipeline(e.to_string()))?;
            }
            if let Some(path) = dump_ppm_path {
                let dump_count = Arc::new(AtomicU64::new(0));
                if let Some(pad) = rf.static_pad("src") {
                    pad.add_probe(gst::PadProbeType::BUFFER, move |pad, info| {
                        let n = dump_count.fetch_add(1, Ordering::Relaxed);
                        if n == 5
                            && let (Some(caps), Some(gst::PadProbeData::Buffer(buf))) =
                                (pad.current_caps(), &info.data)
                            && let Some(s) = caps.structure(0)
                        {
                            let w = s.get::<i32>("width").unwrap_or(0) as usize;
                            let h = s.get::<i32>("height").unwrap_or(0) as usize;
                            if w > 0
                                && h > 0
                                && let Ok(map) = buf.map_readable()
                            {
                                let data = map.as_slice();
                                let expected = w * h * 3;
                                if data.len() >= expected {
                                    let mut header = format!("P6\n{w} {h}\n255\n").into_bytes();
                                    header.extend_from_slice(&data[..expected]);
                                    let _ = std::fs::write(&path, &header);
                                    let pixels = w * h;
                                    let (mut sr, mut sg, mut sb) = (0u64, 0u64, 0u64);
                                    for chunk in data[..expected].as_chunks::<3>().0 {
                                        sr += u64::from(chunk[0]);
                                        sg += u64::from(chunk[1]);
                                        sb += u64::from(chunk[2]);
                                    }
                                    info!(
                                        %path,
                                        width = w,
                                        height = h,
                                        avg_r = sr / pixels as u64,
                                        avg_g = sg / pixels as u64,
                                        avg_b = sb / pixels as u64,
                                        "Saved decoded RX video frame (PPM) with RGB stats!"
                                    );
                                }
                            }
                        }
                        gst::PadProbeReturn::Ok
                    });
                }
            }
        } else if let Some(ref p) = parse {
            gst::Element::link_many([&depay, p, &dec, &conv, &sink])
                .map_err(|e| MediaError::Pipeline(e.to_string()))?;
        } else {
            gst::Element::link_many([&depay, &dec, &conv, &sink])
                .map_err(|e| MediaError::Pipeline(e.to_string()))?;
        }

        let rx_decoded_frames = Arc::new(AtomicU64::new(0));
        let counter = Arc::clone(&rx_decoded_frames);
        if let Some(src_pad) = dec.static_pad("src") {
            src_pad.add_probe(gst::PadProbeType::BUFFER, move |_, _| {
                counter.fetch_add(1, Ordering::Relaxed);
                gst::PadProbeReturn::Ok
            });
        }
        let vid_dec_logged = Arc::new(AtomicU64::new(0));
        if let Some(rtp_src) = srtpdec.static_pad("rtp_src") {
            rtp_src.add_probe(gst::PadProbeType::BUFFER, move |_, info| {
                if let Some(gst::PadProbeData::Buffer(buf)) = &info.data
                    && let Ok(map) = buf.map_readable()
                {
                    let bytes = map.as_slice();
                    let c = vid_dec_logged.fetch_add(1, Ordering::Relaxed);
                    if c < 6 {
                        let preview_len = bytes.len().min(160);
                        let hex: String = bytes[..preview_len]
                            .iter()
                            .map(|b| format!("{b:02x}"))
                            .collect();
                        info!(
                            pkt_idx = c,
                            len = bytes.len(),
                            hex_prefix = %hex,
                            "srtpdec decrypted inbound VIDEO RTP packet"
                        );
                    }
                    // Drop Microsoft [MS-H264PF] PACSI metadata packets (NALU type 30) before
                    // `rtph264depay` so GStreamer never emits `Undefined packet type` warnings.
                    if is_ms_h264pf_pacsi_rtp(bytes) {
                        return gst::PadProbeReturn::Drop;
                    }
                }
                gst::PadProbeReturn::Ok
            });
        }

        if is_hardware_decoder && let Err(e) = dec.set_state(gst::State::Ready) {
            let _ = pipeline.set_state(gst::State::Null);
            return Err(MediaError::StateChange(format!(
                "HW decoder {decoder_name} Ready failed: {e}"
            )));
        }

        info!(decoder = %dec_label, "Configured SDES-SRTP H.264 video receiver");

        Ok(Self {
            pipeline,
            sink,
            rx_decoded_frames,
            decoder_name,
            is_hardware_decoder,
        })
    }

    pub fn decoder_name(&self) -> &str {
        &self.decoder_name
    }

    pub fn is_hardware_decoder(&self) -> bool {
        self.is_hardware_decoder
    }

    /// Number of decrypted & H.264-decoded video/VbSS frames received from the remote peer.
    pub fn rx_decoded_frames(&self) -> u64 {
        self.rx_decoded_frames.load(Ordering::Relaxed)
    }

    pub fn sink_element(&self) -> &gst::Element {
        &self.sink
    }

    pub fn start(&self) -> Result<()> {
        self.pipeline
            .set_state(gst::State::Playing)
            .map_err(|e| MediaError::StateChange(e.to_string()))?;
        info!("SDES-SRTP H.264 video/VbSS receiver started");
        Ok(())
    }

    pub fn stop(&self) {
        let _ = self.pipeline.set_state(gst::State::Null);
    }
}

impl Drop for SrtpVideoReceiver {
    fn drop(&mut self) {
        self.stop();
    }
}

/// A dynamically demuxed remote participant H.264 video stream (one per RTP SSRC).
#[derive(Debug, Clone)]
pub struct RemoteVideoStream {
    pub ssrc: u32,
    pub sink: gst::Element,
}

/// Maximum simultaneous decoded remote H.264 SSRC branches kept live in Gallery View.
const MAX_GALLERY_SSRC_BRANCHES: usize = 16;
/// Idle timeout after which an inactive remote SSRC decoder branch is eligible for reaping.
const IDLE_GALLERY_SSRC_SECS: u64 = 15;

struct GalleryBranchEntry {
    bin: gst::Bin,
    last_seen_ms: Arc<AtomicU64>,
}

/// Multi-stream SDES-SRTP H.264 video receiver for Gallery View.
///
/// Demuxes inbound SRTP video packets by RTP SSRC via `rtpssrcdemux` and dynamically
/// spawns an independent `queue ! rtph264depay ! avdec_h264 ! videoconvert ! gtk4paintablesink`
/// branch for each remote video stream (bounded to `MAX_GALLERY_SSRC_BRANCHES` with idle
/// branch reaping), notifying the UI via a bounded channel.
pub struct MultiStreamVideoReceiver {
    pipeline: gst::Pipeline,
    rx_decoded_frames: Arc<AtomicU64>,
    active_branches: Arc<std::sync::Mutex<std::collections::HashMap<u32, GalleryBranchEntry>>>,
}

impl MultiStreamVideoReceiver {
    pub fn new(
        cfg: &SrtpEndpointConfig,
        payload_type: i32,
        headless_test: bool,
    ) -> Result<(Self, tokio::sync::mpsc::Receiver<RemoteVideoStream>)> {
        let pipeline = gst::Pipeline::with_name("sfb-srtp-video-gallery-rx");

        let srtp_caps = gst::Caps::builder("application/x-srtp")
            .field("media", "video")
            .field("clock-rate", 90000i32)
            .field("encoding-name", "H264")
            .field("payload", payload_type)
            .field("srtp-key", gst::Buffer::from_slice(cfg.remote_key))
            .field("mki", gst::Buffer::from_slice([1u8]))
            .field("srtp-cipher", "aes-128-icm")
            .field("srtp-auth", "hmac-sha1-80")
            .field("srtcp-cipher", "aes-128-icm")
            .field("srtcp-auth", "hmac-sha1-80")
            .field("roc", 0u32)
            .build();

        let udpsrc = gst::ElementFactory::make("udpsrc")
            .property("address", "127.0.0.1")
            .property("port", i32::from(cfg.local_bind_port))
            .property("caps", &srtp_caps)
            .build()
            .map_err(|_| MediaError::MissingElement("udpsrc".into()))?;

        let srtpdec = make("srtpdec")?;
        let caps_for_key = srtp_caps.clone();
        srtpdec.connect("request-key", false, move |_args| {
            Some(caps_for_key.to_value())
        });

        let demux = make("rtpssrcdemux")?;
        if demux.has_property("max-streams", None) {
            demux.set_property("max-streams", MAX_GALLERY_SSRC_BRANCHES as u32);
        }

        pipeline
            .add_many([&udpsrc, &srtpdec, &demux])
            .map_err(|e| MediaError::Pipeline(e.to_string()))?;

        udpsrc
            .link_pads(Some("src"), &srtpdec, Some("rtp_sink"))
            .map_err(|e| MediaError::Pipeline(format!("udpsrc->srtpdec failed: {e}")))?;
        srtpdec
            .link_pads(Some("rtp_src"), &demux, Some("sink"))
            .map_err(|e| MediaError::Pipeline(format!("srtpdec->rtpssrcdemux failed: {e}")))?;

        if let Some(rtp_src) = srtpdec.static_pad("rtp_src") {
            rtp_src.add_probe(gst::PadProbeType::BUFFER, move |_, info| {
                if let Some(gst::PadProbeData::Buffer(buf)) = &info.data
                    && let Ok(map) = buf.map_readable()
                    && is_ms_h264pf_pacsi_rtp(map.as_slice())
                {
                    return gst::PadProbeReturn::Drop;
                }
                gst::PadProbeReturn::Ok
            });
        }

        conflux_media::pipeline::install_bus_drain_handler(&pipeline, "sfb-srtp-video-demux");
        let (stream_tx, stream_rx) = tokio::sync::mpsc::channel(32);
        let rx_decoded_frames = Arc::new(AtomicU64::new(0));
        let pipeline_weak = pipeline.downgrade();
        let pipeline_weak_rem = pipeline.downgrade();
        let counter = Arc::clone(&rx_decoded_frames);
        let started_at = std::time::Instant::now();
        let active_branches: Arc<
            std::sync::Mutex<std::collections::HashMap<u32, GalleryBranchEntry>>,
        > = Arc::new(std::sync::Mutex::new(std::collections::HashMap::new()));
        let active_branches_rem = Arc::clone(&active_branches);
        let active_branches_out = Arc::clone(&active_branches);

        demux.connect_pad_removed(move |_demux, old_pad| {
            let pad_name = old_pad.name();
            let Some(ssrc) = pad_name
                .strip_prefix("src_")
                .and_then(|s| s.parse::<u32>().ok())
            else {
                return;
            };
            let removed = active_branches_rem
                .lock()
                .ok()
                .and_then(|mut map| map.remove(&ssrc));
            if let Some(entry) = removed {
                // Never call set_state(Null) synchronously on rtpssrcdemux's streaming thread
                // (GStreamer stream-lock deadlock hazard). Offload teardown via call_async.
                let pipe_weak = pipeline_weak_rem.clone();
                entry.bin.call_async(move |bin| {
                    if let Some(pipe) = pipe_weak.upgrade() {
                        let _ = pipe.remove(bin);
                    }
                    let _ = bin.set_state(gst::State::Null);
                    info!(
                        ssrc,
                        "Gallery View: tore down departed remote H.264 SSRC decoder branch"
                    );
                });
            }
        });

        demux.connect_pad_added(move |demux_el, src_pad| {
            let pad_name = src_pad.name();
            let Some(ssrc_str) = pad_name.strip_prefix("src_") else {
                return;
            };
            let Ok(ssrc) = ssrc_str.parse::<u32>() else {
                return;
            };
            let Some(pipe) = pipeline_weak.upgrade() else {
                return;
            };

            // Reap idle (>15 s) or oldest SSRC decoder branches so SSRC churn / camera toggles
            // can never accumulate unbounded H.264 decoder bins in memory.
            let now_ms = started_at.elapsed().as_millis() as u64;
            let mut to_evict: Vec<(u32, gst::Bin)> = Vec::new();
            if let Ok(mut map) = active_branches.lock() {
                let stale_ssrcs: Vec<u32> = map
                    .iter()
                    .filter(|(id, entry)| {
                        **id != ssrc
                            && now_ms.saturating_sub(entry.last_seen_ms.load(Ordering::Relaxed))
                                >= IDLE_GALLERY_SSRC_SECS * 1000
                    })
                    .map(|(id, _)| *id)
                    .collect();
                for stale in stale_ssrcs {
                    if let Some(entry) = map.remove(&stale) {
                        to_evict.push((stale, entry.bin));
                    }
                }
                while map.len() >= MAX_GALLERY_SSRC_BRANCHES {
                    let oldest = map
                        .iter()
                        .filter(|&(&id, _)| id != ssrc)
                        .min_by_key(|(_, e)| e.last_seen_ms.load(Ordering::Relaxed))
                        .map(|(&id, _)| id);
                    let Some(old_ssrc) = oldest else {
                        break;
                    };
                    if let Some(entry) = map.remove(&old_ssrc) {
                        to_evict.push((old_ssrc, entry.bin));
                    }
                }
            }
            for (evict_ssrc, evict_bin) in to_evict {
                demux_el.emit_by_name::<()>("clear-ssrc", &[&evict_ssrc]);
                let pipe_weak = pipeline_weak.clone();
                evict_bin.call_async(move |bin| {
                    if let Some(pipe) = pipe_weak.upgrade() {
                        let _ = pipe.remove(bin);
                    }
                    let _ = bin.set_state(gst::State::Null);
                    info!(
                        evict_ssrc,
                        "Gallery View: reaped idle/oldest H.264 SSRC decoder branch"
                    );
                });
            }

            let try_build_branch = |allow_hw: bool| -> Option<(
                gst::Bin,
                gst::Element,
                gst::Element,
                String,
                gst::GhostPad,
            )> {
                let branch_bin = gst::Bin::with_name(&format!("gallery-ssrc-bin-{ssrc}"));
                let queue = gst::ElementFactory::make("queue")
                    .property_from_str("leaky", "downstream")
                    .property("max-size-buffers", 120u32)
                    .property("max-size-bytes", 256 * 1024u32)
                    .property("max-size-time", 0u64)
                    .build()
                    .ok()?;
                let depay = gst::ElementFactory::make("rtph264depay").build().ok()?;
                let built_dec =
                    conflux_media::hwaccel::build_video_decoder(conflux_media::hwaccel::VideoCodec::H264, allow_hw)
                        .ok()?;
                let is_hw = built_dec.is_hardware;
                let dec_label = built_dec.display_label();
                let parse = gst::ElementFactory::make("h264parse").build().ok();
                let dec = built_dec.element;
                if is_hw {
                    // Verify HW decoder can actually initialize/acquire a session (NVDEC/V4L2-M2M
                    // drivers often fail on READY once concurrent HW decode slots are exhausted).
                    if dec.set_state(gst::State::Ready).is_err() {
                        let _ = dec.set_state(gst::State::Null);
                        return None;
                    }
                    let _ = dec.set_state(gst::State::Null);
                }
                let conv = gst::ElementFactory::make("videoconvert").build().ok()?;
                let sink = if headless_test {
                    gst::ElementFactory::make("fakesink")
                        .property("sync", false)
                        .build()
                        .ok()?
                } else {
                    gst::ElementFactory::make("gtk4paintablesink")
                        .name(format!("gtk4-gallery-sink-{ssrc}"))
                        .property("sync", false)
                        .property("enable-last-sample", false)
                        .build()
                        .ok()?
                };
                branch_bin
                    .add_many([&queue, &depay, &dec, &conv, &sink])
                    .ok()?;
                let linked = if let Some(ref p) = parse {
                    branch_bin.add(p).is_ok()
                        && gst::Element::link_many([&queue, &depay, p, &dec, &conv, &sink]).is_ok()
                } else {
                    gst::Element::link_many([&queue, &depay, &dec, &conv, &sink]).is_ok()
                };
                if !linked {
                    let _ = branch_bin.set_state(gst::State::Null);
                    return None;
                }
                let q_sink = queue.static_pad("sink")?;
                let ghost = gst::GhostPad::with_target(&q_sink).ok()?;
                let _ = ghost.set_active(true);
                if branch_bin.add_pad(&ghost).is_err() {
                    let _ = branch_bin.set_state(gst::State::Null);
                    return None;
                }
                if pipe.add(&branch_bin).is_err() {
                    let _ = branch_bin.set_state(gst::State::Null);
                    return None;
                }
                if branch_bin.sync_state_with_parent().is_err() {
                    let _ = pipe.remove(&branch_bin);
                    let _ = branch_bin.set_state(gst::State::Null);
                    return None;
                }
                Some((branch_bin, dec, sink, dec_label, ghost))
            };
            let hw_enabled = conflux_media::hwaccel::is_hw_accel_enabled();
            let Some((branch_bin, dec, sink, dec_label, ghost)) = try_build_branch(hw_enabled)
                .or_else(|| {
                    if hw_enabled {
                        tracing::warn!(
                            ssrc,
                            "Gallery H.264 HW branch failed to initialize; falling back to software decoder"
                        );
                        try_build_branch(false)
                    } else {
                        None
                    }
                })
            else {
                return;
            };

            let last_seen_ms = Arc::new(AtomicU64::new(now_ms));
            let last_seen_probe = Arc::clone(&last_seen_ms);
            let c = Arc::clone(&counter);
            if let Some(dec_src) = dec.static_pad("src") {
                dec_src.add_probe(gst::PadProbeType::BUFFER, move |_, _| {
                    c.fetch_add(1, Ordering::Relaxed);
                    last_seen_probe
                        .store(started_at.elapsed().as_millis() as u64, Ordering::Relaxed);
                    gst::PadProbeReturn::Ok
                });
            }

            if src_pad.link(&ghost).is_ok() {
                if let Ok(mut map) = active_branches.lock() {
                    map.insert(
                        ssrc,
                        GalleryBranchEntry {
                            bin: branch_bin,
                            last_seen_ms,
                        },
                    );
                }
                info!(
                    ssrc,
                    decoder = %dec_label,
                    "Gallery View: linked new remote H.264 video stream"
                );
                let _ = stream_tx.try_send(RemoteVideoStream { ssrc, sink });
            } else {
                let _ = pipe.remove(&branch_bin);
                let _ = branch_bin.set_state(gst::State::Null);
            }
        });

        Ok((
            Self {
                pipeline,
                rx_decoded_frames,
                active_branches: active_branches_out,
            },
            stream_rx,
        ))
    }

    /// Number of currently active remote H.264 decoder branches (capped at `MAX_GALLERY_SSRC_BRANCHES`).
    pub fn active_branch_count(&self) -> usize {
        self.active_branches.lock().map(|m| m.len()).unwrap_or(0)
    }

    #[cfg(test)]
    pub(crate) fn branch_weaks(&self) -> Vec<(u32, gst::glib::WeakRef<gst::Bin>)> {
        self.active_branches
            .lock()
            .map(|m| m.iter().map(|(&id, e)| (id, e.bin.downgrade())).collect())
            .unwrap_or_default()
    }

    /// Total decoded H.264 frames across all demuxed remote SSRC streams.
    pub fn rx_decoded_frames(&self) -> u64 {
        self.rx_decoded_frames.load(Ordering::Relaxed)
    }

    pub fn start(&self) -> Result<()> {
        self.pipeline
            .set_state(gst::State::Playing)
            .map_err(|e| MediaError::StateChange(e.to_string()))?;
        info!("SDES-SRTP multi-stream H.264 Gallery View receiver started");
        Ok(())
    }

    pub fn stop(&self) {
        let _ = self.pipeline.set_state(gst::State::Null);
        if let Ok(mut map) = self.active_branches.lock() {
            for (_, entry) in map.drain() {
                let _ = self.pipeline.remove(&entry.bin);
                let _ = entry.bin.set_state(gst::State::Null);
            }
        }
    }
}

impl Drop for MultiStreamVideoReceiver {
    fn drop(&mut self) {
        self.stop();
    }
}
