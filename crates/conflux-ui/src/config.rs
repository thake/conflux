use serde::{Deserialize, Serialize};
use std::collections::HashMap;
use std::path::PathBuf;

const MAX_RECENT_MEETINGS: usize = 8;
const MAX_BREAKOUT_TEMPLATES: usize = 50;
pub const MAX_BACKGROUND_RULES: usize = 50;

/// Target room scope for an automatic virtual background rule.
#[derive(Debug, Clone, Copy, Default, Serialize, Deserialize, PartialEq, Eq)]
#[serde(rename_all = "snake_case")]
pub enum BackgroundRuleScope {
    #[default]
    Any,
    Conference,
    Breakout,
}

/// Ordered pattern rule mapping a conference or breakout room name/URL to a virtual background.
#[derive(Debug, Clone, Default, Serialize, Deserialize, PartialEq, Eq)]
#[serde(default)]
pub struct BackgroundRule {
    pub id: String,
    pub pattern: String,
    pub scope: BackgroundRuleScope,
    pub background_effect: String,
}

/// A user-saved breakout room template (number of rooms + optional custom room names).
#[derive(Debug, Clone, Default, Serialize, Deserialize, PartialEq, Eq)]
#[serde(default)]
pub struct BreakoutRoomTemplate {
    pub id: String,
    pub name: String,
    pub room_count: u32,
    pub room_names: Vec<String>,
}

/// A user-saved conference room bookmark with a custom name and optional searchable tags.
#[derive(Debug, Clone, Default, Serialize, Deserialize, PartialEq, Eq)]
#[serde(default)]
pub struct SavedRoom {
    pub id: String,
    pub name: String,
    pub url: String,
    pub tags: Vec<String>,
    pub last_used_unix: i64,
}

/// Configurable industry-standard keyboard shortcuts (Zoom / Teams / Meet / BBB conventions).
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
#[serde(default)]
pub struct ShortcutSettings {
    pub toggle_mic: String,
    pub push_to_talk: String,
    pub toggle_camera: String,
    pub toggle_screen_share: String,
    pub toggle_raise_hand: String,
    pub toggle_chat: String,
    pub toggle_people: String,
    pub toggle_fullscreen: String,
    pub leave_meeting: String,
}

impl Default for ShortcutSettings {
    fn default() -> Self {
        Self {
            toggle_mic: "Ctrl+D".to_string(),
            push_to_talk: "Space".to_string(),
            toggle_camera: "Ctrl+E".to_string(),
            toggle_screen_share: "Ctrl+Shift+S".to_string(),
            toggle_raise_hand: "Ctrl+Shift+H".to_string(),
            toggle_chat: "Ctrl+Shift+C".to_string(),
            toggle_people: "Ctrl+Shift+P".to_string(),
            toggle_fullscreen: "F11".to_string(),
            leave_meeting: "Ctrl+Shift+Q".to_string(),
        }
    }
}

/// Configurable sound chime & Freedesktop desktop notification preferences.
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
#[serde(default)]
pub struct NotificationSettings {
    pub sound_enabled: bool,
    pub desktop_enabled: bool,
    pub only_when_unfocused: bool,
    pub on_chat: bool,
    pub on_participant_join_leave: bool,
    pub on_hand_raised: bool,
    pub on_lobby_event: bool,
    pub on_connection_change: bool,
}

impl Default for NotificationSettings {
    fn default() -> Self {
        Self {
            sound_enabled: true,
            desktop_enabled: true,
            only_when_unfocused: true,
            on_chat: true,
            on_participant_join_leave: true,
            on_hand_raised: true,
            on_lobby_event: true,
            on_connection_change: true,
        }
    }
}

/// Persisted user preferences & recent meetings stored in
/// `$XDG_CONFIG_HOME/conflux/settings.json` (or `~/.config/conflux/settings.json`).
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
    pub hide_whiteboard: bool,
    pub breakout_default_rooms: u32,
    pub breakout_default_minutes: u32,
    pub presenter_window_on_share: bool,
    /// Configurable window behavior when starting screen share: `"auto"` (Full Window on
    /// 2nd monitor, Minimal Mode on single monitor), `"full_window"`, or `"minimal"`.
    pub share_start_mode: String,
    pub share_screen_audio: bool,
    pub language: String,
    pub appearance: String,
    pub noise_suppression: String,
    pub echo_cancellation: bool,
    pub auto_gain_control: bool,
    pub hardware_acceleration: bool,
    pub simulcast_enabled: bool,
    pub max_videos_per_page: u32,
    pub camera_resolution: String,
    pub video_codec_preference: String,
    pub background_effect: String,
    pub segmentation_quality: String,
    /// Ordered room/breakout name pattern rules that auto-assign a virtual background (first match wins).
    pub background_rules: Vec<BackgroundRule>,
    pub shortcuts: ShortcutSettings,
    pub notifications: NotificationSettings,
    pub recent_meetings: Vec<String>,
    pub saved_rooms: Vec<SavedRoom>,
    /// User-saved breakout room templates (custom room names + room count).
    pub breakout_templates: Vec<BreakoutRoomTemplate>,
    /// Last chosen display name per conferencing installation hostname (lowercased `host[:port]`).
    pub host_display_names: HashMap<String, String>,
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
            hide_whiteboard: false,
            breakout_default_rooms: 15,
            breakout_default_minutes: 15,
            presenter_window_on_share: true,
            share_start_mode: "auto".to_string(),
            share_screen_audio: true,
            language: "auto".to_string(),
            appearance: "dark".to_string(),
            noise_suppression: "ai_studio".to_string(),
            echo_cancellation: true,
            auto_gain_control: true,
            hardware_acceleration: true,
            simulcast_enabled: true,
            max_videos_per_page: 9,
            camera_resolution: "720p".to_string(),
            video_codec_preference: "auto".to_string(),
            background_effect: "off".to_string(),
            segmentation_quality: "balanced".to_string(),
            background_rules: Vec::new(),
            shortcuts: ShortcutSettings::default(),
            notifications: NotificationSettings::default(),
            recent_meetings: Vec::new(),
            saved_rooms: Vec::new(),
            breakout_templates: Vec::new(),
            host_display_names: HashMap::new(),
        }
    }
}

impl UserSettings {
    pub fn audio_processing_config(&self) -> conflux_media::AudioProcessingConfig {
        conflux_media::AudioProcessingConfig {
            echo_cancellation: self.echo_cancellation,
            auto_gain_control: self.auto_gain_control,
            high_pass_filter: true,
            noise_suppression: conflux_media::NoiseSuppressionMode::from_key(
                &self.noise_suppression,
            ),
        }
    }

    pub fn config_path() -> Option<PathBuf> {
        directories::ProjectDirs::from("", "", "conflux")
            .map(|dirs| dirs.config_dir().join("settings.json"))
    }

    pub fn load() -> Self {
        let Some(path) = Self::config_path() else {
            return Self::default();
        };
        let raw = match std::fs::read_to_string(&path) {
            Ok(raw) => raw,
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => return Self::default(),
            Err(e) => {
                tracing::warn!(error = %e, path = %path.display(), "Failed to read settings.json");
                return Self::default();
            }
        };
        match serde_json::from_str::<Self>(&raw) {
            Ok(mut settings) => {
                settings.max_videos_per_page = settings.max_videos_per_page.clamp(1, 25);
                if !matches!(
                    settings.share_start_mode.as_str(),
                    "auto" | "full_window" | "minimal"
                ) {
                    settings.share_start_mode = "auto".to_string();
                }
                settings
            }
            Err(e) => {
                tracing::warn!(error = %e, path = %path.display(), "Corrupted settings.json; falling back to defaults");
                Self::default()
            }
        }
    }

    pub fn save(&self) {
        let Some(path) = Self::config_path() else {
            return;
        };
        if let Some(parent) = path.parent() {
            if let Err(e) = std::fs::create_dir_all(parent) {
                tracing::warn!(error = %e, path = %parent.display(), "Failed to create config directory");
                return;
            }
            #[cfg(unix)]
            {
                use std::os::unix::fs::PermissionsExt;
                let _ = std::fs::set_permissions(parent, std::fs::Permissions::from_mode(0o700));
            }
        }
        let json = match serde_json::to_string_pretty(self) {
            Ok(j) => j,
            Err(e) => {
                tracing::warn!(error = %e, "Failed to serialize settings.json");
                return;
            }
        };
        let tmp_path = path.with_extension("json.tmp");
        #[cfg(unix)]
        let write_res = (|| -> std::io::Result<()> {
            use std::io::Write;
            use std::os::unix::fs::{OpenOptionsExt, PermissionsExt};
            let mut f = std::fs::OpenOptions::new()
                .write(true)
                .create(true)
                .truncate(true)
                .mode(0o600)
                .open(&tmp_path)?;
            f.set_permissions(std::fs::Permissions::from_mode(0o600))?;
            f.write_all(json.as_bytes())?;
            f.sync_all()?;
            std::fs::rename(&tmp_path, &path)
        })();
        #[cfg(not(unix))]
        let write_res =
            std::fs::write(&tmp_path, json).and_then(|_| std::fs::rename(&tmp_path, &path));
        if let Err(e) = write_res {
            tracing::warn!(error = %e, path = %path.display(), "Failed to save settings.json");
        }
    }

    pub fn record_recent_meeting(&mut self, url: &str) {
        let trimmed = url.trim();
        if trimmed.is_empty() {
            return;
        }
        let clean = redact_url_secrets(trimmed);
        self.recent_meetings
            .retain(|u| !u.eq_ignore_ascii_case(&clean));
        self.recent_meetings.insert(0, clean);
        self.recent_meetings.truncate(MAX_RECENT_MEETINGS);
    }

    /// Saves or updates a breakout room template by case-insensitive name.
    /// Clamps `room_count` to `1..=24`, trims per-room custom names, and caps total templates.
    pub fn save_breakout_template(
        &mut self,
        name: &str,
        room_count: u32,
        room_names: &[String],
    ) -> Option<BreakoutRoomTemplate> {
        let clean_name = name.trim();
        if clean_name.is_empty() {
            return None;
        }
        let count = room_count.clamp(1, 24);
        let mut normalized_names: Vec<String> = (0..count as usize)
            .map(|i| {
                room_names
                    .get(i)
                    .map(|s| s.trim().to_string())
                    .unwrap_or_default()
            })
            .collect();
        if normalized_names.iter().all(String::is_empty) {
            normalized_names.clear();
        }
        if let Some(pos) = self
            .breakout_templates
            .iter()
            .position(|t| t.name.eq_ignore_ascii_case(clean_name))
        {
            let mut existing = self.breakout_templates.remove(pos);
            existing.name = clean_name.to_string();
            existing.room_count = count;
            existing.room_names = normalized_names;
            self.breakout_templates.insert(0, existing.clone());
            return Some(existing);
        }
        static TPL_SEQ: std::sync::atomic::AtomicU64 = std::sync::atomic::AtomicU64::new(1);
        let now_ms = std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .map(|d| d.as_millis())
            .unwrap_or(0);
        let seq = TPL_SEQ.fetch_add(1, std::sync::atomic::Ordering::Relaxed);
        let tpl = BreakoutRoomTemplate {
            id: format!("brtpl-{now_ms}-{seq}"),
            name: clean_name.to_string(),
            room_count: count,
            room_names: normalized_names,
        };
        self.breakout_templates.insert(0, tpl.clone());
        self.breakout_templates.truncate(MAX_BREAKOUT_TEMPLATES);
        Some(tpl)
    }

    pub fn delete_breakout_template(&mut self, id: &str) -> bool {
        let before = self.breakout_templates.len();
        self.breakout_templates.retain(|t| t.id != id);
        self.breakout_templates.len() < before
    }

    /// Saves or updates a conference room bookmark (secret query parameters are stripped).
    pub fn save_room(
        &mut self,
        id: Option<&str>,
        name: &str,
        url: &str,
        tags: Vec<String>,
    ) -> Option<SavedRoom> {
        let clean_url = redact_url_secrets(url.trim());
        if clean_url.is_empty() {
            return None;
        }
        let clean_name = if name.trim().is_empty() {
            suggest_room_name(&clean_url)
        } else {
            name.trim().to_string()
        };
        let clean_tags = normalize_tags(tags);
        let now_unix = std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .map(|d| d.as_secs() as i64)
            .unwrap_or(0);

        if let Some(existing_id) = id.filter(|s| !s.is_empty())
            && let Some(pos) = self.saved_rooms.iter().position(|r| r.id == existing_id)
        {
            let mut room = self.saved_rooms.remove(pos);
            room.name = clean_name;
            room.url = clean_url;
            room.tags = clean_tags;
            room.last_used_unix = now_unix;
            self.saved_rooms.insert(0, room.clone());
            return Some(room);
        }

        if let Some(pos) = self
            .saved_rooms
            .iter()
            .position(|r| r.url.eq_ignore_ascii_case(&clean_url))
        {
            let mut room = self.saved_rooms.remove(pos);
            room.name = clean_name;
            room.url = clean_url;
            room.tags = clean_tags;
            room.last_used_unix = now_unix;
            self.saved_rooms.insert(0, room.clone());
            return Some(room);
        }

        let new_id = format!(
            "room-{now_unix}-{}",
            self.saved_rooms.len().saturating_add(1)
        );
        let room = SavedRoom {
            id: new_id,
            name: clean_name,
            url: clean_url,
            tags: clean_tags,
            last_used_unix: now_unix,
        };
        self.saved_rooms.insert(0, room.clone());
        Some(room)
    }

    pub fn delete_saved_room(&mut self, id: &str) -> bool {
        let before = self.saved_rooms.len();
        self.saved_rooms.retain(|r| r.id != id);
        self.saved_rooms.len() != before
    }

    /// Remembers the chosen display name for this conferencing installation's hostname and
    /// bumps `last_used_unix` on any matching saved room.
    pub fn record_host_display_name(&mut self, url: &str, display_name: &str) {
        let trimmed_name = display_name.trim();
        if !trimmed_name.is_empty() {
            self.display_name = trimmed_name.to_string();
            if let Some(host) = extract_host_key(url) {
                self.host_display_names
                    .insert(host, trimmed_name.to_string());
            }
        }
        let clean_url = redact_url_secrets(url.trim());
        if let Some(pos) = self
            .saved_rooms
            .iter()
            .position(|r| r.url.eq_ignore_ascii_case(&clean_url))
        {
            let now_unix = std::time::SystemTime::now()
                .duration_since(std::time::UNIX_EPOCH)
                .map(|d| d.as_secs() as i64)
                .unwrap_or(0);
            let mut room = self.saved_rooms.remove(pos);
            room.last_used_unix = now_unix;
            self.saved_rooms.insert(0, room);
        }
    }

    /// Looks up the last chosen display name for the installation host in `url`.
    pub fn display_name_for_url(&self, url: &str) -> Option<&str> {
        let host = extract_host_key(url)?;
        self.host_display_names.get(&host).map(String::as_str)
    }
}

/// Normalizes a conferencing URL into its installation host key (lowercased `host`, preserving
/// non-default ports like `localhost:8444` while stripping `:80` and `:443`).
pub fn extract_host_key(raw_url: &str) -> Option<String> {
    let mut s = raw_url.trim();
    if s.is_empty() {
        return None;
    }
    // Unwrap `lync15:https://...` or `lync15classic:https://...`
    let lower_prefix = s.to_ascii_lowercase();
    if let Some(rest) = lower_prefix
        .strip_prefix("lync15classic:")
        .or_else(|| lower_prefix.strip_prefix("lync15:"))
    {
        s = &s[s.len() - rest.len()..];
    }
    let after_scheme = if let Some((_, rest)) = s.split_once("://") {
        rest
    } else if !s.contains(' ') {
        let host_part = s.split(['/', '?', '#']).next().unwrap_or("");
        let lower_hp = host_part.to_ascii_lowercase();
        if host_part.contains('.')
            || lower_hp == "localhost"
            || lower_hp.starts_with("localhost:")
            || lower_hp.starts_with("[::1]")
        {
            s
        } else {
            return None;
        }
    } else {
        return None;
    };
    let authority = after_scheme.split(['/', '?', '#']).next().unwrap_or("");
    let host_port = authority.rsplit('@').next().unwrap_or("").trim();
    if host_port.is_empty() {
        return None;
    }
    let lower = host_port.to_ascii_lowercase();
    let normalized = lower
        .strip_suffix(":443")
        .or_else(|| lower.strip_suffix(":80"))
        .unwrap_or(&lower)
        .to_string();
    if normalized.is_empty() || normalized.contains(' ') {
        None
    } else {
        Some(normalized)
    }
}

/// Parses comma/semicolon/whitespace-separated tag input into clean deduplicated lowercase tags.
pub fn parse_tags(raw: &str) -> Vec<String> {
    normalize_tags(
        raw.split([',', ';', ' ', '\t', '\n'])
            .map(str::to_string)
            .collect(),
    )
}

fn normalize_tags(tags: Vec<String>) -> Vec<String> {
    let mut out = Vec::new();
    for t in tags {
        let clean = t.trim().trim_start_matches('#').trim().to_ascii_lowercase();
        if !clean.is_empty() && !out.iter().any(|existing| existing == &clean) {
            out.push(clean);
        }
    }
    out
}

/// Derives a friendly default room name from a conference URL (e.g. `meet.jit.si / weekly-sync`).
pub fn suggest_room_name(raw_url: &str) -> String {
    let clean = redact_url_secrets(raw_url.trim());
    let host = extract_host_key(&clean).unwrap_or_else(|| clean.clone());
    let path_tail = clean
        .split_once("://")
        .map(|(_, r)| r)
        .unwrap_or(&clean)
        .split_once('/')
        .map(|(_, p)| p.split(['?', '#']).next().unwrap_or(""))
        .unwrap_or("")
        .trim_matches('/');
    let last_seg = path_tail
        .rsplit('/')
        .find(|seg| !seg.is_empty() && !seg.eq_ignore_ascii_case("join"))
        .unwrap_or("");
    if last_seg.is_empty() {
        host
    } else {
        format!("{last_seg} ({host})")
    }
}

/// Case-insensitive multi-token search across room name, tags (with or without leading `#`), and URL.
pub fn matches_room_query(query: &str, name: &str, url: &str, tags: &[String]) -> bool {
    let q = query.trim();
    if q.is_empty() {
        return true;
    }
    let name_l = name.to_ascii_lowercase();
    let url_l = url.to_ascii_lowercase();
    q.split_whitespace().all(|raw_tok| {
        let tok = raw_tok.trim_start_matches('#').to_ascii_lowercase();
        if tok.is_empty() {
            return true;
        }
        name_l.contains(&tok)
            || url_l.contains(&tok)
            || tags.iter().any(|t| t.to_ascii_lowercase().contains(&tok))
    })
}

/// Strips sensitive bearer/session/passphrase query parameters, URL userinfo passwords,
/// and fragment secrets (`jwt`, `e2ee`, `passphrase`, `access_token`, `sessionToken`,
/// `checksum`, `password`, `passcode`, `token`, `secret`, `key`, `pwd`, `pin`) from a URL
/// before logging or persisting.
fn decode_percent_key(raw: &str) -> String {
    let bytes = raw.as_bytes();
    let mut out = Vec::with_capacity(bytes.len());
    let mut i = 0;
    while i < bytes.len() {
        if bytes[i] == b'%'
            && i + 2 < bytes.len()
            && let Ok(hex) = std::str::from_utf8(&bytes[i + 1..i + 3])
            && let Ok(val) = u8::from_str_radix(hex, 16)
        {
            out.push(val);
            i += 3;
            continue;
        }
        out.push(bytes[i]);
        i += 1;
    }
    String::from_utf8_lossy(&out).into_owned()
}

fn filter_query_pairs(qs: &str, depth: u8) -> Vec<String> {
    qs.split('&')
        .filter_map(|pair| {
            let (raw_key, raw_val) = match pair.split_once('=') {
                Some((k, v)) => (k, Some(v)),
                None => (pair, None),
            };
            let decoded_key = decode_percent_key(raw_key);
            if conflux_core::protocol::is_sensitive_url_key(&decoded_key) {
                return None;
            }
            if depth < 2
                && decoded_key.eq_ignore_ascii_case("url")
                && let Some(val) = raw_val
            {
                let decoded_val = decode_percent_key(val);
                let redacted_nested = redact_url_secrets_inner(&decoded_val, depth + 1);
                if redacted_nested != decoded_val {
                    return Some(format!("{raw_key}={redacted_nested}"));
                }
            }
            Some(pair.to_string())
        })
        .collect()
}

pub fn redact_url_secrets(raw: &str) -> String {
    redact_url_secrets_inner(raw, 0)
}

fn redact_url_secrets_inner(raw: &str, depth: u8) -> String {
    let trimmed = raw.trim();
    if trimmed.is_empty() {
        return String::new();
    }
    let (without_frag, fragment) = match trimmed.split_once('#') {
        Some((b, f)) => (b, Some(f)),
        None => (trimmed, None),
    };
    let (base_raw, query) = match without_frag.split_once('?') {
        Some((b, q)) => (b, Some(q)),
        None => (without_frag, None),
    };
    // Strip userinfo password if present (`scheme://user:pass@host/path` -> `scheme://user@host/path`)
    let base = if let Some((scheme, rest)) = base_raw.split_once("://") {
        let auth_end = rest.find('/').unwrap_or(rest.len());
        let (auth, path) = rest.split_at(auth_end);
        if let Some((userinfo, host)) = auth.rsplit_once('@')
            && let Some((user, _pass)) = userinfo.split_once(':')
        {
            format!("{scheme}://{user}@{host}{path}")
        } else {
            base_raw.to_string()
        }
    } else {
        base_raw.to_string()
    };

    let mut out = base;
    if let Some(q) = query {
        let kept = filter_query_pairs(q, depth);
        if !kept.is_empty() {
            out.push('?');
            out.push_str(&kept.join("&"));
        }
    }
    if let Some(frag) = fragment {
        let cleaned_frag = if let Some((prefix, qs)) = frag.split_once('?') {
            let kept = filter_query_pairs(qs, depth);
            if kept.is_empty() {
                prefix.to_string()
            } else {
                format!("{prefix}?{}", kept.join("&"))
            }
        } else if frag.contains('=') {
            filter_query_pairs(frag, depth).join("&")
        } else {
            frag.to_string()
        };
        if !cleaned_frag.is_empty() {
            out.push('#');
            out.push_str(&cleaned_frag);
        }
    }
    out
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
        let mut s = UserSettings {
            display_name: "Anna Weber".into(),
            join_muted: true,
            default_layout: "top_strip".into(),
            breakout_default_rooms: 8,
            breakout_default_minutes: 25,
            video_codec_preference: "vp9".into(),
            ..Default::default()
        };
        s.record_recent_meeting("https://meet.example.com/bob/1234");
        let json = serde_json::to_string(&s).unwrap();
        let parsed: UserSettings = serde_json::from_str(&json).unwrap();
        assert_eq!(parsed, s);
    }

    #[test]
    fn breakout_templates_upsert_normalize_persist_and_delete() {
        let mut s = UserSettings::default();
        assert!(s.save_breakout_template("   ", 3, &[]).is_none());

        let t1 = s
            .save_breakout_template(
                " Sprint Teams ",
                3,
                &[
                    " Design ".into(),
                    "".into(),
                    "Backend".into(),
                    "Ignored4".into(),
                ],
            )
            .expect("save template");
        assert_eq!(t1.name, "Sprint Teams");
        assert_eq!(t1.room_count, 3);
        assert_eq!(t1.room_names, vec!["Design", "", "Backend"]);

        // Updating by case-insensitive name preserves id and replaces count/names.
        let t1_upd = s
            .save_breakout_template("sprint teams", 99, &["Alpha".into(), "Beta".into()])
            .expect("update template");
        assert_eq!(t1_upd.id, t1.id);
        assert_eq!(t1_upd.room_count, 24);
        assert_eq!(t1_upd.room_names.len(), 24);
        assert_eq!(t1_upd.room_names[0], "Alpha");
        assert_eq!(t1_upd.room_names[1], "Beta");
        assert_eq!(s.breakout_templates.len(), 1);

        // JSON roundtrip + delete
        let raw = serde_json::to_string(&s).unwrap();
        let mut parsed: UserSettings = serde_json::from_str(&raw).unwrap();
        assert_eq!(parsed.breakout_templates, s.breakout_templates);
        assert!(parsed.delete_breakout_template(&t1.id));
        assert!(parsed.breakout_templates.is_empty());
        assert!(!parsed.delete_breakout_template(&t1.id));
    }

    #[test]
    fn handles_partial_unknown_and_corrupted_json_gracefully() {
        // Backward compatibility: missing fields fall back to Default
        let partial: UserSettings =
            serde_json::from_str(r#"{"display_name":"Clara Neumann"}"#).unwrap();
        assert_eq!(partial.display_name, "Clara Neumann");
        assert_eq!(partial.default_layout, "gallery");
        assert!(!partial.join_muted);
        assert_eq!(partial.breakout_default_rooms, 15);
        assert_eq!(partial.breakout_default_minutes, 15);

        // Forward compatibility: unknown future fields do not break deserialization
        let future: UserSettings =
            serde_json::from_str(r#"{"display_name":"Jonas","future_flag":true,"nested":{"a":1}}"#)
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
        let tmp =
            std::env::temp_dir().join(format!("conflux-ui-config-test-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&tmp);
        let path = tmp.join("conflux").join("settings.json");
        std::fs::create_dir_all(path.parent().unwrap()).unwrap();

        let mut s = UserSettings {
            display_name: "Marie Hoffmann".into(),
            join_muted: true,
            ..Default::default()
        };
        s.record_recent_meeting("https://meet.example.com/org/ROOM1");
        std::fs::write(&path, serde_json::to_string_pretty(&s).unwrap()).unwrap();

        let loaded: UserSettings =
            serde_json::from_str(&std::fs::read_to_string(&path).unwrap()).unwrap();
        assert_eq!(loaded, s);

        // Corrupted JSON falls back cleanly
        std::fs::write(&path, "{not valid json").unwrap();
        let fallback: UserSettings =
            serde_json::from_str(&std::fs::read_to_string(&path).unwrap()).unwrap_or_default();
        assert_eq!(fallback, UserSettings::default());

        let _ = std::fs::remove_dir_all(&tmp);
    }

    #[test]
    fn redacts_secret_query_params_on_recent_meetings() {
        let raw = "https://bbb.example.com/html5client/join?sessionToken=abc123&room=main&access_token=jwt.secret.sig&checksum=deadbeef#top";
        let clean = redact_url_secrets(raw);
        assert_eq!(
            clean,
            "https://bbb.example.com/html5client/join?room=main#top"
        );
        assert!(!clean.contains("abc123"));
        assert!(!clean.contains("jwt.secret.sig"));
        assert!(!clean.contains("deadbeef"));

        let mut s = UserSettings::default();
        s.record_recent_meeting("livekit://lk.example.com/room?access_token=supersecret");
        assert_eq!(s.recent_meetings[0], "livekit://lk.example.com/room");

        s.record_recent_meeting("https://example.com/en-US/meeting/5543327?passcode=9850559056");
        assert_eq!(
            s.recent_meetings[0],
            "https://example.com/en-US/meeting/5543327"
        );
        s.record_recent_meeting("https://cms.example.com/invited.sf?id=10091500&secret=MySecret");
        assert_eq!(
            s.recent_meetings[0],
            "https://cms.example.com/invited.sf?id=10091500"
        );
        // Jitsi JWT, E2EE fragment secrets, and userinfo passwords must all be stripped
        assert_eq!(
            redact_url_secrets(
                "https://meet.jit.si/TeamRoom?jwt=eyJhbGciOiJIUzI1NiJ9.sig#e2ee=topsecret"
            ),
            "https://meet.jit.si/TeamRoom"
        );
        assert_eq!(
            redact_url_secrets(
                "https://alice:hunter2@matrix.example.org/room/dev#?roomId=!abc:ex&access_token=syt_secret"
            ),
            "https://alice@matrix.example.org/room/dev#?roomId=!abc:ex"
        );
    }

    #[test]
    fn saved_rooms_tags_quick_search_and_per_host_display_names_work() {
        assert_eq!(
            extract_host_key("https://BBB.Example.com:443/b/abc-123"),
            Some("bbb.example.com".to_string())
        );
        assert_eq!(
            extract_host_key("matrix://localhost:8445/room-a"),
            Some("localhost:8445".to_string())
        );
        assert_eq!(
            extract_host_key("lync15:https://meet.contoso.example/alice/ROOM1"),
            Some("meet.contoso.example".to_string())
        );

        let mut s = UserSettings::default();
        s.record_host_display_name("https://bbb.example.com/b/standup", "Dr. Felix Wagner");
        s.record_host_display_name("https://meet.jit.si/friday-coffee", "Felix");
        assert_eq!(
            s.display_name_for_url("https://bbb.example.com/rooms/another-room"),
            Some("Dr. Felix Wagner")
        );
        assert_eq!(
            s.display_name_for_url("https://meet.jit.si/other-room"),
            Some("Felix")
        );
        assert_eq!(
            s.display_name_for_url("https://unknown.example.org/room"),
            None
        );

        let saved = s
            .save_room(
                None,
                "Daily Architecture Standup",
                "https://bbb.example.com/b/arch?passcode=1234",
                parse_tags("#Engineering, Daily, engineering"),
            )
            .expect("saved room");
        assert_eq!(saved.url, "https://bbb.example.com/b/arch");
        assert_eq!(saved.tags, vec!["engineering", "daily"]);
        assert!(matches_room_query(
            "#engineering arch",
            &saved.name,
            &saved.url,
            &saved.tags
        ));
        assert!(matches_room_query(
            "bbb.example.com",
            &saved.name,
            &saved.url,
            &saved.tags
        ));
        assert!(!matches_room_query(
            "marketing",
            &saved.name,
            &saved.url,
            &saved.tags
        ));

        // Round-trip through JSON & delete
        let json = serde_json::to_string(&s).unwrap();
        let loaded: UserSettings = serde_json::from_str(&json).unwrap();
        assert_eq!(loaded.saved_rooms.len(), 1);
        assert_eq!(
            loaded.display_name_for_url("https://bbb.example.com/any"),
            Some("Dr. Felix Wagner")
        );
        assert!(s.delete_saved_room(&saved.id));
        assert!(s.saved_rooms.is_empty());
    }

    #[test]
    fn redacts_access_code_percent_encoded_keys_and_nested_lync15_urls() {
        assert_eq!(
            redact_url_secrets("https://bbb.example.org/b/room?access_code=9999&keep=1"),
            "https://bbb.example.org/b/room?keep=1"
        );
        assert_eq!(
            redact_url_secrets("https://bbb.example.org/b/room?%70asscode=1234&keep=1"),
            "https://bbb.example.org/b/room?keep=1"
        );
        let nested =
            "lync15:confjoin?url=https%3A%2F%2Fmeet.example.org%2Froom%3Fpasscode%3Dsecret%26x%3D1";
        let cleaned = redact_url_secrets(nested);
        assert!(
            !cleaned.contains("secret"),
            "nested secret leaked: {cleaned}"
        );
    }
}
