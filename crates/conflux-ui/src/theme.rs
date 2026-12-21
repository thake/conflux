use gtk4::gdk;
use gtk4::prelude::*;
use gtk4::{Box as GtkBox, Button, CssProvider, Image, Label, Orientation, Overlay, Window};

/// Application visual theme mode.
///
/// `Auto` (default — Zoom / Teams v2 industry standard) follows the desktop OS theme on Pre-Join,
/// Lobby, and Settings while switching the entire active meeting window (HeaderBar, stage,
/// sidebars, and popovers) into a unified dark call shell.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum AppearanceMode {
    Auto,
    Dark,
    Light,
}

impl AppearanceMode {
    pub(crate) fn from_key(key: &str) -> Self {
        match key.trim().to_ascii_lowercase().as_str() {
            "light" => Self::Light,
            "auto" | "system" => Self::Auto,
            _ => Self::Dark,
        }
    }

    pub(crate) fn as_key(self) -> &'static str {
        match self {
            Self::Auto => "auto",
            Self::Dark => "dark",
            Self::Light => "light",
        }
    }
}

static INITIAL_GTK_PREFER_DARK: std::sync::OnceLock<bool> = std::sync::OnceLock::new();

fn initial_gtk_prefer_dark() -> bool {
    *INITIAL_GTK_PREFER_DARK.get_or_init(|| {
        gtk4::Settings::default().is_some_and(|s| {
            s.is_gtk_application_prefer_dark_theme()
                || s.gtk_theme_name()
                    .is_some_and(|n| n.to_ascii_lowercase().contains("dark"))
        })
    })
}

fn detect_system_dark() -> bool {
    let gtk_init_dark = initial_gtk_prefer_dark();
    if let Ok(theme) = std::env::var("GTK_THEME") {
        let lower = theme.to_ascii_lowercase();
        if lower.contains("dark") {
            return true;
        }
        if !lower.trim().is_empty() {
            return false;
        }
    }
    // Check freedesktop / GNOME desktop color-scheme preference (GNOME 42+, KDE 5.24+/6, Cosmic)
    if let Ok(out) = std::process::Command::new("gsettings")
        .args(["get", "org.gnome.desktop.interface", "color-scheme"])
        .output()
        && out.status.success()
    {
        let s = String::from_utf8_lossy(&out.stdout).to_ascii_lowercase();
        if s.contains("prefer-dark") {
            return true;
        }
        if s.contains("prefer-light") || s.contains("default") {
            return false;
        }
    }
    gtk_init_dark
}

/// Applies the selected [`AppearanceMode`] globally to GTK4 and synchronizes `.conflux-dark` /
/// `.conflux-light` classes on every top-level window.
pub(crate) fn apply_appearance(mode: AppearanceMode, in_meeting: bool, windows: &[&Window]) {
    // Capture the OS GTK dark-mode preference once BEFORE Conflux ever mutates it.
    let _ = initial_gtk_prefer_dark();
    let use_dark = match mode {
        AppearanceMode::Auto => in_meeting || detect_system_dark(),
        AppearanceMode::Dark => true,
        AppearanceMode::Light => false,
    };
    if let Some(settings) = gtk4::Settings::default() {
        settings.set_gtk_application_prefer_dark_theme(use_dark);
    }
    for win in windows {
        if use_dark {
            win.remove_css_class("conflux-light");
            win.add_css_class("conflux-dark");
        } else {
            win.remove_css_class("conflux-dark");
            win.add_css_class("conflux-light");
        }
    }
}

#[derive(Clone, Copy, PartialEq, Eq)]
pub(crate) enum DockStyle {
    Normal,
    Speaking,
    Danger,
    Active,
    Unread,
    Leave,
}

#[derive(Clone, Copy, PartialEq, Eq)]
pub(crate) enum StatusKind {
    Off,
    Waiting,
    Live,
}

pub(crate) fn load_app_css() {
    let provider = CssProvider::new();
    provider.load_from_string(
        r#"
        .meeting-stage {
            background-color: #14151b;
            border-radius: 10px;
        }
        window.conflux-dark {
            background-color: #121318;
            color: #f4f4f5;
        }
        window.conflux-dark headerbar {
            background-image: none;
            background-color: #1b1d24;
            color: #f4f4f5;
            border-bottom: 1px solid rgba(255, 255, 255, 0.08);
            box-shadow: none;
        }
        window.conflux-dark .meeting-root {
            background-color: #121318;
        }
        window.conflux-dark paned > separator {
            background-color: rgba(255, 255, 255, 0.08);
            min-width: 1px;
            min-height: 1px;
        }
        window.conflux-dark .sidebar-drawer {
            background-color: #1b1d24;
            border-radius: 10px;
            border: 1px solid rgba(255, 255, 255, 0.08);
            padding: 10px;
        }
        window.conflux-dark .chat-list,
        window.conflux-dark .participants-list,
        window.conflux-dark listview,
        window.conflux-dark listbox {
            background-color: transparent;
            color: #f4f4f5;
        }
        window.conflux-dark .chat-list row,
        window.conflux-dark .participants-list row {
            background-color: transparent;
        }
        window.conflux-dark .join-card {
            background-color: #1b1d24;
            border: 1px solid rgba(255, 255, 255, 0.09);
            box-shadow: 0 12px 32px rgba(0, 0, 0, 0.35);
        }
        window.conflux-dark .poll-card {
            background-color: #232630;
            border: 1px solid rgba(255, 255, 255, 0.09);
        }
        window.conflux-dark .chat-bubble-remote {
            background-color: #252833;
            color: #f4f4f5;
        }
        window.conflux-dark .chat-bubble-self {
            background-color: rgba(37, 99, 235, 0.28);
            border: 1px solid rgba(96, 165, 250, 0.26);
            color: #f4f4f5;
        }
        window.conflux-dark .chat-input-box {
            background-color: #232630;
            border: 1px solid rgba(255, 255, 255, 0.14);
        }
        window.conflux-dark .chat-input-box textview,
        window.conflux-dark .chat-input-box textview text {
            background-color: transparent;
            color: #f4f4f5;
        }
        window.conflux-dark .protocol-badge {
            background-color: rgba(59, 130, 246, 0.20);
            border-color: rgba(96, 165, 250, 0.36);
            color: #93c5fd;
        }
        window.conflux-dark .e2ee-badge {
            background-color: rgba(22, 163, 74, 0.20);
            color: #4ade80;
            border-color: rgba(74, 222, 128, 0.42);
        }
        window.conflux-dark .e2ee-hint-active {
            color: #4ade80;
        }
        window.conflux-dark .room-row {
            background-color: #232630;
            border: 1px solid rgba(255, 255, 255, 0.09);
        }
        window.conflux-dark .room-row:hover {
            background-color: rgba(59, 130, 246, 0.16);
            border-color: rgba(96, 165, 250, 0.42);
        }
        window.conflux-dark .room-tag-chip {
            background-color: rgba(59, 130, 246, 0.20);
            color: #93c5fd;
            border-color: rgba(96, 165, 250, 0.34);
        }
        window.conflux-dark .room-tag-chip:hover {
            background-color: rgba(59, 130, 246, 0.34);
        }
        window.conflux-dark .host-name-hint {
            color: #60a5fa;
        }
        window.conflux-dark .status-pill {
            background-color: rgba(255, 255, 255, 0.08);
            color: #f4f4f5;
        }
        window.conflux-dark label link {
            color: #60a5fa;
        }
        window.conflux-dark label link:hover {
            color: #93c5fd;
        }
        window.conflux-dark .dim-label {
            color: #a1a1aa;
        }
        window.conflux-dark .prejoin-mic-bar trough {
            background-color: rgba(255, 255, 255, 0.12);
        }
        window.conflux-light .prejoin-controls .dock-btn {
            background-color: #ffffff;
            color: #1f2937;
            border: 1px solid rgba(15, 23, 42, 0.16);
            box-shadow: 0 2px 6px rgba(15, 23, 42, 0.08);
        }
        window.conflux-light .prejoin-controls .dock-btn:hover {
            background-color: #f3f4f6;
        }
        window.conflux-light .prejoin-controls .dock-btn-danger {
            background-color: #dc2626;
            color: #ffffff;
            border-color: #b91c1c;
        }
        window.conflux-light .prejoin-controls .dock-btn-danger:hover {
            background-color: #b91c1c;
        }
        headerbar.compact-header {
            min-height: 28px;
            padding-top: 2px;
            padding-bottom: 2px;
            padding-left: 6px;
            padding-right: 6px;
        }
        headerbar.compact-header > windowhandle > box {
            margin-top: 0;
            margin-bottom: 0;
            padding-top: 0;
            padding-bottom: 0;
        }
        headerbar.compact-header button,
        headerbar.compact-header menubutton > button {
            min-height: 24px;
            min-width: 24px;
            padding: 1px 7px;
            font-size: 12px;
        }
        headerbar.compact-header windowcontrols button {
            min-height: 22px;
            min-width: 22px;
            padding: 0;
        }
        headerbar.compact-header .title {
            font-size: 12px;
            font-weight: 700;
        }
        headerbar.compact-header .protocol-badge,
        headerbar.compact-header .e2ee-badge,
        headerbar.compact-header .status-pill {
            padding: 1px 8px;
            font-size: 11px;
            min-height: 20px;
        }
        .e2ee-badge {
            background-color: rgba(22, 163, 74, 0.16);
            color: #15803d;
            border: 1px solid rgba(22, 163, 74, 0.45);
            border-radius: 999px;
            padding: 2px 9px;
            font-size: 11px;
            font-weight: 700;
        }
        .e2ee-hint-active {
            color: #15803d;
            font-size: 11px;
            font-weight: 600;
        }
        .diagnostics-hud {
            background-color: rgba(15, 17, 21, 0.88);
            color: #e4e4e7;
            border-radius: 10px;
            border: 1px solid rgba(255, 255, 255, 0.18);
            padding: 10px 12px;
            box-shadow: 0 8px 24px rgba(0, 0, 0, 0.50);
        }
        .diagnostics-hud-title {
            color: #93c5fd;
            font-size: 11px;
            font-weight: 700;
        }
        .diagnostics-hud-body {
            font-family: monospace;
            font-size: 11px;
            color: #e4e4e7;
        }
        .diagnostics-hud-close {
            background-image: none;
            background-color: transparent;
            color: #e4e4e7;
            border: none;
            border-radius: 999px;
            min-width: 22px;
            min-height: 22px;
            padding: 0;
            box-shadow: none;
        }
        .diagnostics-hud-close:hover {
            background-color: rgba(255, 255, 255, 0.16);
        }
        .wb-toolbar {
            background-color: rgba(24, 26, 32, 0.88);
            border: 1px solid rgba(255, 255, 255, 0.18);
            border-radius: 999px;
            padding: 3px 6px;
            box-shadow: 0 4px 14px rgba(0, 0, 0, 0.40);
        }
        .wb-toolbar button,
        .wb-toolbar togglebutton {
            background-image: none;
            background-color: transparent;
            color: #f4f4f5;
            border: none;
            border-radius: 999px;
            min-height: 28px;
            min-width: 28px;
            padding: 0 8px;
            font-size: 12px;
            font-weight: 600;
            box-shadow: none;
        }
        .wb-toolbar button:hover,
        .wb-toolbar togglebutton:hover {
            background-color: rgba(255, 255, 255, 0.14);
        }
        .wb-toolbar togglebutton:checked {
            background-color: rgba(37, 99, 235, 0.90);
            color: #ffffff;
        }
        .prejoin-mic-bar trough {
            min-height: 8px;
            border-radius: 999px;
            background-image: none;
            background-color: rgba(127, 127, 127, 0.22);
        }
        .prejoin-mic-bar progress {
            min-height: 8px;
            border-radius: 999px;
            background-image: none;
            background-color: #22c55e;
        }
        .rooms-section-title {
            font-size: 12px;
            font-weight: 600;
            opacity: 0.72;
        }
        .help-protocol-card {
            background-color: rgba(255, 255, 255, 0.04);
            border: 1px solid rgba(255, 255, 255, 0.09);
            border-radius: 10px;
            padding: 10px 12px;
        }
        .conflux-light .help-protocol-card {
            background-color: #f8fafc;
            border-color: rgba(0, 0, 0, 0.10);
        }
        .help-example-url {
            font-family: monospace;
            font-size: 11px;
            color: #60a5fa;
        }
        .conflux-light .help-example-url {
            color: #1d4ed8;
        }
        .settings-sidebar {
            background-color: #161820;
            padding: 8px 6px;
        }
        .settings-nav-row {
            border-radius: 8px;
            margin: 2px 4px;
            color: #d1d5db;
        }
        .settings-nav-row:hover {
            background-color: rgba(255, 255, 255, 0.06);
        }
        .settings-nav-row:selected {
            background-color: rgba(59, 130, 246, 0.22);
            color: #ffffff;
            font-weight: 600;
        }
        .conflux-light .settings-sidebar {
            background-color: #f3f4f6;
        }
        .conflux-light .settings-nav-row {
            color: #1f2937;
        }
        .conflux-light .settings-nav-row:hover {
            background-color: rgba(0, 0, 0, 0.05);
        }
        .conflux-light .settings-nav-row:selected {
            background-color: rgba(37, 99, 235, 0.14);
            color: #1d4ed8;
        }
        .room-row {
            background-color: rgba(127, 127, 127, 0.06);
            border: 1px solid rgba(127, 127, 127, 0.20);
            border-radius: 8px;
            padding: 3px 6px;
        }
        .room-row:hover {
            background-color: rgba(37, 99, 235, 0.09);
            border-color: rgba(37, 99, 235, 0.36);
        }
        .room-row-btn {
            padding: 2px 4px;
            min-height: 0;
        }
        .room-row-title {
            font-size: 12px;
            font-weight: 600;
        }
        .room-row-url {
            font-size: 11px;
            opacity: 0.68;
        }
        .room-tag-chip {
            background-image: none;
            background-color: rgba(37, 99, 235, 0.12);
            color: #1d4ed8;
            border: 1px solid rgba(37, 99, 235, 0.28);
            border-radius: 999px;
            padding: 1px 8px;
            min-height: 20px;
            font-size: 11px;
            font-weight: 600;
            box-shadow: none;
        }
        .room-tag-chip:hover {
            background-color: rgba(37, 99, 235, 0.22);
        }
        .host-name-hint {
            color: #1d4ed8;
            font-size: 11px;
            font-weight: 600;
        }
        .video-tile {
            background-color: #24262b;
            border-radius: 12px;
            border: 2px solid rgba(255, 255, 255, 0.08);
        }
        .video-tile-pinned {
            border-color: #3b82f6;
        }
        .video-tile-speaking {
            border-color: #22c55e;
            box-shadow: 0 0 0 1px rgba(34, 197, 94, 0.40);
        }
        .name-pill {
            background-color: rgba(15, 17, 21, 0.74);
            color: #f4f4f5;
            border-radius: 5px;
            padding: 2px 7px;
            font-size: 12px;
            font-weight: 600;
        }
        .pin-badge {
            background-color: rgba(15, 17, 21, 0.74);
            color: #e4e4e7;
            border-radius: 999px;
            padding: 3px 9px;
            font-size: 11px;
            font-weight: 600;
        }
        .pin-badge-active {
            background-color: rgba(37, 99, 235, 0.92);
            color: #ffffff;
        }
        .zoom-pill {
            background-color: rgba(15, 17, 21, 0.72);
            border-radius: 999px;
            padding: 2px 6px;
            border: 1px solid rgba(255, 255, 255, 0.14);
        }
        .zoom-btn {
            background-image: none;
            background-color: transparent;
            color: #f4f4f5;
            border: none;
            border-radius: 999px;
            min-width: 24px;
            min-height: 24px;
            padding: 0 6px;
            font-size: 12px;
            font-weight: 600;
            box-shadow: none;
        }
        .zoom-btn:hover {
            background-color: rgba(255, 255, 255, 0.16);
        }
        .avatar-circle {
            border-radius: 999px;
            min-width: 64px;
            min-height: 64px;
            color: #ffffff;
            font-size: 22px;
            font-weight: 700;
        }
        .avatar-mini {
            border-radius: 999px;
            min-width: 30px;
            min-height: 30px;
            color: #ffffff;
            font-size: 11px;
            font-weight: 700;
        }
        .audio-chip {
            background-color: #24262b;
            border-radius: 999px;
            padding: 5px 12px 5px 6px;
            border: 2px solid rgba(255, 255, 255, 0.10);
        }
        .audio-chip-speaking {
            border-color: #22c55e;
            box-shadow: 0 0 0 1px rgba(34, 197, 94, 0.40);
        }
        .audio-chip-name {
            color: #f4f4f5;
            font-size: 12px;
            font-weight: 600;
        }
        .avatar-c0 { background-color: #4f46e5; }
        .avatar-c1 { background-color: #059669; }
        .avatar-c2 { background-color: #d97706; }
        .avatar-c3 { background-color: #db2777; }
        .avatar-c4 { background-color: #0891b2; }
        .avatar-c5 { background-color: #7c3aed; }
        .stage-placeholder {
            color: #a1a1aa;
            font-size: 14px;
        }
        .self-pip {
            background-color: #111215;
            border-radius: 10px;
            border: 2px solid rgba(255, 255, 255, 0.22);
            box-shadow: 0 6px 20px rgba(0, 0, 0, 0.50);
        }
        .self-pip-speaking {
            border-color: #22c55e;
            box-shadow: 0 0 0 1px rgba(34, 197, 94, 0.45), 0 6px 20px rgba(0, 0, 0, 0.50);
        }
        .pip-close-btn {
            background-image: none;
            background-color: rgba(15, 17, 21, 0.78);
            color: #f4f4f5;
            border-radius: 999px;
            min-width: 24px;
            min-height: 24px;
            padding: 0;
            border: 1px solid rgba(255, 255, 255, 0.16);
        }
        .pip-close-btn:hover {
            background-color: rgba(220, 38, 38, 0.88);
        }
        .control-dock {
            background-color: transparent;
            border: none;
            box-shadow: none;
            padding: 4px 6px;
        }
        .control-dock separator {
            background-color: rgba(255, 255, 255, 0.18);
            margin: 6px 2px;
        }
        .dock-btn {
            background-image: none;
            background-color: rgba(24, 26, 32, 0.66);
            color: #f4f4f5;
            border-radius: 999px;
            min-height: 34px;
            padding: 0 9px;
            border: 1px solid rgba(255, 255, 255, 0.16);
            font-size: 12px;
            font-weight: 500;
            box-shadow: 0 4px 14px rgba(0, 0, 0, 0.35);
        }
        .dock-btn:hover {
            background-color: rgba(48, 52, 64, 0.86);
        }
        .dock-btn:focus {
            outline: none;
        }
        .dock-btn:focus-visible {
            outline: 2px solid rgba(255, 255, 255, 0.45);
            outline-offset: 2px;
        }
        .dock-btn-danger {
            background-color: rgba(220, 38, 38, 0.84);
            border-color: rgba(255, 255, 255, 0.18);
            color: #ffffff;
        }
        .dock-btn-speaking {
            background-color: rgba(22, 163, 74, 0.80);
            border-color: #4ade80;
            color: #ffffff;
            box-shadow: 0 0 14px rgba(34, 197, 94, 0.55);
        }
        .dock-btn-speaking:hover {
            background-color: rgba(22, 163, 74, 0.92);
        }
        .dock-btn-danger:hover {
            background-color: rgba(239, 68, 68, 0.94);
        }
        .dock-btn-active {
            background-color: rgba(37, 99, 235, 0.84);
            border-color: rgba(255, 255, 255, 0.20);
            color: #ffffff;
        }
        .dock-btn-active:hover {
            background-color: rgba(59, 130, 246, 0.94);
        }
        .dock-btn-unread {
            background-color: rgba(217, 119, 6, 0.88);
            border-color: rgba(255, 255, 255, 0.20);
            color: #ffffff;
            font-weight: 600;
        }
        .dock-btn-unread:hover {
            background-color: rgba(245, 158, 11, 0.96);
        }
        .dock-leave {
            background-color: rgba(220, 38, 38, 0.88);
            border-color: rgba(255, 255, 255, 0.18);
            color: #ffffff;
            font-weight: 600;
            padding: 0 16px;
        }
        .dock-leave:hover {
            background-color: rgba(185, 28, 28, 0.96);
        }
        .dock-icon-btn {
            min-width: 40px;
            min-height: 40px;
            padding: 0;
            border-radius: 9999px;
        }
        .dock-icon-btn-badged {
            min-width: 40px;
            min-height: 40px;
            padding: 0 12px;
            border-radius: 9999px;
        }
        .dock-more-btn {
            background-image: none;
            background-color: transparent;
            border: none;
            box-shadow: none;
            padding: 0;
        }
        .dock-more-btn > button {
            background-image: none;
            background-color: rgba(24, 26, 32, 0.66);
            color: #f4f4f5;
            border-radius: 9999px;
            min-width: 40px;
            min-height: 40px;
            padding: 0;
            border: 1px solid rgba(255, 255, 255, 0.16);
            box-shadow: 0 4px 14px rgba(0, 0, 0, 0.35);
        }
        .dock-more-btn > button:hover,
        .dock-more-btn > button:checked {
            background-color: rgba(48, 52, 64, 0.90);
        }
        .dark-popover > contents {
            background-image: none;
            background-color: rgba(24, 26, 32, 0.95);
            color: #f4f4f5;
            border: 1px solid rgba(255, 255, 255, 0.14);
            border-radius: 12px;
            box-shadow: 0 10px 28px rgba(0, 0, 0, 0.55);
        }
        .dark-popover > arrow {
            background-color: rgba(24, 26, 32, 0.95);
            border: 1px solid rgba(255, 255, 255, 0.14);
        }
        .dark-popover .dock-btn {
            background-color: transparent;
            border-color: transparent;
            box-shadow: none;
            border-radius: 8px;
            padding: 6px 12px;
        }
        .dark-popover .dock-btn:hover {
            background-color: rgba(255, 255, 255, 0.12);
        }
        .dark-popover .dock-btn-danger {
            background-color: rgba(220, 38, 38, 0.78);
        }
        .dark-popover .dock-btn-active {
            background-color: rgba(37, 99, 235, 0.78);
        }
        .dark-popover .dock-btn-unread {
            background-color: rgba(217, 119, 6, 0.85);
        }
        .status-pill {
            padding: 3px 10px;
            border-radius: 999px;
            background-color: rgba(128, 128, 128, 0.14);
        }
        .status-dot {
            min-width: 8px;
            min-height: 8px;
            border-radius: 999px;
        }
        .status-dot-live { background-color: #22c55e; }
        .status-dot-wait { background-color: #f59e0b; }
        .status-dot-off  { background-color: #9ca3af; }
        .status-label {
            font-size: 12px;
            font-weight: 600;
        }
        .protocol-badge {
            padding: 3px 10px;
            border-radius: 999px;
            background-color: rgba(37, 99, 235, 0.14);
            border: 1px solid rgba(59, 130, 246, 0.30);
            font-size: 11px;
            font-weight: 600;
        }
        .poll-card {
            padding: 10px;
            border-radius: 10px;
            background-color: rgba(128, 128, 128, 0.08);
            border: 1px solid rgba(128, 128, 128, 0.18);
        }
        .preview-card {
            background-color: #18181b;
            border-radius: 14px;
            border: 1px solid rgba(255, 255, 255, 0.10);
        }
        .preview-hint {
            color: #a1a1aa;
            font-size: 13px;
        }
        .join-card {
            padding: 24px;
            border-radius: 14px;
            background-color: rgba(128, 128, 128, 0.06);
            border: 1px solid rgba(128, 128, 128, 0.18);
        }
        .chat-bubble-remote {
            background-color: rgba(128, 128, 128, 0.12);
            border-radius: 10px;
            padding: 8px 10px;
            margin: 3px 4px;
        }
        .chat-bubble-self {
            background-color: rgba(37, 99, 235, 0.15);
            border-radius: 10px;
            padding: 8px 10px;
            margin: 3px 4px;
        }
        .chat-sender {
            font-weight: 700;
            font-size: 12px;
        }
        .chat-time {
            font-size: 11px;
            opacity: 0.65;
        }
        .chat-input-box {
            border-radius: 8px;
            border: 1px solid rgba(128, 128, 128, 0.35);
            background-color: @theme_base_color;
        }
        .chat-placeholder {
            font-size: 12px;
        }
        .typing-indicator {
            font-size: 11px;
            font-style: italic;
        }
        .system-divider-lbl {
            font-size: 11px;
            opacity: 0.68;
            padding: 2px 8px;
        }
        label link {
            color: #2563eb;
            text-decoration: underline;
        }
        label link:hover {
            color: #1d4ed8;
        }
        .participant-row {
            padding: 6px 8px;
        }
        window.presenter-window {
            background-color: #101218;
            color: #f4f4f5;
            border: 1px solid rgba(255, 255, 255, 0.10);
        }
        window.presenter-window .presenter-handle {
            background-color: #141720;
            border-bottom: 1px solid rgba(255, 255, 255, 0.08);
        }
        window.presenter-window .presenter-minibar {
            min-height: 24px;
            padding: 2px 5px 2px 8px;
        }
        window.presenter-window button.presenter-mode-btn {
            background-image: none;
            font-size: 11px;
            font-weight: 600;
            padding: 1px 8px;
            min-height: 20px;
            min-width: 0;
            margin: 0;
            border-radius: 5px;
            color: #e4e4e7;
            background-color: rgba(255, 255, 255, 0.10);
            border: 1px solid rgba(255, 255, 255, 0.12);
        }
        window.presenter-window button.presenter-mode-btn:hover {
            background-color: rgba(255, 255, 255, 0.20);
        }
        window.presenter-window button.presenter-close-btn {
            background-image: none;
            background-color: transparent;
            color: #a1a1aa;
            border: none;
            border-radius: 9999px;
            min-width: 20px;
            min-height: 20px;
            padding: 0;
            margin: 0;
        }
        window.presenter-window button.presenter-close-btn:hover {
            background-color: rgba(239, 68, 68, 0.85);
            color: #ffffff;
        }
        .presenter-title {
            font-size: 12px;
            font-weight: 600;
            color: #f4f4f5;
        }
        .presenter-sep {
            background-color: rgba(255, 255, 255, 0.08);
            min-height: 1px;
        }
        .presenter-footer {
            background-color: #141720;
            padding: 7px 8px;
        }
        .presenter-ctrl-btn {
            background-image: none;
            background-color: rgba(255, 255, 255, 0.10);
            color: #f4f4f5;
            border: 1px solid rgba(255, 255, 255, 0.14);
            border-radius: 9999px;
            min-width: 34px;
            min-height: 34px;
            padding: 0 8px;
        }
        .presenter-ctrl-btn:hover {
            background-color: rgba(255, 255, 255, 0.20);
        }
        .presenter-ctrl-btn.dock-btn-danger {
            background-color: rgba(220, 38, 38, 0.84);
        }
        .presenter-ctrl-btn.dock-btn-unread {
            background-color: rgba(217, 119, 6, 0.88);
        }
        .presenter-chat-badge {
            font-size: 11px;
            font-weight: 700;
            color: #ffffff;
        }
        .presenter-stop-btn {
            background-image: none;
            background-color: rgba(220, 38, 38, 0.90);
            color: #ffffff;
            border: 1px solid rgba(255, 255, 255, 0.18);
            border-radius: 9999px;
            min-height: 34px;
            padding: 0 12px;
            font-size: 12px;
            font-weight: 600;
        }
        .presenter-stop-btn:hover {
            background-color: rgba(185, 28, 28, 0.98);
        }
        "#,
    );
    if let Some(display) = gdk::Display::default() {
        gtk4::style_context_add_provider_for_display(
            &display,
            &provider,
            gtk4::STYLE_PROVIDER_PRIORITY_APPLICATION,
        );
    }
}

pub(crate) fn make_dock_button(
    icon_name: &str,
    label: &str,
    tooltip: &str,
    style: DockStyle,
) -> Button {
    let btn = Button::builder()
        .tooltip_text(tooltip)
        .focus_on_click(false)
        .build();
    set_dock_btn_state(&btn, icon_name, label, style);
    btn
}

pub(crate) fn set_self_pip_speaking(pip: &Overlay, speaking: bool) {
    pip.set_css_classes(if speaking {
        &["self-pip", "self-pip-speaking"][..]
    } else {
        &["self-pip"][..]
    });
}

/// Crisp 24x24 white raised-hand symbolic SVG icon (Adwaita has no hand-raise icon).
pub(crate) const HAND_ICON_SVG: &[u8] = br##"<svg xmlns="http://www.w3.org/2000/svg" width="24" height="24" viewBox="0 0 24 24" fill="none" stroke="#f4f4f5" stroke-width="1.9" stroke-linecap="round" stroke-linejoin="round"><path d="M18 11V6a2 2 0 0 0-4 0v4"/><path d="M14 10V4a2 2 0 0 0-4 0v6"/><path d="M10 10.5V5a2 2 0 0 0-4 0v9"/><path d="M18 8a2 2 0 1 1 4 0v6a8 8 0 0 1-8 8h-2c-2.8 0-4.5-.9-5.9-2.4L3.3 16a2 2 0 0 1 2.8-2.8L6 13.5"/></svg>"##;

pub(crate) fn make_icon_image(icon_name: &str) -> Image {
    if icon_name == "conflux-hand-symbolic" {
        thread_local! {
            static HAND_TEX: Option<gdk::Texture> =
                gdk::Texture::from_bytes(&gtk4::glib::Bytes::from_static(HAND_ICON_SVG)).ok();
        }
        if let Some(tex) = HAND_TEX.with(|t| t.clone()) {
            let img = Image::from_paintable(Some(&tex));
            img.set_pixel_size(18);
            return img;
        }
    }
    Image::from_icon_name(icon_name)
}

pub(crate) fn set_dock_btn_state(btn: &Button, icon_name: &str, label: &str, style: DockStyle) {
    let icon_only = btn.widget_name() == "dock-icon-only";
    let img = make_icon_image(icon_name);
    let mut has_badge = false;
    if icon_only {
        // Show only the icon on primary stage controls (with a compact badge for numeric unread counts / PTT)
        let compact_badge: Option<&str> = if label.contains("(PTT)") {
            Some("PTT")
        } else if let Some(start) = label.find('(')
            && let Some(end) = label[start + 1..].find(')')
        {
            let inner = &label[start + 1..start + 1 + end];
            if !inner.is_empty() && inner.chars().all(|c| c.is_ascii_digit()) {
                Some(inner)
            } else {
                None
            }
        } else {
            None
        };
        if let Some(badge) = compact_badge {
            has_badge = true;
            let content = GtkBox::builder()
                .orientation(Orientation::Horizontal)
                .spacing(4)
                .halign(gtk4::Align::Center)
                .valign(gtk4::Align::Center)
                .build();
            content.append(&img);
            content.append(&Label::new(Some(badge)));
            btn.set_child(Some(&content));
        } else {
            btn.set_child(Some(&img));
        }
        if !label.is_empty() {
            btn.set_tooltip_text(Some(label));
        }
    } else {
        let content = GtkBox::builder()
            .orientation(Orientation::Horizontal)
            .spacing(8)
            .halign(gtk4::Align::Start)
            .valign(gtk4::Align::Center)
            .build();
        let lbl = Label::new(Some(label));
        content.append(&img);
        content.append(&lbl);
        btn.set_child(Some(&content));
    }
    let mut classes: Vec<&str> = vec!["dock-btn"];
    match style {
        DockStyle::Normal => {}
        DockStyle::Speaking => classes.push("dock-btn-speaking"),
        DockStyle::Danger => classes.push("dock-btn-danger"),
        DockStyle::Active => classes.push("dock-btn-active"),
        DockStyle::Unread => classes.push("dock-btn-unread"),
        DockStyle::Leave => classes.push("dock-leave"),
    }
    if icon_only {
        classes.push(if has_badge {
            "dock-icon-btn-badged"
        } else {
            "dock-icon-btn"
        });
    }
    btn.set_css_classes(&classes);
}

pub(crate) fn set_header_status(
    pill: &GtkBox,
    dot: &GtkBox,
    label: &Label,
    kind: StatusKind,
    text: &str,
    tooltip: &str,
) {
    label.set_text(text);
    pill.set_tooltip_text(Some(tooltip));
    dot.set_css_classes(match kind {
        StatusKind::Live => &["status-dot", "status-dot-live"],
        StatusKind::Waiting => &["status-dot", "status-dot-wait"],
        StatusKind::Off => &["status-dot", "status-dot-off"],
    });
}

pub(crate) fn avatar_color_class(name: &str) -> &'static str {
    let hash: usize = name.bytes().fold(0usize, |acc, b| {
        acc.wrapping_mul(31).wrapping_add(b as usize)
    });
    match hash % 6 {
        0 => "avatar-c0",
        1 => "avatar-c1",
        2 => "avatar-c2",
        3 => "avatar-c3",
        4 => "avatar-c4",
        _ => "avatar-c5",
    }
}

pub(crate) fn initials_for(name: &str) -> String {
    let mut chars = String::new();
    for part in name.split_whitespace().take(2) {
        if let Some(c) = part.chars().next() {
            chars.push(c.to_ascii_uppercase());
        }
    }
    if chars.is_empty() {
        "?".to_string()
    } else {
        chars
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn hand_icon_svg_loads_valid_gdk_texture() {
        let tex = gdk::Texture::from_bytes(&gtk4::glib::Bytes::from_static(HAND_ICON_SVG))
            .expect("HAND_ICON_SVG must decode into a valid GDK texture");
        assert!(tex.width() > 0 && tex.height() > 0);
    }
}
