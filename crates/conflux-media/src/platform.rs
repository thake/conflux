//! Cross-platform GStreamer audio, camera, and screen-capture source/sink selectors.
//!
//! - **Linux:** PipeWire (`pipewiresrc`/`pipewiresink`), V4L2 (`v4l2src`), Wayland Portal ScreenCast
//! - **macOS:** CoreAudio (`osxaudiosrc`/`osxaudiosink`), AVFoundation (`avfvideosrc`)
//! - **Windows:** WASAPI2 (`wasapi2src`/`wasapi2sink`), MediaFoundation (`mfvideosrc`), Direct3D11 (`d3d11screencapturesrc`)

use crate::error::{MediaError, Result};
use gstreamer as gst;
use gstreamer::prelude::*;

/// Returns `true` when `CONFLUX_FAKE_MEDIA=1` is set in the environment, replacing physical
/// microphones, speakers, and webcams with live GStreamer synthetic test sources (`audiotestsrc`,
/// `videotestsrc`) and a silent `fakesink` for headless E2E stream testing.
pub fn fake_media_enabled() -> bool {
    std::env::var("CONFLUX_FAKE_MEDIA").ok().as_deref() == Some("1")
}

/// Creates the platform-appropriate microphone audio capture element.
pub fn make_audio_source(device: Option<&str>) -> Result<gst::Element> {
    if fake_media_enabled() {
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
            if let Some(pa_dev) = dev.strip_prefix("pulse:") {
                return gst::ElementFactory::make("pulsesrc")
                    .property("device", pa_dev)
                    .build()
                    .or_else(|_| gst::ElementFactory::make("autoaudiosrc").build())
                    .map_err(|_| MediaError::MissingElement("pulsesrc / autoaudiosrc".into()));
            }
            if let Some(alsa_dev) = dev.strip_prefix("alsa:") {
                return gst::ElementFactory::make("alsasrc")
                    .property("device", alsa_dev)
                    .build()
                    .or_else(|_| gst::ElementFactory::make("autoaudiosrc").build())
                    .map_err(|_| MediaError::MissingElement("alsasrc / autoaudiosrc".into()));
            }
            if linux_pipewire_reachable()
                && let Ok(el) = gst::ElementFactory::make("pipewiresrc")
                    .property("target-object", dev)
                    .build()
            {
                return Ok(el);
            }
            gst::ElementFactory::make("pulsesrc")
                .property("device", dev)
                .build()
                .or_else(|_| gst::ElementFactory::make("autoaudiosrc").build())
                .map_err(|_| {
                    MediaError::MissingElement("pipewiresrc / pulsesrc / autoaudiosrc".into())
                })
        } else {
            // Use autoaudiosrc by default on Linux: untargeted pipewiresrc can bind to a camera node!
            gst::ElementFactory::make("autoaudiosrc")
                .build()
                .or_else(|_| gst::ElementFactory::make("pulsesrc").build())
                .or_else(|_| gst::ElementFactory::make("pipewiresrc").build())
                .map_err(|_| {
                    MediaError::MissingElement("autoaudiosrc / pulsesrc / pipewiresrc".into())
                })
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
        if linux_pipewire_reachable() {
            let props = gst::Structure::builder("props")
                .field("stream.capture.sink", true)
                .field("node.name", "conflux-screen-audio")
                .field("media.category", "Capture")
                .field("media.role", "Screen")
                .build();
            if let Ok(el) = gst::ElementFactory::make("pipewiresrc")
                .property("stream-properties", &props)
                .property("do-timestamp", true)
                .build()
            {
                return Ok(el);
            }
        }
        // PulseAudio-only fallback: ONLY capture an explicit `.monitor` sink source; NEVER fall
        // back to bare `pulsesrc` or `autoaudiosrc` (which would silently capture the microphone!).
        if let Some(monitor_dev) = crate::devices::find_pulse_monitor_source()
            && let Ok(el) = gst::ElementFactory::make("pulsesrc")
                .property("device", &monitor_dev)
                .property("do-timestamp", true)
                .build()
        {
            return Ok(el);
        }
        Err(MediaError::Pipeline(
            "System audio capture requires PipeWire or a PulseAudio monitor sink (refusing microphone fallback)".into(),
        ))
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
        let sink = if let Some(dev) = device {
            if let Some(pa_dev) = dev.strip_prefix("pulse:") {
                gst::ElementFactory::make("pulsesink")
                    .property("device", pa_dev)
                    .property("sync", sync)
                    .build()
                    .or_else(|_| {
                        gst::ElementFactory::make("autoaudiosink")
                            .property("sync", sync)
                            .build()
                    })
                    .map_err(|_| MediaError::MissingElement("pulsesink / autoaudiosink".into()))?
            } else if let Some(alsa_dev) = dev.strip_prefix("alsa:") {
                gst::ElementFactory::make("alsasink")
                    .property("device", alsa_dev)
                    .property("sync", sync)
                    .build()
                    .or_else(|_| {
                        gst::ElementFactory::make("autoaudiosink")
                            .property("sync", sync)
                            .build()
                    })
                    .map_err(|_| MediaError::MissingElement("alsasink / autoaudiosink".into()))?
            } else if linux_pipewire_reachable()
                && let Ok(el) = gst::ElementFactory::make("pipewiresink")
                    .property("target-object", dev)
                    .property("sync", sync)
                    .build()
            {
                el
            } else {
                gst::ElementFactory::make("pulsesink")
                    .property("device", dev)
                    .property("sync", sync)
                    .build()
                    .or_else(|_| {
                        gst::ElementFactory::make("autoaudiosink")
                            .property("sync", sync)
                            .build()
                    })
                    .map_err(|_| {
                        MediaError::MissingElement(
                            "pipewiresink / pulsesink / autoaudiosink".into(),
                        )
                    })?
            }
        } else {
            gst::ElementFactory::make("autoaudiosink")
                .property("sync", sync)
                .build()
                .or_else(|_| {
                    gst::ElementFactory::make("pulsesink")
                        .property("sync", sync)
                        .build()
                })
                .or_else(|_| {
                    gst::ElementFactory::make("pipewiresink")
                        .property("sync", sync)
                        .build()
                })
                .map_err(|_| {
                    MediaError::MissingElement("autoaudiosink / pulsesink / pipewiresink".into())
                })?
        };
        if sink.find_property("qos").is_some() {
            sink.set_property("qos", false);
        }
        Ok(sink)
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
                return make_v4l2_camera_source(Some(dev));
            }
            if linux_pipewire_reachable()
                && let Ok(el) = gst::ElementFactory::make("pipewiresrc")
                    .property("target-object", dev)
                    .property("do-timestamp", true)
                    .build()
            {
                return Ok(el);
            }
            return make_v4l2_camera_source(None);
        }
        // When no explicit camera is configured, resolve the first non-IR camera discovered by
        // GStreamer DeviceMonitor (handling IR-first `/dev/video0` laptops and Intel IPU6 /
        // Raspberry Pi 5 `libcamera` PipeWire cameras) before falling back to untargeted v4l2src.
        if let Some(first_target) = crate::devices::list_cameras()
            .into_iter()
            .find_map(|c| c.target_object)
            && let Ok(el) = make_camera_source(Some(&first_target))
        {
            return Ok(el);
        }
        make_v4l2_camera_source(None)
            .or_else(|_| {
                gst::ElementFactory::make("pipewiresrc")
                    .property("do-timestamp", true)
                    .build()
                    .map_err(|_| MediaError::MissingElement("pipewiresrc".into()))
            })
            .or_else(|_| {
                gst::ElementFactory::make("autovideosrc")
                    .build()
                    .map_err(|_| MediaError::MissingElement("autovideosrc".into()))
            })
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

/// Returns `true` when a PipeWire daemon socket is reachable on Linux (`$PIPEWIRE_REMOTE` or
/// `$XDG_RUNTIME_DIR/pipewire-0`). Prevents instantiating `pipewiresrc`/`pipewiresink` on
/// PulseAudio-only or ALSA-only distros where `gstreamer1.0-pipewire` happens to be installed.
#[cfg(target_os = "linux")]
pub(crate) fn linux_pipewire_reachable() -> bool {
    if let Ok(remote) = std::env::var("PIPEWIRE_REMOTE") {
        let trimmed = remote.trim();
        if !trimmed.is_empty() {
            if std::path::Path::new(trimmed).exists() {
                return true;
            }
            if let Ok(rt) = std::env::var("XDG_RUNTIME_DIR")
                && std::path::Path::new(&rt).join(trimmed).exists()
            {
                return true;
            }
        }
    }
    if let Ok(rt) = std::env::var("XDG_RUNTIME_DIR") {
        return std::path::Path::new(&rt).join("pipewire-0").exists();
    }
    false
}

/// Builds a `v4l2src` camera source that transparently decodes MJPEG (`image/jpeg ! jpegdec`)
/// for USB 2.0 UVC webcams (e.g. Logitech C920/C922/Brio, HDMI capture cards) whose uncompressed
/// `video/x-raw` caps are absent or throttled below 24 fps at HD resolutions.
#[cfg(target_os = "linux")]
fn make_v4l2_camera_source(device: Option<&str>) -> Result<gst::Element> {
    let mut builder = gst::ElementFactory::make("v4l2src").property("do-timestamp", true);
    if let Some(dev) = device {
        builder = builder.property("device", dev);
    }
    let src = builder
        .build()
        .map_err(|_| MediaError::MissingElement("v4l2src".into()))?;

    let need_mjpeg = (|| -> bool {
        if src.set_state(gst::State::Ready).is_err() {
            return false;
        }
        let caps = src.static_pad("src").map(|p| p.query_caps(None));
        let _ = src.set_state(gst::State::Null);
        let Some(caps) = caps else {
            return false;
        };
        let mut raw_fast_hd = false;
        let mut jpeg_fast_hd = false;
        let mut has_any_raw = false;
        let mut has_any_jpeg = false;
        let has_fast_fps = |s: &gst::StructureRef| -> bool {
            if let Ok(f) = s.get::<gst::Fraction>("framerate") {
                return f.numer() * 10 >= f.denom().max(1) * 240;
            }
            if let Ok(list) = s.get::<gst::List>("framerate") {
                return list.iter().any(|v| {
                    v.get::<gst::Fraction>()
                        .ok()
                        .is_some_and(|f| f.numer() * 10 >= f.denom().max(1) * 240)
                });
            }
            if let Ok(range) = s.get::<gst::FractionRange>("framerate") {
                let max = range.max();
                return max.numer() * 10 >= max.denom().max(1) * 240;
            }
            true
        };
        let is_hd_width = |s: &gst::StructureRef| -> bool {
            if let Ok(w) = s.get::<i32>("width") {
                return w >= 1280;
            }
            if let Ok(r) = s.get::<gst::IntRange<i32>>("width") {
                return r.max() >= 1280;
            }
            true
        };
        for s in caps.iter() {
            match s.name().as_str() {
                "video/x-raw" => {
                    has_any_raw = true;
                    if is_hd_width(s) && has_fast_fps(s) {
                        raw_fast_hd = true;
                    }
                }
                "image/jpeg" => {
                    has_any_jpeg = true;
                    if is_hd_width(s) && has_fast_fps(s) {
                        jpeg_fast_hd = true;
                    }
                }
                _ => {}
            }
        }
        (!raw_fast_hd && jpeg_fast_hd) || (!has_any_raw && has_any_jpeg)
    })();

    if !need_mjpeg {
        return Ok(src);
    }

    // Use reliable software `jpegdec` (unprobed `vajpegdec` frequently fails USB UVC YUV422
    // MJPEG subsampling on Intel/AMD VA-API drivers).
    let Ok(dec) = gst::ElementFactory::make("jpegdec").build() else {
        return Ok(src);
    };
    let jpeg_caps = gst::Caps::builder("image/jpeg").build();
    let Ok(cf) = gst::ElementFactory::make("capsfilter")
        .property("caps", &jpeg_caps)
        .build()
    else {
        return Ok(src);
    };
    let bin = gst::Bin::with_name("conflux-v4l2-mjpeg-src");
    if bin.add_many([&src, &cf, &dec]).is_err()
        || gst::Element::link_many([&src, &cf, &dec]).is_err()
    {
        return Ok(src);
    }
    if let Some(pad) = dec.static_pad("src")
        && let Ok(ghost) = gst::GhostPad::with_target(&pad)
        && bin.add_pad(&ghost).is_ok()
    {
        tracing::info!(
            ?device,
            "Using MJPEG -> jpegdec capture path for USB UVC webcam"
        );
        return Ok(bin.upcast());
    }
    Ok(src)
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
