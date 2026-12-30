//! Bundled portable symbolic SVG icon fallbacks for non-GNOME icon themes (KDE Breeze,
//! elementary-xfce, Tango, minimal Linux installs without `adwaita-icon-theme`).
//!
//! Whenever the active desktop `gtk4::IconTheme` already provides the requested icon name,
//! Conflux renders the native theme icon; otherwise it falls back to a [`SymbolicSvgPaintable`]
//! implementing `gtk4::SymbolicPaintable`, which automatically recolors using GTK4's live CSS
//! foreground color (`colors[0]`) across dark `.dock-btn`, light Pre-Join/Settings, red danger
//! buttons, and live portal theme switches without writing files to disk.

use std::cell::RefCell;
use std::collections::HashMap;

use gtk4::gdk;
use gtk4::glib;
use gtk4::prelude::*;
use gtk4::subclass::prelude::*;
use gtk4::{Button, Image, MenuButton};

/// Crisp 24x24 raised-hand SVG template (`CURRENT_COLOR` replaced with live CSS foreground color).
const HAND_SVG_TMPL: &str = r##"<svg xmlns="http://www.w3.org/2000/svg" width="24" height="24" viewBox="0 0 24 24" fill="none" stroke="CURRENT_COLOR" stroke-width="1.9" stroke-linecap="round" stroke-linejoin="round"><path d="M18 11V6a2 2 0 0 0-4 0v4"/><path d="M14 10V4a2 2 0 0 0-4 0v6"/><path d="M10 10.5V5a2 2 0 0 0-4 0v9"/><path d="M18 8a2 2 0 1 1 4 0v6a8 8 0 0 1-8 8h-2c-2.8 0-4.5-.9-5.9-2.4L3.3 16a2 2 0 0 1 2.8-2.8L6 13.5"/></svg>"##;

fn fallback_svg_entry(icon_name: &str) -> Option<(&'static str, &'static str)> {
    match icon_name {
        "audio-input-microphone-symbolic" => Some((
            "audio-input-microphone-symbolic",
            r##"<svg xmlns="http://www.w3.org/2000/svg" width="48" height="48" viewBox="0 0 24 24" fill="none" stroke="CURRENT_COLOR" stroke-width="2" stroke-linecap="round" stroke-linejoin="round"><path d="M12 2a3 3 0 0 0-3 3v7a3 3 0 0 0 6 0V5a3 3 0 0 0-3-3Z"/><path d="M19 10v2a7 7 0 0 1-14 0v-2"/><line x1="12" y1="19" x2="12" y2="22"/></svg>"##,
        )),
        "camera-web-symbolic" => Some((
            "camera-web-symbolic",
            r##"<svg xmlns="http://www.w3.org/2000/svg" width="48" height="48" viewBox="0 0 24 24" fill="none" stroke="CURRENT_COLOR" stroke-width="2" stroke-linecap="round" stroke-linejoin="round"><path d="m22 8-6 4 6 4V8Z"/><rect x="2" y="6" width="14" height="12" rx="2"/></svg>"##,
        )),
        "call-stop-symbolic" => Some((
            "call-stop-symbolic",
            r##"<svg xmlns="http://www.w3.org/2000/svg" width="48" height="48" viewBox="0 0 24 24" fill="none" stroke="CURRENT_COLOR" stroke-width="2" stroke-linecap="round" stroke-linejoin="round"><path d="M10.68 13.31a16 16 0 0 0 3.41 2.6l1.27-1.27a2 2 0 0 1 2.11-.45 12.84 12.84 0 0 0 2.81.7 2 2 0 0 1 1.72 2v3a2 2 0 0 1-2.18 2 19.79 19.79 0 0 1-8.63-3.07 19.42 19.42 0 0 1-6-6 19.79 19.79 0 0 1-3.07-8.67A2 2 0 0 1 4.11 2h3a2 2 0 0 1 2 1.72 12.84 12.84 0 0 0 .7 2.81 2 2 0 0 1-.45 2.11L8.09 9.91"/><line x1="22" y1="2" x2="2" y2="22"/></svg>"##,
        )),
        "view-fullscreen-symbolic" => Some((
            "view-fullscreen-symbolic",
            r##"<svg xmlns="http://www.w3.org/2000/svg" width="48" height="48" viewBox="0 0 24 24" fill="none" stroke="CURRENT_COLOR" stroke-width="2" stroke-linecap="round" stroke-linejoin="round"><path d="M8 3H5a2 2 0 0 0-2 2v3m18 0V5a2 2 0 0 0-2-2h-3m0 18h3a2 2 0 0 0 2-2v-3M3 16v3a2 2 0 0 0 2 2h3"/></svg>"##,
        )),
        "conflux-hand-symbolic" => Some(("conflux-hand-symbolic", HAND_SVG_TMPL)),
        "screen-shared-symbolic" => Some((
            "screen-shared-symbolic",
            r##"<svg xmlns="http://www.w3.org/2000/svg" width="24" height="24" viewBox="0 0 24 24" fill="none" stroke="CURRENT_COLOR" stroke-width="2" stroke-linecap="round" stroke-linejoin="round"><rect x="2" y="3" width="20" height="14" rx="2"/><path d="M8 21h8"/><path d="M12 17v4"/><path d="M12 7v6"/><path d="M9 10l3-3 3 3"/></svg>"##,
        )),
        "microphone-disabled-symbolic" => Some((
            "microphone-disabled-symbolic",
            r##"<svg xmlns="http://www.w3.org/2000/svg" width="24" height="24" viewBox="0 0 24 24" fill="none" stroke="CURRENT_COLOR" stroke-width="2" stroke-linecap="round" stroke-linejoin="round"><line x1="2" y1="2" x2="22" y2="22"/><path d="M18.89 13.23A7.12 7.12 0 0 0 19 12v-2"/><path d="M5 10v2a7 7 0 0 0 12 5"/><path d="M15 9.34V5a3 3 0 0 0-5.68-1.33"/><path d="M9 9v3a3 3 0 0 0 5.12 2.12"/><line x1="12" y1="19" x2="12" y2="22"/></svg>"##,
        )),
        "camera-disabled-symbolic" => Some((
            "camera-disabled-symbolic",
            r##"<svg xmlns="http://www.w3.org/2000/svg" width="24" height="24" viewBox="0 0 24 24" fill="none" stroke="CURRENT_COLOR" stroke-width="2" stroke-linecap="round" stroke-linejoin="round"><line x1="2" y1="2" x2="22" y2="22"/><path d="M10.66 6H14a2 2 0 0 1 2 2v2.34l1 1L22 8v8"/><path d="M16 16a2 2 0 0 1-2 2H4a2 2 0 0 1-2-2V8a2 2 0 0 1 2-2h2"/></svg>"##,
        )),
        "chat-message-new-symbolic" => Some((
            "chat-message-new-symbolic",
            r##"<svg xmlns="http://www.w3.org/2000/svg" width="24" height="24" viewBox="0 0 24 24" fill="none" stroke="CURRENT_COLOR" stroke-width="2" stroke-linecap="round" stroke-linejoin="round"><path d="M21 15a2 2 0 0 1-2 2H7l-4 4V5a2 2 0 0 1 2-2h14a2 2 0 0 1 2 2z"/></svg>"##,
        )),
        "view-more-symbolic" => Some((
            "view-more-symbolic",
            r##"<svg xmlns="http://www.w3.org/2000/svg" width="24" height="24" viewBox="0 0 24 24" fill="CURRENT_COLOR"><circle cx="12" cy="5" r="2"/><circle cx="12" cy="12" r="2"/><circle cx="12" cy="19" r="2"/></svg>"##,
        )),
        "view-grid-symbolic" => Some((
            "view-grid-symbolic",
            r##"<svg xmlns="http://www.w3.org/2000/svg" width="24" height="24" viewBox="0 0 24 24" fill="none" stroke="CURRENT_COLOR" stroke-width="2"><rect x="3" y="3" width="7" height="7" rx="1"/><rect x="14" y="3" width="7" height="7" rx="1"/><rect x="3" y="14" width="7" height="7" rx="1"/><rect x="14" y="14" width="7" height="7" rx="1"/></svg>"##,
        )),
        "view-list-symbolic" => Some((
            "view-list-symbolic",
            r##"<svg xmlns="http://www.w3.org/2000/svg" width="24" height="24" viewBox="0 0 24 24" fill="none" stroke="CURRENT_COLOR" stroke-width="2" stroke-linecap="round"><line x1="8" y1="6" x2="21" y2="6"/><line x1="8" y1="12" x2="21" y2="12"/><line x1="8" y1="18" x2="21" y2="18"/><circle cx="4" cy="6" r="1"/><circle cx="4" cy="12" r="1"/><circle cx="4" cy="18" r="1"/></svg>"##,
        )),
        "preferences-desktop-appearance-symbolic" => Some((
            "preferences-desktop-appearance-symbolic",
            r##"<svg xmlns="http://www.w3.org/2000/svg" width="24" height="24" viewBox="0 0 24 24" fill="none" stroke="CURRENT_COLOR" stroke-width="2"><circle cx="12" cy="12" r="9"/><path d="M12 3v18a9 9 0 0 0 0-18z" fill="CURRENT_COLOR"/></svg>"##,
        )),
        "preferences-system-notifications-symbolic" => Some((
            "preferences-system-notifications-symbolic",
            r##"<svg xmlns="http://www.w3.org/2000/svg" width="24" height="24" viewBox="0 0 24 24" fill="none" stroke="CURRENT_COLOR" stroke-width="2" stroke-linecap="round" stroke-linejoin="round"><path d="M18 8A6 6 0 0 0 6 8c0 7-3 9-3 9h18s-3-2-3-9"/><path d="M13.73 21a2 2 0 0 1-3.46 0"/></svg>"##,
        )),
        "preferences-desktop-keyboard-shortcuts-symbolic" => Some((
            "preferences-desktop-keyboard-shortcuts-symbolic",
            r##"<svg xmlns="http://www.w3.org/2000/svg" width="24" height="24" viewBox="0 0 24 24" fill="none" stroke="CURRENT_COLOR" stroke-width="2" stroke-linecap="round" stroke-linejoin="round"><rect x="2" y="5" width="20" height="14" rx="2"/><path d="M6 9h.01M10 9h.01M14 9h.01M18 9h.01M8 13h8"/></svg>"##,
        )),
        "view-restore-symbolic" => Some((
            "view-restore-symbolic",
            r##"<svg xmlns="http://www.w3.org/2000/svg" width="24" height="24" viewBox="0 0 24 24" fill="none" stroke="CURRENT_COLOR" stroke-width="2" stroke-linecap="round" stroke-linejoin="round"><path d="M4 14h6v6M20 10h-6V4M14 10l7-7M3 21l7-7"/></svg>"##,
        )),
        "audio-volume-high-symbolic" => Some((
            "audio-volume-high-symbolic",
            r##"<svg xmlns="http://www.w3.org/2000/svg" width="24" height="24" viewBox="0 0 24 24" fill="none" stroke="CURRENT_COLOR" stroke-width="2" stroke-linecap="round" stroke-linejoin="round"><polygon points="11 5 6 9 2 9 2 15 6 15 11 19 11 5"/><path d="M15.54 8.46a5 5 0 0 1 0 7.07"/><path d="M19.07 4.93a10 10 0 0 1 0 14.14"/></svg>"##,
        )),
        "audio-volume-muted-symbolic" => Some((
            "audio-volume-muted-symbolic",
            r##"<svg xmlns="http://www.w3.org/2000/svg" width="24" height="24" viewBox="0 0 24 24" fill="none" stroke="CURRENT_COLOR" stroke-width="2" stroke-linecap="round" stroke-linejoin="round"><polygon points="11 5 6 9 2 9 2 15 6 15 11 19 11 5"/><line x1="23" y1="9" x2="17" y2="15"/><line x1="17" y1="9" x2="23" y2="15"/></svg>"##,
        )),
        "face-smile-symbolic" => Some((
            "face-smile-symbolic",
            r##"<svg xmlns="http://www.w3.org/2000/svg" width="24" height="24" viewBox="0 0 24 24" fill="none" stroke="CURRENT_COLOR" stroke-width="2" stroke-linecap="round" stroke-linejoin="round"><circle cx="12" cy="12" r="10"/><path d="M8 14s1.5 2 4 2 4-2 4-2"/><line x1="9" y1="9" x2="9.01" y2="9"/><line x1="15" y1="9" x2="15.01" y2="9"/></svg>"##,
        )),
        "preferences-system-symbolic" => Some((
            "preferences-system-symbolic",
            r##"<svg xmlns="http://www.w3.org/2000/svg" width="24" height="24" viewBox="0 0 24 24" fill="none" stroke="CURRENT_COLOR" stroke-width="2" stroke-linecap="round" stroke-linejoin="round"><circle cx="12" cy="12" r="3"/><path d="M19.4 15a1.65 1.65 0 0 0 .33 1.82l.06.06a2 2 0 1 1-2.83 2.83l-.06-.06a1.65 1.65 0 0 0-1.82-.33 1.65 1.65 0 0 0-1 1.51V21a2 2 0 1 1-4 0v-.09a1.65 1.65 0 0 0-1-1.51 1.65 1.65 0 0 0-1.82.33l-.06.06a2 2 0 1 1-2.83-2.83l.06-.06a1.65 1.65 0 0 0 .33-1.82 1.65 1.65 0 0 0-1.51-1H3a2 2 0 1 1 0-4h.09a1.65 1.65 0 0 0 1.51-1 1.65 1.65 0 0 0-.33-1.82l-.06-.06a2 2 0 1 1 2.83-2.83l.06.06a1.65 1.65 0 0 0 1.82.33h.09a1.65 1.65 0 0 0 1-1.51V3a2 2 0 1 1 4 0v.09a1.65 1.65 0 0 0 1 1.51 1.65 1.65 0 0 0 1.82-.33l.06-.06a2 2 0 1 1 2.83 2.83l-.06.06a1.65 1.65 0 0 0-.33 1.82v.09a1.65 1.65 0 0 0 1.51 1H21a2 2 0 1 1 0 4h-.09a1.65 1.65 0 0 0-1.51 1Z"/></svg>"##,
        )),
        "window-close-symbolic" => Some((
            "window-close-symbolic",
            r##"<svg xmlns="http://www.w3.org/2000/svg" width="24" height="24" viewBox="0 0 24 24" fill="none" stroke="CURRENT_COLOR" stroke-width="2.2" stroke-linecap="round"><line x1="18" y1="6" x2="6" y2="18"/><line x1="6" y1="6" x2="18" y2="18"/></svg>"##,
        )),
        "go-previous-symbolic" => Some((
            "go-previous-symbolic",
            r##"<svg xmlns="http://www.w3.org/2000/svg" width="24" height="24" viewBox="0 0 24 24" fill="none" stroke="CURRENT_COLOR" stroke-width="2.2" stroke-linecap="round" stroke-linejoin="round"><polyline points="15 18 9 12 15 6"/></svg>"##,
        )),
        "go-next-symbolic" => Some((
            "go-next-symbolic",
            r##"<svg xmlns="http://www.w3.org/2000/svg" width="24" height="24" viewBox="0 0 24 24" fill="none" stroke="CURRENT_COLOR" stroke-width="2.2" stroke-linecap="round" stroke-linejoin="round"><polyline points="9 18 15 12 9 6"/></svg>"##,
        )),
        "media-playback-stop-symbolic" => Some((
            "media-playback-stop-symbolic",
            r##"<svg xmlns="http://www.w3.org/2000/svg" width="24" height="24" viewBox="0 0 24 24" fill="CURRENT_COLOR"><rect x="5" y="5" width="14" height="14" rx="2"/></svg>"##,
        )),
        "folder-open-symbolic" => Some((
            "folder-open-symbolic",
            r##"<svg xmlns="http://www.w3.org/2000/svg" width="24" height="24" viewBox="0 0 24 24" fill="none" stroke="CURRENT_COLOR" stroke-width="2" stroke-linecap="round" stroke-linejoin="round"><path d="M22 19a2 2 0 0 1-2 2H4a2 2 0 0 1-2-2V5a2 2 0 0 1 2-2h5l2 3h9a2 2 0 0 1 2 2z"/></svg>"##,
        )),
        "help-about-symbolic" => Some((
            "help-about-symbolic",
            r##"<svg xmlns="http://www.w3.org/2000/svg" width="24" height="24" viewBox="0 0 24 24" fill="none" stroke="CURRENT_COLOR" stroke-width="2" stroke-linecap="round" stroke-linejoin="round"><circle cx="12" cy="12" r="10"/><line x1="12" y1="16" x2="12" y2="12"/><line x1="12" y1="8" x2="12.01" y2="8"/></svg>"##,
        )),
        "bookmark-new-symbolic" => Some((
            "bookmark-new-symbolic",
            r##"<svg xmlns="http://www.w3.org/2000/svg" width="24" height="24" viewBox="0 0 24 24" fill="none" stroke="CURRENT_COLOR" stroke-width="2" stroke-linecap="round" stroke-linejoin="round"><path d="M19 21l-7-5-7 5V5a2 2 0 0 1 2-2h10a2 2 0 0 1 2 2z"/></svg>"##,
        )),
        "document-send-symbolic" | "mail-send-symbolic" => Some((
            "mail-send-symbolic",
            r##"<svg xmlns="http://www.w3.org/2000/svg" width="24" height="24" viewBox="0 0 24 24" fill="none" stroke="CURRENT_COLOR" stroke-width="2" stroke-linecap="round" stroke-linejoin="round"><line x1="22" y1="2" x2="11" y2="13"/><polygon points="22 2 15 22 11 13 2 9 22 2"/></svg>"##,
        )),
        "document-edit-symbolic" => Some((
            "document-edit-symbolic",
            r##"<svg xmlns="http://www.w3.org/2000/svg" width="24" height="24" viewBox="0 0 24 24" fill="none" stroke="CURRENT_COLOR" stroke-width="2" stroke-linecap="round" stroke-linejoin="round"><path d="M12 20h9"/><path d="M16.5 3.5a2.121 2.121 0 0 1 3 3L7 19l-4 1 1-4L16.5 3.5z"/></svg>"##,
        )),
        "edit-clear-symbolic" => Some((
            "edit-clear-symbolic",
            r##"<svg xmlns="http://www.w3.org/2000/svg" width="24" height="24" viewBox="0 0 24 24" fill="none" stroke="CURRENT_COLOR" stroke-width="2" stroke-linecap="round" stroke-linejoin="round"><path d="M21 4H8l-7 8 7 8h13a2 2 0 0 0 2-2V6a2 2 0 0 0-2-2z"/><line x1="18" y1="9" x2="12" y2="15"/><line x1="12" y1="9" x2="18" y2="15"/></svg>"##,
        )),
        "edit-copy-symbolic" => Some((
            "edit-copy-symbolic",
            r##"<svg xmlns="http://www.w3.org/2000/svg" width="24" height="24" viewBox="0 0 24 24" fill="none" stroke="CURRENT_COLOR" stroke-width="2" stroke-linecap="round" stroke-linejoin="round"><rect x="9" y="9" width="13" height="13" rx="2"/><path d="M5 15H4a2 2 0 0 1-2-2V4a2 2 0 0 1 2-2h9a2 2 0 0 1 2 2v1"/></svg>"##,
        )),
        "user-trash-symbolic" => Some((
            "user-trash-symbolic",
            r##"<svg xmlns="http://www.w3.org/2000/svg" width="24" height="24" viewBox="0 0 24 24" fill="none" stroke="CURRENT_COLOR" stroke-width="2" stroke-linecap="round" stroke-linejoin="round"><polyline points="3 6 5 6 21 6"/><path d="M19 6l-1 14a2 2 0 0 1-2 2H8a2 2 0 0 1-2-2L5 6"/><path d="M10 11v6M14 11v6"/></svg>"##,
        )),
        "system-users-symbolic" => Some((
            "system-users-symbolic",
            r##"<svg xmlns="http://www.w3.org/2000/svg" width="24" height="24" viewBox="0 0 24 24" fill="none" stroke="CURRENT_COLOR" stroke-width="2" stroke-linecap="round" stroke-linejoin="round"><path d="M17 21v-2a4 4 0 0 0-4-4H5a4 4 0 0 0-4 4v2"/><circle cx="9" cy="7" r="4"/><path d="M23 21v-2a4 4 0 0 0-3-3.87"/><path d="M16 3.13a4 4 0 0 1 0 7.75"/></svg>"##,
        )),
        "document-open-symbolic" => Some((
            "document-open-symbolic",
            r##"<svg xmlns="http://www.w3.org/2000/svg" width="24" height="24" viewBox="0 0 24 24" fill="none" stroke="CURRENT_COLOR" stroke-width="2" stroke-linecap="round" stroke-linejoin="round"><path d="M21 15v4a2 2 0 0 1-2 2H5a2 2 0 0 1-2-2v-4"/><polyline points="17 8 12 3 7 8"/><line x1="12" y1="3" x2="12" y2="15"/></svg>"##,
        )),
        "image-x-generic-symbolic" => Some((
            "image-x-generic-symbolic",
            r##"<svg xmlns="http://www.w3.org/2000/svg" width="24" height="24" viewBox="0 0 24 24" fill="none" stroke="CURRENT_COLOR" stroke-width="2" stroke-linecap="round" stroke-linejoin="round"><rect x="3" y="3" width="18" height="18" rx="2"/><circle cx="8.5" cy="8.5" r="1.5"/><polyline points="21 15 16 10 5 21"/></svg>"##,
        )),
        "document-open-recent-symbolic" => Some((
            "document-open-recent-symbolic",
            r##"<svg xmlns="http://www.w3.org/2000/svg" width="24" height="24" viewBox="0 0 24 24" fill="none" stroke="CURRENT_COLOR" stroke-width="2" stroke-linecap="round" stroke-linejoin="round"><circle cx="12" cy="12" r="10"/><polyline points="12 6 12 12 16 14"/></svg>"##,
        )),
        "go-up-symbolic" => Some((
            "go-up-symbolic",
            r##"<svg xmlns="http://www.w3.org/2000/svg" width="24" height="24" viewBox="0 0 24 24" fill="none" stroke="CURRENT_COLOR" stroke-width="2.2" stroke-linecap="round" stroke-linejoin="round"><polyline points="18 15 12 9 6 15"/></svg>"##,
        )),
        "go-down-symbolic" => Some((
            "go-down-symbolic",
            r##"<svg xmlns="http://www.w3.org/2000/svg" width="24" height="24" viewBox="0 0 24 24" fill="none" stroke="CURRENT_COLOR" stroke-width="2.2" stroke-linecap="round" stroke-linejoin="round"><polyline points="6 9 12 15 18 9"/></svg>"##,
        )),
        _ => None,
    }
}

fn rgba_to_u32(c: gdk::RGBA) -> u32 {
    let r = (c.red().clamp(0.0, 1.0) * 255.0).round() as u32;
    let g = (c.green().clamp(0.0, 1.0) * 255.0).round() as u32;
    let b = (c.blue().clamp(0.0, 1.0) * 255.0).round() as u32;
    let a = (c.alpha().clamp(0.0, 1.0) * 255.0).round() as u32;
    (r << 24) | (g << 16) | (b << 8) | a
}

fn cached_colored_svg_texture(
    key_name: &'static str,
    tmpl: &'static str,
    color: gdk::RGBA,
) -> Option<gdk::Texture> {
    let rgba_key = rgba_to_u32(color);
    thread_local! {
        static CACHE: RefCell<HashMap<(&'static str, u32), gdk::Texture>> =
            RefCell::new(HashMap::new());
    }
    CACHE.with(|c| {
        if let Some(tex) = c.borrow().get(&(key_name, rgba_key)) {
            return Some(tex.clone());
        }
        let r = (rgba_key >> 24) & 0xFF;
        let g = (rgba_key >> 16) & 0xFF;
        let b = (rgba_key >> 8) & 0xFF;
        let a = f64::from(rgba_key & 0xFF) / 255.0;
        let css_color = if (rgba_key & 0xFF) == 0xFF {
            format!("#{r:02x}{g:02x}{b:02x}")
        } else {
            format!("rgba({r},{g},{b},{a:.3})")
        };
        let svg = tmpl
            .replace(r#"width="24" height="24""#, r#"width="48" height="48""#)
            .replace("CURRENT_COLOR", &css_color);
        let tex = gdk::Texture::from_bytes(&glib::Bytes::from_owned(svg.into_bytes())).ok()?;
        let mut map = c.borrow_mut();
        if map.len() >= 128 {
            map.clear();
        }
        map.insert((key_name, rgba_key), tex.clone());
        Some(tex)
    })
}

fn fallback_fg_color() -> gdk::RGBA {
    let is_dark =
        gtk4::Settings::default().is_none_or(|s| s.is_gtk_application_prefer_dark_theme());
    if is_dark {
        gdk::RGBA::new(0.957, 0.957, 0.961, 1.0)
    } else {
        gdk::RGBA::new(0.122, 0.161, 0.216, 1.0)
    }
}

mod imp {
    use super::*;

    #[derive(Default)]
    pub struct SymbolicSvgPaintable {
        pub(super) key_name: std::cell::Cell<&'static str>,
        pub(super) tmpl: std::cell::Cell<&'static str>,
    }

    #[glib::object_subclass]
    impl ObjectSubclass for SymbolicSvgPaintable {
        const NAME: &'static str = "ConfluxSymbolicSvgPaintable";
        type Type = super::SymbolicSvgPaintable;
        type Interfaces = (gdk::Paintable, gtk4::SymbolicPaintable);
    }

    impl ObjectImpl for SymbolicSvgPaintable {}

    impl PaintableImpl for SymbolicSvgPaintable {
        fn snapshot(&self, snapshot: &gdk::Snapshot, width: f64, height: f64) {
            self.snapshot_symbolic(snapshot, width, height, &[fallback_fg_color()]);
        }

        fn flags(&self) -> gdk::PaintableFlags {
            gdk::PaintableFlags::SIZE
        }

        fn intrinsic_width(&self) -> i32 {
            24
        }

        fn intrinsic_height(&self) -> i32 {
            24
        }
    }

    impl SymbolicPaintableImpl for SymbolicSvgPaintable {
        fn snapshot_symbolic(
            &self,
            snapshot: &gdk::Snapshot,
            width: f64,
            height: f64,
            colors: &[gdk::RGBA],
        ) {
            let key_name = self.key_name.get();
            let tmpl = self.tmpl.get();
            if tmpl.is_empty() {
                return;
            }
            let fg = colors.first().copied().unwrap_or_else(fallback_fg_color);
            if let Some(tex) = cached_colored_svg_texture(key_name, tmpl, fg) {
                tex.snapshot(snapshot, width, height);
            }
        }
    }
}

glib::wrapper! {
    pub struct SymbolicSvgPaintable(ObjectSubclass<imp::SymbolicSvgPaintable>)
        @implements gdk::Paintable, gtk4::SymbolicPaintable;
}

impl SymbolicSvgPaintable {
    fn new(key_name: &'static str, tmpl: &'static str) -> Self {
        let obj: Self = glib::Object::new();
        obj.imp().key_name.set(key_name);
        obj.imp().tmpl.set(tmpl);
        obj
    }
}

fn should_use_bundled_fallback(icon_name: &str) -> Option<(&'static str, &'static str)> {
    let entry = fallback_svg_entry(icon_name)?;
    if icon_name == "conflux-hand-symbolic" {
        return Some(entry);
    }
    let theme_has_icon = gdk::Display::default()
        .is_some_and(|d| gtk4::IconTheme::for_display(&d).has_icon(icon_name));
    if theme_has_icon { None } else { Some(entry) }
}

/// Creates a GTK4 [`Image`] for `icon_name`, preferring the active desktop icon theme when it
/// provides `icon_name`, and falling back seamlessly to a CSS-recoloring [`SymbolicSvgPaintable`]
/// on non-GNOME themes (KDE Breeze, XFCE, Tango, minimal Linux installs).
pub(crate) fn make_portable_icon_image(icon_name: &str) -> Image {
    if let Some((key_name, tmpl)) = should_use_bundled_fallback(icon_name) {
        let paintable = SymbolicSvgPaintable::new(key_name, tmpl);
        let img = Image::from_paintable(Some(&paintable));
        img.set_pixel_size(18);
        return img;
    }
    Image::from_icon_name(icon_name)
}

/// Creates a portable symbolic [`Image`] at an explicit pixel size.
pub(crate) fn make_portable_icon_image_sized(icon_name: &str, pixel_size: i32) -> Image {
    let img = make_portable_icon_image(icon_name);
    img.set_pixel_size(pixel_size);
    img
}

/// Sets a [`Button`] or [`gtk4::ToggleButton`]'s icon portably.
pub(crate) fn set_button_portable_icon(btn: &impl IsA<Button>, icon_name: &str) {
    if let Some((key_name, tmpl)) = should_use_bundled_fallback(icon_name) {
        let paintable = SymbolicSvgPaintable::new(key_name, tmpl);
        let img = Image::from_paintable(Some(&paintable));
        img.set_pixel_size(16);
        btn.set_child(Some(&img));
    } else {
        btn.set_icon_name(icon_name);
    }
}

/// Sets a [`MenuButton`]'s icon portably.
pub(crate) fn set_menu_button_portable_icon(btn: &MenuButton, icon_name: &str) {
    if let Some((key_name, tmpl)) = should_use_bundled_fallback(icon_name) {
        let paintable = SymbolicSvgPaintable::new(key_name, tmpl);
        let img = Image::from_paintable(Some(&paintable));
        img.set_pixel_size(16);
        btn.set_child(Some(&img));
    } else {
        btn.set_icon_name(icon_name);
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    const ALL_UI_SYMBOLIC_ICONS: &[&str] = &[
        "audio-input-microphone-symbolic",
        "audio-volume-high-symbolic",
        "audio-volume-muted-symbolic",
        "bookmark-new-symbolic",
        "call-stop-symbolic",
        "camera-disabled-symbolic",
        "camera-web-symbolic",
        "chat-message-new-symbolic",
        "conflux-hand-symbolic",
        "document-edit-symbolic",
        "document-open-recent-symbolic",
        "document-open-symbolic",
        "document-send-symbolic",
        "edit-clear-symbolic",
        "edit-copy-symbolic",
        "face-smile-symbolic",
        "folder-open-symbolic",
        "go-down-symbolic",
        "go-next-symbolic",
        "go-previous-symbolic",
        "go-up-symbolic",
        "help-about-symbolic",
        "image-x-generic-symbolic",
        "mail-send-symbolic",
        "media-playback-stop-symbolic",
        "microphone-disabled-symbolic",
        "preferences-desktop-appearance-symbolic",
        "preferences-desktop-keyboard-shortcuts-symbolic",
        "preferences-system-notifications-symbolic",
        "preferences-system-symbolic",
        "screen-shared-symbolic",
        "system-users-symbolic",
        "user-trash-symbolic",
        "view-fullscreen-symbolic",
        "view-grid-symbolic",
        "view-list-symbolic",
        "view-more-symbolic",
        "view-restore-symbolic",
        "window-close-symbolic",
    ];

    #[test]
    fn every_ui_symbolic_icon_has_valid_recolorable_svg_fallback() {
        for &name in ALL_UI_SYMBOLIC_ICONS {
            let Some((key, svg)) = fallback_svg_entry(name) else {
                panic!("Missing bundled SVG fallback in icons.rs for '{name}'");
            };
            assert!(!key.is_empty(), "empty cache key for '{name}'");
            assert!(
                svg.starts_with("<svg ") && svg.ends_with("</svg>"),
                "invalid SVG wrapper for '{name}'"
            );
            assert!(
                svg.contains("CURRENT_COLOR"),
                "SVG fallback for '{name}' must use CURRENT_COLOR for CSS theme recoloring"
            );
        }
        assert!(fallback_svg_entry("nonexistent-custom-icon-symbolic").is_none());
    }
}
