use super::*;

/// Shared GStreamer clock & `base_time` domain synchronizing `WebRtcMicSender` (`webrtcdsp`)
/// with `WebRtcAudioPlayer` (`webrtcechoprobe`) so Acoustic Echo Cancellation (AEC3) correlates
/// playback and capture timestamps identically across separate pipelines and mid-call device swaps.
#[derive(Clone, Debug)]
pub struct WebRtcAecClock {
    probe_name: String,
    clock: gst::Clock,
    base_time: gst::ClockTime,
}

impl WebRtcAecClock {
    pub fn new(probe_name: impl Into<String>) -> Self {
        let clock = gst::SystemClock::obtain();
        let base_time = clock.time().unwrap_or(gst::ClockTime::ZERO);
        Self {
            probe_name: probe_name.into(),
            clock,
            base_time,
        }
    }

    pub fn probe_name(&self) -> &str {
        &self.probe_name
    }

    /// Locks `pipeline` onto this shared monotonic clock and fixed `base_time`.
    pub fn apply_to_pipeline(&self, pipeline: &gst::Pipeline) {
        pipeline.use_clock(Some(&self.clock));
        pipeline.set_start_time(gst::ClockTime::NONE);
        pipeline.set_base_time(self.base_time);
    }
}

/// Live microphone capture -> unified Audio DSP (`webrtcdsp` AEC/AGC/HPF + DeepFilterNet3/RNNoise)
/// -> Opus 48 kHz encoder -> `str0m` WebRTC outbound channel.
pub struct WebRtcMicSender {
    pipeline: gst::Pipeline,
    muted: Arc<AtomicBool>,
    sent_packets: Arc<AtomicU64>,
    mic_level_milli: Arc<AtomicU32>,
    dsp_stats: Arc<AudioDspStats>,
    screen_audio_mixer: ScreenAudioMixer,
}

impl WebRtcMicSender {
    pub fn start(
        outbound_tx: mpsc::Sender<WebRtcOutboundSample>,
        mic_device: Option<&str>,
        initially_muted: bool,
    ) -> Result<Self> {
        Self::start_with_dsp(
            outbound_tx,
            mic_device,
            initially_muted,
            new_shared_audio_processing(AudioProcessingConfig::default()),
            None,
        )
    }

    pub fn start_with_dsp(
        outbound_tx: mpsc::Sender<WebRtcOutboundSample>,
        mic_device: Option<&str>,
        initially_muted: bool,
        audio_dsp: SharedAudioProcessing,
        echo_probe_name: Option<&str>,
    ) -> Result<Self> {
        let fallback_clock = echo_probe_name.map(WebRtcAecClock::new);
        Self::start_with_dsp_and_aec(
            outbound_tx,
            mic_device,
            initially_muted,
            audio_dsp,
            fallback_clock.as_ref(),
        )
    }

    pub fn start_with_dsp_and_aec(
        outbound_tx: mpsc::Sender<WebRtcOutboundSample>,
        mic_device: Option<&str>,
        initially_muted: bool,
        audio_dsp: SharedAudioProcessing,
        aec_clock: Option<&WebRtcAecClock>,
    ) -> Result<Self> {
        let echo_probe_name = aec_clock.map(WebRtcAecClock::probe_name);
        let pipeline = gst::Pipeline::with_name("conflux-webrtc-mic-tx");
        if let Some(aec) = aec_clock {
            aec.apply_to_pipeline(&pipeline);
        }
        let src = platform::make_audio_source(mic_device)?;
        // Decouple live PulseAudio/PipeWire capture from downstream AEC + DeepFilterNet3 + Opus
        // threads so transient CPU spikes never cause `pulsesrc` sample drops.
        let q_cap = gst::ElementFactory::make("queue")
            .property("max-size-buffers", 0u32)
            .property("max-size-bytes", 0u32)
            .property("max-size-time", 300_000_000u64)
            .property_from_str("leaky", "downstream")
            .build()
            .map_err(|_| MediaError::MissingElement("queue".into()))?;
        let conv = gst::ElementFactory::make("audioconvert")
            .build()
            .map_err(|_| MediaError::MissingElement("audioconvert".into()))?;
        let resample = gst::ElementFactory::make("audioresample")
            .build()
            .map_err(|_| MediaError::MissingElement("audioresample".into()))?;
        let mono_48k_caps = gst::Caps::builder("audio/x-raw")
            .field("format", "S16LE")
            .field("rate", DSP_SAMPLE_RATE)
            .field("channels", 1i32)
            .build();
        let caps_pre_dsp = gst::ElementFactory::make("capsfilter")
            .property("caps", &mono_48k_caps)
            .build()
            .map_err(|_| MediaError::MissingElement("capsfilter".into()))?;
        let caps_post_dsp = gst::ElementFactory::make("capsfilter")
            .property("caps", &mono_48k_caps)
            .build()
            .map_err(|_| MediaError::MissingElement("capsfilter".into()))?;
        let conv_enc = gst::ElementFactory::make("audioconvert")
            .build()
            .map_err(|_| MediaError::MissingElement("audioconvert".into()))?;
        let enc = gst::ElementFactory::make("opusenc")
            .property("bitrate", 64_000i32)
            .property_from_str("frame-size", "20")
            .build()
            .map_err(|_| MediaError::MissingElement("opusenc".into()))?;
        let sink = gst::ElementFactory::make("appsink")
            .property("sync", false)
            .property("max-buffers", 8u32)
            .property("drop", true)
            .build()
            .map_err(|_| MediaError::MissingElement("appsink".into()))?
            .downcast::<gst_app::AppSink>()
            .map_err(|_| MediaError::Pipeline("mic sink is not AppSink".into()))?;

        let dsp_stats = Arc::new(AudioDspStats::default());
        let skip_external = is_external_processed_audio_source(mic_device);
        let dsp_snapshot = audio_dsp.read().map(|g| g.clone()).unwrap_or_default();
        let webrtc_dsp = build_webrtc_dsp(&dsp_snapshot, echo_probe_name, skip_external);
        let dsp_el_opt = webrtc_dsp.clone();
        if webrtc_dsp.is_some() {
            dsp_stats.webrtcdsp_active.store(true, Ordering::Relaxed);
        }

        if let Some(dsp) = webrtc_dsp {
            let conv_post = gst::ElementFactory::make("audioconvert")
                .build()
                .map_err(|_| MediaError::MissingElement("audioconvert".into()))?;
            pipeline
                .add_many([
                    &src,
                    &q_cap,
                    &conv,
                    &resample,
                    &caps_pre_dsp,
                    &dsp,
                    &conv_post,
                    &caps_post_dsp,
                    &conv_enc,
                    &enc,
                    sink.upcast_ref(),
                ])
                .map_err(|e| MediaError::Pipeline(e.to_string()))?;
            gst::Element::link_many([
                &src,
                &q_cap,
                &conv,
                &resample,
                &caps_pre_dsp,
                &dsp,
                &conv_post,
                &caps_post_dsp,
                &conv_enc,
                &enc,
                sink.upcast_ref(),
            ])
            .map_err(|e| MediaError::Pipeline(format!("WebRTC mic DSP link failed: {e}")))?;
        } else {
            pipeline
                .add_many([
                    &src,
                    &q_cap,
                    &conv,
                    &resample,
                    &caps_pre_dsp,
                    &caps_post_dsp,
                    &conv_enc,
                    &enc,
                    sink.upcast_ref(),
                ])
                .map_err(|e| MediaError::Pipeline(e.to_string()))?;
            gst::Element::link_many([
                &src,
                &q_cap,
                &conv,
                &resample,
                &caps_pre_dsp,
                &caps_post_dsp,
                &conv_enc,
                &enc,
                sink.upcast_ref(),
            ])
            .map_err(|e| MediaError::Pipeline(format!("WebRTC mic link failed: {e}")))?;
        }

        let muted = Arc::new(AtomicBool::new(initially_muted));
        let muted_cb = Arc::clone(&muted);
        let muted_probe = Arc::clone(&muted);
        let sent_packets = Arc::new(AtomicU64::new(0));
        let sent_cb = Arc::clone(&sent_packets);
        let mic_level_milli = Arc::new(AtomicU32::new(0));
        let level_probe = Arc::clone(&mic_level_milli);
        let screen_audio_mixer = ScreenAudioMixer::new();
        let mixer_probe = screen_audio_mixer.clone();
        let mixer_cb = screen_audio_mixer.clone();

        // Attach protocol-independent AI speech denoiser (DeepFilterNet3 / RNNoise) on 48 kHz mono PCM
        // + live dynamic synchronization of upstream `webrtcdsp` properties (`M2`).
        crate::audio_dsp::attach_s16le_mono_48k_denoiser_probe_with_dsp(
            &caps_post_dsp,
            audio_dsp,
            Arc::clone(&dsp_stats),
            Some(Arc::clone(&muted)),
            skip_external,
            dsp_el_opt.as_ref(),
            echo_probe_name.is_some(),
        );

        // Measure microphone level right before opusenc (on the cleaned, post-DSP speech stream),
        // then inject optional post-DSP / post-mic-mute screen-share desktop audio (used by protocols
        // with a single bidirectional main audio track, such as CMS Web Bridge 3).
        if let Some(pad) = conv_enc.static_pad("src") {
            pad.add_probe(gst::PadProbeType::BUFFER, move |_, info| {
                let mic_muted = muted_probe.load(Ordering::Relaxed);
                let screen_audio_on = mixer_probe.is_active();
                if mic_muted {
                    level_probe.store(0, Ordering::Relaxed);
                    // Zero raw speech PCM & stamp GAP before `opusenc` whenever muted without
                    // active screen-audio mixing so muted voice never enters `opusenc` (`M3`).
                    if !screen_audio_on && let Some(gst::PadProbeData::Buffer(buf)) = &mut info.data
                    {
                        let writable = buf.make_mut();
                        if let Ok(mut map) = writable.map_writable() {
                            map.as_mut_slice().fill(0);
                        }
                        writable.set_flags(gst::BufferFlags::GAP);
                    }
                } else if let Some(gst::PadProbeData::Buffer(ref buf)) = info.data
                    && let Ok(map) = buf.map_readable()
                {
                    let (chunks, _) = map.as_slice().as_chunks::<2>();
                    if !chunks.is_empty() {
                        let sum_sq: f64 = chunks
                            .iter()
                            .map(|c| {
                                let s = f64::from(i16::from_le_bytes(*c)) / 32768.0;
                                s * s
                            })
                            .sum();
                        let rms = (sum_sq / chunks.len() as f64).sqrt();
                        // Scale slightly so normal speech lands clearly on 0.0..=1.0 meter
                        let norm = (rms * 3.5).clamp(0.0, 1.0);
                        level_probe.store((norm * 1000.0) as u32, Ordering::Relaxed);
                    }
                }
                if screen_audio_on && let Some(gst::PadProbeData::Buffer(buf)) = &mut info.data {
                    let writable = buf.make_mut();
                    writable.unset_flags(gst::BufferFlags::GAP);
                    if let Ok(mut map) = writable.map_writable() {
                        mixer_probe.mix_into_s16le_48k(map.as_mut_slice(), mic_muted);
                    }
                }
                gst::PadProbeReturn::Ok
            });
        }

        sink.set_callbacks(
            gst_app::AppSinkCallbacks::builder()
                .new_sample(move |appsink| {
                    let sample = appsink.pull_sample().map_err(|_| gst::FlowError::Eos)?;
                    if muted_cb.load(Ordering::Relaxed) && !mixer_cb.is_active() {
                        return Ok(gst::FlowSuccess::Ok);
                    }
                    let buf = sample.buffer().ok_or(gst::FlowError::Error)?;
                    let map = buf.map_readable().map_err(|_| gst::FlowError::Error)?;
                    sent_cb.fetch_add(1, Ordering::Relaxed);
                    let _ = outbound_tx
                        .try_send(WebRtcOutboundSample::audio(map.as_slice().to_vec(), 20));
                    Ok(gst::FlowSuccess::Ok)
                })
                .build(),
        );

        let start_guard =
            crate::pipeline::PipelineStartGuard::new(&pipeline, "conflux-webrtc-mic-tx");
        pipeline
            .set_state(gst::State::Playing)
            .map_err(|e| MediaError::Pipeline(format!("WebRTC mic start failed: {e}")))?;
        start_guard.disarm();

        Ok(Self {
            pipeline,
            muted,
            sent_packets,
            mic_level_milli,
            dsp_stats,
            screen_audio_mixer,
        })
    }

    /// Returns the shared post-DSP, post-mic-mute screen-audio mixer attached before `opusenc`.
    pub fn screen_audio_mixer(&self) -> ScreenAudioMixer {
        self.screen_audio_mixer.clone()
    }

    pub fn dsp_stats(&self) -> Arc<AudioDspStats> {
        Arc::clone(&self.dsp_stats)
    }

    pub fn set_muted(&self, muted: bool) {
        self.muted.store(muted, Ordering::Relaxed);
        if muted {
            self.mic_level_milli.store(0, Ordering::Relaxed);
        }
    }

    pub fn is_muted(&self) -> bool {
        self.muted.load(Ordering::Relaxed)
    }

    pub fn sent_packet_count(&self) -> u64 {
        self.sent_packets.load(Ordering::Relaxed)
    }

    pub fn local_mic_level(&self) -> f64 {
        if self.is_muted() {
            return 0.0;
        }
        f64::from(self.mic_level_milli.load(Ordering::Relaxed)) / 1000.0
    }

    pub fn is_local_speaking(&self) -> bool {
        !self.is_muted() && self.local_mic_level() > 0.06
    }
}

impl Drop for WebRtcMicSender {
    fn drop(&mut self) {
        let _ = self.pipeline.set_state(gst::State::Null);
    }
}

/// Live desktop / system audio capture -> stereo 48 kHz Opus (96 kbps) -> `str0m` WebRTC
/// `WebRtcMediaKind::ScreenAudio` track (used by BBB 4.0 LiveKit, Standalone LiveKit, and
/// BBB 3.0 SFU `hasAudio: true`). Bypasses speech denoiser / AEC so music and video demos
/// stream with full fidelity even while the presenter's microphone is muted.
pub struct WebRtcScreenAudioSender {
    pipeline: gst::Pipeline,
    muted: Arc<AtomicBool>,
    sent_packets: Arc<AtomicU64>,
}

impl WebRtcScreenAudioSender {
    pub fn start(outbound_tx: mpsc::Sender<WebRtcOutboundSample>) -> Result<Self> {
        let pipeline = gst::Pipeline::with_name("conflux-webrtc-screen-audio-tx");
        let start_guard =
            crate::pipeline::PipelineStartGuard::new(&pipeline, "conflux-webrtc-screen-audio-tx");
        let src = platform::make_screen_audio_source()?;
        let conv = gst::ElementFactory::make("audioconvert")
            .build()
            .map_err(|_| MediaError::MissingElement("audioconvert".into()))?;
        let resample = gst::ElementFactory::make("audioresample")
            .build()
            .map_err(|_| MediaError::MissingElement("audioresample".into()))?;
        let caps = gst::Caps::builder("audio/x-raw")
            .field("format", "S16LE")
            .field("rate", DSP_SAMPLE_RATE)
            .field("channels", 2i32)
            .build();
        let capsfilter = gst::ElementFactory::make("capsfilter")
            .property("caps", &caps)
            .build()
            .map_err(|_| MediaError::MissingElement("capsfilter".into()))?;
        let enc = gst::ElementFactory::make("opusenc")
            .property("bitrate", 96_000i32)
            .property_from_str("frame-size", "20")
            .property_from_str("audio-type", "generic")
            .build()
            .map_err(|_| MediaError::MissingElement("opusenc".into()))?;
        let sink = gst::ElementFactory::make("appsink")
            .property("sync", false)
            .property("max-buffers", 8u32)
            .property("drop", true)
            .build()
            .map_err(|_| MediaError::MissingElement("appsink".into()))?
            .downcast::<gst_app::AppSink>()
            .map_err(|_| MediaError::Pipeline("screen audio sink is not AppSink".into()))?;

        pipeline
            .add_many([&src, &conv, &resample, &capsfilter, &enc, sink.upcast_ref()])
            .map_err(|e| MediaError::Pipeline(e.to_string()))?;
        gst::Element::link_many([&src, &conv, &resample, &capsfilter, &enc, sink.upcast_ref()])
            .map_err(|e| MediaError::Pipeline(format!("WebRTC screen audio link failed: {e}")))?;

        let muted = Arc::new(AtomicBool::new(false));
        let muted_cb = Arc::clone(&muted);
        let sent_packets = Arc::new(AtomicU64::new(0));
        let sent_cb = Arc::clone(&sent_packets);

        sink.set_callbacks(
            gst_app::AppSinkCallbacks::builder()
                .new_sample(move |appsink| {
                    let sample = appsink.pull_sample().map_err(|_| gst::FlowError::Eos)?;
                    if muted_cb.load(Ordering::Relaxed) {
                        return Ok(gst::FlowSuccess::Ok);
                    }
                    let buf = sample.buffer().ok_or(gst::FlowError::Error)?;
                    let map = buf.map_readable().map_err(|_| gst::FlowError::Error)?;
                    sent_cb.fetch_add(1, Ordering::Relaxed);
                    let _ = outbound_tx.try_send(WebRtcOutboundSample::screen_audio(
                        map.as_slice().to_vec(),
                        20,
                    ));
                    Ok(gst::FlowSuccess::Ok)
                })
                .build(),
        );

        pipeline
            .set_state(gst::State::Playing)
            .map_err(|e| MediaError::Pipeline(format!("WebRTC screen audio start failed: {e}")))?;
        start_guard.disarm();

        Ok(Self {
            pipeline,
            muted,
            sent_packets,
        })
    }

    pub fn set_muted(&self, muted: bool) {
        self.muted.store(muted, Ordering::SeqCst);
    }

    pub fn is_muted(&self) -> bool {
        self.muted.load(Ordering::Relaxed)
    }

    pub fn sent_packet_count(&self) -> u64 {
        self.sent_packets.load(Ordering::Relaxed)
    }
}

impl Drop for WebRtcScreenAudioSender {
    fn drop(&mut self) {
        let _ = self.pipeline.set_state(gst::State::Null);
    }
}

/// Live Opus decoder -> speaker audio playback for incoming WebRTC audio tracks.
pub struct WebRtcAudioPlayer {
    pipeline: gst::Pipeline,
    appsrc: gst_app::AppSrc,
    muted: Arc<AtomicBool>,
}

impl WebRtcAudioPlayer {
    pub fn start(speaker_device: Option<&str>) -> Result<Self> {
        Self::start_with_mute(speaker_device, Arc::new(AtomicBool::new(false)))
    }

    pub fn start_with_mute(speaker_device: Option<&str>, muted: Arc<AtomicBool>) -> Result<Self> {
        Self::start_with_mute_and_probe(speaker_device, muted, None)
    }

    pub fn start_with_mute_and_probe(
        speaker_device: Option<&str>,
        muted: Arc<AtomicBool>,
        echo_probe_name: Option<&str>,
    ) -> Result<Self> {
        let fallback_clock = echo_probe_name.map(WebRtcAecClock::new);
        Self::start_with_mute_and_aec(speaker_device, muted, fallback_clock.as_ref())
    }

    pub fn start_with_mute_and_aec(
        speaker_device: Option<&str>,
        muted: Arc<AtomicBool>,
        aec_clock: Option<&WebRtcAecClock>,
    ) -> Result<Self> {
        let echo_probe_name = aec_clock.map(WebRtcAecClock::probe_name);
        let pipeline = gst::Pipeline::with_name("conflux-webrtc-audio-rx");
        if let Some(aec) = aec_clock {
            aec.apply_to_pipeline(&pipeline);
        }
        let start_guard =
            crate::pipeline::PipelineStartGuard::new(&pipeline, "conflux-webrtc-audio-rx");
        let caps = gst::Caps::builder("audio/x-opus")
            .field("channel-mapping-family", 0i32)
            .build();
        let src = gst::ElementFactory::make("appsrc")
            .property("is-live", true)
            .property("do-timestamp", true)
            .property_from_str("format", "time")
            .property("caps", &caps)
            .build()
            .map_err(|_| MediaError::MissingElement("appsrc".into()))?
            .downcast::<gst_app::AppSrc>()
            .map_err(|_| MediaError::Pipeline("audio rx src is not AppSrc".into()))?;
        crate::pipeline::configure_live_appsrc(&src, 32, 64 * 1024);
        if aec_clock.is_some() {
            // Advertise an 80 ms default live playback latency budget (overridable via
            // `CONFLUX_AUDIO_LATENCY_MS`) so `sync=true` accommodates PipeWire, PulseAudio, ALSA,
            // VM virtual audio, and Bluetooth headsets without dropping late speech frames while
            // still giving `webrtcechoprobe` accurate clock-aligned render timestamps.
            let latency_ms = std::env::var("CONFLUX_AUDIO_LATENCY_MS")
                .ok()
                .and_then(|v| v.trim().parse::<u64>().ok())
                .map(|v| v.clamp(20, 300))
                .unwrap_or(80);
            src.set_latency(
                gst::ClockTime::from_mseconds(latency_ms),
                gst::ClockTime::NONE,
            );
        }
        let parse = gst::ElementFactory::make("opusparse")
            .build()
            .map_err(|_| MediaError::MissingElement("opusparse".into()))?;
        let dec = gst::ElementFactory::make("opusdec")
            .build()
            .map_err(|_| MediaError::MissingElement("opusdec".into()))?;
        let conv = gst::ElementFactory::make("audioconvert")
            .build()
            .map_err(|_| MediaError::MissingElement("audioconvert".into()))?;
        let resample = gst::ElementFactory::make("audioresample")
            .build()
            .map_err(|_| MediaError::MissingElement("audioresample".into()))?;
        // Use `sync=true` when AEC is active so PipeWire paces playback on the shared clock
        // and reports accurate render latency to `webrtcechoprobe` (+16 dB ERLE in GStreamer 1.28).
        let sink = platform::make_audio_sink(speaker_device, aec_clock.is_some())?;

        if let Some(probe) = echo_probe_name.and_then(build_webrtc_echo_probe) {
            let probe_caps = gst::Caps::builder("audio/x-raw")
                .field("format", "S16LE")
                .field("layout", "interleaved")
                .field("rate", DSP_SAMPLE_RATE)
                .field("channels", 1i32)
                .build();
            let caps_probe = gst::ElementFactory::make("capsfilter")
                .property("caps", &probe_caps)
                .build()
                .map_err(|_| MediaError::MissingElement("capsfilter".into()))?;
            let conv_post = gst::ElementFactory::make("audioconvert")
                .build()
                .map_err(|_| MediaError::MissingElement("audioconvert".into()))?;
            pipeline
                .add_many([
                    src.upcast_ref(),
                    &parse,
                    &dec,
                    &conv,
                    &resample,
                    &caps_probe,
                    &probe,
                    &conv_post,
                    &sink,
                ])
                .map_err(|e| MediaError::Pipeline(e.to_string()))?;
            gst::Element::link_many([
                src.upcast_ref(),
                &parse,
                &dec,
                &conv,
                &resample,
                &caps_probe,
                &probe,
                &conv_post,
                &sink,
            ])
            .map_err(|e| {
                MediaError::Pipeline(format!("WebRTC audio rx AEC probe link failed: {e}"))
            })?;
        } else {
            pipeline
                .add_many([src.upcast_ref(), &parse, &dec, &conv, &resample, &sink])
                .map_err(|e| MediaError::Pipeline(e.to_string()))?;
            gst::Element::link_many([src.upcast_ref(), &parse, &dec, &conv, &resample, &sink])
                .map_err(|e| MediaError::Pipeline(format!("WebRTC audio rx link failed: {e}")))?;
        }

        pipeline
            .set_state(gst::State::Playing)
            .map_err(|e| MediaError::Pipeline(format!("WebRTC audio rx start failed: {e}")))?;
        start_guard.disarm();

        Ok(Self {
            pipeline,
            appsrc: src,
            muted,
        })
    }

    pub fn set_muted(&self, muted: bool) {
        self.muted.store(muted, Ordering::Relaxed);
    }

    pub fn is_muted(&self) -> bool {
        self.muted.load(Ordering::Relaxed)
    }

    pub fn push_opus<T: AsRef<[u8]> + Send + 'static>(&self, packet: T) {
        if self.muted.load(Ordering::Relaxed) {
            return;
        }
        // Leave PTS unset so `appsrc` (`is-live=true, do-timestamp=true`) stamps true pipeline
        // running-time on arrival (`C1`), preserving exact AEC alignment across DTX/mute gaps.
        let mut buf = gst::Buffer::from_slice(packet);
        if let Some(b) = buf.get_mut() {
            b.set_duration(gst::ClockTime::from_mseconds(20));
        }
        let _ = self.appsrc.push_buffer(buf);
    }
}

impl Drop for WebRtcAudioPlayer {
    fn drop(&mut self) {
        let _ = self.pipeline.set_state(gst::State::Null);
    }
}

/// Bitmask flags representing LiveKit `SubscribedQualityUpdate` spatial layers requested by
/// the SFU for our outbound camera track. Used lock-free inside `WebRtcVideoSender` to pause
/// unsubscribed encoder branches (`valve drop=true`) at 0% encode CPU.
pub const SIMULCAST_MASK_Q: u8 = 0b001;
pub const SIMULCAST_MASK_H: u8 = 0b010;
pub const SIMULCAST_MASK_F: u8 = 0b100;
pub const SIMULCAST_MASK_ALL: u8 = SIMULCAST_MASK_Q | SIMULCAST_MASK_H | SIMULCAST_MASK_F;
