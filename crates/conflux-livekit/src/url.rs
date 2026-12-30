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

pub(crate) fn redact_embedded_url_secrets(msg: &str) -> String {
    msg.split_whitespace()
        .map(|tok| {
            let trimmed =
                tok.trim_matches(|c: char| matches!(c, '\'' | '"' | ',' | ';' | ')' | '('));
            if trimmed.contains("://") {
                let redacted = redact_url_for_error(trimmed);
                tok.replace(trimmed, &redacted)
            } else {
                tok.to_string()
            }
        })
        .collect::<Vec<_>>()
        .join(" ")
}

fn percent_decode_segment(raw: &str) -> String {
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

        // Never steal BigBlueButton, Jitsi, or Matrix URLs
        if path.contains("/bigbluebutton")
            || path.contains("/html5client")
            || path.starts_with("/b/")
            || path.contains("/xmpp-websocket")
            || path.contains("/_matrix/")
            || path.contains("/element-call")
        {
            return 0;
        }

        let has_token = parsed.query_pairs().any(|(k, v)| {
            (k.eq_ignore_ascii_case("access_token") || k.eq_ignore_ascii_case("token"))
                && !v.trim().is_empty()
        });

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
        let lower = trimmed.to_ascii_lowercase();
        let normalized_input = if lower.starts_with("livekit://") {
            format!("wss://{}", &trimmed[10..])
        } else if lower.starts_with("livekit+ws://") {
            format!("ws://{}", &trimmed[13..])
        } else if lower.starts_with("livekit+wss://") {
            format!("wss://{}", &trimmed[14..])
        } else {
            trimmed.to_string()
        };

        let safe_raw = redact_url_for_error(trimmed);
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
            ((k.eq_ignore_ascii_case("access_token") || k.eq_ignore_ascii_case("token"))
                && !v.trim().is_empty())
            .then(|| v.trim().to_string())
        });

        // Extract explicit server URL override (`?livekitUrl=wss://...` or `?url=wss://...`) if present
        let server_override = parsed.query_pairs().find_map(|(k, v)| {
            ((k.eq_ignore_ascii_case("livekitUrl")
                || k.eq_ignore_ascii_case("server")
                || k.eq_ignore_ascii_case("url"))
                && !v.trim().is_empty())
            .then(|| v.trim().to_string())
        });

        let ws_base_url = if let Some(ov) = server_override {
            let safe_ov = redact_url_for_error(ov.trim());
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
            if p.to_ascii_lowercase().ends_with("/rtc") {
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
        let path_room = if path_trimmed.to_ascii_lowercase().ends_with("/rtc") {
            None
        } else {
            parsed.path_segments().and_then(|mut segs| {
                let first = segs.next()?;
                let raw_seg = if first.eq_ignore_ascii_case("rooms") {
                    segs.next()?
                } else if !first.is_empty() && !first.eq_ignore_ascii_case("rtc") {
                    first
                } else {
                    return None;
                };
                let decoded = percent_decode_segment(raw_seg).trim().to_string();
                (!decoded.is_empty()).then_some(decoded)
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

    #[test]
    fn livekit_url_edge_cases_and_secret_redaction() {
        // Mixed-case custom schemes and mixed-case token query keys
        let u_upper =
            LiveKitMeetingUrl::parse("LIVEKIT://RTC.EXAMPLE.COM/standup?Token=jwt-abc").unwrap();
        assert_eq!(u_upper.ws_base_url, "wss://rtc.example.com");
        assert_eq!(u_upper.room_name.as_deref(), Some("standup"));
        assert_eq!(u_upper.token.as_deref(), Some("jwt-abc"));

        let u_wss =
            LiveKitMeetingUrl::parse("LiveKit+WSS://rtc.example.com/room?ACCESS_TOKEN=jwt-xyz")
                .unwrap();
        assert_eq!(u_wss.ws_base_url, "wss://rtc.example.com");
        assert_eq!(u_wss.token.as_deref(), Some("jwt-xyz"));

        let u_ws = LiveKitMeetingUrl::parse("LIVEKIT+WS://[::1]:7880/rtc?token=jwt-local").unwrap();
        assert_eq!(u_ws.ws_base_url, "ws://[::1]:7880/rtc");
        assert_eq!(u_ws.token.as_deref(), Some("jwt-local"));

        // Malformed URL and server override errors must redact userinfo secrets
        let err1 = LiveKitMeetingUrl::parse("https://user:topsecret@bad host/rtc")
            .unwrap_err()
            .to_string();
        assert!(
            !err1.contains("topsecret"),
            "InvalidUrl leaked userinfo secret: {err1}"
        );

        let err2 = LiveKitMeetingUrl::parse(
            "https://meet.livekit.io/rtc?livekitUrl=https://user:ovsecret@127.0.0.1/rtc",
        )
        .unwrap_err()
        .to_string();
        assert!(
            !err2.contains("ovsecret"),
            "server override error leaked userinfo secret: {err2}"
        );

        // Percent-encoded room slug in path & whitespace-only room slug filtering
        let u_enc =
            LiveKitMeetingUrl::parse("https://meet.livekit.io/rooms/team%20sync?token=tok-1")
                .unwrap();
        assert_eq!(u_enc.room_name.as_deref(), Some("team sync"));

        let u_blank_room =
            LiveKitMeetingUrl::parse("https://meet.livekit.io/rooms/%20%20?token=tok-1").unwrap();
        assert_eq!(u_blank_room.room_name, None);

        // Cross-protocol WS URLs with tokens must not be stolen by LiveKit
        assert_eq!(
            LiveKitMeetingUrl::match_score("wss://meet.jit.si/xmpp-websocket?token=abc"),
            0
        );
        assert_eq!(
            LiveKitMeetingUrl::match_score("wss://matrix.example.org/_matrix/sync?token=abc"),
            0
        );
    }

    #[test]
    fn regression_uppercase_rtc_path_parses_room_from_jwt_and_preserves_rtc_ws_base() {
        let jwt_payload = base64::engine::general_purpose::URL_SAFE_NO_PAD
            .encode(r#"{"video":{"room":"lk-upper-room"}}"#);
        let jwt = format!("eyJhbGciOiJIUzI1NiJ9.{jwt_payload}.sig");
        let raw = format!("https://livekit.example.com/RTC?access_token={jwt}");
        assert!(LiveKitMeetingUrl::match_score(&raw) >= 90);
        let u = LiveKitMeetingUrl::parse(&raw).unwrap();
        assert_eq!(u.ws_base_url, "wss://livekit.example.com/RTC");
        assert_eq!(u.room_name.as_deref(), Some("lk-upper-room"));
    }
}
