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

/// Standard desktop Windows Chrome User-Agent for browser-based protocols that require a Windows
/// Chrome UA string (such as Skype for Business Server 2019 Join Launcher & ReachClient metadata).
pub const BROWSER_USER_AGENT_WINDOWS: &str = "Mozilla/5.0 (Windows NT 10.0; Win64; x64) AppleWebKit/537.36 (KHTML, like Gecko) Chrome/136.0.0.0 Safari/537.36";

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

fn percent_decode_iterative(raw: &str) -> String {
    let mut cur = raw.to_string();
    for _ in 0..3 {
        let next = percent_decode_component(&cur);
        if next == cur {
            break;
        }
        cur = next;
    }
    cur
}

fn percent_encode_query_value(raw: &str) -> String {
    let mut out = String::with_capacity(raw.len());
    for b in raw.bytes() {
        if b.is_ascii_alphanumeric() || matches!(b, b'-' | b'_' | b'.' | b'~') {
            out.push(b as char);
        } else {
            use std::fmt::Write as _;
            let _ = write!(out, "%{b:02X}");
        }
    }
    out
}

fn redact_fragment_secrets(frag: &str, depth: u8) -> String {
    let (prefix, qs) = if let Some((p, q)) = frag.split_once('?')
        && !p.contains('=')
    {
        (Some(p), q)
    } else if frag.contains('=') {
        (None, frag)
    } else {
        return frag.to_string();
    };
    let parts: Vec<String> = qs
        .split('&')
        .map(|pair| {
            if let Some((k, v)) = pair.split_once('=') {
                let decoded_k = percent_decode_iterative(k);
                if is_sensitive_url_key(&decoded_k) {
                    return format!("{k}=[REDACTED]");
                }
                if depth < 2 && decoded_k.eq_ignore_ascii_case("url") {
                    let decoded_v = percent_decode_component(v);
                    let redacted_nested = redact_url_secrets_inner(&decoded_v, depth + 1);
                    if redacted_nested != decoded_v {
                        return format!("{k}={}", percent_encode_query_value(&redacted_nested));
                    }
                }
            }
            pair.to_string()
        })
        .collect();
    match prefix {
        Some(p) => format!("{p}?{}", parts.join("&")),
        None => parts.join("&"),
    }
}

fn redact_url_secrets_inner(raw: &str, depth: u8) -> String {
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
            let decoded_k = percent_decode_iterative(&k);
            if is_sensitive_url_key(&decoded_k) {
                (k.into_owned(), "[REDACTED]".to_string())
            } else if depth < 2 && decoded_k.eq_ignore_ascii_case("url") {
                let redacted_nested = redact_url_secrets_inner(&v, depth + 1);
                (k.into_owned(), redacted_nested)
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
    if let Some(frag) = parsed.fragment().map(|f| redact_fragment_secrets(f, depth)) {
        parsed.set_fragment(Some(&frag));
    }
    parsed.to_string()
}

/// Redacts sensitive query parameters, URL userinfo passwords, and fragment secrets from any
/// meeting URL before storing in probe reports, diagnostics, logs, or errors (replacing values
/// with `[REDACTED]` and recursing into nested `url=` query values).
pub fn redact_url_secrets(raw: &str) -> String {
    redact_url_secrets_inner(raw, 0)
}

fn filter_query_pairs_strip(qs: &str, depth: u8) -> Vec<String> {
    qs.split('&')
        .filter_map(|pair| {
            let (raw_key, raw_val) = match pair.split_once('=') {
                Some((k, v)) => (k, Some(v)),
                None => (pair, None),
            };
            let decoded_key = percent_decode_iterative(raw_key);
            if is_sensitive_url_key(&decoded_key) {
                return None;
            }
            if depth < 2
                && decoded_key.eq_ignore_ascii_case("url")
                && let Some(val) = raw_val
            {
                let decoded_val = percent_decode_component(val);
                let stripped_nested = strip_url_secrets_inner(&decoded_val, depth + 1);
                if stripped_nested != decoded_val {
                    return Some(format!(
                        "{raw_key}={}",
                        percent_encode_query_value(&stripped_nested)
                    ));
                }
            }
            Some(pair.to_string())
        })
        .collect()
}

fn strip_url_secrets_inner(raw: &str, depth: u8) -> String {
    let trimmed = raw.trim();
    if trimmed.is_empty() {
        return String::new();
    }
    let (without_frag, fragment) = match trimmed.split_once('#') {
        Some((b, f)) => (b, Some(f)),
        None => (trimmed, None),
    };
    let (base_raw, query) = match without_frag.split_once('?') {
        Some((b, q)) => (b, Some(q)),
        None => (without_frag, None),
    };
    // Strip userinfo password if present (`scheme://user:pass@host/path` -> `scheme://user@host/path`)
    let base = if let Some((scheme, rest)) = base_raw.split_once("://") {
        let auth_end = rest.find('/').unwrap_or(rest.len());
        let (auth, path) = rest.split_at(auth_end);
        if let Some((userinfo, host)) = auth.rsplit_once('@')
            && let Some((user, _pass)) = userinfo.split_once(':')
        {
            format!("{scheme}://{user}@{host}{path}")
        } else {
            base_raw.to_string()
        }
    } else {
        base_raw.to_string()
    };

    let mut out = base;
    if let Some(q) = query {
        let kept = filter_query_pairs_strip(q, depth);
        if !kept.is_empty() {
            out.push('?');
            out.push_str(&kept.join("&"));
        }
    }
    if let Some(frag) = fragment {
        let cleaned_frag = if let Some((prefix, qs)) = frag.split_once('?')
            && !prefix.contains('=')
        {
            let kept = filter_query_pairs_strip(qs, depth);
            if kept.is_empty() {
                prefix.to_string()
            } else {
                format!("{prefix}?{}", kept.join("&"))
            }
        } else if frag.contains('=') {
            filter_query_pairs_strip(frag, depth).join("&")
        } else {
            frag.to_string()
        };
        if !cleaned_frag.is_empty() {
            out.push('#');
            out.push_str(&cleaned_frag);
        }
    }
    out
}

/// Strips sensitive query/fragment parameters and userinfo passwords completely (preserving
/// `user@host` usernames and recursing into nested `url=` values) for persisted config and
/// one-click rejoin URLs.
pub fn strip_url_secrets(raw: &str) -> String {
    strip_url_secrets_inner(raw, 0)
}

/// Redacts secrets from a URL for error messages, additionally replacing any userinfo
/// (`user@host` or `user:pass@host`) with `[REDACTED]@host`.
pub fn redact_url_for_error(raw: &str) -> String {
    let base = redact_url_secrets(raw);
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

fn redact_continuation_token(core: &str) -> String {
    let (without_frag, frag_opt) = match core.split_once('#') {
        Some((b, f)) => (b, Some(f)),
        None => (core, None),
    };
    let (path_raw, query_opt) = match without_frag.split_once('?') {
        Some((p, q)) => (p, Some(q)),
        None => (without_frag, None),
    };
    let path_clean = if let Some((auth, tail)) = path_raw
        .find('/')
        .map_or((path_raw, ""), |i| path_raw.split_at(i))
        .into()
        && let Some((_, host)) = auth.rsplit_once('@')
    {
        format!("[REDACTED]@{host}{tail}")
    } else {
        path_raw.to_string()
    };
    let mut out = path_clean;
    if let Some(q) = query_opt {
        out.push('?');
        out.push_str(&redact_fragment_secrets(q, 0));
    }
    if let Some(f) = frag_opt {
        out.push('#');
        out.push_str(&redact_fragment_secrets(f, 0));
    }
    out
}

/// Redacts embedded URL tokens inside multi-word error or log messages without truncating
/// trailing non-URL text.
pub fn redact_embedded_url_secrets(msg: &str) -> String {
    let mut pending_url_continuation = false;
    msg.split_whitespace()
        .map(|tok| {
            let after_lead = tok.trim_start_matches(['\'', '"', '(', '<', '[']);
            let lead = &tok[..tok.len() - after_lead.len()];
            let core =
                after_lead.trim_end_matches(['\'', '"', ',', ';', '.', ')', '>', ']', ':', '!']);
            let trail = &after_lead[core.len()..];
            let lower = core.to_ascii_lowercase();
            if core.contains("://") || lower.starts_with("lync15:") || lower.starts_with("lync15s:")
            {
                let redacted = redact_url_for_error(core);
                pending_url_continuation = core
                    .split_once("://")
                    .is_some_and(|(_, after)| !after.contains(['/', '?', '#']));
                format!("{lead}{redacted}{trail}")
            } else if pending_url_continuation
                && (core.contains(['/', '?', '#']) || core.contains('='))
            {
                let redacted = redact_continuation_token(core);
                pending_url_continuation = !core.contains(['?', '#']) && trail.is_empty();
                format!("{lead}{redacted}{trail}")
            } else {
                pending_url_continuation = false;
                tok.to_string()
            }
        })
        .collect::<Vec<_>>()
        .join(" ")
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
mod tests;
