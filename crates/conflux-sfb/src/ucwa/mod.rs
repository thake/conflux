use crate::conference::{ChatMessage, MeetingEvent, MeetingState, Participant, ParticipantRole};
use crate::error::{Result, SfbError};
use crate::media_negotiation::{
    MediaNegotiationRequest, MediaNegotiationResponse, MediaPolicies, MediaRelayAccessToken,
};
use base64::Engine;
use base64::engine::general_purpose::STANDARD as B64;
use chrono::Utc;
use regex::Regex;
use reqwest::Client;
use serde::{Deserialize, Serialize};
use serde_json::{Value, json};
use std::sync::OnceLock;
use tracing::{debug, info, warn};
use url::Url;
use uuid::Uuid;

/// Discovered `MsRtcOAuth` challenge from a UCWA `401 Unauthorized` response.
mod events;
mod media;
#[cfg(test)]
mod tests;

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct OAuthChallenge {
    pub token_url: String,
    pub grant_type: String,
}

/// Anonymous OAuth token returned by `/WebTicket/oauthtoken`.
#[derive(Clone, Serialize, Deserialize)]
pub struct AnonymousTokenResponse {
    pub access_token: String,
    #[serde(default = "default_expires")]
    pub expires_in: u64,
    #[serde(default)]
    pub token_type: Option<String>,
    #[serde(default)]
    pub ms_rtc_identity: Option<String>,
}

impl std::fmt::Debug for AnonymousTokenResponse {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("AnonymousTokenResponse")
            .field("access_token", &"[REDACTED]")
            .field("expires_in", &self.expires_in)
            .field("token_type", &self.token_type)
            .field("ms_rtc_identity", &self.ms_rtc_identity)
            .finish()
    }
}

fn default_expires() -> u64 {
    3600
}

/// Active UCWA 2.0 anonymous application session.
#[derive(Clone, Serialize, Deserialize)]
pub struct AnonymousSession {
    pub origin: String,
    pub access_token: String,
    pub expires_in_secs: u64,
    pub app_self_url: String,
    pub events_url: String,
    pub join_online_meeting_url: Option<String>,
    pub media_relay_token_url: Option<String>,
    pub media_policies_url: Option<String>,
    pub send_message_url: Option<String>,
    pub set_is_typing_url: Option<String>,
    pub add_audio_video_url: Option<String>,
    pub renegotiations_url: Option<String>,
    pub add_application_sharing_url: Option<String>,
    pub stop_application_sharing_url: Option<String>,
    pub app_sharing_renegotiations_url: Option<String>,
    pub media_url: Option<String>,
    pub self_identity: Option<String>,
    pub display_name: String,
}

impl std::fmt::Debug for AnonymousSession {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("AnonymousSession")
            .field("origin", &self.origin)
            .field("access_token", &"[REDACTED]")
            .field("expires_in_secs", &self.expires_in_secs)
            .field("app_self_url", &self.app_self_url)
            .field("self_identity", &self.self_identity)
            .field("display_name", &self.display_name)
            .finish()
    }
}

/// Parsed UCWA 2.0 event batch from `_links.events.href`.
#[derive(Debug, Clone)]
pub struct ParsedEventBatch {
    pub next_events_url: String,
    pub events: Vec<MeetingEvent>,
    pub discovered_add_messaging_url: Option<String>,
    pub discovered_send_message_url: Option<String>,
    pub discovered_set_is_typing_url: Option<String>,
    pub discovered_add_audio_video_url: Option<String>,
    pub discovered_audio_video_session_url: Option<String>,
    pub discovered_application_sharing_url: Option<String>,
    pub discovered_add_application_sharing_url: Option<String>,
    pub discovered_stop_application_sharing_url: Option<String>,
    pub discovered_application_sharing_session_url: Option<String>,
    pub discovered_media_url: Option<String>,
}

/// Real UCWA 2.0 Anonymous Join HTTP client (Skype for Business Server 2019 / SE).
#[derive(Debug, Clone)]
pub struct UcwaClient {
    http: Client,
}

impl UcwaClient {
    pub fn new(http: Client) -> Self {
        Self { http }
    }

    /// Step 1 of UCWA auth: hit `ucwa_public_url` unauthenticated to discover the `MsRtcOAuth`
    /// `/WebTicket/oauthtoken` endpoint from `WWW-Authenticate` headers.
    pub async fn discover_oauth_challenge(&self, ucwa_public_url: &str) -> Result<OAuthChallenge> {
        let mut req = self
            .http
            .get(ucwa_public_url)
            .header(reqwest::header::ACCEPT, "application/json");
        if let Some(origin) = conflux_common::derive_http_origin(ucwa_public_url) {
            req = req
                .header(reqwest::header::ORIGIN, &origin)
                .header("X-Ms-Origin", &origin);
        }
        let resp = req.send().await?;

        for val in resp.headers().get_all(reqwest::header::WWW_AUTHENTICATE) {
            if let Ok(s) = val.to_str()
                && let Some(challenge) = parse_msrtcoauth_header(s)
            {
                return Ok(challenge);
            }
        }

        Err(SfbError::Ucwa(format!(
            "no MsRtcOAuth WWW-Authenticate challenge returned by {ucwa_public_url} (HTTP {})",
            resp.status()
        )))
    }

    /// Step 2 of UCWA auth: request an anonymous meeting Bearer token using
    /// `grant_type=urn:microsoft.rtc:anonmeeting`.
    pub async fn request_anonymous_token(
        &self,
        token_url: &str,
        conference_uri: &str,
        conference_key: Option<&str>,
    ) -> Result<AnonymousTokenResponse> {
        // Enforce HTTPS for non-loopback token endpoints so conference keys are never sent in cleartext.
        let parsed_token_url =
            Url::parse(token_url).map_err(|e| SfbError::Ucwa(format!("invalid token URL: {e}")))?;
        let is_loopback = matches!(
            parsed_token_url.host_str(),
            Some("127.0.0.1" | "localhost" | "::1" | "[::1]")
        );
        if parsed_token_url.scheme() != "https" && !is_loopback {
            return Err(SfbError::Ucwa(
                "refusing to transmit conference credentials over non-HTTPS token endpoint".into(),
            ));
        }

        let mut form: Vec<(&str, &str)> = vec![
            ("grant_type", "urn:microsoft.rtc:anonmeeting"),
            ("ms_rtc_conferenceuri", conference_uri),
        ];
        if let Some(key) = conference_key {
            form.push(("password", key));
        }

        let mut req = self
            .http
            .post(parsed_token_url)
            .header(reqwest::header::ACCEPT, "application/json");
        if let Some(origin) = conflux_common::derive_http_origin(token_url) {
            req = req
                .header(reqwest::header::ORIGIN, &origin)
                .header("X-Ms-Origin", &origin);
        }
        let resp = req.form(&form).send().await?;

        if !resp.status().is_success() {
            let status = resp.status();
            let body = resp.text().await.unwrap_or_default();
            return Err(SfbError::Ucwa(format!(
                "anonymous token request to {token_url} failed ({status}): {body}"
            )));
        }

        resp.json::<AnonymousTokenResponse>()
            .await
            .map_err(|e| SfbError::Ucwa(format!("invalid oauthtoken JSON response: {e}")))
    }

    /// Step 3: create the UCWA 2.0 anonymous application (`POST /ucwa/oauth/v1/applications`).
    pub async fn create_application(
        &self,
        ucwa_public_url: &str,
        token: &AnonymousTokenResponse,
        display_name: &str,
    ) -> Result<AnonymousSession> {
        let base = Url::parse(ucwa_public_url)?;
        let origin = base.origin().ascii_serialization();

        #[derive(Serialize)]
        #[serde(rename_all = "camelCase")]
        struct CreateUcwaApplication<'a> {
            user_agent: &'a str,
            endpoint_id: String,
            culture: &'a str,
        }

        let payload = CreateUcwaApplication {
            user_agent: "LyncWebApp/16.0.0.0",
            endpoint_id: Uuid::new_v4().to_string(),
            culture: "en-US",
        };

        let resp = self
            .http
            .post(ucwa_public_url)
            .bearer_auth(&token.access_token)
            .header(reqwest::header::ACCEPT, "application/json")
            .header(reqwest::header::ORIGIN, &origin)
            .header("X-Ms-Origin", &origin)
            .json(&payload)
            .send()
            .await?;

        if !resp.status().is_success() {
            let status = resp.status();
            let body = resp.text().await.unwrap_or_default();
            return Err(SfbError::Ucwa(format!(
                "create UCWA application failed ({status}): {body}"
            )));
        }

        let body: Value = resp
            .json()
            .await
            .map_err(|e| SfbError::Ucwa(format!("invalid UCWA application JSON: {e}")))?;

        debug!(
            has_comm = body.pointer("/_embedded/communication").is_some(),
            has_events = body.pointer("/_links/events/href").is_some(),
            "Created UCWA 2.0 application"
        );

        // Advertise supportedModalities (including ApplicationSharing / RDP) via PUT .../communication
        if let Some(comm) = body.pointer("/_embedded/communication")
            && let (Some(comm_href), Some(etag)) = (
                comm.pointer("/_links/self/href")
                    .and_then(Value::as_str)
                    .and_then(|h| resolve_href(&origin, h)),
                comm.get("etag").and_then(Value::as_str),
            )
        {
            let mut put_body = serde_json::Map::new();
            if let Some(obj) = comm.as_object() {
                for (k, v) in obj {
                    if k != "_links" && k != "_embedded" {
                        put_body.insert(k.clone(), v.clone());
                    }
                }
            }
            put_body.insert("supportedMessageFormats".into(), json!(["Plain"]));
            put_body.insert(
                "supportedModalities".into(),
                json!(["Messaging", "Audio", "Video", "ApplicationSharing"]),
            );
            put_body.insert("videoBasedScreenSharing".into(), json!("Disabled"));
            let put_resp = self
                .http
                .put(&comm_href)
                .bearer_auth(&token.access_token)
                .header(reqwest::header::ACCEPT, "application/json")
                .header(reqwest::header::ORIGIN, &origin)
                .header("X-Ms-Origin", &origin)
                .header(reqwest::header::IF_MATCH, format!("\"{etag}\""))
                .json(&Value::Object(put_body))
                .send()
                .await;
            match put_resp {
                Ok(r) if r.status().is_success() => {
                    info!("Enabled UCWA supportedModalities (including ApplicationSharing)");
                }
                Ok(r) => {
                    let st = r.status();
                    let txt = r.text().await.unwrap_or_default();
                    warn!(status = %st, body = %txt, "PUT communication supportedModalities returned non-2xx");
                }
                Err(e) => warn!(error = %e, "PUT communication supportedModalities failed"),
            }
        }

        let app_self_url = extract_link(&body, &["self"], &origin)
            .ok_or_else(|| SfbError::Ucwa("UCWA application missing _links.self.href".into()))?;
        let events_url = extract_link(&body, &["events"], &origin)
            .ok_or_else(|| SfbError::Ucwa("UCWA application missing _links.events.href".into()))?;

        let join_online_meeting_url = body
            .pointer("/_embedded/communication/_links/joinOnlineMeeting/href")
            .and_then(Value::as_str)
            .and_then(|h| resolve_href(&origin, h))
            .or_else(|| {
                body.pointer("/_embedded/onlineMeetings/_links/joinOnlineMeeting/href")
                    .and_then(Value::as_str)
                    .and_then(|h| resolve_href(&origin, h))
            });

        let media_relay_token_url = body
            .pointer("/_embedded/communication/_links/mediaRelayAccessToken/href")
            .and_then(Value::as_str)
            .and_then(|h| resolve_href(&origin, h));

        let media_policies_url = body
            .pointer("/_embedded/communication/_links/mediaPolicies/href")
            .and_then(Value::as_str)
            .and_then(|h| resolve_href(&origin, h));

        let send_message_url = body
            .pointer("/_embedded/communication/_links/sendMessage/href")
            .and_then(Value::as_str)
            .and_then(|h| resolve_href(&origin, h));

        let media_url = body
            .pointer("/_embedded/communication/_links/mediaNegotiation/href")
            .and_then(Value::as_str)
            .and_then(|h| resolve_href(&origin, h));

        let self_identity = token.ms_rtc_identity.clone().or_else(|| {
            body.pointer("/_embedded/me/uri")
                .and_then(Value::as_str)
                .map(str::to_string)
        });

        info!(
            %app_self_url,
            %events_url,
            join_url = ?join_online_meeting_url,
            "UCWA 2.0 anonymous application initialized"
        );

        Ok(AnonymousSession {
            origin,
            access_token: token.access_token.clone(),
            expires_in_secs: token.expires_in,
            app_self_url,
            events_url,
            join_online_meeting_url,
            media_relay_token_url,
            media_policies_url,
            send_message_url,
            set_is_typing_url: None,
            add_audio_video_url: None,
            renegotiations_url: None,
            add_application_sharing_url: None,
            stop_application_sharing_url: None,
            app_sharing_renegotiations_url: None,
            media_url,
            self_identity,
            display_name: display_name.to_string(),
        })
    }

    /// Step 4: join the scheduled online meeting via `joinOnlineMeeting`.
    pub async fn join_online_meeting(
        &self,
        join_url: &str,
        token: &str,
        conference_uri: &str,
        display_name: &str,
    ) -> Result<()> {
        let payload = json!({
            "onlineMeetingUri": conference_uri,
            "anonymousDisplayName": display_name,
            "operationId": Uuid::new_v4().to_string(),
            "importance": "Normal",
        });

        let mut req = self
            .http
            .post(join_url)
            .bearer_auth(token)
            .header(reqwest::header::ACCEPT, "application/json");
        if let Some(origin) = conflux_common::derive_http_origin(join_url) {
            req = req
                .header(reqwest::header::ORIGIN, &origin)
                .header("X-Ms-Origin", &origin);
        }
        let resp = req.json(&payload).send().await?;

        if !resp.status().is_success() {
            let status = resp.status();
            let body = resp.text().await.unwrap_or_default();
            return Err(SfbError::Ucwa(format!(
                "joinOnlineMeeting failed ({status}): {body}"
            )));
        }
        Ok(())
    }
}

pub fn parse_msrtcoauth_header(header_val: &str) -> Option<OAuthChallenge> {
    if !header_val.contains("MsRtcOAuth") {
        return None;
    }
    static HREF_RE: OnceLock<Regex> = OnceLock::new();
    static GRANT_RE: OnceLock<Regex> = OnceLock::new();

    let href_re = HREF_RE.get_or_init(|| Regex::new(r#"href="([^"]+)""#).unwrap());
    let grant_re = GRANT_RE.get_or_init(|| Regex::new(r#"grant_type="([^"]+)""#).unwrap());

    let token_url = href_re.captures(header_val)?.get(1)?.as_str().to_string();
    let grant_type = grant_re
        .captures(header_val)
        .and_then(|c| c.get(1))
        .map(|m| m.as_str().to_string())
        .unwrap_or_else(|| "urn:microsoft.rtc:anonmeeting".into());

    Some(OAuthChallenge {
        token_url,
        grant_type,
    })
}

fn extract_link(val: &Value, path: &[&str], origin: &str) -> Option<String> {
    let mut cur = val.get("_links")?;
    for seg in path {
        cur = cur.get(*seg)?;
    }
    let href = cur.get("href")?.as_str()?;
    resolve_href(origin, href)
}

pub fn resolve_href(origin: &str, href: &str) -> Option<String> {
    let base = Url::parse(origin).ok()?;
    let resolved = if href.starts_with("http://") || href.starts_with("https://") {
        Url::parse(href).ok()?
    } else {
        base.join(href).ok()?
    };
    // Enforce same-origin (and prevent https -> http downgrades) so Bearer tokens are never sent elsewhere.
    if resolved.origin() != base.origin() {
        warn!(
            expected = %base.origin().ascii_serialization(),
            got = %resolved.origin().ascii_serialization(),
            "Rejected cross-origin UCWA href"
        );
        return None;
    }
    Some(resolved.to_string())
}

fn parse_participant(fallback_id: &str, v: &Value) -> Participant {
    let id = v
        .get("uri")
        .or_else(|| v.get("id"))
        .and_then(Value::as_str)
        .unwrap_or(fallback_id)
        .to_string();
    let display_name = v
        .get("name")
        .or_else(|| v.get("displayName"))
        .and_then(Value::as_str)
        .unwrap_or("Participant")
        .to_string();
    let role_str = v.get("role").and_then(Value::as_str).unwrap_or("Attendee");
    let role = match role_str.to_ascii_lowercase().as_str() {
        "organizer" => ParticipantRole::Organizer,
        "leader" | "presenter" => ParticipantRole::Presenter,
        "guest" => ParticipantRole::Guest,
        _ => {
            if v.get("anonymous").and_then(Value::as_bool).unwrap_or(false) {
                ParticipantRole::Guest
            } else {
                ParticipantRole::Attendee
            }
        }
    };
    Participant {
        id,
        display_name,
        role,
        in_lobby: v.get("inLobby").and_then(Value::as_bool).unwrap_or(false),
        audio_muted: v
            .get("audioMuted")
            .and_then(Value::as_bool)
            .unwrap_or(false),
        video_active: v
            .get("videoActive")
            .and_then(Value::as_bool)
            .unwrap_or(false),
        screen_sharing: v
            .get("screenSharing")
            .and_then(Value::as_bool)
            .unwrap_or(false),
        video_msi: v
            .get("videoSourceId")
            .or_else(|| v.get("sourceId"))
            .and_then(|s| {
                s.as_u64()
                    .and_then(|n| u32::try_from(n).ok())
                    .or_else(|| s.as_str().and_then(|t| t.parse::<u32>().ok()))
            }),
    }
}

fn parse_chat_message(v: &Value, self_display_name: &str) -> Option<ChatMessage> {
    let text = v
        .get("text")
        .and_then(Value::as_str)
        .map(str::to_string)
        .or_else(|| {
            // Standard UCWA 2.0 encodes IM body in `_links.plainMessage.href` as `data:text/plain;charset=utf-8,<url-encoded>`
            v.pointer("/_links/plainMessage/href")
                .and_then(Value::as_str)
                .and_then(decode_data_uri_text)
        })?;

    let sender_name = v
        .get("senderName")
        .and_then(Value::as_str)
        .or_else(|| {
            v.pointer("/_links/participant/title")
                .and_then(Value::as_str)
        })
        .unwrap_or("Participant")
        .to_string();
    let sender_id = v
        .get("senderId")
        .and_then(Value::as_str)
        .or_else(|| {
            v.pointer("/_links/participant/href")
                .and_then(Value::as_str)
        })
        .unwrap_or("unknown")
        .to_string();
    let is_self = v
        .get("direction")
        .and_then(Value::as_str)
        .map(|d| d.eq_ignore_ascii_case("Outgoing"))
        .unwrap_or_else(|| sender_name == self_display_name);

    Some(ChatMessage {
        id: v
            .get("id")
            .and_then(Value::as_str)
            .map(str::to_string)
            .unwrap_or_else(|| Uuid::new_v4().to_string()),
        sender_id,
        sender_name,
        text,
        timestamp: Utc::now(),
        is_self,
    })
}

fn decode_data_uri_text(uri: &str) -> Option<String> {
    let parsed = data_url::DataUrl::process(uri).ok()?;
    let (bytes, _fragment) = parsed.decode_to_vec().ok()?;
    Some(String::from_utf8_lossy(&bytes).into_owned())
}

pub fn decode_data_uri_sdp(uri: &str) -> Option<String> {
    decode_data_uri_text(uri)
}
