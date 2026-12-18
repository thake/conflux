use serde::{Deserialize, Serialize};
use std::path::PathBuf;

const MAX_RECENT_MEETINGS: usize = 8;

/// Persisted user preferences & recent meetings stored in
/// `$XDG_CONFIG_HOME/sfb-linux/settings.json` (or `~/.config/sfb-linux/settings.json`).
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
#[serde(default)]
pub struct UserSettings {
    pub display_name: String,
    pub selected_mic: Option<String>,
    pub selected_speaker: Option<String>,
    pub selected_camera: Option<String>,
    pub default_layout: String,
    pub join_muted: bool,
    pub hide_self_view: bool,
    pub hide_non_video: bool,
    pub recent_meetings: Vec<String>,
}

impl Default for UserSettings {
    fn default() -> Self {
        Self {
            display_name: "Linux Guest".to_string(),
            selected_mic: None,
            selected_speaker: None,
            selected_camera: None,
            default_layout: "gallery".to_string(),
            join_muted: false,
            hide_self_view: false,
            hide_non_video: false,
            recent_meetings: Vec::new(),
        }
    }
}

impl UserSettings {
    pub fn config_path() -> Option<PathBuf> {
        if let Ok(xdg) = std::env::var("XDG_CONFIG_HOME") {
            if !xdg.trim().is_empty() {
                return Some(PathBuf::from(xdg).join("sfb-linux").join("settings.json"));
            }
        }
        std::env::var("HOME")
            .ok()
            .filter(|h| !h.trim().is_empty())
            .map(|h| {
                PathBuf::from(h)
                    .join(".config")
                    .join("sfb-linux")
                    .join("settings.json")
            })
    }

    pub fn load() -> Self {
        let Some(path) = Self::config_path() else {
            return Self::default();
        };
        std::fs::read_to_string(&path)
            .ok()
            .and_then(|raw| serde_json::from_str(&raw).ok())
            .unwrap_or_default()
    }

    pub fn save(&self) {
        let Some(path) = Self::config_path() else {
            return;
        };
        if let Some(parent) = path.parent() {
            let _ = std::fs::create_dir_all(parent);
        }
        if let Ok(json) = serde_json::to_string_pretty(self) {
            let _ = std::fs::write(&path, json);
        }
    }

    pub fn record_recent_meeting(&mut self, url: &str) {
        let trimmed = url.trim();
        if trimmed.is_empty() {
            return;
        }
        self.recent_meetings.retain(|u| !u.eq_ignore_ascii_case(trimmed));
        self.recent_meetings.insert(0, trimmed.to_string());
        self.recent_meetings.truncate(MAX_RECENT_MEETINGS);
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn deduplicates_and_caps_recent_meetings() {
        let mut s = UserSettings::default();
        for i in 0..10 {
            s.record_recent_meeting(&format!("https://meet.example.com/alice/M{i}"));
        }
        assert_eq!(s.recent_meetings.len(), MAX_RECENT_MEETINGS);
        assert_eq!(s.recent_meetings[0], "https://meet.example.com/alice/M9");

        s.record_recent_meeting("https://meet.example.com/alice/M5");
        assert_eq!(s.recent_meetings.len(), MAX_RECENT_MEETINGS);
        assert_eq!(s.recent_meetings[0], "https://meet.example.com/alice/M5");
    }

    #[test]
    fn roundtrips_settings_json() {
        let mut s = UserSettings::default();
        s.display_name = "Anna Weber".into();
        s.join_muted = true;
        s.default_layout = "top_strip".into();
        s.record_recent_meeting("https://meet.example.com/bob/1234");
        let json = serde_json::to_string(&s).unwrap();
        let parsed: UserSettings = serde_json::from_str(&json).unwrap();
        assert_eq!(parsed, s);
    }

    #[test]
    fn handles_partial_unknown_and_corrupted_json_gracefully() {
        // Backward compatibility: missing fields fall back to Default
        let partial: UserSettings =
            serde_json::from_str(r#"{"display_name":"Clara Neumann"}"#).unwrap();
        assert_eq!(partial.display_name, "Clara Neumann");
        assert_eq!(partial.default_layout, "gallery");
        assert!(!partial.join_muted);

        // Forward compatibility: unknown future fields do not break deserialization
        let future: UserSettings = serde_json::from_str(
            r#"{"display_name":"Jonas","future_flag":true,"nested":{"a":1}}"#,
        )
        .unwrap();
        assert_eq!(future.display_name, "Jonas");

        // Case-insensitive deduplication & empty URL rejection
        let mut s = UserSettings::default();
        s.record_recent_meeting("   ");
        assert!(s.recent_meetings.is_empty());
        s.record_recent_meeting("https://meet.example.com/Alice/1234");
        s.record_recent_meeting("https://meet.example.com/alice/1234");
        assert_eq!(s.recent_meetings.len(), 1);
    }

    #[test]
    fn saves_and_loads_settings_in_temp_xdg_dir() {
        let tmp = std::env::temp_dir().join(format!(
            "sfb-ui-config-test-{}",
            std::process::id()
        ));
        let _ = std::fs::remove_dir_all(&tmp);
        let path = tmp.join("sfb-linux").join("settings.json");
        std::fs::create_dir_all(path.parent().unwrap()).unwrap();

        let mut s = UserSettings::default();
        s.display_name = "Marie Hoffmann".into();
        s.join_muted = true;
        s.record_recent_meeting("https://meet.example.com/org/ROOM1");
        std::fs::write(&path, serde_json::to_string_pretty(&s).unwrap()).unwrap();

        let loaded: UserSettings =
            serde_json::from_str(&std::fs::read_to_string(&path).unwrap()).unwrap();
        assert_eq!(loaded, s);

        // Corrupted JSON falls back cleanly
        std::fs::write(&path, "{not valid json").unwrap();
        let fallback: UserSettings = serde_json::from_str(&std::fs::read_to_string(&path).unwrap())
            .unwrap_or_default();
        assert_eq!(fallback, UserSettings::default());

        let _ = std::fs::remove_dir_all(&tmp);
    }
}
