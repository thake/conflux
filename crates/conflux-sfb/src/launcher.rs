use crate::error::{Result, SfbError};
use crate::meeting_url::MeetingUrl;
use regex::Regex;
use reqwest::Client;
use serde::{Deserialize, Serialize};
use std::sync::OnceLock;

/// Windows Chrome User-Agent so SfB Server 2019 serves the full Join Launcher & ReachClient metadata.
pub const WINDOWS_BROWSER_UA: &str = "Mozilla/5.0 (Windows NT 10.0; Win64; x64) AppleWebKit/537.36 (KHTML, like Gecko) Chrome/136.0.0.0 Safari/537.36";

/// Parsed metadata from a Skype for Business Server Join Launcher HTML page.
#[derive(Clone, Serialize, Deserialize)]
pub struct JoinLauncherInfo {
    pub requested_url: String,
    pub http_status: u16,
    pub server_fqdn: Option<String>,
    pub correlation_id: Option<String>,
    pub server_build: Option<String>,
    pub product_name: Option<String>,
    pub valid_meeting: bool,
    pub reach_url: Option<String>,
    pub is_lwa_enabled: bool,
    pub is_on_prem: Option<bool>,
    pub error_code: Option<String>,
    pub diag_info: Option<String>,
    pub conference_uri: Option<String>,
    pub conference_key: Option<String>,
    pub ucwa_public_url: Option<String>,
    pub ucwa_ext_url: Option<String>,
    pub raw_launch_xml: Option<String>,
}

impl std::fmt::Debug for JoinLauncherInfo {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("JoinLauncherInfo")
            .field("requested_url", &self.requested_url)
            .field("http_status", &self.http_status)
            .field("server_fqdn", &self.server_fqdn)
            .field("server_build", &self.server_build)
            .field("valid_meeting", &self.valid_meeting)
            .field("is_lwa_enabled", &self.is_lwa_enabled)
            .field("conference_uri", &self.conference_uri)
            .field(
                "conference_key",
                &self.conference_key.as_ref().map(|_| "[REDACTED]"),
            )
            .field("ucwa_public_url", &self.ucwa_public_url)
            .field(
                "raw_launch_xml",
                &self.raw_launch_xml.as_ref().map(|_| "[REDACTED]"),
            )
            .finish()
    }
}

/// Fetch and parse the SfB Server Join Launcher page for a meeting URL.
pub async fn fetch_join_launcher(
    client: &Client,
    meeting: &MeetingUrl,
) -> Result<JoinLauncherInfo> {
    let url = meeting.launcher_url();
    let resp = client
        .get(&url)
        .header(reqwest::header::USER_AGENT, WINDOWS_BROWSER_UA)
        .header(reqwest::header::ACCEPT, conflux_common::BROWSER_ACCEPT_HTML)
        .header(
            reqwest::header::ACCEPT_LANGUAGE,
            conflux_common::BROWSER_ACCEPT_LANGUAGE,
        )
        .header(
            reqwest::header::ACCEPT_ENCODING,
            conflux_common::BROWSER_ACCEPT_ENCODING,
        )
        .header("Upgrade-Insecure-Requests", "1")
        .header("Sec-Fetch-Site", "none")
        .header("Sec-Fetch-Mode", "navigate")
        .header("Sec-Fetch-User", "?1")
        .header("Sec-Fetch-Dest", "document")
        .header("sec-ch-ua", conflux_common::BROWSER_SEC_CH_UA)
        .header("sec-ch-ua-mobile", conflux_common::BROWSER_SEC_CH_UA_MOBILE)
        .header(
            "sec-ch-ua-platform",
            conflux_common::BROWSER_SEC_CH_UA_PLATFORM_WINDOWS,
        )
        .send()
        .await?;

    let status = resp.status().as_u16();
    let server_fqdn = resp
        .headers()
        .get("x-ms-server-fqdn")
        .and_then(|v| v.to_str().ok())
        .map(str::to_string);
    let correlation_id = resp
        .headers()
        .get("x-ms-correlation-id")
        .and_then(|v| v.to_str().ok())
        .map(str::to_string);

    let mut resp = resp;
    const MAX_LAUNCHER_HTML_BYTES: usize = 1024 * 1024;
    let mut body_bytes = Vec::with_capacity(16 * 1024);
    while let Some(chunk) = resp.chunk().await? {
        if body_bytes.len() + chunk.len() > MAX_LAUNCHER_HTML_BYTES {
            return Err(SfbError::LauncherParse(
                "Join Launcher HTML exceeded 1 MiB safety limit".into(),
            ));
        }
        body_bytes.extend_from_slice(&chunk);
    }
    let html = String::from_utf8_lossy(&body_bytes).into_owned();
    parse_join_launcher_html(&url, status, server_fqdn, correlation_id, &html)
}

/// Pure parser for SfB Server 2019 Join Launcher HTML.
///
/// Supports both:
/// - Modern SfB 2019 `sb-data-*` attributes on `<html>` (used on valid meeting pages)
/// - Legacy JS `var ... = "...";` declarations (used on error pages & older SfB 2015 builds)
pub fn parse_join_launcher_html(
    requested_url: &str,
    http_status: u16,
    server_fqdn: Option<String>,
    correlation_id: Option<String>,
    html: &str,
) -> Result<JoinLauncherInfo> {
    let valid_meeting = extract_attr_or_js(html, "sb-data-validMeeting", "validMeeting")
        .map(|v| v.eq_ignore_ascii_case("true"))
        .unwrap_or(false);
    let is_lwa_enabled = extract_attr_or_js(html, "sb-data-isLwaEnabled", "isLwaEnabled")
        .map(|v| v.eq_ignore_ascii_case("true"))
        .unwrap_or(false);
    let is_on_prem =
        extract_html_attr(html, "sb-data-isOnPrem").map(|v| v.eq_ignore_ascii_case("true"));

    let reach_url =
        extract_attr_or_js(html, "sb-data-reachUrl", "reachURL").filter(|s| !s.is_empty());
    let product_name = extract_js_var(html, "reachClientProductName")
        .filter(|s| !s.is_empty())
        .or_else(|| {
            if html.contains("sb-data-meetUrl") {
                Some("Skype for Business Web App".into())
            } else {
                None
            }
        });
    let error_code = extract_attr_or_js(html, "sb-data-errorCode", "errorCode")
        .filter(|s| !s.is_empty() && s != "-1");
    let diag_info = extract_attr_or_js(html, "sb-data-diagInfo", "diagInfo")
        .filter(|s| !s.is_empty())
        .map(|s| decode_sfb_escaped(&s));

    let server_build = extract_server_build(html);

    let raw_launch_xml = extract_attr_or_js(html, "sb-data-escapedXml", "escapedXML")
        .filter(|s| !s.is_empty())
        .map(|s| decode_sfb_escaped(&s));

    let conference_uri = raw_launch_xml.as_deref().and_then(|xml| {
        extract_xml_tag(xml, "conf-uri").or_else(|| extract_xml_tag(xml, "conference-uri"))
    });
    let conference_key = raw_launch_xml
        .as_deref()
        .and_then(|xml| extract_xml_tag(xml, "conf-key"));

    let ucwa_public_url = raw_launch_xml
        .as_deref()
        .and_then(|xml| extract_xml_tag(xml, "ucwa-public-url"))
        .or_else(|| {
            raw_launch_xml
                .as_deref()
                .and_then(|xml| extract_xml_tag(xml, "ucwa-url"))
        })
        .or_else(|| extract_js_var(html, "ucwaAnonymousUrl").filter(|s| !s.is_empty()));

    let ucwa_ext_url = raw_launch_xml
        .as_deref()
        .and_then(|xml| extract_xml_tag(xml, "ucwa-ext-url"))
        .or_else(|| {
            raw_launch_xml
                .as_deref()
                .and_then(|xml| extract_xml_tag(xml, "ucwa-url"))
        });

    if server_build.is_none()
        && product_name.is_none()
        && reach_url.is_none()
        && ucwa_public_url.is_none()
        && !valid_meeting
    {
        return Err(SfbError::LauncherParse(
            "response does not look like a Skype for Business Join Launcher page".into(),
        ));
    }

    Ok(JoinLauncherInfo {
        requested_url: requested_url.to_string(),
        http_status,
        server_fqdn,
        correlation_id,
        server_build,
        product_name,
        valid_meeting,
        reach_url,
        is_lwa_enabled,
        is_on_prem,
        error_code,
        diag_info,
        conference_uri,
        conference_key,
        ucwa_public_url,
        ucwa_ext_url,
        raw_launch_xml,
    })
}

fn extract_attr_or_js(html: &str, attr_name: &str, js_name: &str) -> Option<String> {
    extract_html_attr(html, attr_name).or_else(|| extract_js_var(html, js_name))
}

fn cached_regex(pattern: &str) -> Option<Regex> {
    static CACHE: OnceLock<std::sync::Mutex<std::collections::HashMap<String, Regex>>> =
        OnceLock::new();
    let map_mutex = CACHE.get_or_init(|| std::sync::Mutex::new(std::collections::HashMap::new()));
    if let Ok(mut guard) = map_mutex.lock() {
        if let Some(re) = guard.get(pattern) {
            return Some(re.clone());
        }
        let re = Regex::new(pattern).ok()?;
        if guard.len() < 128 {
            guard.insert(pattern.to_string(), re.clone());
        }
        Some(re)
    } else {
        Regex::new(pattern).ok()
    }
}

fn extract_html_attr(html: &str, name: &str) -> Option<String> {
    let pattern = format!(r#"{}\s*=\s*(?:"([^"]*)"|'([^']*)')"#, regex::escape(name));
    let re = cached_regex(&pattern)?;
    re.captures(html)
        .and_then(|c| c.get(1).or_else(|| c.get(2)))
        .map(|m| m.as_str().to_string())
}

fn extract_js_var(html: &str, name: &str) -> Option<String> {
    let pattern = format!(r#"var\s+{}\s*=\s*"([^"]*)"\s*;"#, regex::escape(name));
    let re = cached_regex(&pattern)?;
    re.captures(html).map(|c| c[1].to_string())
}

fn extract_server_build(html: &str) -> Option<String> {
    static BUILD_RE: OnceLock<Regex> = OnceLock::new();
    let re = BUILD_RE
        .get_or_init(|| Regex::new(r#"lcs_se_[a-zA-Z0-9_.-]+"#).expect("valid server build regex"));
    re.find(html).map(|m| m.as_str().to_string())
}

fn extract_xml_tag(xml: &str, tag: &str) -> Option<String> {
    let pattern = format!(r#"<{t}(?:\s+[^>]*)?>([^<]+)</{t}>"#, t = regex::escape(tag));
    let re = cached_regex(&pattern)?;
    re.captures(xml).map(|c| c[1].trim().to_string())
}

/// Decodes SfB's JS `\xNN` escapes (e.g. `\x3a`, `\x2f`) and HTML numeric/named entities (`&#32;`, `&lt;`, `&quot;`).
pub fn decode_sfb_escaped(input: &str) -> String {
    static HEX_RE: OnceLock<Regex> = OnceLock::new();
    static DEC_ENT_RE: OnceLock<Regex> = OnceLock::new();

    let hex_re =
        HEX_RE.get_or_init(|| Regex::new(r"\\x([0-9a-fA-F]{2})").expect("valid hex regex"));
    let dec_re = DEC_ENT_RE.get_or_init(|| Regex::new(r"&#([0-9]+);").expect("valid entity regex"));

    let step1 = hex_re.replace_all(input, |caps: &regex::Captures| {
        u8::from_str_radix(&caps[1], 16)
            .map(|b| (b as char).to_string())
            .unwrap_or_default()
    });

    let step2 = dec_re.replace_all(&step1, |caps: &regex::Captures| {
        caps[1]
            .parse::<u32>()
            .ok()
            .and_then(char::from_u32)
            .map(|c| c.to_string())
            .unwrap_or_default()
    });

    step2
        .replace("&lt;", "<")
        .replace("&gt;", ">")
        .replace("&quot;", "\"")
        .replace("&apos;", "'")
        .replace("&amp;", "&")
        .replace("\\/", "/")
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn parses_real_sfb_2019_error_page_snippet() {
        let html = r#"
        <script type="text/javascript">
            var reachURL = "";
            var escapedXML = "";
            var validMeeting = "False";
            var reachClientProductName = "Skype for Business Web App";
            var isLwaEnabled = "False";
            var resourceUrl = "/Meet/tgt-123/JavaScriptResourceHandler.ashx?lcs_se_w17_ship7.0.2046.123&language=";
            var errorCode = "1";
            var diagInfo = "Machine\x3aB0301626 Error\x3a Meeting URL format may be invalid";
        </script>
        "#;
        let info = parse_join_launcher_html(
            "https://meet.example.com/alice/?sl=1",
            200,
            Some("sfb01.example.local".into()),
            Some("corr-1".into()),
            html,
        )
        .unwrap();

        assert!(!info.valid_meeting);
        assert_eq!(
            info.server_build.as_deref(),
            Some("lcs_se_w17_ship7.0.2046.123")
        );
        assert_eq!(info.error_code.as_deref(), Some("1"));
        assert!(
            info.diag_info
                .as_deref()
                .unwrap()
                .contains("Machine:B0301626")
        );
    }

    #[test]
    fn parses_real_sfb_2019_sb_data_attributes() {
        let html = r#"
        <!DOCTYPE html>
        <html xmlns="http://www.w3.org/1999/xhtml" class="reachJoinHtml"
            sb-data-meetUrl="https://meet.example.com/alice/ABCD1234"
            sb-data-escapedXml="&lt;?xml&#32;version=&quot;1.0&quot;?&gt;&lt;conf-info&gt;&lt;conf-uri&gt;sip:alice@example.com;gruu;opaque=app:conf:focus:id:ABCD1234&lt;/conf-uri&gt;&lt;conf-key&gt;ABCD1234&lt;/conf-key&gt;&lt;ucwa-url&gt;https://webext.example.com/ucwa/v1/applications&lt;/ucwa-url&gt;&lt;ucwa-public-url&#32;xmlns=&quot;http://schemas.microsoft.com/rtc/2016/09/simplejoinconfdoc-extensions&quot;&gt;https://webext.example.com/ucwa/oauth/v1/applications&lt;/ucwa-public-url&gt;&lt;/conf-info&gt;"
            sb-data-validMeeting="True"
            sb-data-reachUrl="https://webext.example.com/lwa/WebPages/LwaClient.aspx?legacy=RmFsc2U!"
            sb-data-errorCode="-1"
            sb-data-isLwaEnabled="True"
            sb-data-isOnPrem="True"
        >
        <head>
            <link rel="Stylesheet" href="/Meet/tgt-1/Resources/ReachClient.css?lcs_se_w17_ship7.0.2046.123" />
        </head>
        </html>
        "#;
        let info = parse_join_launcher_html(
            "https://meet.example.com/alice/ABCD1234?sl=1",
            200,
            Some("sfb01.example.local".into()),
            None,
            html,
        )
        .unwrap();

        assert!(info.valid_meeting);
        assert!(info.is_lwa_enabled);
        assert_eq!(info.is_on_prem, Some(true));
        assert_eq!(info.error_code, None);
        assert_eq!(info.conference_key.as_deref(), Some("ABCD1234"));
        assert_eq!(
            info.conference_uri.as_deref(),
            Some("sip:alice@example.com;gruu;opaque=app:conf:focus:id:ABCD1234")
        );
        assert_eq!(
            info.ucwa_public_url.as_deref(),
            Some("https://webext.example.com/ucwa/oauth/v1/applications")
        );
    }

    #[test]
    fn parses_launcher_with_single_quotes_numeric_entities_and_missing_optionals() {
        let html = r#"
        <html
            sb-data-isLwaEnabled='True'
            sb-data-validMeeting='True'
            sb-data-escapedXml='&lt;?xml&#32;version=&quot;1.0&quot;?&gt;&lt;conf-info&gt;&lt;conf-uri&gt;sip:bob.o&#39;neil@example.com;gruu;opaque=app:conf:focus:id:XYZ98765&lt;/conf-uri&gt;&lt;conf-key&gt;XYZ98765&lt;/conf-key&gt;&lt;ucwa-public-url&gt;https://webext.example.com/ucwa/oauth/v1/applications?a=1&amp;b=2&lt;/ucwa-public-url&gt;&lt;/conf-info&gt;'
        >
        </html>
        "#;
        let info = parse_join_launcher_html(
            "https://meet.example.com/bob/XYZ98765?sl=1",
            200,
            None,
            None,
            html,
        )
        .unwrap();

        assert!(info.valid_meeting);
        assert!(info.is_lwa_enabled);
        assert_eq!(info.conference_key.as_deref(), Some("XYZ98765"));
        assert!(
            info.conference_uri
                .as_deref()
                .unwrap()
                .contains("bob.o'neil@example.com")
        );
        assert_eq!(
            info.ucwa_public_url.as_deref(),
            Some("https://webext.example.com/ucwa/oauth/v1/applications?a=1&b=2")
        );
        assert_eq!(info.error_code, None);
    }
}
