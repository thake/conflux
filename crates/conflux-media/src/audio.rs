use crate::error::{MediaError, Result};
use gstreamer as gst;
use gstreamer::prelude::*;
use tracing::info;

/// Manages a GStreamer audio capture pipeline with live mute control.
///
/// Captures from PipeWire (`pipewiresrc`) with fallback to `autoaudiosrc`,
/// ready to feed an SRTP/MS-ICE2 RTP payloader once connected to an SfB A/V MCU.
pub struct AudioPipeline {
    pipeline: gst::Pipeline,
    volume: gst::Element,
    muted: bool,
}

impl AudioPipeline {
    pub fn new() -> Result<Self> {
        let pipeline = gst::Pipeline::with_name("sfb-audio-capture");
        crate::pipeline::install_bus_drain_handler(&pipeline, "sfb-audio-capture");

        let src = crate::platform::make_audio_source(None)?;

        let convert = gst::ElementFactory::make("audioconvert")
            .build()
            .map_err(|_| MediaError::MissingElement("audioconvert".into()))?;
        let resample = gst::ElementFactory::make("audioresample")
            .build()
            .map_err(|_| MediaError::MissingElement("audioresample".into()))?;
        let volume = gst::ElementFactory::make("volume")
            .name("mic-volume")
            .property("mute", true)
            .build()
            .map_err(|_| MediaError::MissingElement("volume".into()))?;
        let sink = gst::ElementFactory::make("fakesink")
            .property("sync", false)
            .build()
            .map_err(|_| MediaError::MissingElement("fakesink".into()))?;

        pipeline
            .add_many([&src, &convert, &resample, &volume, &sink])
            .map_err(|e| MediaError::Pipeline(e.to_string()))?;
        gst::Element::link_many([&src, &convert, &resample, &volume, &sink])
            .map_err(|e| MediaError::Pipeline(e.to_string()))?;

        Ok(Self {
            pipeline,
            volume,
            muted: true,
        })
    }

    pub fn start(&self) -> Result<()> {
        self.pipeline
            .set_state(gst::State::Playing)
            .map_err(|e| MediaError::StateChange(e.to_string()))?;
        info!("Audio capture pipeline started (muted={})", self.muted);
        Ok(())
    }

    pub fn set_muted(&mut self, muted: bool) {
        self.muted = muted;
        self.volume.set_property("mute", muted);
        info!(muted, "Microphone mute state updated");
    }

    pub fn is_muted(&self) -> bool {
        self.muted
    }

    pub fn stop(&self) {
        let _ = self.pipeline.set_state(gst::State::Null);
    }
}

impl Drop for AudioPipeline {
    fn drop(&mut self) {
        self.stop();
    }
}

/// Lightweight local microphone RMS level monitor for the Pre-Join Green Room
/// and Devices popover. Never transmits audio over the network.
pub struct MicLevelMonitor {
    pipeline: gst::Pipeline,
    level_bits: std::sync::Arc<std::sync::atomic::AtomicU32>,
}

impl MicLevelMonitor {
    pub fn new(mic_target: Option<&str>) -> Result<Self> {
        Self::new_with_dsp(
            mic_target,
            crate::audio_dsp::new_shared_audio_processing(
                crate::audio_dsp::AudioProcessingConfig::default(),
            ),
        )
    }

    pub fn new_with_dsp(
        mic_target: Option<&str>,
        audio_dsp: crate::audio_dsp::SharedAudioProcessing,
    ) -> Result<Self> {
        let pipeline = gst::Pipeline::with_name("sfb-mic-level-monitor");
        let start_guard =
            crate::pipeline::PipelineStartGuard::new(&pipeline, "sfb-mic-level-monitor");
        let src = crate::platform::make_audio_source(mic_target)?;
        let convert = gst::ElementFactory::make("audioconvert")
            .build()
            .map_err(|_| MediaError::MissingElement("audioconvert".into()))?;
        let resample = gst::ElementFactory::make("audioresample")
            .build()
            .map_err(|_| MediaError::MissingElement("audioresample".into()))?;
        let capsfilter = gst::ElementFactory::make("capsfilter")
            .property(
                "caps",
                gst::Caps::builder("audio/x-raw")
                    .field("format", "S16LE")
                    .field("channels", 1i32)
                    .field("rate", crate::audio_dsp::DSP_SAMPLE_RATE)
                    .build(),
            )
            .build()
            .map_err(|_| MediaError::MissingElement("capsfilter".into()))?;
        let sink = gst::ElementFactory::make("fakesink")
            .property("sync", false)
            .build()
            .map_err(|_| MediaError::MissingElement("fakesink".into()))?;

        pipeline
            .add_many([&src, &convert, &resample, &capsfilter, &sink])
            .map_err(|e| MediaError::Pipeline(e.to_string()))?;
        gst::Element::link_many([&src, &convert, &resample, &capsfilter, &sink])
            .map_err(|e| MediaError::Pipeline(e.to_string()))?;

        let stats = std::sync::Arc::new(crate::audio_dsp::AudioDspStats::default());
        let skip_external = crate::audio_dsp::is_external_processed_audio_source(mic_target);
        crate::audio_dsp::attach_s16le_mono_48k_denoiser_probe(
            &capsfilter,
            audio_dsp,
            stats,
            None,
            skip_external,
        );

        let level_bits = std::sync::Arc::new(std::sync::atomic::AtomicU32::new(0));
        let slot = std::sync::Arc::clone(&level_bits);
        if let Some(pad) = sink.static_pad("sink") {
            pad.add_probe(gst::PadProbeType::BUFFER, move |_, info| {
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
                        slot.store(norm.to_bits(), std::sync::atomic::Ordering::Relaxed);
                    }
                }
                gst::PadProbeReturn::Ok
            });
        }

        pipeline
            .set_state(gst::State::Playing)
            .map_err(|e| MediaError::StateChange(e.to_string()))?;
        start_guard.disarm();
        Ok(Self {
            pipeline,
            level_bits,
        })
    }

    /// Normalized microphone input level in `0.0..=1.0`.
    pub fn level(&self) -> f64 {
        f64::from(f32::from_bits(
            self.level_bits.load(std::sync::atomic::Ordering::Relaxed),
        ))
    }
}

impl Drop for MicLevelMonitor {
    fn drop(&mut self) {
        let _ = self.pipeline.set_state(gst::State::Null);
    }
}

/// Plays a short non-blocking sine chime on the chosen speaker (for speaker testing or notifications).
/// Rate-limited to at most one concurrent/150 ms chime so rapid meeting events never spawn unbounded
/// OS threads or PipeWire connections.
pub fn play_chime(speaker_target: Option<&str>, freq_hz: f64, duration_ms: u64, volume: f64) {
    static LAST_CHIME_MS: std::sync::atomic::AtomicU64 = std::sync::atomic::AtomicU64::new(0);
    let now_ms = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map(|d| d.as_millis() as u64)
        .unwrap_or(0);
    let prev = LAST_CHIME_MS.load(std::sync::atomic::Ordering::Relaxed);
    if now_ms.saturating_sub(prev) < 150 {
        return;
    }
    LAST_CHIME_MS.store(now_ms, std::sync::atomic::Ordering::Relaxed);

    let target = speaker_target.map(ToOwned::to_owned);
    std::thread::spawn(move || {
        let pipeline = gst::Pipeline::new();
        let guard = crate::pipeline::PipelineStartGuard::new(&pipeline, "conflux-chime");
        let Ok(src) = gst::ElementFactory::make("audiotestsrc")
            .property_from_str("wave", "sine")
            .property("freq", freq_hz)
            .property("volume", volume)
            .build()
        else {
            return;
        };
        let Ok(conv) = gst::ElementFactory::make("audioconvert").build() else {
            return;
        };
        let Ok(resamp) = gst::ElementFactory::make("audioresample").build() else {
            return;
        };
        let Ok(sink) = crate::platform::make_audio_sink(target.as_deref(), true) else {
            return;
        };
        if pipeline.add_many([&src, &conv, &resamp, &sink]).is_err() {
            return;
        }
        if gst::Element::link_many([&src, &conv, &resamp, &sink]).is_err() {
            return;
        }
        if pipeline.set_state(gst::State::Playing).is_ok() {
            std::thread::sleep(std::time::Duration::from_millis(duration_ms));
        }
        drop(guard);
    });
}

/// Distinct pleasant audio cues for configurable meeting notifications.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum NotificationSound {
    Chat,
    ParticipantJoined,
    ParticipantLeft,
    HandRaised,
    LobbyAdmitted,
    ConnectionAlert,
}

/// Plays a short pleasant test chime on the selected speaker.
pub fn play_test_chime(speaker_target: Option<&str>) {
    play_chime(speaker_target, 587.33, 260, 0.20);
}

/// Plays a subtle notification chime (e.g. lobby admission or unfocused chat message).
pub fn play_notification_chime(speaker_target: Option<&str>) {
    play_chime(speaker_target, 783.99, 160, 0.12);
}

/// Plays a distinct non-intrusive audio cue for a specific meeting notification event.
pub fn play_sound_cue(speaker_target: Option<&str>, cue: NotificationSound) {
    let (freq, ms, vol) = match cue {
        NotificationSound::Chat => (783.99, 130, 0.12), // G5 crisp pop
        NotificationSound::ParticipantJoined => (659.25, 150, 0.11), // E5 gentle rise
        NotificationSound::ParticipantLeft => (440.00, 140, 0.10), // A4 soft fall
        NotificationSound::HandRaised => (880.00, 170, 0.13), // A5 clear bell
        NotificationSound::LobbyAdmitted => (740.00, 210, 0.15), // F#5 welcome chime
        NotificationSound::ConnectionAlert => (392.00, 220, 0.14), // G4 low alert
    };
    play_chime(speaker_target, freq, ms, vol);
}
