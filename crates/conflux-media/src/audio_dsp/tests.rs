use super::*;

fn rms(samples: &[i16]) -> f64 {
    if samples.is_empty() {
        return 0.0;
    }
    let sum_sq: f64 = samples
        .iter()
        .map(|&s| {
            let f = f64::from(s) / 32768.0;
            f * f
        })
        .sum();
    (sum_sq / samples.len() as f64).sqrt()
}

/// Deterministic realistic room/fan background noise (1-pole low-pass filtered broadband noise) at 48 kHz.
fn make_broadband_noise(len: usize, amplitude: f64) -> Vec<i16> {
    let mut state: u64 = 0x9E37_79B9_7F4A_7C15;
    let mut lp = 0.0f64;
    let mut out = Vec::with_capacity(len);
    for _ in 0..len {
        state = state.wrapping_mul(6364136223846793005).wrapping_add(1);
        let u = ((state >> 32) as f64) / f64::from(u32::MAX) * 2.0 - 1.0;
        lp = 0.72 * lp + 0.28 * u;
        out.push((lp * amplitude * 32767.0).clamp(-32768.0, 32767.0) as i16);
    }
    out
}

/// Deterministic synthetic speech-like voiced formant bursts (fundamental ~165 Hz + harmonics
/// with 4 Hz syllabic envelope) at 48 kHz.
fn make_synthetic_speech(len: usize, amplitude: f64) -> Vec<i16> {
    let sr = DSP_SAMPLE_RATE as f64;
    let mut out = Vec::with_capacity(len);
    for i in 0..len {
        let t = i as f64 / sr;
        let env = (0.5 + 0.5 * (2.0 * std::f64::consts::PI * 3.5 * t).sin()).powf(0.6);
        let f0 = 155.0 + 25.0 * (2.0 * std::f64::consts::PI * 1.3 * t).sin();
        let s = 0.50 * (2.0 * std::f64::consts::PI * f0 * t).sin()
            + 0.30 * (2.0 * std::f64::consts::PI * (f0 * 2.0) * t).sin()
            + 0.18 * (2.0 * std::f64::consts::PI * (f0 * 3.0) * t).sin()
            + 0.12 * (2.0 * std::f64::consts::PI * (f0 * 5.0) * t).sin();
        out.push((s * env * amplitude * 32767.0).clamp(-32768.0, 32767.0) as i16);
    }
    out
}

#[test]
fn roundtrips_noise_suppression_keys_and_defaults_to_ai_studio() {
    assert_eq!(
        AudioProcessingConfig::default().noise_suppression,
        NoiseSuppressionMode::AiStudio
    );
    for mode in [
        NoiseSuppressionMode::Off,
        NoiseSuppressionMode::Standard,
        NoiseSuppressionMode::AiFast,
        NoiseSuppressionMode::AiStudio,
    ] {
        assert_eq!(NoiseSuppressionMode::from_key(mode.as_key()), mode);
    }
    assert_eq!(
        NoiseSuppressionMode::from_key("unknown_future_mode"),
        NoiseSuppressionMode::AiStudio
    );
}

#[test]
fn detects_external_pipewire_processed_sources() {
    assert!(is_external_processed_audio_source(Some(
        "EasyEffects Source"
    )));
    assert!(is_external_processed_audio_source(Some(
        "effect_input.echo_cancel"
    )));
    assert!(is_external_processed_audio_source(Some(
        "DeepFilterNet Mic"
    )));
    assert!(is_external_processed_audio_source(Some("RNNoise Source")));
    assert!(!is_external_processed_audio_source(Some(
        "alsa_input.usb-Logitech_BRIO-02.analog-stereo"
    )));
    assert!(!is_external_processed_audio_source(None));
}

#[test]
fn deepfilternet3_ai_studio_and_rnnoise_ai_fast_suppress_noise_and_preserve_speech() {
    let n = DSP_SAMPLE_RATE as usize * 2;
    let noise_only = make_broadband_noise(n, 0.25);
    let speech_clean = make_synthetic_speech(n, 0.35);
    let mut noisy_speech = Vec::with_capacity(n);
    for i in 0..n {
        let mixed = i32::from(speech_clean[i]) + i32::from(noise_only[i]) / 2;
        noisy_speech.push(mixed.clamp(i32::from(i16::MIN), i32::from(i16::MAX)) as i16);
    }

    let tail = DSP_SAMPLE_RATE as usize;
    let input_noise_rms = rms(&noise_only[tail..]);

    // 1. Off mode: bit-exact passthrough
    let mut off_denoiser = SpeechDenoiser::new();
    let mut off_buf = noise_only.clone();
    let off_stats = AudioDspStats::default();
    off_denoiser.process_i16_in_place(&mut off_buf, NoiseSuppressionMode::Off, Some(&off_stats));
    assert_eq!(off_buf, noise_only);
    assert!(off_stats.passthrough_frame_count() >= 1);

    // 2. AI Studio (DeepFilterNet3): >= 10 dB noise attenuation while preserving speech
    let mut df_denoiser = SpeechDenoiser::new();
    let df_stats = AudioDspStats::default();
    let mut df_noise_out = noise_only.clone();
    for chunk in df_noise_out.chunks_mut(960) {
        df_denoiser.process_i16_in_place(chunk, NoiseSuppressionMode::AiStudio, Some(&df_stats));
    }
    let df_noise_rms = rms(&df_noise_out[tail..]);
    let df_atten_db = 20.0 * (input_noise_rms / df_noise_rms.max(1e-9)).log10();
    assert!(
        df_stats.df3_frame_count() >= 180 && df_atten_db >= 10.0,
        "DeepFilterNet3 (AI Studio) should attenuate broadband noise by >= 10 dB (got {df_atten_db:.1} dB, frames={})",
        df_stats.df3_frame_count()
    );

    let mut df_speech_denoiser = SpeechDenoiser::new();
    let mut df_speech_out = noisy_speech.clone();
    for chunk in df_speech_out.chunks_mut(960) {
        df_speech_denoiser.process_i16_in_place(chunk, NoiseSuppressionMode::AiStudio, None);
    }
    let df_speech_rms = rms(&df_speech_out[tail..]);
    assert!(
        df_speech_rms > df_noise_rms * 3.0 && df_speech_rms > 0.05,
        "DeepFilterNet3 should preserve speech energy ({df_speech_rms:.4}) well above residual noise ({df_noise_rms:.4})"
    );

    // 3. AI Fast (RNNoise): >= 8 dB attenuation & preserves speech
    let mut rnn_denoiser = SpeechDenoiser::new();
    let rnn_stats = AudioDspStats::default();
    let mut rnn_noise_out = noise_only.clone();
    for chunk in rnn_noise_out.chunks_mut(960) {
        rnn_denoiser.process_i16_in_place(chunk, NoiseSuppressionMode::AiFast, Some(&rnn_stats));
    }
    let rnn_noise_rms = rms(&rnn_noise_out[tail..]);
    let rnn_atten_db = 20.0 * (input_noise_rms / rnn_noise_rms.max(1e-9)).log10();
    assert!(
        rnn_stats.rnnoise_frame_count() >= 180 && rnn_atten_db >= 8.0,
        "RNNoise (AI Fast) should attenuate room/fan noise by >= 8 dB (got {rnn_atten_db:.1} dB, frames={})",
        rnn_stats.rnnoise_frame_count()
    );

    let mut rnn_speech_denoiser = SpeechDenoiser::new();
    let mut rnn_speech_out = noisy_speech.clone();
    for chunk in rnn_speech_out.chunks_mut(960) {
        rnn_speech_denoiser.process_i16_in_place(chunk, NoiseSuppressionMode::AiFast, None);
    }
    let rnn_speech_rms = rms(&rnn_speech_out[tail..]);
    assert!(
        rnn_speech_rms > rnn_noise_rms * 3.0 && rnn_speech_rms > 0.04,
        "RNNoise should preserve speech energy ({rnn_speech_rms:.4}) well above residual noise ({rnn_noise_rms:.4})"
    );
}

#[test]
fn e2e_gstreamer_audio_dsp_pipeline_runs_deepfilternet3_default_and_hot_switches() {
    crate::init().expect("GStreamer init");
    let pipeline = gst::Pipeline::with_name("e2e-audio-dsp-test");
    let src = gst::ElementFactory::make("audiotestsrc")
        .property("is-live", true)
        .property_from_str("wave", "pink-noise")
        .property("volume", 0.40f64)
        .property("samplesperbuffer", 960i32)
        .build()
        .expect("audiotestsrc");
    let conv1 = gst::ElementFactory::make("audioconvert").build().unwrap();
    let resamp1 = gst::ElementFactory::make("audioresample").build().unwrap();
    let mono_caps = gst::Caps::builder("audio/x-raw")
        .field("format", "S16LE")
        .field("rate", DSP_SAMPLE_RATE)
        .field("channels", 1i32)
        .build();
    let caps_pre = gst::ElementFactory::make("capsfilter")
        .property("caps", &mono_caps)
        .build()
        .unwrap();
    let caps_post = gst::ElementFactory::make("capsfilter")
        .property("caps", &mono_caps)
        .build()
        .unwrap();
    let enc = gst::ElementFactory::make("opusenc")
        .property("bitrate", 64_000i32)
        .property_from_str("frame-size", "20")
        .build()
        .expect("opusenc");
    let dec = gst::ElementFactory::make("opusdec")
        .build()
        .expect("opusdec");
    let conv2 = gst::ElementFactory::make("audioconvert").build().unwrap();
    let caps_rx = gst::ElementFactory::make("capsfilter")
        .property("caps", &mono_caps)
        .build()
        .unwrap();
    let sink = gst::ElementFactory::make("appsink")
        .property("sync", false)
        .property("max-buffers", 16u32)
        .property("drop", true)
        .build()
        .unwrap()
        .downcast::<gstreamer_app::AppSink>()
        .unwrap();

    let cfg = new_shared_audio_processing(AudioProcessingConfig {
        echo_cancellation: false,
        auto_gain_control: false,
        high_pass_filter: true,
        noise_suppression: NoiseSuppressionMode::Off,
    });
    let stats = Arc::new(AudioDspStats::default());

    pipeline
        .add_many([
            &src,
            &conv1,
            &resamp1,
            &caps_pre,
            &caps_post,
            &enc,
            &dec,
            &conv2,
            &caps_rx,
            sink.upcast_ref(),
        ])
        .unwrap();
    gst::Element::link_many([
        &src,
        &conv1,
        &resamp1,
        &caps_pre,
        &caps_post,
        &enc,
        &dec,
        &conv2,
        &caps_rx,
        sink.upcast_ref(),
    ])
    .unwrap();

    attach_s16le_mono_48k_denoiser_probe(
        &caps_post,
        Arc::clone(&cfg),
        Arc::clone(&stats),
        None,
        false,
    );

    let rx_samples = Arc::new(Mutex::new(Vec::<i16>::new()));
    let rx_cb = Arc::clone(&rx_samples);
    sink.set_callbacks(
        gstreamer_app::AppSinkCallbacks::builder()
            .new_sample(move |appsink| {
                let sample = appsink.pull_sample().map_err(|_| gst::FlowError::Eos)?;
                let buf = sample.buffer().ok_or(gst::FlowError::Error)?;
                let map = buf.map_readable().map_err(|_| gst::FlowError::Error)?;
                if let Ok(mut out) = rx_cb.lock() {
                    for chunk in map.as_slice().as_chunks::<2>().0 {
                        out.push(i16::from_le_bytes(*chunk));
                    }
                }
                Ok(gst::FlowSuccess::Ok)
            })
            .build(),
    );

    pipeline.set_state(gst::State::Playing).unwrap();

    std::thread::sleep(std::time::Duration::from_millis(700));
    let off_pcm = std::mem::take(&mut *rx_samples.lock().unwrap());
    let off_rms = rms(&off_pcm);
    assert!(
        off_pcm.len() > 10_000 && off_rms > 0.04,
        "Phase 1 (Off): expected decoded Opus pink noise RMS > 0.04, got {off_rms:.4} ({} samples)",
        off_pcm.len()
    );

    cfg.write().unwrap().noise_suppression = NoiseSuppressionMode::AiStudio;
    let df_deadline = std::time::Instant::now() + std::time::Duration::from_secs(6);
    while stats.df3_frame_count() < 20 && std::time::Instant::now() < df_deadline {
        std::thread::sleep(std::time::Duration::from_millis(50));
    }
    rx_samples.lock().unwrap().clear();
    let df_sample_deadline = std::time::Instant::now() + std::time::Duration::from_secs(4);
    while (stats.df3_frame_count() < 40 || rx_samples.lock().unwrap().len() < 12_000)
        && std::time::Instant::now() < df_sample_deadline
    {
        std::thread::sleep(std::time::Duration::from_millis(50));
    }
    let df_pcm = std::mem::take(&mut *rx_samples.lock().unwrap());
    let df_rms = rms(&df_pcm);
    let df_atten_db = 20.0 * (off_rms / df_rms.max(1e-9)).log10();
    assert!(
        stats.df3_frame_count() >= 40 && df_atten_db >= 10.0,
        "Phase 2 (AI Studio DeepFilterNet3 E2E): expected >= 10 dB far-end Opus noise attenuation (got {df_atten_db:.1} dB, df3_frames={})",
        stats.df3_frame_count()
    );

    cfg.write().unwrap().noise_suppression = NoiseSuppressionMode::AiFast;
    std::thread::sleep(std::time::Duration::from_millis(900));
    rx_samples.lock().unwrap().clear();
    std::thread::sleep(std::time::Duration::from_millis(900));
    let rnn_pcm = std::mem::take(&mut *rx_samples.lock().unwrap());
    let rnn_rms = rms(&rnn_pcm);
    let rnn_atten_db = 20.0 * (off_rms / rnn_rms.max(1e-9)).log10();
    assert!(
        stats.rnnoise_frame_count() >= 40 && rnn_atten_db >= 5.0,
        "Phase 3 (AI Fast RNNoise E2E): expected >= 5 dB far-end Opus noise attenuation (got {rnn_atten_db:.1} dB, rnnoise_frames={})",
        stats.rnnoise_frame_count()
    );

    let _ = pipeline.set_state(gst::State::Null);

    let ext_stats = Arc::new(AudioDspStats::default());
    let dummy_caps = gst::ElementFactory::make("capsfilter").build().unwrap();
    attach_s16le_mono_48k_denoiser_probe(
        &dummy_caps,
        Arc::clone(&cfg),
        Arc::clone(&ext_stats),
        None,
        is_external_processed_audio_source(Some("EasyEffects Source")),
    );
    assert!(
        ext_stats
            .bypassed_for_external_source
            .load(Ordering::Relaxed)
    );
    assert!(
        build_webrtc_dsp(
            &AudioProcessingConfig::default(),
            Some("probe"),
            is_external_processed_audio_source(Some("EasyEffects Source")),
        )
        .is_none()
    );
}

#[test]
fn soft_limiter_preserves_linear_region_caps_hot_peaks_and_tracks_clipping_telemetry() {
    // Linear below knee (0.80)
    assert!((soft_limit_f32(0.0)).abs() < 1e-6);
    assert!((soft_limit_f32(0.5) - 0.5).abs() < 1e-6);
    assert!((soft_limit_f32(-0.79) - (-0.79)).abs() < 1e-6);
    assert_eq!(soft_limit_f32(f32::NAN), 0.0);

    // Smooth monotonic saturation below ±0.94 ceiling even for extreme overdrive
    let at_full_scale = normalize_s16_for_df3(i16::MAX);
    let at_min_scale = normalize_s16_for_df3(i16::MIN);
    assert!(at_full_scale > 0.85 && at_full_scale < 0.94);
    assert!(at_min_scale < -0.85 && at_min_scale > -0.94);
    assert!(soft_limit_f32(2.5) <= 0.94 && soft_limit_f32(-2.5) >= -0.94);

    // Telemetry accurately distinguishes quiet, limiter-engaged, and clipped mic frames
    let stats = AudioDspStats::default();
    assert!(!stats.is_clipping_recently(3_000));
    stats.record_input_peak_and_clipping(&[0, 10_000, -10_000]);
    assert_eq!(stats.limiter_engaged_count(), 0);
    assert_eq!(stats.clipped_frame_count(), 0);
    assert!(!stats.is_clipping_recently(3_000));

    stats.record_input_peak_and_clipping(&[28_000, -28_000]);
    assert_eq!(stats.limiter_engaged_count(), 1);
    assert_eq!(stats.clipped_frame_count(), 0);

    stats.record_input_peak_and_clipping(&[i16::MAX, -100]);
    assert_eq!(stats.limiter_engaged_count(), 2);
    assert_eq!(stats.clipped_frame_count(), 1);
    assert!(stats.input_peak_level() >= 0.99);
    assert!(stats.is_clipping_recently(3_000));

    // Prewarm loads DF3 model cleanly
    let mut d = SpeechDenoiser::new();
    assert!(!d.has_df3_loaded());
    d.prewarm(NoiseSuppressionMode::AiStudio);
    assert!(d.has_df3_loaded());
}

#[test]
fn webrtcdsp_aec_erle_requires_synchronized_clock_and_base_time() {
    gst::init().unwrap();
    if gst::ElementFactory::find("webrtcdsp").is_none()
        || gst::ElementFactory::find("webrtcechoprobe").is_none()
    {
        return;
    }

    fn measure_erle(shared_clock: bool, rx_sink_sync: bool, echo_delay_chunks: usize) -> f64 {
        let probe_name = format!(
            "conflux-test-aec-{}-{}-{}",
            shared_clock,
            rx_sink_sync,
            std::time::SystemTime::now()
                .duration_since(std::time::UNIX_EPOCH)
                .unwrap()
                .subsec_nanos()
        );
        let caps = gst::Caps::builder("audio/x-raw")
            .field("format", "S16LE")
            .field("layout", "interleaved")
            .field("rate", DSP_SAMPLE_RATE)
            .field("channels", 1i32)
            .build();

        let rx_pipe = gst::Pipeline::new();
        let rx_src = gst::ElementFactory::make("appsrc")
            .property("is-live", true)
            .property("do-timestamp", false)
            .property_from_str("format", "time")
            .property("caps", &caps)
            .build()
            .unwrap()
            .downcast::<gstreamer_app::AppSrc>()
            .unwrap();
        let probe = build_webrtc_echo_probe(&probe_name).unwrap();
        let rx_sink = gst::ElementFactory::make("fakesink")
            .property("sync", rx_sink_sync)
            .build()
            .unwrap();
        rx_pipe
            .add_many([rx_src.upcast_ref(), &probe, &rx_sink])
            .unwrap();
        gst::Element::link_many([rx_src.upcast_ref(), &probe, &rx_sink]).unwrap();

        let mic_pipe = gst::Pipeline::new();
        let mic_src = gst::ElementFactory::make("appsrc")
            .property("is-live", true)
            .property("do-timestamp", false)
            .property_from_str("format", "time")
            .property("caps", &caps)
            .build()
            .unwrap()
            .downcast::<gstreamer_app::AppSrc>()
            .unwrap();
        let dsp = gst::ElementFactory::make("webrtcdsp")
            .property("echo-cancel", true)
            .property("gain-control", false)
            .property("noise-suppression", false)
            .property("high-pass-filter", false)
            .property("probe", &probe_name)
            .build()
            .unwrap();
        let mic_sink = gst::ElementFactory::make("appsink")
            .property("sync", false)
            .build()
            .unwrap()
            .downcast::<gstreamer_app::AppSink>()
            .unwrap();
        mic_pipe
            .add_many([mic_src.upcast_ref(), &dsp, mic_sink.upcast_ref()])
            .unwrap();
        gst::Element::link_many([mic_src.upcast_ref(), &dsp, mic_sink.upcast_ref()]).unwrap();

        if shared_clock {
            let clk = gst::SystemClock::obtain();
            let base = clk.time().unwrap_or(gst::ClockTime::ZERO);
            for p in [&rx_pipe, &mic_pipe] {
                p.use_clock(Some(&clk));
                p.set_start_time(gst::ClockTime::NONE);
                p.set_base_time(base);
            }
            rx_pipe.set_state(gst::State::Playing).unwrap();
            mic_pipe.set_state(gst::State::Playing).unwrap();
        } else {
            // Simulate current Conflux: rx pipeline starts first, mic starts 150ms later with
            // independent pipeline base_time.
            rx_pipe.set_state(gst::State::Playing).unwrap();
            std::thread::sleep(std::time::Duration::from_millis(150));
            mic_pipe.set_state(gst::State::Playing).unwrap();
        }

        const CHUNK: usize = 960; // 20ms @ 48kHz
        let mut ring: Vec<Vec<i16>> = (0..echo_delay_chunks).map(|_| vec![0i16; CHUNK]).collect();
        let mut in_sq = 0.0f64;
        let mut out_sq = 0.0f64;
        let mut count_samples = 0usize;

        for idx in 0..90usize {
            // Speech-like broadband pseudo-random + multi-formant far-end signal
            let mut far = Vec::with_capacity(CHUNK);
            for i in 0..CHUNK {
                let n = (idx * CHUNK + i) as u64;
                let t = n as f64 / 48_000.0;
                // Deterministic LCG broadband texture + voiced speech formants
                let hash = ((n
                    .wrapping_mul(6364136223846793005)
                    .wrapping_add(1442695040888963407)
                    >> 33) as f64)
                    / (u32::MAX as f64 / 2.0)
                    - 1.0;
                let env = 0.55 + 0.45 * (2.0 * std::f64::consts::PI * 3.5 * t).sin();
                let voiced = 0.35 * (2.0 * std::f64::consts::PI * 185.0 * t).sin()
                    + 0.25 * (2.0 * std::f64::consts::PI * 410.0 * t).sin()
                    + 0.20 * (2.0 * std::f64::consts::PI * 730.0 * t).sin()
                    + 0.25 * hash;
                far.push((voiced * env * 18_000.0).clamp(-32_000.0, 32_000.0) as i16);
            }
            ring.push(far.clone());
            let delayed = ring.remove(0);
            let mic_samples: Vec<i16> = delayed
                .iter()
                .map(|&s| ((s as f32) * 0.65) as i16)
                .collect();

            let mut far_bytes = Vec::with_capacity(CHUNK * 2);
            for s in &far {
                far_bytes.extend_from_slice(&s.to_le_bytes());
            }
            let mut mic_bytes = Vec::with_capacity(CHUNK * 2);
            for s in &mic_samples {
                mic_bytes.extend_from_slice(&s.to_le_bytes());
            }

            let pts = gst::ClockTime::from_mseconds((idx as u64) * 20);
            let mut b1 = gst::Buffer::from_slice(far_bytes);
            {
                let bm = b1.get_mut().unwrap();
                bm.set_pts(pts);
                bm.set_duration(gst::ClockTime::from_mseconds(20));
            }
            let _ = rx_src.push_buffer(b1);

            let mut b2 = gst::Buffer::from_slice(mic_bytes);
            {
                let bm = b2.get_mut().unwrap();
                bm.set_pts(pts);
                bm.set_duration(gst::ClockTime::from_mseconds(20));
            }
            let _ = mic_src.push_buffer(b2);

            std::thread::sleep(std::time::Duration::from_millis(20));
            while let Some(sample) = mic_sink.try_pull_sample(gst::ClockTime::ZERO) {
                if idx >= 45
                    && let Some(buf) = sample.buffer()
                    && let Ok(map) = buf.map_readable()
                {
                    for &[lo, hi] in map.as_slice().as_chunks::<2>().0 {
                        let v = i16::from_le_bytes([lo, hi]) as f64;
                        out_sq += v * v;
                        count_samples += 1;
                    }
                    for &s in &mic_samples {
                        let v = s as f64;
                        in_sq += v * v;
                    }
                }
            }
        }

        let _ = rx_pipe.set_state(gst::State::Null);
        let _ = mic_pipe.set_state(gst::State::Null);
        let in_rms = (in_sq / count_samples.max(1) as f64).sqrt();
        let out_rms = (out_sq / count_samples.max(1) as f64).sqrt();
        let erle = 20.0 * (in_rms.max(1.0) / out_rms.max(1.0)).log10();
        eprintln!(
            "AEC ERLE test: shared_clock={shared_clock} rx_sink_sync={rx_sink_sync} delay_ms={} in_rms={in_rms:.1} out_rms={out_rms:.1} ERLE={erle:.1} dB",
            echo_delay_chunks * 20
        );
        erle
    }

    let erle_shared_sync = measure_erle(true, true, 2);
    let erle_shared_sync_80ms = measure_erle(true, true, 4);
    assert!(
        erle_shared_sync >= 15.0,
        "Expected >=15 dB AEC ERLE with shared clock + sync=true at 40ms, got {erle_shared_sync:.1} dB"
    );
    assert!(
        erle_shared_sync_80ms >= 10.0,
        "Expected >=10 dB AEC ERLE with shared clock + sync=true at 80ms, got {erle_shared_sync_80ms:.1} dB"
    );
}
