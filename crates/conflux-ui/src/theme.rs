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

static CACHED_SYSTEM_DARK: std::sync::OnceLock<bool> = std::sync::OnceLock::new();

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
    // Cache desktop color-scheme detection once per process so switching pages back to
    // Pre-Join/Lobby never spawns a blocking `gsettings` subprocess on the GTK main thread.
    *CACHED_SYSTEM_DARK.get_or_init(|| {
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
    })
}

/// Applies `.conflux-dark` or `.conflux-light` CSS class to a single top-level window.
pub(crate) fn apply_window_appearance(win: &Window, use_dark: bool) {
    if use_dark {
        win.remove_css_class("conflux-light");
        win.add_css_class("conflux-dark");
    } else {
        win.remove_css_class("conflux-dark");
        win.add_css_class("conflux-light");
    }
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
        apply_window_appearance(win, use_dark);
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
    provider.load_from_string(include_str!("app.css"));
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
            btn.update_property(&[gtk4::accessible::Property::Label(label)]);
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

    #[test]
    fn mic_level_bar_css_clears_theme_accent_borders() {
        // Normalize whitespace so CSS indentation changes do not break the invariant test.
        let normalized: String = include_str!("app.css")
            .split_whitespace()
            .collect::<Vec<_>>()
            .join(" ");
        assert!(
            normalized.contains(
                "progressbar.mic-level-bar, progressbar.mic-level-bar > trough, progressbar.mic-level-bar > trough > progress { border: none;"
            ),
            "mic-level-bar must clear desktop theme borders on progressbar, trough, and progress"
        );
    }
}
