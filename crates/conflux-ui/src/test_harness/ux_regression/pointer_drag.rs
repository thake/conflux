//! Real OS/compositor-level interactive mouse drag driver for headless UX regression tests.
//!
//! Dispatches genuine pointer motion, left-button press, incremental drag steps, and release
//! events through the isolated headless display server — never touching the user's real desktop:
//! - On headless GNOME Shell Wayland (`CONFLUX_HEADLESS_COMPOSITOR_BUS`), uses Mutter's
//!   `org.gnome.Mutter.RemoteDesktop` D-Bus interface directly on the isolated compositor bus
//!   with closed-loop pointer positioning via `EventControllerMotion` (`PropagationPhase::Capture`).
//! - On headless Xvfb X11 (`DISPLAY`), uses `libX11` + `libXtst` (`XTestFakeMotionEvent` /
//!   `XTestFakeButtonEvent`) on a background thread while the GTK4 main loop actively pumps input.

use gtk4::prelude::*;
use gtk4::{gio, glib};
use std::cell::Cell;
use std::rc::Rc;
use std::time::Duration;

const BTN_LEFT: i32 = 272; // Linux input-event-codes.h BTN_LEFT (0x110)

pub(super) fn find_paned_separator(paned: &gtk4::Paned) -> Option<gtk4::Widget> {
    let start = paned.start_child();
    let end = paned.end_child();
    let mut fallback = None;
    let mut c = paned.first_child();
    while let Some(child) = c {
        if child.css_name() == "separator" {
            return Some(child);
        }
        if start.as_ref() != Some(&child) && end.as_ref() != Some(&child) {
            fallback = Some(child.clone());
        }
        c = child.next_sibling();
    }
    fallback
}

/// Performs a genuine interactive mouse drag starting on the exact center of `paned`'s separator
/// handle and dragging smoothly by `(dx, dy)` logical pixels.
pub(super) async fn interactive_mouse_drag_paned(
    window: &gtk4::ApplicationWindow,
    paned: &gtk4::Paned,
    dx: f64,
    dy: f64,
) -> Result<String, String> {
    interactive_mouse_drag_paned_segments(window, paned, &[(dx, dy, 0)]).await
}

/// Performs a genuine multi-segment interactive mouse drag on `paned`'s separator handle while
/// continuously holding the left mouse button down across all `(dx, dy, pause_after_ms)` segments
/// (testing mid-drag pauses without losing the pointer grab).
pub(super) async fn interactive_mouse_drag_paned_segments(
    window: &gtk4::ApplicationWindow,
    paned: &gtk4::Paned,
    segments: &[(f64, f64, u64)],
) -> Result<String, String> {
    let sep = find_paned_separator(paned)
        .ok_or_else(|| "missing GtkPaned separator widget".to_string())?;
    let (sep_w, sep_h) = (sep.width(), sep.height());
    if sep_w <= 0 || sep_h <= 0 {
        return Err(format!("separator not allocated ({sep_w}x{sep_h})"));
    }
    let win_pt = sep
        .compute_point(
            window,
            &gtk4::graphene::Point::new(sep_w as f32 * 0.5, sep_h as f32 * 0.5),
        )
        .ok_or_else(|| "separator compute_point failed".to_string())?;
    let target_wx = win_pt.x() as f64;
    let target_wy = win_pt.y() as f64;

    if let Ok(bus_addr) = std::env::var("CONFLUX_HEADLESS_COMPOSITOR_BUS")
        && !bus_addr.trim().is_empty()
    {
        return drag_via_mutter_remote_desktop(&bus_addr, window, target_wx, target_wy, segments)
            .await;
    }
    if std::env::var("DISPLAY")
        .map(|d| !d.trim().is_empty())
        .unwrap_or(false)
    {
        return drag_via_x11_xtest(window, target_wx, target_wy, segments).await;
    }
    Err("no headless pointer backend available (neither CONFLUX_HEADLESS_COMPOSITOR_BUS nor DISPLAY)".into())
}

async fn drag_via_mutter_remote_desktop(
    bus_addr: &str,
    window: &gtk4::ApplicationWindow,
    target_wx: f64,
    target_wy: f64,
    segments: &[(f64, f64, u64)],
) -> Result<String, String> {
    let conn = gio::DBusConnection::for_address_future(
        bus_addr,
        gio::DBusConnectionFlags::AUTHENTICATION_CLIENT
            | gio::DBusConnectionFlags::MESSAGE_BUS_CONNECTION,
        None::<&gio::DBusAuthObserver>,
    )
    .await
    .map_err(|e| format!("DBusConnection({bus_addr}) failed: {e}"))?;

    let mut session_path = None;
    let mut last_err = String::new();
    for _ in 0..10 {
        match conn
            .call_future(
                Some("org.gnome.Mutter.RemoteDesktop"),
                "/org/gnome/Mutter/RemoteDesktop",
                "org.gnome.Mutter.RemoteDesktop",
                "CreateSession",
                None,
                None,
                gio::DBusCallFlags::NONE,
                3000,
            )
            .await
        {
            Ok(v) => {
                if let Some(p) = v.child_value(0).str() {
                    session_path = Some(p.to_string());
                    break;
                }
            }
            Err(e) => {
                last_err = e.to_string();
                glib::timeout_future(Duration::from_millis(120)).await;
            }
        }
    }
    let session_path = session_path
        .ok_or_else(|| format!("Mutter RemoteDesktop CreateSession failed: {last_err}"))?;

    conn.call_future(
        Some("org.gnome.Mutter.RemoteDesktop"),
        &session_path,
        "org.gnome.Mutter.RemoteDesktop.Session",
        "Start",
        None,
        None,
        gio::DBusCallFlags::NONE,
        3000,
    )
    .await
    .map_err(|e| format!("RemoteDesktop Start failed: {e}"))?;

    // Track real Wayland wl_pointer coordinates delivered to our GTK4 ApplicationWindow.
    let cur_pos: Rc<Cell<Option<(f64, f64)>>> = Rc::new(Cell::new(None));
    let motion = gtk4::EventControllerMotion::new();
    motion.set_propagation_phase(gtk4::PropagationPhase::Capture);
    let pos_enter = Rc::clone(&cur_pos);
    motion.connect_enter(move |_, x, y| pos_enter.set(Some((x, y))));
    let pos_move = Rc::clone(&cur_pos);
    motion.connect_motion(move |_, x, y| pos_move.set(Some((x, y))));
    window.add_controller(motion.clone());

    let move_rel = |rx: f64, ry: f64| {
        let c = conn.clone();
        let sp = session_path.clone();
        async move {
            c.call_future(
                Some("org.gnome.Mutter.RemoteDesktop"),
                &sp,
                "org.gnome.Mutter.RemoteDesktop.Session",
                "NotifyPointerMotionRelative",
                Some(&(rx, ry).to_variant()),
                None,
                gio::DBusCallFlags::NONE,
                3000,
            )
            .await
            .map(|_| ())
            .map_err(|e| format!("NotifyPointerMotionRelative({rx:.1},{ry:.1}): {e}"))
        }
    };
    let set_btn = |pressed: bool| {
        let c = conn.clone();
        let sp = session_path.clone();
        async move {
            c.call_future(
                Some("org.gnome.Mutter.RemoteDesktop"),
                &sp,
                "org.gnome.Mutter.RemoteDesktop.Session",
                "NotifyPointerButton",
                Some(&(BTN_LEFT, pressed).to_variant()),
                None,
                gio::DBusCallFlags::NONE,
                3000,
            )
            .await
            .map(|_| ())
            .map_err(|e| format!("NotifyPointerButton({pressed}): {e}"))
        }
    };

    let res: Result<String, String> = async {
        // Park pointer inside the window on the 1280x800 virtual monitor so GTK4 reports its exact
        // current window-local coordinates.
        move_rel(-2000.0, -2000.0).await?;
        glib::timeout_future(Duration::from_millis(20)).await;
        for (px, py) in [(640.0, 400.0), (-200.0, 0.0), (200.0, -150.0)] {
            move_rel(px, py).await?;
            glib::timeout_future(Duration::from_millis(35)).await;
            if cur_pos.get().is_some() {
                break;
            }
        }
        let Some((mut cx, mut cy)) = cur_pos.get() else {
            return Err("Wayland pointer never entered ApplicationWindow".into());
        };

        // Closed-loop servo to the exact separator center (handles any compositor accel/offset).
        for _ in 0..8 {
            let err_x = target_wx - cx;
            let err_y = target_wy - cy;
            if err_x.abs() <= 1.2 && err_y.abs() <= 1.2 {
                break;
            }
            move_rel(err_x, err_y).await?;
            glib::timeout_future(Duration::from_millis(25)).await;
            if let Some((nx, ny)) = cur_pos.get() {
                cx = nx;
                cy = ny;
            }
        }
        let start_seen = (cx, cy);
        if (target_wx - cx).abs() > 3.0 || (target_wy - cy).abs() > 3.0 {
            return Err(format!(
                "pointer missed separator center: target=({target_wx:.1},{target_wy:.1}) actual=({cx:.1},{cy:.1})"
            ));
        }

        // Press left mouse button on the separator handle, drag smoothly across all segments
        // (preserving the continuous button press across any mid-drag pauses), then release.
        set_btn(true).await?;
        glib::timeout_future(Duration::from_millis(30)).await;
        let steps = 12;
        for &(dx, dy, pause_after_ms) in segments {
            let step_dx = dx / f64::from(steps);
            let step_dy = dy / f64::from(steps);
            for _ in 0..steps {
                move_rel(step_dx, step_dy).await?;
                glib::timeout_future(Duration::from_millis(14)).await;
            }
            if pause_after_ms > 0 {
                glib::timeout_future(Duration::from_millis(pause_after_ms)).await;
            }
        }
        glib::timeout_future(Duration::from_millis(25)).await;
        let end_seen = cur_pos.get().unwrap_or(start_seen);
        set_btn(false).await?;
        glib::timeout_future(Duration::from_millis(25)).await;

        Ok(format!(
            "wayland target=({target_wx:.0},{target_wy:.0}) start=({:.0},{:.0}) end=({:.0},{:.0})",
            start_seen.0, start_seen.1, end_seen.0, end_seen.1
        ))
    }
    .await;

    let _ = conn
        .call_future(
            Some("org.gnome.Mutter.RemoteDesktop"),
            &session_path,
            "org.gnome.Mutter.RemoteDesktop.Session",
            "Stop",
            None,
            None,
            gio::DBusCallFlags::NONE,
            2000,
        )
        .await;
    window.remove_controller(&motion);
    res
}

async fn drag_via_x11_xtest(
    window: &gtk4::ApplicationWindow,
    target_wx: f64,
    target_wy: f64,
    segments: &[(f64, f64, u64)],
) -> Result<String, String> {
    let (tx, ty) = window.surface_transform();
    let surf = window
        .surface()
        .ok_or_else(|| "window has no GdkSurface".to_string())?;
    let scale = surf.scale_factor().max(1) as f64;
    let surf_w = (surf.width() as f64 * scale).round() as i32;
    let surf_h = (surf.height() as f64 * scale).round() as i32;
    let start_x = ((target_wx + tx) * scale).round() as i32;
    let start_y = ((target_wy + ty) * scale).round() as i32;
    let seg_spec = segments
        .iter()
        .map(|(dx, dy, pause_ms)| {
            format!(
                "{},{},{}",
                (*dx * scale).round() as i32,
                (*dy * scale).round() as i32,
                pause_ms
            )
        })
        .collect::<Vec<_>>()
        .join(";");

    let py_script = r#"
import ctypes, sys, time
from ctypes import c_void_p, c_int, c_uint, c_ulong, c_bool, POINTER, byref, Structure

surf_w, surf_h, x0, y0 = [int(a) for a in sys.argv[1:5]]
seg_spec = sys.argv[5]
segments = [[int(v) for v in part.split(",")] for part in seg_spec.split(";") if part]
x11 = ctypes.CDLL("libX11.so.6")
xtst = ctypes.CDLL("libXtst.so.6")

class XWindowAttributes(Structure):
    _fields_ = [
        ("x", c_int), ("y", c_int), ("width", c_int), ("height", c_int),
        ("border_width", c_int), ("depth", c_int), ("visual", c_void_p),
        ("root", c_ulong), ("c_class", c_int), ("bit_gravity", c_int),
        ("win_gravity", c_int), ("backing_store", c_int),
        ("backing_planes", c_ulong), ("backing_pixel", c_ulong),
        ("save_under", c_int), ("colormap", c_ulong), ("map_installed", c_int),
        ("map_state", c_int), ("all_event_masks", c_ulong),
        ("your_event_mask", c_ulong), ("do_not_propagate_mask", c_ulong),
        ("override_redirect", c_int), ("screen", c_void_p),
    ]

x11.XOpenDisplay.argtypes = [ctypes.c_char_p]
x11.XOpenDisplay.restype = c_void_p
x11.XDefaultRootWindow.argtypes = [c_void_p]
x11.XDefaultRootWindow.restype = c_ulong
x11.XQueryTree.argtypes = [c_void_p, c_ulong, POINTER(c_ulong), POINTER(c_ulong), POINTER(POINTER(c_ulong)), POINTER(c_uint)]
x11.XQueryTree.restype = c_int
x11.XGetWindowAttributes.argtypes = [c_void_p, c_ulong, POINTER(XWindowAttributes)]
x11.XGetWindowAttributes.restype = c_int
x11.XTranslateCoordinates.argtypes = [c_void_p, c_ulong, c_ulong, c_int, c_int, POINTER(c_int), POINTER(c_int), POINTER(c_ulong)]
x11.XTranslateCoordinates.restype = c_int
x11.XFree.argtypes = [c_void_p]
x11.XFlush.argtypes = [c_void_p]
x11.XSync.argtypes = [c_void_p, c_bool]
x11.XCloseDisplay.argtypes = [c_void_p]
xtst.XTestFakeMotionEvent.argtypes = [c_void_p, c_int, c_int, c_int, c_ulong]
xtst.XTestFakeButtonEvent.argtypes = [c_void_p, c_uint, c_int, c_ulong]

dpy = x11.XOpenDisplay(None)
if not dpy:
    sys.stderr.write("XOpenDisplay(None) failed\n")
    sys.exit(2)
root = x11.XDefaultRootWindow(dpy)

best = None
def walk(win):
    global best
    r_ret, p_ret, children, n = c_ulong(), c_ulong(), POINTER(c_ulong)(), c_uint()
    if not x11.XQueryTree(dpy, win, byref(r_ret), byref(p_ret), byref(children), byref(n)):
        return
    try:
        for i in range(n.value):
            cw = children[i]
            attr = XWindowAttributes()
            if x11.XGetWindowAttributes(dpy, cw, byref(attr)) and attr.map_state == 2 and attr.c_class == 1:
                diff = abs(attr.width - surf_w) + abs(attr.height - surf_h)
                score = (diff, -(attr.width * attr.height))
                if best is None or score < best[0]:
                    best = (score, cw, attr.width, attr.height)
            walk(cw)
    finally:
        if children:
            x11.XFree(children)

walk(root)
if best is None:
    x11.XCloseDisplay(dpy)
    sys.stderr.write("no mapped X11 window found\n")
    sys.exit(3)

_, target_win, tw, th = best
rx, ry, child = c_int(), c_int(), c_ulong()
x11.XTranslateCoordinates(dpy, target_win, root, 0, 0, byref(rx), byref(ry), byref(child))
ox, oy = rx.value, ry.value

cur_x, cur_y = ox + x0, oy + y0
xtst.XTestFakeMotionEvent(dpy, -1, cur_x, cur_y, 0)
x11.XFlush(dpy)
time.sleep(0.03)
xtst.XTestFakeButtonEvent(dpy, 1, 1, 0)
x11.XFlush(dpy)
time.sleep(0.03)
steps = 12
for sdx, sdy, pause_ms in segments:
    sx, sy = cur_x, cur_y
    ex, ey = cur_x + sdx, cur_y + sdy
    for i in range(1, steps + 1):
        mx = int(round(sx + (ex - sx) * i / steps))
        my = int(round(sy + (ey - sy) * i / steps))
        xtst.XTestFakeMotionEvent(dpy, -1, mx, my, 0)
        x11.XFlush(dpy)
        time.sleep(0.014)
    cur_x, cur_y = ex, ey
    if pause_ms > 0:
        time.sleep(pause_ms / 1000.0)
time.sleep(0.025)
xtst.XTestFakeButtonEvent(dpy, 1, 0, 0)
x11.XSync(dpy, False)
x11.XCloseDisplay(dpy)
print(f"x11 win={tw}x{th}@({ox},{oy}) drag=({ox+x0},{oy+y0})->({cur_x},{cur_y})")
"#;
    let (tx_done, rx_done) = async_channel::bounded::<Result<String, String>>(1);
    std::thread::spawn(move || {
        let out = std::process::Command::new("python3")
            .args([
                "-c",
                py_script,
                &surf_w.to_string(),
                &surf_h.to_string(),
                &start_x.to_string(),
                &start_y.to_string(),
                &seg_spec,
            ])
            .output();
        let res = match out {
            Ok(o) if o.status.success() => {
                Ok(String::from_utf8_lossy(&o.stdout).trim().to_string())
            }
            Ok(o) => Err(format!(
                "python3 XTest failed ({:?}): {}",
                o.status.code(),
                String::from_utf8_lossy(&o.stderr).trim()
            )),
            Err(e) => Err(format!("spawn python3 failed: {e}")),
        };
        let _ = tx_done.send_blocking(res);
    });
    rx_done
        .recv()
        .await
        .map_err(|e| format!("drag channel error: {e}"))?
}
