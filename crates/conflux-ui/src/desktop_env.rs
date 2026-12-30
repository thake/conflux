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
    if geom.width() <= 0 || geom.height() <= 0 {
        return (preferred_w, preferred_h);
    }
    // Leave room for desktop panels/docks (~90% width, ~86% height).
    let max_w = ((geom.width() as f64) * 0.90).round() as i32;
    let max_h = ((geom.height() as f64) * 0.86).round() as i32;
    let w = preferred_w.min(max_w.max(min_w));
    let h = preferred_h.min(max_h.max(min_h));
    (w, h)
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
            update_portal_scheme(code, &on_change);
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
                update_portal_scheme(code, &on_change);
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

fn update_portal_scheme<F: Fn(bool)>(code: u32, on_change: &F) {
    // Freedesktop spec: 0 = no preference, 1 = prefer dark, 2 = prefer light
    let encoded = match code {
        1 => 1u8,
        2 => 2u8,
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
