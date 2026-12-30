//! Tiny shared pure-Rust primitives used across Conflux protocol crates.
//!
//! Keep this crate strictly minimal (standard library + `url` only) so every protocol crate can
//! depend on it without pulling in HTTP/WebSocket runtimes, media stacks, or UI toolkits.

pub mod net_ifaces;
pub mod proxy;

pub use net_ifaces::{
    discover_local_ips, discover_primary_ip, discover_primary_ipv4, is_virtual_bridge_interface,
};

/// Standard desktop Linux Chrome User-Agent shared across HTTP and WebSocket protocol clients so
/// server logs and proxies see consistent, modern browser headers with no custom client tokens.
pub const BROWSER_USER_AGENT: &str = "Mozilla/5.0 (X11; Linux x86_64) AppleWebKit/537.36 (KHTML, like Gecko) Chrome/136.0.0.0 Safari/537.36";

/// Standard `Accept-Language` header matching a desktop English Chromium client (used by default
/// for wire-parity with browser clients and deterministic tests).
pub const BROWSER_ACCEPT_LANGUAGE: &str = "en-US,en;q=0.9";

/// Standard spaced `Accept-Encoding` header matching Chrome (supported by `reqwest` gzip/deflate/brotli).
pub const BROWSER_ACCEPT_ENCODING: &str = "gzip, deflate, br";

/// Standard Chrome HTML document-navigation `Accept` header.
pub const BROWSER_ACCEPT_HTML: &str = "text/html,application/xhtml+xml,application/xml;q=0.9,image/avif,image/webp,image/apng,*/*;q=0.8,application/signed-exchange;v=b3;q=0.7";

/// Chrome 136 Client Hints brand list matching [`BROWSER_USER_AGENT`].
pub const BROWSER_SEC_CH_UA: &str =
    "\"Chromium\";v=\"136\", \"Google Chrome\";v=\"136\", \"Not.A/Brand\";v=\"99\"";

/// Desktop non-mobile Client Hint (`?0`).
pub const BROWSER_SEC_CH_UA_MOBILE: &str = "?0";

/// Linux desktop Client Hint platform matching [`BROWSER_USER_AGENT`].
pub const BROWSER_SEC_CH_UA_PLATFORM_LINUX: &str = "\"Linux\"";

/// Windows desktop Client Hint platform for protocols requiring Windows Chrome UA (e.g. SfB 2019).
pub const BROWSER_SEC_CH_UA_PLATFORM_WINDOWS: &str = "\"Windows\"";

/// Derives the HTTP(S) `Origin` header value (`scheme://host[:port]`) from an HTTP(S), WS(S),
/// or recognized meeting URL.
///
/// Maps `wss` and recognized secure meeting schemes (`jitsi`, `org.jitsi.meet`, `livekit`, `sfb`,
/// `cms`, `matrix`, `element`) → `https`, maps `ws` → `http`, preserves explicit non-default
/// ports, and returns `None` for unparseable URLs, missing hosts, or unknown/unsafe schemes
/// (e.g. `javascript:`, `file:`, `ftp:`, `data:`).
pub fn derive_http_origin(raw_url: &str) -> Option<String> {
    let parsed = url::Url::parse(raw_url.trim()).ok()?;
    let host = parsed.host_str().filter(|h| !h.is_empty())?;
    let http_scheme = match parsed.scheme() {
        "wss" | "https" | "jitsi" | "org.jitsi.meet" | "livekit" | "sfb" | "cms" | "matrix"
        | "element" => "https",
        "ws" | "http" => "http",
        _ => return None,
    };
    let port = match (http_scheme, parsed.port()) {
        ("https", Some(443)) | ("http", Some(80)) => None,
        (_, p) => p,
    };
    match port {
        Some(port) => Some(format!("{http_scheme}://{host}:{port}")),
        None => Some(format!("{http_scheme}://{host}")),
    }
}

/// Strips the query string and fragment from a URL so tokens, passcodes, and session keys are
/// never logged in clear text.
pub fn redact_url_query(raw_url: &str) -> &str {
    let without_query = raw_url.split('?').next().unwrap_or(raw_url);
    without_query.split('#').next().unwrap_or(without_query)
}

/// Returns `true` if a query/fragment parameter name may carry a secret or auth token.
pub fn is_sensitive_url_key(key: &str) -> bool {
    let low = key.trim().to_ascii_lowercase();
    let tail = low.rsplit('.').next().unwrap_or(low.as_str());
    matches!(
        tail,
        "token"
            | "access_token"
            | "authtoken"
            | "auth_token"
            | "sessiontoken"
            | "session_token"
            | "jwt"
            | "secret"
            | "passcode"
            | "access_code"
            | "accesscode"
            | "access-code"
            | "password"
            | "room_password"
            | "meeting_passcode"
            | "meeting_password"
            | "pwd"
            | "pin"
            | "checksum"
            | "key"
            | "e2ee"
            | "e2ee_key"
            | "passphrase"
            | "apikey"
            | "api_key"
            | "signature"
            | "sig"
    )
}

fn redact_fragment_secrets(frag: &str) -> String {
    let (prefix, qs) = if let Some((p, q)) = frag.split_once('?') {
        (Some(p), q)
    } else if frag.contains('=') {
        (None, frag)
    } else {
        return frag.to_string();
    };
    let parts: Vec<String> = qs
        .split('&')
        .map(|pair| {
            if let Some((k, _)) = pair.split_once('=')
                && is_sensitive_url_key(k)
            {
                return format!("{k}=[REDACTED]");
            }
            pair.to_string()
        })
        .collect();
    match prefix {
        Some(p) => format!("{p}?{}", parts.join("&")),
        None => parts.join("&"),
    }
}

/// Redacts sensitive query parameters, URL userinfo passwords, and fragment secrets from any
/// meeting URL before storing in probe reports, diagnostics, logs, or errors.
pub fn redact_url_secrets(raw: &str) -> String {
    let trimmed = raw.trim();
    let Ok(mut parsed) = url::Url::parse(trimmed) else {
        let base = trimmed.split(['?', '#']).next().unwrap_or(trimmed);
        if let Some((scheme, rest)) = base.split_once("://") {
            let (authority, path) = match rest.find('/') {
                Some(idx) => (&rest[..idx], &rest[idx..]),
                None => (rest, ""),
            };
            if let Some((userinfo, host)) = authority.rsplit_once('@') {
                let redacted_userinfo = match userinfo.split_once(':') {
                    Some((user, _)) => format!("{user}:[REDACTED]"),
                    None => "[REDACTED]".to_string(),
                };
                return format!("{scheme}://{redacted_userinfo}@{host}{path}");
            }
        }
        return base.to_string();
    };
    if parsed.password().is_some() {
        let _ = parsed.set_password(Some("[REDACTED]"));
    }
    let pairs: Vec<(String, String)> = parsed
        .query_pairs()
        .map(|(k, v)| {
            if is_sensitive_url_key(&k) {
                (k.into_owned(), "[REDACTED]".to_string())
            } else {
                (k.into_owned(), v.into_owned())
            }
        })
        .collect();
    parsed.set_query(None);
    if !pairs.is_empty() {
        let mut qp = parsed.query_pairs_mut();
        for (k, v) in pairs {
            qp.append_pair(&k, &v);
        }
    }
    if let Some(frag) = parsed.fragment().map(redact_fragment_secrets) {
        parsed.set_fragment(Some(&frag));
    }
    parsed.to_string()
}

/// Returns `true` if `host` refers to a loopback address (`localhost`, `127.0.0.0/8`, `::1`,
/// or IPv4-mapped loopback `::ffff:127.0.0.0/104`).
pub fn is_loopback_host(host: &str) -> bool {
    let clean = host.trim().trim_matches(['[', ']']);
    if clean.eq_ignore_ascii_case("localhost") || clean.ends_with(".localhost") {
        return true;
    }
    match clean.parse::<std::net::IpAddr>() {
        Ok(std::net::IpAddr::V4(v4)) => v4.is_loopback(),
        Ok(std::net::IpAddr::V6(v6)) => {
            v6.is_loopback() || v6.to_ipv4_mapped().is_some_and(|v4| v4.is_loopback())
        }
        Err(_) => false,
    }
}

/// Returns `true` if `host` is a link-local (`169.254.0.0/16`, `fe80::/10`) or unspecified
/// (`0.0.0.0/8`, `::`) IP literal (e.g. cloud metadata services).
pub fn is_link_local_or_unspecified_host(host: &str) -> bool {
    let clean = host.trim().trim_matches(['[', ']']);
    match clean.parse::<std::net::IpAddr>() {
        Ok(std::net::IpAddr::V4(v4)) => {
            v4.is_link_local() || v4.is_unspecified() || v4.octets()[0] == 0
        }
        Ok(std::net::IpAddr::V6(v6)) => {
            v6.is_unspecified()
                || (v6.segments()[0] & 0xffc0) == 0xfe80
                || v6.to_ipv4_mapped().is_some_and(|v4| {
                    v4.is_link_local() || v4.is_unspecified() || v4.octets()[0] == 0
                })
        }
        Err(_) => false,
    }
}

/// Returns `true` when two URLs parse cleanly and share the exact same HTTP(S)/WS(S) tuple origin
/// (`scheme`, `host`, `port`).
pub fn is_same_origin(a: &str, b: &str) -> bool {
    let Ok(ua) = url::Url::parse(a) else {
        return false;
    };
    let Ok(ub) = url::Url::parse(b) else {
        return false;
    };
    ua.origin().is_tuple() && ua.origin() == ub.origin()
}

/// Validates a server-derived or override endpoint URL (`target_url`) relative to the user-entered
/// `outer_url`:
/// - Enforces allowed schemes (`https` or `wss` when `allow_ws`; plaintext `http`/`ws` is allowed
///   ONLY when both `outer_url` is plaintext AND `target_url` is loopback, preventing `https -> http`
///   downgrades and non-loopback cleartext token transmission).
/// - Rejects loopback (`127.0.0.0/8`, `localhost`, `::1`), unspecified (`0.0.0.0/8`, `::`), and
///   link-local/metadata (`169.254.0.0/16`, `fe80::/10`) targets whenever `outer_url` is remote.
pub fn validate_derived_endpoint_url(
    outer_url: &str,
    target_url: &str,
    allow_ws: bool,
) -> Result<url::Url, String> {
    let outer = url::Url::parse(outer_url).map_err(|e| format!("invalid outer URL: {e}"))?;
    let outer_host = outer
        .host_str()
        .filter(|h| !h.is_empty())
        .ok_or_else(|| "outer URL missing host".to_string())?;
    let outer_is_loopback = is_loopback_host(outer_host);
    let outer_is_secure = matches!(outer.scheme(), "https" | "wss");

    let target =
        url::Url::parse(target_url).map_err(|e| format!("invalid derived endpoint URL: {e}"))?;
    let target_host = target
        .host_str()
        .filter(|h| !h.is_empty())
        .ok_or_else(|| "derived endpoint URL missing host".to_string())?;
    let target_is_loopback = is_loopback_host(target_host);

    if is_link_local_or_unspecified_host(target_host) {
        return Err(format!(
            "refusing link-local/unspecified derived endpoint host '{target_host}'"
        ));
    }
    if !outer_is_loopback && target_is_loopback {
        return Err(format!(
            "refusing remote-to-loopback derived endpoint host '{target_host}'"
        ));
    }

    let scheme_ok = match target.scheme() {
        "https" => true,
        "wss" => allow_ws,
        "http" => !outer_is_secure && target_is_loopback,
        "ws" => allow_ws && !outer_is_secure && target_is_loopback,
        other => {
            return Err(format!("unsupported derived endpoint scheme '{other}'"));
        }
    };
    if !scheme_ok {
        return Err(format!(
            "refusing insecure '{}' derived endpoint for outer scheme '{}'",
            target.scheme(),
            outer.scheme()
        ));
    }
    Ok(target)
}

/// Validates a room slug interpolated into a URL path segment (e.g. Jitsi breakout room slug).
pub fn is_safe_room_slug(slug: &str) -> bool {
    !slug.is_empty()
        && slug.len() <= 256
        && !slug.contains("..")
        && !slug.chars().any(|c| {
            c.is_control()
                || c.is_whitespace()
                || matches!(c, '/' | '\\' | '?' | '#' | '@' | '\'' | '"')
        })
}

/// Returns `true` when `url` carries a generic end-to-end encryption flag (`#e2ee`, `e2ee=true`,
/// `e2ee=1`, or `e2ee=on`). Protocol-specific URL flags live on `MeetingProvider::url_requests_e2ee`.
pub fn has_generic_e2ee_url_flag(url: &str) -> bool {
    let lower = url.trim().to_ascii_lowercase();
    if lower.is_empty() {
        return false;
    }
    lower.contains("#e2ee")
        || lower.contains("e2ee=true")
        || lower.contains("e2ee=1")
        || lower.contains("e2ee=on")
}

/// Extracts an inline E2EE secret if supplied in the URL fragment (`#e2ee=<secret>` or
/// `#e2ee_key=<secret>`), ignoring boolean enable flags (`true`, `1`, `on`).
pub fn extract_url_e2ee_secret(url: &str) -> Option<String> {
    let (_, frag) = url.trim().split_once('#')?;
    for part in frag.split('&') {
        if let Some((k, v)) = part.split_once('=')
            && (k.eq_ignore_ascii_case("e2ee") || k.eq_ignore_ascii_case("e2ee_key"))
        {
            let val = v.trim();
            if !val.is_empty()
                && !val.eq_ignore_ascii_case("true")
                && !val.eq_ignore_ascii_case("1")
                && !val.eq_ignore_ascii_case("on")
            {
                return Some(val.to_string());
            }
        }
    }
    None
}

/// Appends or replaces the `passcode=` query parameter on a meeting URL, trimming whitespace
/// and stripping any stale passcode/password/access_code/secret query parameters while
/// preserving any URL fragment.
pub fn append_passcode_query_param(raw_url: &str, passcode: &str) -> String {
    let clean_url = raw_url.trim();
    let trimmed = passcode.trim();
    if trimmed.is_empty() {
        return clean_url.to_string();
    }
    let (without_frag, frag) = match clean_url.split_once('#') {
        Some((before, f)) => (before, Some(f)),
        None => (clean_url, None),
    };
    let encoded: String = trimmed
        .bytes()
        .map(|b| {
            if b.is_ascii_alphanumeric() || matches!(b, b'-' | b'_' | b'.' | b'~') {
                (b as char).to_string()
            } else {
                format!("%{b:02X}")
            }
        })
        .collect();
    let rebuilt = if let Some((base, query)) = without_frag.split_once('?') {
        let mut kept: Vec<&str> = query
            .split('&')
            .filter(|kv| {
                let k = kv.split('=').next().unwrap_or("");
                !k.is_empty()
                    && !k.eq_ignore_ascii_case("passcode")
                    && !k.eq_ignore_ascii_case("password")
                    && !k.eq_ignore_ascii_case("access_code")
                    && !k.eq_ignore_ascii_case("secret")
            })
            .collect();
        let param = format!("passcode={encoded}");
        kept.push(&param);
        format!("{base}?{}", kept.join("&"))
    } else {
        format!("{without_frag}?passcode={encoded}")
    };
    match frag {
        Some(f) => format!("{rebuilt}#{f}"),
        None => rebuilt,
    }
}

/// Computes a normalized room identity key for passcode/E2EE input lifecycle.
///
/// Preserves room-identifying query parameters while stripping URL fragments and auth/passcode
/// parameters so editing whitespace or appending a passcode stays on the same room, whereas
/// switching to a different room ID clears any stale passcode/E2EE secret.
pub fn meeting_room_identity_key(raw_url: &str) -> String {
    let without_frag = raw_url.trim().split('#').next().unwrap_or("").trim();
    let (base, query_opt) = match without_frag.split_once('?') {
        Some((b, q)) => (b, Some(q)),
        None => (without_frag, None),
    };
    let norm_base = base.trim_end_matches('/').to_ascii_lowercase();
    let Some(query) = query_opt else {
        return norm_base;
    };
    let mut kept: Vec<String> = query
        .split('&')
        .filter_map(|pair| {
            let p = pair.trim();
            if p.is_empty() {
                return None;
            }
            let key = p
                .split('=')
                .next()
                .unwrap_or("")
                .trim()
                .to_ascii_lowercase();
            if matches!(
                key.as_str(),
                "passcode"
                    | "password"
                    | "access_code"
                    | "accesscode"
                    | "secret"
                    | "pin"
                    | "pwd"
                    | "key"
                    | "e2ee"
            ) {
                return None;
            }
            Some(p.to_ascii_lowercase())
        })
        .collect();
    kept.sort();
    if kept.is_empty() {
        norm_base
    } else {
        format!("{norm_base}?{}", kept.join("&"))
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn user_agent_and_accept_language_have_no_conflux_brand_leak() {
        assert!(BROWSER_USER_AGENT.contains("Chrome/136.0.0.0"));
        assert!(!BROWSER_USER_AGENT.to_ascii_lowercase().contains("conflux"));
        assert!(!BROWSER_USER_AGENT.to_ascii_lowercase().contains("reqwest"));
        assert_eq!(BROWSER_ACCEPT_LANGUAGE, "en-US,en;q=0.9");
        assert_eq!(BROWSER_ACCEPT_ENCODING, "gzip, deflate, br");
        assert!(BROWSER_SEC_CH_UA.contains("136"));
        assert!(BROWSER_ACCEPT_HTML.starts_with("text/html,"));
    }

    #[test]
    fn derive_http_origin_maps_ws_and_preserves_explicit_port() {
        assert_eq!(
            derive_http_origin("wss://meet.example.org/xmpp-websocket?room=demo").as_deref(),
            Some("https://meet.example.org")
        );
        assert_eq!(
            derive_http_origin("ws://127.0.0.1:7880/rtc?access_token=secret").as_deref(),
            Some("http://127.0.0.1:7880")
        );
        assert_eq!(
            derive_http_origin("https://bbb.example.org:8443/bigbluebutton/api/join").as_deref(),
            Some("https://bbb.example.org:8443")
        );
        assert_eq!(
            derive_http_origin("http://localhost:8008/_matrix/client/v3/sync").as_deref(),
            Some("http://localhost:8008")
        );
        assert_eq!(derive_http_origin("not-a-url"), None);
    }

    #[test]
    fn redact_url_query_strips_query_and_fragment() {
        assert_eq!(
            redact_url_query("https://meet.example.org/room?jwt=secret#config.startSilent=true"),
            "https://meet.example.org/room"
        );
        assert_eq!(
            redact_url_query("https://meet.example.org/room#fragment"),
            "https://meet.example.org/room"
        );
        assert_eq!(
            redact_url_query("https://meet.example.org/room"),
            "https://meet.example.org/room"
        );
    }

    #[test]
    fn validate_derived_endpoint_blocks_ssrf_and_downgrades() {
        // Remote HTTPS -> remote HTTPS/WSS allowed
        assert!(
            validate_derived_endpoint_url(
                "https://matrix.example.org/room",
                "https://jwt.example.org",
                false
            )
            .is_ok()
        );
        assert!(
            validate_derived_endpoint_url(
                "https://bbb.example.org/b/abc",
                "wss://sfu.example.org/livekit",
                true
            )
            .is_ok()
        );
        // Remote HTTPS -> loopback / metadata / plaintext HTTP/WS blocked
        assert!(
            validate_derived_endpoint_url(
                "https://matrix.example.org/room",
                "http://127.0.0.1:8080/sfu/get",
                false
            )
            .is_err()
        );
        assert!(
            validate_derived_endpoint_url(
                "https://matrix.example.org/room",
                "https://127.0.0.1:8443/sfu/get",
                false
            )
            .is_err()
        );
        assert!(
            validate_derived_endpoint_url(
                "https://matrix.example.org/room",
                "https://169.254.169.254/latest/meta-data/",
                false
            )
            .is_err()
        );
        assert!(
            validate_derived_endpoint_url(
                "https://bbb.example.org/b/abc",
                "ws://sfu.example.org/livekit",
                true
            )
            .is_err()
        );
        assert!(
            validate_derived_endpoint_url(
                "https://localhost:8443/b/abc",
                "http://localhost:8080/api",
                false
            )
            .is_err()
        );
        // Local loopback HTTP -> loopback HTTP/WS allowed (for local mocks & Docker Matrix)
        assert!(
            validate_derived_endpoint_url(
                "http://127.0.0.1:8008/room",
                "http://127.0.0.1:8080",
                false
            )
            .is_ok()
        );
        assert!(
            validate_derived_endpoint_url(
                "http://127.0.0.1:8008/room",
                "ws://127.0.0.1:7880",
                true
            )
            .is_ok()
        );
        assert!(is_same_origin(
            "https://bbb.example.org:8443/a",
            "https://bbb.example.org:8443/b"
        ));
        assert!(!is_same_origin(
            "https://bbb.example.org/a",
            "https://evil.example.org/a"
        ));
        assert!(is_safe_room_slug("team-alpha_1"));
        assert!(!is_safe_room_slug("../admin"));
        assert!(!is_safe_room_slug("room?jwt=evil"));
        assert!(!is_safe_room_slug("room#frag"));
    }

    #[test]
    fn generic_e2ee_passcode_and_room_identity_helpers_work() {
        assert!(has_generic_e2ee_url_flag("https://example.org/r#e2ee"));
        assert!(has_generic_e2ee_url_flag("https://example.org/r?e2ee=true"));
        assert!(!has_generic_e2ee_url_flag("https://example.org/r"));
        assert_eq!(
            extract_url_e2ee_secret("https://example.org/r#e2ee=my-secret").as_deref(),
            Some("my-secret")
        );
        assert_eq!(
            extract_url_e2ee_secret("https://example.org/r#e2ee=true"),
            None
        );
        assert_eq!(
            append_passcode_query_param("https://example.org/m?id=1&secret=old#top", "12 34"),
            "https://example.org/m?id=1&passcode=12%2034#top"
        );
        assert_eq!(
            meeting_room_identity_key("https://example.org/m?id=1&passcode=999#frag"),
            meeting_room_identity_key("https://example.org/m?id=1")
        );
        assert_ne!(
            meeting_room_identity_key("https://example.org/m?id=1"),
            meeting_room_identity_key("https://example.org/m?id=2")
        );
    }

    #[test]
    fn redact_url_secrets_strips_userinfo_on_unparseable_urls() {
        let raw = "https://alice:supersecret99@bad host:99999/room?token=tok123#e2ee=key456";
        let redacted = redact_url_secrets(raw);
        assert!(
            !redacted.contains("supersecret99"),
            "userinfo password leaked in unparseable URL: {redacted}"
        );
        assert!(!redacted.contains("tok123"));
        assert!(!redacted.contains("key456"));
    }

    #[test]
    fn derive_http_origin_rejects_unknown_and_unsafe_schemes() {
        assert_eq!(
            derive_http_origin("javascript://evil.example/%0aalert(1)"),
            None
        );
        assert_eq!(derive_http_origin("file://localhost/etc/passwd"), None);
        assert_eq!(derive_http_origin("ftp://files.example.org/pub"), None);
        assert_eq!(derive_http_origin("data:text/html,hi"), None);
    }
}
