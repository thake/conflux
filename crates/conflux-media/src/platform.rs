//! Cross-platform GStreamer audio, camera, and screen-capture source/sink selectors.
//!
//! - **Linux:** PipeWire (`pipewiresrc`/`pipewiresink`), V4L2 (`v4l2src`), Wayland Portal ScreenCast
//! - **macOS:** CoreAudio (`osxaudiosrc`/`osxaudiosink`), AVFoundation (`avfvideosrc`)
//! - **Windows:** WASAPI2 (`wasapi2src`/`wasapi2sink`), MediaFoundation (`mfvideosrc`), Direct3D11 (`d3d11screencapturesrc`)

use crate::error::{MediaError, Result};
use gstreamer as gst;

/// Returns `true` when `CONFLUX_FAKE_MEDIA=1` is set in the environment, replacing physical
/// microphones, speakers, and webcams with live GStreamer synthetic test sources (`audiotestsrc`,
/// `videotestsrc`) and a silent `fakesink` for headless E2E stream testing.
pub fn fake_media_enabled() -> bool {
    std::env::var("CONFLUX_FAKE_MEDIA").ok().as_deref() == Some("1")
}

/// Creates the platform-appropriate microphone audio capture element.
pub fn make_audio_source(device: Option<&str>) -> Result<gst::Element> {
    if fake_media_enabled() {
        use gstreamer::prelude::*;
        // Build a live 48 kHz mono synthetic speech-formant source (155–180 Hz fundamental +
        // harmonics + 3.5 Hz syllabic envelope). Unlike a pure steady 440 Hz sine wave (which
        // DeepFilterNet3/RNNoise and AEC3 legitimately suppress as hum/echo), voiced formants
        // pass naturally through the full live AI Studio (DeepFilterNet3) + webrtcdsp chain!
        let bin = gst::Bin::with_name("conflux-fake-speech-src");
        let src = gst::ElementFactory::make("audiotestsrc")
            .property("is-live", true)
            .property("samplesperbuffer", 960i32)
            .build()
            .map_err(|_| MediaError::MissingElement("audiotestsrc".into()))?;
        let caps = gst::Caps::builder("audio/x-raw")
            .field("format", "S16LE")
            .field("rate", 48_000i32)
            .field("channels", 1i32)
            .build();
        let capsfilter = gst::ElementFactory::make("capsfilter")
            .property("caps", &caps)
            .build()
            .map_err(|_| MediaError::MissingElement("capsfilter".into()))?;
        bin.add_many([&src, &capsfilter])
            .map_err(|e| MediaError::Pipeline(e.to_string()))?;
        src.link(&capsfilter)
            .map_err(|e| MediaError::Pipeline(e.to_string()))?;

        let sample_idx = std::sync::Arc::new(std::sync::atomic::AtomicU64::new(0));
        if let Some(pad) = capsfilter.static_pad("src") {
            let idx_ref = std::sync::Arc::clone(&sample_idx);
            pad.add_probe(gst::PadProbeType::BUFFER, move |_, info| {
                if let Some(gst::PadProbeData::Buffer(buf)) = &mut info.data {
                    let writable = buf.make_mut();
                    if let Ok(mut map) = writable.map_writable() {
                        let raw = map.as_mut_slice();
                        let count = raw.len() / 2;
                        let start =
                            idx_ref.fetch_add(count as u64, std::sync::atomic::Ordering::Relaxed);
                        for (i, dst) in raw.as_chunks_mut::<2>().0.iter_mut().enumerate() {
                            let t = (start + i as u64) as f64 / 48_000.0;
                            let env = (0.5 + 0.5 * (2.0 * std::f64::consts::PI * 3.5 * t).sin())
                                .powf(0.5);
                            let f0 = 155.0 + 25.0 * (2.0 * std::f64::consts::PI * 1.3 * t).sin();
                            let s = 0.50 * (2.0 * std::f64::consts::PI * f0 * t).sin()
                                + 0.30 * (2.0 * std::f64::consts::PI * (f0 * 2.0) * t).sin()
                                + 0.18 * (2.0 * std::f64::consts::PI * (f0 * 3.0) * t).sin()
                                + 0.12 * (2.0 * std::f64::consts::PI * (f0 * 5.0) * t).sin();
                            let sample = (s * env * 0.42 * 32767.0).clamp(-32768.0, 32767.0) as i16;
                            *dst = sample.to_le_bytes();
                        }
                    }
                }
                gst::PadProbeReturn::Ok
            });
            let ghost = gst::GhostPad::with_target(&pad)
                .map_err(|e| MediaError::Pipeline(format!("fake speech ghost pad: {e}")))?;
            bin.add_pad(&ghost)
                .map_err(|e| MediaError::Pipeline(e.to_string()))?;
        }
        return Ok(bin.upcast());
    }
    #[cfg(target_os = "linux")]
    {
        if let Some(dev) = device {
            gst::ElementFactory::make("pipewiresrc")
                .property("target-object", dev)
                .build()
                .or_else(|_| gst::ElementFactory::make("autoaudiosrc").build())
                .map_err(|_| MediaError::MissingElement("pipewiresrc / autoaudiosrc".into()))
        } else {
            // Use autoaudiosrc by default on Linux: untargeted pipewiresrc can bind to a camera node!
            gst::ElementFactory::make("autoaudiosrc")
                .build()
                .or_else(|_| gst::ElementFactory::make("pipewiresrc").build())
                .map_err(|_| MediaError::MissingElement("autoaudiosrc / pipewiresrc".into()))
        }
    }
    #[cfg(target_os = "macos")]
    {
        if let Some(dev) = device {
            if let Ok(id) = dev.parse::<i32>() {
                if let Ok(el) = gst::ElementFactory::make("osxaudiosrc")
                    .property("device", id)
                    .build()
                {
                    return Ok(el);
                }
            }
        }
        gst::ElementFactory::make("osxaudiosrc")
            .build()
            .or_else(|_| gst::ElementFactory::make("autoaudiosrc").build())
            .map_err(|_| MediaError::MissingElement("osxaudiosrc / autoaudiosrc".into()))
    }
    #[cfg(target_os = "windows")]
    {
        if let Some(dev) = device {
            if let Ok(el) = gst::ElementFactory::make("wasapi2src")
                .property("device", dev)
                .build()
            {
                return Ok(el);
            }
        }
        gst::ElementFactory::make("wasapi2src")
            .build()
            .or_else(|_| gst::ElementFactory::make("autoaudiosrc").build())
            .map_err(|_| MediaError::MissingElement("wasapi2src / autoaudiosrc".into()))
    }
    #[cfg(not(any(target_os = "linux", target_os = "macos", target_os = "windows")))]
    {
        let _ = device;
        gst::ElementFactory::make("autoaudiosrc")
            .build()
            .map_err(|_| MediaError::MissingElement("autoaudiosrc".into()))
    }
}

/// Creates the platform-appropriate desktop / system audio capture element for screen sharing.
///
/// - `CONFLUX_FAKE_MEDIA=1`: live 523.25 Hz (C5) sine wave (`audiotestsrc`), spectrally distinct
///   from the 155–180 Hz synthetic microphone speech source so E2E tests can prove desktop audio
///   arrives even while the microphone is muted.
/// - **Linux:** PipeWire default output sink monitor (`pipewiresrc` with `stream.capture.sink=true`),
///   falling back to `pulsesrc` if PipeWire is unavailable.
/// - **Windows:** WASAPI2 desktop loopback (`wasapi2src loopback=true`).
/// - **macOS:** CoreAudio capture (`osxaudiosrc`).
pub fn make_screen_audio_source() -> Result<gst::Element> {
    if fake_media_enabled() {
        return gst::ElementFactory::make("audiotestsrc")
            .property("is-live", true)
            .property_from_str("wave", "sine")
            .property("freq", 523.25f64)
            .property("volume", 0.28f64)
            .property("samplesperbuffer", 960i32)
            .build()
            .map_err(|_| MediaError::MissingElement("audiotestsrc".into()));
    }
    #[cfg(target_os = "linux")]
    {
        let props = gst::Structure::builder("props")
            .field("stream.capture.sink", true)
            .field("node.name", "conflux-screen-audio")
            .field("media.category", "Capture")
            .field("media.role", "Screen")
            .build();
        gst::ElementFactory::make("pipewiresrc")
            .property("stream-properties", &props)
            .property("do-timestamp", true)
            .build()
            .or_else(|_| gst::ElementFactory::make("pulsesrc").build())
            .or_else(|_| gst::ElementFactory::make("autoaudiosrc").build())
            .map_err(|_| MediaError::MissingElement("pipewiresrc / pulsesrc / autoaudiosrc".into()))
    }
    #[cfg(target_os = "windows")]
    {
        gst::ElementFactory::make("wasapi2src")
            .property("loopback", true)
            .build()
            .or_else(|_| gst::ElementFactory::make("autoaudiosrc").build())
            .map_err(|_| MediaError::MissingElement("wasapi2src / autoaudiosrc".into()))
    }
    #[cfg(target_os = "macos")]
    {
        gst::ElementFactory::make("osxaudiosrc")
            .build()
            .or_else(|_| gst::ElementFactory::make("autoaudiosrc").build())
            .map_err(|_| MediaError::MissingElement("osxaudiosrc / autoaudiosrc".into()))
    }
    #[cfg(not(any(target_os = "linux", target_os = "macos", target_os = "windows")))]
    {
        gst::ElementFactory::make("autoaudiosrc")
            .build()
            .map_err(|_| MediaError::MissingElement("autoaudiosrc".into()))
    }
}

/// Creates the platform-appropriate speaker audio playback element.
pub fn make_audio_sink(device: Option<&str>, sync: bool) -> Result<gst::Element> {
    if fake_media_enabled() {
        return gst::ElementFactory::make("fakesink")
            .property("sync", false)
            .build()
            .map_err(|_| MediaError::MissingElement("fakesink".into()));
    }
    #[cfg(target_os = "linux")]
    {
        if let Some(dev) = device {
            gst::ElementFactory::make("pipewiresink")
                .property("target-object", dev)
                .property("sync", sync)
                .build()
                .or_else(|_| {
                    gst::ElementFactory::make("autoaudiosink")
                        .property("sync", sync)
                        .build()
                })
                .map_err(|_| MediaError::MissingElement("pipewiresink / autoaudiosink".into()))
        } else {
            gst::ElementFactory::make("autoaudiosink")
                .property("sync", sync)
                .build()
                .or_else(|_| {
                    gst::ElementFactory::make("pipewiresink")
                        .property("sync", sync)
                        .build()
                })
                .map_err(|_| MediaError::MissingElement("autoaudiosink / pipewiresink".into()))
        }
    }
    #[cfg(target_os = "macos")]
    {
        if let Some(dev) = device {
            if let Ok(id) = dev.parse::<i32>() {
                if let Ok(el) = gst::ElementFactory::make("osxaudiosink")
                    .property("device", id)
                    .property("sync", sync)
                    .build()
                {
                    return Ok(el);
                }
            }
        }
        gst::ElementFactory::make("osxaudiosink")
            .property("sync", sync)
            .build()
            .or_else(|_| {
                gst::ElementFactory::make("autoaudiosink")
                    .property("sync", sync)
                    .build()
            })
            .map_err(|_| MediaError::MissingElement("osxaudiosink / autoaudiosink".into()))
    }
    #[cfg(target_os = "windows")]
    {
        if let Some(dev) = device {
            if let Ok(el) = gst::ElementFactory::make("wasapi2sink")
                .property("device", dev)
                .property("sync", sync)
                .build()
            {
                return Ok(el);
            }
        }
        gst::ElementFactory::make("wasapi2sink")
            .property("sync", sync)
            .build()
            .or_else(|_| {
                gst::ElementFactory::make("autoaudiosink")
                    .property("sync", sync)
                    .build()
            })
            .map_err(|_| MediaError::MissingElement("wasapi2sink / autoaudiosink".into()))
    }
    #[cfg(not(any(target_os = "linux", target_os = "macos", target_os = "windows")))]
    {
        let _ = device;
        gst::ElementFactory::make("autoaudiosink")
            .property("sync", sync)
            .build()
            .map_err(|_| MediaError::MissingElement("autoaudiosink".into()))
    }
}

/// Creates the platform-appropriate webcam video capture element.
pub fn make_camera_source(device: Option<&str>) -> Result<gst::Element> {
    if fake_media_enabled() {
        return gst::ElementFactory::make("videotestsrc")
            .property("is-live", true)
            .property_from_str("pattern", "ball")
            .build()
            .map_err(|_| MediaError::MissingElement("videotestsrc".into()));
    }
    #[cfg(target_os = "linux")]
    {
        if let Some(dev) = device {
            if dev.starts_with("/dev/video") {
                gst::ElementFactory::make("v4l2src")
                    .property("device", dev)
                    .property("do-timestamp", true)
                    .build()
                    .map_err(|_| MediaError::MissingElement("v4l2src".into()))
            } else {
                gst::ElementFactory::make("pipewiresrc")
                    .property("target-object", dev)
                    .property("do-timestamp", true)
                    .build()
                    .or_else(|_| gst::ElementFactory::make("v4l2src").build())
                    .map_err(|_| MediaError::MissingElement("pipewiresrc / v4l2src".into()))
            }
        } else {
            // Prefer v4l2src on Linux when no specific PipeWire target-object is chosen:
            // untargeted pipewiresrc can bind to a non-camera node or reject scaled RGBA caps (-22).
            gst::ElementFactory::make("v4l2src")
                .property("do-timestamp", true)
                .build()
                .or_else(|_| {
                    gst::ElementFactory::make("pipewiresrc")
                        .property("do-timestamp", true)
                        .build()
                })
                .or_else(|_| gst::ElementFactory::make("autovideosrc").build())
                .map_err(|_| {
                    MediaError::MissingElement("v4l2src / pipewiresrc / autovideosrc".into())
                })
        }
    }
    #[cfg(target_os = "macos")]
    {
        if let Some(dev) = device {
            if let Ok(idx) = dev.parse::<i32>() {
                if let Ok(el) = gst::ElementFactory::make("avfvideosrc")
                    .property("device-index", idx)
                    .property("do-timestamp", true)
                    .build()
                {
                    return Ok(el);
                }
            }
        }
        gst::ElementFactory::make("avfvideosrc")
            .property("do-timestamp", true)
            .build()
            .or_else(|_| gst::ElementFactory::make("autovideosrc").build())
            .map_err(|_| MediaError::MissingElement("avfvideosrc / autovideosrc".into()))
    }
    #[cfg(target_os = "windows")]
    {
        if let Some(dev) = device {
            if let Ok(el) = gst::ElementFactory::make("mfvideosrc")
                .property("device-path", dev)
                .property("do-timestamp", true)
                .build()
            {
                return Ok(el);
            }
        }
        gst::ElementFactory::make("mfvideosrc")
            .property("do-timestamp", true)
            .build()
            .or_else(|_| gst::ElementFactory::make("autovideosrc").build())
            .map_err(|_| MediaError::MissingElement("mfvideosrc / autovideosrc".into()))
    }
    #[cfg(not(any(target_os = "linux", target_os = "macos", target_os = "windows")))]
    {
        let _ = device;
        gst::ElementFactory::make("autovideosrc")
            .build()
            .map_err(|_| MediaError::MissingElement("autovideosrc".into()))
    }
}

/// Returns the GStreamer source element snippet for desktop screen capture on the current OS.
pub fn screen_capture_source_desc(pipewire_fd: i32, node_id: u32) -> String {
    #[cfg(target_os = "linux")]
    {
        format!("pipewiresrc fd={pipewire_fd} path={node_id} do-timestamp=true")
    }
    #[cfg(target_os = "macos")]
    {
        let _ = (pipewire_fd, node_id);
        "avfvideosrc capture-screen=true capture-screen-cursor=true do-timestamp=true".to_string()
    }
    #[cfg(target_os = "windows")]
    {
        let _ = (pipewire_fd, node_id);
        "d3d11screencapturesrc show-cursor=true do-timestamp=true".to_string()
    }
    #[cfg(not(any(target_os = "linux", target_os = "macos", target_os = "windows")))]
    {
        let _ = (pipewire_fd, node_id);
        "videotestsrc is-live=true".to_string()
    }
}

/// Optional platform-specific GStreamer plugins checked by [`crate::check_runtime_plugins`].
pub fn optional_platform_plugins() -> &'static [&'static str] {
    #[cfg(target_os = "linux")]
    {
        &["webrtcdsp", "webrtcechoprobe", "pipewiresrc"]
    }
    #[cfg(target_os = "macos")]
    {
        &["webrtcdsp", "webrtcechoprobe", "osxaudiosrc", "avfvideosrc"]
    }
    #[cfg(target_os = "windows")]
    {
        &[
            "webrtcdsp",
            "webrtcechoprobe",
            "wasapi2src",
            "mfvideosrc",
            "d3d11screencapturesrc",
        ]
    }
    #[cfg(not(any(target_os = "linux", target_os = "macos", target_os = "windows")))]
    {
        &["webrtcdsp", "webrtcechoprobe"]
    }
}
