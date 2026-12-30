use crate::error::{JitsiError, Result};
use url::Url;

/// Parsed Jitsi Meet room URL (`https://meet.jit.si/MyRoom`, `jitsi://host/room`, etc.).
#[derive(Clone, PartialEq, Eq)]
pub struct JitsiMeetingUrl {
    pub raw: String,
    pub origin: String,
    pub host: String,
    pub room: String,
    pub jwt: Option<String>,
    pub password: Option<String>,
    pub explicit_ws_url: Option<String>,
    pub muc_domain_override: Option<String>,
}

impl std::fmt::Debug for JitsiMeetingUrl {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("JitsiMeetingUrl")
            .field("origin", &self.origin)
            .field("host", &self.host)
            .field("room", &self.room)
            .field("has_jwt", &self.jwt.is_some())
            .field("has_password", &self.password.is_some())
            .field("has_explicit_ws_url", &self.explicit_ws_url.is_some())
            .finish()
    }
}

pub(crate) fn redact_url_for_error(raw: &str) -> String {
    let base = conflux_common::redact_url_secrets(raw);
    let Some((scheme, rest)) = base.split_once("://") else {
        return base;
    };
    let authority_end = rest.find(['/', '?', '#']).unwrap_or(rest.len());
    let (authority, tail) = rest.split_at(authority_end);
    if let Some((_, host)) = authority.rsplit_once('@') {
        format!("{scheme}://[REDACTED]@{host}{tail}")
    } else {
        base
    }
}

fn percent_decode_component(raw: &str) -> String {
    let bytes = raw.as_bytes();
    let mut out = Vec::with_capacity(bytes.len());
    let mut i = 0;
    while i < bytes.len() {
        if bytes[i] == b'%'
            && i + 2 < bytes.len()
            && let (Some(hi), Some(lo)) = (
                (bytes[i + 1] as char).to_digit(16),
                (bytes[i + 2] as char).to_digit(16),
            )
        {
            out.push(((hi << 4) | lo) as u8);
            i += 3;
            continue;
        }
        out.push(bytes[i]);
        i += 1;
    }
    String::from_utf8_lossy(&out).into_owned()
}

impl JitsiMeetingUrl {
    /// Returns a URL matching confidence score (`0` = not Jitsi, `1..=100` = Jitsi).
    pub fn match_score(raw: &str) -> u8 {
        let trimmed = raw.trim();
        let lower = trimmed.to_ascii_lowercase();
        if lower.starts_with("jitsi://") || lower.starts_with("org.jitsi.meet://") {
            return 100;
        }
        if let Ok(u) = Url::parse(trimmed) {
            if !matches!(u.scheme(), "http" | "https" | "ws" | "wss") {
                return 0;
            }
            let host = u.host_str().unwrap_or("").to_ascii_lowercase();
            let path = u.path().trim_matches('/');
            let path_lower = u.path().to_ascii_lowercase();
            if path_lower.contains("/xmpp-websocket") {
                return 95;
            }
            if path.is_empty() {
                return 0;
            }
            if host == "meet.jit.si"
                || host.ends_with(".jit.si")
                || host.starts_with("jitsi.")
                || host.contains(".jitsi.")
                || host.contains("jitsi")
            {
                return 95;
            }
            // Local Docker Jitsi test stack (`https://localhost:8444/<room>`)
            if conflux_common::is_loopback_host(&host)
                && u.port() == Some(8444)
                && !path.contains('/')
            {
                return 90;
            }
        }
        0
    }

    pub fn parse(raw: &str) -> Result<Self> {
        let trimmed = raw.trim();
        let lower = trimmed.to_ascii_lowercase();
        let normalized = if lower.starts_with("jitsi://") {
            format!("https://{}", &trimmed[8..])
        } else if lower.starts_with("org.jitsi.meet://") {
            format!("https://{}", &trimmed[17..])
        } else {
            trimmed.to_string()
        };

        let parsed = Url::parse(&normalized).map_err(|e| {
            let safe = redact_url_for_error(trimmed);
            JitsiError::InvalidUrl(format!("{safe}: {e}"))
        })?;
        if !matches!(parsed.scheme(), "http" | "https" | "ws" | "wss") {
            return Err(JitsiError::InvalidUrl(format!(
                "unsupported scheme '{}'",
                parsed.scheme()
            )));
        }
        let host = parsed
            .host_str()
            .filter(|h| !h.is_empty())
            .ok_or_else(|| JitsiError::InvalidUrl("missing host".into()))?
            .to_string();

        let jwt = parsed
            .query_pairs()
            .find(|(k, _)| k.eq_ignore_ascii_case("jwt") || k.eq_ignore_ascii_case("token"))
            .map(|(_, v)| v.trim().to_string())
            .filter(|v| !v.is_empty());

        let password = parsed
            .query_pairs()
            .find(|(k, _)| k.eq_ignore_ascii_case("passcode") || k.eq_ignore_ascii_case("password"))
            .map(|(_, v)| v.trim().to_string())
            .filter(|v| !v.is_empty());

        let muc_domain_override = parsed
            .query_pairs()
            .find(|(k, _)| k.eq_ignore_ascii_case("muc"))
            .map(|(_, v)| v.trim().to_ascii_lowercase())
            .filter(|d| {
                !d.is_empty()
                    && d.contains('.')
                    && d.bytes()
                        .all(|b| b.is_ascii_alphanumeric() || b == b'.' || b == b'-')
            });

        let is_ws = matches!(parsed.scheme(), "ws" | "wss");
        let explicit_ws_url = if is_ws {
            Some(parsed.as_str().to_string())
        } else {
            None
        };

        let room = if let Some((_, r)) = parsed
            .query_pairs()
            .find(|(k, _)| k.eq_ignore_ascii_case("room"))
            .filter(|(_, v)| !v.trim().is_empty())
        {
            r.trim().to_ascii_lowercase()
        } else {
            parsed
                .path_segments()
                .and_then(|segs| {
                    segs.filter_map(|p| {
                        let decoded = percent_decode_component(p).trim().to_ascii_lowercase();
                        (!decoded.is_empty()).then_some(decoded)
                    })
                    .next_back()
                })
                .ok_or_else(|| JitsiError::InvalidUrl("missing room name in URL path".into()))?
        };

        if room.is_empty() || room == "xmpp-websocket" || room == "http-bind" {
            return Err(JitsiError::InvalidUrl("missing room name".into()));
        }

        let origin = conflux_common::derive_http_origin(parsed.as_str())
            .ok_or_else(|| JitsiError::InvalidUrl("missing host in URL".into()))?;

        Ok(Self {
            raw: trimmed.to_string(),
            origin,
            host,
            room,
            jwt,
            password,
            explicit_ws_url,
            muc_domain_override,
        })
    }

    pub fn redacted_url(&self) -> String {
        format!("{}/{}", self.origin, self.room)
    }

    /// Builds a joinable breakout room URL preserving custom-domain `jitsi://` routing
    /// (when the bare `https://` URL would not auto-detect as Jitsi), any `@breakout.<domain>`
    /// MUC domain override (`?muc=...`), and any `?jwt=`.
    pub fn breakout_join_url(&self, room_jid_or_slug: &str) -> String {
        let (raw_slug, muc_domain) = match room_jid_or_slug.split_once('@') {
            Some((s, d)) => (s.trim(), Some(d.trim().to_ascii_lowercase())),
            None => (room_jid_or_slug.trim(), None),
        };
        if !conflux_common::is_safe_room_slug(raw_slug) || raw_slug == "." {
            return String::new();
        }
        let slug = raw_slug;
        let https_url = format!("{}/{slug}", self.origin);
        let base = if Self::match_score(&https_url) == 0 {
            if let Some(rest) = self.origin.strip_prefix("https://") {
                format!("jitsi://{rest}/{slug}")
            } else {
                https_url
            }
        } else {
            https_url
        };
        let mut params = Vec::new();
        if let Some(d) = muc_domain
            && d.starts_with("breakout.")
            && d.bytes()
                .all(|b| b.is_ascii_alphanumeric() || b == b'.' || b == b'-')
        {
            params.push(format!("muc={d}"));
        }
        if let Some(ref jwt) = self.jwt {
            let encoded: String = url::form_urlencoded::byte_serialize(jwt.as_bytes()).collect();
            params.push(format!("jwt={encoded}"));
        }
        if params.is_empty() {
            base
        } else {
            format!("{base}?{}", params.join("&"))
        }
    }

    pub fn default_ws_url(&self) -> String {
        if let Some(ref ws) = self.explicit_ws_url {
            return ws.clone();
        }
        let ws_origin = if let Some(rest) = self.origin.strip_prefix("https://") {
            format!("wss://{rest}")
        } else if let Some(rest) = self.origin.strip_prefix("http://") {
            format!("ws://{rest}")
        } else {
            self.origin.clone()
        };
        let enc_room: String = url::form_urlencoded::byte_serialize(self.room.as_bytes()).collect();
        let mut out = format!("{ws_origin}/xmpp-websocket?room={enc_room}");
        if let Some(ref jwt) = self.jwt {
            let enc_jwt: String = url::form_urlencoded::byte_serialize(jwt.as_bytes()).collect();
            out.push_str("&token=");
            out.push_str(&enc_jwt);
        }
        out
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn parses_jitsi_urls_and_redacts_jwt() {
        assert_eq!(
            JitsiMeetingUrl::match_score("https://meet.jit.si/ConfluxTest"),
            95
        );
        assert_eq!(
            JitsiMeetingUrl::match_score("jitsi://jitsi.example.org/Standup"),
            100
        );
        assert_eq!(
            JitsiMeetingUrl::match_score("https://localhost:8444/testroom"),
            90
        );
        assert_eq!(
            JitsiMeetingUrl::match_score("https://example.org/docs/guide"),
            0
        );

        let u = JitsiMeetingUrl::parse("https://meet.jit.si/MyRoom?jwt=secret.jwt.val").unwrap();
        assert_eq!(u.room, "myroom");
        assert_eq!(u.jwt.as_deref(), Some("secret.jwt.val"));
        assert!(!u.redacted_url().contains("secret.jwt.val"));
        assert_eq!(u.redacted_url(), "https://meet.jit.si/myroom");

        let p = JitsiMeetingUrl::parse("https://meet.jit.si/LockedRoom?passcode=s3cr3t").unwrap();
        assert_eq!(p.password.as_deref(), Some("s3cr3t"));
        assert!(!p.redacted_url().contains("s3cr3t"));
        assert!(!format!("{p:?}").contains("s3cr3t"));

        let custom =
            JitsiMeetingUrl::parse("jitsi://meet.example.com/standup?jwt=tok.123").unwrap();
        let custom_br = custom.breakout_join_url("room1@breakout.meet.example.com");
        assert_eq!(
            custom_br,
            "jitsi://meet.example.com/room1?muc=breakout.meet.example.com&jwt=tok.123"
        );
        let parsed_br = JitsiMeetingUrl::parse(&custom_br).unwrap();
        assert_eq!(parsed_br.room, "room1");
        assert_eq!(
            parsed_br.muc_domain_override.as_deref(),
            Some("breakout.meet.example.com")
        );
        assert_eq!(parsed_br.jwt.as_deref(), Some("tok.123"));
        assert_eq!(
            u.breakout_join_url("room2@breakout.meet.jit.si"),
            "https://meet.jit.si/room2?muc=breakout.meet.jit.si&jwt=secret.jwt.val"
        );
    }

    #[test]
    fn jitsi_provider_and_url_edge_cases_and_secret_redaction() {
        use conflux_core::protocol::MeetingProvider;

        let provider = crate::JitsiProvider;
        assert!(provider.owns_custom_scheme("jitsi://meet.example.com/Room"));
        assert!(provider.owns_custom_scheme("JITSI://meet.example.com/Room"));
        assert!(provider.owns_custom_scheme("ORG.JITSI.MEET://meet.example.com/Room"));
        assert!(!provider.owns_custom_scheme("https://meet.jit.si/Room"));

        // Explicit config.e2ee=false must not enable E2EE
        assert!(provider.url_requests_e2ee("https://meet.jit.si/room#config.e2eeEnabled=true"));
        assert!(!provider.url_requests_e2ee("https://meet.jit.si/room#config.e2eeEnabled=false"));

        // IPv6 loopback on port 8444
        assert_eq!(
            JitsiMeetingUrl::match_score("https://[::1]:8444/testroom"),
            90
        );
        // Query-string substring collision must not misclassify as /xmpp-websocket
        assert_eq!(
            JitsiMeetingUrl::match_score(
                "https://example.org/room?next=https://meet.jit.si/xmpp-websocket"
            ),
            0
        );
        assert_eq!(
            JitsiMeetingUrl::match_score("javascript://meet.jit.si/xmpp-websocket"),
            0
        );

        // Mixed-case custom schemes must parse when match_score() accepts them
        let u_upper = JitsiMeetingUrl::parse("JITSI://MEET.EXAMPLE.COM/TeamRoom").unwrap();
        assert_eq!(u_upper.origin, "https://meet.example.com");
        assert_eq!(u_upper.room, "teamroom");

        let u_org = JitsiMeetingUrl::parse("ORG.JITSI.MEET://MEET.EXAMPLE.COM/Standup").unwrap();
        assert_eq!(u_org.origin, "https://meet.example.com");
        assert_eq!(u_org.room, "standup");

        // Unsupported schemes must be rejected
        assert!(JitsiMeetingUrl::parse("ftp://meet.jit.si/Room").is_err());

        // Malformed URL userinfo passwords must never leak in error messages
        let err = JitsiMeetingUrl::parse("https://user:topsecret@bad host/room")
            .unwrap_err()
            .to_string();
        assert!(
            !err.contains("topsecret"),
            "InvalidUrl leaked userinfo secret: {err}"
        );

        // Whitespace-only jwt/token/passcode/password must normalize to None
        let u_ws =
            JitsiMeetingUrl::parse("https://meet.jit.si/Room?jwt=%20%20&passcode=%20%20").unwrap();
        assert_eq!(u_ws.jwt, None);
        assert_eq!(u_ws.password, None);

        // default_ws_url must percent-encode room and jwt so special chars cannot inject params
        let u_enc =
            JitsiMeetingUrl::parse("https://meet.jit.si/myroom?room=a%26b&jwt=x%26evil%3D1")
                .unwrap();
        let ws_url = u_enc.default_ws_url();
        assert!(
            ws_url.contains("room=a%26b") && ws_url.contains("token=x%26evil%3D1"),
            "default_ws_url must percent-encode room and jwt, got: {ws_url}"
        );

        // Unsafe breakout slugs must not be interpolated into breakout URLs
        assert_eq!(
            u_enc.breakout_join_url("bad/../../admin?jwt=hijack@breakout.meet.jit.si"),
            ""
        );
        assert_eq!(u_enc.breakout_join_url("room with spaces"), "");
    }

    #[test]
    fn regression_percent_encoded_whitespace_room_rejected() {
        assert!(
            JitsiMeetingUrl::parse("https://meet.jit.si/%20%20").is_err(),
            "percent-encoded whitespace-only room path must be rejected"
        );
    }
}
