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
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct MatrixCallUrl {
    pub homeserver_url: String,
    pub host: String,
    pub room_ref: String,
    pub access_token: Option<String>,
    pub user_id: Option<String>,
    pub livekit_service_url: Option<String>,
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

        // Explicit Element Call / Matrix hosts or paths
        if host.contains("call.element.io")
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
            let safe = trimmed.split(['?', '#']).next().unwrap_or(trimmed);
            MatrixError::InvalidUrl(format!("{safe}: {e}"))
        })?;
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
            match k.as_ref() {
                "token" | "access_token" if !v.is_empty() => access_token = Some(v.into_owned()),
                "user" | "user_id" if !v.is_empty() => user_id = Some(v.into_owned()),
                "livekit_service_url" | "jwt_url" if !v.is_empty() => {
                    livekit_service_url = Some(v.into_owned());
                }
                "homeserver" | "hs" if !v.is_empty() => homeserver_override = Some(v.into_owned()),
                "room" | "roomId" if !v.is_empty() => query_room = Some(v.into_owned()),
                "http" if v == "1" || v == "true" => scheme = "http".to_string(),
                _ => {}
            }
        }

        // Also inspect Element Call hash fragment parameters (`#?roomId=!abc:matrix.org&...` or `#/room/...`)
        let mut frag_room = None;
        if let Some(frag) = url.fragment() {
            if let Some(rest) = frag.strip_prefix("/room/") {
                let r = rest.split(['?', '#']).next().unwrap_or("").trim();
                if !r.is_empty() {
                    frag_room = Some(r.to_string());
                }
            }
            if let Some((_, qs)) = frag.split_once('?') {
                for (k, v) in url::form_urlencoded::parse(qs.as_bytes()) {
                    if (k == "roomId" || k == "room") && !v.is_empty() {
                        frag_room = Some(v.into_owned());
                    } else if (k == "homeserver" || k == "hs") && !v.is_empty() {
                        homeserver_override = Some(v.into_owned());
                    }
                }
            }
        }

        let homeserver_url = if let Some(hs) = homeserver_override {
            hs.trim_end_matches('/').to_string()
        } else {
            let port_part = url.port().map(|p| format!(":{p}")).unwrap_or_default();
            format!("{scheme}://{host}{port_part}")
        };

        let path_room = url
            .path_segments()
            .and_then(|segs| {
                let clean: Vec<&str> = segs
                    .filter(|s| !s.is_empty() && *s != "room" && *s != "element-call")
                    .collect();
                clean.last().copied()
            })
            .map(str::to_string);

        let room_ref = frag_room
            .or(query_room)
            .or(path_room)
            .filter(|r| !r.is_empty())
            .ok_or_else(|| MatrixError::InvalidUrl("missing room identifier or slug".into()))?;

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
    }
}
