//! Tiny shared pure-Rust primitives used across Conflux protocol crates.
//!
//! Keep this crate strictly minimal (standard library + `url` only) so every protocol crate can
//! depend on it without pulling in HTTP/WebSocket runtimes, media stacks, or UI toolkits.

/// Standard desktop Linux Chrome User-Agent shared across HTTP and WebSocket protocol clients so
/// server logs and proxies see consistent, modern browser headers with no custom client tokens.
pub const BROWSER_USER_AGENT: &str = "Mozilla/5.0 (X11; Linux x86_64) AppleWebKit/537.36 (KHTML, like Gecko) Chrome/136.0.0.0 Safari/537.36";

/// Standard `Accept-Language` header matching a desktop English Chromium client.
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

/// Derives the HTTP(S) `Origin` header value (`scheme://host[:port]`) from an HTTP(S) or WS(S) URL.
///
/// Maps `wss` → `https` and `ws` → `http`, preserves explicit non-default ports, and returns
/// `None` if `raw_url` cannot be parsed or has no host.
pub fn derive_http_origin(raw_url: &str) -> Option<String> {
    let parsed = url::Url::parse(raw_url).ok()?;
    let host = parsed.host_str()?;
    let http_scheme = match parsed.scheme() {
        "wss" | "https" => "https",
        "ws" | "http" => "http",
        other => other,
    };
    match parsed.port() {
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
}
