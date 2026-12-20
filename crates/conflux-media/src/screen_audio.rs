//! System / desktop audio capture and post-DSP additive PCM mixer for screen-share audio.
//!
//! Two transport strategies are supported across Conflux's 5 conferencing protocols:
//! - **Dedicated WebRTC audio track** (BBB 4.0 LiveKit, Standalone LiveKit, BBB 3.0 SFU):
//!   uses [`crate::webrtc_media::WebRtcScreenAudioSender`] to publish a separate 48 kHz Opus
//!   screen-audio track alongside screen video.
//! - **Post-DSP, post-mic-mute PCM mix into main audio** (Cisco Meeting Server Web Bridge 3,
//!   Skype for Business 2019 SDES-SRTP): uses [`ScreenAudioCapture`] feeding a
//!   [`ScreenAudioMixer`] attached right before the encoder (`opusenc` / `avenc_g722`).
//!   Because mixing happens *after* DeepFilterNet3/RNNoise and *after* microphone mute,
//!   shared desktop audio (videos, music, system demos) is never suppressed as non-speech
//!   noise and continues streaming cleanly even when the presenter mutes their microphone.

use crate::audio_dsp::DSP_SAMPLE_RATE;
use crate::error::{MediaError, Result};
use crate::platform;
use gstreamer as gst;
use gstreamer::prelude::*;
use gstreamer_app as gst_app;
use std::collections::VecDeque;
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::sync::{Arc, Mutex};
use tracing::{info, warn};

/// Bounded ring buffer capacity (~120 ms at 48 kHz mono S16LE) to keep screen-audio latency low
/// even if desktop audio and microphone capture clocks drift slightly.
const MAX_RING_SAMPLES: usize = (DSP_SAMPLE_RATE as usize) * 120 / 1000;

struct ScreenAudioMixerInner {
    active: AtomicBool,
    ring: Mutex<VecDeque<i16>>,
    pushed_chunks: AtomicU64,
    mixed_chunks: AtomicU64,
}

/// Lock-light, bounded 48 kHz mono S16LE additive mixer shared between [`ScreenAudioCapture`]
/// (producer) and an outbound audio pipeline (`WebRtcMicSender` or `SrtpAudioTransport`).
#[derive(Clone)]
pub struct ScreenAudioMixer {
    inner: Arc<ScreenAudioMixerInner>,
}

impl Default for ScreenAudioMixer {
    fn default() -> Self {
        Self::new()
    }
}

impl ScreenAudioMixer {
    pub fn new() -> Self {
        Self {
            inner: Arc::new(ScreenAudioMixerInner {
                active: AtomicBool::new(false),
                ring: Mutex::new(VecDeque::with_capacity(MAX_RING_SAMPLES)),
                pushed_chunks: AtomicU64::new(0),
                mixed_chunks: AtomicU64::new(0),
            }),
        }
    }

    /// Activates or deactivates screen-audio mixing. Deactivating immediately flushes buffered audio.
    pub fn set_active(&self, active: bool) {
        self.inner.active.store(active, Ordering::SeqCst);
        if !active && let Ok(mut ring) = self.inner.ring.lock() {
            ring.clear();
        }
    }

    /// Returns `true` when screen-audio capture is active and unmuted.
    pub fn is_active(&self) -> bool {
        self.inner.active.load(Ordering::Relaxed)
    }

    /// Appends 48 kHz mono S16LE samples from desktop capture into the bounded ring buffer.
    pub fn push_s16le_48k(&self, bytes: &[u8]) {
        if !self.is_active() || bytes.len() < 2 {
            return;
        }
        if let Ok(mut ring) = self.inner.ring.lock() {
            let (chunks, _) = bytes.as_chunks::<2>();
            for c in chunks {
                ring.push_back(i16::from_le_bytes(*c));
            }
            if ring.len() > MAX_RING_SAMPLES {
                let overflow = ring.len() - MAX_RING_SAMPLES;
                ring.drain(..overflow);
            }
            self.inner.pushed_chunks.fetch_add(1, Ordering::Relaxed);
        }
    }

    /// Mixes queued 48 kHz mono S16LE screen-audio samples into `dst` using saturating addition.
    ///
    /// When `zero_mic_first` is `true` (microphone is muted), the existing microphone samples in
    /// `dst` are silenced first so only shared desktop audio is encoded and transmitted.
    ///
    /// Returns `true` if screen audio is active (and `dst` was processed).
    pub fn mix_into_s16le_48k(&self, dst: &mut [u8], zero_mic_first: bool) -> bool {
        if !self.is_active() {
            if zero_mic_first {
                dst.fill(0);
            }
            return false;
        }

        let (chunks, _) = dst.as_chunks_mut::<2>();
        if chunks.is_empty() {
            return true;
        }

        let mut popped_any = false;
        if let Ok(mut ring) = self.inner.ring.lock() {
            for slot in chunks.iter_mut() {
                let base = if zero_mic_first {
                    0i32
                } else {
                    i32::from(i16::from_le_bytes(*slot))
                };
                let screen = match ring.pop_front() {
                    Some(s) => {
                        popped_any = true;
                        i32::from(s)
                    }
                    None => 0,
                };
                let mixed = (base + screen).clamp(i32::from(i16::MIN), i32::from(i16::MAX)) as i16;
                *slot = mixed.to_le_bytes();
            }
        } else if zero_mic_first {
            dst.fill(0);
        }

        if popped_any {
            self.inner.mixed_chunks.fetch_add(1, Ordering::Relaxed);
        }
        true
    }

    /// Number of captured desktop audio buffers pushed into this mixer.
    pub fn pushed_chunk_count(&self) -> u64 {
        self.inner.pushed_chunks.load(Ordering::Relaxed)
    }

    /// Number of outbound encoder frames that received non-empty screen audio samples.
    pub fn mixed_chunk_count(&self) -> u64 {
        self.inner.mixed_chunks.load(Ordering::Relaxed)
    }
}

/// Live GStreamer desktop-audio capture pipeline feeding a [`ScreenAudioMixer`].
pub struct ScreenAudioCapture {
    pipeline: gst::Pipeline,
    mixer: ScreenAudioMixer,
    muted: Arc<AtomicBool>,
    captured_chunks: Arc<AtomicU64>,
}

impl ScreenAudioCapture {
    /// Starts capturing desktop / system audio (PipeWire monitor on Linux, WASAPI2 loopback on
    /// Windows, or 523.25 Hz test tone under `CONFLUX_FAKE_MEDIA=1`) and feeds `mixer`.
    pub fn start(mixer: ScreenAudioMixer) -> Result<Self> {
        let pipeline = gst::Pipeline::with_name("conflux-screen-audio-capture");
        let start_guard =
            crate::pipeline::PipelineStartGuard::new(&pipeline, "conflux-screen-audio-capture");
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
            .field("channels", 1i32)
            .build();
        let capsfilter = gst::ElementFactory::make("capsfilter")
            .property("caps", &caps)
            .build()
            .map_err(|_| MediaError::MissingElement("capsfilter".into()))?;
        let sink = gst::ElementFactory::make("appsink")
            .property("sync", false)
            .property("max-buffers", 8u32)
            .property("drop", true)
            .build()
            .map_err(|_| MediaError::MissingElement("appsink".into()))?
            .downcast::<gst_app::AppSink>()
            .map_err(|_| MediaError::Pipeline("screen audio sink is not AppSink".into()))?;

        pipeline
            .add_many([&src, &conv, &resample, &capsfilter, sink.upcast_ref()])
            .map_err(|e| MediaError::Pipeline(e.to_string()))?;
        gst::Element::link_many([&src, &conv, &resample, &capsfilter, sink.upcast_ref()])
            .map_err(|e| MediaError::Pipeline(format!("screen audio capture link failed: {e}")))?;

        let muted = Arc::new(AtomicBool::new(false));
        let muted_cb = Arc::clone(&muted);
        let captured_chunks = Arc::new(AtomicU64::new(0));
        let chunks_cb = Arc::clone(&captured_chunks);
        let mixer_cb = mixer.clone();

        sink.set_callbacks(
            gst_app::AppSinkCallbacks::builder()
                .new_sample(move |appsink| {
                    let sample = appsink.pull_sample().map_err(|_| gst::FlowError::Eos)?;
                    if muted_cb.load(Ordering::Relaxed) {
                        return Ok(gst::FlowSuccess::Ok);
                    }
                    let buf = sample.buffer().ok_or(gst::FlowError::Error)?;
                    let map = buf.map_readable().map_err(|_| gst::FlowError::Error)?;
                    mixer_cb.push_s16le_48k(map.as_slice());
                    chunks_cb.fetch_add(1, Ordering::Relaxed);
                    Ok(gst::FlowSuccess::Ok)
                })
                .build(),
        );

        mixer.set_active(true);
        if let Err(err) = pipeline.set_state(gst::State::Playing) {
            mixer.set_active(false);
            warn!("Screen audio capture pipeline failed to enter Playing: {err}");
            return Err(MediaError::Pipeline(format!(
                "screen audio capture start failed: {err}"
            )));
        }
        start_guard.disarm();

        info!("Desktop screen-share audio capture started (48 kHz S16LE -> post-DSP mixer)");
        Ok(Self {
            pipeline,
            mixer,
            muted,
            captured_chunks,
        })
    }

    /// Mutes or unmutes shared desktop audio without restarting the capture pipeline.
    pub fn set_muted(&self, muted: bool) {
        self.muted.store(muted, Ordering::SeqCst);
        self.mixer.set_active(!muted);
    }

    pub fn is_muted(&self) -> bool {
        self.muted.load(Ordering::Relaxed)
    }

    pub fn captured_chunk_count(&self) -> u64 {
        self.captured_chunks.load(Ordering::Relaxed)
    }
}

impl Drop for ScreenAudioCapture {
    fn drop(&mut self) {
        self.mixer.set_active(false);
        let _ = self.pipeline.set_state(gst::State::Null);
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::audio_dsp::{
        AudioProcessingConfig, NoiseSuppressionMode, new_shared_audio_processing,
    };
    use crate::srtp_transport::{SrtpAudioTransport, SrtpEndpointConfig};
    use crate::webrtc::WebRtcMediaKind;
    use crate::webrtc_media::WebRtcMicSender;
    use std::time::Duration;

    #[test]
    fn screen_audio_mixer_saturates_and_zeros_mic_when_muted() {
        let mixer = ScreenAudioMixer::new();
        mixer.set_active(true);

        // Push 4 screen samples: [25_000, -25_000, 1000, -500]
        let mut screen_bytes = Vec::new();
        for s in [25_000i16, -25_000i16, 1_000i16, -500i16] {
            screen_bytes.extend_from_slice(&s.to_le_bytes());
        }
        mixer.push_s16le_48k(&screen_bytes);

        // 1. Unmuted mic: saturating add (20_000 + 25_000 -> i16::MAX, -20_000 - 25_000 -> i16::MIN)
        let mut mic_buf = Vec::new();
        for s in [20_000i16, -20_000i16, 2_000i16, 1_000i16] {
            mic_buf.extend_from_slice(&s.to_le_bytes());
        }
        assert!(mixer.mix_into_s16le_48k(&mut mic_buf, false));
        let mixed: Vec<i16> = mic_buf
            .as_chunks::<2>()
            .0
            .iter()
            .map(|c| i16::from_le_bytes(*c))
            .collect();
        assert_eq!(mixed, vec![i16::MAX, i16::MIN, 3_000, 500]);

        // 2. Muted mic (`zero_mic_first = true`): mic voice silenced, pure screen audio survives!
        mixer.push_s16le_48k(&screen_bytes);
        let mut muted_buf = Vec::new();
        for s in [15_000i16, -15_000i16, 9_999i16, -8_888i16] {
            muted_buf.extend_from_slice(&s.to_le_bytes());
        }
        assert!(mixer.mix_into_s16le_48k(&mut muted_buf, true));
        let only_screen: Vec<i16> = muted_buf
            .as_chunks::<2>()
            .0
            .iter()
            .map(|c| i16::from_le_bytes(*c))
            .collect();
        assert_eq!(only_screen, vec![25_000, -25_000, 1_000, -500]);
        assert!(mixer.mixed_chunk_count() >= 2);

        // 3. Deactivating flushes buffered samples
        mixer.set_active(false);
        assert!(!mixer.mix_into_s16le_48k(&mut muted_buf, true));
        assert!(muted_buf.iter().all(|&b| b == 0));
    }

    #[test]
    fn screen_audio_mixer_injects_into_webrtc_mic_even_when_mic_muted() {
        crate::init().expect("GStreamer init");
        // Ensure deterministic fake media sources
        // SAFETY: unit tests run with --test-threads=1 in this workspace
        unsafe {
            std::env::set_var("CONFLUX_FAKE_MEDIA", "1");
        }
        let (tx, mut rx) = tokio::sync::mpsc::channel(256);
        let dsp = new_shared_audio_processing(AudioProcessingConfig {
            echo_cancellation: false,
            auto_gain_control: false,
            high_pass_filter: false,
            noise_suppression: NoiseSuppressionMode::Off,
        });
        // Start microphone MUTED
        let mic = WebRtcMicSender::start_with_dsp(tx, None, true, dsp, None)
            .expect("WebRtcMicSender start");
        assert!(mic.is_muted());

        // While mic is muted and screen audio is OFF, zero packets should be sent
        std::thread::sleep(Duration::from_millis(250));
        assert_eq!(
            mic.sent_packet_count(),
            0,
            "Muted mic without screen audio must not send Opus packets"
        );

        // Now attach ScreenAudioCapture (emits 523.25 Hz C5 sine tone) while mic stays MUTED!
        let cap =
            ScreenAudioCapture::start(mic.screen_audio_mixer()).expect("ScreenAudioCapture start");
        std::thread::sleep(Duration::from_millis(600));
        assert!(
            cap.captured_chunk_count() >= 5,
            "ScreenAudioCapture should capture chunks, got {}",
            cap.captured_chunk_count()
        );
        assert!(
            mic.sent_packet_count() >= 10,
            "Muted WebRtcMicSender with active ScreenAudioMixer must transmit Opus packets, got {}",
            mic.sent_packet_count()
        );
        assert_eq!(
            mic.local_mic_level(),
            0.0,
            "Screen audio must not falsely light up the muted mic level meter"
        );

        let mut received = 0usize;
        while let Ok(sample) = rx.try_recv() {
            assert_eq!(sample.kind, WebRtcMediaKind::Audio);
            assert!(!sample.data.is_empty());
            received += 1;
        }
        assert!(
            received >= 10,
            "Expected >=10 outbound Opus screen-audio packets, got {received}"
        );

        // Muting screen audio mid-share immediately stops transmission while mic remains muted
        cap.set_muted(true);
        std::thread::sleep(Duration::from_millis(120));
        let count_after_mute = mic.sent_packet_count();
        std::thread::sleep(Duration::from_millis(250));
        assert_eq!(
            mic.sent_packet_count(),
            count_after_mute,
            "Muting screen audio while mic is muted must stop outbound Opus packets"
        );
        drop(cap);
        drop(mic);
    }

    #[test]
    fn screen_audio_mixer_injects_into_sfb_srtp_even_when_mic_muted() {
        crate::init().expect("GStreamer init");
        // SAFETY: unit tests run with --test-threads=1 in this workspace
        unsafe {
            std::env::set_var("CONFLUX_FAKE_MEDIA", "1");
        }
        let key = [0x5Au8; 30];
        let port = {
            let s = std::net::UdpSocket::bind("127.0.0.1:0").expect("bind ephemeral UDP port");
            s.local_addr().unwrap().port()
        };
        let cfg = SrtpEndpointConfig {
            local_bind_port: port,
            remote_host: "127.0.0.1".into(),
            remote_port: port,
            local_key: key,
            remote_key: key,
        };
        let mut transport = SrtpAudioTransport::new(&cfg, true).expect("SrtpAudioTransport");
        transport.start().expect("start SRTP loopback");
        // Mute microphone completely
        transport.set_muted(true);
        std::thread::sleep(Duration::from_millis(350));
        let muted_peak = transport.rx_last_peak_abs();
        assert!(
            muted_peak < 100,
            "Muted SRTP audio without screen audio should be near-silent, got peak={muted_peak}"
        );

        // Start desktop screen-share audio while mic stays muted!
        let cap = ScreenAudioCapture::start(transport.screen_audio_mixer())
            .expect("ScreenAudioCapture start");
        let mut active_peak = 0u32;
        for _ in 0..20 {
            std::thread::sleep(Duration::from_millis(50));
            active_peak = active_peak.max(transport.rx_last_peak_abs());
            if active_peak > 2_000 {
                break;
            }
        }
        assert!(
            active_peak > 2_000,
            "Decrypted G.722 SRTP loopback must carry strong screen-share audio even with mic muted (peak={active_peak})"
        );
        drop(cap);
        transport.stop();
    }
}
