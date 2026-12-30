use super::*;
use rand::RngCore;

/// Authentication scheme discriminator for an active UCWA 2.0 session.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default, Serialize, Deserialize)]
pub enum UcwaAuthScheme {
    /// Standard OAuth 2.0 Bearer token (`/ucwa/oauth/v1/applications`).
    /// Note: real SfB 2019 `/WebTicket/oauthtoken` returns Bearer tokens whose string value
    /// ALSO begins with `cwt=`, so this scheme MUST be tracked explicitly — never sniffed!
    #[default]
    Bearer,
    /// Compressed Web Ticket (`X-MS-WebTicket: cwt=...` + `X-MS-Namespace: internal`)
    /// obtained via SOAP 1.1 WS-Trust `/WebTicket/WebTicketService.svc/Anon` for `/ucwa/v1/applications`.
    WebTicket,
}

/// UCWA 2.0 authentication credential attached to outbound requests.
#[derive(Clone, PartialEq, Eq)]
pub enum UcwaAuth {
    Bearer(String),
    WebTicket(String),
}

impl std::fmt::Debug for UcwaAuth {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            Self::Bearer(_) => f.write_str("UcwaAuth::Bearer([REDACTED])"),
            Self::WebTicket(_) => f.write_str("UcwaAuth::WebTicket([REDACTED])"),
        }
    }
}

impl UcwaAuth {
    /// Constructs a [`UcwaAuth`] from an explicit scheme and credential string.
    pub fn new(scheme: UcwaAuthScheme, token: impl Into<String>) -> Self {
        match scheme {
            UcwaAuthScheme::Bearer => Self::Bearer(token.into()),
            UcwaAuthScheme::WebTicket => Self::WebTicket(token.into()),
        }
    }

    pub fn scheme(&self) -> UcwaAuthScheme {
        match self {
            Self::Bearer(_) => UcwaAuthScheme::Bearer,
            Self::WebTicket(_) => UcwaAuthScheme::WebTicket,
        }
    }

    /// Attaches the appropriate UCWA authentication header(s) to an outbound request.
    ///
    /// Both OAuth Bearer and SOAP WebTicket send `X-MS-Namespace: internal`, matching the
    /// official SfB Web App and unlocking `applicationSharing` (`addScreenSharing`) policies
    /// on default SfB Server 2019/SE front-ends.
    pub fn apply(&self, req: reqwest::RequestBuilder) -> reqwest::RequestBuilder {
        match self {
            Self::Bearer(tok) => req.bearer_auth(tok).header("X-MS-Namespace", "internal"),
            Self::WebTicket(cwt) => req
                .header("X-MS-WebTicket", cwt)
                .header("X-MS-Namespace", "internal"),
        }
    }
}

/// Enforces HTTPS for non-loopback URLs before transmitting credentials or tokens.
pub(crate) fn ensure_https_or_loopback(raw_url: &str, context: &str) -> Result<Url> {
    let parsed =
        Url::parse(raw_url).map_err(|e| SfbError::Ucwa(format!("invalid {context} URL: {e}")))?;
    let host = parsed
        .host_str()
        .filter(|h| !h.is_empty())
        .ok_or_else(|| SfbError::Ucwa(format!("{context} URL missing host")))?;
    if conflux_common::is_link_local_or_unspecified_host(host) {
        return Err(SfbError::Ucwa(format!(
            "refusing link-local/unspecified {context} endpoint"
        )));
    }
    let is_loopback = conflux_common::is_loopback_host(host);
    if parsed.scheme() != "https" && !is_loopback {
        return Err(SfbError::Ucwa(format!(
            "refusing to transmit credentials over non-HTTPS {context} endpoint"
        )));
    }
    Ok(parsed)
}

/// Derives the non-OAuth `/ucwa/v1/applications` URL for SOAP WebTicket fallback.
///
/// Prefers the server-advertised `<ucwa-ext-url>` / `<ucwa-url>` when present (normalizing
/// `/ucwa/oauth/v1/applications` -> `/ucwa/v1/applications` and refusing `https -> http`
/// downgrades relative to `ucwa_public_url`).
pub fn derive_ucwa_v1_url(
    ucwa_ext_url: Option<&str>,
    ucwa_public_url: &str,
    meeting_origin: &str,
) -> String {
    let public_is_https = ucwa_public_url.starts_with("https://");
    if let Some(ext) = ucwa_ext_url.map(str::trim).filter(|s| !s.is_empty()) {
        let normalized = ext.replace("/ucwa/oauth/v1/applications", "/ucwa/v1/applications");
        if !(public_is_https && normalized.starts_with("http://")) {
            return normalized;
        }
    }
    if ucwa_public_url.contains("/ucwa/oauth/v1/applications") {
        return ucwa_public_url.replace("/ucwa/oauth/v1/applications", "/ucwa/v1/applications");
    }
    if let Ok(parsed) = Url::parse(ucwa_public_url) {
        return format!(
            "{}/ucwa/v1/applications",
            parsed.origin().ascii_serialization()
        );
    }
    format!(
        "{}/ucwa/v1/applications",
        meeting_origin.trim_end_matches('/')
    )
}

/// Derives the same-origin anonymous SOAP WebTicket endpoint
/// (`{origin}/WebTicket/WebTicketService.svc/Anon`) from a UCWA v1 URL.
pub fn derive_webticket_anon_url(ucwa_v1_url: &str) -> Result<String> {
    let parsed = ensure_https_or_loopback(ucwa_v1_url, "UCWA v1")?;
    Ok(format!(
        "{}/WebTicket/WebTicketService.svc/Anon",
        parsed.origin().ascii_serialization()
    ))
}

fn xml_escape_text(s: &str) -> String {
    s.replace('&', "&amp;")
        .replace('<', "&lt;")
        .replace('>', "&gt;")
        .replace('"', "&quot;")
        .replace('\'', "&apos;")
}

/// Builds the SOAP 1.1 WS-Trust `RST/Issue` request envelope for Skype for Business Server 2019
/// anonymous Compressed Web Ticket (`user-cwt-1`) issuance, matching the official SfB mobile client.
pub fn build_anon_webticket_soap(
    applies_to_ucwa_url: &str,
    conference_uri: &str,
    conference_key: Option<&str>,
    entropy_b64: &str,
) -> String {
    let user_b64 = B64.encode(conference_uri.as_bytes());
    let pass_b64 = B64.encode(conference_key.unwrap_or("").as_bytes());
    let applies_to = xml_escape_text(applies_to_ucwa_url);
    let entropy_escaped = xml_escape_text(entropy_b64.trim());
    let token_id = Uuid::new_v4();
    let context_id = Uuid::new_v4();

    format!(
        concat!(
            r#"<s:Envelope xmlns:s="http://schemas.xmlsoap.org/soap/envelope/">"#,
            r#"<s:Header>"#,
            r#"<Security s:mustUnderstand="1" "#,
            r#"xmlns:u="http://docs.oasis-open.org/wss/2004/01/oasis-200401-wss-wssecurity-utility-1.0.xsd" "#,
            r#"xmlns="http://docs.oasis-open.org/wss/2004/01/oasis-200401-wss-wssecurity-secext-1.0.xsd">"#,
            r#"<UsernameToken u:Id="{token_id}">"#,
            r#"<Username>{user_b64}</Username>"#,
            r#"<Password Type="http://docs.oasis-open.org/wss/2004/01/oasis-200401-wss-username-token-profile-1.0#PasswordText">{pass_b64}</Password>"#,
            r#"</UsernameToken>"#,
            r#"</Security>"#,
            r#"</s:Header>"#,
            r#"<s:Body>"#,
            r#"<RequestSecurityToken xmlns:xsi="http://www.w3.org/2001/XMLSchema-instance" "#,
            r#"xmlns:xsd="http://www.w3.org/2001/XMLSchema" Context="{context_id}" "#,
            r#"xmlns="http://docs.oasis-open.org/ws-sx/ws-trust/200512">"#,
            r#"<TokenType>urn:component:Microsoft.Rtc.WebAuthentication.2010:user-cwt-1</TokenType>"#,
            r#"<RequestType>http://schemas.xmlsoap.org/ws/2005/02/trust/Issue</RequestType>"#,
            r#"<AppliesTo xmlns="http://schemas.xmlsoap.org/ws/2004/09/policy">"#,
            r#"<EndpointReference xmlns="http://www.w3.org/2005/08/addressing">"#,
            r#"<Address>{applies_to}</Address>"#,
            r#"</EndpointReference>"#,
            r#"</AppliesTo>"#,
            r#"<Entropy><BinarySecret>{entropy_escaped}</BinarySecret></Entropy>"#,
            r#"<KeyType>http://docs.oasis-open.org/ws-sx/ws-trust/200512/SymmetricKey</KeyType>"#,
            r#"</RequestSecurityToken>"#,
            r#"</s:Body>"#,
            r#"</s:Envelope>"#
        ),
        token_id = token_id,
        user_b64 = user_b64,
        pass_b64 = pass_b64,
        context_id = context_id,
        applies_to = applies_to,
        entropy_escaped = entropy_escaped,
    )
}

fn strip_ascii_whitespace(s: &str) -> String {
    s.chars().filter(|c| !c.is_ascii_whitespace()).collect()
}

/// Parses a Skype for Business SOAP 1.1 `RequestSecurityTokenResponse` and extracts the
/// Compressed Web Ticket (`cwt=...`) and lifetime in seconds.
///
/// Scopes token extraction to `<RequestedSecurityToken>` (falling back to `<Body>`) and lifetime
/// extraction to `<Lifetime>` so `<s:Header>` X.509 signing tokens or 5-minute WCF message
/// timestamps are never misread.
pub fn parse_anon_webticket_response(xml: &str) -> Result<(String, u64)> {
    static FAULT_RE: OnceLock<Regex> = OnceLock::new();
    static RST_RE: OnceLock<Regex> = OnceLock::new();
    static BODY_RE: OnceLock<Regex> = OnceLock::new();
    static LIFETIME_RE: OnceLock<Regex> = OnceLock::new();
    static USER_TOKEN_RE: OnceLock<Regex> = OnceLock::new();
    static BST_RE: OnceLock<Regex> = OnceLock::new();
    static CREATED_RE: OnceLock<Regex> = OnceLock::new();
    static EXPIRES_RE: OnceLock<Regex> = OnceLock::new();

    // Surface SOAP Fault reason cleanly when server rejects the anonymous RST/Issue.
    let fault_re = FAULT_RE.get_or_init(|| {
        Regex::new(r"(?s)<(?:[A-Za-z0-9_-]+:)?(?:faultstring|Reason)[^>]*>([^<]+)</").unwrap()
    });
    if xml.contains("Fault>")
        && let Some(reason) = fault_re
            .captures(xml)
            .and_then(|c| c.get(1))
            .map(|m| m.as_str().trim())
            .filter(|s| !s.is_empty())
    {
        return Err(SfbError::Ucwa(format!(
            "WebTicket /Anon returned SOAP Fault: {}",
            truncate_error_excerpt(reason)
        )));
    }

    let rst_re = RST_RE.get_or_init(|| {
        Regex::new(r"(?s)<(?:[A-Za-z0-9_-]+:)?RequestedSecurityToken\b[^>]*>(.*?)</(?:[A-Za-z0-9_-]+:)?RequestedSecurityToken>").unwrap()
    });
    let body_re = BODY_RE.get_or_init(|| {
        Regex::new(r"(?s)<(?:[A-Za-z0-9_-]+:)?Body\b[^>]*>(.*?)</(?:[A-Za-z0-9_-]+:)?Body>")
            .unwrap()
    });
    let token_scope = rst_re
        .captures(xml)
        .and_then(|c| c.get(1))
        .or_else(|| body_re.captures(xml).and_then(|c| c.get(1)))
        .map(|m| m.as_str())
        .unwrap_or(xml);

    let ut_re = USER_TOKEN_RE.get_or_init(|| {
        Regex::new(r"(?s)<(?:[A-Za-z0-9_-]+:)?UserToken\b[^>]*>([^<]+)</").unwrap()
    });
    let bst_re = BST_RE.get_or_init(|| {
        Regex::new(r"(?s)<(?:[A-Za-z0-9_-]+:)?BinarySecurityToken\b[^>]*>([^<]+)</").unwrap()
    });

    let raw_ticket = ut_re
        .captures(token_scope)
        .and_then(|c| c.get(1))
        .map(|m| strip_ascii_whitespace(m.as_str()))
        .or_else(|| {
            bst_re
                .captures(token_scope)
                .and_then(|c| c.get(1))
                .map(|m| {
                    let compact = strip_ascii_whitespace(m.as_str());
                    B64.decode(&compact)
                        .ok()
                        .and_then(|bytes| String::from_utf8(bytes).ok())
                        .map(|s| strip_ascii_whitespace(&s))
                        .filter(|s| s.get(..4).is_some_and(|p| p.eq_ignore_ascii_case("cwt=")))
                        .unwrap_or(compact)
                })
        })
        .filter(|s| !s.is_empty())
        .ok_or_else(|| {
            SfbError::Ucwa(
                "WebTicket /Anon SOAP response did not contain a UserToken or BinarySecurityToken"
                    .into(),
            )
        })?;

    let cwt = if raw_ticket
        .get(..4)
        .is_some_and(|p| p.eq_ignore_ascii_case("cwt="))
    {
        format!("cwt={}", &raw_ticket[4..])
    } else {
        format!("cwt={raw_ticket}")
    };

    let lifetime_re = LIFETIME_RE.get_or_init(|| {
        Regex::new(r"(?s)<(?:[A-Za-z0-9_-]+:)?Lifetime\b[^>]*>(.*?)</(?:[A-Za-z0-9_-]+:)?Lifetime>")
            .unwrap()
    });
    let lifetime_scope = lifetime_re
        .captures(xml)
        .and_then(|c| c.get(1))
        .map(|m| m.as_str())
        .unwrap_or(token_scope);

    let created_re = CREATED_RE.get_or_init(|| {
        Regex::new(r"<(?:[A-Za-z0-9_-]+:)?Created(?:\s+[^>]*)?>([^<]+)</").unwrap()
    });
    let expires_re = EXPIRES_RE.get_or_init(|| {
        Regex::new(r"<(?:[A-Za-z0-9_-]+:)?Expires(?:\s+[^>]*)?>([^<]+)</").unwrap()
    });

    let expires_in = created_re
        .captures(lifetime_scope)
        .and_then(|c| c.get(1))
        .and_then(|m| m.as_str().trim().parse::<jiff::Timestamp>().ok())
        .zip(
            expires_re
                .captures(lifetime_scope)
                .and_then(|c| c.get(1))
                .and_then(|m| m.as_str().trim().parse::<jiff::Timestamp>().ok()),
        )
        .and_then(|(created, expires)| {
            let secs = expires.duration_since(created).as_secs();
            (secs >= 60).then_some(secs as u64)
        })
        .unwrap_or(3600);

    Ok((cwt, expires_in))
}

impl UcwaClient {
    /// Requests an anonymous Compressed Web Ticket (`X-MS-WebTicket: cwt=...`) from
    /// `/WebTicket/WebTicketService.svc/Anon` via SOAP 1.1 WS-Trust `RST/Issue`.
    ///
    /// Used as an automatic fallback when hardened enterprise reverse proxies disable
    /// `/ucwa/oauth/*` externally while exposing `/ucwa/v1/applications` and `/WebTicket/*`.
    pub async fn request_anonymous_webticket(
        &self,
        webticket_url: &str,
        applies_to_ucwa_url: &str,
        conference_uri: &str,
        conference_key: Option<&str>,
    ) -> Result<AnonymousTokenResponse> {
        let parsed = ensure_https_or_loopback(webticket_url, "WebTicket")?;

        let mut entropy = [0u8; 32];
        rand::rng().fill_bytes(&mut entropy);
        let entropy_b64 = B64.encode(entropy);

        let soap_xml = build_anon_webticket_soap(
            applies_to_ucwa_url,
            conference_uri,
            conference_key,
            &entropy_b64,
        );

        let resp = self
            .http
            .post(parsed)
            .header(reqwest::header::ACCEPT, "text/xml, application/soap+xml")
            .header(reqwest::header::CONTENT_TYPE, "text/xml; charset=utf-8")
            .header(
                "SOAPAction",
                "\"http://docs.oasis-open.org/ws-sx/ws-trust/200512/RST/Issue\"",
            )
            .timeout(std::time::Duration::from_secs(20))
            .body(soap_xml)
            .send()
            .await?;

        let status = resp.status();
        let body = read_response_text_limited(resp, MAX_UCWA_BODY_BYTES).await?;
        if !status.is_success() {
            return Err(SfbError::Ucwa(format!(
                "anonymous WebTicket request to {} failed ({status}): {}",
                conflux_common::redact_url_secrets(webticket_url),
                truncate_error_excerpt(&body)
            )));
        }

        let (cwt, expires_in) = parse_anon_webticket_response(&body)?;
        Ok(AnonymousTokenResponse {
            access_token: cwt,
            expires_in,
            token_type: Some("WebTicket".into()),
            ms_rtc_identity: None,
        })
    }
}
