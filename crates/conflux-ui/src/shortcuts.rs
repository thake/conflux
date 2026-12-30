//! Configurable industry-standard keyboard shortcuts (Zoom / Teams / Meet / BBB conventions).
//!
//! Parses, formats, matches, and resolves conflicts across user-customizable key bindings
//! stored in [`crate::config::ShortcutSettings`].

use crate::config::ShortcutSettings;
use gtk4::gdk;

/// All user-configurable keyboard shortcut actions in Conflux.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum ShortcutAction {
    ToggleMic,
    PushToTalk,
    ToggleCamera,
    ToggleScreenShare,
    ToggleRaiseHand,
    ToggleChat,
    TogglePeople,
    ToggleFullscreen,
    LeaveMeeting,
}

impl ShortcutAction {
    pub const ALL: [Self; 9] = [
        Self::ToggleMic,
        Self::PushToTalk,
        Self::ToggleCamera,
        Self::ToggleScreenShare,
        Self::ToggleRaiseHand,
        Self::ToggleChat,
        Self::TogglePeople,
        Self::ToggleFullscreen,
        Self::LeaveMeeting,
    ];

    pub fn i18n_key(self) -> &'static str {
        match self {
            Self::ToggleMic => "shortcuts.toggle_mic",
            Self::PushToTalk => "shortcuts.push_to_talk",
            Self::ToggleCamera => "shortcuts.toggle_camera",
            Self::ToggleScreenShare => "shortcuts.toggle_screen_share",
            Self::ToggleRaiseHand => "shortcuts.toggle_raise_hand",
            Self::ToggleChat => "shortcuts.toggle_chat",
            Self::TogglePeople => "shortcuts.toggle_people",
            Self::ToggleFullscreen => "shortcuts.toggle_fullscreen",
            Self::LeaveMeeting => "shortcuts.leave_meeting",
        }
    }

    pub fn get(self, cfg: &ShortcutSettings) -> &str {
        match self {
            Self::ToggleMic => &cfg.toggle_mic,
            Self::PushToTalk => &cfg.push_to_talk,
            Self::ToggleCamera => &cfg.toggle_camera,
            Self::ToggleScreenShare => &cfg.toggle_screen_share,
            Self::ToggleRaiseHand => &cfg.toggle_raise_hand,
            Self::ToggleChat => &cfg.toggle_chat,
            Self::TogglePeople => &cfg.toggle_people,
            Self::ToggleFullscreen => &cfg.toggle_fullscreen,
            Self::LeaveMeeting => &cfg.leave_meeting,
        }
    }

    pub fn set(self, cfg: &mut ShortcutSettings, binding: String) {
        match self {
            Self::ToggleMic => cfg.toggle_mic = binding,
            Self::PushToTalk => cfg.push_to_talk = binding,
            Self::ToggleCamera => cfg.toggle_camera = binding,
            Self::ToggleScreenShare => cfg.toggle_screen_share = binding,
            Self::ToggleRaiseHand => cfg.toggle_raise_hand = binding,
            Self::ToggleChat => cfg.toggle_chat = binding,
            Self::TogglePeople => cfg.toggle_people = binding,
            Self::ToggleFullscreen => cfg.toggle_fullscreen = binding,
            Self::LeaveMeeting => cfg.leave_meeting = binding,
        }
    }
}

/// A parsed keyboard shortcut (`mods` + normalized lower-case `key`).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct KeyBinding {
    pub mods: gdk::ModifierType,
    pub key: gdk::Key,
}

/// Modifier mask containing only the primary accelerator modifiers (ignores NumLock/CapsLock).
pub fn normalize_mods(mods: gdk::ModifierType) -> gdk::ModifierType {
    mods & (gdk::ModifierType::CONTROL_MASK
        | gdk::ModifierType::ALT_MASK
        | gdk::ModifierType::SHIFT_MASK
        | gdk::ModifierType::SUPER_MASK)
}

/// Returns `true` for standalone modifier keys (Ctrl, Alt, Shift, Super) that cannot be bound alone.
pub fn is_modifier_key(key: gdk::Key) -> bool {
    matches!(
        key,
        gdk::Key::Control_L
            | gdk::Key::Control_R
            | gdk::Key::Shift_L
            | gdk::Key::Shift_R
            | gdk::Key::Alt_L
            | gdk::Key::Alt_R
            | gdk::Key::Meta_L
            | gdk::Key::Meta_R
            | gdk::Key::Super_L
            | gdk::Key::Super_R
            | gdk::Key::ISO_Level3_Shift
            | gdk::Key::Caps_Lock
            | gdk::Key::Num_Lock
    )
}

/// Parses a human-readable binding string (e.g. `"Ctrl+Shift+S"`, `"Alt+A"`, `"Space"`, `"F11"`).
/// Returns `None` for empty or `"None"` (disabled binding).
pub fn parse_binding(raw: &str) -> Option<KeyBinding> {
    let trimmed = raw.trim();
    if trimmed.is_empty() || trimmed.eq_ignore_ascii_case("none") {
        return None;
    }
    let mut mods = gdk::ModifierType::empty();
    let mut key_token: Option<&str> = None;
    for part in trimmed.split('+').map(str::trim).filter(|s| !s.is_empty()) {
        match part.to_ascii_lowercase().as_str() {
            "ctrl" | "control" | "primary" => mods |= gdk::ModifierType::CONTROL_MASK,
            "alt" | "mod1" => mods |= gdk::ModifierType::ALT_MASK,
            "shift" => mods |= gdk::ModifierType::SHIFT_MASK,
            "super" | "meta" | "cmd" => mods |= gdk::ModifierType::SUPER_MASK,
            _ => key_token = Some(part),
        }
    }
    let tok = key_token?;
    let key = match tok.to_ascii_lowercase().as_str() {
        "space" | "spacebar" => gdk::Key::space,
        "return" | "enter" => gdk::Key::Return,
        "tab" => gdk::Key::Tab,
        "esc" | "escape" => gdk::Key::Escape,
        "backspace" => gdk::Key::BackSpace,
        _ => {
            // Try exact GDK key name first (e.g. "F11"), then lowercase single letter
            let exact = gdk::Key::from_name(tok);
            if let Some(k) = exact.filter(|k| *k != gdk::Key::VoidSymbol) {
                k.to_lower()
            } else if tok.len() == 1 {
                let ch = tok.chars().next()?.to_ascii_lowercase();
                gdk::Key::from_name(ch.to_string())?
            } else {
                return None;
            }
        }
    };
    Some(KeyBinding {
        mods,
        key: key.to_lower(),
    })
}

/// Formats a captured `(key, mods)` press into a canonical human-readable binding string
/// (e.g. `"Ctrl+Shift+S"`, `"F11"`, `"Space"`).
pub fn format_binding(key: gdk::Key, mods: gdk::ModifierType) -> Option<String> {
    if is_modifier_key(key) || key == gdk::Key::VoidSymbol {
        return None;
    }
    let norm = normalize_mods(mods);
    let mut parts: Vec<String> = Vec::with_capacity(5);
    if norm.contains(gdk::ModifierType::CONTROL_MASK) {
        parts.push("Ctrl".to_string());
    }
    if norm.contains(gdk::ModifierType::ALT_MASK) {
        parts.push("Alt".to_string());
    }
    if norm.contains(gdk::ModifierType::SHIFT_MASK) {
        parts.push("Shift".to_string());
    }
    if norm.contains(gdk::ModifierType::SUPER_MASK) {
        parts.push("Super".to_string());
    }
    let key_str = match key {
        gdk::Key::space => "Space".to_string(),
        gdk::Key::Return | gdk::Key::KP_Enter => "Enter".to_string(),
        gdk::Key::Tab | gdk::Key::ISO_Left_Tab => "Tab".to_string(),
        gdk::Key::Escape => "Escape".to_string(),
        _ => {
            let lower = key.to_lower();
            let raw_name = lower.name()?;
            let s = raw_name.as_str();
            if s.len() == 1 {
                s.to_ascii_uppercase()
            } else {
                s.to_string()
            }
        }
    };
    parts.push(key_str);
    Some(parts.join("+"))
}

fn normalize_event_key(key: gdk::Key) -> gdk::Key {
    match key {
        gdk::Key::ISO_Left_Tab => gdk::Key::Tab,
        gdk::Key::KP_Enter => gdk::Key::Return,
        other => other.to_lower(),
    }
}

/// Matches a GTK key event `(key, mods)` against a configured binding string.
pub fn matches_binding(binding_str: &str, key: gdk::Key, mods: gdk::ModifierType) -> bool {
    let Some(expected) = parse_binding(binding_str) else {
        return false;
    };
    let actual_mods = normalize_mods(mods);
    let actual_key = normalize_event_key(key);
    actual_mods == expected.mods && actual_key == expected.key
}

fn is_ascii_latin_alnum(key: gdk::Key) -> bool {
    key.to_unicode()
        .is_some_and(|ch| ch.is_ascii_alphanumeric())
}

/// Matches a GTK key event `(key, keycode, mods)` against a configured binding string, falling
/// back to the hardware `keycode`'s keysym across all configured XKB groups via
/// `gdk::Display::map_keycode()` when the active layout is non-Latin (Cyrillic, Greek, Arabic,
/// Hebrew, Ukrainian). Skips cross-group fallback when BOTH `key` and `expected.key` are ASCII
/// Latin alphanumerics so dual-layout AZERTY/Dvorak/QWERTZ users never have Latin keys hijacked.
pub fn matches_binding_with_keycode(
    binding_str: &str,
    key: gdk::Key,
    keycode: u32,
    mods: gdk::ModifierType,
) -> bool {
    if matches_binding(binding_str, key, mods) {
        return true;
    }
    let Some(expected) = parse_binding(binding_str) else {
        return false;
    };
    if normalize_mods(mods) != expected.mods {
        return false;
    }
    if is_ascii_latin_alnum(key) && is_ascii_latin_alnum(expected.key) {
        return false;
    }
    use gtk4::gdk::prelude::DisplayExtManual;
    let Some(display) = gdk::Display::default() else {
        return false;
    };
    let Some(entries) = display.map_keycode(keycode) else {
        return false;
    };
    entries
        .into_iter()
        .any(|(_, mapped_key)| normalize_event_key(mapped_key) == expected.key)
}

/// Matches just the key of a Push-to-Talk binding on key release (since modifiers may be released
/// in any order).
pub fn matches_key_only(binding_str: &str, key: gdk::Key) -> bool {
    let Some(expected) = parse_binding(binding_str) else {
        return false;
    };
    normalize_event_key(key) == expected.key
}

/// Matches just the key of a Push-to-Talk binding across non-Latin XKB layout groups using `keycode`.
pub fn matches_key_only_with_keycode(binding_str: &str, key: gdk::Key, keycode: u32) -> bool {
    if matches_key_only(binding_str, key) {
        return true;
    }
    let Some(expected) = parse_binding(binding_str) else {
        return false;
    };
    if is_ascii_latin_alnum(key) && is_ascii_latin_alnum(expected.key) {
        return false;
    }
    use gtk4::gdk::prelude::DisplayExtManual;
    let Some(display) = gdk::Display::default() else {
        return false;
    };
    let Some(entries) = display.map_keycode(keycode) else {
        return false;
    };
    entries
        .into_iter()
        .any(|(_, mapped_key)| normalize_event_key(mapped_key) == expected.key)
}

/// Assigns `new_binding` to `action`, clearing any conflicting action that previously held the
/// exact same binding so two actions never trigger simultaneously.
pub fn assign_binding_resolving_conflicts(
    cfg: &mut ShortcutSettings,
    action: ShortcutAction,
    new_binding: String,
) -> Option<ShortcutAction> {
    let mut cleared = None;
    if let Some(parsed_new) = parse_binding(&new_binding) {
        for other in ShortcutAction::ALL {
            if other != action
                && let Some(parsed_other) = parse_binding(other.get(cfg))
                && parsed_other == parsed_new
            {
                other.set(cfg, String::new());
                cleared = Some(other);
            }
        }
    }
    action.set(cfg, new_binding);
    cleared
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn parses_formats_and_matches_industry_standard_shortcuts() {
        let defaults = ShortcutSettings::default();
        assert!(matches_binding(
            &defaults.toggle_mic,
            gdk::Key::d,
            gdk::ModifierType::CONTROL_MASK
        ));
        assert!(matches_binding(
            &defaults.toggle_mic,
            gdk::Key::D,
            gdk::ModifierType::CONTROL_MASK | gdk::ModifierType::LOCK_MASK
        ));
        assert!(!matches_binding(
            &defaults.toggle_mic,
            gdk::Key::d,
            gdk::ModifierType::CONTROL_MASK | gdk::ModifierType::SHIFT_MASK
        ));
        assert!(matches_binding(
            &defaults.toggle_screen_share,
            gdk::Key::S,
            gdk::ModifierType::CONTROL_MASK | gdk::ModifierType::SHIFT_MASK
        ));
        assert!(matches_binding(
            &defaults.push_to_talk,
            gdk::Key::space,
            gdk::ModifierType::empty()
        ));
        assert!(matches_binding(
            &defaults.toggle_fullscreen,
            gdk::Key::F11,
            gdk::ModifierType::empty()
        ));
        assert_eq!(
            format_binding(
                gdk::Key::s,
                gdk::ModifierType::CONTROL_MASK | gdk::ModifierType::SHIFT_MASK
            ),
            Some("Ctrl+Shift+S".to_string())
        );
        assert_eq!(
            format_binding(gdk::Key::Control_L, gdk::ModifierType::CONTROL_MASK),
            None
        );
    }

    #[test]
    fn conflict_resolution_clears_previous_owner() {
        let mut cfg = ShortcutSettings::default();
        let conflict = assign_binding_resolving_conflicts(
            &mut cfg,
            ShortcutAction::ToggleCamera,
            "Ctrl+D".to_string(),
        );
        assert_eq!(conflict, Some(ShortcutAction::ToggleMic));
        assert_eq!(cfg.toggle_camera, "Ctrl+D");
        assert!(cfg.toggle_mic.is_empty());
    }

    #[test]
    fn kp_enter_matches_enter_binding_and_key_only() {
        let formatted = format_binding(gdk::Key::KP_Enter, gdk::ModifierType::empty())
            .expect("format KP_Enter");
        assert_eq!(formatted, "Enter");
        assert!(
            matches_binding(&formatted, gdk::Key::KP_Enter, gdk::ModifierType::empty()),
            "R3.8: KP_Enter formatted as 'Enter' must match matches_binding"
        );
        assert!(
            matches_key_only(&formatted, gdk::Key::KP_Enter),
            "R3.8: KP_Enter formatted as 'Enter' must match matches_key_only for PTT release"
        );
    }

    #[test]
    fn non_latin_keycode_guard_never_hijacks_dual_latin_layouts() {
        assert!(is_ascii_latin_alnum(gdk::Key::a));
        assert!(is_ascii_latin_alnum(gdk::Key::Q));
        assert!(is_ascii_latin_alnum(gdk::Key::_5));
        assert!(!is_ascii_latin_alnum(gdk::Key::Cyrillic_de));
        assert!(!is_ascii_latin_alnum(gdk::Key::Greek_delta));
        assert!(!is_ascii_latin_alnum(gdk::Key::space));

        // Dual-layout AZERTY/QWERTY guard: Ctrl+A must NEVER cross-group match Ctrl+Q
        assert!(!matches_binding_with_keycode(
            "Ctrl+Q",
            gdk::Key::a,
            24,
            gdk::ModifierType::CONTROL_MASK,
        ));
        // Wrong modifier must also never match even with valid keycode
        assert!(!matches_binding_with_keycode(
            "Ctrl+D",
            gdk::Key::Cyrillic_de,
            40,
            gdk::ModifierType::ALT_MASK,
        ));
    }
}
