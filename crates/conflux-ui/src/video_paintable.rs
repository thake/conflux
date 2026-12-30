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
    surface_ref: Option<glib::WeakRef<gdk::Surface>>,
    enter_mon_sig: Option<glib::SignalHandlerId>,
    toplevel_state_sig: Option<glib::SignalHandlerId>,
    fc_updating: bool,
    fc_suspended: bool,
    fc_stalled: bool,
    fc_watchdog_armed: bool,
    fc_watchdog_gen: u64,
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
            surface_ref: None,
            enter_mon_sig: None,
            toplevel_state_sig: None,
            fc_updating: false,
            fc_suspended: false,
            fc_stalled: false,
            fc_watchdog_armed: false,
            fc_watchdog_gen: 0,
            frame_tick_stride: 2,
            frame_tick_counter: 0,
        }
    }
}

/// If the compositor stops ticking `main_window`'s `FrameClock` (e.g. occluded Wayland toplevel on
/// Sway/Hyprland/older KWin or during Mutter's pre-SUSPENDED grace window), flush via timer after
/// this threshold so visible Pop-Out Screen and Presenter Companion windows never freeze.
const FRAME_CLOCK_STALL_WATCHDOG: Duration = Duration::from_millis(85);

fn arm_frame_clock_watchdog(wd_gen: u64) {
    glib::timeout_add_local_once(FRAME_CLOCK_STALL_WATCHDOG, move || {
        let should_flush = VIDEO_SCHEDULER.with(|cell| {
            let mut sched = cell.borrow_mut();
            if sched.fc_watchdog_gen != wd_gen {
                return false;
            }
            sched.fc_watchdog_armed = false;
            if sched.fc_updating && !sched.fc_suspended && !sched.pending.is_empty() {
                // Switch to display-aligned ~30 Hz timer cadence while occluded so visible
                // Pop-Out / Presenter windows play smoothly instead of choppy 85 ms (~11.7 fps).
                sched.fc_stalled = true;
                true
            } else {
                false
            }
        });
        if should_flush {
            flush_pending_batch();
        }
    });
}

fn next_watchdog_gen(sched: &mut VideoFlushScheduler) -> Option<u64> {
    if !sched.fc_watchdog_armed {
        sched.fc_watchdog_armed = true;
        sched.fc_watchdog_gen = sched.fc_watchdog_gen.wrapping_add(1);
        Some(sched.fc_watchdog_gen)
    } else {
        None
    }
}

thread_local! {
    static VIDEO_SCHEDULER: RefCell<VideoFlushScheduler> =
        const { RefCell::new(VideoFlushScheduler::new()) };
}

fn stride_from_refresh_mhz(refresh_mhz: i32) -> u32 {
    let hz = if refresh_mhz > 10_000 {
        (refresh_mhz as f64) / 1000.0
    } else {
        60.0
    };
    (hz / 30.0).round().clamp(1.0, 8.0) as u32
}

fn detach_surface_signals(sched: &mut VideoFlushScheduler) {
    let old_surf = sched.surface_ref.take().and_then(|w| w.upgrade());
    let enter_sig = sched.enter_mon_sig.take();
    let state_sig = sched.toplevel_state_sig.take();
    if let Some(ref surf) = old_surf {
        if let Some(sig) = enter_sig {
            surf.disconnect(sig);
        }
        if let Some(sig) = state_sig {
            surf.disconnect(sig);
        }
    }
}

fn detach_scheduler_frame_clock(sched: &mut VideoFlushScheduler) -> Option<gdk::FrameClock> {
    detach_surface_signals(sched);
    sched.fc_suspended = false;
    sched.fc_stalled = false;
    sched.fc_watchdog_armed = false;
    sched.fc_watchdog_gen = sched.fc_watchdog_gen.wrapping_add(1);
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

fn set_frame_clock_suspended(suspended: bool) {
    let (fc_to_end, fc_to_begin, arm_fallback_timer, wd_to_arm) = VIDEO_SCHEDULER.with(|cell| {
        let mut sched = cell.borrow_mut();
        if sched.fc_suspended == suspended {
            return (None, None, false, None);
        }
        sched.fc_suspended = suspended;
        sched.fc_stalled = false;
        if suspended {
            sched.fc_watchdog_armed = false;
            sched.fc_watchdog_gen = sched.fc_watchdog_gen.wrapping_add(1);
            let fc_end = if std::mem::replace(&mut sched.fc_updating, false) {
                sched.frame_clock.as_ref().and_then(glib::WeakRef::upgrade)
            } else {
                None
            };
            let arm = if !sched.pending.is_empty() {
                sched.timer_armed = true;
                true
            } else {
                sched.timer_armed = false;
                false
            };
            (fc_end, None, arm, None)
        } else {
            let (fc_begin, wd) = if !sched.pending.is_empty() && !sched.fc_updating {
                if let Some(fc) = sched.frame_clock.as_ref().and_then(glib::WeakRef::upgrade) {
                    sched.fc_updating = true;
                    sched.timer_armed = true;
                    (Some(fc), next_watchdog_gen(&mut sched))
                } else {
                    (None, None)
                }
            } else {
                (None, None)
            };
            (None, fc_begin, false, wd)
        }
    });
    if let Some(fc) = fc_to_end {
        fc.end_updating();
    }
    if let Some(fc) = fc_to_begin {
        fc.begin_updating();
    }
    if let Some(wd_gen) = wd_to_arm {
        arm_frame_clock_watchdog(wd_gen);
    }
    if arm_fallback_timer {
        glib::timeout_add_local_once(display_aligned_coalesce_interval(), flush_pending_batch);
    }
}

/// Binds video redraw coalescing to the mapped window's `gdk::FrameClock` so flushes occur
/// phase-locked to compositor vsync (every Nth frame tick targeting ~30 Hz for multi-tile
/// efficiency, with zero timer-phase beat drift on 60/120/144 Hz displays). Dynamically updates
/// tick stride when moved across mixed-refresh-rate monitors (`enter-monitor`), and automatically
/// falls back to the display-aligned GLib timer while unmapped OR minimized/suspended on Wayland
/// so Presenter Companion and Pop-Out Screen windows never freeze.
pub(crate) fn bind_window_frame_clock(window: &impl IsA<gtk4::Widget>) {
    let win_w = window.downgrade();
    window.connect_map(move |_| {
        let Some(w) = win_w.upgrade() else {
            return;
        };
        let Some(fc) = w.frame_clock() else {
            return;
        };
        let surface_opt = w.native().and_then(|n| n.surface());
        let monitor = surface_opt
            .as_ref()
            .and_then(|s| w.display().monitor_at_surface(s))
            .or_else(|| {
                w.display()
                    .monitors()
                    .item(0)
                    .and_then(|o| o.downcast::<gdk::Monitor>().ok())
            });
        let stride = stride_from_refresh_mhz(monitor.map(|m| m.refresh_rate()).unwrap_or(60_000));
        let initially_suspended = surface_opt
            .as_ref()
            .and_then(|s| s.downcast_ref::<gdk::Toplevel>())
            .is_some_and(|tl| {
                tl.state()
                    .intersects(gdk::ToplevelState::MINIMIZED | gdk::ToplevelState::SUSPENDED)
            });

        let (old_fc_to_end, need_connect, begin_now, map_wd) = VIDEO_SCHEDULER.with(|cell| {
            let mut sched = cell.borrow_mut();
            let same_fc = sched
                .frame_clock
                .as_ref()
                .and_then(glib::WeakRef::upgrade)
                .is_some_and(|existing| existing == fc);
            sched.frame_tick_stride = stride;
            sched.fc_suspended = initially_suspended;
            sched.fc_stalled = false;
            if same_fc && sched.fc_sig.is_some() {
                let (begin, wd) =
                    if !initially_suspended && !sched.pending.is_empty() && !sched.fc_updating {
                        sched.fc_updating = true;
                        sched.timer_armed = true;
                        (true, next_watchdog_gen(&mut sched))
                    } else {
                        (false, None)
                    };
                (None, false, begin, wd)
            } else {
                let old_end = detach_scheduler_frame_clock(&mut sched);
                sched.frame_clock = Some(fc.downgrade());
                sched.fc_suspended = initially_suspended;
                let (begin, wd) = if !initially_suspended && !sched.pending.is_empty() {
                    sched.fc_updating = true;
                    sched.timer_armed = true;
                    (true, next_watchdog_gen(&mut sched))
                } else {
                    (false, None)
                };
                (old_end, true, begin, wd)
            }
        });
        if let Some(old_fc) = old_fc_to_end {
            old_fc.end_updating();
        }
        if need_connect {
            let sig = fc.connect_update(|fc_live| {
                let (should_flush, should_stop, rearm_wd) = VIDEO_SCHEDULER.with(|cell| {
                    let mut sched = cell.borrow_mut();
                    // Live compositor vsync tick arrived — exit stalled mode and cancel prior watchdog.
                    sched.fc_stalled = false;
                    sched.fc_watchdog_gen = sched.fc_watchdog_gen.wrapping_add(1);
                    sched.fc_watchdog_armed = false;
                    if sched.pending.is_empty() || sched.fc_suspended {
                        if sched.pending.is_empty() {
                            sched.timer_armed = false;
                        }
                        let stop = std::mem::replace(&mut sched.fc_updating, false);
                        return (false, stop, None);
                    }
                    sched.frame_tick_counter = sched.frame_tick_counter.wrapping_add(1);
                    let due = sched
                        .frame_tick_counter
                        .is_multiple_of(sched.frame_tick_stride.max(1));
                    // If this vsync tick skips flushing (`due == false`), re-arm the stall watchdog
                    // immediately so occlusion right after a non-flushing tick never stalls forever.
                    let rearm = if !due {
                        next_watchdog_gen(&mut sched)
                    } else {
                        None
                    };
                    (due, false, rearm)
                });
                if let Some(wd_gen) = rearm_wd {
                    arm_frame_clock_watchdog(wd_gen);
                }
                if should_stop {
                    fc_live.end_updating();
                    return;
                }
                if should_flush {
                    flush_pending_batch();
                    let stop_after = VIDEO_SCHEDULER.with(|c| {
                        let mut sched = c.borrow_mut();
                        if sched.pending.is_empty() || sched.fc_suspended {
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
            let (enter_sig, state_sig) = if let Some(ref surf) = surface_opt {
                let es = surf.connect_enter_monitor(|_, mon| {
                    let new_stride = stride_from_refresh_mhz(mon.refresh_rate());
                    VIDEO_SCHEDULER.with(|cell| {
                        cell.borrow_mut().frame_tick_stride = new_stride;
                    });
                });
                let ss = surf.downcast_ref::<gdk::Toplevel>().map(|tl| {
                    tl.connect_state_notify(|t| {
                        let paused = t.state().intersects(
                            gdk::ToplevelState::MINIMIZED | gdk::ToplevelState::SUSPENDED,
                        );
                        set_frame_clock_suspended(paused);
                    })
                });
                (Some(es), ss)
            } else {
                (None, None)
            };
            VIDEO_SCHEDULER.with(|cell| {
                let mut sched = cell.borrow_mut();
                if sched
                    .frame_clock
                    .as_ref()
                    .and_then(glib::WeakRef::upgrade)
                    .is_some_and(|cur| cur == fc)
                {
                    sched.fc_sig = Some(sig);
                    sched.surface_ref = surface_opt.as_ref().map(ObjectExt::downgrade);
                    sched.enter_mon_sig = enter_sig;
                    sched.toplevel_state_sig = state_sig;
                } else {
                    fc.disconnect(sig);
                    if let Some(ref surf) = surface_opt {
                        if let Some(es) = enter_sig {
                            surf.disconnect(es);
                        }
                        if let Some(ss) = state_sig {
                            surf.disconnect(ss);
                        }
                    }
                }
            });
        }
        if begin_now {
            fc.begin_updating();
        }
        if let Some(wd_gen) = map_wd {
            arm_frame_clock_watchdog(wd_gen);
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
    let (should_arm_timer, fc_to_begin, watchdog_gen) = VIDEO_SCHEDULER.with(|cell| {
        let mut sched = cell.borrow_mut();
        sched.pending.push(weak);
        if sched.timer_armed {
            (false, None, None)
        } else {
            sched.timer_armed = true;
            if !sched.fc_suspended
                && !sched.fc_stalled
                && let Some(fc) = sched.frame_clock.as_ref().and_then(glib::WeakRef::upgrade)
            {
                let wd = next_watchdog_gen(&mut sched);
                if !sched.fc_updating {
                    sched.fc_updating = true;
                    (false, Some(fc), wd)
                } else {
                    (false, None, wd)
                }
            } else {
                (true, None, None)
            }
        }
    });
    if let Some(fc) = fc_to_begin {
        fc.begin_updating();
    } else if should_arm_timer {
        glib::timeout_add_local_once(display_aligned_coalesce_interval(), flush_pending_batch);
    }
    if let Some(wd_gen) = watchdog_gen {
        arm_frame_clock_watchdog(wd_gen);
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

    static GLIB_MAIN_CTX_LOCK: std::sync::Mutex<()> = std::sync::Mutex::new(());

    #[test]
    fn coalesced_paintable_flushes_first_frame_then_batches_burst_at_30hz() {
        let _ctx_guard = GLIB_MAIN_CTX_LOCK.lock().unwrap_or_else(|e| e.into_inner());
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

    #[test]
    fn frame_clock_stall_watchdog_flushes_pending_paintable_when_ticks_stall() {
        let _ctx_guard = GLIB_MAIN_CTX_LOCK.lock().unwrap_or_else(|e| e.into_inner());
        let mock: MockPaintable = glib::Object::new();
        let wrapped = CoalescedPaintable::new(mock.clone().upcast());
        // Flush first frame so subsequent invalidations go through the scheduler.
        mock.invalidate_contents();

        let flushes = Rc::new(Cell::new(0u32));
        let flushes_cb = Rc::clone(&flushes);
        wrapped.connect_invalidate_contents(move |_| {
            flushes_cb.set(flushes_cb.get() + 1);
        });

        // Simulate an occluded Wayland toplevel where FrameClock is `fc_updating = true`
        // and NOT marked suspended, yet the compositor stops delivering frame ticks.
        let wd_gen = VIDEO_SCHEDULER.with(|cell| {
            let mut sched = cell.borrow_mut();
            sched.pending.clear();
            sched.fc_updating = true;
            sched.fc_suspended = false;
            sched.fc_stalled = false;
            sched.fc_watchdog_armed = false;
            sched.timer_armed = true;
            wrapped.imp().dirty_contents.set(true);
            sched.pending.push(wrapped.downgrade());
            next_watchdog_gen(&mut sched).expect("watchdog gen should arm")
        });
        arm_frame_clock_watchdog(wd_gen);

        let ctx = glib::MainContext::default();
        let deadline = std::time::Instant::now() + Duration::from_millis(250);
        while flushes.get() == 0 && std::time::Instant::now() < deadline {
            while ctx.iteration(false) {}
            std::thread::sleep(Duration::from_millis(5));
        }

        let stalled = VIDEO_SCHEDULER.with(|cell| {
            let mut sched = cell.borrow_mut();
            let s = sched.fc_stalled;
            // Reset thread-local scheduler cleanly for subsequent tests.
            sched.fc_updating = false;
            sched.fc_stalled = false;
            sched.fc_watchdog_armed = false;
            sched.timer_armed = false;
            sched.pending.clear();
            s
        });
        assert!(
            stalled,
            "stall watchdog must transition fc_stalled=true after 85 ms without FrameClock ticks"
        );
        assert_eq!(
            flushes.get(),
            1,
            "stall watchdog must flush pending paintable so Pop-Out/Presenter windows never freeze"
        );
    }
}
