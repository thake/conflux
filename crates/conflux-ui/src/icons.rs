//! Bundled portable symbolic SVG icon fallbacks for non-GNOME icon themes (KDE Breeze,
//! elementary-xfce, Tango, minimal Linux installs without `adwaita-icon-theme`).
//!
//! Whenever the active desktop `gtk4::IconTheme` already provides the requested icon name,
//! Conflux renders the native theme icon; otherwise it seamlessly falls back to a crisp
//! bundled 24×24 symbolic SVG colored to match the active Light/Dark theme.

use std::cell::RefCell;
use std::collections::HashMap;

use gtk4::Image;
use gtk4::gdk;
use gtk4::glib;

/// Crisp 24x24 raised-hand SVG template (`CURRENT_COLOR` replaced for active Light/Dark mode).
const HAND_SVG_TMPL: &str = r##"<svg xmlns="http://www.w3.org/2000/svg" width="24" height="24" viewBox="0 0 24 24" fill="none" stroke="CURRENT_COLOR" stroke-width="1.9" stroke-linecap="round" stroke-linejoin="round"><path d="M18 11V6a2 2 0 0 0-4 0v4"/><path d="M14 10V4a2 2 0 0 0-4 0v6"/><path d="M10 10.5V5a2 2 0 0 0-4 0v9"/><path d="M18 8a2 2 0 1 1 4 0v6a8 8 0 0 1-8 8h-2c-2.8 0-4.5-.9-5.9-2.4L3.3 16a2 2 0 0 1 2.8-2.8L6 13.5"/></svg>"##;

fn fallback_svg_template(icon_name: &str) -> Option<&'static str> {
    match icon_name {
        "conflux-hand-symbolic" => Some(HAND_SVG_TMPL),
        "screen-shared-symbolic" => Some(
            r##"<svg xmlns="http://www.w3.org/2000/svg" width="24" height="24" viewBox="0 0 24 24" fill="none" stroke="CURRENT_COLOR" stroke-width="2" stroke-linecap="round" stroke-linejoin="round"><rect x="2" y="3" width="20" height="14" rx="2"/><path d="M8 21h8"/><path d="M12 17v4"/><path d="M12 7v6"/><path d="M9 10l3-3 3 3"/></svg>"##,
        ),
        "microphone-disabled-symbolic" => Some(
            r##"<svg xmlns="http://www.w3.org/2000/svg" width="24" height="24" viewBox="0 0 24 24" fill="none" stroke="CURRENT_COLOR" stroke-width="2" stroke-linecap="round" stroke-linejoin="round"><line x1="2" y1="2" x2="22" y2="22"/><path d="M18.89 13.23A7.12 7.12 0 0 0 19 12v-2"/><path d="M5 10v2a7 7 0 0 0 12 5"/><path d="M15 9.34V5a3 3 0 0 0-5.68-1.33"/><path d="M9 9v3a3 3 0 0 0 5.12 2.12"/><line x1="12" y1="19" x2="12" y2="22"/></svg>"##,
        ),
        "camera-disabled-symbolic" => Some(
            r##"<svg xmlns="http://www.w3.org/2000/svg" width="24" height="24" viewBox="0 0 24 24" fill="none" stroke="CURRENT_COLOR" stroke-width="2" stroke-linecap="round" stroke-linejoin="round"><line x1="2" y1="2" x2="22" y2="22"/><path d="M10.66 6H14a2 2 0 0 1 2 2v2.34l1 1L22 8v8"/><path d="M16 16a2 2 0 0 1-2 2H4a2 2 0 0 1-2-2V8a2 2 0 0 1 2-2h2"/></svg>"##,
        ),
        "chat-message-new-symbolic" => Some(
            r##"<svg xmlns="http://www.w3.org/2000/svg" width="24" height="24" viewBox="0 0 24 24" fill="none" stroke="CURRENT_COLOR" stroke-width="2" stroke-linecap="round" stroke-linejoin="round"><path d="M21 15a2 2 0 0 1-2 2H7l-4 4V5a2 2 0 0 1 2-2h14a2 2 0 0 1 2 2z"/></svg>"##,
        ),
        "view-more-symbolic" => Some(
            r##"<svg xmlns="http://www.w3.org/2000/svg" width="24" height="24" viewBox="0 0 24 24" fill="CURRENT_COLOR"><circle cx="12" cy="5" r="2"/><circle cx="12" cy="12" r="2"/><circle cx="12" cy="19" r="2"/></svg>"##,
        ),
        "view-grid-symbolic" => Some(
            r##"<svg xmlns="http://www.w3.org/2000/svg" width="24" height="24" viewBox="0 0 24 24" fill="none" stroke="CURRENT_COLOR" stroke-width="2"><rect x="3" y="3" width="7" height="7" rx="1"/><rect x="14" y="3" width="7" height="7" rx="1"/><rect x="3" y="14" width="7" height="7" rx="1"/><rect x="14" y="14" width="7" height="7" rx="1"/></svg>"##,
        ),
        "view-list-symbolic" => Some(
            r##"<svg xmlns="http://www.w3.org/2000/svg" width="24" height="24" viewBox="0 0 24 24" fill="none" stroke="CURRENT_COLOR" stroke-width="2" stroke-linecap="round"><line x1="8" y1="6" x2="21" y2="6"/><line x1="8" y1="12" x2="21" y2="12"/><line x1="8" y1="18" x2="21" y2="18"/><circle cx="4" cy="6" r="1"/><circle cx="4" cy="12" r="1"/><circle cx="4" cy="18" r="1"/></svg>"##,
        ),
        "preferences-desktop-appearance-symbolic" => Some(
            r##"<svg xmlns="http://www.w3.org/2000/svg" width="24" height="24" viewBox="0 0 24 24" fill="none" stroke="CURRENT_COLOR" stroke-width="2"><circle cx="12" cy="12" r="9"/><path d="M12 3v18a9 9 0 0 0 0-18z" fill="CURRENT_COLOR"/></svg>"##,
        ),
        "preferences-system-notifications-symbolic" => Some(
            r##"<svg xmlns="http://www.w3.org/2000/svg" width="24" height="24" viewBox="0 0 24 24" fill="none" stroke="CURRENT_COLOR" stroke-width="2" stroke-linecap="round" stroke-linejoin="round"><path d="M18 8A6 6 0 0 0 6 8c0 7-3 9-3 9h18s-3-2-3-9"/><path d="M13.73 21a2 2 0 0 1-3.46 0"/></svg>"##,
        ),
        "preferences-desktop-keyboard-shortcuts-symbolic" => Some(
            r##"<svg xmlns="http://www.w3.org/2000/svg" width="24" height="24" viewBox="0 0 24 24" fill="none" stroke="CURRENT_COLOR" stroke-width="2" stroke-linecap="round" stroke-linejoin="round"><rect x="2" y="5" width="20" height="14" rx="2"/><path d="M6 9h.01M10 9h.01M14 9h.01M18 9h.01M8 13h8"/></svg>"##,
        ),
        _ => None,
    }
}

fn active_icon_is_dark() -> bool {
    gtk4::Settings::default().is_none_or(|s| s.is_gtk_application_prefer_dark_theme())
}

fn cached_svg_texture(icon_name: &str, dark: bool) -> Option<gdk::Texture> {
    let tmpl = fallback_svg_template(icon_name)?;
    thread_local! {
        static CACHE: RefCell<HashMap<(&'static str, bool), gdk::Texture>> =
            RefCell::new(HashMap::new());
    }
    let key_name: &'static str = match icon_name {
        "conflux-hand-symbolic" => "conflux-hand-symbolic",
        "screen-shared-symbolic" => "screen-shared-symbolic",
        "microphone-disabled-symbolic" => "microphone-disabled-symbolic",
        "camera-disabled-symbolic" => "camera-disabled-symbolic",
        "chat-message-new-symbolic" => "chat-message-new-symbolic",
        "view-more-symbolic" => "view-more-symbolic",
        "view-grid-symbolic" => "view-grid-symbolic",
        "view-list-symbolic" => "view-list-symbolic",
        "preferences-desktop-appearance-symbolic" => "preferences-desktop-appearance-symbolic",
        "preferences-system-notifications-symbolic" => "preferences-system-notifications-symbolic",
        "preferences-desktop-keyboard-shortcuts-symbolic" => {
            "preferences-desktop-keyboard-shortcuts-symbolic"
        }
        _ => return None,
    };
    CACHE.with(|c| {
        if let Some(tex) = c.borrow().get(&(key_name, dark)) {
            return Some(tex.clone());
        }
        let color = if dark { "#f4f4f5" } else { "#1f2937" };
        let svg = tmpl.replace("CURRENT_COLOR", color);
        let tex = gdk::Texture::from_bytes(&glib::Bytes::from_owned(svg.into_bytes())).ok()?;
        c.borrow_mut().insert((key_name, dark), tex.clone());
        Some(tex)
    })
}

/// Creates a GTK4 [`Image`] for `icon_name`, preferring the active desktop icon theme when it
/// provides `icon_name`, and falling back seamlessly to a theme-colored bundled symbolic SVG on
/// non-GNOME themes (KDE Breeze, XFCE, Tango, minimal Linux installs).
pub(crate) fn make_portable_icon_image(icon_name: &str) -> Image {
    if icon_name == "conflux-hand-symbolic"
        && let Some(tex) = cached_svg_texture(icon_name, active_icon_is_dark())
    {
        let img = Image::from_paintable(Some(&tex));
        img.set_pixel_size(18);
        return img;
    }
    let theme_has_icon = gdk::Display::default()
        .is_some_and(|d| gtk4::IconTheme::for_display(&d).has_icon(icon_name));
    if theme_has_icon {
        return Image::from_icon_name(icon_name);
    }
    if let Some(tex) = cached_svg_texture(icon_name, active_icon_is_dark()) {
        let img = Image::from_paintable(Some(&tex));
        img.set_pixel_size(18);
        return img;
    }
    Image::from_icon_name(icon_name)
}
