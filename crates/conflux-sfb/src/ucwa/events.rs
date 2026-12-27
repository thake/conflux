use super::*;

/// Initial UCWA `/events` long-poll timeout (seconds), matching the official SfB client (`ack=1`).
pub const INITIAL_EVENTS_TIMEOUT_SECS: u64 = 180;
/// Steady-state UCWA `/events` long-poll timeout (seconds), matching the official SfB client (`ack>=2`).
pub const STEADY_EVENTS_TIMEOUT_SECS: u64 = 900;

/// Appends standard UCWA 2.0 long-poll query parameters (`low=5&medium=5&timeout=<secs>`)
/// to an `/events` URL while preserving existing query segments verbatim (avoiding re-encoding
/// opaque server `key=` tokens). Replaces any pre-existing `timeout=` parameter cleanly.
pub fn append_events_long_poll_params(events_url: &str, timeout_secs: u64) -> String {
    let Ok(mut parsed) = Url::parse(events_url) else {
        return events_url.to_string();
    };
    let raw_query = parsed.query().unwrap_or("");
    let mut parts: Vec<String> = Vec::new();
    let mut has_low = false;
    let mut has_medium = false;
    if !raw_query.is_empty() {
        for seg in raw_query.split('&').filter(|s| !s.is_empty()) {
            let key = seg.split('=').next().unwrap_or("");
            if key.eq_ignore_ascii_case("timeout") {
                continue;
            }
            if key.eq_ignore_ascii_case("low") {
                has_low = true;
            } else if key.eq_ignore_ascii_case("medium") {
                has_medium = true;
            }
            parts.push(seg.to_string());
        }
    }
    if !has_low {
        parts.push("low=5".to_string());
    }
    if !has_medium {
        parts.push("medium=5".to_string());
    }
    parts.push(format!("timeout={timeout_secs}"));
    parsed.set_query(Some(&parts.join("&")));
    parsed.to_string()
}

impl UcwaClient {
    pub async fn poll_events(
        &self,
        origin: &str,
        events_url: &str,
        auth: &UcwaAuth,
        self_display_name: &str,
    ) -> Result<ParsedEventBatch> {
        self.poll_events_with_timeout(
            origin,
            events_url,
            auth,
            self_display_name,
            INITIAL_EVENTS_TIMEOUT_SECS,
        )
        .await
    }

    pub async fn poll_events_with_timeout(
        &self,
        origin: &str,
        events_url: &str,
        auth: &UcwaAuth,
        self_display_name: &str,
        timeout_secs: u64,
    ) -> Result<ParsedEventBatch> {
        let poll_url = append_events_long_poll_params(events_url, timeout_secs);
        let resp = with_ucwa_referer(
            auth.apply(self.http.get(&poll_url))
                .header(reqwest::header::ACCEPT, "application/json"),
            &poll_url,
        )
        .timeout(std::time::Duration::from_secs(
            timeout_secs.saturating_add(30),
        ))
        .send()
        .await?;

        let status = resp.status();
        let raw_body = read_response_text_limited(resp, MAX_UCWA_BODY_BYTES).await?;
        if !status.is_success() {
            return Err(SfbError::Ucwa(format!(
                "UCWA event poll failed ({status}): {}",
                truncate_error_excerpt(&raw_body)
            )));
        }

        let body: Value = serde_json::from_str(&raw_body)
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
        let mut discovered_conversation_url = None;
        let mut discovered_enable_audience_mute_lock_url = None;
        let mut discovered_local_participant_href = None;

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
                                if rel == "conversation" {
                                    if let Some(ch) = res
                                        .pointer("/_links/self/href")
                                        .or_else(|| ev.pointer("/link/href"))
                                        .and_then(Value::as_str)
                                        .and_then(|h| resolve_href(origin, h))
                                    {
                                        discovered_conversation_url = Some(ch);
                                    }
                                    if let Some(lock_h) = res
                                        .pointer("/_links/enableAudienceMuteLock/href")
                                        .and_then(Value::as_str)
                                        .and_then(|h| resolve_href(origin, h))
                                    {
                                        discovered_enable_audience_mute_lock_url = Some(lock_h);
                                    }
                                    if let Some(lp) = res
                                        .pointer("/_links/localParticipant/href")
                                        .and_then(Value::as_str)
                                        .map(str::trim)
                                        .filter(|s| !s.is_empty())
                                    {
                                        discovered_local_participant_href = Some(lp.to_string());
                                    }
                                }
                                if let Some(mods) =
                                    res.get("activeModalities").and_then(Value::as_array)
                                    && mods
                                        .iter()
                                        .any(|m| m.as_str() == Some("ApplicationSharing"))
                                {
                                    if let Some(as_href) = res
                                        .pointer("/_links/applicationSharing/href")
                                        .and_then(Value::as_str)
                                        .and_then(|h| resolve_href(origin, h))
                                    {
                                        discovered_application_sharing_url = Some(as_href);
                                    }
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
                        "participant" | "localParticipant" | "attendee" | "leader"
                        | "typingParticipant" => {
                            let in_rel =
                                ev.pointer("/in/rel").and_then(Value::as_str).unwrap_or("");
                            // Real SfB 2019/SE UCWA signals typing notifications by adding/deleting
                            // participant links inside `in.rel == "typingParticipants"`.
                            if in_rel == "typingParticipants" || rel == "typingParticipant" {
                                let name = embedded
                                    .and_then(|e| e.get(rel).or_else(|| e.get("participant")))
                                    .and_then(|r| r.get("name").and_then(Value::as_str))
                                    .or_else(|| ev.pointer("/link/title").and_then(Value::as_str))
                                    .map(str::trim)
                                    .filter(|s| !s.is_empty())
                                    .unwrap_or("Someone")
                                    .to_string();
                                let is_typing = !ev_type.eq_ignore_ascii_case("deleted");
                                events.push(MeetingEvent::TypingStatus {
                                    participant_name: name,
                                    is_typing,
                                });
                                continue;
                            }
                            // Ignore modality-scoped participant collections — they signal modality
                            // membership rather than roster join/leave/role changes and would
                            // otherwise overwrite Presenter -> Attendee or fire spurious
                            // ParticipantLeft.
                            if matches!(
                                in_rel,
                                "messagingParticipants"
                                    | "audioVideoParticipants"
                                    | "applicationSharingParticipants"
                                    | "dataCollaborationParticipants"
                                    | "phoneAudioParticipants"
                            ) {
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
                                // Role promotions remove from `attendees` and add to `leaders`
                                // (and lobby admissions remove from `lobby`); only treat removal
                                // from the conversation's main roster or explicit `participant`
                                // deletion as leaving the meeting.
                                if matches!(in_rel, "" | "participants" | "leaders" | "attendees")
                                    && !(in_rel == "attendees" && rel == "attendee")
                                {
                                    events
                                        .push(MeetingEvent::ParticipantLeft { participant_id: id });
                                }
                            } else if let Some(pv) = part_val {
                                let p = parse_participant(&id, pv);
                                if ev_type == "updated" {
                                    events.push(MeetingEvent::ParticipantUpdated(p));
                                } else {
                                    events.push(MeetingEvent::ParticipantJoined(p));
                                }
                            } else if let Some(title_opt) = ev
                                .pointer("/link/title")
                                .and_then(Value::as_str)
                                .map(str::trim)
                                .filter(|s| !s.is_empty())
                                .map(Some)
                                .or_else(|| {
                                    // Real SfB 2019/SE sends link-only participant events with
                                    // `title: ""` for AD users whose DisplayName attribute is
                                    // blank (e.g. `sip:organizer@sfb.lab`); still emit them so
                                    // `event_loop` can resolve their SIP URI via GET.
                                    if matches!(
                                        in_rel,
                                        "leaders" | "attendees" | "lobby" | "participants"
                                    ) && id.starts_with('/')
                                    {
                                        Some(None)
                                    } else {
                                        None
                                    }
                                })
                            {
                                let title = title_opt.unwrap_or("");
                                debug!(
                                    rel,
                                    in_rel, ev_type, title, "UCWA link-only participant event"
                                );
                                // Real SfB 2019/SE often sends link-only participant events with
                                // `link.title` and `in.rel` (`leaders` / `attendees` / `lobby`).
                                let role = match in_rel {
                                    "leaders" => ParticipantRole::Presenter,
                                    "attendees" => ParticipantRole::Attendee,
                                    _ => ParticipantRole::Attendee,
                                };
                                let in_lobby = in_rel == "lobby";
                                let p = Participant {
                                    id,
                                    display_name: title.to_string(),
                                    role,
                                    in_lobby,
                                    audio_muted: false,
                                    video_active: false,
                                    screen_sharing: false,
                                    video_msi: None,
                                };
                                events.push(MeetingEvent::ParticipantJoined(p));
                            }
                        }
                        "participantAudio" => {
                            let pa = embedded.and_then(|e| e.get("participantAudio"));
                            let href = ev
                                .pointer("/link/href")
                                .and_then(Value::as_str)
                                .unwrap_or("");
                            let participant_id = pa
                                .and_then(|v| {
                                    v.pointer("/_links/participant/href")
                                        .and_then(Value::as_str)
                                })
                                .unwrap_or_else(|| href.trim_end_matches("/audio"))
                                .to_string();
                            if !participant_id.is_empty()
                                && let Some(audio_muted) = pa
                                    .and_then(|v| v.get("audioMuted").or_else(|| v.get("muted")))
                                    .and_then(Value::as_bool)
                            {
                                events.push(MeetingEvent::ParticipantAudioChanged {
                                    participant_id,
                                    audio_muted,
                                });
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
                                .map(str::trim)
                                .filter(|s| !s.is_empty())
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
                            // When UCWA omits `_embedded.participantVideo` on an `added`/`updated`
                            // link event (standard for participants already streaming video before
                            // we join), emit `active = true, video_msi = None` so `event_loop.rs`
                            // fetches `{pid}/video` to resolve `videoDirection` and `sourceId`.
                            let active = ev_type != "deleted"
                                && (dir.eq_ignore_ascii_case("SendOnly")
                                    || dir.eq_ignore_ascii_case("SendReceive")
                                    || (dir.is_empty() && (msi.is_some() || pv.is_none())));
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
                        "participantApplicationSharing" => {
                            let pas = embedded.and_then(|e| e.get("participantApplicationSharing"));
                            let href = ev
                                .pointer("/link/href")
                                .and_then(Value::as_str)
                                .unwrap_or("");
                            info!(
                                ev_type,
                                %href,
                                embedded = ?pas,
                                "UCWA participantApplicationSharing event"
                            );
                        }
                        "applicationSharer" => {
                            let sharer_id = ev
                                .pointer("/link/href")
                                .and_then(Value::as_str)
                                .unwrap_or("presenter")
                                .to_string();
                            let sharer_name = ev
                                .pointer("/link/title")
                                .and_then(Value::as_str)
                                .filter(|s| !s.is_empty())
                                .unwrap_or("Presenter")
                                .to_string();
                            if ev_type == "deleted" {
                                info!(%sharer_id, "UCWA applicationSharer deleted (screen share stopped)");
                                events.push(MeetingEvent::ScreenShareStopped {
                                    presenter_id: sharer_id,
                                });
                            } else if ev_type == "added" || ev_type == "updated" {
                                info!(%sharer_id, %sharer_name, "UCWA applicationSharer active (screen share started)");
                                events.push(MeetingEvent::ScreenShareStarted {
                                    presenter_id: sharer_id,
                                    presenter_name: sharer_name,
                                });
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
                                    if state.eq_ignore_ascii_case("Failed") {
                                        warn!(
                                            rel,
                                            state,
                                            ?reason,
                                            "UCWA applicationSharing status/error"
                                        );
                                        let reason_text = reason
                                            .and_then(|r| {
                                                r.as_str().map(str::to_string).or_else(|| {
                                                    r.get("message")
                                                        .or_else(|| r.get("subcode"))
                                                        .or_else(|| r.get("code"))
                                                        .and_then(Value::as_str)
                                                        .map(str::to_string)
                                                })
                                            })
                                            .filter(|s| !s.trim().is_empty())
                                            .unwrap_or_else(|| {
                                                "Screen sharing was rejected by the server (another participant may already be sharing)".into()
                                            });
                                        events.push(MeetingEvent::ScreenShareFailed {
                                            reason: reason_text,
                                        });
                                    } else if reason.is_some() {
                                        warn!(
                                            rel,
                                            state,
                                            ?reason,
                                            "UCWA applicationSharing status/error"
                                        );
                                    } else {
                                        info!(rel, state, "UCWA applicationSharing state update");
                                    }
                                    // Legacy/mock UCWA payloads embed `presenterName` directly on
                                    // `applicationSharing`; real SfB Server SE emits separate
                                    // `rel="applicationSharer"` added/deleted events (and sends
                                    // `state="Disconnected"` without `presenterName` on initial join).
                                    if let Some(presenter) =
                                        asv.get("presenterName").and_then(Value::as_str)
                                    {
                                        let presenter = presenter.to_string();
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
            discovered_conversation_url,
            discovered_enable_audience_mute_lock_url,
            discovered_local_participant_href,
        })
    }
}
