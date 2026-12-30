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
            desktop_enabled: false,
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
    /// Preferred spotlight layout when a stream or screen share gets pinned from Gallery
    /// (`"speaker"` = Strip Bottom, `"top_strip"` = Strip Top, `"strip_left"` = Strip Left,
    /// `"side_by_side"` = Strip Right, `"focus"` = No Strip).
    pub pinned_layout: String,
    pub join_muted: bool,
    pub hide_self_view: bool,
    pub enlarge_self_view: bool,
    /// Optional user-dragged corner for the self-view PiP (`"top_left"`, `"top_right"`,
    /// `"bottom_left"`, `"bottom_right"`). `None` uses automatic per-layout placement.
    pub self_pip_corner: Option<String>,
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
            pinned_layout: "speaker".to_string(),
            join_muted: false,
            hide_self_view: false,
            enlarge_self_view: false,
            self_pip_corner: None,
            hide_non_video: false,
            hide_whiteboard: false,
            breakout_default_rooms: 15,
            breakout_default_minutes: 0,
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
    pub(crate) fn self_pip_corner_override(&self) -> Option<crate::state::PipCorner> {
        self.self_pip_corner
            .as_deref()
            .and_then(crate::state::PipCorner::from_key)
    }

    pub(crate) fn pinned_layout_mode(&self) -> crate::state::LayoutMode {
        match self.pinned_layout.as_str() {
            "top_strip" => crate::state::LayoutMode::TopStrip,
            "strip_left" => crate::state::LayoutMode::StripLeft,
            "side_by_side" => crate::state::LayoutMode::SideBySide,
            "focus" => crate::state::LayoutMode::Focus,
            _ => crate::state::LayoutMode::Speaker,
        }
    }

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
                if !matches!(
                    settings.pinned_layout.as_str(),
                    "speaker" | "top_strip" | "strip_left" | "side_by_side" | "focus"
                ) {
                    settings.pinned_layout = "speaker".to_string();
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
        let tmp_name = format!(
            ".settings.{}.{}.tmp",
            std::process::id(),
            std::time::SystemTime::now()
                .duration_since(std::time::UNIX_EPOCH)
                .map(|d| d.as_nanos())
                .unwrap_or(0)
        );
        let tmp_path = path
            .parent()
            .map(|p| p.join(&tmp_name))
            .unwrap_or_else(|| path.with_extension("json.tmp"));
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
    // Unwrap `lync15:`, `lync15classic:`, `lync:`, `sfb:` wrappers and `confjoin?url=...`
    let lower_prefix = s.to_ascii_lowercase();
    if let Some(rest) = lower_prefix
        .strip_prefix("lync15classic:")
        .or_else(|| lower_prefix.strip_prefix("lync15:"))
        .or_else(|| lower_prefix.strip_prefix("lync:"))
        .or_else(|| lower_prefix.strip_prefix("sfb:"))
    {
        s = &s[s.len() - rest.len()..];
    }
    let decoded_confjoin: String;
    if let Some((prefix, query)) = s.split_once('?')
        && prefix
            .trim()
            .trim_start_matches('/')
            .eq_ignore_ascii_case("confjoin")
        && let Some(val) = query.split('&').find_map(|pair| {
            let (k, v) = pair.split_once('=')?;
            decode_percent_key(k)
                .eq_ignore_ascii_case("url")
                .then_some(v)
        })
    {
        decoded_confjoin = decode_percent_key(val);
        s = decoded_confjoin.trim();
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
#[path = "config_tests.rs"]
mod tests;
