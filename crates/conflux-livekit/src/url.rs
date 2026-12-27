//! Standalone LiveKit Meet & RTC URL parsing and protocol detection.

use crate::error::{LiveKitError, Result};
use base64::Engine as _;
use serde::{Deserialize, Serialize};
use url::Url;

#[derive(Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct LiveKitMeetingUrl {
    pub raw: String,
    pub host: String,
    /// Normalized WebSocket base URL (e.g. `wss://livekit.example.com` or `ws://127.0.0.1:7880`).
    pub ws_base_url: String,
    /// Optional room name extracted from path or JWT `video.room` claim.
    pub room_name: Option<String>,
    /// LiveKit JWT access token extracted from `token=` or `access_token=` query param.
    pub token: Option<String>,
}

impl std::fmt::Debug for LiveKitMeetingUrl {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("LiveKitMeetingUrl")
            .field("host", &self.host)
            .field("ws_base_url", &self.ws_base_url)
            .field("room_name", &self.room_name)
            .field("token", &self.token.as_ref().map(|_| "[REDACTED]"))
            .finish()
    }
}

impl LiveKitMeetingUrl {
    /// Returns `0` if `raw` does not look like a standalone LiveKit URL, or `1..=100` confidence.
    pub fn match_score(raw: &str) -> u8 {
        let trimmed = raw.trim();
        let lower = trimmed.to_ascii_lowercase();
        if lower.starts_with("livekit://")
            || lower.starts_with("livekit+wss://")
            || lower.starts_with("livekit+ws://")
        {
            return 100;
        }
        let Ok(parsed) = Url::parse(trimmed) else {
            return 0;
        };
        let scheme = parsed.scheme();
        let host = parsed.host_str().unwrap_or("").to_ascii_lowercase();
        let path = parsed.path().to_ascii_lowercase();

        // Never steal BigBlueButton URLs (BBB handles its own embedded LiveKit via GraphQL)
        if path.contains("/bigbluebutton")
            || path.contains("/html5client")
            || path.starts_with("/b/")
        {
            return 0;
        }

        let has_token = parsed
            .query_pairs()
            .any(|(k, v)| (k == "access_token" || k == "token") && !v.trim().is_empty());

        if matches!(scheme, "ws" | "wss") && (path.ends_with("/rtc") || has_token) {
            return 98;
        }
        if host == "meet.livekit.io" || host.contains("livekit") {
            return 95;
        }
        if matches!(scheme, "http" | "https")
            && has_token
            && (path.starts_with("/rooms/") || path.ends_with("/rtc"))
        {
            return 92;
        }
        0
    }

    pub fn parse(raw: &str) -> Result<Self> {
        let trimmed = raw.trim();
        let normalized_input = if let Some(rest) = trimmed.strip_prefix("livekit://") {
            format!("wss://{rest}")
        } else if let Some(rest) = trimmed.strip_prefix("livekit+ws://") {
            format!("ws://{rest}")
        } else if let Some(rest) = trimmed.strip_prefix("livekit+wss://") {
            format!("wss://{rest}")
        } else {
            trimmed.to_string()
        };

        let safe_raw = trimmed.split(['?', '#']).next().unwrap_or(trimmed);
        let parsed = Url::parse(&normalized_input)
            .map_err(|e| LiveKitError::InvalidUrl(format!("'{safe_raw}': {e}")))?;
        let host = parsed
            .host_str()
            .ok_or_else(|| LiveKitError::InvalidUrl(format!("missing host in '{safe_raw}'")))?
            .to_string();

        let ws_scheme = match parsed.scheme() {
            "ws" | "http" => "ws",
            "wss" | "https" => "wss",
            other => {
                return Err(LiveKitError::InvalidUrl(format!(
                    "unsupported scheme '{other}'"
                )));
            }
        };

        let port_part = parsed.port().map(|p| format!(":{p}")).unwrap_or_default();
        let token = parsed.query_pairs().find_map(|(k, v)| {
            ((k == "access_token" || k == "token") && !v.trim().is_empty()).then(|| v.into_owned())
        });

        // Extract explicit server URL override (`?livekitUrl=wss://...` or `?url=wss://...`) if present
        let server_override = parsed.query_pairs().find_map(|(k, v)| {
            ((k == "livekitUrl" || k == "server" || k == "url") && !v.trim().is_empty())
                .then(|| v.into_owned())
        });

        let ws_base_url = if let Some(ov) = server_override {
            let safe_ov = ov.trim().split(['?', '#']).next().unwrap_or(ov.trim());
            let outer_origin = format!("{ws_scheme}://{host}{port_part}");
            let ov_parsed =
                conflux_common::validate_derived_endpoint_url(&outer_origin, ov.trim(), true)
                    .map_err(|e| {
                        LiveKitError::InvalidUrl(format!(
                            "invalid server override '{safe_ov}': {e}"
                        ))
                    })?;
            let ov_scheme = match ov_parsed.scheme() {
                "ws" | "http" => "ws",
                "wss" | "https" => "wss",
                other => {
                    return Err(LiveKitError::InvalidUrl(format!(
                        "unsupported server override scheme '{other}'"
                    )));
                }
            };
            let ov_host = ov_parsed.host_str().ok_or_else(|| {
                LiveKitError::InvalidUrl(format!("missing host in server override '{safe_ov}'"))
            })?;
            let ov_port = ov_parsed
                .port()
                .map(|p| format!(":{p}"))
                .unwrap_or_default();
            let ov_path = ov_parsed.path().trim_end_matches('/');
            format!("{ov_scheme}://{ov_host}{ov_port}{ov_path}")
        } else {
            let p = parsed.path().trim_end_matches('/');
            if p.ends_with("/rtc") {
                format!("{ws_scheme}://{host}{port_part}{p}")
            } else {
                format!("{ws_scheme}://{host}{port_part}")
            }
        };

        // Refuse plaintext ws:// when carrying a bearer token to a non-loopback server
        if token.is_some()
            && ws_base_url.starts_with("ws://")
            && let Ok(u) = Url::parse(&ws_base_url)
            && let Some(h) = u.host_str()
            && !conflux_common::is_loopback_host(h)
        {
            return Err(LiveKitError::InvalidUrl(
                "refusing to send LiveKit access_token over plaintext ws:// to a non-loopback host"
                    .into(),
            ));
        }

        let path_trimmed = parsed.path().trim_end_matches('/');
        let path_room = if path_trimmed.ends_with("/rtc") {
            None
        } else {
            parsed.path_segments().and_then(|mut segs| {
                let first = segs.next()?;
                if first == "rooms" {
                    segs.next().filter(|s| !s.is_empty()).map(str::to_string)
                } else if !first.is_empty() && first != "rtc" {
                    Some(first.to_string())
                } else {
                    None
                }
            })
        };

        let jwt_room = token.as_deref().and_then(extract_room_from_jwt);
        let room_name = path_room.or(jwt_room);

        Ok(Self {
            raw: trimmed.to_string(),
            host,
            ws_base_url,
            room_name,
            token,
        })
    }
}

fn extract_room_from_jwt(token: &str) -> Option<String> {
    let payload_b64 = token.split('.').nth(1)?;
    let decoded = base64::engine::general_purpose::URL_SAFE_NO_PAD
        .decode(payload_b64)
        .or_else(|_| base64::engine::general_purpose::URL_SAFE.decode(payload_b64))
        .ok()?;
    let val: serde_json::Value = serde_json::from_slice(&decoded).ok()?;
    val.get("video")
        .and_then(|v| v.get("room"))
        .and_then(serde_json::Value::as_str)
        .filter(|s| !s.is_empty())
        .map(str::to_string)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn parses_livekit_scheme_and_rtc_ws_urls() {
        let u1 = LiveKitMeetingUrl::parse("livekit://rtc.example.com/standup?token=jwt-abc")
            .expect("parse livekit://");
        assert_eq!(u1.ws_base_url, "wss://rtc.example.com");
        assert_eq!(u1.room_name.as_deref(), Some("standup"));
        assert_eq!(u1.token.as_deref(), Some("jwt-abc"));
        assert_eq!(
            LiveKitMeetingUrl::match_score("livekit://rtc.example.com/standup?token=jwt-abc"),
            100
        );

        let u2 = LiveKitMeetingUrl::parse("ws://127.0.0.1:7880/rtc?access_token=tok123")
            .expect("parse ws://.../rtc");
        assert_eq!(u2.ws_base_url, "ws://127.0.0.1:7880/rtc");
        assert_eq!(u2.token.as_deref(), Some("tok123"));
        assert_eq!(
            LiveKitMeetingUrl::match_score("ws://127.0.0.1:7880/rtc?access_token=tok123"),
            98
        );

        // Reverse-proxied `/livekit/rtc` path must extract room from JWT rather than treating `livekit` as room name
        let jwt_payload = base64::engine::general_purpose::URL_SAFE_NO_PAD
            .encode(r#"{"video":{"room":"docker-lk-room"}}"#);
        let proxied_jwt = format!("eyJhbGciOiJIUzI1NiJ9.{jwt_payload}.sig");
        let u_proxied = LiveKitMeetingUrl::parse(&format!(
            "wss://localhost:9443/livekit/rtc?access_token={proxied_jwt}"
        ))
        .expect("parse proxied /livekit/rtc");
        assert_eq!(u_proxied.ws_base_url, "wss://localhost:9443/livekit/rtc");
        assert_eq!(u_proxied.room_name.as_deref(), Some("docker-lk-room"));

        let u3 = LiveKitMeetingUrl::parse("https://meet.livekit.io/rooms/team-sync?token=tok999")
            .expect("parse meet.livekit.io");
        assert_eq!(u3.room_name.as_deref(), Some("team-sync"));
        assert_eq!(u3.token.as_deref(), Some("tok999"));
        assert!(LiveKitMeetingUrl::match_score("https://meet.livekit.io/rooms/team-sync") >= 90);
        // Must not match BBB URLs
        assert_eq!(
            LiveKitMeetingUrl::match_score(
                "https://bbb.example.com/bigbluebutton/api/join?token=x"
            ),
            0
        );
        assert_eq!(
            LiveKitMeetingUrl::match_score("https://bbb.example.com/rooms/abc-123/join"),
            0
        );
    }
}
