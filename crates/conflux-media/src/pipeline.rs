//! Shared GStreamer pipeline RAII startup guard & `GstBus` drain handler.
//!
//! Ensures two critical invariants across every long-lived GStreamer pipeline in `conflux-media`:
//! 1. **No leaked elements/devices on failed startup (`H1`):** [`PipelineStartGuard`] transitions
//!    partially-constructed pipelines back to `gst::State::Null` on early `?` returns unless
//!    explicitly `.disarm()`ed after `set_state(gst::State::Playing)` succeeds.
//! 2. **No unbounded `GstBus` queue growth (`H2`):** [`install_bus_drain_handler`] installs a
//!    lightweight synchronous bus handler that logs `Error` / `Warning` events immediately (even
//!    when upstream capture stalls or hits EOS) and drops routine `Qos` / `StateChanged` / `Tag`
//!    messages instead of accumulating them in memory for the duration of a call.

use gstreamer as gst;
use gstreamer::prelude::*;
use gstreamer_app as gst_app;

/// Configures a live `appsrc` with bounded downstream-leaky backpressure so a stalled downstream
/// decoder or sink drops stale buffers instead of growing memory without bound.
pub(crate) fn configure_live_appsrc(appsrc: &gst_app::AppSrc, max_buffers: u64, max_bytes: u64) {
    appsrc.set_block(false);
    appsrc.set_max_bytes(max_bytes);
    if appsrc.has_property("max-buffers", None) {
        appsrc.set_property("max-buffers", max_buffers);
    }
    if appsrc.has_property("leaky-type", None) {
        appsrc.set_property_from_str("leaky-type", "downstream");
    }
}

/// RAII guard that resets `pipeline` to `gst::State::Null` if dropped before [`Self::disarm`].
pub(crate) struct PipelineStartGuard<'a> {
    pipeline: Option<&'a gst::Pipeline>,
}

impl<'a> PipelineStartGuard<'a> {
    pub fn new(pipeline: &'a gst::Pipeline, label: &'static str) -> Self {
        install_bus_drain_handler(pipeline, label);
        Self {
            pipeline: Some(pipeline),
        }
    }

    pub fn disarm(mut self) {
        self.pipeline = None;
    }
}

impl Drop for PipelineStartGuard<'_> {
    fn drop(&mut self) {
        if let Some(p) = self.pipeline.take() {
            let _ = p.set_state(gst::State::Null);
        }
    }
}

/// Attaches a zero-allocation `GstBus` sync handler that logs errors/warnings immediately and
/// drops all bus messages so long-running pipelines never leak queued `GstMessage` objects.
pub(crate) fn install_bus_drain_handler(pipeline: &gst::Pipeline, label: &'static str) {
    let Some(bus) = pipeline.bus() else {
        return;
    };
    bus.set_sync_handler(move |_, msg| {
        match msg.view() {
            gst::MessageView::Error(e) => {
                let src = e
                    .src()
                    .map(|s| s.path_string().to_string())
                    .unwrap_or_default();
                tracing::error!(
                    pipeline = label,
                    source = %src,
                    error = %e.error(),
                    debug = ?e.debug(),
                    "GStreamer pipeline bus error"
                );
                return gst::BusSyncReply::Pass;
            }
            gst::MessageView::Warning(w) => {
                let src = w
                    .src()
                    .map(|s| s.path_string().to_string())
                    .unwrap_or_default();
                tracing::warn!(
                    pipeline = label,
                    source = %src,
                    warning = %w.error(),
                    debug = ?w.debug(),
                    "GStreamer pipeline bus warning"
                );
            }
            _ => {}
        }
        gst::BusSyncReply::Drop
    });
}
