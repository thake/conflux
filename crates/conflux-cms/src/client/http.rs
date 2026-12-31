use super::*;
use std::collections::hash_map::DefaultHasher;
use std::hash::{Hash, Hasher};
use std::sync::OnceLock;

/// Axios `Accept` header sent by Cisco Meeting Server Web Bridge 3 SPA on `/api/*` requests.
pub(super) const CMS_API_ACCEPT: &str = "application/json, text/plain, */*";
/// `Content-Type` header sent by Cisco Meeting Server Web Bridge 3 browser `fetch()` on JSON `POST /api/*`.
pub(super) const CMS_API_CONTENT_TYPE: &str = "application/json";
/// Hard cap on CMS REST response body reads (2 MiB).
pub(super) const MAX_CMS_BODY_BYTES: usize = 2 * 1024 * 1024;

struct CachedProbeEntry {
    origin: String,
    entry_hash: u64,
    cached_at: std::time::Instant,
    http: reqwest::Client,
    cookies: Vec<(String, String)>,
}

fn probe_cache() -> &'static std::sync::Mutex<Vec<CachedProbeEntry>> {
    static CACHE: OnceLock<std::sync::Mutex<Vec<CachedProbeEntry>>> = OnceLock::new();
    CACHE.get_or_init(|| std::sync::Mutex::new(Vec::new()))
}

fn hash_entry_path(entry_path: &str) -> u64 {
    let mut h = DefaultHasher::new();
    entry_path.hash(&mut h);
    h.finish()
}

pub(super) fn ensure_https_or_loopback(origin: &str) -> Result<()> {
    let parsed = url::Url::parse(origin)
        .map_err(|e| CmsError::InvalidUrl(format!("invalid CMS origin: {e}")))?;
    let host = parsed.host_str().unwrap_or("");
    let is_loopback = host.eq_ignore_ascii_case("localhost")
        || host == "127.0.0.1"
        || host == "::1"
        || host == "[::1]";
    if parsed.scheme() != "https" && !is_loopback {
        return Err(CmsError::InvalidUrl(
            "refusing to transmit CMS credentials or JWT over non-HTTPS origin".into(),
        ));
    }
    Ok(())
}

pub(super) async fn read_cms_text_limited(
    mut resp: reqwest::Response,
    max_bytes: usize,
) -> Result<String> {
    let mut buf = Vec::with_capacity(4096);
    while let Some(chunk) = resp.chunk().await.map_err(|e| {
        CmsError::Http(format!(
            "reading CMS response body failed: {}",
            e.without_url()
        ))
    })? {
        if buf.len().saturating_add(chunk.len()) > max_bytes {
            return Err(CmsError::Http(format!(
                "CMS HTTP response exceeded {max_bytes}-byte safety limit"
            )));
        }
        buf.extend_from_slice(&chunk);
    }
    Ok(String::from_utf8_lossy(&buf).into_owned())
}

pub(super) fn cache_probed_session(
    parsed: &CmsMeetingUrl,
    http: reqwest::Client,
    cookies: Vec<(String, String)>,
) {
    if let Ok(mut guard) = probe_cache().lock() {
        let now = std::time::Instant::now();
        let entry_hash = hash_entry_path(&parsed.entry_path);
        guard.retain(|e| {
            now.duration_since(e.cached_at) < Duration::from_secs(30)
                && !(e.origin == parsed.origin && e.entry_hash == entry_hash)
        });
        if guard.len() >= 4 {
            guard.remove(0);
        }
        guard.push(CachedProbeEntry {
            origin: parsed.origin.clone(),
            entry_hash,
            cached_at: now,
            http,
            cookies,
        });
    }
}

pub(super) fn take_cached_probe_session(
    parsed: &CmsMeetingUrl,
) -> Option<(reqwest::Client, Vec<(String, String)>)> {
    let mut guard = probe_cache().lock().ok()?;
    let now = std::time::Instant::now();
    guard.retain(|e| now.duration_since(e.cached_at) < Duration::from_secs(30));
    let entry_hash = hash_entry_path(&parsed.entry_path);
    let pos = guard
        .iter()
        .position(|e| e.origin == parsed.origin && e.entry_hash == entry_hash)?;
    let item = guard.remove(pos);
    Some((item.http, item.cookies))
}

/// Parses `Set-Cookie` headers into an ordered `(name, value)` jar, overwriting existing names
/// in-place so rotated cookies like `CMSINITIAL` are never duplicated on `/websockify/`, and
/// removing cookies cleared via `Max-Age=0` or an empty value.
pub(super) fn merge_set_cookies(
    jar: &mut Vec<(String, String)>,
    headers: &reqwest::header::HeaderMap,
) {
    for val in headers.get_all(reqwest::header::SET_COOKIE) {
        let Ok(raw) = val.to_str() else {
            continue;
        };
        let mut attrs = raw.split(';').map(str::trim);
        let Some(first) = attrs.next() else {
            continue;
        };
        let Some((name, value)) = first.split_once('=') else {
            continue;
        };
        let name = name.trim();
        let value = value.trim();
        if name.is_empty()
            || matches!(
                name.to_ascii_lowercase().as_str(),
                "path" | "domain" | "expires" | "max-age" | "samesite" | "secure" | "httponly"
            )
        {
            continue;
        }
        let expired = value.is_empty()
            || attrs.any(|a| {
                a.split_once('=').is_some_and(|(k, v)| {
                    k.trim().eq_ignore_ascii_case("max-age")
                        && v.trim().parse::<i64>().is_ok_and(|n| n <= 0)
                })
            });
        if expired {
            jar.retain(|(k, _)| k != name);
        } else if let Some((_, existing_val)) = jar.iter_mut().find(|(k, _)| k == name) {
            *existing_val = value.to_string();
        } else {
            jar.push((name.to_string(), value.to_string()));
        }
    }
}

pub(super) fn format_cookie_header(jar: &[(String, String)]) -> Option<String> {
    if jar.is_empty() {
        None
    } else {
        Some(
            jar.iter()
                .map(|(k, v)| format!("{k}={v}"))
                .collect::<Vec<_>>()
                .join("; "),
        )
    }
}

pub(super) fn build_http_client() -> Result<reqwest::Client> {
    let mut default_headers = reqwest::header::HeaderMap::new();
    default_headers.insert(
        reqwest::header::ACCEPT_LANGUAGE,
        reqwest::header::HeaderValue::from_static(conflux_common::BROWSER_ACCEPT_LANGUAGE),
    );
    default_headers.insert(
        "sec-ch-ua",
        reqwest::header::HeaderValue::from_static(conflux_common::BROWSER_SEC_CH_UA),
    );
    default_headers.insert(
        "sec-ch-ua-mobile",
        reqwest::header::HeaderValue::from_static(conflux_common::BROWSER_SEC_CH_UA_MOBILE),
    );
    default_headers.insert(
        "sec-ch-ua-platform",
        reqwest::header::HeaderValue::from_static(conflux_common::BROWSER_SEC_CH_UA_PLATFORM_LINUX),
    );
    let redirect_policy = reqwest::redirect::Policy::custom(|attempt| {
        if attempt.previous().len() >= 10 {
            return attempt.error("too many redirects");
        }
        if let Some(prev) = attempt.previous().last() {
            if prev.scheme() == "https" && attempt.url().scheme() != "https" {
                return attempt.error("refusing https -> http redirect downgrade");
            }
            if prev.path().starts_with("/api/") && prev.origin() != attempt.url().origin() {
                return attempt.error("refusing cross-origin redirect on CMS /api/ endpoint");
            }
        }
        attempt.follow()
    });
    reqwest::Client::builder()
        .http1_title_case_headers()
        .cookie_store(true)
        .redirect(redirect_policy)
        .connect_timeout(Duration::from_secs(10))
        .timeout(Duration::from_secs(15))
        .tcp_keepalive(Some(Duration::from_secs(30)))
        .default_headers(default_headers)
        .user_agent(conflux_common::BROWSER_USER_AGENT)
        .build()
        .map_err(|e| CmsError::Http(format!("failed to build HTTP client: {e}")))
}

pub(super) async fn prime_landing_cookie(
    http: &reqwest::Client,
    parsed: &CmsMeetingUrl,
) -> Vec<(String, String)> {
    let mut jar = Vec::new();
    let target_url = if parsed.entry_path.starts_with('/') {
        format!("{}{}", parsed.origin, parsed.entry_path)
    } else {
        format!("{}/{}", parsed.origin, parsed.entry_path)
    };
    let Ok(landing) = http
        .get(&target_url)
        .header(reqwest::header::ACCEPT, conflux_common::BROWSER_ACCEPT_HTML)
        .header("Upgrade-Insecure-Requests", "1")
        .header("Sec-Fetch-Site", "none")
        .header("Sec-Fetch-Mode", "navigate")
        .header("Sec-Fetch-User", "?1")
        .header("Sec-Fetch-Dest", "document")
        .timeout(Duration::from_secs(8))
        .send()
        .await
    else {
        return jar;
    };
    merge_set_cookies(&mut jar, landing.headers());

    // Best-effort branding JSON fetches matching live CMS Web Bridge 3 SPA startup
    // (which can rotate `CMSINITIAL` cookies prior to `/api/configuration`).
    let referer = format!("{}/", parsed.origin);
    for path in ["/branding/strings.json", "/branding/en-us.json"] {
        if let Ok(resp) = http
            .get(format!("{}{path}", parsed.origin))
            .header(reqwest::header::ACCEPT, CMS_API_ACCEPT)
            .header(reqwest::header::REFERER, &referer)
            .header("Sec-Fetch-Site", "same-origin")
            .header("Sec-Fetch-Mode", "cors")
            .header("Sec-Fetch-Dest", "empty")
            .timeout(Duration::from_millis(1500))
            .send()
            .await
            && resp.status().is_success()
        {
            merge_set_cookies(&mut jar, resp.headers());
        }
    }

    jar
}

pub(super) async fn post_client_audit_log(
    http: &reqwest::Client,
    origin: &str,
    message: &str,
    timeout: Duration,
) -> Option<reqwest::header::HeaderMap> {
    #[derive(Serialize)]
    struct AuditLogBody<'a> {
        level: &'a str,
        message: &'a str,
    }
    let body = serde_json::to_string(&AuditLogBody {
        level: "info",
        message,
    })
    .ok()?;
    let referer = format!("{origin}/");
    let resp = http
        .post(format!("{origin}/api/clientAuditLog"))
        .header(reqwest::header::ACCEPT, CMS_API_ACCEPT)
        .header(reqwest::header::CONTENT_TYPE, CMS_API_CONTENT_TYPE)
        .header(reqwest::header::ORIGIN, origin)
        .header(reqwest::header::REFERER, &referer)
        .header("Sec-Fetch-Site", "same-origin")
        .header("Sec-Fetch-Mode", "cors")
        .header("Sec-Fetch-Dest", "empty")
        .timeout(timeout)
        .body(body)
        .send()
        .await
        .ok()?;
    Some(resp.headers().clone())
}

/// Best-effort HTTP `POST {origin}/api/calls/leave` fallback matching CMS Web Bridge 3 SPA when
/// `/websockify/` is disconnected during leave.
pub(super) async fn post_http_calls_leave(
    http: &reqwest::Client,
    origin: &str,
    timeout: Duration,
) -> Option<reqwest::StatusCode> {
    let referer = format!("{origin}/");
    let resp = http
        .post(format!("{origin}/api/calls/leave"))
        .header(reqwest::header::ACCEPT, CMS_API_ACCEPT)
        .header(reqwest::header::CONTENT_LENGTH, "0")
        .header(reqwest::header::ORIGIN, origin)
        .header(reqwest::header::REFERER, &referer)
        .header("Sec-Fetch-Site", "same-origin")
        .header("Sec-Fetch-Mode", "cors")
        .header("Sec-Fetch-Dest", "empty")
        .timeout(timeout)
        .body(Vec::new())
        .send()
        .await
        .ok()?;
    Some(resp.status())
}

pub(super) fn decode_configuration(raw: &str) -> Option<CmsConfiguration> {
    let trimmed = raw.trim();
    if let Ok(cfg) = serde_json::from_str::<CmsConfiguration>(trimmed) {
        return Some(cfg);
    }
    let decoded = base64::engine::general_purpose::STANDARD
        .decode(trimmed)
        .ok()?;
    serde_json::from_slice::<CmsConfiguration>(&decoded).ok()
}

fn extract_error_detail(body: &str) -> String {
    if let Ok(v) = serde_json::from_str::<Value>(body)
        && let Some(err) = v
            .get("error")
            .or_else(|| v.get("message"))
            .and_then(Value::as_str)
    {
        return err.to_string();
    }
    let trimmed = body.trim();
    if trimmed.is_empty() {
        "request rejected by server".to_string()
    } else {
        trimmed.chars().take(200).collect()
    }
}

pub(super) async fn perform_http_join(
    http: &reqwest::Client,
    parsed: &CmsMeetingUrl,
    effective_name: &str,
    session_uuid: &str,
    cached_cookies: Option<Vec<(String, String)>>,
) -> Result<(CmsJoinResponse, Option<String>)> {
    // Step 1: Reuse landing session cookies from a recent `probe()`, or navigate to the meeting
    // URL once to prime `CMSINITIAL` (matching Cisco Web Bridge 3 SPA without duplicate GETs).
    let mut cookie_jar = match cached_cookies {
        Some(jar) => jar,
        None => prime_landing_cookie(http, parsed).await,
    };

    let referer = format!("{}/", parsed.origin);

    // Step 1b: Best-effort `POST /api/lookup` matching Cisco Web Bridge 3 SPA pre-join lookup.
    #[derive(Serialize)]
    #[serde(rename_all = "camelCase")]
    struct CmsLookupRequest<'a> {
        #[serde(skip_serializing_if = "Option::is_none")]
        numeric_id: Option<&'a str>,
        #[serde(skip_serializing_if = "Option::is_none")]
        uri: Option<&'a str>,
        #[serde(skip_serializing_if = "Option::is_none")]
        secret: Option<&'a str>,
        #[serde(skip_serializing_if = "Option::is_none")]
        passcode: Option<&'a str>,
    }
    if let Ok(lookup_body) = serde_json::to_string(&CmsLookupRequest {
        numeric_id: parsed.numeric_id.as_deref(),
        uri: if parsed.numeric_id.is_none() {
            parsed.uri.as_deref()
        } else {
            None
        },
        secret: parsed.secret.as_deref(),
        passcode: if parsed.secret.is_none() {
            parsed.passcode.as_deref()
        } else {
            None
        },
    }) && let Ok(lookup_resp) = http
        .post(format!("{}/api/lookup", parsed.origin))
        .header(reqwest::header::ACCEPT, CMS_API_ACCEPT)
        .header(reqwest::header::CONTENT_TYPE, CMS_API_CONTENT_TYPE)
        .header(reqwest::header::ORIGIN, &parsed.origin)
        .header(reqwest::header::REFERER, &referer)
        .header("Sec-Fetch-Site", "same-origin")
        .header("Sec-Fetch-Mode", "cors")
        .header("Sec-Fetch-Dest", "empty")
        .timeout(Duration::from_secs(5))
        .body(lookup_body)
        .send()
        .await
    {
        merge_set_cookies(&mut cookie_jar, lookup_resp.headers());
    }

    // Step 1c: Best-effort `POST /api/clientAuditLog` join action matching Cisco Web Bridge 3 SPA.
    if let Some(audit_hdrs) = post_client_audit_log(
        http,
        &parsed.origin,
        &format!(
            "Session: {session_uuid} : Participant {effective_name} performed action of join call"
        ),
        Duration::from_secs(3),
    )
    .await
    {
        merge_set_cookies(&mut cookie_jar, &audit_hdrs);
    }

    // Step 2: Build exact CMS Web Bridge 3 `POST /api/join` payload in SPA field order.
    let join_body = serde_json::to_string(&CmsJoinRequest {
        numeric_id: parsed.numeric_id.as_deref(),
        uri: if parsed.numeric_id.is_none() {
            parsed.uri.as_deref()
        } else {
            None
        },
        secret: parsed.secret.as_deref(),
        passcode: if parsed.secret.is_none() {
            parsed.passcode.as_deref()
        } else {
            None
        },
        trace: false,
        display_name: effective_name,
        user_agent: "Chrome",
    })
    .map_err(|e| CmsError::Protocol(format!("serializing /api/join body failed: {e}")))?;

    let join_url = format!("{}/api/join", parsed.origin);
    info!(
        target = %parsed.redacted_summary(),
        "Joining Cisco Meeting Server via POST /api/join"
    );
    let join_resp = http
        .post(&join_url)
        .header(reqwest::header::ACCEPT, CMS_API_ACCEPT)
        .header(reqwest::header::CONTENT_TYPE, CMS_API_CONTENT_TYPE)
        .header(reqwest::header::ORIGIN, &parsed.origin)
        .header(reqwest::header::REFERER, &referer)
        .header("Sec-Fetch-Site", "same-origin")
        .header("Sec-Fetch-Mode", "cors")
        .header("Sec-Fetch-Dest", "empty")
        .timeout(Duration::from_secs(12))
        .body(join_body)
        .send()
        .await
        .map_err(|e| CmsError::Http(format!("POST /api/join failed: {}", e.without_url())))?;

    let status = join_resp.status();
    merge_set_cookies(&mut cookie_jar, join_resp.headers());
    let join_text = read_cms_text_limited(join_resp, MAX_CMS_BODY_BYTES).await?;

    if !status.is_success() {
        let detail = extract_error_detail(&join_text);
        return Err(match status.as_u16() {
            401 => CmsError::Unauthorized(detail),
            403 => CmsError::Forbidden(detail),
            404 => CmsError::NotFound(detail),
            code => CmsError::Http(format!("POST /api/join returned HTTP {code}: {detail}")),
        });
    }

    let join_data: CmsJoinResponse = serde_json::from_str(&join_text)
        .map_err(|e| CmsError::Protocol(format!("invalid /api/join JSON response: {e}")))?;

    if join_data.jwt.trim().is_empty() {
        return Err(CmsError::Protocol(
            "POST /api/join returned an empty call JWT".into(),
        ));
    }

    // Step 2b: Best-effort `POST /api/eltaninauth` right after `/api/join` (matching Cisco SPA).
    if let Ok(auth_resp) = http
        .post(format!("{}/api/eltaninauth", parsed.origin))
        .bearer_auth(&join_data.jwt)
        .header(reqwest::header::ACCEPT, CMS_API_ACCEPT)
        .header(reqwest::header::CONTENT_LENGTH, "0")
        .header(reqwest::header::ORIGIN, &parsed.origin)
        .header(reqwest::header::REFERER, &referer)
        .header("Sec-Fetch-Site", "same-origin")
        .header("Sec-Fetch-Mode", "cors")
        .header("Sec-Fetch-Dest", "empty")
        .timeout(Duration::from_secs(5))
        .body(Vec::new())
        .send()
        .await
    {
        merge_set_cookies(&mut cookie_jar, auth_resp.headers());
    }

    Ok((join_data, format_cookie_header(&cookie_jar)))
}
