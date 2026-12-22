use super::*;

pub(super) enum PushAction {
    Continue,
    SessionEnded,
    CallMove(String),
}

/// Parses CMS `data` payloads which may be EITHER a JSON-encoded string (real CMS Web Bridge 3
/// behavior for `PUT /api/call/participants/{guid}`, `PUT /api/call/messageBoard/{guid}`,
/// `PUT /api/call/info/`) OR a direct JSON object.
fn parse_cms_json_data(data: Option<&Value>) -> Option<Value> {
    let val = data?;
    if let Some(s) = val.as_str() {
        serde_json::from_str::<Value>(s).ok()
    } else if val.is_object() || val.is_array() {
        Some(val.clone())
    } else {
        None
    }
}

pub(super) fn handle_server_push(
    method: &str,
    path: &str,
    data: Option<&Value>,
    events_tx: &broadcast::Sender<CmsEvent>,
    in_lobby: &mut bool,
) -> PushAction {
    match (method, path) {
        ("POST", "/api/call/description/answer") => {
            if let Some(sdp) = data.and_then(|d| d.get("SDP")).and_then(Value::as_str) {
                let _ = events_tx.send(CmsEvent::RemoteSdpAnswer {
                    sdp: sdp.to_string(),
                });
            }
        }
        ("POST", "/api/call/streams/advertisement") => {
            info!(payload = ?data, "CMS pushed /api/call/streams/advertisement");
            if let Some(streams_val) = data.and_then(|d| d.get("streams")) {
                match serde_json::from_value::<Vec<CmsStreamAdvertisement>>(streams_val.clone()) {
                    Ok(streams) => {
                        let _ = events_tx.send(CmsEvent::StreamsAdvertised { streams });
                    }
                    Err(e) => {
                        warn!(error = %e, raw = %streams_val, "Failed to parse CMS streams/advertisement");
                    }
                }
            }
        }
        ("POST", "/api/call/streams/selection") => {
            if let Some(streams) = data
                .and_then(|d| d.get("streams"))
                .and_then(Value::as_array)
            {
                let extended_video_active = streams.iter().any(|s| {
                    s.get("purpose").and_then(Value::as_str) == Some("Extended")
                        && s.get("video").and_then(Value::as_bool).unwrap_or(false)
                });
                let _ = events_tx.send(CmsEvent::ServerStreamSelection {
                    extended_video_active,
                });
            }
        }
        ("POST", "/api/call/participation/status") => {
            if let Some(d) = data {
                let audio_blocked = d
                    .get("audioRemotelyBlocked")
                    .and_then(Value::as_bool)
                    .unwrap_or(false);
                let video_blocked = d
                    .get("videoRemotelyBlocked")
                    .and_then(Value::as_bool)
                    .unwrap_or(false);
                let awaiting_activation = d
                    .get("awaitingActivation")
                    .and_then(Value::as_bool)
                    .unwrap_or(false);
                let _ = events_tx.send(CmsEvent::RemoteMediaBlocked {
                    audio_blocked,
                    video_blocked,
                    awaiting_activation,
                });
                if awaiting_activation && !*in_lobby {
                    *in_lobby = true;
                    let _ = events_tx.send(CmsEvent::StateChanged(CmsSessionState::InLobby));
                } else if !awaiting_activation && *in_lobby {
                    *in_lobby = false;
                    let _ = events_tx.send(CmsEvent::StateChanged(CmsSessionState::Connected));
                }
            }
        }
        ("POST", "/api/call/session/end") => {
            let reason = data
                .and_then(|d| d.get("disconnectReason"))
                .and_then(Value::as_str)
                .map(ToString::to_string);
            let _ = events_tx.send(CmsEvent::SessionEnded { reason });
            return PushAction::SessionEnded;
        }
        ("POST", "/api/call/session/move") => {
            if let Some(jwt) = data.and_then(|d| d.get("jwt")).and_then(Value::as_str) {
                let _ = events_tx.send(CmsEvent::CallMove {
                    jwt: jwt.to_string(),
                });
                return PushAction::CallMove(jwt.to_string());
            }
        }
        ("PUT", "/api/call/info/") | ("PUT", "/api/call/info") => {
            if let Some(parsed) = parse_cms_json_data(data)
                && let Ok(info) = serde_json::from_value::<CmsCallInfo>(parsed)
            {
                let _ = events_tx.send(CmsEvent::CallInfoUpdated(info));
            }
        }
        ("PUT", p) if p.starts_with("/api/call/participants/") => {
            let guid = p.trim_start_matches("/api/call/participants/").to_string();
            if let Some(parsed) = parse_cms_json_data(data)
                && let Ok(mut participant) = serde_json::from_value::<CmsParticipant>(parsed)
            {
                participant.guid = guid;
                let _ = events_tx.send(CmsEvent::ParticipantUpsert(participant));
            }
        }
        ("DELETE", p) if p.starts_with("/api/call/participants/") => {
            let guid = p.trim_start_matches("/api/call/participants/").to_string();
            let _ = events_tx.send(CmsEvent::ParticipantRemoved { guid });
        }
        ("PUT", p)
            if p.starts_with("/api/call/messageBoard/")
                || p.starts_with("/api/call/directedmessage/") =>
        {
            let is_direct = p.starts_with("/api/call/directedmessage/");
            let message_guid = p.rsplit('/').next().unwrap_or_default().to_string();
            if let Some(parsed) = parse_cms_json_data(data) {
                let body = parsed
                    .get("body")
                    .and_then(Value::as_str)
                    .unwrap_or_default()
                    .to_string();
                if !body.is_empty() {
                    let participant_guid = parsed
                        .get("participantGuid")
                        .and_then(Value::as_str)
                        .unwrap_or_default()
                        .to_string();
                    let username = parsed
                        .get("username")
                        .and_then(Value::as_str)
                        .unwrap_or_default()
                        .to_string();
                    let display_name = parsed
                        .get("displayName")
                        .and_then(Value::as_str)
                        .unwrap_or("Participant")
                        .to_string();
                    let timestamp = parsed
                        .get("timestamp")
                        .and_then(Value::as_str)
                        .and_then(|s| DateTime::parse_from_rfc3339(s).ok())
                        .map(|dt| dt.with_timezone(&Utc))
                        .unwrap_or_else(Utc::now);
                    let _ = events_tx.send(CmsEvent::ChatMessage(CmsChatMessage {
                        message_guid,
                        participant_guid,
                        username,
                        display_name,
                        body,
                        timestamp,
                        is_direct,
                    }));
                }
            }
        }
        _ => {
            debug!(method, path, "Unhandled CMS Web Bridge 3 server push");
        }
    }
    PushAction::Continue
}

/// Builds a default CMS stream selection matching an advertised stream list.
pub fn build_default_stream_selection(
    advertised: &[CmsStreamAdvertisement],
    want_audio: bool,
    want_video: bool,
    want_presentation: bool,
) -> Vec<CmsStreamSelection> {
    let mut selections = Vec::new();
    for adv in advertised {
        let has_audio = adv
            .audio_stream_identifier
            .as_deref()
            .is_some_and(|s| !s.is_empty());
        let has_video = adv
            .video_stream_identifier
            .as_deref()
            .is_some_and(|s| !s.is_empty());
        match adv.purpose {
            CmsStreamPurpose::Main => {
                let audio = want_audio && has_audio;
                let video = want_video && has_video;
                if audio || video {
                    let layout = if video {
                        adv.layouts
                            .iter()
                            .find(|l| {
                                matches!(
                                    l.as_str(),
                                    "Default" | "All equal" | "Overlaid" | "Speaker only"
                                )
                            })
                            .or_else(|| adv.layouts.first())
                            .cloned()
                            .unwrap_or_else(|| "Default".to_string())
                    } else {
                        String::new()
                    };
                    selections.push(CmsStreamSelection {
                        purpose: CmsStreamPurpose::Main,
                        audio,
                        video,
                        layout,
                        width: 1280,
                        height: 720,
                        background_colour: "F2F4F5".to_string(),
                        no_go: Vec::new(),
                    });
                }
            }
            CmsStreamPurpose::Extended => {
                let video = want_presentation && has_video;
                if video {
                    let layout = adv
                        .layouts
                        .iter()
                        .find(|l| l.eq_ignore_ascii_case("Presentation"))
                        .or_else(|| adv.layouts.first())
                        .cloned()
                        .unwrap_or_else(|| "Presentation".to_string());
                    selections.push(CmsStreamSelection {
                        purpose: CmsStreamPurpose::Extended,
                        audio: false,
                        video: true,
                        layout,
                        width: 1920,
                        height: 1080,
                        background_colour: "F2F4F5".to_string(),
                        no_go: Vec::new(),
                    });
                }
            }
        }
    }
    selections
}
