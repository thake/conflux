use crate::error::{CmsError, Result};
use std::collections::HashMap;
use url::Url;

/// Parsed Cisco Meeting Server (CMS) Web Bridge 3 join URL.
///
/// Supports all standard CMS Web Bridge 3 link formats:
/// - `https://<host>/invited.sf?id=<numericId>&secret=<secret>`
/// - `https://<host>/<locale>/meeting/<numericId>?passcode=<passcode>`
/// - `https://<host>/meeting/<numericId>?passcode=<passcode>`
/// - `https://<host>/<locale>/meeting/<uri>` (URL-encoded `user@domain`)
/// - `cms://<host>/...` (explicit scheme alias)
#[derive(Clone, PartialEq, Eq)]
pub struct CmsMeetingUrl {
    /// Scheme + authority (e.g. `https://cms.example.com` or `http://127.0.0.1:8443`).
    pub origin: String,
    /// Optional locale prefix from the URL path (e.g. `en-US`, `de-DE`).
    pub lang: Option<String>,
    /// Numeric meeting / call ID (e.g. `5543327`).
    pub numeric_id: Option<String>,
    /// Optional SIP/coSpace URI if joining by URI instead of numeric ID.
    pub uri: Option<String>,
    /// Guest invite secret (`?secret=...`, used by `/invited.sf` links).
    pub secret: Option<String>,
    /// Numeric/alphanumeric meeting passcode (`?passcode=...`).
    pub passcode: Option<String>,
    /// Optional pre-filled display name from `?name=...`.
    pub display_name: Option<String>,
    /// Optional initial audio mute preference (`?audioMuted=true`).
    pub audio_muted: Option<bool>,
    /// Optional initial video disabled preference (`?videoDisabled=true`).
    pub video_disabled: Option<bool>,
    /// Original meeting entry path + query (e.g. `/invited.sf?id=...&secret=...` or
    /// `/en-US/meeting/5543327?passcode=...`), used for initial landing navigation.
    /// Intentionally omitted from `Debug` output so secrets/passcodes are never logged.
    pub entry_path: String,
    /// Whether `cms://` scheme was explicitly used.
    pub explicit_scheme: bool,
}

impl std::fmt::Debug for CmsMeetingUrl {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("CmsMeetingUrl")
            .field("origin", &self.origin)
            .field("lang", &self.lang)
            .field("numeric_id", &self.numeric_id)
            .field("uri", &self.uri)
            .field("has_secret", &self.secret.is_some())
            .field("has_passcode", &self.passcode.is_some())
            .field("display_name", &self.display_name)
            .field("audio_muted", &self.audio_muted)
            .field("video_disabled", &self.video_disabled)
            .field("explicit_scheme", &self.explicit_scheme)
            .finish()
    }
}

/// Checks whether a path segment looks like a BCP-47 locale tag:
/// - `de`, `en`, `fr`, `es`, ... (2-letter ISO 639-1)
/// - `de-DE`, `en-US`, `fr-CA`, `es-419`, `de_CH` (`<lang>-<region>` / `<lang>_<region>`)
/// - `zh-Hans-CN`, `zh-Hant-TW`, `sr-Latn-RS` (`<lang>-<script>-<region>`)
fn is_locale_segment(seg: &str) -> bool {
    let normalized = seg.replace('_', "-");
    let parts: Vec<&str> = normalized.split('-').collect();
    match parts.as_slice() {
        [lang] => {
            lang.len() == 2
                && lang.bytes().all(|b| b.is_ascii_alphabetic())
                && !matches!(
                    lang.to_ascii_lowercase().as_str(),
                    "ws" | "sf" | "ui" | "v1" | "v2" | "v3"
                )
        }
        [lang, second] => {
            (lang.len() == 2 || lang.len() == 3)
                && lang.bytes().all(|b| b.is_ascii_alphabetic())
                && ((second.len() == 2 && second.bytes().all(|b| b.is_ascii_alphabetic()))
                    || (second.len() == 3 && second.bytes().all(|b| b.is_ascii_digit()))
                    || (second.len() == 4 && second.bytes().all(|b| b.is_ascii_alphabetic())))
        }
        [lang, script, region] => {
            (lang.len() == 2 || lang.len() == 3)
                && lang.bytes().all(|b| b.is_ascii_alphabetic())
                && script.len() == 4
                && script.bytes().all(|b| b.is_ascii_alphabetic())
                && ((region.len() == 2 && region.bytes().all(|b| b.is_ascii_alphabetic()))
                    || (region.len() == 3 && region.bytes().all(|b| b.is_ascii_digit())))
        }
        _ => false,
    }
}

fn title_case_ascii(s: &str) -> String {
    let mut chars = s.chars();
    match chars.next() {
        Some(first) => format!(
            "{}{}",
            first.to_ascii_uppercase(),
            chars.as_str().to_ascii_lowercase()
        ),
        None => String::new(),
    }
}

fn normalize_locale(seg: &str) -> String {
    let normalized = seg.replace('_', "-");
    let parts: Vec<&str> = normalized.split('-').collect();
    match parts.as_slice() {
        [lang] => lang.to_ascii_lowercase(),
        [lang, second] => {
            let s = if second.len() == 4 {
                title_case_ascii(second)
            } else {
                second.to_ascii_uppercase()
            };
            format!("{}-{s}", lang.to_ascii_lowercase())
        }
        [lang, script, region] => format!(
            "{}-{}-{}",
            lang.to_ascii_lowercase(),
            title_case_ascii(script),
            region.to_ascii_uppercase()
        ),
        _ => normalized,
    }
}

fn is_numeric_id(seg: &str) -> bool {
    !seg.is_empty() && seg.bytes().all(|b| b.is_ascii_digit())
}

fn percent_decode_basic(s: &str) -> String {
    let mut out = String::with_capacity(s.len());
    let bytes = s.as_bytes();
    let mut i = 0;
    while i < bytes.len() {
        if bytes[i] == b'%'
            && i + 2 < bytes.len()
            && let Ok(hex) = std::str::from_utf8(&bytes[i + 1..i + 3])
            && let Ok(val) = u8::from_str_radix(hex, 16)
        {
            out.push(val as char);
            i += 3;
            continue;
        }
        out.push(bytes[i] as char);
        i += 1;
    }
    out
}

fn parse_bool_param(val: &str) -> Option<bool> {
    match val.trim().to_ascii_lowercase().as_str() {
        "" | "true" | "1" => Some(true),
        "false" | "0" => Some(false),
        _ => None,
    }
}

impl CmsMeetingUrl {
    /// Parses a CMS Web Bridge 3 URL into its structured components.
    pub fn parse(raw: &str) -> Result<Self> {
        let trimmed = raw.trim();
        if trimmed.is_empty() {
            return Err(CmsError::InvalidUrl("URL is empty".into()));
        }

        let (explicit_scheme, normalized_raw) = if trimmed
            .get(..6)
            .is_some_and(|p| p.eq_ignore_ascii_case("cms://"))
        {
            let rest = &trimmed[6..];
            let authority = rest.split(['/', '?', '#']).next().unwrap_or("");
            let host_port = authority.rsplit('@').next().unwrap_or("");
            let host_only = if let Some(after_bracket) = host_port.strip_prefix('[') {
                after_bracket.split(']').next().unwrap_or("")
            } else {
                host_port.split(':').next().unwrap_or("")
            };
            let scheme = if conflux_common::is_loopback_host(host_only) {
                "http"
            } else {
                "https"
            };
            (true, format!("{scheme}://{rest}"))
        } else {
            (false, trimmed.to_string())
        };

        let parsed = Url::parse(&normalized_raw)
            .map_err(|e| CmsError::InvalidUrl(format!("malformed URL: {e}")))?;

        match parsed.scheme() {
            "http" | "https" => {}
            other => {
                return Err(CmsError::InvalidUrl(format!(
                    "unsupported scheme '{other}'"
                )));
            }
        }

        let host = parsed
            .host_str()
            .ok_or_else(|| CmsError::InvalidUrl("missing host".into()))?;
        let origin = match parsed.port() {
            Some(port) => format!("{}://{host}:{port}", parsed.scheme()),
            None => format!("{}://{host}", parsed.scheme()),
        };

        let query_map: HashMap<String, String> = parsed
            .query_pairs()
            .map(|(k, v)| (k.to_ascii_lowercase(), v.into_owned()))
            .collect();

        // Normalize `/invited.sf` to `/meeting` just like CMS Web Bridge 3 `meeting.js` does.
        let raw_segments: Vec<&str> = parsed
            .path_segments()
            .map(|segs| segs.filter(|s| !s.is_empty()).collect())
            .unwrap_or_default();

        let mut idx = 0;
        let mut lang = None;
        if let Some(first) = raw_segments.first()
            && is_locale_segment(first)
        {
            lang = Some(normalize_locale(first));
            idx += 1;
        }

        let mut recognized_app = false;
        if let Some(app_seg) = raw_segments.get(idx) {
            let lower = app_seg.to_ascii_lowercase();
            if lower == "invited.sf" || lower == "meeting" || lower == "call" {
                recognized_app = true;
                idx += 1;
            }
        }

        let mut numeric_id: Option<String> = None;
        let mut uri: Option<String> = None;

        if let Some(id_seg) = raw_segments.get(idx) {
            if is_numeric_id(id_seg) {
                numeric_id = Some((*id_seg).to_string());
            } else {
                let decoded = percent_decode_basic(id_seg);
                let trimmed_uri = decoded.trim();
                if !trimmed_uri.is_empty() && trimmed_uri.contains('@') {
                    uri = Some(trimmed_uri.to_string());
                }
            }
        }

        // Query parameters serve as fallback (e.g. `/invited.sf?id=10091500&secret=...`).
        if numeric_id.is_none()
            && let Some(q_id) = query_map.get("id").filter(|s| !s.trim().is_empty())
        {
            let compact: String = q_id.chars().filter(|c| !c.is_whitespace()).collect();
            if is_numeric_id(&compact) {
                numeric_id = Some(compact);
            } else if compact.contains('@') {
                uri = Some(compact);
            } else {
                numeric_id = Some(compact);
            }
        }

        let secret = query_map
            .get("secret")
            .map(|s| s.trim().to_string())
            .filter(|s| !s.is_empty() && s != "[REDACTED]");
        let passcode = query_map
            .get("passcode")
            .map(|s| s.chars().filter(|c| !c.is_whitespace()).collect::<String>())
            .filter(|s| !s.is_empty() && s != "[REDACTED]");
        let display_name = query_map
            .get("name")
            .map(|s| s.trim().to_string())
            .filter(|s| !s.is_empty());
        let audio_muted = query_map
            .get("audiomuted")
            .and_then(|v| parse_bool_param(v));
        let video_disabled = query_map
            .get("videodisabled")
            .and_then(|v| parse_bool_param(v));

        if !recognized_app && !explicit_scheme {
            return Err(CmsError::InvalidUrl(
                "URL path does not match CMS Web Bridge 3 (/invited.sf or /[locale]/meeting/<id>)"
                    .into(),
            ));
        }

        if numeric_id.is_none() && uri.is_none() {
            return Err(CmsError::InvalidUrl(
                "missing meeting numeric ID or URI in CMS URL".into(),
            ));
        }

        let entry_path = match parsed.query() {
            Some(q) if !q.is_empty() => format!("{}?{q}", parsed.path()),
            _ => parsed.path().to_string(),
        };

        Ok(Self {
            origin,
            lang,
            numeric_id,
            uri,
            secret,
            passcode,
            display_name,
            audio_muted,
            video_disabled,
            entry_path,
            explicit_scheme,
        })
    }

    /// Returns a 0-100 confidence score indicating whether `raw` is a CMS Web Bridge 3 URL.
    pub fn match_score(raw: &str) -> u8 {
        let Ok(parsed) = Self::parse(raw) else {
            return 0;
        };
        if parsed.explicit_scheme {
            return 96;
        }
        let lower = raw.to_ascii_lowercase();
        if lower.contains("/invited.sf") {
            return 95;
        }
        if parsed.secret.is_some() || parsed.passcode.is_some() {
            return 92;
        }
        if parsed.lang.is_some() && parsed.numeric_id.is_some() {
            return 88;
        }
        if let Some(id) = &parsed.numeric_id
            && id.len() >= 4
        {
            return 82;
        }
        70
    }

    /// Returns the WebSocket signaling URL (`wss://<host>/websockify/` or `ws://...` for `http`).
    pub fn ws_url(&self) -> String {
        if let Some(rest) = self.origin.strip_prefix("https://") {
            format!("wss://{rest}/websockify/")
        } else if let Some(rest) = self.origin.strip_prefix("http://") {
            format!("ws://{rest}/websockify/")
        } else {
            format!("{}/websockify/", self.origin)
        }
    }

    /// Returns a short display identifier for this meeting (numeric ID or URI).
    pub fn meeting_label(&self) -> &str {
        self.numeric_id
            .as_deref()
            .or(self.uri.as_deref())
            .unwrap_or("meeting")
    }

    /// Returns a log-safe copy of the URL with `secret` and `passcode` redacted.
    pub fn redacted_summary(&self) -> String {
        let mut parts = vec![format!("{}/meeting/{}", self.origin, self.meeting_label())];
        if self.secret.is_some() {
            parts.push("secret=REDACTED".to_string());
        }
        if self.passcode.is_some() {
            parts.push("passcode=REDACTED".to_string());
        }
        parts.join("?")
    }
}

pub(crate) fn redact_untrusted_url(raw: &str) -> String {
    let trimmed = raw.trim();
    if !trimmed.contains(char::is_whitespace) {
        return conflux_common::redact_url_for_error(raw);
    }
    let mut parts = trimmed.split_whitespace();
    let first = parts.next().unwrap_or("");
    let second = parts.next().unwrap_or("");
    if let Some((_, after_scheme)) = first.split_once("://")
        && !after_scheme.contains(['/', '?', '#'])
        && second.contains(['/', '?', '#'])
    {
        return conflux_common::redact_url_for_error(raw);
    }
    conflux_common::redact_embedded_url_secrets(raw)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn parses_invited_sf_with_id_and_secret() {
        let u = CmsMeetingUrl::parse(
            "https://cms.example.com/invited.sf?id=10091500&secret=TopSecretToken123",
        )
        .expect("should parse /invited.sf");
        assert_eq!(u.origin, "https://cms.example.com");
        assert_eq!(u.numeric_id.as_deref(), Some("10091500"));
        assert_eq!(u.secret.as_deref(), Some("TopSecretToken123"));
        assert_eq!(u.passcode, None);
        assert_eq!(u.ws_url(), "wss://cms.example.com/websockify/");
        assert!(
            CmsMeetingUrl::match_score(
                "https://cms.example.com/invited.sf?id=10091500&secret=TopSecretToken123"
            ) >= 95
        );
    }

    #[test]
    fn parses_locale_meeting_with_passcode() {
        let u =
            CmsMeetingUrl::parse("https://example.com/en-US/meeting/5543327?passcode=9850559056")
                .expect("should parse /en-US/meeting/<id>?passcode=...");
        assert_eq!(u.origin, "https://example.com");
        assert_eq!(u.lang.as_deref(), Some("en-US"));
        assert_eq!(u.numeric_id.as_deref(), Some("5543327"));
        assert_eq!(u.passcode.as_deref(), Some("9850559056"));
        assert_eq!(u.secret, None);
        assert!(
            CmsMeetingUrl::match_score(
                "https://example.com/en-US/meeting/5543327?passcode=9850559056"
            ) >= 90
        );

        // Flexible BCP-47 language codes: de-DE, fr-FR, de_AT, bare `de`, es-419, zh-Hans-CN
        for (raw, expected_lang) in [
            (
                "https://example.com/de-DE/meeting/5543327?passcode=1234",
                "de-DE",
            ),
            (
                "https://example.com/fr-FR/meeting/5543327?passcode=1234",
                "fr-FR",
            ),
            (
                "https://example.com/de_at/meeting/5543327?passcode=1234",
                "de-AT",
            ),
            ("https://example.com/de/meeting/5543327?passcode=1234", "de"),
            (
                "https://example.com/es-419/meeting/5543327?passcode=1234",
                "es-419",
            ),
            (
                "https://example.com/zh-hans-cn/meeting/5543327?passcode=1234",
                "zh-Hans-CN",
            ),
        ] {
            let parsed = CmsMeetingUrl::parse(raw).unwrap_or_else(|e| panic!("failed {raw}: {e}"));
            assert_eq!(parsed.lang.as_deref(), Some(expected_lang), "url={raw}");
            assert_eq!(parsed.numeric_id.as_deref(), Some("5543327"), "url={raw}");
            assert_eq!(parsed.passcode.as_deref(), Some("1234"), "url={raw}");
            assert!(CmsMeetingUrl::match_score(raw) >= 90, "url={raw}");
        }
    }

    #[test]
    fn parses_meeting_without_locale_and_uri_and_cms_scheme() {
        let u1 = CmsMeetingUrl::parse("https://cms.example.org:8443/meeting/123456?passcode=4242")
            .unwrap();
        assert_eq!(u1.origin, "https://cms.example.org:8443");
        assert_eq!(u1.numeric_id.as_deref(), Some("123456"));
        assert_eq!(u1.passcode.as_deref(), Some("4242"));

        let u2 = CmsMeetingUrl::parse("https://cms.example.org/de-DE/meeting/team%40example.org")
            .unwrap();
        assert_eq!(u2.lang.as_deref(), Some("de-DE"));
        assert_eq!(u2.uri.as_deref(), Some("team@example.org"));

        let u3 = CmsMeetingUrl::parse("cms://127.0.0.1:9000/meeting/9999?passcode=1111").unwrap();
        assert_eq!(u3.origin, "http://127.0.0.1:9000");
        assert_eq!(u3.ws_url(), "ws://127.0.0.1:9000/websockify/");
        assert!(CmsMeetingUrl::match_score("cms://127.0.0.1:9000/meeting/9999") >= 95);
    }

    #[test]
    fn rejects_non_cms_urls() {
        assert_eq!(
            CmsMeetingUrl::match_score("https://meet.livekit.io/rooms/abc?token=xyz"),
            0
        );
        assert_eq!(
            CmsMeetingUrl::match_score(
                "https://bbb.example.com/bigbluebutton/api/join?meetingID=1"
            ),
            0
        );
        assert_eq!(
            CmsMeetingUrl::match_score("https://meet.example.com/alice/ABCDEF12"),
            0
        );
    }

    #[test]
    fn redacts_secrets_and_passcodes() {
        let u =
            CmsMeetingUrl::parse("https://example.com/en-US/meeting/5543327?passcode=9850559056")
                .unwrap();
        let summary = u.redacted_summary();
        assert!(!summary.contains("9850559056"));
        assert!(summary.contains("REDACTED"));

        let err_msg = redact_untrusted_url("https://host/join?token=abc failed: 500");
        assert!(!err_msg.contains("abc"), "token leaked: {err_msg}");
        assert!(err_msg.contains("REDACTED"), "expected REDACTED: {err_msg}");
        assert!(
            err_msg.ends_with("failed: 500"),
            "trailing error text truncated: {err_msg}"
        );

        let multi = redact_untrusted_url("HTTP POST https://host/join?token=abc failed: 500");
        assert!(!multi.contains("abc") && multi.ends_with("failed: 500"));

        let bad_host =
            redact_untrusted_url("ws://user:SECRET_PW@bad host/websockify/?token=TOK123");
        assert!(
            !bad_host.contains("SECRET_PW") && !bad_host.contains("TOK123"),
            "malformed URL with space in host leaked secret: {bad_host}"
        );
    }

    #[test]
    fn parses_mixed_case_cms_scheme_ipv6_loopback_and_empty_secrets() {
        let u_ipv6 = CmsMeetingUrl::parse("cms://[::1]:9000/meeting/9999?passcode=1111").unwrap();
        assert_eq!(u_ipv6.origin, "http://[::1]:9000");
        assert_eq!(u_ipv6.ws_url(), "ws://[::1]:9000/websockify/");

        let u_mixed = CmsMeetingUrl::parse("Cms://[::1]:9000/meeting/9999?passcode=1111").unwrap();
        assert_eq!(u_mixed.origin, "http://[::1]:9000");

        let u_userinfo =
            CmsMeetingUrl::parse("cms://user:pass@localhost:9000/meeting/9999").unwrap();
        assert_eq!(u_userinfo.origin, "http://localhost:9000");

        let u_ws = CmsMeetingUrl::parse(
            "HTTPS://CMS.EXAMPLE.COM/en-US/meeting/5543327?passcode=%20%20&secret=%20%20",
        )
        .unwrap();
        assert_eq!(u_ws.origin, "https://cms.example.com");
        assert_eq!(u_ws.passcode, None);
        assert_eq!(u_ws.secret, None);

        let u_red = CmsMeetingUrl::parse(
            "https://cms.example.com/en-US/meeting/5543327?passcode=[REDACTED]&secret=[REDACTED]",
        )
        .unwrap();
        assert_eq!(u_red.passcode, None);
        assert_eq!(u_red.secret, None);
    }
}
