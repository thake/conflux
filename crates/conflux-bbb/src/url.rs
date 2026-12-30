//! BigBlueButton 3.0+ URL parser supporting:
//! - Direct HTML5 client URLs (`https://host/html5client/?sessionToken=...`)
//! - BBB API join links (`https://host/bigbluebutton/api/join?...`)
//! - Greenlight room links (`https://host/b/abc-def-ghi` or `https://host/rooms/abc-def-ghi/join`)

use crate::error::{BbbError, Result};
use url::Url;

#[derive(Clone, PartialEq, Eq)]
pub struct BbbMeetingUrl {
    pub raw: String,
    pub host: String,
    pub origin: String,
    pub ws_graphql_url: String,
    pub ws_sfu_url: String,
    pub ws_livekit_url: String,
    pub session_token: Option<String>,
    pub room_slug: Option<String>,
}

impl std::fmt::Debug for BbbMeetingUrl {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("BbbMeetingUrl")
            .field("host", &self.host)
            .field("origin", &self.origin)
            .field("room_slug", &self.room_slug)
            .field(
                "session_token",
                &self.session_token.as_ref().map(|_| "[REDACTED]"),
            )
            .finish()
    }
}

impl BbbMeetingUrl {
    /// Returns the meeting URL with any sensitive query parameters, userinfo passwords, and
    /// fragment secrets redacted via shared `conflux_common::redact_url_secrets`.
    pub fn redacted_url(&self) -> String {
        conflux_common::redact_url_secrets(&self.raw)
    }
    pub fn parse(raw: &str) -> Result<Self> {
        let trimmed = raw.trim();
        let safe_raw = trimmed.split(['?', '#']).next().unwrap_or(trimmed);
        let parsed =
            Url::parse(trimmed).map_err(|e| BbbError::InvalidUrl(format!("{safe_raw}: {e}")))?;
        let scheme = parsed.scheme();
        if scheme != "http" && scheme != "https" {
            return Err(BbbError::InvalidUrl(format!(
                "unsupported scheme '{scheme}'"
            )));
        }
        let host = parsed
            .host_str()
            .ok_or_else(|| BbbError::InvalidUrl("missing host".into()))?
            .to_string();
        let port_part = parsed.port().map(|p| format!(":{p}")).unwrap_or_default();
        let origin = format!("{scheme}://{host}{port_part}");
        let ws_scheme = if scheme == "https" { "wss" } else { "ws" };
        let ws_graphql_url = format!("{ws_scheme}://{host}{port_part}/graphql");
        let ws_sfu_url = format!("{ws_scheme}://{host}{port_part}/bbb-webrtc-sfu");
        let ws_livekit_url = format!("{ws_scheme}://{host}{port_part}/livekit");

        let session_token = parsed
            .query_pairs()
            .find(|(k, _)| k.eq_ignore_ascii_case("sessionToken"))
            .map(|(_, v)| v.into_owned())
            .filter(|v| !v.is_empty());

        let path = parsed.path();
        let room_slug = if let Some(rest) = path.strip_prefix("/b/") {
            rest.split('/')
                .next()
                .filter(|s| !s.is_empty())
                .map(str::to_string)
        } else if let Some(rest) = path.strip_prefix("/rooms/") {
            rest.split('/')
                .next()
                .filter(|s| !s.is_empty())
                .map(str::to_string)
        } else if let Some(rest) = path.strip_prefix("/demo/") {
            rest.split('/')
                .next()
                .filter(|s| !s.is_empty())
                .map(str::to_string)
        } else {
            None
        };

        let looks_like_bbb = session_token.is_some()
            || room_slug.is_some()
            || path.contains("/html5client")
            || path.contains("/bigbluebutton/")
            || host.to_ascii_lowercase().contains("bbb")
            || host.to_ascii_lowercase().contains("bigbluebutton");

        if !looks_like_bbb {
            return Err(BbbError::InvalidUrl(format!(
                "URL does not look like a BigBlueButton 3.0 meeting: {safe_raw}"
            )));
        }

        Ok(Self {
            raw: trimmed.to_string(),
            host,
            origin,
            ws_graphql_url,
            ws_sfu_url,
            ws_livekit_url,
            session_token,
            room_slug,
        })
    }

    /// Returns a URL matching confidence score (`0..=100`) for protocol auto-detection.
    pub fn match_score(raw: &str) -> u8 {
        let lower = raw.trim().to_ascii_lowercase();
        if lower.contains("/html5client")
            || lower.contains("/bigbluebutton/")
            || lower.contains("sessiontoken=")
        {
            return 95;
        }
        if lower.contains("/b/") || lower.contains("/rooms/") || lower.contains("/demo/") {
            return 85;
        }
        if (lower.contains("bbb.") || lower.contains("bigbluebutton")) && Self::parse(raw).is_ok() {
            return 75;
        }
        0
    }

    /// Extracts the URL-decoded `fullName` query parameter from a signed BigBlueButton
    /// `/api/join` URL (only when `checksum=` is also present, since unsigned links allow
    /// custom user-chosen names).
    pub fn extract_signed_full_name(raw_url: &str) -> Option<String> {
        let query = raw_url.trim().split_once('?')?.1.split('#').next()?;
        let mut full_name: Option<String> = None;
        let mut has_checksum = false;
        for pair in query.split('&') {
            let Some((k, v)) = pair.split_once('=') else {
                continue;
            };
            if k.eq_ignore_ascii_case("fullName") && !v.is_empty() {
                full_name = Some(percent_decode_query_value(v));
            } else if k.eq_ignore_ascii_case("checksum") && !v.is_empty() {
                has_checksum = true;
            }
        }
        if has_checksum {
            full_name.filter(|s| !s.trim().is_empty())
        } else {
            None
        }
    }
}

fn percent_decode_query_value(raw: &str) -> String {
    let bytes = raw.as_bytes();
    let mut out = Vec::with_capacity(bytes.len());
    let mut i = 0;
    while i < bytes.len() {
        if bytes[i] == b'+' {
            out.push(b' ');
            i += 1;
        } else if bytes[i] == b'%'
            && i + 2 < bytes.len()
            && let Ok(hex) = std::str::from_utf8(&bytes[i + 1..i + 3])
            && let Ok(b) = u8::from_str_radix(hex, 16)
        {
            out.push(b);
            i += 3;
        } else {
            out.push(bytes[i]);
            i += 1;
        }
    }
    String::from_utf8_lossy(&out).trim().to_string()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn parses_bbb_html5_session_token_and_greenlight_urls() {
        let u1 =
            BbbMeetingUrl::parse("https://bbb.example.org/html5client/?sessionToken=abc123xyz")
                .unwrap();
        assert_eq!(u1.host, "bbb.example.org");
        assert_eq!(u1.session_token.as_deref(), Some("abc123xyz"));
        assert_eq!(u1.ws_graphql_url, "wss://bbb.example.org/graphql");
        assert!(BbbMeetingUrl::match_score(&u1.raw) >= 90);

        let u2 = BbbMeetingUrl::parse("https://conf.school.edu/b/ada-lov-123").unwrap();
        assert_eq!(u2.room_slug.as_deref(), Some("ada-lov-123"));
        assert!(u2.session_token.is_none());
        assert!(BbbMeetingUrl::match_score(&u2.raw) >= 80);

        assert_eq!(
            BbbMeetingUrl::match_score("https://meet.company.com/alice/ABCD1234"),
            0
        );
    }

    #[test]
    fn redacted_url_strips_all_sensitive_params_and_userinfo() {
        let u = BbbMeetingUrl::parse(
            "https://alice:topsecret@bbb.example.org/bigbluebutton/api/join?meetingID=demo&password=pw123&passcode=9999&access_code=4321&sessionToken=tok123&checksum=deadbeef#token=fragsecret",
        )
        .unwrap();
        let red = u.redacted_url();
        assert!(!red.contains("topsecret"), "userinfo leaked: {red}");
        assert!(!red.contains("pw123"), "password leaked: {red}");
        assert!(!red.contains("9999"), "passcode leaked: {red}");
        assert!(!red.contains("4321"), "access_code leaked: {red}");
        assert!(!red.contains("tok123"), "sessionToken leaked: {red}");
        assert!(!red.contains("deadbeef"), "checksum leaked: {red}");
        assert!(!red.contains("fragsecret"), "fragment token leaked: {red}");
        assert!(
            red.contains("meetingID=demo"),
            "non-secret param lost: {red}"
        );
    }

    #[test]
    fn extracts_signed_full_name_only_when_checksum_present() {
        assert_eq!(
            BbbMeetingUrl::extract_signed_full_name(
                "https://bbb.example.org/bigbluebutton/api/join?fullName=Dr.+Alice+M%C3%BCller&meetingID=m1&checksum=abc123"
            )
            .as_deref(),
            Some("Dr. Alice Müller")
        );
        assert_eq!(
            BbbMeetingUrl::extract_signed_full_name(
                "https://bbb.example.org/bigbluebutton/api/join?fullName=Unsigned&meetingID=m1"
            ),
            None
        );
    }
}
