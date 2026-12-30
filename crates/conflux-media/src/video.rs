use crate::error::{MediaError, Result};
use gstreamer as gst;
use gstreamer::prelude::*;
use tracing::info;

/// Video source selection for the GTK4 video stage.
#[derive(Debug, Clone)]
pub enum VideoSource {
    /// Local Linux webcam (`pipewiresrc` / `v4l2src`).
    Webcam,
    /// Wayland ScreenCast PipeWire node obtained from `xdg-desktop-portal`.
    PipeWireNode { fd: i32, node_id: u32 },
    /// X11 desktop capture fallback (`ximagesrc`) when `xdg-desktop-portal` is unavailable.
    /// Optional `crop` holds inclusive `(startx, starty, endx, endy)` pixel coordinates for a
    /// single monitor so multi-monitor X11 sessions do not capture the entire virtual root.
    X11Screen { crop: Option<(u32, u32, u32, u32)> },
    /// Built-in GStreamer test pattern (useful for mock meetings & pipeline verification).
    TestPattern,
}

/// GStreamer video pipeline whose output is a `gtk4paintablesink` element.
///
/// In `conflux-ui`, bind `sink.property::<gdk::Paintable>("paintable")` directly to a `gtk4::Picture`.
pub struct VideoPipeline {
    pipeline: gst::Pipeline,
    sink: gst::Element,
}

impl VideoPipeline {
    pub fn new(source: VideoSource) -> Result<Self> {
        Self::new_with_effect(source, None)
    }

    pub fn new_with_effect(
        source: VideoSource,
        effect: Option<crate::effects::SharedBackgroundEffect>,
    ) -> Result<Self> {
        Self::new_with_device_and_effect(source, None, effect)
    }

    pub fn new_with_device_and_effect(
        source: VideoSource,
        camera_device: Option<&str>,
        effect: Option<crate::effects::SharedBackgroundEffect>,
    ) -> Result<Self> {
        let pipeline = gst::Pipeline::with_name("sfb-video-stage");
        crate::pipeline::install_bus_drain_handler(&pipeline, "sfb-video-stage");

        let src = match source {
            VideoSource::Webcam => crate::platform::make_camera_source(camera_device)?,
            VideoSource::PipeWireNode { fd, node_id } => gst::ElementFactory::make("pipewiresrc")
                .property("fd", fd)
                .property("path", node_id.to_string())
                .build()
                .map_err(|_| MediaError::MissingElement("pipewiresrc".into()))?,
            VideoSource::X11Screen { crop } => {
                let mut b = gst::ElementFactory::make("ximagesrc")
                    .property("use-damage", true)
                    .property("show-pointer", true);
                if let Some((sx, sy, ex, ey)) = crop {
                    b = b
                        .property("startx", sx)
                        .property("starty", sy)
                        .property("endx", ex)
                        .property("endy", ey);
                }
                b.build()
                    .map_err(|_| MediaError::MissingElement("ximagesrc".into()))?
            }
            VideoSource::TestPattern => gst::ElementFactory::make("videotestsrc")
                .property("is-live", true)
                .build()
                .map_err(|_| MediaError::MissingElement("videotestsrc".into()))?,
        };

        let convert = gst::ElementFactory::make("videoconvert")
            .build()
            .map_err(|_| MediaError::MissingElement("videoconvert".into()))?;

        let sink = gst::ElementFactory::make("gtk4paintablesink")
            .name("gtk4-video-sink")
            .property("sync", false)
            .property("enable-last-sample", false)
            .build()
            .map_err(|_| {
                MediaError::MissingElement("gtk4paintablesink (install gstreamer1.0-gtk4)".into())
            })?;

        let mirror = matches!(source, VideoSource::Webcam);
        if let Some(eff) = effect {
            let scale = gst::ElementFactory::make("videoscale")
                .property("add-borders", true)
                .build()
                .map_err(|_| MediaError::MissingElement("videoscale".into()))?;
            let rate = gst::ElementFactory::make("videorate")
                .property("drop-only", true)
                .property("max-rate", 15i32)
                .build()
                .map_err(|_| MediaError::MissingElement("videorate".into()))?;
            let rgba_caps = gst::Caps::builder("video/x-raw")
                .field("format", "RGBA")
                .field("width", 420i32)
                .field("height", 248i32)
                .build();
            let rgba_filter = gst::ElementFactory::make("capsfilter")
                .property("caps", &rgba_caps)
                .build()
                .map_err(|_| MediaError::MissingElement("capsfilter".into()))?;
            crate::effects::attach_rgba_effect_probe(&rgba_filter, eff);

            if mirror
                && let Ok(flip) = gst::ElementFactory::make("videoflip")
                    .property_from_str("video-direction", "horiz")
                    .build()
            {
                pipeline
                    .add_many([&src, &convert, &scale, &rate, &rgba_filter, &flip, &sink])
                    .map_err(|e| MediaError::Pipeline(e.to_string()))?;
                gst::Element::link_many([
                    &src,
                    &rate,
                    &scale,
                    &convert,
                    &rgba_filter,
                    &flip,
                    &sink,
                ])
                .map_err(|e| MediaError::Pipeline(e.to_string()))?;
                return Ok(Self { pipeline, sink });
            }

            pipeline
                .add_many([&src, &convert, &scale, &rate, &rgba_filter, &sink])
                .map_err(|e| MediaError::Pipeline(e.to_string()))?;
            gst::Element::link_many([&src, &rate, &scale, &convert, &rgba_filter, &sink])
                .map_err(|e| MediaError::Pipeline(e.to_string()))?;
            return Ok(Self { pipeline, sink });
        }

        if mirror
            && let Ok(flip) = gst::ElementFactory::make("videoflip")
                .property_from_str("video-direction", "horiz")
                .build()
        {
            pipeline
                .add_many([&src, &convert, &flip, &sink])
                .map_err(|e| MediaError::Pipeline(e.to_string()))?;
            gst::Element::link_many([&src, &convert, &flip, &sink])
                .map_err(|e| MediaError::Pipeline(e.to_string()))?;
            return Ok(Self { pipeline, sink });
        }

        pipeline
            .add_many([&src, &convert, &sink])
            .map_err(|e| MediaError::Pipeline(e.to_string()))?;
        gst::Element::link_many([&src, &convert, &sink])
            .map_err(|e| MediaError::Pipeline(e.to_string()))?;

        Ok(Self { pipeline, sink })
    }

    /// Returns the underlying `gtk4paintablesink` element so GTK4 can read its `"paintable"` property.
    pub fn sink_element(&self) -> &gst::Element {
        &self.sink
    }

    pub fn start(&self) -> Result<()> {
        self.pipeline
            .set_state(gst::State::Playing)
            .map_err(|e| MediaError::StateChange(e.to_string()))?;
        info!("Video pipeline started");
        Ok(())
    }

    pub fn stop(&self) {
        let _ = self.pipeline.set_state(gst::State::Null);
    }
}

impl Drop for VideoPipeline {
    fn drop(&mut self) {
        self.stop();
    }
}
