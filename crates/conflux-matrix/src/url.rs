//! MatrixRTC / Element Call meeting URL parser and protocol auto-detector.

use crate::error::{MatrixError, Result};
use url::Url;

/// Parsed MatrixRTC / Element Call meeting link.
///
/// Supported forms:
/// - `matrix://host[:port]/<room_slug_or_id>[?token=...&user=...]`
/// - `element://host[:port]/<room_slug_or_id>`
/// - `https://call.element.io/<room_slug>[#?roomId=!id:domain&...]`
/// - `https://matrix.example.org/room/<room_slug>`
/// - `https://matrix.example.org/#/room/<room_id_or_alias>`
#[derive(Clone, PartialEq, Eq)]
pub struct MatrixCallUrl {
    pub homeserver_url: String,
    pub host: String,
    pub room_ref: String,
    pub access_token: Option<String>,
    pub user_id: Option<String>,
    pub livekit_service_url: Option<String>,
}

impl std::fmt::Debug for MatrixCallUrl {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("MatrixCallUrl")
            .field("homeserver_url", &self.homeserver_url)
            .field("host", &self.host)
            .field("room_ref", &self.room_ref)
            .field("has_access_token", &self.access_token.is_some())
            .field("user_id", &self.user_id)
            .field("livekit_service_url", &self.livekit_service_url)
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

impl MatrixCallUrl {
    /// Returns a 0–100 protocol auto-detection match score for `ConferenceRegistry`.
    pub fn match_score(raw: &str) -> u8 {
        let trimmed = raw.trim();
        let lower = trimmed.to_ascii_lowercase();
        if lower.starts_with("matrix://") || lower.starts_with("element://") {
            return 98;
        }
        let Ok(url) = Url::parse(trimmed) else {
            return 0;
        };
        if !matches!(url.scheme(), "http" | "https") {
            return 0;
        }
        let host = url.host_str().unwrap_or("").to_ascii_lowercase();
        let path = url.path().to_ascii_lowercase();
        let frag = url.fragment().unwrap_or("").to_ascii_lowercase();

        if path.contains("/bigbluebutton") || path.contains("/html5client") {
            return 0;
        }

        // Explicit Element Call / Matrix hosts or paths
        if host == "call.element.io"
            || host.ends_with(".call.element.io")
            || host.starts_with("matrix.")
            || host.contains(".matrix.")
            || path.contains("/_matrix/")
            || path.contains("/element-call")
            || frag.contains("roomid=")
            || frag.contains("viaservers=")
            || frag.starts_with("/room/")
        {
            return 94;
        }
        0
    }

    /// Parses a MatrixRTC / Element Call meeting URL.
    pub fn parse(raw: &str) -> Result<Self> {
        let trimmed = raw.trim();
        let lower = trimmed.to_ascii_lowercase();
        let normalized = if lower.starts_with("matrix://") {
            format!("https://{}", &trimmed[9..])
        } else if lower.starts_with("element://") {
            format!("https://{}", &trimmed[10..])
        } else {
            trimmed.to_string()
        };

        let url = Url::parse(&normalized).map_err(|e| {
            let safe = redact_url_for_error(trimmed);
            MatrixError::InvalidUrl(format!("{safe}: {e}"))
        })?;
        if !matches!(url.scheme(), "http" | "https") {
            return Err(MatrixError::InvalidUrl(format!(
                "unsupported scheme '{}'",
                url.scheme()
            )));
        }
        let host = url
            .host_str()
            .filter(|h| !h.is_empty())
            .ok_or_else(|| MatrixError::InvalidUrl("missing host".into()))?
            .to_string();

        let mut scheme = url.scheme().to_string();
        let mut access_token = None;
        let mut user_id = None;
        let mut livekit_service_url = None;
        let mut homeserver_override = None;
        let mut query_room = None;

        for (k, v) in url.query_pairs() {
            let val = v.trim();
            if val.is_empty() {
                continue;
            }
            match k.to_ascii_lowercase().as_str() {
                "token" | "access_token" => access_token = Some(val.to_string()),
                "user" | "user_id" => user_id = Some(val.to_string()),
                "livekit_service_url" | "jwt_url" => livekit_service_url = Some(val.to_string()),
                "homeserver" | "hs" => homeserver_override = Some(val.to_string()),
                "room" | "roomid" => query_room = Some(val.to_string()),
                "http"
                    if (val == "1" || val == "true") && conflux_common::is_loopback_host(&host) =>
                {
                    scheme = "http".to_string();
                }
                _ => {}
            }
        }

        // Also inspect Element Call hash fragment parameters (`#?roomId=!abc:matrix.org&...` or `#/room/...`)
        let mut frag_room = None;
        let mut via_server: Option<String> = None;
        if let Some(frag) = url.fragment() {
            if frag.to_ascii_lowercase().starts_with("/room/") {
                let rest = &frag[6..];
                let raw_r = rest.split(['?', '#']).next().unwrap_or("");
                let decoded = percent_decode_component(raw_r).trim().to_string();
                if !decoded.is_empty() {
                    frag_room = Some(decoded);
                }
            }
            if let Some((_, qs)) = frag.split_once('?') {
                for (k, v) in url::form_urlencoded::parse(qs.as_bytes()) {
                    let val = v.trim();
                    if val.is_empty() {
                        continue;
                    }
                    if k.eq_ignore_ascii_case("roomId") || k.eq_ignore_ascii_case("room") {
                        frag_room = Some(val.to_string());
                    } else if k.eq_ignore_ascii_case("homeserver") || k.eq_ignore_ascii_case("hs") {
                        homeserver_override = Some(val.to_string());
                    } else if k.eq_ignore_ascii_case("viaservers")
                        && let Some(first_srv) = val.split(',').next().map(str::trim)
                        && !first_srv.is_empty()
                    {
                        via_server = Some(first_srv.to_string());
                    }
                }
            }
        }

        let path_room = url.path_segments().and_then(|segs| {
            let clean: Vec<&str> = segs
                .filter(|s| {
                    !s.is_empty()
                        && !s.eq_ignore_ascii_case("room")
                        && !s.eq_ignore_ascii_case("element-call")
                })
                .collect();
            clean.last().and_then(|s| {
                let decoded = percent_decode_component(s).trim().to_string();
                (!decoded.is_empty()).then_some(decoded)
            })
        });

        let room_ref = frag_room
            .or(query_room)
            .or(path_room)
            .filter(|r| !r.is_empty())
            .ok_or_else(|| MatrixError::InvalidUrl("missing room identifier or slug".into()))?;

        let outer_port_part = url.port().map(|p| format!(":{p}")).unwrap_or_default();
        let outer_origin = format!("{scheme}://{host}{outer_port_part}");
        if let Some(ref hs) = homeserver_override {
            conflux_common::validate_derived_endpoint_url(&outer_origin, hs.trim(), false)
                .map_err(|e| MatrixError::InvalidUrl(format!("unsafe homeserver override: {e}")))?;
        }
        if let Some(lk) = livekit_service_url.take() {
            let mut lk_url =
                conflux_common::validate_derived_endpoint_url(&outer_origin, lk.trim(), false)
                    .map_err(|e| {
                        MatrixError::InvalidUrl(format!("unsafe livekit_service_url override: {e}"))
                    })?;
            let _ = lk_url.set_username("");
            let _ = lk_url.set_password(None);
            lk_url.set_query(None);
            lk_url.set_fragment(None);
            livekit_service_url = Some(lk_url.as_str().trim_end_matches('/').to_string());
        }

        // Derive the Matrix homeserver from `?homeserver=`, `viaServers=`, or the `:server_name`
        // suffix of a room ID/alias (`!room:example.org` / `#room:example.org`) when hosted via
        // a static Element Call SPA (like `call.element.io`).
        let homeserver_url = if let Some(hs) = homeserver_override {
            let mut hs_url =
                conflux_common::validate_derived_endpoint_url(&outer_origin, hs.trim(), false)
                    .map_err(|e| {
                        MatrixError::InvalidUrl(format!("unsafe homeserver override: {e}"))
                    })?;
            let _ = hs_url.set_username("");
            let _ = hs_url.set_password(None);
            hs_url.set_query(None);
            hs_url.set_fragment(None);
            hs_url.as_str().trim_end_matches('/').to_string()
        } else if host.eq_ignore_ascii_case("call.element.io") {
            let derived_domain = via_server.or_else(|| {
                room_ref
                    .split_once(':')
                    .map(|(_, srv)| srv.trim().to_string())
                    .filter(|s| !s.is_empty())
            });
            if let Some(domain) = derived_domain {
                let candidate = if domain.starts_with("http://") || domain.starts_with("https://") {
                    domain.trim_end_matches('/').to_string()
                } else {
                    format!("https://{domain}")
                };
                let mut derived_url =
                    conflux_common::validate_derived_endpoint_url(&outer_origin, &candidate, false)
                        .map_err(|e| {
                            MatrixError::InvalidUrl(format!("unsafe derived homeserver: {e}"))
                        })?;
                let _ = derived_url.set_username("");
                let _ = derived_url.set_password(None);
                derived_url.set_query(None);
                derived_url.set_fragment(None);
                derived_url.as_str().trim_end_matches('/').to_string()
            } else {
                "https://matrix-client.matrix.org".to_string()
            }
        } else {
            outer_origin
        };

        Ok(Self {
            homeserver_url,
            host,
            room_ref,
            access_token,
            user_id,
            livekit_service_url,
        })
    }

    pub fn redacted_url(&self) -> String {
        format!("{}/room/{}", self.homeserver_url, self.room_ref)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn parses_matrix_and_element_call_urls() {
        let u1 = MatrixCallUrl::parse("matrix://localhost:8445/conflux-room-1").unwrap();
        assert_eq!(u1.homeserver_url, "https://localhost:8445");
        assert_eq!(u1.room_ref, "conflux-room-1");
        assert_eq!(
            MatrixCallUrl::match_score("matrix://localhost:8445/test"),
            98
        );

        let u2 = MatrixCallUrl::parse(
            "https://call.element.io/team-standup#?roomId=!abc123:matrix.example.org&homeserver=https://matrix.example.org",
        )
        .unwrap();
        assert_eq!(u2.homeserver_url, "https://matrix.example.org");
        assert_eq!(u2.room_ref, "!abc123:matrix.example.org");
        assert!(MatrixCallUrl::match_score("https://call.element.io/team-standup") >= 90);
        assert_eq!(MatrixCallUrl::match_score("https://meet.jit.si/my-room"), 0);
        assert_eq!(
            MatrixCallUrl::match_score("livekit://localhost:7880?token=abc"),
            0
        );

        // Standard Element Call share URL without explicit ?homeserver= derives homeserver from roomId suffix
        let u3 =
            MatrixCallUrl::parse("https://call.element.io/#?roomId=!room:example.org").unwrap();
        assert_eq!(u3.homeserver_url, "https://example.org");
        assert_eq!(u3.room_ref, "!room:example.org");

        // Element Call URL with viaServers= prefers viaServers when homeserver= is absent
        let u4 = MatrixCallUrl::parse(
            "https://call.element.io/daily#?roomId=!abc:other.org&viaServers=matrix.company.de",
        )
        .unwrap();
        assert_eq!(u4.homeserver_url, "https://matrix.company.de");

        // Explicit homeserver= and livekit_service_url= strip userinfo, query, and fragment
        // while preserving reverse-proxy path prefixes.
        let u5 = MatrixCallUrl::parse(
            "https://call.element.io/?livekit_service_url=https%3A%2F%2Fu%3Apw%40lk.example.org%2Fjwt%3Fk%3Dsecret%23h#?roomId=!abc:other.org&homeserver=https%3A%2F%2Fuser%3Asecret%40matrix.example.org%3A8448%2Fsubpath%3Ftoken%3Dleak%23frag",
        )
        .unwrap();
        assert_eq!(u5.homeserver_url, "https://matrix.example.org:8448/subpath");
        assert_eq!(
            u5.livekit_service_url.as_deref(),
            Some("https://lk.example.org/jwt")
        );
        assert!(!u5.homeserver_url.contains("secret"));
        assert!(!u5.homeserver_url.contains("leak"));
    }

    #[test]
    fn matrix_provider_and_url_edge_cases_and_secret_redaction() {
        use conflux_core::protocol::MeetingProvider;

        let provider = crate::MatrixProvider;
        assert!(provider.owns_custom_scheme("matrix://localhost:8445/room"));
        assert!(provider.owns_custom_scheme("MATRIX://localhost:8445/room"));
        assert!(provider.owns_custom_scheme("Element://call.example.org/room"));
        assert!(!provider.owns_custom_scheme("https://call.element.io/room"));

        // Malformed URL userinfo passwords must never leak in error messages
        let err = MatrixCallUrl::parse("matrix://user:topsecret@bad host/room")
            .unwrap_err()
            .to_string();
        assert!(
            !err.contains("topsecret"),
            "InvalidUrl leaked userinfo secret: {err}"
        );

        // Unsupported schemes must be rejected
        assert!(MatrixCallUrl::parse("ftp://matrix.example.org/room/standup").is_err());

        // Percent-encoded room IDs in both #/room/... fragment and /room/... path
        let u_frag =
            MatrixCallUrl::parse("https://matrix.example.org/#/room/%21abc%3Amatrix.example.org")
                .unwrap();
        assert_eq!(u_frag.room_ref, "!abc:matrix.example.org");

        let u_path =
            MatrixCallUrl::parse("https://matrix.example.org/room/%21xyz%3Amatrix.example.org")
                .unwrap();
        assert_eq!(u_path.room_ref, "!xyz:matrix.example.org");

        // Whitespace-only tokens/users/rooms must be ignored
        let u_ws =
            MatrixCallUrl::parse("https://matrix.example.org/room/standup?token=%20%20&user=%20")
                .unwrap();
        assert_eq!(u_ws.access_token, None);
        assert_eq!(u_ws.user_id, None);
        assert_eq!(u_ws.room_ref, "standup");

        // Mixed-case query keys
        let u_keys = MatrixCallUrl::parse(
            "https://matrix.example.org/room/fallback?TOKEN=tok123&ROOMID=%21r1%3Amatrix.example.org",
        )
        .unwrap();
        assert_eq!(u_keys.access_token.as_deref(), Some("tok123"));
        assert_eq!(u_keys.room_ref, "!r1:matrix.example.org");

        // Substring spoof host must not match call.element.io
        assert_eq!(
            MatrixCallUrl::match_score("https://call.element.io.evil.example/b/room"),
            0
        );
    }

    #[test]
    fn regression_uppercase_room_fragment_matched_by_match_score_must_parse() {
        let raw = "https://matrix.example.org/#/ROOM/%21abc%3Amatrix.example.org";
        assert!(MatrixCallUrl::match_score(raw) >= 90);
        let parsed = MatrixCallUrl::parse(raw)
            .expect("Matrix URL matched by match_score() with #/ROOM/ must parse");
        assert_eq!(parsed.room_ref, "!abc:matrix.example.org");
    }
}
