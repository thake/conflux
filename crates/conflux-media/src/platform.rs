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
        return gst::ElementFactory::make("audiotestsrc")
            .property("is-live", true)
            .property_from_str("wave", "sine")
            .property("freq", 440.0f64)
            .property("volume", 0.35f64)
            .build()
            .map_err(|_| MediaError::MissingElement("audiotestsrc".into()));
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
