use super::*;
use crate::conference::ParticipantRole;

impl MeetingClient {
    pub(super) fn start_event_loop(
        &mut self,
        origin: String,
        mut next_url: String,
        auth: UcwaAuth,
        display_name: String,
        poll_started: Arc<tokio::sync::Notify>,
    ) {
        if let Some(handle) = self.poll_task.take() {
            handle.abort();
        }
        let ucwa = self.ucwa.clone();
        let events_tx = self.events_tx.clone();
        let state = Arc::clone(&self.state);
        let session = Arc::clone(&self.session);
        let participants = Arc::clone(&self.participants);

        self.poll_task = Some(tokio::spawn(async move {
            let mut messaging_requested = false;
            let mut consecutive_errors: u32 = 0;
            let mut poll_count: u64 = 0;
            let mut child_tasks: tokio::task::JoinSet<()> = tokio::task::JoinSet::new();
            let mut pending_video_fetches: Vec<(String, Option<String>)> = Vec::new();
            let mut notified_start = false;
            loop {
                // Reap any completed participantVideo child tasks so JoinSet never grows unboundedly.
                while child_tasks.try_join_next().is_some() {}
                let timeout_secs = if poll_count == 0 {
                    crate::ucwa::INITIAL_EVENTS_TIMEOUT_SECS
                } else {
                    crate::ucwa::STEADY_EVENTS_TIMEOUT_SECS
                };
                if !notified_start {
                    notified_start = true;
                    poll_started.notify_one();
                }
                match ucwa
                    .poll_events_with_timeout(
                        &origin,
                        &next_url,
                        &auth,
                        &display_name,
                        timeout_secs,
                    )
                    .await
                {
                    Ok(batch) => {
                        poll_count = poll_count.saturating_add(1);
                        if consecutive_errors > 0 {
                            info!(
                                prior_errors = consecutive_errors,
                                "UCWA event stream recovered"
                            );
                            consecutive_errors = 0;
                            let current = state.read().await.clone();
                            match current {
                                MeetingState::Connected => {
                                    let _ = events_tx
                                        .send(MeetingEvent::StateChanged(MeetingState::Connected));
                                }
                                MeetingState::InLobby { message } => {
                                    let _ = events_tx.send(MeetingEvent::StateChanged(
                                        MeetingState::InLobby { message },
                                    ));
                                }
                                _ => {}
                            }
                        }
                        next_url = batch.next_events_url;

                        if let Some(avs_url) = batch.discovered_audio_video_session_url {
                            let need_fetch = {
                                let guard = session.read().await;
                                guard
                                    .as_ref()
                                    .map(|s| s.renegotiations_url.is_none())
                                    .unwrap_or(false)
                            };
                            if need_fetch
                                && let Ok(avs_json) = ucwa.fetch_resource(&avs_url, &auth).await
                            {
                                info!(
                                    state = avs_json
                                        .get("state")
                                        .and_then(|v| v.as_str())
                                        .unwrap_or(""),
                                    "Fetched UCWA audioVideoSession resource"
                                );
                                if let Some(href) = avs_json
                                    .pointer("/_links/renegotiations/href")
                                    .and_then(|v| v.as_str())
                                    && let Some(full) = crate::ucwa::resolve_href(&origin, href)
                                {
                                    let mut guard = session.write().await;
                                    if let Some(sess) = guard.as_mut() {
                                        sess.renegotiations_url = Some(full.clone());
                                        info!(
                                            renegotiations_url = %conflux_common::redact_url_secrets(&full),
                                            "Conference renegotiations endpoint ready"
                                        );
                                    }
                                    drop(guard);
                                    // Drain any remote participantVideo MSI fetches deferred until AV is established
                                    for (pid, fallback_name) in pending_video_fetches.drain(..) {
                                        let href = if pid.ends_with("/video") {
                                            pid.clone()
                                        } else {
                                            format!("{pid}/video")
                                        };
                                        if let Some(url) = crate::ucwa::resolve_href(&origin, &href)
                                        {
                                            let ucwa_c = ucwa.clone();
                                            let auth_c = auth.clone();
                                            let tx_c = events_tx.clone();
                                            let parts_c = Arc::clone(&participants);
                                            child_tasks.spawn(async move {
                                                if let Ok(v) =
                                                    ucwa_c.fetch_resource(&url, &auth_c).await
                                                {
                                                    let msi = v
                                                        .get("sourceId")
                                                        .or_else(|| v.get("videoSourceId"))
                                                        .and_then(|s| {
                                                            s.as_u64()
                                                                .and_then(|n| u32::try_from(n).ok())
                                                                .or_else(|| {
                                                                    s.as_str().and_then(|t| {
                                                                        t.parse::<u32>().ok()
                                                                    })
                                                                })
                                                        });
                                                    let dir = v
                                                        .get("videoDirection")
                                                        .or_else(|| v.get("direction"))
                                                        .and_then(|s| s.as_str())
                                                        .unwrap_or("");
                                                    let is_active = dir
                                                        .eq_ignore_ascii_case("SendOnly")
                                                        || dir.eq_ignore_ascii_case("SendReceive")
                                                        || (dir.is_empty() && msi.is_some());
                                                    let title = v
                                                        .pointer("/_links/participant/title")
                                                        .and_then(|s| s.as_str())
                                                        .map(str::trim)
                                                        .filter(|s| !s.is_empty())
                                                        .map(str::to_string)
                                                        .or(fallback_name);
                                                    info!(?msi, %dir, "Fetched deferred UCWA participantVideo resource");
                                                    if let Some(msi_val) = msi {
                                                        if let Some(p) = parts_c
                                                            .write()
                                                            .await
                                                            .iter_mut()
                                                            .find(|x| x.id == pid)
                                                        {
                                                            p.video_msi = Some(msi_val);
                                                            p.video_active = is_active;
                                                        }
                                                        let _ = tx_c.send(
                                                            MeetingEvent::ParticipantVideoChanged {
                                                                participant_id: pid,
                                                                display_name: title,
                                                                video_msi: Some(msi_val),
                                                                active: is_active,
                                                            },
                                                        );
                                                    }
                                                }
                                            });
                                        }
                                    }
                                }
                            }
                        }

                        if let Some(add_msg_url) = batch.discovered_add_messaging_url
                            && !messaging_requested
                        {
                            messaging_requested = true;
                            if let Err(e) = ucwa.add_messaging(&add_msg_url, &auth).await {
                                warn!(error = %e, "addMessaging request failed");
                            }
                        }

                        if let Some(as_url) = batch.discovered_application_sharing_url {
                            let need_fetch = {
                                let guard = session.read().await;
                                guard
                                    .as_ref()
                                    .map(|s| s.add_application_sharing_url.is_none())
                                    .unwrap_or(false)
                            };
                            if need_fetch
                                && let Ok(as_json) = ucwa.fetch_resource(&as_url, &auth).await
                                && let Some(href) = as_json
                                    .pointer("/_links/addScreenSharing/href")
                                    .or_else(|| as_json.pointer("/_links/startScreenSharing/href"))
                                    .or_else(|| as_json.pointer("/_links/addScreenViewing/href"))
                                    .or_else(|| {
                                        as_json.pointer("/_links/addApplicationSharing/href")
                                    })
                                    .and_then(|v| v.as_str())
                                && let Some(full) = crate::ucwa::resolve_href(&origin, href)
                            {
                                let mut guard = session.write().await;
                                if let Some(sess) = guard.as_mut() {
                                    sess.add_application_sharing_url = Some(full.clone());
                                    info!(
                                        add_application_sharing_url = %conflux_common::redact_url_secrets(&full),
                                        "Conference addApplicationSharing endpoint ready"
                                    );
                                }
                            }
                        }

                        if let Some(ass_url) = batch.discovered_application_sharing_session_url
                            && let Ok(ass_json) = ucwa.fetch_resource(&ass_url, &auth).await
                        {
                            info!(
                                state =
                                    ass_json.get("state").and_then(|v| v.as_str()).unwrap_or(""),
                                "Fetched UCWA applicationSharingSession resource"
                            );
                            if let Some(href) = ass_json
                                .pointer("/_links/renegotiations/href")
                                .and_then(|v| v.as_str())
                                && let Some(full) = crate::ucwa::resolve_href(&origin, href)
                            {
                                let mut guard = session.write().await;
                                if let Some(sess) = guard.as_mut() {
                                    sess.app_sharing_renegotiations_url = Some(full.clone());
                                    info!(
                                        app_sharing_renegotiations_url = %conflux_common::redact_url_secrets(&full),
                                        "Conference applicationSharing renegotiations endpoint ready"
                                    );
                                }
                            }
                        }

                        if batch.discovered_send_message_url.is_some()
                            || batch.discovered_set_is_typing_url.is_some()
                            || batch.discovered_media_url.is_some()
                            || batch.discovered_conversation_url.is_some()
                            || batch.discovered_enable_audience_mute_lock_url.is_some()
                            || batch.discovered_local_participant_href.is_some()
                            || batch.discovered_add_audio_video_url.is_some()
                            || batch.discovered_add_application_sharing_url.is_some()
                            || batch.discovered_stop_application_sharing_url.is_some()
                        {
                            let mut s = session.write().await;
                            if let Some(active) = s.as_mut() {
                                if let Some(sm) = batch.discovered_send_message_url {
                                    info!(
                                        send_message_url = %conflux_common::redact_url_secrets(&sm),
                                        "Meeting chat sendMessage endpoint ready"
                                    );
                                    active.send_message_url = Some(sm);
                                }
                                if let Some(sit) = batch.discovered_set_is_typing_url {
                                    active.set_is_typing_url = Some(sit);
                                }
                                if let Some(mu) = batch.discovered_media_url {
                                    active.media_url = Some(mu);
                                }
                                if let Some(cu) = batch.discovered_conversation_url {
                                    active.conversation_url = Some(cu);
                                }
                                if let Some(ml) = batch.discovered_enable_audience_mute_lock_url {
                                    active.enable_audience_mute_lock_url = Some(ml);
                                }
                                if let Some(lp) = batch.discovered_local_participant_href {
                                    active.local_participant_href = Some(lp.clone());
                                    let existing_role = {
                                        let g = participants.read().await;
                                        g.iter()
                                            .find(|x| x.id == lp)
                                            .map(|x| x.role)
                                            .unwrap_or(ParticipantRole::Attendee)
                                    };
                                    let _ = events_tx.send(MeetingEvent::LocalParticipantUpdated {
                                        participant_id: lp,
                                        role: existing_role,
                                    });
                                }
                                if let Some(aav) = batch.discovered_add_audio_video_url {
                                    info!(
                                        add_audio_video_url = %conflux_common::redact_url_secrets(&aav),
                                        "Conference addAudioVideo endpoint ready"
                                    );
                                    active.add_audio_video_url = Some(aav);
                                }
                                if let Some(aas) = batch.discovered_add_application_sharing_url {
                                    info!(
                                        add_application_sharing_url = %conflux_common::redact_url_secrets(&aas),
                                        "Conference addApplicationSharing endpoint ready"
                                    );
                                    active.add_application_sharing_url = Some(aas);
                                }
                                if let Some(stop_as) = batch.discovered_stop_application_sharing_url
                                {
                                    active.stop_application_sharing_url = Some(stop_as);
                                }
                            }
                        }

                        for ev in batch.events {
                            match &ev {
                                MeetingEvent::StateChanged(st) => {
                                    *state.write().await = st.clone();
                                    let is_denied = matches!(st, MeetingState::Denied { .. });
                                    let _ = events_tx.send(ev);
                                    if is_denied {
                                        return;
                                    }
                                }
                                MeetingEvent::ParticipantJoined(p) => {
                                    let mut guard = participants.write().await;
                                    if let Some(existing) = guard.iter_mut().find(|x| x.id == p.id)
                                    {
                                        let role_rank = |r: &ParticipantRole| match r {
                                            ParticipantRole::Organizer => 3,
                                            ParticipantRole::Presenter => 2,
                                            ParticipantRole::Attendee => 1,
                                            ParticipantRole::Guest => 0,
                                        };
                                        let mut changed = false;
                                        if role_rank(&p.role) > role_rank(&existing.role) {
                                            existing.role = p.role;
                                            changed = true;
                                        }
                                        if existing.in_lobby != p.in_lobby {
                                            existing.in_lobby = p.in_lobby;
                                            changed = true;
                                        }
                                        if existing.display_name.is_empty()
                                            && !p.display_name.is_empty()
                                        {
                                            existing.display_name = p.display_name.clone();
                                            changed = true;
                                        }
                                        if changed {
                                            let updated = existing.clone();
                                            drop(guard);
                                            let _ = events_tx.send(
                                                MeetingEvent::ParticipantUpdated(updated.clone()),
                                            );
                                            if session
                                                .read()
                                                .await
                                                .as_ref()
                                                .and_then(|s| s.local_participant_href.as_deref())
                                                == Some(updated.id.as_str())
                                            {
                                                let _ = events_tx.send(
                                                    MeetingEvent::LocalParticipantUpdated {
                                                        participant_id: updated.id,
                                                        role: updated.role,
                                                    },
                                                );
                                            }
                                        }
                                    } else {
                                        let needs_resolve =
                                            p.display_name.is_empty() && p.id.starts_with('/');
                                        let resolve_pid = p.id.clone();
                                        let resolve_role = p.role;
                                        let resolve_lobby = p.in_lobby;
                                        guard.push(p.clone());
                                        drop(guard);
                                        if session
                                            .read()
                                            .await
                                            .as_ref()
                                            .and_then(|s| s.local_participant_href.as_deref())
                                            == Some(resolve_pid.as_str())
                                        {
                                            let _ = events_tx.send(
                                                MeetingEvent::LocalParticipantUpdated {
                                                    participant_id: resolve_pid.clone(),
                                                    role: resolve_role,
                                                },
                                            );
                                        }
                                        if needs_resolve
                                            && let Some(url) =
                                                crate::ucwa::resolve_href(&origin, &resolve_pid)
                                        {
                                            let ucwa_c = ucwa.clone();
                                            let auth_c = auth.clone();
                                            let tx_c = events_tx.clone();
                                            let parts_c = Arc::clone(&participants);
                                            let session_c = Arc::clone(&session);
                                            child_tasks.spawn(async move {
                                                if let Ok(v) =
                                                    ucwa_c.fetch_resource(&url, &auth_c).await
                                                {
                                                    let name = v
                                                        .get("name")
                                                        .and_then(|s| s.as_str())
                                                        .map(str::trim)
                                                        .filter(|s| !s.is_empty())
                                                        .map(str::to_string)
                                                        .or_else(|| {
                                                            v.get("uri")
                                                                .and_then(|s| s.as_str())
                                                                .and_then(
                                                                    crate::ucwa::fallback_display_name_from_sip,
                                                                )
                                                        })
                                                        .unwrap_or_else(|| "Participant".into());
                                                    let role = match v
                                                        .get("role")
                                                        .and_then(|s| s.as_str())
                                                        .unwrap_or("")
                                                        .to_ascii_lowercase()
                                                        .as_str()
                                                    {
                                                        "organizer" => ParticipantRole::Organizer,
                                                        "leader" | "presenter" => {
                                                            ParticipantRole::Presenter
                                                        }
                                                        _ => resolve_role,
                                                    };
                                                    let mut updated = None;
                                                    {
                                                        let mut g = parts_c.write().await;
                                                        if let Some(ex) = g
                                                            .iter_mut()
                                                            .find(|x| x.id == resolve_pid)
                                                        {
                                                            ex.display_name = name;
                                                            ex.role = role;
                                                            ex.in_lobby = resolve_lobby;
                                                            updated = Some(ex.clone());
                                                        }
                                                    }
                                                    if let Some(u) = updated {
                                                        let is_local_self = session_c
                                                            .read()
                                                            .await
                                                            .as_ref()
                                                            .and_then(|s| {
                                                                s.local_participant_href.as_deref()
                                                            })
                                                            == Some(u.id.as_str());
                                                        if is_local_self {
                                                            let _ = tx_c.send(
                                                                MeetingEvent::LocalParticipantUpdated {
                                                                    participant_id: u.id.clone(),
                                                                    role: u.role,
                                                                },
                                                            );
                                                        }
                                                        let _ = tx_c.send(
                                                            MeetingEvent::ParticipantUpdated(u),
                                                        );
                                                    }
                                                }
                                            });
                                        } else {
                                            let _ = events_tx.send(ev);
                                        }
                                    }
                                }
                                MeetingEvent::ParticipantUpdated(p) => {
                                    let pid = p.id.clone();
                                    let prole = p.role;
                                    let mut guard = participants.write().await;
                                    if let Some(existing) = guard.iter_mut().find(|x| x.id == p.id)
                                    {
                                        *existing = p.clone();
                                    } else {
                                        guard.push(p.clone());
                                    }
                                    drop(guard);
                                    let _ = events_tx.send(ev);
                                    if session
                                        .read()
                                        .await
                                        .as_ref()
                                        .and_then(|s| s.local_participant_href.as_deref())
                                        == Some(pid.as_str())
                                    {
                                        let _ =
                                            events_tx.send(MeetingEvent::LocalParticipantUpdated {
                                                participant_id: pid,
                                                role: prole,
                                            });
                                    }
                                }
                                MeetingEvent::ParticipantAudioChanged {
                                    participant_id,
                                    audio_muted,
                                } => {
                                    let pid = participant_id.clone();
                                    let muted = *audio_muted;
                                    let (updated, existing_name) = {
                                        let mut guard = participants.write().await;
                                        if let Some(existing) =
                                            guard.iter_mut().find(|x| x.id == pid)
                                        {
                                            existing.audio_muted = muted;
                                            (
                                                Some(existing.clone()),
                                                Some(existing.display_name.clone()),
                                            )
                                        } else {
                                            (None, None)
                                        }
                                    };
                                    if let Some(u) = updated {
                                        let _ = events_tx.send(MeetingEvent::ParticipantUpdated(u));
                                    }
                                    let is_local = {
                                        let guard = session.read().await;
                                        match guard.as_ref() {
                                            Some(s) if s.local_participant_href.is_some() => {
                                                s.local_participant_href.as_deref()
                                                    == Some(pid.as_str())
                                                    || s.self_identity.as_deref()
                                                        == Some(pid.as_str())
                                            }
                                            Some(s) => {
                                                s.self_identity.as_deref() == Some(pid.as_str())
                                                    || existing_name.as_deref()
                                                        == Some(display_name.as_str())
                                            }
                                            None => false,
                                        }
                                    };
                                    if is_local {
                                        let _ =
                                            events_tx.send(MeetingEvent::LocalAudioMuted(muted));
                                    }
                                    let _ = events_tx.send(ev);
                                }
                                MeetingEvent::ParticipantVideoChanged {
                                    participant_id,
                                    display_name: ev_display_name,
                                    video_msi,
                                    active,
                                } => {
                                    let pid = participant_id.clone();
                                    let existing_name = {
                                        let mut guard = participants.write().await;
                                        if let Some(existing) =
                                            guard.iter_mut().find(|x| x.id == pid)
                                        {
                                            existing.video_active = *active;
                                            if video_msi.is_some() {
                                                existing.video_msi = *video_msi;
                                            }
                                            Some(existing.display_name.clone())
                                        } else {
                                            None
                                        }
                                    };
                                    let (av_active, is_self_video) = {
                                        let guard = session.read().await;
                                        let av = guard
                                            .as_ref()
                                            .is_some_and(|s| s.renegotiations_url.is_some());
                                        let is_self = match guard.as_ref() {
                                            Some(s) if s.local_participant_href.is_some() => {
                                                s.local_participant_href.as_deref()
                                                    == Some(pid.as_str())
                                                    || s.self_identity.as_deref()
                                                        == Some(pid.as_str())
                                            }
                                            Some(s) => {
                                                s.self_identity.as_deref() == Some(pid.as_str())
                                                    || existing_name.as_deref()
                                                        == Some(display_name.as_str())
                                            }
                                            None => false,
                                        };
                                        (av, is_self)
                                    };
                                    if !*active {
                                        pending_video_fetches.retain(|(p, _)| p != &pid);
                                    } else if video_msi.is_none()
                                        && pid.starts_with('/')
                                        && !is_self_video
                                    {
                                        if !av_active {
                                            if pending_video_fetches.len() < 256
                                                && !pending_video_fetches
                                                    .iter()
                                                    .any(|(p, _)| p == &pid)
                                            {
                                                pending_video_fetches.push((
                                                    pid.clone(),
                                                    ev_display_name.clone().or(existing_name),
                                                ));
                                            }
                                        } else {
                                            let href = if pid.ends_with("/video") {
                                                pid.clone()
                                            } else {
                                                format!("{pid}/video")
                                            };
                                            if let Some(url) =
                                                crate::ucwa::resolve_href(&origin, &href)
                                            {
                                                let ucwa_c = ucwa.clone();
                                                let auth_c = auth.clone();
                                                let tx_c = events_tx.clone();
                                                let parts_c = Arc::clone(&participants);
                                                let fallback_name =
                                                    ev_display_name.clone().or(existing_name);
                                                child_tasks.spawn(async move {
                                                if let Ok(v) =
                                                    ucwa_c.fetch_resource(&url, &auth_c).await
                                                {
                                                    let msi = v
                                                        .get("sourceId")
                                                        .or_else(|| v.get("videoSourceId"))
                                                        .and_then(|s| {
                                                            s.as_u64()
                                                                .and_then(|n| u32::try_from(n).ok())
                                                                .or_else(|| {
                                                                    s.as_str().and_then(|t| {
                                                                        t.parse::<u32>().ok()
                                                                    })
                                                                })
                                                        });
                                                    let dir = v
                                                        .get("videoDirection")
                                                        .or_else(|| v.get("direction"))
                                                        .and_then(|s| s.as_str())
                                                        .unwrap_or("");
                                                    let is_active = dir
                                                        .eq_ignore_ascii_case("SendOnly")
                                                        || dir.eq_ignore_ascii_case("SendReceive")
                                                        || (dir.is_empty() && msi.is_some());
                                                    let title = v
                                                        .pointer("/_links/participant/title")
                                                        .and_then(|s| s.as_str())
                                                        .map(str::trim)
                                                        .filter(|s| !s.is_empty())
                                                        .map(str::to_string)
                                                        .or(fallback_name);
                                                    info!(?msi, %dir, "Fetched UCWA participantVideo resource");
                                                    if let Some(msi_val) = msi {
                                                        if let Some(p) = parts_c
                                                            .write()
                                                            .await
                                                            .iter_mut()
                                                            .find(|x| x.id == pid)
                                                        {
                                                            p.video_msi = Some(msi_val);
                                                            p.video_active = is_active;
                                                        }
                                                        let _ = tx_c.send(
                                                            MeetingEvent::ParticipantVideoChanged {
                                                                participant_id: pid,
                                                                display_name: title,
                                                                video_msi: Some(msi_val),
                                                                active: is_active,
                                                            },
                                                        );
                                                    }
                                                }
                                            });
                                            }
                                        }
                                    }
                                    let _ = events_tx.send(ev);
                                }
                                MeetingEvent::ParticipantLeft { participant_id } => {
                                    pending_video_fetches.retain(|(p, _)| p != participant_id);
                                    participants
                                        .write()
                                        .await
                                        .retain(|p| p.id != *participant_id);
                                    let _ = events_tx.send(ev);
                                }
                                MeetingEvent::ChatReceived(chat) => {
                                    let mut resolved = chat.clone();
                                    if resolved.sender_name.trim().is_empty()
                                        || resolved.sender_name == "Participant"
                                    {
                                        let guard = participants.read().await;
                                        if let Some(name) = guard
                                            .iter()
                                            .find(|p| p.id == resolved.sender_id)
                                            .map(|p| p.display_name.trim())
                                            .filter(|s| !s.is_empty())
                                        {
                                            resolved.sender_name = name.to_string();
                                        }
                                    }
                                    let _ = events_tx.send(MeetingEvent::ChatReceived(resolved));
                                }
                                MeetingEvent::ScreenShareStarted {
                                    presenter_id,
                                    presenter_name,
                                } => {
                                    let resolved_name = if presenter_name == "Presenter" {
                                        let guard = participants.read().await;
                                        guard
                                            .iter()
                                            .find(|p| p.id == *presenter_id)
                                            .map(|p| p.display_name.trim())
                                            .filter(|s| !s.is_empty())
                                            .map(str::to_string)
                                            .unwrap_or_else(|| presenter_name.clone())
                                    } else {
                                        presenter_name.clone()
                                    };
                                    let _ = events_tx.send(MeetingEvent::ScreenShareStarted {
                                        presenter_id: presenter_id.clone(),
                                        presenter_name: resolved_name,
                                    });
                                }
                                _ => {
                                    let _ = events_tx.send(ev);
                                }
                            }
                        }
                    }
                    Err(e) => {
                        consecutive_errors = consecutive_errors.saturating_add(1);
                        let msg = e.to_string();
                        let fatal_session = msg.contains("failed (401 ")
                            || msg.contains("failed (403 ")
                            || msg.contains("failed (404 ");
                        warn!(
                            error = %msg,
                            attempt = consecutive_errors,
                            fatal_session,
                            "UCWA event poll error"
                        );
                        const MAX_UCWA_POLL_RETRIES: u32 = 15;
                        if fatal_session || consecutive_errors >= MAX_UCWA_POLL_RETRIES {
                            *state.write().await = MeetingState::Disconnected;
                            let _ = events_tx
                                .send(MeetingEvent::Error(format!("Connection lost: {msg}")));
                            let _ = events_tx
                                .send(MeetingEvent::StateChanged(MeetingState::Disconnected));
                            break;
                        }
                        let _ = events_tx.send(MeetingEvent::Error(format!(
                            "Reconnecting ({consecutive_errors}/{MAX_UCWA_POLL_RETRIES}): {msg}"
                        )));
                        let backoff_secs = match consecutive_errors {
                            1 => 1,
                            2 => 2,
                            3 => 3,
                            4 => 4,
                            _ => 5,
                        };
                        tokio::time::sleep(std::time::Duration::from_secs(backoff_secs)).await;
                    }
                }
            }
        }));
    }
}
