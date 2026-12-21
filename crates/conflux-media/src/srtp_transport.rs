use crate::error::{MediaError, Result};
use crate::quality::{AdaptiveBitrateConfig, AdaptiveVideoQuality, parse_rtcp_video_feedback};
use gstreamer as gst;
use gstreamer::prelude::*;
use gstreamer_app as gst_app;
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, AtomicU32, AtomicU64, Ordering};
use tracing::info;

/// Configuration for a bidirectional SDES-SRTP (`AES_CM_128_HMAC_SHA1_80`) media stream.
#[derive(Debug, Clone)]
pub struct SrtpEndpointConfig {
    pub local_bind_port: u16,
    pub remote_host: String,
    pub remote_port: u16,
    /// 30-byte local master key + salt for outbound `srtpenc`.
    pub local_key: [u8; 30],
    /// 30-byte remote master key + salt for inbound `srtpdec`.
    pub remote_key: [u8; 30],
}

/// Full-duplex SDES-SRTP G.722 Audio transport:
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
    dsp_stats: Arc<crate::audio_dsp::AudioDspStats>,
    screen_audio_mixer: crate::screen_audio::ScreenAudioMixer,
}

impl SrtpAudioTransport {
    pub fn new(cfg: &SrtpEndpointConfig, test_loopback: bool) -> Result<Self> {
        Self::new_with_devices(cfg, test_loopback, None, None)
    }

    pub fn new_with_devices(
        cfg: &SrtpEndpointConfig,
        test_loopback: bool,
        mic_target: Option<&str>,
        speaker_target: Option<&str>,
    ) -> Result<Self> {
        Self::new_with_devices_and_dsp(
            cfg,
            test_loopback,
            mic_target,
            speaker_target,
            crate::audio_dsp::new_shared_audio_processing(
                crate::audio_dsp::AudioProcessingConfig::default(),
            ),
        )
    }

    pub fn new_with_devices_and_dsp(
        cfg: &SrtpEndpointConfig,
        test_loopback: bool,
        mic_target: Option<&str>,
        speaker_target: Option<&str>,
        audio_dsp: crate::audio_dsp::SharedAudioProcessing,
    ) -> Result<Self> {
        let pipeline = gst::Pipeline::with_name("sfb-srtp-audio");

        // --- Outbound Send Branch ---
        let src = if test_loopback {
            gst::ElementFactory::make("audiotestsrc")
                .property("is-live", true)
                .build()
                .map_err(|_| MediaError::MissingElement("audiotestsrc".into()))?
        } else {
            crate::platform::make_audio_source(mic_target)?
        };

        let conv_tx = make("audioconvert")?;
        let resamp_tx = make("audioresample")?;
        let volume = gst::ElementFactory::make("volume")
            .name("srtp-mic-volume")
            .property("mute", !test_loopback)
            .build()
            .map_err(|_| MediaError::MissingElement("volume".into()))?;
        let enc = make("avenc_g722")?;
        static NEXT_AUDIO_SSRC_OFFSET: AtomicU64 = AtomicU64::new(0);
        let audio_ssrc =
            2000u32 + (NEXT_AUDIO_SSRC_OFFSET.fetch_add(1, Ordering::Relaxed) % 900) as u32;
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
            crate::platform::make_audio_sink(speaker_target, true)?
        };

        // Unified protocol-independent Audio DSP chain at 48 kHz mono S16LE before G.722 resampling:
        //  1. GStreamer webrtcdsp + webrtcechoprobe (AEC3 + AGC + HPF + optional WebRTC NS)
        //  2. Neural speech denoiser pad probe (DeepFilterNet3 AI Studio / RNNoise AI Fast)
        let dsp_stats = Arc::new(crate::audio_dsp::AudioDspStats::default());
        let skip_external = crate::audio_dsp::is_external_processed_audio_source(mic_target);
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
                crate::audio_dsp::build_webrtc_dsp(&dsp_snapshot, Some(&probe_name), skip_external),
                crate::audio_dsp::build_webrtc_echo_probe(&probe_name),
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
            .field("rate", crate::audio_dsp::DSP_SAMPLE_RATE)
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
            crate::audio_dsp::attach_s16le_mono_48k_denoiser_probe_with_dsp(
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
        let screen_audio_mixer = crate::screen_audio::ScreenAudioMixer::new();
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
        crate::pipeline::install_bus_drain_handler(&pipeline, "sfb-srtp-audio");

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
    pub fn screen_audio_mixer(&self) -> crate::screen_audio::ScreenAudioMixer {
        self.screen_audio_mixer.clone()
    }

    /// Live telemetry handle for the unified Audio DSP chain (`webrtcdsp` + DeepFilterNet3/RNNoise).
    pub fn dsp_stats(&self) -> Arc<crate::audio_dsp::AudioDspStats> {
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

/// Outbound SDES-SRTP H.264 Video / VbSS Screen Share sender:
/// `src` (Webcam, Wayland PipeWire ScreenCast node, or TestPattern) -> `tee` ->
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
        let src = crate::platform::make_camera_source(cam_target)?;
        Self::new_with_preview_and_effect(src, cfg, payload_type, with_preview, effect)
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
            None,
            1920,
            1080,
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
    fn new_inner(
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
            let rgba_caps = gst::Caps::builder("video/x-raw")
                .field("format", "RGBA")
                .field("width", width)
                .field("height", height)
                .build();
            let rgba_filter = gst::ElementFactory::make("capsfilter")
                .property("caps", &rgba_caps)
                .build()
                .map_err(|_| MediaError::MissingElement("capsfilter".into()))?;
            crate::effects::attach_rgba_effect_probe(&rgba_filter, eff);
            let post_conv = make("videoconvert")?;
            Some((rgba_filter, post_conv))
        } else {
            None
        };
        let built_enc = crate::hwaccel::build_video_encoder(
            crate::hwaccel::VideoCodec::H264,
            initial_bitrate_bps,
            fps.max(15),
            crate::hwaccel::is_hw_accel_enabled(),
        )?;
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
                            let new_rgba = gst::Caps::builder("video/x-raw")
                                .field("format", "RGBA")
                                .field("width", target_w)
                                .field("height", target_h)
                                .build();
                            ef_el.set_property("caps", new_rgba);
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
                    let desired = q.target_bps().clamp(80_000, 4_000_000);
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
                        let pacsi_nal = build_ms_h264pf_pacsi_nal(
                            is_idr_au, is_idr_au, donc, ref_cnt, num_nalus,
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
                        if n < 5 {
                            info!(
                                idx = n,
                                is_idr_au,
                                pkts = au_pkts.len(),
                                num_nalus,
                                donc,
                                ref_cnt,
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
        })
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
        let pipeline = gst::Pipeline::with_name("sfb-srtp-video-rx");
        crate::pipeline::install_bus_drain_handler(&pipeline, "sfb-srtp-video-rx");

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
        let built_dec = crate::hwaccel::build_video_decoder(
            crate::hwaccel::VideoCodec::H264,
            crate::hwaccel::is_hw_accel_enabled(),
        )?;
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
                let c = vid_dec_logged.fetch_add(1, Ordering::Relaxed);
                if c < 6
                    && let Some(gst::PadProbeData::Buffer(buf)) = &info.data
                    && let Ok(map) = buf.map_readable()
                {
                    let bytes = map.as_slice();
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
                gst::PadProbeReturn::Ok
            });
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
/// branch for each remote video stream (bounded to [`MAX_GALLERY_SSRC_BRANCHES`] with idle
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

        crate::pipeline::install_bus_drain_handler(&pipeline, "sfb-srtp-video-demux");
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

            let branch_bin = gst::Bin::with_name(&format!("gallery-ssrc-bin-{ssrc}"));
            // Bounded leaky RTP packet queue before `rtph264depay`: large enough to hold a full
            // FU-A fragmented H.264 IDR frame (up to 120 RTP packets / 256 KiB), yet strictly
            // capped so a stalled decoder branch cannot grow memory unboundedly.
            let Ok(queue) = gst::ElementFactory::make("queue")
                .property_from_str("leaky", "downstream")
                .property("max-size-buffers", 120u32)
                .property("max-size-bytes", 256 * 1024u32)
                .property("max-size-time", 0u64)
                .build()
            else {
                return;
            };
            let Ok(depay) = gst::ElementFactory::make("rtph264depay").build() else {
                return;
            };
            let Ok(built_dec) = crate::hwaccel::build_video_decoder(
                crate::hwaccel::VideoCodec::H264,
                crate::hwaccel::is_hw_accel_enabled(),
            )
            .or_else(|e| {
                tracing::warn!(error = %e, ssrc, "Gallery H.264 HW decoder unavailable; falling back to software");
                crate::hwaccel::build_video_decoder(crate::hwaccel::VideoCodec::H264, false)
            }) else {
                return;
            };
            let dec_label = built_dec.display_label();
            let parse = gst::ElementFactory::make("h264parse").build().ok();
            let dec = built_dec.element;
            let Ok(conv) = gst::ElementFactory::make("videoconvert").build() else {
                return;
            };
            let sink_res = if headless_test {
                gst::ElementFactory::make("fakesink")
                    .property("sync", false)
                    .build()
            } else {
                gst::ElementFactory::make("gtk4paintablesink")
                    .name(format!("gtk4-gallery-sink-{ssrc}"))
                    .build()
            };
            let Ok(sink) = sink_res else {
                return;
            };

            if branch_bin
                .add_many([&queue, &depay, &dec, &conv, &sink])
                .is_err()
            {
                return;
            }
            let linked = if let Some(ref p) = parse {
                branch_bin.add(p).is_ok()
                    && gst::Element::link_many([&queue, &depay, p, &dec, &conv, &sink]).is_ok()
            } else {
                gst::Element::link_many([&queue, &depay, &dec, &conv, &sink]).is_ok()
            };
            if !linked {
                let _ = branch_bin.set_state(gst::State::Null);
                return;
            }
            let Some(q_sink) = queue.static_pad("sink") else {
                let _ = branch_bin.set_state(gst::State::Null);
                return;
            };
            let Ok(ghost) = gst::GhostPad::with_target(&q_sink) else {
                let _ = branch_bin.set_state(gst::State::Null);
                return;
            };
            let _ = ghost.set_active(true);
            if branch_bin.add_pad(&ghost).is_err() || pipe.add(&branch_bin).is_err() {
                let _ = branch_bin.set_state(gst::State::Null);
                return;
            }

            // Sync state downstream-to-upstream so downstream pads are ready before upstream flows
            for elem in [&sink, &conv, &dec] {
                let _ = elem.sync_state_with_parent();
            }
            if let Some(ref p) = parse {
                let _ = p.sync_state_with_parent();
            }
            let _ = depay.sync_state_with_parent();
            let _ = queue.sync_state_with_parent();
            let _ = branch_bin.sync_state_with_parent();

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

    /// Number of currently active remote H.264 decoder branches (capped at [`MAX_GALLERY_SSRC_BRANCHES`]).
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

/// Special `[MS-RTP]` VSR Requested Media Source ID meaning "sender/MCU selects active video source".
pub const MS_RTP_VSR_SOURCE_ANY: u32 = 0xFFFF_FFFE;

/// Builds a 124-byte RFC 3550 **Compound RTCP** packet (`RR PT=201` + `SDES PT=202` +
/// `[MS-RTP]` 2.2.12.2 **VSR Video Source Request** `PSFB FMT=15 PT=206`) requesting active video.
pub fn build_ms_rtp_vsr_rtcp(
    sender_ssrc: u32,
    media_ssrc: u32,
    requested_msi: u32,
    request_id: u16,
    payload_type: u8,
) -> Vec<u8> {
    let mut pkt = Vec::with_capacity(124);

    // --- 1. 8-byte RFC 3550 Empty Receiver Report (RR, PT=201) ---
    pkt.push(0x80); // V=2, P=0, RC=0
    pkt.push(201); // PT=201 (RR)
    pkt.extend_from_slice(&1u16.to_be_bytes()); // length = 1 (8 bytes)
    pkt.extend_from_slice(&sender_ssrc.to_be_bytes());

    // --- 2. 16-byte RFC 3550 SDES (PT=202, CNAME="sfb") ---
    pkt.push(0x81); // V=2, P=0, SC=1
    pkt.push(202); // PT=202 (SDES)
    pkt.extend_from_slice(&3u16.to_be_bytes()); // length = 3 (16 bytes)
    pkt.extend_from_slice(&sender_ssrc.to_be_bytes());
    pkt.extend_from_slice(&[1, 3, b's', b'f', b'b', 0, 0, 0]); // CNAME="sfb" + END + pad

    // --- 3. 12-byte RFC 4585 PSFB Header ---
    pkt.push(0x8F); // V=2, P=0, FMT=15 (AFB)
    pkt.push(206); // PT=206 (PSFB)
    pkt.extend_from_slice(&24u16.to_be_bytes()); // length in 32-bit words minus 1: (100/4)-1 = 24
    pkt.extend_from_slice(&sender_ssrc.to_be_bytes());
    pkt.extend_from_slice(&media_ssrc.to_be_bytes());

    // --- 20-byte [MS-RTP] VSR Header ---
    pkt.extend_from_slice(&1u16.to_be_bytes()); // AFB Type = 0x0001 (VSR)
    pkt.extend_from_slice(&88u16.to_be_bytes()); // FCI Length = 20 + 68 = 88 bytes
    pkt.extend_from_slice(&requested_msi.to_be_bytes()); // Requested MSI (0xFFFFFFFE = SOURCE_ANY)
    pkt.extend_from_slice(&request_id.to_be_bytes()); // Request Id
    pkt.extend_from_slice(&0u16.to_be_bytes()); // Reserve1
    pkt.push(0x00); // Version = 0
    pkt.push(0x80); // K=1 (request keyframe), Res2=0
    pkt.push(0x01); // Number of Entries = 1
    pkt.push(0x44); // Entry Length = 68 bytes (0x44)
    pkt.extend_from_slice(&0u32.to_be_bytes()); // Reserve3

    // --- 68-byte (0x44) [MS-RTP] VSR Entry (exact Wireshark / MS-RTP 2.2.12.2.2 layout) ---
    let mut entry = [0u8; 68];
    entry[0] = payload_type; // offset 0 (1B): Payload Type (122 = X-H264UC)
    entry[1] = 0x00; // offset 1 (1B): UCConfig Mode (0 = single stream)
    entry[2] = 0x00; // offset 2 (1B): NoSPFrames / Baseline / CGS flags
    entry[3] = 0x3F; // offset 3 (1B): Aspect Ratio Bitmask (4:3, 16:9, 1:1, 3:4, 9:16, 20:3)
    entry[4..6].copy_from_slice(&1920u16.to_be_bytes()); // offset 4..6 (2B): Max Width (1080p Full HD)
    entry[6..8].copy_from_slice(&1080u16.to_be_bytes()); // offset 6..8 (2B): Max Height (1080p Full HD)
    entry[8..12].copy_from_slice(&50_000u32.to_be_bytes()); // offset 8..12 (4B): Min Bitrate (50 kbps)
    // offset 12..16 (4B): Reserved = 0
    entry[16..20].copy_from_slice(&200_000u32.to_be_bytes()); // offset 16..20 (4B): Bitrate Per Level (200 kbps)
    // offset 20..40 (20B = 10 x u16): Bitrate Histogram -> 1 receiver at bin 9 (2.05 Mbps for 1080p)
    entry[38..40].copy_from_slice(&1u16.to_be_bytes());
    // offset 40..44 (4B): Frame Rate Bit Mask (7.5, 12.5, 15, 25, 30 fps)
    entry[40..44].copy_from_slice(&0x0000_003Fu32.to_be_bytes());
    // offset 44..46 (2B): Number of MUST instances = 1
    entry[44..46].copy_from_slice(&1u16.to_be_bytes());
    // offset 46..48 (2B): Number of MAY instances = 0
    entry[46..48].copy_from_slice(&0u16.to_be_bytes());
    // offset 48..64 (16B = 8 x u16): Quality Histogram -> 1 receiver at quality level 7
    entry[60..62].copy_from_slice(&1u16.to_be_bytes());
    // offset 64..68 (4B): Max Number of Pixels (1920 * 1080 = 2,073,600)
    entry[64..68].copy_from_slice(&(1920u32 * 1080u32).to_be_bytes());
    pkt.extend_from_slice(&entry);

    debug_assert_eq!(pkt.len(), 124);
    pkt
}

/// Microsoft `[MS-H264PF]` Stream Layout SEI UUID (`{139FB1A9-446A-4DEC-8CBF-65B1E12D2CFD}`).
const MS_H264PF_STREAM_LAYOUT_UUID: [u8; 16] = [
    0x13, 0x9f, 0xb1, 0xa9, 0x44, 0x6a, 0x4d, 0xec, 0x8c, 0xbf, 0x65, 0xb1, 0xe1, 0x2d, 0x2c, 0xfd,
];

/// Microsoft `[MS-H264PF]` Bitstream Information SEI UUID (`{05FBC6B9-5A80-40E5-A22A-AB4020267E26}`).
const MS_H264PF_BITSTREAM_INFO_UUID: [u8; 16] = [
    0x05, 0xfb, 0xc6, 0xb9, 0x5a, 0x80, 0x40, 0xe5, 0xa2, 0x2a, 0xab, 0x40, 0x20, 0x26, 0x7e, 0x26,
];

/// Builds an `[MS-H264PF]` PACSI NAL unit (NAL type 30) matching native Skype for Business 2019:
/// `7e c0/80 80 07 22 <donc:u16>` + Stream Layout SEI (on IDR) + Bitstream Information SEI (every AU).
pub fn build_ms_h264pf_pacsi_nal(
    is_idr: bool,
    include_stream_layout: bool,
    donc: u16,
    ref_frm_cnt: u8,
    num_nalus: u8,
) -> Vec<u8> {
    let mut nal = Vec::with_capacity(96);
    // 1-byte PACSI NAL header: F=0, Type=30; NRI=3 (0x7E) on IDR, NRI=2 (0x5E) on P-frames (matches Android/Windows SfB)
    nal.push(if is_idr { 0x7E } else { 0x5E });
    // 3-byte RFC 6190 SVC NAL header extension (R=1, I=is_idr, PRID=0, N=1, DID=0, QID=0, TID=0, O=1, RR=3)
    nal.push(if is_idr { 0xC0 } else { 0x80 });
    nal.push(0x80);
    nal.push(0x07);
    // 1-byte PACSI flags matching native SfB 2019: T=1 (0x20 -> 2-byte DONC), S=1 (0x02)
    nal.push(0x22);
    nal.extend_from_slice(&donc.to_be_bytes());

    if include_stream_layout {
        // User Data Unregistered SEI NAL unit (type 6) carrying Microsoft Stream Layout SEI
        let mut sei_payload = Vec::with_capacity(42);
        sei_payload.extend_from_slice(&MS_H264PF_STREAM_LAYOUT_UUID);
        // LPB0..LPB7 (8 bytes): bit 0 of LPB0 set => PRID 0 layer present
        sei_payload.extend_from_slice(&[0x01, 0, 0, 0, 0, 0, 0, 0]);
        // R (7 bits = 0) | P (1 bit = 1 => Layer Description present)
        sei_payload.push(0x01);
        // LDSize = 16 bytes
        sei_payload.push(16);
        // 16-byte Layer Description matching native SfB 2019 & MCU VSR (320x180 16:9, 200 kbps, PRID=0)
        sei_payload.extend_from_slice(&320u16.to_be_bytes());
        sei_payload.extend_from_slice(&180u16.to_be_bytes());
        sei_payload.extend_from_slice(&320u16.to_be_bytes());
        sei_payload.extend_from_slice(&180u16.to_be_bytes());
        sei_payload.extend_from_slice(&200_000u32.to_be_bytes());
        sei_payload.push(0x00);
        sei_payload.push(0x00);
        sei_payload.extend_from_slice(&[0x00, 0x00]);

        let mut sei_nal = Vec::with_capacity(3 + sei_payload.len());
        sei_nal.push(0x06); // SEI NAL type 6
        sei_nal.push(0x05); // payloadType = 5 (user_data_unregistered)
        sei_nal.push(sei_payload.len() as u8);
        sei_nal.extend_from_slice(&sei_payload);

        nal.extend_from_slice(&(sei_nal.len() as u16).to_be_bytes());
        nal.extend_from_slice(&sei_nal);
    }

    // Per [MS-H264PF] & live Windows/Android SfB captures: 21-byte (0x15) Bitstream Info SEI
    // (16-byte UUID + ref_frm_cnt + num_nalus + 0x02 + 16-bit ms capture clock)
    let ts_ms = (std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map(|d| d.as_millis() as u16)
        .unwrap_or(0))
    .to_be_bytes();
    let mut bs_nal = Vec::with_capacity(24);
    bs_nal.push(0x06); // SEI NAL type 6
    bs_nal.push(0x05); // payloadType = 5 (user_data_unregistered)
    bs_nal.push(21); // 0x15: 16-byte UUID + 5 bytes (matches Windows & Android SfB wire capture)
    bs_nal.extend_from_slice(&MS_H264PF_BITSTREAM_INFO_UUID);
    bs_nal.push(ref_frm_cnt);
    bs_nal.push(num_nalus);
    bs_nal.push(0x02);
    bs_nal.extend_from_slice(&ts_ms);
    nal.extend_from_slice(&(bs_nal.len() as u16).to_be_bytes());
    nal.extend_from_slice(&bs_nal);

    nal
}

/// Wraps an RTP H.264 packet's single-NAL or STAP-A payload with an `[MS-H264PF]` PACSI NAL (type 30)
/// inside a STAP-A (type 24) container (utility for tests/interoperability).
pub fn inject_ms_h264pf_pacsi_into_rtp(rtp: &[u8]) -> Option<Vec<u8>> {
    if rtp.len() < 13 {
        return None;
    }
    let payload = &rtp[12..];
    let nal_type = payload[0] & 0x1F;
    if nal_type == 28 || nal_type == 29 || nal_type == 30 {
        return None;
    }
    let is_idr = nal_type == 5 || nal_type == 7 || nal_type == 8;
    let pacsi = build_ms_h264pf_pacsi_nal(is_idr, is_idr, 0, 1, if is_idr { 3 } else { 1 });
    let mut out = Vec::with_capacity(rtp.len() + pacsi.len() + 6);
    out.extend_from_slice(&rtp[..12]);
    out.push(0x78);
    out.extend_from_slice(&(pacsi.len() as u16).to_be_bytes());
    out.extend_from_slice(&pacsi);
    out.extend_from_slice(&(payload.len() as u16).to_be_bytes());
    out.extend_from_slice(payload);
    Some(out)
}

/// Standalone SRTCP TX/RX bridge for Video RTCP (`component_id = 2`):
/// - Outbound: `appsrc` (raw RTCP VSR) -> `srtpenc` (`rtcp_sink_0`/`rtcp_src_0`) -> `udpsink`
/// - Inbound:  `udpsrc` -> `srtpdec` (`rtcp_sink`/`rtcp_src`) -> `fakesink` (logs decrypted RTCP)
pub struct SrtpRtcpBridge {
    pipeline: gst::Pipeline,
    appsrc: gst::Element,
    rx_decrypted_rtcp: Arc<AtomicU64>,
    discovered_remote_msi: Arc<std::sync::atomic::AtomicU32>,
    quality: Arc<AdaptiveVideoQuality>,
}

impl SrtpRtcpBridge {
    pub fn new(cfg: &SrtpEndpointConfig) -> Result<Self> {
        Self::new_with_quality(
            cfg,
            Arc::new(AdaptiveVideoQuality::new(
                AdaptiveBitrateConfig::sfb_camera(),
            )),
        )
    }

    pub fn new_with_quality(
        cfg: &SrtpEndpointConfig,
        quality: Arc<AdaptiveVideoQuality>,
    ) -> Result<Self> {
        let pipeline = gst::Pipeline::with_name("sfb-srtp-rtcp-bridge");
        crate::pipeline::install_bus_drain_handler(&pipeline, "sfb-srtp-rtcp-bridge");

        let rtcp_caps = gst::Caps::builder("application/x-rtcp").build();
        let appsrc = gst::ElementFactory::make("appsrc")
            .property("is-live", true)
            .property("caps", &rtcp_caps)
            .build()
            .map_err(|_| MediaError::MissingElement("appsrc".into()))?;
        if let Ok(app_src) = appsrc.clone().downcast::<gst_app::AppSrc>() {
            crate::pipeline::configure_live_appsrc(&app_src, 32, 64 * 1024);
        }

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

        let srtcp_caps = gst::Caps::builder("application/x-srtcp")
            .field("srtp-key", gst::Buffer::from_slice(cfg.remote_key))
            .field("mki", gst::Buffer::from_slice([1u8]))
            .field("srtp-cipher", "aes-128-icm")
            .field("srtp-auth", "hmac-sha1-80")
            .field("srtcp-cipher", "aes-128-icm")
            .field("srtcp-auth", "hmac-sha1-80")
            .field("roc", 0u32)
            .build();

        let udpsrc = gst::ElementFactory::make("udpsrc")
            .property("port", i32::from(cfg.local_bind_port))
            .property("caps", &srtcp_caps)
            .build()
            .map_err(|_| MediaError::MissingElement("udpsrc".into()))?;

        let srtpdec = make("srtpdec")?;
        let caps_for_key = srtcp_caps.clone();
        srtpdec.connect("request-key", false, move |_args| {
            Some(caps_for_key.to_value())
        });

        let fakesink = gst::ElementFactory::make("fakesink")
            .property("sync", false)
            .build()
            .map_err(|_| MediaError::MissingElement("fakesink".into()))?;

        pipeline
            .add_many([&appsrc, &srtpenc, &udpsink, &udpsrc, &srtpdec, &fakesink])
            .map_err(|e| MediaError::Pipeline(e.to_string()))?;

        appsrc
            .link_pads(Some("src"), &srtpenc, Some("rtcp_sink_0"))
            .map_err(|e| MediaError::Pipeline(format!("appsrc->srtpenc rtcp failed: {e}")))?;
        srtpenc
            .link_pads(Some("rtcp_src_0"), &udpsink, Some("sink"))
            .map_err(|e| MediaError::Pipeline(format!("srtpenc->udpsink rtcp failed: {e}")))?;

        udpsrc
            .link_pads(Some("src"), &srtpdec, Some("rtcp_sink"))
            .map_err(|e| MediaError::Pipeline(format!("udpsrc->srtpdec rtcp failed: {e}")))?;
        srtpdec
            .link_pads(Some("rtcp_src"), &fakesink, Some("sink"))
            .map_err(|e| MediaError::Pipeline(format!("srtpdec->fakesink rtcp failed: {e}")))?;

        let rx_decrypted_rtcp = Arc::new(AtomicU64::new(0));
        let discovered_remote_msi = Arc::new(std::sync::atomic::AtomicU32::new(0));
        let counter = Arc::clone(&rx_decrypted_rtcp);
        let msi_slot = Arc::clone(&discovered_remote_msi);
        let quality_bg = Arc::clone(&quality);
        if let Some(rtcp_src) = srtpdec.static_pad("rtcp_src") {
            rtcp_src.add_probe(gst::PadProbeType::BUFFER, move |_, info| {
                let n = counter.fetch_add(1, Ordering::Relaxed);
                if let Some(gst::PadProbeData::Buffer(ref buf)) = info.data
                    && let Ok(map) = buf.map_readable()
                {
                    let bytes = map.as_slice();
                    // Feed decrypted RTCP Receiver Reports, REMB, and [MS-RTP] VSR ceilings
                    // directly into the adaptive video bitrate controller.
                    for fb in parse_rtcp_video_feedback(bytes) {
                        let prev = quality_bg.target_bps();
                        let next = quality_bg.on_rtcp_feedback(fb);
                        if next.abs_diff(prev) >= (prev / 10).max(15_000) {
                            info!(
                                feedback = ?fb,
                                prev_kbps = prev / 1000,
                                target_kbps = next / 1000,
                                tier = quality_bg.tier().label(),
                                "SDES-SRTCP video feedback adapted target bitrate"
                            );
                        }
                    }
                    // Scan compound RTCP sub-packets for SDES (PT=202) carrying a remote MSI
                    let mut off = 0usize;
                    while off + 8 <= bytes.len() {
                        let pt = bytes[off + 1];
                        let words = u16::from_be_bytes([bytes[off + 2], bytes[off + 3]]) as usize;
                        let sub_len = (words + 1) * 4;
                        if sub_len == 0 || off + sub_len > bytes.len() {
                            break;
                        }
                        if pt == 202 && sub_len >= 8 {
                            let ssrc = u32::from_be_bytes([
                                bytes[off + 4],
                                bytes[off + 5],
                                bytes[off + 6],
                                bytes[off + 7],
                            ]);
                            if ssrc > 0 {
                                msi_slot.store(ssrc, Ordering::Relaxed);
                            }
                        }
                        off += sub_len;
                    }
                    if n < 5 {
                        let pt = bytes.get(1).copied().unwrap_or(0);
                        let preview_len = bytes.len().min(160);
                        let hex: String = bytes[..preview_len]
                            .iter()
                            .map(|b| format!("{b:02x}"))
                            .collect();
                        info!(
                            pkt_idx = n,
                            len = bytes.len(),
                            rtcp_pt = pt,
                            hex_prefix = %hex,
                            "srtpdec decrypted inbound VIDEO RTCP packet!"
                        );
                    }
                }
                gst::PadProbeReturn::Ok
            });
        }

        Ok(Self {
            pipeline,
            appsrc,
            rx_decrypted_rtcp,
            discovered_remote_msi,
            quality,
        })
    }

    pub fn quality(&self) -> Arc<AdaptiveVideoQuality> {
        Arc::clone(&self.quality)
    }

    pub fn start(&self) -> Result<()> {
        self.pipeline
            .set_state(gst::State::Playing)
            .map_err(|e| MediaError::StateChange(e.to_string()))?;
        info!("SDES-SRTCP video RTCP/VSR bridge started");
        Ok(())
    }

    /// Encrypts and sends a raw RTCP packet (such as an `[MS-RTP]` VSR Video Source Request) via SRTCP.
    pub fn send_rtcp(&self, rtcp_bytes: &[u8]) {
        let buf = gst::Buffer::from_slice(rtcp_bytes.to_vec());
        let _: gst::FlowReturn = self.appsrc.emit_by_name("push-buffer", &[&buf]);
    }

    pub fn rx_decrypted_count(&self) -> u64 {
        self.rx_decrypted_rtcp.load(Ordering::Relaxed)
    }

    pub fn discovered_remote_msi(&self) -> Option<u32> {
        let v = self.discovered_remote_msi.load(Ordering::Relaxed);
        (v != 0).then_some(v)
    }

    pub fn stop(&self) {
        let _ = self.pipeline.set_state(gst::State::Null);
    }
}

impl Drop for SrtpRtcpBridge {
    fn drop(&mut self) {
        self.stop();
    }
}

fn make(factory: &str) -> Result<gst::Element> {
    gst::ElementFactory::make(factory)
        .build()
        .map_err(|_| MediaError::MissingElement(factory.into()))
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::time::Duration;

    #[test]
    fn srtp_video_sender_dynamically_scales_resolution_and_bitrate_on_ms_rtp_vsr() {
        let _ = crate::init();
        // Force software x264enc for the in-place resolution step-down/restore assertion so
        // this test deterministically exercises live 720p -> 240p -> 720p caps renegotiation
        // even on hosts with VA-API GPUs, then restore the global hw-accel setting on drop.
        struct RestoreHw(bool);
        impl Drop for RestoreHw {
            fn drop(&mut self) {
                crate::hwaccel::set_hw_accel_enabled(self.0);
            }
        }
        let _restore = RestoreHw(crate::hwaccel::is_hw_accel_enabled());
        crate::hwaccel::set_hw_accel_enabled(false);

        let udp = std::net::UdpSocket::bind("127.0.0.1:0").expect("bind dummy udp sink");
        let port = udp.local_addr().unwrap().port();
        let cfg = SrtpEndpointConfig {
            local_bind_port: 0,
            remote_host: "127.0.0.1".to_string(),
            remote_port: port,
            local_key: [0x11u8; 30],
            remote_key: [0x22u8; 30],
        };
        let src = gst::ElementFactory::make("videotestsrc")
            .property("is-live", true)
            .build()
            .expect("videotestsrc");
        let sender = SrtpVideoSender::new_inner(
            src,
            &cfg,
            122,
            false,
            false,
            None,
            Some(1005),
            1280,
            720,
            15,
            1_200_000,
        )
        .expect("create SrtpVideoSender");
        let quality = Arc::new(AdaptiveVideoQuality::new(
            AdaptiveBitrateConfig::sfb_camera(),
        ));
        sender.set_quality_controller(Arc::clone(&quality));
        sender.start().expect("start SrtpVideoSender");
        assert_eq!(sender.current_encoded_height(), 720);

        // Simulate inbound [MS-RTP] VSR demanding max 424x240 @ 240 kbps
        quality.on_rtcp_feedback(crate::RtcpVideoFeedback::MsRtpVsr {
            max_bitrate_bps: 240_000,
            max_width: 424,
            max_height: 240,
        });
        let deadline = std::time::Instant::now() + Duration::from_secs(4);
        while std::time::Instant::now() < deadline
            && (sender.current_encoded_height() != 240 || sender.current_bitrate_bps() > 260_000)
        {
            std::thread::sleep(Duration::from_millis(50));
        }
        assert_eq!(
            sender.current_encoded_height(),
            240,
            "SrtpVideoSender must dynamically step down resolution to 240p on [MS-RTP] VSR"
        );
        assert!(
            sender.current_bitrate_bps() <= 260_000,
            "SrtpVideoSender must dynamically cap bitrate to VSR ceiling, got {} bps",
            sender.current_bitrate_bps()
        );

        // Lift VSR height cap -> restore full 720p cleanly without restarting pipeline
        quality.set_external_max_height(0);
        let restore_deadline = std::time::Instant::now() + Duration::from_secs(4);
        while std::time::Instant::now() < restore_deadline && sender.current_encoded_height() != 720
        {
            std::thread::sleep(Duration::from_millis(50));
        }
        assert_eq!(
            sender.current_encoded_height(),
            720,
            "SrtpVideoSender must restore 720p when [MS-RTP] VSR height cap is lifted"
        );

        sender.stop();
        drop(udp);
    }
}
