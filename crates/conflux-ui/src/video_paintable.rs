//! Fixed-cadence (`30 Hz`) GTK4 video paintable coalescer.
//!
//! Multiple independent `gtk4paintablesink` instances (e.g. 9 remote webcams + local self-view)
//! deliver decoded frames at arbitrary phases across display vsync intervals, causing GTK4 to
//! rebuild and submit full Vulkan scene graphs at 60 Hz even when every video stream is <= 30 fps.
//!
//! [`CoalescedPaintable`] wraps any `gtk4paintablesink` `gdk::Paintable` with **zero pixel
//! copies** (`snapshot()` delegates directly to the inner GPU/DMABuf/YUV paintable), intercepts
//! per-frame `invalidate-contents` / `invalidate-size` signals, and flushes all dirty video tiles
//! together in a single synchronized `30 Hz` (`33 ms`) GLib batch. Interactive UI widgets (chat,
//! buttons, popovers, drag handles) remain completely unaffected at full native 60 Hz+.

use std::cell::{Cell, RefCell};
use std::time::Duration;

use gtk4::gdk;
use gtk4::glib;
use gtk4::prelude::*;
use gtk4::subclass::prelude::*;

/// Batch interval for coalesced GTK4 video redraws (~30 Hz).
pub(crate) const VIDEO_COALESCE_INTERVAL: Duration = Duration::from_millis(33);

struct VideoFlushScheduler {
    pending: Vec<glib::WeakRef<CoalescedPaintable>>,
    timer_armed: bool,
}

impl VideoFlushScheduler {
    const fn new() -> Self {
        Self {
            pending: Vec::new(),
            timer_armed: false,
        }
    }
}

thread_local! {
    static VIDEO_SCHEDULER: RefCell<VideoFlushScheduler> =
        const { RefCell::new(VideoFlushScheduler::new()) };
}

fn schedule_flush(paintable: &CoalescedPaintable) {
    let imp = paintable.imp();
    if imp.queued.replace(true) {
        return;
    }
    let weak = paintable.downgrade();
    let should_arm = VIDEO_SCHEDULER.with(|cell| {
        let mut sched = cell.borrow_mut();
        sched.pending.push(weak);
        if sched.timer_armed {
            false
        } else {
            sched.timer_armed = true;
            true
        }
    });
    if should_arm {
        glib::timeout_add_local_once(VIDEO_COALESCE_INTERVAL, flush_pending_batch);
    }
}

fn flush_pending_batch() {
    let batch = VIDEO_SCHEDULER.with(|cell| {
        let mut sched = cell.borrow_mut();
        sched.timer_armed = false;
        std::mem::take(&mut sched.pending)
    });
    for weak in batch {
        if let Some(obj) = weak.upgrade() {
            let imp = obj.imp();
            imp.queued.set(false);
            let size_dirty = imp.dirty_size.replace(false);
            let contents_dirty = imp.dirty_contents.replace(false);
            if size_dirty {
                obj.invalidate_size();
            }
            if contents_dirty {
                obj.invalidate_contents();
            }
        }
    }
}

mod imp {
    use super::*;

    #[derive(Default)]
    pub struct CoalescedPaintable {
        pub(super) inner: RefCell<Option<gdk::Paintable>>,
        pub(super) contents_sig: RefCell<Option<glib::SignalHandlerId>>,
        pub(super) size_sig: RefCell<Option<glib::SignalHandlerId>>,
        pub(super) dirty_contents: Cell<bool>,
        pub(super) dirty_size: Cell<bool>,
        pub(super) queued: Cell<bool>,
        pub(super) ever_flushed_contents: Cell<bool>,
        pub(super) ever_flushed_size: Cell<bool>,
    }

    #[glib::object_subclass]
    impl ObjectSubclass for CoalescedPaintable {
        const NAME: &'static str = "ConfluxCoalescedPaintable";
        type Type = super::CoalescedPaintable;
        type Interfaces = (gdk::Paintable,);
    }

    impl ObjectImpl for CoalescedPaintable {
        fn dispose(&self) {
            if let Some(inner) = self.inner.borrow_mut().take() {
                if let Some(sig) = self.contents_sig.borrow_mut().take() {
                    inner.disconnect(sig);
                }
                if let Some(sig) = self.size_sig.borrow_mut().take() {
                    inner.disconnect(sig);
                }
            }
        }
    }

    impl PaintableImpl for CoalescedPaintable {
        fn snapshot(&self, snapshot: &gdk::Snapshot, width: f64, height: f64) {
            if let Some(ref inner) = *self.inner.borrow() {
                inner.snapshot(snapshot, width, height);
            }
        }

        fn current_image(&self) -> gdk::Paintable {
            if let Some(ref inner) = *self.inner.borrow() {
                inner.current_image()
            } else {
                self.obj().clone().upcast()
            }
        }

        fn flags(&self) -> gdk::PaintableFlags {
            self.inner
                .borrow()
                .as_ref()
                .map(|inner| inner.flags())
                .unwrap_or_else(gdk::PaintableFlags::empty)
        }

        fn intrinsic_width(&self) -> i32 {
            self.inner
                .borrow()
                .as_ref()
                .map(|inner| inner.intrinsic_width())
                .unwrap_or(0)
        }

        fn intrinsic_height(&self) -> i32 {
            self.inner
                .borrow()
                .as_ref()
                .map(|inner| inner.intrinsic_height())
                .unwrap_or(0)
        }

        fn intrinsic_aspect_ratio(&self) -> f64 {
            self.inner
                .borrow()
                .as_ref()
                .map(|inner| inner.intrinsic_aspect_ratio())
                .unwrap_or(0.0)
        }
    }
}

glib::wrapper! {
    pub struct CoalescedPaintable(ObjectSubclass<imp::CoalescedPaintable>)
        @implements gdk::Paintable;
}

impl CoalescedPaintable {
    pub(crate) fn new(inner: gdk::Paintable) -> Self {
        let obj: Self = glib::Object::new();
        let weak_c = obj.downgrade();
        let contents_sig = inner.connect_invalidate_contents(move |_| {
            if let Some(wrapper) = weak_c.upgrade() {
                let imp = wrapper.imp();
                if !imp.ever_flushed_contents.replace(true) {
                    // Flush the very first frame immediately for 0 ms startup latency.
                    wrapper.invalidate_contents();
                } else {
                    imp.dirty_contents.set(true);
                    schedule_flush(&wrapper);
                }
            }
        });
        let weak_s = obj.downgrade();
        let size_sig = inner.connect_invalidate_size(move |_| {
            if let Some(wrapper) = weak_s.upgrade() {
                let imp = wrapper.imp();
                if !imp.ever_flushed_size.replace(true) {
                    wrapper.invalidate_size();
                } else {
                    imp.dirty_size.set(true);
                    schedule_flush(&wrapper);
                }
            }
        });
        let imp = obj.imp();
        *imp.contents_sig.borrow_mut() = Some(contents_sig);
        *imp.size_sig.borrow_mut() = Some(size_sig);
        *imp.inner.borrow_mut() = Some(inner);
        obj
    }
}

/// Wraps a live video `gdk::Paintable` (typically from `gtk4paintablesink`) so its redraw
/// invalidations are batched onto a single shared `30 Hz` GTK4 flush tick. Idempotent if called
/// on an already-wrapped paintable.
pub(crate) fn coalesce_video_paintable(inner: gdk::Paintable) -> gdk::Paintable {
    if inner.is::<CoalescedPaintable>() {
        return inner;
    }
    CoalescedPaintable::new(inner).upcast()
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::rc::Rc;

    mod mock_imp {
        use super::*;

        #[derive(Default)]
        pub struct MockPaintable {
            pub w: Cell<i32>,
            pub h: Cell<i32>,
        }

        #[glib::object_subclass]
        impl ObjectSubclass for MockPaintable {
            const NAME: &'static str = "ConfluxTestMockPaintable";
            type Type = super::MockPaintable;
            type Interfaces = (gdk::Paintable,);
        }

        impl ObjectImpl for MockPaintable {}
        impl PaintableImpl for MockPaintable {
            fn snapshot(&self, _snapshot: &gdk::Snapshot, _width: f64, _height: f64) {}
            fn intrinsic_width(&self) -> i32 {
                self.w.get()
            }
            fn intrinsic_height(&self) -> i32 {
                self.h.get()
            }
        }
    }

    glib::wrapper! {
        pub struct MockPaintable(ObjectSubclass<mock_imp::MockPaintable>)
            @implements gdk::Paintable;
    }

    #[test]
    fn coalesced_paintable_flushes_first_frame_then_batches_burst_at_30hz() {
        let mock: MockPaintable = glib::Object::new();
        mock.imp().w.set(640);
        mock.imp().h.set(360);

        let wrapped = coalesce_video_paintable(mock.clone().upcast());
        assert_eq!(wrapped.intrinsic_width(), 640);
        assert_eq!(wrapped.intrinsic_height(), 360);
        // Idempotent double-wrap check
        let wrapped2 = coalesce_video_paintable(wrapped.clone());
        assert_eq!(wrapped2, wrapped);

        let count = Rc::new(Cell::new(0u32));
        let count_cb = Rc::clone(&count);
        wrapped.connect_invalidate_contents(move |_| {
            count_cb.set(count_cb.get() + 1);
        });

        // 1. First frame flushes immediately (0 ms startup latency).
        mock.invalidate_contents();
        assert_eq!(count.get(), 1);

        // 2. Rapid burst of 5 frames within the same 33 ms window must coalesce to 0 immediate draws.
        for _ in 0..5 {
            mock.invalidate_contents();
        }
        assert_eq!(
            count.get(),
            1,
            "burst frames must wait for 30 Hz batch tick"
        );

        // 3. Pump GLib main context past 33 ms -> all 5 frames coalesce into 1 single redraw.
        let ctx = glib::MainContext::default();
        let deadline = std::time::Instant::now() + Duration::from_millis(80);
        while count.get() < 2 && std::time::Instant::now() < deadline {
            while ctx.iteration(false) {}
            std::thread::sleep(Duration::from_millis(5));
        }
        assert_eq!(
            count.get(),
            2,
            "5 rapid frame invalidations must coalesce into exactly 1 batched redraw"
        );

        // 4. Dropping the wrapper cleanly disconnects signal handlers without panicking.
        drop(wrapped2);
        drop(wrapped);
        mock.invalidate_contents();
    }
}
