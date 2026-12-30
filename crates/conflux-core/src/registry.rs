//! Protocol provider registry, URL normalization, host-key extraction, and SDP redaction.

use crate::protocol::{CoreError, CoreResult, MeetingBackend, MeetingProvider, redact_url_secrets};

/// Registry of all compiled-in conferencing protocol providers.
pub struct ProtocolRegistry {
    providers: Vec<Box<dyn MeetingProvider>>,
}

impl Default for ProtocolRegistry {
    fn default() -> Self {
        Self::new()
    }
}

impl ProtocolRegistry {
    pub fn new() -> Self {
        Self {
            providers: Vec::new(),
        }
    }

    pub fn register(&mut self, provider: Box<dyn MeetingProvider>) {
        self.providers.push(provider);
    }

    pub fn providers(&self) -> &[Box<dyn MeetingProvider>] {
        &self.providers
    }

    /// Selects the highest-confidence provider matching `url`.
    pub fn detect(&self, url: &str) -> Option<&dyn MeetingProvider> {
        self.providers
            .iter()
            .filter_map(|p| {
                let score = p.matches_url(url);
                (score > 0).then_some((score, p.as_ref()))
            })
            .max_by_key(|(score, _)| *score)
            .map(|(_, p)| p)
    }

    pub fn create_backend_for_url(&self, url: &str) -> CoreResult<Box<dyn MeetingBackend>> {
        let provider = self
            .detect(url)
            .ok_or_else(|| CoreError::UnsupportedUrl(redact_url_secrets(url)))?;
        provider.create_backend()
    }

    /// Normalizes a user-typed meeting link before protocol detection or joining, preserving
    /// any custom scheme owned by a registered provider and prepending `https://` (or `http://`
    /// for loopback hosts) when the scheme was omitted.
    pub fn normalize_url(&self, raw: &str) -> String {
        let trimmed = raw.trim();
        if trimmed.is_empty() {
            return String::new();
        }
        if trimmed.contains("://") || self.providers.iter().any(|p| p.owns_custom_scheme(trimmed)) {
            return trimmed.to_string();
        }
        let host_part = trimmed
            .split(['/', '?', '#'])
            .next()
            .unwrap_or("")
            .to_ascii_lowercase();
        let is_loopback = host_part == "localhost"
            || host_part.starts_with("localhost:")
            || host_part == "127.0.0.1"
            || host_part.starts_with("127.0.0.1:")
            || host_part.starts_with("[::1]");
        if is_loopback {
            format!("http://{trimmed}")
        } else if host_part.contains('.') && !trimmed.contains(' ') {
            format!("https://{trimmed}")
        } else {
            trimmed.to_string()
        }
    }

    /// Extracts a normalized installation host key (lowercased `host[:port]` with `:80`/`:443`
    /// stripped), asking registered providers to unwrap any custom launcher URI first.
    pub fn extract_host_key(&self, raw_url: &str) -> Option<String> {
        let trimmed = raw_url.trim();
        if trimmed.is_empty() {
            return None;
        }
        let unwrapped = self
            .providers
            .iter()
            .find_map(|p| p.unwrap_url_for_host_key(trimmed));
        let s = unwrapped.as_deref().unwrap_or(trimmed).trim();
        let after_scheme = if let Some((_, rest)) = s.split_once("://") {
            rest
        } else if !s.contains(' ') {
            let host_part = s.split(['/', '?', '#']).next().unwrap_or("");
            let lower_hp = host_part.to_ascii_lowercase();
            if host_part.contains('.')
                || lower_hp == "localhost"
                || lower_hp.starts_with("localhost:")
                || lower_hp.starts_with("[::1]")
            {
                s
            } else {
                return None;
            }
        } else {
            return None;
        };
        let authority = after_scheme.split(['/', '?', '#']).next().unwrap_or("");
        let host_port = authority.rsplit('@').next().unwrap_or("").trim();
        if host_port.is_empty() {
            return None;
        }
        let lower = host_port.to_ascii_lowercase();
        let normalized = lower
            .strip_suffix(":443")
            .or_else(|| lower.strip_suffix(":80"))
            .unwrap_or(&lower);
        if normalized.is_empty() || normalized.contains(' ') {
            None
        } else {
            Some(normalized.to_string())
        }
    }

    /// Asks the matching registered provider (if any) whether `raw_url` embeds an authoritative
    /// signed user display name (so UIs can pre-fill the name field without knowing protocol
    /// query parameter formats).
    pub fn extract_signed_display_name(&self, raw_url: &str) -> Option<String> {
        if let Some(p) = self.detect(raw_url)
            && let Some(name) = p.extract_signed_display_name(raw_url)
        {
            return Some(name);
        }
        self.providers
            .iter()
            .find_map(|p| p.extract_signed_display_name(raw_url))
    }

    /// Returns `true` when `raw_url` signals E2EE should be enabled (asking the matching provider
    /// first, then falling back to generic `#e2ee` / `e2ee=true` flags).
    pub fn url_requests_e2ee(&self, raw_url: &str) -> bool {
        if let Some(p) = self.detect(raw_url) {
            return p.url_requests_e2ee(raw_url);
        }
        conflux_common::has_generic_e2ee_url_flag(raw_url)
            || self.providers.iter().any(|p| p.url_requests_e2ee(raw_url))
    }

    /// Applies a user-entered room passcode to `raw_url` using the matching provider's rules
    /// (defaulting to the standard `?passcode=` query parameter).
    pub fn apply_passcode_to_url(&self, raw_url: &str, passcode: &str) -> String {
        if let Some(p) = self.detect(raw_url) {
            p.apply_passcode_to_url(raw_url, passcode)
        } else {
            conflux_common::append_passcode_query_param(raw_url, passcode)
        }
    }

    /// Returns `true` when an error or denial reason string indicates the server requires a
    /// meeting passcode / access code / PIN (combining generic passcode markers with each
    /// registered provider's protocol-specific error codes).
    pub fn error_requests_passcode(&self, err: &str) -> bool {
        let lower = err.to_ascii_lowercase();
        if lower.contains("access token") || lower.contains("jwt") || lower.contains("guest access")
        {
            return false;
        }
        lower.contains("passcode")
            || lower.contains("pin required")
            || self
                .providers
                .iter()
                .any(|p| p.error_requests_passcode(err))
    }
}

/// Redacts SDES-SRTP master keys (`a=crypto:`), ICE passwords (`a=ice-pwd:`), and DTLS
/// passphrases from an SDP blob before writing it to logs or CLI diagnostics.
pub fn redact_sdp(sdp: &str) -> String {
    sdp.lines()
        .map(|line| {
            if line.starts_with("a=ice-pwd:") {
                "a=ice-pwd:[REDACTED]"
            } else if line.starts_with("a=crypto:") {
                "a=crypto:[REDACTED]"
            } else {
                line
            }
        })
        .collect::<Vec<_>>()
        .join("\n")
}
