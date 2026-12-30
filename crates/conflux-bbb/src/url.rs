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
        let safe_raw = redact_untrusted_url(trimmed);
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
            .map(|(_, v)| v.trim().to_string())
            .filter(|v| !v.is_empty());

        let path = parsed.path();
        let path_lower = path.to_ascii_lowercase();
        let mut segs = path.trim_start_matches('/').split('/');
        let room_slug = match (segs.next(), segs.next()) {
            (Some(prefix), Some(slug))
                if !slug.is_empty()
                    && (prefix.eq_ignore_ascii_case("b")
                        || prefix.eq_ignore_ascii_case("rooms")
                        || prefix.eq_ignore_ascii_case("demo")) =>
            {
                Some(slug.to_string())
            }
            _ => None,
        };

        let looks_like_bbb = session_token.is_some()
            || room_slug.is_some()
            || path_lower.contains("/html5client")
            || path_lower.contains("/bigbluebutton/")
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
        let trimmed = raw.trim();
        let Ok(parsed) = Url::parse(trimmed) else {
            return 0;
        };
        if !matches!(parsed.scheme(), "http" | "https") {
            return 0;
        }
        let path = parsed.path().to_ascii_lowercase();
        let host = parsed.host_str().unwrap_or("").to_ascii_lowercase();
        let has_session_token = parsed
            .query_pairs()
            .any(|(k, v)| k.eq_ignore_ascii_case("sessionToken") && !v.trim().is_empty());
        if path.contains("/html5client") || path.contains("/bigbluebutton/") || has_session_token {
            return 95;
        }
        let has_livekit_token = parsed.query_pairs().any(|(k, v)| {
            (k.eq_ignore_ascii_case("token") || k.eq_ignore_ascii_case("access_token"))
                && !v.trim().is_empty()
        });
        if path.starts_with("/b/")
            || (path.starts_with("/rooms/") && !has_livekit_token)
            || path.starts_with("/demo/")
        {
            return 85;
        }
        if (host.contains("bbb.") || host.starts_with("bbb") || host.contains("bigbluebutton"))
            && Self::parse(trimmed).is_ok()
        {
            return 75;
        }
        0
    }

    /// Extracts the URL-decoded `fullName` query parameter from a signed BigBlueButton
    /// `/api/join` URL (only when `checksum=` is also present, since unsigned links allow
    /// custom user-chosen names).
    pub fn extract_signed_full_name(raw_url: &str) -> Option<String> {
        let parsed = Url::parse(raw_url.trim()).ok()?;
        if !matches!(parsed.scheme(), "http" | "https") || parsed.host_str().is_none() {
            return None;
        }
        if !parsed
            .path()
            .to_ascii_lowercase()
            .contains("/bigbluebutton/api/join")
        {
            return None;
        }
        let mut full_name: Option<String> = None;
        let mut has_checksum = false;
        for (k, v) in parsed.query_pairs() {
            if k.eq_ignore_ascii_case("fullName") {
                let trimmed = v.trim();
                if !trimmed.is_empty() {
                    full_name = Some(trimmed.to_string());
                }
            } else if k.eq_ignore_ascii_case("checksum") && !v.trim().is_empty() {
                has_checksum = true;
            }
        }
        if has_checksum { full_name } else { None }
    }
}

pub(crate) fn redact_untrusted_url(raw: &str) -> String {
    let redacted = conflux_common::redact_url_secrets(raw);
    if Url::parse(raw.trim()).is_ok() {
        return redacted;
    }
    let Some((scheme, rest)) = redacted.split_once("://") else {
        return redacted;
    };
    let (authority, suffix) = match rest.find(['/', '?', '#']) {
        Some(idx) => (&rest[..idx], &rest[idx..]),
        None => (rest, ""),
    };
    if let Some((_, host)) = authority.rsplit_once('@') {
        format!("{scheme}://[REDACTED]@{host}{suffix}")
    } else {
        redacted
    }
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

    #[test]
    fn parse_redacts_userinfo_secrets_and_rejects_whitespace_session_token() {
        let err1 = BbbMeetingUrl::parse(
            "https://alice:topsecret@bad host/html5client?sessionToken=tok123",
        )
        .expect_err("malformed URL with space in host must fail");
        assert!(
            !err1.to_string().contains("topsecret") && !err1.to_string().contains("tok123"),
            "InvalidUrl leaked secret: {err1}"
        );

        let err2 = BbbMeetingUrl::parse("https://alice:topsecret@example.org/notbbb")
            .expect_err("non-BBB URL must fail");
        assert!(
            !err2.to_string().contains("topsecret"),
            "non-BBB InvalidUrl leaked userinfo secret: {err2}"
        );

        let u = BbbMeetingUrl::parse("https://bbb.example.org/html5client/?sessionToken=%20%20")
            .unwrap();
        assert_eq!(u.session_token, None);

        let u_empty =
            BbbMeetingUrl::parse("https://bbb.example.org/html5client/?sessionToken=").unwrap();
        assert_eq!(u_empty.session_token, None);
    }

    #[test]
    fn match_score_ignores_query_and_fragment_substrings_and_non_http_schemes() {
        assert_eq!(
            BbbMeetingUrl::match_score("https://example.org/meeting/5543327?redirect=/b/other"),
            0
        );
        assert_eq!(
            BbbMeetingUrl::match_score("https://example.org/docs#ref=/rooms/1"),
            0
        );
        assert_eq!(
            BbbMeetingUrl::match_score("https://example.org/?sessionToken="),
            0
        );
        assert_eq!(
            BbbMeetingUrl::match_score("javascript://bbb.example.org/b/room"),
            0
        );
        assert!(BbbMeetingUrl::match_score("HTTPS://[::1]:8443/b/demo-room") >= 80);
    }

    #[test]
    fn extract_signed_full_name_validates_bbb_join_url_and_non_empty_checksum() {
        assert_eq!(
            BbbMeetingUrl::extract_signed_full_name(
                "https://bbb.example.org/bigbluebutton/api/join?fullName=Alice&checksum=%20%20"
            ),
            None
        );
        assert_eq!(
            BbbMeetingUrl::extract_signed_full_name(
                "https://bbb.example.org/bigbluebutton/api/join?fullName=%20%20&checksum=abc123"
            ),
            None
        );
        assert_eq!(
            BbbMeetingUrl::extract_signed_full_name(
                "https://meet.jit.si/room?fullName=Evil&checksum=abc123"
            ),
            None
        );
        assert_eq!(
            BbbMeetingUrl::extract_signed_full_name("not-a-url?fullName=Evil&checksum=abc123"),
            None
        );
        assert_eq!(
            BbbMeetingUrl::extract_signed_full_name(
                "https://bbb.example.org/b/room?fullName=Evil&checksum=abc123"
            ),
            None
        );
    }

    #[test]
    fn regression_uppercase_path_matched_by_match_score_must_parse() {
        let raw_b = "https://conf.school.edu/B/ada-lov-123";
        assert!(BbbMeetingUrl::match_score(raw_b) >= 80);
        let parsed_b = BbbMeetingUrl::parse(raw_b)
            .expect("URL matched by match_score(/B/...) must also parse");
        assert_eq!(parsed_b.room_slug.as_deref(), Some("ada-lov-123"));

        let raw_html5 = "https://conf.school.edu/HTML5CLIENT/";
        assert!(BbbMeetingUrl::match_score(raw_html5) >= 90);
        assert!(
            BbbMeetingUrl::parse(raw_html5).is_ok(),
            "URL matched by match_score(/HTML5CLIENT/) must also parse"
        );
    }
}
