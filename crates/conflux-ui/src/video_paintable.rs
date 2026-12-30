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

/// Fallback batch interval for coalesced GTK4 video redraws when no monitor refresh rate or
/// `gdk::FrameClock` is attached (e.g. headless Xvfb).
pub(crate) const VIDEO_COALESCE_INTERVAL: Duration = Duration::from_millis(33);

/// Computes a display-aligned coalescing interval from the active monitor's refresh rate
/// (e.g. 33.33 ms on 60 Hz, 25 ms on 120 Hz, 27.78 ms on 144 Hz, 20 ms on 50 Hz) so coalesced
/// video flushes stay integer-multiple phase-locked to vsync instead of drifting every ~3s.
fn display_aligned_coalesce_interval() -> Duration {
    let refresh_mhz = gdk::Display::default()
        .and_then(|d| d.monitors().item(0))
        .and_then(|o| o.downcast::<gdk::Monitor>().ok())
        .map(|m| m.refresh_rate())
        .unwrap_or(0);
    if refresh_mhz <= 10_000 {
        return VIDEO_COALESCE_INTERVAL;
    }
    // Target ~30 Hz (max <= 36 Hz) as an exact integer divisor of display refresh rate:
    // 60 Hz -> /2 (30 Hz = 33.33 ms), 120 Hz -> /4 (30 Hz = 33.33 ms), 144 Hz -> /4 (36 Hz = 27.78 ms),
    // 50 Hz -> /2 (25 Hz = 40 ms), 30 Hz -> /1 (30 Hz = 33.33 ms).
    let hz = (refresh_mhz as f64) / 1000.0;
    let div = (hz / 30.0).round().max(1.0);
    let period_us = (1_000_000.0 * div / hz).round().clamp(16_000.0, 50_000.0) as u64;
    Duration::from_micros(period_us)
}

struct VideoFlushScheduler {
    pending: Vec<glib::WeakRef<CoalescedPaintable>>,
    timer_armed: bool,
    frame_clock: Option<glib::WeakRef<gdk::FrameClock>>,
    fc_sig: Option<glib::SignalHandlerId>,
    fc_updating: bool,
    frame_tick_stride: u32,
    frame_tick_counter: u32,
}

impl VideoFlushScheduler {
    const fn new() -> Self {
        Self {
            pending: Vec::new(),
            timer_armed: false,
            frame_clock: None,
            fc_sig: None,
            fc_updating: false,
            frame_tick_stride: 2,
            frame_tick_counter: 0,
        }
    }
}

thread_local! {
    static VIDEO_SCHEDULER: RefCell<VideoFlushScheduler> =
        const { RefCell::new(VideoFlushScheduler::new()) };
}

fn detach_scheduler_frame_clock(sched: &mut VideoFlushScheduler) -> Option<gdk::FrameClock> {
    let old_fc = sched.frame_clock.take().and_then(|w| w.upgrade());
    let old_sig = sched.fc_sig.take();
    let was_updating = std::mem::replace(&mut sched.fc_updating, false);
    if let Some(ref fc) = old_fc {
        if let Some(sig) = old_sig {
            fc.disconnect(sig);
        }
        if was_updating {
            return Some(fc.clone());
        }
    }
    None
}

/// Binds video redraw coalescing to the mapped window's `gdk::FrameClock` so flushes occur
/// phase-locked to compositor vsync (every Nth frame tick targeting ~30 Hz for multi-tile
/// efficiency, with zero timer-phase beat drift on 60/120/144 Hz displays). Automatically falls
/// back to the display-aligned GLib timer while the window is unmapped (e.g. Minimal Presenter
/// Mode or minimized window with Pop-Out open) and re-arms immediately on remap.
pub(crate) fn bind_window_frame_clock(window: &impl IsA<gtk4::Widget>) {
    let win_w = window.downgrade();
    window.connect_map(move |_| {
        let Some(w) = win_w.upgrade() else {
            return;
        };
        let Some(fc) = w.frame_clock() else {
            return;
        };
        let monitor = w
            .native()
            .and_then(|n| n.surface())
            .and_then(|s| w.display().monitor_at_surface(&s))
            .or_else(|| {
                w.display()
                    .monitors()
                    .item(0)
                    .and_then(|o| o.downcast::<gdk::Monitor>().ok())
            });
        let refresh_mhz = monitor.map(|m| m.refresh_rate()).unwrap_or(60_000);
        let hz = if refresh_mhz > 10_000 {
            (refresh_mhz as f64) / 1000.0
        } else {
            60.0
        };
        let stride = (hz / 30.0).round().clamp(1.0, 8.0) as u32;
        let (old_fc_to_end, need_connect, begin_now) = VIDEO_SCHEDULER.with(|cell| {
            let mut sched = cell.borrow_mut();
            let same_fc = sched
                .frame_clock
                .as_ref()
                .and_then(glib::WeakRef::upgrade)
                .is_some_and(|existing| existing == fc);
            sched.frame_tick_stride = stride;
            if same_fc && sched.fc_sig.is_some() {
                let begin = if !sched.pending.is_empty() && !sched.fc_updating {
                    sched.fc_updating = true;
                    sched.timer_armed = true;
                    true
                } else {
                    false
                };
                (None, false, begin)
            } else {
                let old_end = detach_scheduler_frame_clock(&mut sched);
                sched.frame_clock = Some(fc.downgrade());
                let begin = if !sched.pending.is_empty() {
                    sched.fc_updating = true;
                    sched.timer_armed = true;
                    true
                } else {
                    false
                };
                (old_end, true, begin)
            }
        });
        if let Some(old_fc) = old_fc_to_end {
            old_fc.end_updating();
        }
        if need_connect {
            let sig = fc.connect_update(|fc_live| {
                let (should_flush, should_stop) = VIDEO_SCHEDULER.with(|cell| {
                    let mut sched = cell.borrow_mut();
                    if sched.pending.is_empty() {
                        sched.timer_armed = false;
                        let stop = std::mem::replace(&mut sched.fc_updating, false);
                        return (false, stop);
                    }
                    sched.frame_tick_counter = sched.frame_tick_counter.wrapping_add(1);
                    let due = sched
                        .frame_tick_counter
                        .is_multiple_of(sched.frame_tick_stride.max(1));
                    (due, false)
                });
                if should_stop {
                    fc_live.end_updating();
                    return;
                }
                if should_flush {
                    flush_pending_batch();
                    let stop_after = VIDEO_SCHEDULER.with(|c| {
                        let mut sched = c.borrow_mut();
                        if sched.pending.is_empty() {
                            std::mem::replace(&mut sched.fc_updating, false)
                        } else {
                            false
                        }
                    });
                    if stop_after {
                        fc_live.end_updating();
                    }
                }
            });
            VIDEO_SCHEDULER.with(|cell| {
                let mut sched = cell.borrow_mut();
                if sched
                    .frame_clock
                    .as_ref()
                    .and_then(glib::WeakRef::upgrade)
                    .is_some_and(|cur| cur == fc)
                {
                    sched.fc_sig = Some(sig);
                } else {
                    fc.disconnect(sig);
                }
            });
        }
        if begin_now {
            fc.begin_updating();
        }
    });

    window.connect_unmap(move |_| {
        let (old_fc_to_end, arm_fallback_timer) = VIDEO_SCHEDULER.with(|cell| {
            let mut sched = cell.borrow_mut();
            let old_end = detach_scheduler_frame_clock(&mut sched);
            if !sched.pending.is_empty() {
                sched.timer_armed = true;
                (old_end, true)
            } else {
                sched.timer_armed = false;
                (old_end, false)
            }
        });
        if let Some(old_fc) = old_fc_to_end {
            old_fc.end_updating();
        }
        if arm_fallback_timer {
            glib::timeout_add_local_once(display_aligned_coalesce_interval(), flush_pending_batch);
        }
    });
}

fn schedule_flush(paintable: &CoalescedPaintable) {
    let imp = paintable.imp();
    if imp.queued.replace(true) {
        return;
    }
    let weak = paintable.downgrade();
    let (should_arm_timer, fc_to_begin) = VIDEO_SCHEDULER.with(|cell| {
        let mut sched = cell.borrow_mut();
        sched.pending.push(weak);
        if sched.timer_armed {
            (false, None)
        } else {
            sched.timer_armed = true;
            if let Some(fc) = sched.frame_clock.as_ref().and_then(glib::WeakRef::upgrade) {
                if !sched.fc_updating {
                    sched.fc_updating = true;
                    (false, Some(fc))
                } else {
                    (false, None)
                }
            } else {
                (true, None)
            }
        }
    });
    if let Some(fc) = fc_to_begin {
        fc.begin_updating();
    } else if should_arm_timer {
        glib::timeout_add_local_once(display_aligned_coalesce_interval(), flush_pending_batch);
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
