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

use std::sync::{
    Arc, Mutex,
    atomic::{AtomicBool, Ordering},
};

use gstreamer as gst;
use gstreamer::prelude::*;
use gstreamer_app as gst_app;

pub(crate) enum StreamEndedState {
    Empty,
    Armed(Box<dyn FnOnce() + Send>),
    AlreadyEnded,
}

pub(crate) type StreamEndedCallbackSlot = Arc<Mutex<StreamEndedState>>;

pub(crate) fn new_stream_ended_slot() -> StreamEndedCallbackSlot {
    Arc::new(Mutex::new(StreamEndedState::Empty))
}

/// Registers a one-shot external-stop callback. If the bus already observed stream termination
/// before registration completed, invokes `cb()` immediately (outside the slot lock).
pub(crate) fn register_stream_ended_callback<F: FnOnce() + Send + 'static>(
    slot: &StreamEndedCallbackSlot,
    cb: F,
) {
    let fire_now = {
        let Ok(mut g) = slot.lock() else { return };
        match *g {
            StreamEndedState::AlreadyEnded => Some(cb),
            _ => {
                *g = StreamEndedState::Armed(Box::new(cb));
                None
            }
        }
    };
    if let Some(cb) = fire_now {
        cb();
    }
}

pub(crate) fn clear_stream_ended_callback(slot: &StreamEndedCallbackSlot) {
    if let Ok(mut g) = slot.lock() {
        *g = StreamEndedState::Empty;
    }
}

fn fire_stream_ended_callback(slot: &StreamEndedCallbackSlot) {
    let cb = {
        let Ok(mut g) = slot.lock() else { return };
        match std::mem::replace(&mut *g, StreamEndedState::AlreadyEnded) {
            StreamEndedState::Armed(cb) => Some(cb),
            StreamEndedState::Empty | StreamEndedState::AlreadyEnded => None,
        }
    };
    if let Some(cb) = cb {
        cb();
    }
}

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
    startup_complete: Option<Arc<AtomicBool>>,
}

impl<'a> PipelineStartGuard<'a> {
    pub fn new(pipeline: &'a gst::Pipeline, label: &'static str) -> Self {
        install_bus_drain_handler_inner(pipeline, label, None, None);
        Self {
            pipeline: Some(pipeline),
            startup_complete: None,
        }
    }

    /// Lightweight RAII teardown guard (`set_state(Null)` on drop) WITHOUT installing an
    /// `Eos`-dropping bus sync handler — intended for short self-draining one-shot pipelines
    /// (notification chimes, thumbnail preroll) that call `bus.timed_pop_filtered(..., Eos)`.
    pub fn new_null_on_drop(pipeline: &'a gst::Pipeline) -> Self {
        Self {
            pipeline: Some(pipeline),
            startup_complete: None,
        }
    }

    /// Installs a single bus sync handler *before* `set_state(Playing)` that sets `runtime_error`
    /// on any `MessageView::Error` (used by `WebRtcVideoDecoderTile` for HW→SW fallback without
    /// calling `bus.set_sync_handler` twice).
    pub fn new_with_error_flag(
        pipeline: &'a gst::Pipeline,
        label: &'static str,
        runtime_error: Arc<AtomicBool>,
    ) -> Self {
        install_bus_drain_handler_inner(pipeline, label, None, Some(runtime_error));
        Self {
            pipeline: Some(pipeline),
            startup_complete: None,
        }
    }

    /// Installs a bus handler that treats post-startup `Eos` and (when `treat_pipewire_error_as_end`
    /// is true) `pipewiresrc` `Error` messages as clean external desktop-shell stream termination.
    pub fn new_with_stream_end(
        pipeline: &'a gst::Pipeline,
        label: &'static str,
        on_stream_ended: StreamEndedCallbackSlot,
        treat_pipewire_error_as_end: bool,
    ) -> Self {
        let startup_complete = Arc::new(AtomicBool::new(false));
        install_bus_drain_handler_inner(
            pipeline,
            label,
            Some((
                on_stream_ended,
                Arc::clone(&startup_complete),
                treat_pipewire_error_as_end,
            )),
            None,
        );
        Self {
            pipeline: Some(pipeline),
            startup_complete: Some(startup_complete),
        }
    }

    /// Clones the `startup_complete` flag so streaming-thread callbacks (e.g. `appsink` frame 1)
    /// can arm external-stop detection directly before `set_state(Playing)` with zero race.
    pub fn startup_complete_flag(&self) -> Option<Arc<AtomicBool>> {
        self.startup_complete.as_ref().map(Arc::clone)
    }

    pub fn disarm(mut self) {
        if let Some(flag) = self.startup_complete.take() {
            flag.store(true, Ordering::Release);
        }
        self.pipeline = None;
    }

    /// Disarms RAII teardown on return while keeping `startup_complete` `false` until the caller
    /// observes the first live frame (preventing pre-frame-1 PipeWire/VA negotiation errors from
    /// being misclassified as external desktop-shell stops).
    pub fn disarm_deferred(mut self) -> Option<Arc<AtomicBool>> {
        self.pipeline = None;
        self.startup_complete.take()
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
    install_bus_drain_handler_inner(pipeline, label, None, None);
}

fn install_bus_drain_handler_inner(
    pipeline: &gst::Pipeline,
    label: &'static str,
    stream_end: Option<(StreamEndedCallbackSlot, Arc<AtomicBool>, bool)>,
    runtime_error: Option<Arc<AtomicBool>>,
) {
    let Some(bus) = pipeline.bus() else {
        return;
    };
    bus.set_sync_handler(move |_, msg| {
        match msg.view() {
            gst::MessageView::Eos(_) => {
                if let Some((ref slot, ref started, _)) = stream_end
                    && started.load(Ordering::Acquire)
                {
                    tracing::info!(
                        pipeline = label,
                        "Screen share stream reached EOS (stopped externally)"
                    );
                    fire_stream_ended_callback(slot);
                }
            }
            gst::MessageView::Error(e) => {
                if let Some(ref err_flag) = runtime_error {
                    err_flag.store(true, Ordering::Release);
                }
                let src = e
                    .src()
                    .map(|s| s.path_string().to_string())
                    .unwrap_or_default();
                if let Some((ref slot, ref started, true)) = stream_end
                    && started.load(Ordering::Acquire)
                    && src.to_ascii_lowercase().contains("pipewiresrc")
                {
                    tracing::info!(
                        pipeline = label,
                        source = %src,
                        error = %e.error(),
                        "Screen share stopped externally by desktop shell"
                    );
                    fire_stream_ended_callback(slot);
                    return gst::BusSyncReply::Drop;
                }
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

#[cfg(test)]
mod tests {
    use super::*;
    use std::sync::atomic::AtomicUsize;

    #[test]
    fn pipewire_external_stop_fires_callback_after_startup_only() {
        let _ = gst::init();
        let pipeline = gst::Pipeline::with_name("test-pipewire-stop");
        let fake_pw = gst::ElementFactory::make("fakesrc")
            .name("pipewiresrc0")
            .build()
            .unwrap();
        pipeline.add(&fake_pw).unwrap();

        let calls = Arc::new(AtomicUsize::new(0));
        let calls_cb = Arc::clone(&calls);
        let slot = new_stream_ended_slot();
        register_stream_ended_callback(&slot, move || {
            calls_cb.fetch_add(1, Ordering::Relaxed);
        });

        let guard =
            PipelineStartGuard::new_with_stream_end(&pipeline, "test-screen-tx", slot, true);
        let bus = pipeline.bus().unwrap();

        // During startup (before disarm), a pipewiresrc error must pass through, NOT fire ended.
        let err_during_start = gst::message::Error::builder_from_error(gst::glib::Error::new(
            gst::CoreError::Negotiation,
            "not-negotiated",
        ))
        .src(&fake_pw)
        .build();
        let _ = bus.post(err_during_start);
        assert_eq!(calls.load(Ordering::Relaxed), 0);
        let _ = bus.pop_filtered(&[gst::MessageType::Error]);

        // After disarm, pipewiresrc not-negotiated error triggers external-stop callback once.
        guard.disarm();
        let err_after_start = gst::message::Error::builder_from_error(gst::glib::Error::new(
            gst::CoreError::Negotiation,
            "not-negotiated",
        ))
        .src(&fake_pw)
        .build();
        let _ = bus.post(err_after_start);
        assert_eq!(calls.load(Ordering::Relaxed), 1);
        // Should be dropped (not left as an unhandled pipeline Error on the bus).
        assert!(bus.pop_filtered(&[gst::MessageType::Error]).is_none());

        // Subsequent EOS must not double-fire the oneshot callback.
        let _ = bus.post(gst::message::Eos::builder().src(&fake_pw).build());
        assert_eq!(calls.load(Ordering::Relaxed), 1);
    }

    #[test]
    fn stream_ended_fires_immediately_when_registered_after_eos() {
        let slot = new_stream_ended_slot();
        fire_stream_ended_callback(&slot);
        let fired = Arc::new(AtomicUsize::new(0));
        let fired_cb = Arc::clone(&fired);
        register_stream_ended_callback(&slot, move || {
            fired_cb.fetch_add(1, Ordering::Relaxed);
        });
        assert_eq!(fired.load(Ordering::Relaxed), 1);
    }
}
