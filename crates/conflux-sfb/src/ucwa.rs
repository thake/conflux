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
        let resp = self
            .http
            .get(ucwa_public_url)
            .header(reqwest::header::ACCEPT, "application/json")
            .send()
            .await?;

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

        let resp = self
            .http
            .post(parsed_token_url)
            .header(reqwest::header::ACCEPT, "application/json")
            .form(&form)
            .send()
            .await?;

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

        let payload = json!({
            "UserAgent": "SkypeForBusinessLinux/0.1.0",
            "EndpointId": Uuid::new_v4().to_string(),
            "Culture": "en-US",
            "DisplayName": display_name,
        });

        let resp = self
            .http
            .post(ucwa_public_url)
            .bearer_auth(&token.access_token)
            .header(reqwest::header::ACCEPT, "application/json")
            .header("X-MS-Namespace", "internal")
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
                .header("X-MS-Namespace", "internal")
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

        let resp = self
            .http
            .post(join_url)
            .bearer_auth(token)
            .header(reqwest::header::ACCEPT, "application/json")
            .header("X-MS-Namespace", "internal")
            .json(&payload)
            .send()
            .await?;

        if !resp.status().is_success() {
            let status = resp.status();
            let body = resp.text().await.unwrap_or_default();
            return Err(SfbError::Ucwa(format!(
                "joinOnlineMeeting failed ({status}): {body}"
            )));
        }
        Ok(())
    }

    /// Step 5: long-poll the UCWA 2.0 event channel (`_links.events.href`) and translate
    /// HAL+JSON `sender[].events[]` entries into high-level `MeetingEvent`s.
    pub async fn poll_events(
        &self,
        origin: &str,
        events_url: &str,
        token: &str,
        self_display_name: &str,
    ) -> Result<ParsedEventBatch> {
        let resp = self
            .http
            .get(events_url)
            .bearer_auth(token)
            .header(reqwest::header::ACCEPT, "application/json")
            .header("X-MS-Namespace", "internal")
            .send()
            .await?;

        if !resp.status().is_success() {
            let status = resp.status();
            let body = resp.text().await.unwrap_or_default();
            return Err(SfbError::Ucwa(format!(
                "UCWA event poll failed ({status}): {body}"
            )));
        }

        let body: Value = resp
            .json()
            .await
            .map_err(|e| SfbError::Ucwa(format!("invalid UCWA event batch JSON: {e}")))?;

        debug!(
            senders = body
                .get("sender")
                .and_then(serde_json::Value::as_array)
                .map_or(0, Vec::len),
            "UCWA 2.0 event batch"
        );

        let next_events_url = body
            .pointer("/_links/next/href")
            .and_then(Value::as_str)
            .and_then(|h| resolve_href(origin, h))
            .unwrap_or_else(|| events_url.to_string());

        let mut events = Vec::new();
        let mut discovered_add_messaging_url = None;
        let mut discovered_send_message_url = None;
        let mut discovered_set_is_typing_url = None;
        let mut discovered_add_audio_video_url = None;
        let mut discovered_audio_video_session_url = None;
        let mut discovered_application_sharing_url = None;
        let mut discovered_add_application_sharing_url = None;
        let mut discovered_stop_application_sharing_url = None;
        let mut discovered_application_sharing_session_url = None;
        let mut discovered_media_url = None;

        if let Some(senders) = body.get("sender").and_then(Value::as_array) {
            for sender in senders {
                let Some(ev_list) = sender.get("events").and_then(Value::as_array) else {
                    continue;
                };
                for ev in ev_list {
                    let rel = ev
                        .pointer("/link/rel")
                        .and_then(Value::as_str)
                        .unwrap_or_default();
                    let ev_type = ev.get("type").and_then(Value::as_str).unwrap_or_default();
                    let embedded = ev.get("_embedded");

                    match rel {
                        "onlineMeetingInvitation" | "conversation" => {
                            let resource = embedded
                                .and_then(|e| e.get(rel))
                                .or_else(|| embedded.and_then(|e| e.get("conversation")));
                            if let Some(res) = resource {
                                if let Some(sm) = res
                                    .pointer("/_embedded/messaging/_links/sendMessage/href")
                                    .or_else(|| res.pointer("/_links/sendMessage/href"))
                                    .and_then(Value::as_str)
                                    .and_then(|h| resolve_href(origin, h))
                                {
                                    discovered_send_message_url = Some(sm);
                                }
                                if let Some(sit) = res
                                    .pointer("/_embedded/messaging/_links/setIsTyping/href")
                                    .or_else(|| res.pointer("/_links/setIsTyping/href"))
                                    .and_then(Value::as_str)
                                    .and_then(|h| resolve_href(origin, h))
                                {
                                    discovered_set_is_typing_url = Some(sit);
                                }
                                if let Some(mu) = res
                                    .pointer("/_links/mediaNegotiation/href")
                                    .and_then(Value::as_str)
                                    .and_then(|h| resolve_href(origin, h))
                                {
                                    discovered_media_url = Some(mu);
                                }
                                if let Some(as_href) = res
                                    .pointer("/_links/applicationSharing/href")
                                    .and_then(Value::as_str)
                                    .and_then(|h| resolve_href(origin, h))
                                {
                                    discovered_application_sharing_url = Some(as_href);
                                }
                                if let Some(mods) =
                                    res.get("activeModalities").and_then(Value::as_array)
                                    && mods
                                        .iter()
                                        .any(|m| m.as_str() == Some("ApplicationSharing"))
                                {
                                    events.push(MeetingEvent::ScreenShareStarted {
                                        presenter_id: "presenter".into(),
                                        presenter_name: "Presenter".into(),
                                    });
                                }

                                let state =
                                    res.get("state").and_then(Value::as_str).unwrap_or_default();
                                match state {
                                    "InLobby" | "Connecting" => {
                                        let msg = res
                                            .get("lobbyMessage")
                                            .and_then(Value::as_str)
                                            .unwrap_or("Waiting in the lobby to be admitted...")
                                            .to_string();
                                        events.push(MeetingEvent::StateChanged(
                                            MeetingState::InLobby { message: msg },
                                        ));
                                    }
                                    "Connected" | "Conferenced" => {
                                        events.push(MeetingEvent::StateChanged(
                                            MeetingState::Connected,
                                        ));
                                    }
                                    "Disconnected" | "Failed" => {
                                        let reason = res
                                            .get("reason")
                                            .and_then(Value::as_str)
                                            .unwrap_or("Disconnected by host")
                                            .to_string();
                                        events.push(MeetingEvent::StateChanged(
                                            MeetingState::Denied { reason },
                                        ));
                                    }
                                    _ => {}
                                }
                            }
                        }
                        "messaging" => {
                            if let Some(sm) = embedded
                                .and_then(|e| e.pointer("/messaging/_links/sendMessage/href"))
                                .and_then(Value::as_str)
                                .and_then(|h| resolve_href(origin, h))
                            {
                                discovered_send_message_url = Some(sm);
                            }
                            if let Some(sit) = embedded
                                .and_then(|e| e.pointer("/messaging/_links/setIsTyping/href"))
                                .and_then(Value::as_str)
                                .and_then(|h| resolve_href(origin, h))
                            {
                                discovered_set_is_typing_url = Some(sit);
                            }
                            if let Some(am) = embedded
                                .and_then(|e| e.pointer("/messaging/_links/addMessaging/href"))
                                .and_then(Value::as_str)
                                .and_then(|h| resolve_href(origin, h))
                            {
                                discovered_add_messaging_url = Some(am);
                            }
                        }
                        "participantIsTyping" | "isTyping" => {
                            let res = embedded
                                .and_then(|e| e.get(rel))
                                .or_else(|| embedded.and_then(|e| e.get("participantIsTyping")));
                            let name = res
                                .and_then(|r| {
                                    r.pointer("/_embedded/participant/name")
                                        .or_else(|| r.pointer("/_links/participant/title"))
                                        .or_else(|| r.pointer("/_links/from/title"))
                                        .or_else(|| r.get("name"))
                                        .and_then(Value::as_str)
                                })
                                .or_else(|| ev.pointer("/link/title").and_then(Value::as_str))
                                .unwrap_or("Someone")
                                .to_string();
                            let is_typing = ev
                                .get("type")
                                .and_then(Value::as_str)
                                .map(|t| !t.eq_ignore_ascii_case("deleted"))
                                .unwrap_or(true);
                            events.push(MeetingEvent::TypingStatus {
                                participant_name: name,
                                is_typing,
                            });
                        }
                        "audioVideo" | "audioVideoInvitation" | "audioVideoNegotiation" => {
                            let av_res = embedded
                                .and_then(|e| e.get(rel))
                                .or_else(|| embedded.and_then(|e| e.get("audioVideo")))
                                .or_else(|| embedded.and_then(|e| e.get("audioVideoInvitation")))
                                .or_else(|| embedded.and_then(|e| e.get("audioVideoNegotiation")));
                            if let Some(av) = av_res {
                                if let Some(state) = av.get("state").and_then(Value::as_str) {
                                    let reason = av.get("reason");
                                    if state.eq_ignore_ascii_case("Failed") || reason.is_some() {
                                        warn!(rel, state, ?reason, "UCWA audioVideo status/error");
                                    } else if rel == "audioVideo"
                                        && state.eq_ignore_ascii_case("Connected")
                                    {
                                        info!(rel, state, "UCWA audioVideo Connected resource");
                                    } else {
                                        info!(rel, state, "UCWA audioVideo state update");
                                    }
                                }
                                if let Some(aav) = av
                                    .pointer("/_links/addAudioVideo/href")
                                    .and_then(Value::as_str)
                                    .and_then(|h| resolve_href(origin, h))
                                {
                                    discovered_add_audio_video_url = Some(aav);
                                }
                                if let Some(avs) = av
                                    .pointer("/_links/audioVideoSession/href")
                                    .and_then(Value::as_str)
                                    .and_then(|h| resolve_href(origin, h))
                                {
                                    discovered_audio_video_session_url = Some(avs);
                                }
                                if let Some(ans_href) = av
                                    .pointer("/_links/mediaAnswer/href")
                                    .and_then(Value::as_str)
                                    && let Some(sdp) = decode_data_uri_sdp(ans_href)
                                {
                                    events.push(MeetingEvent::AudioVideoNegotiated {
                                        sdp_answer: sdp,
                                    });
                                }
                            }
                        }
                        "participant" | "localParticipant" | "attendee" | "leader" => {
                            let in_rel =
                                ev.pointer("/in/rel").and_then(Value::as_str).unwrap_or("");
                            if in_rel == "typingParticipants" {
                                continue;
                            }
                            let part_val = embedded
                                .and_then(|e| e.get(rel))
                                .or_else(|| embedded.and_then(|e| e.get("participant")));
                            let id = ev
                                .pointer("/link/href")
                                .and_then(Value::as_str)
                                .unwrap_or("unknown")
                                .to_string();
                            if ev_type == "deleted" {
                                events.push(MeetingEvent::ParticipantLeft { participant_id: id });
                            } else if let Some(pv) = part_val {
                                let p = parse_participant(&id, pv);
                                if ev_type == "updated" {
                                    events.push(MeetingEvent::ParticipantUpdated(p));
                                } else {
                                    events.push(MeetingEvent::ParticipantJoined(p));
                                }
                            } else if let Some(title) = ev
                                .pointer("/link/title")
                                .and_then(Value::as_str)
                                .filter(|s| !s.is_empty())
                            {
                                // Real SfB 2019 often sends link-only participant events with `link.title` and `in.rel`
                                let role = match in_rel {
                                    "leaders" => ParticipantRole::Presenter,
                                    "attendees" => ParticipantRole::Attendee,
                                    _ => ParticipantRole::Attendee,
                                };
                                let p = Participant {
                                    id,
                                    display_name: title.to_string(),
                                    role,
                                    in_lobby: false,
                                    audio_muted: false,
                                    video_active: false,
                                    screen_sharing: false,
                                    video_msi: None,
                                };
                                events.push(MeetingEvent::ParticipantJoined(p));
                            }
                        }
                        "participantVideo" => {
                            let pv = embedded.and_then(|e| e.get("participantVideo"));
                            let href = ev
                                .pointer("/link/href")
                                .and_then(Value::as_str)
                                .unwrap_or("");
                            // Parent participant href is `.../participants/<id>` (strip `/video` suffix)
                            let participant_id = pv
                                .and_then(|v| {
                                    v.pointer("/_links/participant/href")
                                        .and_then(Value::as_str)
                                })
                                .unwrap_or_else(|| href.trim_end_matches("/video"))
                                .to_string();
                            let display_name = pv
                                .and_then(|v| {
                                    v.pointer("/_links/participant/title")
                                        .and_then(Value::as_str)
                                })
                                .map(str::to_string);
                            let msi = pv.and_then(|v| {
                                v.get("sourceId")
                                    .or_else(|| v.get("videoSourceId"))
                                    .and_then(|s| {
                                        s.as_u64().and_then(|n| u32::try_from(n).ok()).or_else(
                                            || s.as_str().and_then(|t| t.parse::<u32>().ok()),
                                        )
                                    })
                            });
                            let dir = pv
                                .and_then(|v| {
                                    v.get("videoDirection")
                                        .or_else(|| v.get("direction"))
                                        .and_then(Value::as_str)
                                })
                                .unwrap_or("");
                            let active = ev_type != "deleted"
                                && (dir.eq_ignore_ascii_case("SendOnly")
                                    || dir.eq_ignore_ascii_case("SendReceive")
                                    || (dir.is_empty() && msi.is_some()));
                            if !participant_id.is_empty() {
                                events.push(MeetingEvent::ParticipantVideoChanged {
                                    participant_id,
                                    display_name,
                                    video_msi: msi,
                                    active,
                                });
                            }
                        }
                        "message" => {
                            if let Some(mv) = embedded.and_then(|e| e.get("message"))
                                && let Some(chat) = parse_chat_message(mv, self_display_name)
                            {
                                events.push(MeetingEvent::ChatReceived(chat));
                            }
                        }
                        "applicationSharing"
                        | "applicationSharingInvitation"
                        | "applicationSharingNegotiation"
                        | "applicationSharingRenegotiation" => {
                            let as_res = embedded
                                .and_then(|e| e.get(rel))
                                .or_else(|| embedded.and_then(|e| e.get("applicationSharing")))
                                .or_else(|| {
                                    embedded.and_then(|e| e.get("applicationSharingInvitation"))
                                })
                                .or_else(|| {
                                    embedded.and_then(|e| e.get("applicationSharingNegotiation"))
                                })
                                .or_else(|| {
                                    embedded.and_then(|e| e.get("applicationSharingRenegotiation"))
                                });
                            if let Some(asv) = as_res {
                                if let Some(state) = asv.get("state").and_then(Value::as_str) {
                                    let reason = asv.get("reason");
                                    if state.eq_ignore_ascii_case("Failed") || reason.is_some() {
                                        warn!(
                                            rel,
                                            state,
                                            ?reason,
                                            "UCWA applicationSharing status/error"
                                        );
                                    } else {
                                        info!(rel, state, "UCWA applicationSharing state update");
                                    }
                                    let presenter = asv
                                        .get("presenterName")
                                        .and_then(Value::as_str)
                                        .unwrap_or("Presenter")
                                        .to_string();
                                    if state == "Connected" {
                                        events.push(MeetingEvent::ScreenShareStarted {
                                            presenter_id: presenter.clone(),
                                            presenter_name: presenter,
                                        });
                                    } else if state == "Disconnected" {
                                        events.push(MeetingEvent::ScreenShareStopped {
                                            presenter_id: presenter,
                                        });
                                    }
                                }
                                if let Some(aas) = asv
                                    .pointer("/_links/addScreenSharing/href")
                                    .or_else(|| asv.pointer("/_links/startScreenSharing/href"))
                                    .or_else(|| asv.pointer("/_links/addScreenViewing/href"))
                                    .or_else(|| asv.pointer("/_links/addApplicationSharing/href"))
                                    .and_then(Value::as_str)
                                    .and_then(|h| resolve_href(origin, h))
                                {
                                    discovered_add_application_sharing_url = Some(aas);
                                }
                                if let Some(stop_as) = asv
                                    .pointer("/_links/stopScreenSharing/href")
                                    .or_else(|| asv.pointer("/_links/stopScreenViewing/href"))
                                    .or_else(|| asv.pointer("/_links/stopApplicationSharing/href"))
                                    .and_then(Value::as_str)
                                    .and_then(|h| resolve_href(origin, h))
                                {
                                    discovered_stop_application_sharing_url = Some(stop_as);
                                }
                                if let Some(ass) = asv
                                    .pointer("/_links/applicationSharingSession/href")
                                    .and_then(Value::as_str)
                                    .and_then(|h| resolve_href(origin, h))
                                {
                                    discovered_application_sharing_session_url = Some(ass);
                                }
                                if let Some(ans_href) = asv
                                    .pointer("/_links/mediaAnswer/href")
                                    .and_then(Value::as_str)
                                    && let Some(sdp) = decode_data_uri_sdp(ans_href)
                                {
                                    events.push(MeetingEvent::ApplicationSharingNegotiated {
                                        sdp_answer: sdp,
                                    });
                                }
                            }
                        }
                        _ => {}
                    }
                }
            }
        }

        Ok(ParsedEventBatch {
            next_events_url,
            events,
            discovered_add_messaging_url,
            discovered_send_message_url,
            discovered_set_is_typing_url,
            discovered_add_audio_video_url,
            discovered_audio_video_session_url,
            discovered_application_sharing_url,
            discovered_add_application_sharing_url,
            discovered_stop_application_sharing_url,
            discovered_application_sharing_session_url,
            discovered_media_url,
        })
    }

    /// Escalates an admitted conversation to Audio/Video via UCWA 2.0 `addAudioVideo`
    /// (`POST .../communication/audioVideoInvitations?conversation=...`) with a Base64-encoded
    /// `data:application/sdp;base64,...` `mediaOffer`.
    pub async fn add_audio_video(
        &self,
        add_av_url: &str,
        token: &str,
        sdp_offer: &str,
    ) -> Result<()> {
        let sdp_b64 = B64.encode(sdp_offer.as_bytes());
        let payload = json!({
            "operationId": Uuid::new_v4().to_string(),
            "sessionContext": Uuid::new_v4().to_string(),
            "_links": {
                "mediaOffer": {
                    "href": format!("data:application/sdp;base64,{sdp_b64}")
                }
            }
        });
        let resp = self
            .http
            .post(add_av_url)
            .bearer_auth(token)
            .header(reqwest::header::ACCEPT, "application/json")
            .json(&payload)
            .send()
            .await?;
        if !resp.status().is_success() {
            let status = resp.status();
            let body = resp.text().await.unwrap_or_default();
            return Err(SfbError::MediaNegotiation(format!(
                "addAudioVideo failed ({status}): {body}"
            )));
        }
        info!("Sent UCWA addAudioVideo invitation with SDES-SRTP SDP offer");
        Ok(())
    }

    /// Sends a mid-call UCWA `audioVideoSession/renegotiations` SDP offer (e.g. toggling `m=video`
    /// between `a=sendrecv` and `a=recvonly` when starting or stopping the local camera).
    pub async fn renegotiate_audio_video(
        &self,
        renegotiations_url: &str,
        token: &str,
        sdp_offer: &str,
    ) -> Result<()> {
        let sep = if renegotiations_url.contains('?') {
            '&'
        } else {
            '?'
        };
        let url = format!("{renegotiations_url}{sep}operationId={}", Uuid::new_v4());
        let resp = self
            .http
            .post(&url)
            .bearer_auth(token)
            .header(reqwest::header::ACCEPT, "application/json")
            .header("X-MS-Namespace", "internal")
            .header(reqwest::header::CONTENT_TYPE, "application/sdp")
            .body(sdp_offer.to_string())
            .send()
            .await?;
        if !resp.status().is_success() {
            let status = resp.status();
            let body = resp.text().await.unwrap_or_default();
            return Err(SfbError::MediaNegotiation(format!(
                "audioVideo renegotiation failed ({status}): {body}"
            )));
        }
        info!(url = %url, "Sent UCWA audioVideoSession renegotiation SDP offer");
        Ok(())
    }

    /// Joins the conference's RDP `applicationSharing` modality (`viewer` role) via UCWA 2.0
    /// `addApplicationSharing` (`POST .../communication/applicationSharingInvitations?conversation=...`).
    pub async fn add_application_sharing(
        &self,
        add_as_url: &str,
        token: &str,
        sdp_offer: &str,
    ) -> Result<()> {
        let sdp_b64 = B64.encode(sdp_offer.as_bytes());
        let payload = json!({
            "operationId": Uuid::new_v4().to_string(),
            "sessionContext": Uuid::new_v4().to_string(),
            "_links": {
                "mediaOffer": {
                    "href": format!("data:application/sdp;base64,{sdp_b64}")
                }
            }
        });
        let resp = self
            .http
            .post(add_as_url)
            .bearer_auth(token)
            .header(reqwest::header::ACCEPT, "application/json")
            .header("X-MS-Namespace", "internal")
            .json(&payload)
            .send()
            .await?;
        if !resp.status().is_success() {
            let status = resp.status();
            let body = resp.text().await.unwrap_or_default();
            return Err(SfbError::MediaNegotiation(format!(
                "addApplicationSharing failed ({status}): {body}"
            )));
        }
        info!("Sent UCWA addApplicationSharing invitation (viewer SDP offer)");
        Ok(())
    }

    /// Sends a UCWA `applicationSharingSession/renegotiations` SDP offer (`a=connection:existing` +
    /// `a=remote-candidates`) right after ICE-TCP connects, matching the official SfB client.
    pub async fn renegotiate_application_sharing(
        &self,
        renegotiations_url: &str,
        token: &str,
        sdp_offer: &str,
    ) -> Result<()> {
        let sep = if renegotiations_url.contains('?') {
            '&'
        } else {
            '?'
        };
        let url = format!("{renegotiations_url}{sep}operationId={}", Uuid::new_v4());
        let resp = self
            .http
            .post(&url)
            .bearer_auth(token)
            .header(reqwest::header::ACCEPT, "application/json")
            .header("X-MS-Namespace", "internal")
            .header(reqwest::header::CONTENT_TYPE, "application/sdp")
            .body(sdp_offer.to_string())
            .send()
            .await?;
        if !resp.status().is_success() {
            let status = resp.status();
            let body = resp.text().await.unwrap_or_default();
            return Err(SfbError::MediaNegotiation(format!(
                "applicationSharing renegotiation failed ({status}): {body}"
            )));
        }
        info!(url = %url, "Sent UCWA applicationSharingSession renegotiation SDP offer");
        Ok(())
    }

    /// Terminates the active `applicationSharing` session (`POST .../applicationSharing/terminate`).
    pub async fn stop_application_sharing(&self, stop_url: &str, token: &str) -> Result<()> {
        let resp = self
            .http
            .post(stop_url)
            .bearer_auth(token)
            .header(reqwest::header::ACCEPT, "application/json")
            .header("X-MS-Namespace", "internal")
            .send()
            .await?;
        if !resp.status().is_success() {
            let status = resp.status();
            let body = resp.text().await.unwrap_or_default();
            return Err(SfbError::MediaNegotiation(format!(
                "stopApplicationSharing failed ({status}): {body}"
            )));
        }
        info!(url = %stop_url, "Terminated UCWA applicationSharing session");
        Ok(())
    }

    /// Enables the Messaging (IM / Meeting Chat) modality on an admitted conversation via `addMessaging`.
    pub async fn add_messaging(&self, add_messaging_url: &str, token: &str) -> Result<()> {
        let payload = json!({
            "operationId": Uuid::new_v4().to_string(),
        });
        let resp = self
            .http
            .post(add_messaging_url)
            .bearer_auth(token)
            .header(reqwest::header::ACCEPT, "application/json")
            .json(&payload)
            .send()
            .await?;
        if !resp.status().is_success() {
            let status = resp.status();
            let body = resp.text().await.unwrap_or_default();
            return Err(SfbError::Ucwa(format!(
                "addMessaging failed ({status}): {body}"
            )));
        }
        info!("Requested UCWA addMessaging modality for meeting chat");
        Ok(())
    }

    /// Fetches a UCWA conversation or modality resource (`GET`) to discover nested `_links`
    /// such as `sendMessage`, `audioVideo`, or `applicationSharing`.
    pub async fn fetch_resource(&self, url: &str, token: &str) -> Result<Value> {
        let resp = self
            .http
            .get(url)
            .bearer_auth(token)
            .header(reqwest::header::ACCEPT, "application/json")
            .header("X-MS-Namespace", "internal")
            .send()
            .await?;
        if !resp.status().is_success() {
            let status = resp.status();
            let body = resp.text().await.unwrap_or_default();
            return Err(SfbError::Ucwa(format!(
                "GET {url} failed ({status}): {body}"
            )));
        }
        resp.json::<Value>()
            .await
            .map_err(|e| SfbError::Ucwa(format!("invalid UCWA resource JSON from {url}: {e}")))
    }

    /// Sends a plain-text IM message to the UCWA `sendMessage` link (`Content-Type: text/plain`).
    pub async fn send_chat_plain(&self, send_url: &str, token: &str, text: &str) -> Result<()> {
        let resp = self
            .http
            .post(send_url)
            .bearer_auth(token)
            .header(reqwest::header::CONTENT_TYPE, "text/plain; charset=utf-8")
            .body(text.to_string())
            .send()
            .await?;

        if !resp.status().is_success() {
            let status = resp.status();
            let body = resp.text().await.unwrap_or_default();
            return Err(SfbError::Ucwa(format!(
                "UCWA sendMessage failed ({status}): {body}"
            )));
        }
        Ok(())
    }

    /// Sends a UCWA 2.0 `setIsTyping` notification (`POST <setIsTyping_url>`) so other
    /// meeting participants see that the local user is currently composing a chat message.
    pub async fn send_is_typing(&self, set_is_typing_url: &str, token: &str) -> Result<()> {
        let resp = self
            .http
            .post(set_is_typing_url)
            .bearer_auth(token)
            .header(reqwest::header::CONTENT_LENGTH, "0")
            .send()
            .await?;
        if !resp.status().is_success() {
            debug!(status = %resp.status(), "UCWA setIsTyping returned non-success");
        }
        Ok(())
    }

    /// Executes a UCWA 2.0 / C3P conference organizer action (`POST <action_url>`) such as
    /// `mute`, `unmute`, `muteAll`, `accept` (admit lobby), `reject` (deny lobby), `eject`,
    /// or `promote` (assign presenter).
    pub async fn post_organizer_action(
        &self,
        action_url: &str,
        token: &str,
        action_name: &str,
    ) -> Result<()> {
        let resp = self
            .http
            .post(action_url)
            .bearer_auth(token)
            .header(reqwest::header::CONTENT_LENGTH, "0")
            .send()
            .await?;
        if !resp.status().is_success() {
            let status = resp.status();
            let body = resp.text().await.unwrap_or_default();
            return Err(SfbError::Ucwa(format!(
                "UCWA organizer action '{action_name}' failed ({status}): {body}"
            )));
        }
        Ok(())
    }

    /// Fetches MRAS ([MS-TURN]) relay credentials from UCWA `mediaRelayAccessToken`.
    pub async fn fetch_media_relay_token(
        &self,
        relay_url: &str,
        token: &str,
    ) -> Result<MediaRelayAccessToken> {
        let resp = self
            .http
            .get(relay_url)
            .bearer_auth(token)
            .header(reqwest::header::ACCEPT, "application/json")
            .send()
            .await?;
        if !resp.status().is_success() {
            let status = resp.status();
            let body = resp.text().await.unwrap_or_default();
            return Err(SfbError::MediaNegotiation(format!(
                "mediaRelayAccessToken failed ({status}): {body}"
            )));
        }
        let raw: Value = resp
            .json()
            .await
            .map_err(|e| SfbError::MediaNegotiation(format!("invalid MRAS JSON: {e}")))?;
        debug!(
            has_username = raw
                .get("userName")
                .or_else(|| raw.get("username"))
                .and_then(serde_json::Value::as_str)
                .is_some_and(|s| !s.is_empty()),
            has_password = raw
                .get("password")
                .and_then(serde_json::Value::as_str)
                .is_some_and(|s| !s.is_empty()),
            "Fetched UCWA mediaRelayAccessToken"
        );

        let username = raw
            .get("userName")
            .or_else(|| raw.get("username"))
            .and_then(Value::as_str)
            .unwrap_or_default()
            .to_string();
        let password = raw
            .get("password")
            .and_then(Value::as_str)
            .unwrap_or_default()
            .to_string();
        let duration = raw.get("duration").and_then(Value::as_u64).unwrap_or(480);

        let mut relays = Vec::new();
        let relay_arr = raw
            .pointer("/_embedded/mediaRelay")
            .or_else(|| raw.get("relays"))
            .or_else(|| raw.get("mediaRelays"))
            .and_then(Value::as_array);
        if let Some(arr) = relay_arr {
            for r in arr {
                if let Some(host) = r
                    .get("hostName")
                    .or_else(|| r.get("hostname"))
                    .or_else(|| r.get("host"))
                    .and_then(Value::as_str)
                {
                    relays.push(crate::media_negotiation::MediaRelayEndpoint {
                        host_name: host.to_string(),
                        udp_port: r
                            .get("udpPort")
                            .or_else(|| r.get("udp"))
                            .and_then(Value::as_u64)
                            .map(|p| p as u16),
                        tcp_port: r
                            .get("tcpPort")
                            .or_else(|| r.get("tcp"))
                            .and_then(Value::as_u64)
                            .map(|p| p as u16),
                        location: r
                            .get("location")
                            .and_then(Value::as_str)
                            .map(str::to_string),
                    });
                }
            }
        }

        Ok(MediaRelayAccessToken {
            username,
            password,
            duration,
            relays,
        })
    }

    /// Fetches UCWA `mediaPolicies` (allowed audio/video/VbSS settings).
    pub async fn fetch_media_policies(
        &self,
        policies_url: &str,
        token: &str,
    ) -> Result<MediaPolicies> {
        let resp = self
            .http
            .get(policies_url)
            .bearer_auth(token)
            .header(reqwest::header::ACCEPT, "application/json")
            .send()
            .await?;
        if !resp.status().is_success() {
            let status = resp.status();
            let body = resp.text().await.unwrap_or_default();
            return Err(SfbError::MediaNegotiation(format!(
                "mediaPolicies failed ({status}): {body}"
            )));
        }
        let raw: Value = resp
            .json()
            .await
            .map_err(|e| SfbError::MediaNegotiation(format!("invalid mediaPolicies JSON: {e}")))?;
        debug!(?raw, "Fetched UCWA mediaPolicies");
        Ok(MediaPolicies {
            allow_ip_audio: raw
                .get("allowIPAudio")
                .or_else(|| raw.get("audio"))
                .and_then(|v| {
                    v.as_bool()
                        .or_else(|| v.as_str().map(|s| s.eq_ignore_ascii_case("Enabled")))
                }),
            allow_ip_video: raw
                .get("allowIPVideo")
                .or_else(|| raw.get("video"))
                .and_then(|v| {
                    v.as_bool()
                        .or_else(|| v.as_str().map(|s| s.eq_ignore_ascii_case("Enabled")))
                }),
            max_video_rate_allowed: raw
                .get("maxVideoRateAllowed")
                .and_then(Value::as_str)
                .map(str::to_string),
            raw,
        })
    }

    /// Negotiates media SDP / MRAS TURN credentials (when exposed by server/mock).
    pub async fn negotiate_media(
        &self,
        media_url: &str,
        token: &str,
        req: &MediaNegotiationRequest,
    ) -> Result<MediaNegotiationResponse> {
        let resp = self
            .http
            .post(media_url)
            .bearer_auth(token)
            .json(req)
            .send()
            .await?;
        if !resp.status().is_success() {
            let status = resp.status();
            let body = resp.text().await.unwrap_or_default();
            return Err(SfbError::MediaNegotiation(format!(
                "media negotiation failed ({status}): {body}"
            )));
        }
        resp.json::<MediaNegotiationResponse>()
            .await
            .map_err(|e| SfbError::MediaNegotiation(format!("invalid media answer: {e}")))
    }

    /// Cleanly deletes the UCWA 2.0 application resource (`DELETE <app_self_url>`).
    pub async fn delete_application(&self, app_self_url: &str, token: &str) -> Result<()> {
        let resp = self
            .http
            .delete(app_self_url)
            .bearer_auth(token)
            .send()
            .await?;
        if !resp.status().is_success() && resp.status().as_u16() != 404 {
            let status = resp.status();
            let body = resp.text().await.unwrap_or_default();
            return Err(SfbError::Ucwa(format!(
                "delete UCWA application failed ({status}): {body}"
            )));
        }
        Ok(())
    }
}

/// Parses `WWW-Authenticate: MsRtcOAuth href="https://.../WebTicket/oauthtoken",grant_type="urn:microsoft.rtc:anonmeeting"`.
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

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn parses_real_msrtcoauth_header() {
        let hdr = r#"MsRtcOAuth href="https://webext.example.com/WebTicket/oauthtoken",grant_type="urn:microsoft.rtc:anonmeeting""#;
        let parsed = parse_msrtcoauth_header(hdr).unwrap();
        assert_eq!(
            parsed.token_url,
            "https://webext.example.com/WebTicket/oauthtoken"
        );
        assert_eq!(parsed.grant_type, "urn:microsoft.rtc:anonmeeting");
    }

    #[test]
    fn decodes_ucwa_plain_message_data_uri() {
        let uri = "data:text/plain;charset=utf-8,Hello%20from%20SfB%202019%21%201+1%20%F0%9F%9A%80";
        assert_eq!(
            decode_data_uri_text(uri).as_deref(),
            Some("Hello from SfB 2019! 1+1 🚀")
        );
    }

    #[test]
    fn decodes_ucwa_base64_utf8_and_sdp_data_uris() {
        // Base64 UTF-8 with umlauts & emoji + trailing newline
        let msg = "Grüße aus München 🎉👍";
        let b64_msg = B64.encode(msg.as_bytes());
        let uri = format!("data:text/plain;charset=utf-8;base64,{b64_msg}\n");
        assert_eq!(decode_data_uri_text(&uri).as_deref(), Some(msg));

        // Base64 SDP with '+' and '=' in inline SRTP key
        let sdp = "v=0\r\nm=audio 50004 RTP/SAVP 9\r\na=crypto:2 AES_CM_128_HMAC_SHA1_80 inline:abc+def/ghi=123|2^31|1:1\r\n";
        let b64_sdp = B64.encode(sdp.as_bytes());
        let sdp_uri = format!("data:application/sdp;charset=utf-8;base64,{b64_sdp}");
        assert_eq!(decode_data_uri_sdp(&sdp_uri).as_deref(), Some(sdp));

        // Plain percent-encoded SDP preserving literal '+' and '=' in crypto key
        let plain_sdp_uri = "data:application/sdp;charset=utf-8,v=0%0D%0Aa=crypto:2%20inline:a+b=c";
        assert_eq!(
            decode_data_uri_sdp(plain_sdp_uri).as_deref(),
            Some("v=0\r\na=crypto:2 inline:a+b=c")
        );

        // Empty payload and malformed non-data URI
        assert_eq!(
            decode_data_uri_text("data:text/plain;charset=utf-8,").as_deref(),
            Some("")
        );
        assert_eq!(decode_data_uri_text("not-a-data-uri"), None);
    }

    #[tokio::test]
    async fn polls_real_sfb_event_batch_for_video_msi_typing_participants_screenshare_and_lobby_denied()
     {
        use tokio::io::{AsyncReadExt, AsyncWriteExt};
        use tokio::net::TcpListener;

        let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
        let addr = listener.local_addr().unwrap();
        let origin = format!("http://{addr}");

        let sdp_b64 = B64.encode(b"v=0\r\nm=applicationsharing 50443 TCP/RTP/SAVP 127\r\n");
        let events_json = serde_json::json!({
            "_links": { "next": { "href": "/ucwa/events?ack=2" } },
            "sender": [{
                "events": [
                    {
                        "type": "updated",
                        "link": { "rel": "messaging", "href": "/ucwa/messaging" },
                        "_embedded": {
                            "messaging": {
                                "_links": {
                                    "sendMessage": { "href": "/ucwa/messaging/sendMessage" },
                                    "setIsTyping": { "href": "/ucwa/messaging/setIsTyping" }
                                }
                            }
                        }
                    },
                    {
                        "type": "added",
                        "link": { "rel": "participantIsTyping", "href": "/ucwa/typing/1", "title": "Anna Weber" },
                        "_embedded": {
                            "participantIsTyping": {
                                "_embedded": { "participant": { "name": "Anna Weber" } }
                            }
                        }
                    },
                    {
                        "type": "deleted",
                        "link": { "rel": "participantIsTyping", "href": "/ucwa/typing/2", "title": "Lukas Becker" }
                    },
                    {
                        "type": "updated",
                        "link": { "rel": "participantVideo", "href": "/ucwa/participants/p1/video" },
                        "_embedded": {
                            "participantVideo": {
                                "videoSourceId": 4828,
                                "videoDirection": "SendReceive",
                                "_links": {
                                    "participant": { "title": "Anna Weber", "href": "/ucwa/participants/p1" }
                                }
                            }
                        }
                    },
                    {
                        "type": "deleted",
                        "link": { "rel": "participantVideo", "href": "/ucwa/participants/p3/video" }
                    },
                    {
                        "type": "deleted",
                        "link": { "rel": "participant", "href": "/ucwa/participants/p2" }
                    },
                    {
                        "type": "updated",
                        "link": { "rel": "applicationSharing", "href": "/ucwa/as" },
                        "_embedded": {
                            "applicationSharing": {
                                "state": "Connected",
                                "presenterName": "Anna Weber",
                                "_links": {
                                    "addApplicationSharing": { "href": "/ucwa/as/add" },
                                    "stopApplicationSharing": { "href": "/ucwa/as/stop" },
                                    "applicationSharingSession": { "href": "/ucwa/as/session" },
                                    "mediaAnswer": { "href": format!("data:application/sdp;charset=utf-8;base64,{sdp_b64}") }
                                }
                            }
                        }
                    },
                    {
                        "type": "updated",
                        "link": { "rel": "applicationSharing", "href": "/ucwa/as" },
                        "_embedded": {
                            "applicationSharing": {
                                "state": "Disconnected",
                                "presenterName": "Anna Weber"
                            }
                        }
                    },
                    {
                        "type": "completed",
                        "link": { "rel": "onlineMeetingInvitation", "href": "/ucwa/inv" },
                        "_embedded": {
                            "onlineMeetingInvitation": {
                                "state": "Failed",
                                "reason": "DeniedByOrganizer"
                            }
                        }
                    }
                ]
            }]
        })
        .to_string();

        let server = tokio::spawn(async move {
            for _ in 0..2 {
                let Ok((mut sock, _)) = listener.accept().await else {
                    break;
                };
                let mut buf = vec![0u8; 4096];
                let n = sock.read(&mut buf).await.unwrap_or(0);
                let req = String::from_utf8_lossy(&buf[..n]);
                let body = if req.starts_with("GET /ucwa/events") {
                    events_json.as_str()
                } else {
                    "{}"
                };
                let resp = format!(
                    "HTTP/1.1 200 OK\r\nContent-Type: application/json\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{}",
                    body.len(),
                    body
                );
                let _ = sock.write_all(resp.as_bytes()).await;
            }
        });

        let ucwa = UcwaClient::new(reqwest::Client::new());
        let batch = ucwa
            .poll_events(
                &origin,
                &format!("{origin}/ucwa/events?ack=1"),
                "tok",
                "Felix Wagner",
            )
            .await
            .unwrap();

        assert_eq!(batch.next_events_url, format!("{origin}/ucwa/events?ack=2"));
        assert_eq!(
            batch.discovered_send_message_url.as_deref(),
            Some(format!("{origin}/ucwa/messaging/sendMessage").as_str())
        );
        assert_eq!(
            batch.discovered_set_is_typing_url.as_deref(),
            Some(format!("{origin}/ucwa/messaging/setIsTyping").as_str())
        );
        assert!(batch.discovered_add_application_sharing_url.is_some());
        assert!(batch.discovered_stop_application_sharing_url.is_some());
        assert!(batch.discovered_application_sharing_session_url.is_some());

        assert!(batch.events.iter().any(|e| matches!(
            e,
            MeetingEvent::TypingStatus { participant_name, is_typing: true } if participant_name == "Anna Weber"
        )));
        assert!(batch.events.iter().any(|e| matches!(
            e,
            MeetingEvent::TypingStatus { participant_name, is_typing: false } if participant_name == "Lukas Becker"
        )));
        assert!(batch.events.iter().any(|e| matches!(
            e,
            MeetingEvent::ParticipantVideoChanged {
                video_msi: Some(4828),
                active: true,
                ..
            }
        )));
        assert!(batch.events.iter().any(|e| matches!(
            e,
            MeetingEvent::ParticipantVideoChanged { participant_id, active: false, .. } if participant_id.contains("p3")
        )));
        assert!(batch.events.iter().any(|e| matches!(
            e,
            MeetingEvent::ParticipantLeft { participant_id } if participant_id.contains("p2")
        )));
        assert!(batch.events.iter().any(|e| matches!(
            e,
            MeetingEvent::ScreenShareStarted { presenter_name, .. } if presenter_name == "Anna Weber"
        )));
        assert!(
            batch
                .events
                .iter()
                .any(|e| matches!(e, MeetingEvent::ScreenShareStopped { .. }))
        );
        assert!(batch.events.iter().any(|e| matches!(
            e,
            MeetingEvent::ApplicationSharingNegotiated { sdp_answer } if sdp_answer.contains("m=applicationsharing")
        )));
        assert!(batch.events.iter().any(|e| matches!(
            e,
            MeetingEvent::StateChanged(MeetingState::Denied { reason }) if reason.contains("DeniedByOrganizer")
        )));

        // Also exercise send_is_typing POST against the mock server
        ucwa.send_is_typing(&format!("{origin}/ucwa/messaging/setIsTyping"), "tok")
            .await
            .unwrap();
        let _ = server.await;
    }
}
