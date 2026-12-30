use crate::error::{Result, SfbError};
use serde::{Deserialize, Serialize};
use url::Url;

/// Parsed representation of a Skype for Business meeting link.
///
/// Supports:
/// - `https://meet.company.com/organizer/MEETINGID`
/// - `https://meet.company.com/organizer/MEETINGID?sl=1`
/// - `http://127.0.0.1:8443/organizer/MEETINGID` (local mock server)
/// - `lync15:confjoin?url=https%3A%2F%2Fmeet.company.com%2F...`
/// - `lync://confjoin?url=...`
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct MeetingUrl {
    pub raw: String,
    pub scheme: String,
    pub host: String,
    pub port: Option<u16>,
    pub organizer: String,
    pub meeting_id: Option<String>,
}

impl MeetingUrl {
    pub fn parse(input: &str) -> Result<Self> {
        let trimmed = input.trim();
        if trimmed.is_empty() {
            return Err(SfbError::InvalidMeetingUrl("URL is empty".into()));
        }

        // Unwrap desktop protocol handlers such as `lync15:confjoin?url=...` or `sfb://...` / `lync://...`
        let lower = trimmed.to_ascii_lowercase();
        let custom_rest = lower
            .strip_prefix("lync15classic:")
            .or_else(|| lower.strip_prefix("lync15:"))
            .or_else(|| lower.strip_prefix("lync:"))
            .or_else(|| lower.strip_prefix("sfb:"))
            .or_else(|| lower.strip_prefix("conf:"))
            .map(|r| &trimmed[trimmed.len() - r.len()..]);
        let unwrapped = if let Some(rest) = custom_rest {
            let has_url_param = Url::parse(trimmed)
                .is_ok_and(|u| u.query_pairs().any(|(k, _)| k.eq_ignore_ascii_case("url")));
            let is_confjoin = rest
                .split(['?', '#'])
                .next()
                .unwrap_or("")
                .trim()
                .trim_start_matches('/')
                .eq_ignore_ascii_case("confjoin");
            if has_url_param || is_confjoin {
                extract_embedded_url(trimmed)?
            } else if rest.starts_with("//") {
                format!("https:{rest}")
            } else if rest
                .get(..7)
                .is_some_and(|p| p.eq_ignore_ascii_case("http://"))
                || rest
                    .get(..8)
                    .is_some_and(|p| p.eq_ignore_ascii_case("https://"))
            {
                rest.to_string()
            } else {
                extract_embedded_url(trimmed)?
            }
        } else {
            trimmed.to_string()
        };

        let parsed = Url::parse(&unwrapped)?;
        let scheme = parsed.scheme().to_string();
        if scheme != "https" && scheme != "http" {
            return Err(SfbError::InvalidMeetingUrl(format!(
                "unsupported scheme '{scheme}', expected http or https"
            )));
        }

        let host = parsed
            .host_str()
            .ok_or_else(|| SfbError::InvalidMeetingUrl("missing host".into()))?
            .to_string();
        let port = parsed.port();

        let segments: Vec<&str> = parsed
            .path_segments()
            .map(|s| s.filter(|seg| !seg.is_empty()).collect())
            .unwrap_or_default();

        if segments.is_empty() {
            return Err(SfbError::InvalidMeetingUrl(
                "missing organizer path segment (expected /<organizer>/<meeting-id>)".into(),
            ));
        }

        // Handle 3-segment `/meet/<organizer>/<meeting-id>` URLs without truncating the ID
        let (organizer, meeting_id) =
            if segments.len() >= 3 && segments[0].eq_ignore_ascii_case("meet") {
                (segments[1].to_string(), Some(segments[2].to_string()))
            } else {
                (
                    segments[0].to_string(),
                    segments.get(1).map(|s| (*s).to_string()),
                )
            };

        Ok(Self {
            raw: unwrapped,
            scheme,
            host,
            port,
            organizer,
            meeting_id,
        })
    }

    /// Base origin, e.g. `https://meet.example.com` or `http://127.0.0.1:8443`.
    pub fn origin(&self) -> String {
        match self.port {
            Some(p) => format!("{}://{}:{}", self.scheme, self.host, p),
            None => format!("{}://{}", self.scheme, self.host),
        }
    }

    /// Returns the Join Launcher URL with `?sl=1` (forces Skype for Business Web App flow).
    pub fn launcher_url(&self) -> String {
        let mut base = match &self.meeting_id {
            Some(id) => format!("{}/{}/{}", self.origin(), self.organizer, id),
            None => format!("{}/{}/", self.origin(), self.organizer),
        };
        base.push_str("?sl=1");
        base
    }

    /// Derives the base SIP domain by stripping a leading `meet.` subdomain if present.
    pub fn inferred_domain(&self) -> String {
        self.host
            .strip_prefix("meet.")
            .unwrap_or(&self.host)
            .to_string()
    }

    /// Constructs the canonical SIP Conference Focus URI when a meeting ID is present.
    pub fn inferred_conference_uri(&self) -> Option<String> {
        let id = self.meeting_id.as_ref()?;
        Some(format!(
            "sip:{}@{};gruu;opaque=app:conf:focus:id:{}",
            self.organizer,
            self.inferred_domain(),
            id
        ))
    }
}

fn extract_embedded_url(handler_url: &str) -> Result<String> {
    let parsed = Url::parse(handler_url)?;
    for (k, v) in parsed.query_pairs() {
        if k.eq_ignore_ascii_case("url") {
            let trimmed = v.trim();
            if trimmed.is_empty() {
                return Err(SfbError::InvalidMeetingUrl(format!(
                    "protocol handler URL has an empty 'url=' query parameter: {}",
                    conflux_common::redact_url_secrets(handler_url)
                )));
            }
            return Ok(trimmed.to_string());
        }
    }
    Err(SfbError::InvalidMeetingUrl(format!(
        "protocol handler URL does not contain a 'url=' query parameter: {}",
        conflux_common::redact_url_secrets(handler_url)
    )))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn parses_standard_meet_url() {
        let u = MeetingUrl::parse("https://meet.example.com/alice.organizer/ABCD1234").unwrap();
        assert_eq!(u.host, "meet.example.com");
        assert_eq!(u.organizer, "alice.organizer");
        assert_eq!(u.meeting_id.as_deref(), Some("ABCD1234"));
        assert_eq!(
            u.launcher_url(),
            "https://meet.example.com/alice.organizer/ABCD1234?sl=1"
        );
        assert_eq!(
            u.inferred_conference_uri().as_deref(),
            Some("sip:alice.organizer@example.com;gruu;opaque=app:conf:focus:id:ABCD1234")
        );
    }

    #[test]
    fn parses_prefix_without_meeting_id() {
        let u = MeetingUrl::parse("https://meet.example.com/alice.organizer/").unwrap();
        assert_eq!(u.organizer, "alice.organizer");
        assert_eq!(u.meeting_id, None);
    }

    #[test]
    fn unwraps_lync15_handler() {
        let u = MeetingUrl::parse(
            "lync15:confjoin?url=https%3A%2F%2Fmeet.contoso.com%2Falice%2F12345678",
        )
        .unwrap();
        assert_eq!(u.host, "meet.contoso.com");
        assert_eq!(u.organizer, "alice");
        assert_eq!(u.meeting_id.as_deref(), Some("12345678"));

        // Case-insensitive LYNC15: scheme and 3-segment /meet/<organizer>/<id> path
        let u2 = MeetingUrl::parse(
            "LYNC15:confjoin?url=https%3A%2F%2Fcompany.example.com%2Fmeet%2Falice%2FABCD1234",
        )
        .unwrap();
        assert_eq!(u2.host, "company.example.com");
        assert_eq!(u2.organizer, "alice");
        assert_eq!(u2.meeting_id.as_deref(), Some("ABCD1234"));
    }

    #[test]
    fn empty_embedded_url_in_handler_is_rejected_without_leaking_secrets() {
        let err1 = MeetingUrl::parse("lync15:confjoin?url=").expect_err("empty url= must fail");
        assert!(
            matches!(err1, SfbError::InvalidMeetingUrl(_)),
            "expected InvalidMeetingUrl, got {err1:?}"
        );

        let err2 = MeetingUrl::parse("lync15:confjoin?url=%20%20&secret=TOPSECRET")
            .expect_err("whitespace url= must fail");
        assert!(
            matches!(err2, SfbError::InvalidMeetingUrl(_)),
            "expected InvalidMeetingUrl, got {err2:?}"
        );
        let msg2 = err2.to_string();
        assert!(
            !msg2.contains("TOPSECRET"),
            "secret leaked in error: {msg2}"
        );
    }

    #[test]
    fn regression_lync_double_slash_direct_host_url_must_parse() {
        // SfbProvider::matches_url and unwrap_url_for_host_key accept LYNC://host/org/id
        let u1 = MeetingUrl::parse("LYNC://meet.example.com:8443/alice/1234")
            .expect("LYNC:// direct host URL accepted by SfbProvider must parse");
        assert_eq!(u1.host, "meet.example.com");
        assert_eq!(u1.port, Some(8443));
        assert_eq!(u1.organizer, "alice");
        assert_eq!(u1.meeting_id.as_deref(), Some("1234"));
    }

    #[test]
    fn regression_sfb_confjoin_percent_encoded_url_key_must_unwrap() {
        // SfbProvider::unwrap_url_for_host_key decodes %75rl= in sfb://confjoin
        let u2 =
            MeetingUrl::parse("sfb://confjoin?%75rl=https%3A%2F%2Fmeet.example.com%2Falice%2F1234")
                .expect("sfb://confjoin with percent-encoded %75rl= must unwrap");
        assert_eq!(u2.host, "meet.example.com");
        assert_eq!(u2.organizer, "alice");
        assert_eq!(u2.meeting_id.as_deref(), Some("1234"));
    }
}
