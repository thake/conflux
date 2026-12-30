//! Portable Linux desktop environment, display, portal, and power-inhibition helpers.
//!
//! Avoids GNOME/Mutter-only assumptions (`gsettings`, `org.gnome.SessionManager`, fixed 1080p
//! monitor sizes) so Conflux behaves cleanly on GNOME, KDE Plasma, Sway, Hyprland, XFCE,
//! Cinnamon, MATE, i3, X11, Wayland, and fractional-scaled displays.

use std::sync::atomic::{AtomicBool, AtomicU8, Ordering};

use gtk4::gdk;
use gtk4::gio;
use gtk4::glib;
use gtk4::prelude::*;
use tracing::{debug, info, warn};

/// Returns `true` when running on GNOME / Mutter under Wayland (where the unmap +
/// `fullscreen_on_monitor` + `unfullscreen` + `maximize` workaround is needed to anchor a window
/// onto a second monitor).
pub(crate) fn is_gnome_wayland() -> bool {
    let is_wayland = std::env::var_os("WAYLAND_DISPLAY").is_some()
        || std::env::var("XDG_SESSION_TYPE")
            .ok()
            .is_some_and(|s| s.eq_ignore_ascii_case("wayland"));
    if !is_wayland {
        return false;
    }
    let desk = std::env::var("XDG_CURRENT_DESKTOP")
        .or_else(|_| std::env::var("XDG_SESSION_DESKTOP"))
        .unwrap_or_default()
        .to_ascii_lowercase();
    desk.contains("gnome") || desk.contains("ubuntu") || desk.contains("pantheon")
}

/// Returns `true` when running under a tiling Wayland/X11 window manager (Sway, Hyprland, i3,
/// bspwm, river, dwm, qtile, awesome) where fighting window geometry with maximize/fullscreen
/// dances degrades UX.
pub(crate) fn is_tiling_wm() -> bool {
    if std::env::var_os("SWAYSOCK").is_some()
        || std::env::var_os("HYPRLAND_INSTANCE_SIGNATURE").is_some()
        || std::env::var_os("I3SOCK").is_some()
    {
        return true;
    }
    let desk = std::env::var("XDG_CURRENT_DESKTOP")
        .or_else(|_| std::env::var("XDG_SESSION_DESKTOP"))
        .unwrap_or_default()
        .to_ascii_lowercase();
    [
        "sway", "hyprland", "i3", "bspwm", "river", "dwm", "qtile", "awesome",
    ]
    .iter()
    .any(|wm| desk.contains(wm))
}

/// Returns the fractional display scale (`f64`, e.g. `1.25` / `1.5` / `2.0`) on GTK 4.14+
/// via the dynamic GObject `"scale"` property, falling back cleanly to integer `scale_factor()`
/// on GTK 4.12 so Conflux compiles and runs across Debian/Ubuntu LTS and bleeding-edge distros.
pub(crate) fn monitor_fractional_scale(m: &gdk::Monitor) -> f64 {
    if m.find_property("scale").is_some() {
        let s = m.property::<f64>("scale");
        if s.is_finite() && s >= 1.0 {
            return s;
        }
    }
    f64::from(m.scale_factor().max(1))
}

fn clamp_window_size_for_workarea(
    preferred_w: i32,
    preferred_h: i32,
    min_w: i32,
    min_h: i32,
    mon_w: i32,
    mon_h: i32,
) -> (i32, i32) {
    if mon_w <= 0 || mon_h <= 0 {
        return (preferred_w, preferred_h);
    }
    // Leave room for desktop panels/docks (~90% width, ~86% height), never exceeding the
    // monitor's logical work area even on 1366×768@150% or 1920×1080@200% screens.
    let max_w = (((mon_w as f64) * 0.90).round() as i32).max(320);
    let max_h = (((mon_h as f64) * 0.86).round() as i32).max(240);
    let eff_min_w = min_w.min(max_w);
    let eff_min_h = min_h.min(max_h);
    let w = preferred_w.min(max_w).max(eff_min_w);
    let h = preferred_h.min(max_h).max(eff_min_h);
    (w, h)
}

/// Clamps preferred initial window dimensions `(preferred_w, preferred_h)` to fit comfortably
/// (~88%) inside the primary monitor's logical work area, preventing clipping on 1366×768 or
/// 125%–150% fractional-scaled laptop screens.
pub(crate) fn clamp_window_size_to_monitor(
    preferred_w: i32,
    preferred_h: i32,
    min_w: i32,
    min_h: i32,
) -> (i32, i32) {
    let Some(display) = gdk::Display::default() else {
        return (preferred_w, preferred_h);
    };
    let monitors = display.monitors();
    let Some(mon) = monitors
        .item(0)
        .and_then(|o| o.downcast::<gdk::Monitor>().ok())
    else {
        return (preferred_w, preferred_h);
    };
    let geom = mon.geometry();
    clamp_window_size_for_workarea(
        preferred_w,
        preferred_h,
        min_w,
        min_h,
        geom.width(),
        geom.height(),
    )
}

/// Exports a Freedesktop portal parent window identifier (`"x11:<hex_xid>"` on X11 or
/// `"wayland:<handle>"` on Wayland) for `window` using runtime GTK4 backend symbols, falling
/// back cleanly to `None` when running headless/Xvfb or if export is unsupported.
pub(crate) fn export_window_identifier<F>(window: &impl IsA<gtk4::Widget>, callback: F)
where
    F: FnOnce(Option<String>) + 'static,
{
    let Some(surface) = window.native().and_then(|n| n.surface()) else {
        callback(None);
        return;
    };
    #[cfg(target_os = "linux")]
    {
        use std::ffi::{CStr, c_char, c_int, c_ulong, c_void};

        const RTLD_DEFAULT: *mut c_void = std::ptr::null_mut();
        unsafe extern "C" {
            fn dlsym(handle: *mut c_void, symbol: *const c_char) -> *mut c_void;
            fn g_type_check_instance_is_a(instance: *mut c_void, iface_type: usize) -> c_int;
        }
        let surf_ptr: *mut c_void = surface.as_ptr() as *mut c_void;

        // 1. X11 backend (`gdk_x11_surface_get_xid`)
        unsafe {
            let fn_type = dlsym(RTLD_DEFAULT, c"gdk_x11_surface_get_type".as_ptr());
            let fn_xid = dlsym(RTLD_DEFAULT, c"gdk_x11_surface_get_xid".as_ptr());
            if !fn_type.is_null() && !fn_xid.is_null() {
                let get_type: unsafe extern "C" fn() -> usize = std::mem::transmute(fn_type);
                if g_type_check_instance_is_a(surf_ptr, get_type()) != 0 {
                    let get_xid: unsafe extern "C" fn(*mut c_void) -> c_ulong =
                        std::mem::transmute(fn_xid);
                    let xid = get_xid(surf_ptr);
                    if xid != 0 {
                        callback(Some(format!("x11:{xid:x}")));
                        return;
                    }
                }
            }
        }

        // 2. Wayland backend (`gdk_wayland_toplevel_export_handle`)
        unsafe {
            let fn_type = dlsym(RTLD_DEFAULT, c"gdk_wayland_toplevel_get_type".as_ptr());
            let fn_export = dlsym(RTLD_DEFAULT, c"gdk_wayland_toplevel_export_handle".as_ptr());
            if !fn_type.is_null() && !fn_export.is_null() {
                let get_type: unsafe extern "C" fn() -> usize = std::mem::transmute(fn_type);
                if g_type_check_instance_is_a(surf_ptr, get_type()) != 0 {
                    type WaylandExportCb =
                        unsafe extern "C" fn(*mut c_void, *const c_char, *mut c_void);
                    type ExportFn = unsafe extern "C" fn(
                        *mut c_void,
                        WaylandExportCb,
                        *mut c_void,
                        Option<unsafe extern "C" fn(*mut c_void)>,
                    ) -> c_int;
                    struct CbBox {
                        cb: Option<Box<dyn FnOnce(Option<String>)>>,
                    }
                    unsafe extern "C" fn on_exported(
                        _toplevel: *mut c_void,
                        handle: *const c_char,
                        user_data: *mut c_void,
                    ) {
                        if user_data.is_null() {
                            return;
                        }
                        let boxed = unsafe { &mut *(user_data as *mut CbBox) };
                        let ident = if handle.is_null() {
                            None
                        } else {
                            let s = unsafe { CStr::from_ptr(handle) }.to_string_lossy();
                            (!s.is_empty()).then(|| format!("wayland:{s}"))
                        };
                        if let Some(cb) = boxed.cb.take() {
                            cb(ident);
                        }
                    }
                    unsafe extern "C" fn destroy_cb(user_data: *mut c_void) {
                        if !user_data.is_null() {
                            let mut boxed = unsafe { Box::from_raw(user_data as *mut CbBox) };
                            if let Some(cb) = boxed.cb.take() {
                                cb(None);
                            }
                        }
                    }
                    let export_handle: ExportFn = std::mem::transmute(fn_export);
                    let raw_box = Box::into_raw(Box::new(CbBox {
                        cb: Some(Box::new(callback)),
                    }));
                    let ok = export_handle(
                        surf_ptr,
                        on_exported,
                        raw_box as *mut c_void,
                        Some(destroy_cb),
                    );
                    if ok != 0 {
                        return;
                    }
                    // `destroy_cb` is NOT called when `export_handle` returns FALSE: clean up now.
                    let mut boxed = Box::from_raw(raw_box);
                    if let Some(cb) = boxed.cb.take() {
                        cb(None);
                    }
                    return;
                }
            }
        }
    }
    callback(None);
}

/// Cached Freedesktop `org.freedesktop.portal.Settings` `color-scheme` value:
/// `0` = unknown/unset, `1` = prefer-dark, `2` = prefer-light.
static PORTAL_COLOR_SCHEME: AtomicU8 = AtomicU8::new(0);
static PORTAL_WATCHER_STARTED: AtomicBool = AtomicBool::new(false);

/// Queries the cached Freedesktop `org.freedesktop.portal.Settings` `color-scheme` (`Some(true)`
/// for dark, `Some(false)` for light, `None` if unavailable/default).
pub(crate) fn cached_portal_dark() -> Option<bool> {
    match PORTAL_COLOR_SCHEME.load(Ordering::Relaxed) {
        1 => Some(true),
        2 => Some(false),
        _ => None,
    }
}

/// Starts a non-blocking `org.freedesktop.portal.Settings` D-Bus proxy to read the desktop
/// `org.freedesktop.appearance` / `color-scheme` across GNOME, KDE Plasma, Sway, Hyprland,
/// XFCE, and Cinnamon, and invokes `on_change` live whenever the user toggles Dark/Light mode.
pub(crate) fn start_portal_color_scheme_watcher<F>(on_change: F)
where
    F: Fn(bool) + 'static,
{
    if PORTAL_WATCHER_STARTED.swap(true, Ordering::SeqCst) {
        return;
    }
    glib::MainContext::default().spawn_local(async move {
        let Ok(proxy) = gio::DBusProxy::for_bus_future(
            gio::BusType::Session,
            gio::DBusProxyFlags::NONE,
            None,
            "org.freedesktop.portal.Desktop",
            "/org/freedesktop/portal/desktop",
            "org.freedesktop.portal.Settings",
        )
        .await
        else {
            debug!("org.freedesktop.portal.Settings unavailable; relying on GTK theme settings");
            return;
        };

        // Read initial value (`ReadOne` in portal v2, falling back to `Read` in portal v1).
        let read_res = proxy
            .call_future(
                "ReadOne",
                Some(&("org.freedesktop.appearance", "color-scheme").to_variant()),
                gio::DBusCallFlags::NONE,
                1500,
            )
            .await
            .map_err(|_| ());
        let initial_val = match read_res {
            Ok(v) => extract_portal_u32(&v),
            Err(()) => proxy
                .call_future(
                    "Read",
                    Some(&("org.freedesktop.appearance", "color-scheme").to_variant()),
                    gio::DBusCallFlags::NONE,
                    1500,
                )
                .await
                .ok()
                .and_then(|v| extract_portal_u32(&v)),
        };
        if let Some(code) = initial_val {
            update_portal_scheme(code, false, &on_change);
        }

        // Subscribe to live `SettingChanged(namespace, key, value)` D-Bus signal.
        proxy.connect_local("g-signal", false, move |args| {
            let sig_name = args.get(2).and_then(|v| v.get::<String>().ok());
            if sig_name.as_deref() != Some("SettingChanged") {
                return None;
            }
            let params = args.get(3).and_then(|v| v.get::<glib::Variant>().ok())?;
            let ns = params.try_child_get::<String>(0).ok().flatten();
            let key = params.try_child_get::<String>(1).ok().flatten();
            if ns.as_deref() == Some("org.freedesktop.appearance")
                && key.as_deref() == Some("color-scheme")
                && let Some(val_v) = params.try_child_value(2)
                && let Some(code) = extract_portal_u32(&val_v)
            {
                update_portal_scheme(code, true, &on_change);
            }
            None
        });
        // Keep the proxy alive for the lifetime of the GTK application.
        std::mem::forget(proxy);
    });
}

fn extract_portal_u32(v: &glib::Variant) -> Option<u32> {
    let mut cur = v.clone();
    for _ in 0..4 {
        if let Some(n) = cur.get::<u32>() {
            return Some(n);
        }
        if cur.is_container() && cur.n_children() > 0 {
            cur = cur.child_value(0);
            continue;
        }
        break;
    }
    None
}

fn update_portal_scheme<F: Fn(bool)>(code: u32, from_signal: bool, on_change: &F) {
    // Freedesktop spec: 0 = no preference (used by GNOME/Ubuntu when switching Dark Style OFF),
    // 1 = prefer dark, 2 = prefer light. On initial startup read, keep `0` as unknown so GTK-only
    // dark themes without portal color-scheme keep working; on live `SettingChanged`, map `0` to
    // explicit Light (`2`) so GNOME Dark -> Light toggles never get stuck on startup Dark mode.
    let encoded = match code {
        1 => 1u8,
        2 => 2u8,
        _ if from_signal => 2u8,
        _ => 0u8,
    };
    let prev = PORTAL_COLOR_SCHEME.swap(encoded, Ordering::Relaxed);
    if prev != encoded && encoded != 0 {
        on_change(encoded == 1);
    }
}

/// Portable multi-backend screen-sleep & suspend inhibitor.
///
/// Tries in order:
/// 1. `gtk4::Application::inhibit(IDLE | SUSPEND)` (GNOME / Flatpak / GTK portal)
/// 2. `org.freedesktop.portal.Inhibit` via session D-Bus (KDE Plasma, Hyprland, Sway with portal)
/// 3. `org.freedesktop.ScreenSaver.Inhibit` via session D-Bus (KDE, XFCE, Cinnamon, MATE)
#[derive(Default)]
pub(crate) struct PortableInhibitor {
    gtk_cookie: Option<u32>,
    screensaver_cookie: Option<u32>,
    portal_request_path: Option<String>,
    active: bool,
}

impl PortableInhibitor {
    pub(crate) fn acquire(&mut self, app: &gtk4::Application, window: &gtk4::ApplicationWindow) {
        if self.active {
            return;
        }
        let gtk_cookie = app.inhibit(
            Some(window),
            gtk4::ApplicationInhibitFlags::IDLE | gtk4::ApplicationInhibitFlags::SUSPEND,
            Some("Active video conference in Conflux"),
        );
        if gtk_cookie != 0 {
            self.gtk_cookie = Some(gtk_cookie);
            self.active = true;
            info!(
                cookie = gtk_cookie,
                backend = "gtk",
                "Acquired screen-sleep and suspend inhibition for active call"
            );
            return;
        }

        // Fallback 1: Freedesktop ScreenSaver D-Bus (`org.freedesktop.ScreenSaver.Inhibit`)
        // Works synchronously on KDE Plasma, XFCE, Cinnamon, MATE without GNOME SessionManager.
        if let Ok(conn) = gio::bus_get_sync(gio::BusType::Session, gio::Cancellable::NONE) {
            if let Ok(reply) = conn.call_sync(
                Some("org.freedesktop.ScreenSaver"),
                "/org/freedesktop/ScreenSaver",
                "org.freedesktop.ScreenSaver",
                "Inhibit",
                Some(&("Conflux", "Active video conference").to_variant()),
                None,
                gio::DBusCallFlags::NONE,
                600,
                gio::Cancellable::NONE,
            ) && let Some(cookie) = extract_portal_u32(&reply)
                && cookie != 0
            {
                self.screensaver_cookie = Some(cookie);
                self.active = true;
                info!(
                    cookie,
                    backend = "org.freedesktop.ScreenSaver",
                    "Acquired screen-sleep inhibition for active call"
                );
                return;
            }

            // Fallback 2: Freedesktop Portal Inhibit (`org.freedesktop.portal.Inhibit`)
            // flags: 4 = Suspend, 8 = Idle => 12
            let opts = glib::VariantDict::new(None);
            opts.insert("reason", "Active video conference in Conflux");
            let params =
                glib::Variant::tuple_from_iter(["".to_variant(), 12u32.to_variant(), opts.end()]);
            if let Ok(reply) = conn.call_sync(
                Some("org.freedesktop.portal.Desktop"),
                "/org/freedesktop/portal/desktop",
                "org.freedesktop.portal.Inhibit",
                "Inhibit",
                Some(&params),
                None,
                gio::DBusCallFlags::NONE,
                800,
                gio::Cancellable::NONE,
            ) && let Some(path) = reply.try_child_get::<String>(0).ok().flatten()
            {
                self.portal_request_path = Some(path.clone());
                self.active = true;
                info!(
                    request_path = %path,
                    backend = "org.freedesktop.portal.Inhibit",
                    "Acquired screen-sleep and suspend inhibition for active call"
                );
                return;
            }
        }

        warn!(
            "Could not acquire desktop screen-sleep/suspend inhibition (tried GTK, org.freedesktop.ScreenSaver, and org.freedesktop.portal.Inhibit)"
        );
    }

    pub(crate) fn release(&mut self, app: &gtk4::Application) {
        if let Some(cookie) = self.gtk_cookie.take() {
            app.uninhibit(cookie);
            info!(
                cookie,
                backend = "gtk",
                "Released screen-sleep and suspend inhibition after call"
            );
        }
        if let Some(cookie) = self.screensaver_cookie.take()
            && let Ok(conn) = gio::bus_get_sync(gio::BusType::Session, gio::Cancellable::NONE)
        {
            let _ = conn.call_sync(
                Some("org.freedesktop.ScreenSaver"),
                "/org/freedesktop/ScreenSaver",
                "org.freedesktop.ScreenSaver",
                "UnInhibit",
                Some(&(cookie,).to_variant()),
                None,
                gio::DBusCallFlags::NONE,
                600,
                gio::Cancellable::NONE,
            );
            info!(
                cookie,
                backend = "org.freedesktop.ScreenSaver",
                "Released screen-sleep inhibition after call"
            );
        }
        if let Some(path) = self.portal_request_path.take()
            && let Ok(conn) = gio::bus_get_sync(gio::BusType::Session, gio::Cancellable::NONE)
        {
            let _ = conn.call_sync(
                Some("org.freedesktop.portal.Desktop"),
                &path,
                "org.freedesktop.portal.Request",
                "Close",
                None,
                None,
                gio::DBusCallFlags::NONE,
                600,
                gio::Cancellable::NONE,
            );
            info!(
                request_path = %path,
                backend = "org.freedesktop.portal.Inhibit",
                "Released portal screen-sleep inhibition after call"
            );
        }
        self.active = false;
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn clamp_window_size_fits_small_laptop_and_fractional_hidpi_monitors() {
        // Full HD monitor keeps default 1200x760 untouched
        assert_eq!(
            clamp_window_size_for_workarea(1200, 760, 640, 480, 1920, 1080),
            (1200, 760)
        );
        // 1366x768 laptop clamps height to 86% (660px) so top/bottom panels don't clip controls
        assert_eq!(
            clamp_window_size_for_workarea(1200, 760, 640, 480, 1366, 768),
            (1200, 660)
        );
        // 1366x768 @ 150% (~910x512 logical): clamps cleanly even if min_h exceeds work area
        let (w, h) = clamp_window_size_for_workarea(740, 620, 520, 500, 910, 512);
        assert!(w <= 819 && h <= 440, "got ({w}, {h}) for 910x512 logical");
        assert!(w >= 520 && h >= 240);
        // Invalid monitor dims fall back to preferred
        assert_eq!(
            clamp_window_size_for_workarea(740, 620, 520, 400, 0, 0),
            (740, 620)
        );
    }
}
