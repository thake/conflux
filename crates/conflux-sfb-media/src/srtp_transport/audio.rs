use super::*;

/// - Outbound: `pipewiresrc` (or `audiotestsrc` in loopback tests) -> `avenc_g722` -> `rtpg722pay` -> `srtpenc` -> `udpsink`
/// - Inbound:  `udpsrc` -> `srtpdec` -> `rtpg722depay` -> `avdec_g722` -> `pipewiresink` (or `fakesink`)
pub struct SrtpAudioTransport {
    pipeline: gst::Pipeline,
    volume: gst::Element,
    speaker_volume: gst::Element,
    muted: bool,
    muted_flag: Arc<AtomicBool>,
    speaker_muted: bool,
    rx_decoded_frames: Arc<AtomicU64>,
    rx_last_peak_abs: Arc<AtomicU32>,
    start_instant: std::time::Instant,
    last_local_speech_ms: Arc<AtomicU64>,
    local_level_bits: Arc<std::sync::atomic::AtomicU32>,
    aec_enabled: bool,
    dsp_stats: Arc<conflux_media::audio_dsp::AudioDspStats>,
    screen_audio_mixer: conflux_media::screen_audio::ScreenAudioMixer,
}

impl SrtpAudioTransport {
    pub fn new(cfg: &SrtpEndpointConfig, test_loopback: bool) -> Result<Self> {
        Self::new_with_ssrc(cfg, test_loopback, None)
    }

    pub fn new_with_ssrc(
        cfg: &SrtpEndpointConfig,
        test_loopback: bool,
        local_ssrc: Option<u32>,
    ) -> Result<Self> {
        Self::new_with_devices_dsp_and_ssrc(
            cfg,
            test_loopback,
            None,
            None,
            conflux_media::audio_dsp::new_shared_audio_processing(
                conflux_media::audio_dsp::AudioProcessingConfig::default(),
            ),
            local_ssrc,
        )
    }

    pub fn new_with_devices(
        cfg: &SrtpEndpointConfig,
        test_loopback: bool,
        mic_target: Option<&str>,
        speaker_target: Option<&str>,
    ) -> Result<Self> {
        Self::new_with_devices_dsp_and_ssrc(
            cfg,
            test_loopback,
            mic_target,
            speaker_target,
            conflux_media::audio_dsp::new_shared_audio_processing(
                conflux_media::audio_dsp::AudioProcessingConfig::default(),
            ),
            None,
        )
    }

    pub fn new_with_devices_and_dsp(
        cfg: &SrtpEndpointConfig,
        test_loopback: bool,
        mic_target: Option<&str>,
        speaker_target: Option<&str>,
        audio_dsp: conflux_media::audio_dsp::SharedAudioProcessing,
    ) -> Result<Self> {
        Self::new_with_devices_dsp_and_ssrc(
            cfg,
            test_loopback,
            mic_target,
            speaker_target,
            audio_dsp,
            None,
        )
    }

    pub fn new_with_devices_dsp_and_ssrc(
        cfg: &SrtpEndpointConfig,
        test_loopback: bool,
        mic_target: Option<&str>,
        speaker_target: Option<&str>,
        audio_dsp: conflux_media::audio_dsp::SharedAudioProcessing,
        local_ssrc: Option<u32>,
    ) -> Result<Self> {
        let pipeline = gst::Pipeline::with_name("sfb-srtp-audio");

        // --- Outbound Send Branch ---
        let src = if test_loopback {
            gst::ElementFactory::make("audiotestsrc")
                .property("is-live", true)
                .build()
                .map_err(|_| MediaError::MissingElement("audiotestsrc".into()))?
        } else {
            conflux_media::platform::make_audio_source(mic_target)?
        };
        let q_tx = gst::ElementFactory::make("queue")
            .property("max-size-buffers", 0u32)
            .property("max-size-bytes", 0u32)
            .property("max-size-time", 300_000_000u64)
            .property_from_str("leaky", "downstream")
            .build()
            .map_err(|_| MediaError::MissingElement("queue".into()))?;

        let conv_tx = make("audioconvert")?;
        let resamp_tx = make("audioresample")?;
        let volume = gst::ElementFactory::make("volume")
            .name("srtp-mic-volume")
            .property("mute", !test_loopback)
            .build()
            .map_err(|_| MediaError::MissingElement("volume".into()))?;
        let enc = make("avenc_g722")?;
        static NEXT_AUDIO_SSRC_OFFSET: AtomicU64 = AtomicU64::new(0);
        let audio_ssrc = local_ssrc.unwrap_or_else(|| {
            2000u32 + (NEXT_AUDIO_SSRC_OFFSET.fetch_add(1, Ordering::Relaxed) % 900) as u32
        });
        let pay = gst::ElementFactory::make("rtpg722pay")
            .property("pt", 9u32)
            .property("ssrc", audio_ssrc)
            .build()
            .map_err(|_| MediaError::MissingElement("rtpg722pay".into()))?;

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

        // --- Inbound Receive Branch ---
        let srtp_caps = gst::Caps::builder("application/x-srtp")
            .field("media", "audio")
            .field("clock-rate", 8000i32)
            .field("encoding-name", "G722")
            .field("payload", 9i32)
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
        let depay = make("rtpg722depay")?;
        let dec = make("avdec_g722")?;
        let conv_rx = make("audioconvert")?;
        let resamp_rx = make("audioresample")?;
        let speaker_volume = gst::ElementFactory::make("volume")
            .name("srtp-speaker-volume")
            .property("mute", false)
            .build()
            .map_err(|_| MediaError::MissingElement("volume".into()))?;
        let audiosink = if test_loopback {
            gst::ElementFactory::make("fakesink")
                .property("sync", false)
                .build()
                .map_err(|_| MediaError::MissingElement("fakesink".into()))?
        } else {
            conflux_media::platform::make_audio_sink(speaker_target, true)?
        };

        // Unified protocol-independent Audio DSP chain at 48 kHz mono S16LE before G.722 resampling:
        //  1. GStreamer webrtcdsp + webrtcechoprobe (AEC3 + AGC + HPF + optional WebRTC NS)
        //  2. Neural speech denoiser pad probe (DeepFilterNet3 AI Studio / RNNoise AI Fast)
        let dsp_stats = Arc::new(conflux_media::audio_dsp::AudioDspStats::default());
        let skip_external =
            conflux_media::audio_dsp::is_external_processed_audio_source(mic_target);
        let dsp_snapshot = audio_dsp.read().map(|g| g.clone()).unwrap_or_default();
        let aec_pair = if !test_loopback && !skip_external {
            let probe_name = format!(
                "sfb-echo-probe-{}",
                std::time::SystemTime::now()
                    .duration_since(std::time::UNIX_EPOCH)
                    .map(|d| d.subsec_nanos())
                    .unwrap_or(1)
            );
            match (
                conflux_media::audio_dsp::build_webrtc_dsp(
                    &dsp_snapshot,
                    Some(&probe_name),
                    skip_external,
                ),
                conflux_media::audio_dsp::build_webrtc_echo_probe(&probe_name),
            ) {
                (Some(dsp), Some(probe)) => {
                    dsp_stats.webrtcdsp_active.store(true, Ordering::Relaxed);
                    Some((dsp, probe))
                }
                _ => None,
            }
        } else {
            None
        };
        let aec_enabled = aec_pair.is_some();

        let mono_48k_caps = gst::Caps::builder("audio/x-raw")
            .field("format", "S16LE")
            .field("rate", conflux_media::audio_dsp::DSP_SAMPLE_RATE)
            .field("channels", 1i32)
            .build();
        let caps_48k_pre = gst::ElementFactory::make("capsfilter")
            .property("caps", &mono_48k_caps)
            .build()
            .map_err(|_| MediaError::MissingElement("capsfilter".into()))?;
        let caps_48k_post = gst::ElementFactory::make("capsfilter")
            .property("caps", &mono_48k_caps)
            .build()
            .map_err(|_| MediaError::MissingElement("capsfilter".into()))?;
        let resamp_g722 = make("audioresample")?;
        let conv_g722 = make("audioconvert")?;

        pipeline
            .add_many([
                &src,
                &q_tx,
                &conv_tx,
                &resamp_tx,
                &caps_48k_pre,
                &caps_48k_post,
                &resamp_g722,
                &conv_g722,
                &volume,
                &enc,
                &pay,
                &srtpenc,
                &udpsink,
                &udpsrc,
                &srtpdec,
                &depay,
                &dec,
                &conv_rx,
                &resamp_rx,
                &speaker_volume,
                &audiosink,
            ])
            .map_err(|e| MediaError::Pipeline(e.to_string()))?;

        let dsp_el_opt = aec_pair.as_ref().map(|(dsp, _)| dsp.clone());
        if let Some((dsp, probe)) = aec_pair {
            let conv_post_aec = make("audioconvert")?;
            let caps_rx_48k = gst::ElementFactory::make("capsfilter")
                .property("caps", &mono_48k_caps)
                .build()
                .map_err(|_| MediaError::MissingElement("capsfilter".into()))?;
            let conv_post_probe = make("audioconvert")?;
            pipeline
                .add_many([&dsp, &conv_post_aec, &caps_rx_48k, &probe, &conv_post_probe])
                .map_err(|e| MediaError::Pipeline(e.to_string()))?;
            gst::Element::link_many([
                &src,
                &q_tx,
                &conv_tx,
                &resamp_tx,
                &caps_48k_pre,
                &dsp,
                &conv_post_aec,
                &caps_48k_post,
                &volume,
                &resamp_g722,
                &conv_g722,
                &enc,
                &pay,
            ])
            .map_err(|e| MediaError::Pipeline(e.to_string()))?;
            pay.link_pads(Some("src"), &srtpenc, Some("rtp_sink_0"))
                .map_err(|e| MediaError::Pipeline(format!("pay->srtpenc link failed: {e}")))?;
            srtpenc
                .link_pads(Some("rtp_src_0"), &udpsink, Some("sink"))
                .map_err(|e| MediaError::Pipeline(format!("srtpenc->udpsink link failed: {e}")))?;
            udpsrc
                .link_pads(Some("src"), &srtpdec, Some("rtp_sink"))
                .map_err(|e| MediaError::Pipeline(format!("udpsrc->srtpdec link failed: {e}")))?;
            srtpdec
                .link_pads(Some("rtp_src"), &depay, Some("sink"))
                .map_err(|e| MediaError::Pipeline(format!("srtpdec->depay link failed: {e}")))?;
            gst::Element::link_many([
                &depay,
                &dec,
                &conv_rx,
                &resamp_rx,
                &caps_rx_48k,
                &probe,
                &conv_post_probe,
                &speaker_volume,
                &audiosink,
            ])
            .map_err(|e| MediaError::Pipeline(e.to_string()))?;
            info!("Enabled unified WebRTC AEC/AGC + AI speech denoiser on SRTP audio pipeline");
        } else {
            gst::Element::link_many([
                &src,
                &q_tx,
                &conv_tx,
                &resamp_tx,
                &caps_48k_pre,
                &caps_48k_post,
                &volume,
                &resamp_g722,
                &conv_g722,
                &enc,
                &pay,
            ])
            .map_err(|e| MediaError::Pipeline(e.to_string()))?;
            pay.link_pads(Some("src"), &srtpenc, Some("rtp_sink_0"))
                .map_err(|e| MediaError::Pipeline(format!("pay->srtpenc link failed: {e}")))?;
            srtpenc
                .link_pads(Some("rtp_src_0"), &udpsink, Some("sink"))
                .map_err(|e| MediaError::Pipeline(format!("srtpenc->udpsink link failed: {e}")))?;
            udpsrc
                .link_pads(Some("src"), &srtpdec, Some("rtp_sink"))
                .map_err(|e| MediaError::Pipeline(format!("udpsrc->srtpdec link failed: {e}")))?;
            srtpdec
                .link_pads(Some("rtp_src"), &depay, Some("sink"))
                .map_err(|e| MediaError::Pipeline(format!("srtpdec->depay link failed: {e}")))?;
            gst::Element::link_many([
                &depay,
                &dec,
                &conv_rx,
                &resamp_rx,
                &speaker_volume,
                &audiosink,
            ])
            .map_err(|e| MediaError::Pipeline(e.to_string()))?;
        }

        // Attach the protocol-independent AI speech denoiser (DeepFilterNet3 / RNNoise) on 48 kHz mono PCM
        // in live mode (skip on pure-sine synthetic loopback tests unless explicitly configured via DSP tests).
        let muted_flag = Arc::new(AtomicBool::new(!test_loopback));
        if !test_loopback {
            conflux_media::audio_dsp::attach_s16le_mono_48k_denoiser_probe_with_dsp(
                &caps_48k_post,
                audio_dsp,
                Arc::clone(&dsp_stats),
                Some(Arc::clone(&muted_flag)),
                skip_external,
                dsp_el_opt.as_ref(),
                aec_enabled,
            );
        }

        // Attach post-DSP, post-mic-mute desktop screen-share audio mixer at 48 kHz mono S16LE
        // right after `volume` (so muting the microphone silences only voice while shared desktop
        // audio still gets resampled and encoded into the G.722 SRTP stream).
        let screen_audio_mixer = conflux_media::screen_audio::ScreenAudioMixer::new();
        {
            let mixer_probe = screen_audio_mixer.clone();
            if let Some(vol_src) = volume.static_pad("src") {
                vol_src.add_probe(gst::PadProbeType::BUFFER, move |_, info| {
                    if mixer_probe.is_active()
                        && let Some(gst::PadProbeData::Buffer(buf)) = &mut info.data
                    {
                        let writable = buf.make_mut();
                        // Clear GAP flag set by `volume mute=true` so downstream `audioresample`
                        // and `avenc_g722` encode our mixed screen audio instead of skipping it!
                        writable.unset_flags(gst::BufferFlags::GAP);
                        if let Ok(mut map) = writable.map_writable() {
                            mixer_probe.mix_into_s16le_48k(map.as_mut_slice(), false);
                        }
                    }
                    gst::PadProbeReturn::Ok
                });
            }
        }

        let rx_decoded_frames = Arc::new(AtomicU64::new(0));
        let rx_last_peak_abs = Arc::new(AtomicU32::new(0));
        let counter = Arc::clone(&rx_decoded_frames);
        let peak_slot = Arc::clone(&rx_last_peak_abs);
        if let Some(src_pad) = dec.static_pad("src") {
            src_pad.add_probe(gst::PadProbeType::BUFFER, move |_, info| {
                counter.fetch_add(1, Ordering::Relaxed);
                if let Some(gst::PadProbeData::Buffer(buf)) = &info.data
                    && let Ok(map) = buf.map_readable()
                {
                    let mut peak: u32 = 0;
                    for chunk in map.as_slice().as_chunks::<2>().0 {
                        let v = i32::from(i16::from_le_bytes(*chunk)).unsigned_abs();
                        if v > peak {
                            peak = v;
                        }
                    }
                    peak_slot.store(peak, Ordering::Relaxed);
                }
                gst::PadProbeReturn::Ok
            });
        }
        let srtp_dec_logged = Arc::new(AtomicU64::new(0));
        if let Some(rtp_src) = srtpdec.static_pad("rtp_src") {
            rtp_src.add_probe(gst::PadProbeType::BUFFER, move |_, _| {
                let c = srtp_dec_logged.fetch_add(1, Ordering::Relaxed);
                if c == 0 {
                    info!("srtpdec successfully decrypted first inbound RTP packet!");
                }
                gst::PadProbeReturn::Ok
            });
        }

        let start_instant = std::time::Instant::now();
        let last_local_speech_ms = Arc::new(AtomicU64::new(0));
        let local_level_bits = Arc::new(std::sync::atomic::AtomicU32::new(0));
        {
            let speech_ts = Arc::clone(&last_local_speech_ms);
            let lvl_slot = Arc::clone(&local_level_bits);
            let muted_vad = Arc::clone(&muted_flag);
            // Measure local speech level BEFORE `volume`'s screen-audio mix so desktop audio
            // never pollutes the user's mic meter or green active-speaker border!
            if let Some(mic_pad) = caps_48k_post.static_pad("src") {
                mic_pad.add_probe(gst::PadProbeType::BUFFER, move |_, info| {
                    if muted_vad.load(Ordering::Relaxed) {
                        lvl_slot.store(0.0f32.to_bits(), Ordering::Relaxed);
                        return gst::PadProbeReturn::Ok;
                    }
                    if let Some(gst::PadProbeData::Buffer(buf)) = &info.data
                        && let Ok(map) = buf.map_readable()
                    {
                        let bytes = map.as_slice();
                        let samples = bytes.len() / 2;
                        if samples > 0 {
                            let mut sum_sq: u64 = 0;
                            for chunk in bytes.as_chunks::<2>().0 {
                                let s = i16::from_le_bytes([chunk[0], chunk[1]]) as i64;
                                sum_sq += (s * s) as u64;
                            }
                            let rms = ((sum_sq as f64) / (samples as f64)).sqrt();
                            let norm = ((rms / 8000.0).clamp(0.0, 1.0)) as f32;
                            lvl_slot.store(norm.to_bits(), Ordering::Relaxed);
                            // ~ -38 dBFS speech activity threshold on 16-bit signed PCM
                            if rms > 400.0 {
                                let elapsed = start_instant.elapsed().as_millis() as u64 + 1;
                                speech_ts.store(elapsed, Ordering::Relaxed);
                            }
                        }
                    }
                    gst::PadProbeReturn::Ok
                });
            }
        }
        conflux_media::pipeline::install_bus_drain_handler(&pipeline, "sfb-srtp-audio");

        Ok(Self {
            pipeline,
            volume,
            speaker_volume,
            muted: !test_loopback,
            muted_flag,
            speaker_muted: false,
            rx_decoded_frames,
            rx_last_peak_abs,
            start_instant,
            last_local_speech_ms,
            local_level_bits,
            aec_enabled,
            dsp_stats,
            screen_audio_mixer,
        })
    }

    /// Returns the shared post-DSP, post-mic-mute screen-audio mixer attached before `avenc_g722`.
    pub fn screen_audio_mixer(&self) -> conflux_media::screen_audio::ScreenAudioMixer {
        self.screen_audio_mixer.clone()
    }

    /// Live telemetry handle for the unified Audio DSP chain (`webrtcdsp` + DeepFilterNet3/RNNoise).
    pub fn dsp_stats(&self) -> Arc<conflux_media::audio_dsp::AudioDspStats> {
        Arc::clone(&self.dsp_stats)
    }

    /// Whether WebRTC Acoustic Echo Cancellation + Noise Suppression is active on this transport.
    pub fn aec_enabled(&self) -> bool {
        self.aec_enabled
    }

    /// Normalized outbound microphone RMS level (`0.0..=1.0`, `0.0` when muted).
    pub fn local_mic_level(&self) -> f64 {
        if self.muted {
            return 0.0;
        }
        f64::from(f32::from_bits(
            self.local_level_bits.load(Ordering::Relaxed),
        ))
    }

    /// Returns `true` when the local microphone is unmuted and actively sending sound
    /// (with a short 450 ms holdover so the active-speaker ring stays smooth between syllables).
    pub fn is_local_speaking(&self) -> bool {
        if self.muted {
            return false;
        }
        let last = self.last_local_speech_ms.load(Ordering::Relaxed);
        if last == 0 {
            return false;
        }
        let now = self.start_instant.elapsed().as_millis() as u64 + 1;
        now.saturating_sub(last) < 450
    }

    /// Number of decrypted & G.722-decoded audio frames received from the remote peer.
    pub fn rx_decoded_frames(&self) -> u64 {
        self.rx_decoded_frames.load(Ordering::Relaxed)
    }

    /// Peak absolute S16LE sample amplitude observed on the most recent decrypted G.722 frame.
    pub fn rx_last_peak_abs(&self) -> u32 {
        self.rx_last_peak_abs.load(Ordering::Relaxed)
    }

    pub fn start(&self) -> Result<()> {
        self.pipeline
            .set_state(gst::State::Playing)
            .map_err(|e| MediaError::StateChange(e.to_string()))?;
        info!("SDES-SRTP G.722 full-duplex audio transport started");
        Ok(())
    }

    pub fn set_muted(&mut self, muted: bool) {
        self.muted = muted;
        self.muted_flag.store(muted, Ordering::Relaxed);
        self.volume.set_property("mute", muted);
    }

    pub fn is_muted(&self) -> bool {
        self.muted
    }

    pub fn set_speaker_muted(&mut self, muted: bool) {
        self.speaker_muted = muted;
        self.speaker_volume.set_property("mute", muted);
    }

    pub fn is_speaker_muted(&self) -> bool {
        self.speaker_muted
    }

    pub fn stop(&self) {
        let _ = self.pipeline.set_state(gst::State::Null);
    }
}

impl Drop for SrtpAudioTransport {
    fn drop(&mut self) {
        self.stop();
    }
}
