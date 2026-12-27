use super::*;

pub(super) fn handle_participants_media(ctx: &Rc<AppContext>, ev: ConferenceEvent) {
    let active_backend_for_loop = Arc::clone(&ctx.active_backend);
    let app_for_quit = ctx.app.clone();
    let can_assign_pres_for_loop = Rc::clone(&ctx.can_assign_presenter);
    let can_moderate_for_loop = Rc::clone(&ctx.can_moderate);
    let chat_list = ctx.meeting.chat_list.clone();
    let chat_recipient_dd_for_loop = ctx.meeting.chat_recipient_dropdown.clone();
    let chat_recipients_for_loop = Rc::clone(&ctx.chat_recipients);
    let layout_btn_for_loop = ctx.header.layout_btn.clone();
    let local_preview_for_loop = ctx.meeting.local_preview_frame.clone();
    let media = Rc::clone(&ctx.media);
    let mic_btn_for_media = ctx.meeting.mic_btn.clone();
    let name_entry_for_media = ctx.prejoin.name_entry.clone();
    let participants_list = ctx.meeting.participants_list.clone();
    let people_dock_for_loop = ctx.meeting.people_dock_btn.clone();
    let presenter_dock_for_loop = ctx.meeting.presenter_dock_btn.clone();
    let protocol_badge_for_loop = ctx.header.protocol_badge.clone();
    let raise_hand_btn_for_loop = ctx.meeting.raise_hand_btn.clone();
    let raised_state_for_loop = Rc::clone(&ctx.raised_state);
    let reaction_gen_for_loop = Rc::clone(&ctx.reaction_toast_gen);
    let reaction_toast_for_loop = ctx.meeting.reaction_toast_label.clone();
    let rt_for_media = Arc::clone(&ctx.rt);
    let session_gen_for_loop = Arc::clone(&ctx.session_gen);
    let share_btn_for_loop = ctx.meeting.share_btn.clone();
    let show_sidebar_for_loop = ctx.header.show_sidebar_check.clone();
    let sidebar_dock_for_loop = ctx.meeting.sidebar_dock_btn.clone();
    let sidebar_for_loop = ctx.meeting.sidebar.clone();
    let sidebar_stack_for_loop = ctx.meeting.sidebar_stack.clone();
    let sidebar_title_for_loop = ctx.meeting.sidebar_title.clone();
    let stack = ctx.stack.clone();
    let stage_container = ctx.meeting.stage_container.clone();
    let status_badge = ctx.header.status_badge.clone();
    let status_dot = ctx.header.status_dot.clone();
    let status_pill = ctx.header.status_pill.clone();
    let tx_for_media = ctx.ui_tx.clone();
    let video_picture = ctx.meeting.video_picture.clone();
    let webrtc_start_gen_for_loop = Arc::clone(&ctx.webrtc_start_gen);
    let webrtc_start_task_for_loop = Arc::clone(&ctx.webrtc_start_task);
    let window_for_loop = ctx.window.clone();
    match ev {
        ConferenceEvent::ParticipantJoined(p) => {
            let status_lbl = format_participant_status_label(&p);
            let local_name = {
                let raw = name_entry_for_media.text().trim().to_string();
                if !raw.is_empty() {
                    raw
                } else {
                    let m = media.borrow();
                    let n = m.local_display_name.trim();
                    if n.is_empty() {
                        UserSettings::default().display_name
                    } else {
                        n.to_string()
                    }
                }
            };
            let is_self = p.display_name.trim().eq_ignore_ascii_case(&local_name);
            let (added, count, unread) = {
                let mut m = media.borrow_mut();
                let already = m.participant_meta.contains_key(&p.id);
                m.participant_meta.insert(
                    p.id.clone(),
                    (p.display_name.clone(), status_lbl.clone(), p.in_lobby),
                );
                if is_self {
                    m.self_participant_id = Some(p.id.clone());
                }
                if p.hand_raised {
                    m.raised_hands.insert(p.id.clone());
                }
                if !already && !is_self && !p.in_lobby {
                    m.roster_participants
                        .push((p.id.clone(), p.display_name.clone()));
                }
                (!already, m.roster_participants.len(), m.unread_chat_count)
            };
            if is_self && p.hand_raised {
                *raised_state_for_loop.borrow_mut() = true;
                ctx.meeting.local_preview_hand_badge.set_visible(true);
                set_dock_btn_state(
                    &raise_hand_btn_for_loop,
                    "conflux-hand-symbolic",
                    &tr("dock.lower_hand"),
                    DockStyle::Active,
                );
            }
            if added {
                let settled = media
                    .borrow()
                    .connected_since
                    .is_some_and(|t| t.elapsed().as_secs() >= 3);
                if settled && !is_self && !p.in_lobby {
                    dispatch_notification(
                        &app_for_quit,
                        &window_for_loop,
                        &media,
                        NotificationSound::ParticipantJoined,
                        "conflux-participant",
                        &format!("{} joined", p.display_name),
                        "",
                    );
                }
                let row_widget = make_participant_row(&p.display_name, &status_lbl);
                if can_moderate_for_loop.get() && !is_self {
                    attach_moderator_menu(
                        &row_widget,
                        &p.id,
                        p.in_lobby,
                        can_assign_pres_for_loop.get(),
                        &active_backend_for_loop,
                        &rt_for_media,
                        &tx_for_media,
                    );
                }
                let row = gtk4::ListBoxRow::builder()
                    .name(&p.id)
                    .selectable(false)
                    .activatable(false)
                    .child(&row_widget)
                    .build();
                participants_list.append(&row);
                sync_chat_recipient_dropdown(
                    &chat_recipient_dd_for_loop,
                    &chat_recipients_for_loop,
                    &media.borrow().roster_participants,
                    true,
                );
                let tab = sidebar_stack_for_loop
                    .visible_child_name()
                    .map(|s| s.to_string())
                    .unwrap_or_else(|| "chat".into());
                sync_drawer_ui(
                    &sidebar_for_loop,
                    &sidebar_stack_for_loop,
                    &sidebar_title_for_loop,
                    &sidebar_dock_for_loop,
                    &people_dock_for_loop,
                    show_sidebar_for_loop.is_active(),
                    &tab,
                    count,
                    unread,
                );
                rebuild_stage(
                    &stage_container,
                    &video_picture,
                    &local_preview_for_loop,
                    &media,
                    &layout_btn_for_loop,
                );
            }
        }
        ConferenceEvent::ParticipantUpdated(p) => {
            let status_lbl = format_participant_status_label(&p);
            let local_name = {
                let raw = name_entry_for_media.text().trim().to_string();
                if !raw.is_empty() {
                    raw
                } else {
                    let m = media.borrow();
                    let n = m.local_display_name.trim();
                    if n.is_empty() {
                        UserSettings::default().display_name
                    } else {
                        n.to_string()
                    }
                }
            };
            let is_self = p.display_name.trim().eq_ignore_ascii_case(&local_name)
                || media
                    .borrow()
                    .self_participant_id
                    .as_deref()
                    .is_some_and(|sid| sid == p.id.as_str());
            let mut speaker_cleared = false;
            {
                let mut m = media.borrow_mut();
                m.participant_meta.insert(
                    p.id.clone(),
                    (p.display_name.clone(), status_lbl.clone(), p.in_lobby),
                );
                if is_self {
                    m.self_participant_id = Some(p.id.clone());
                }
                if p.audio_muted
                    && m.active_speaker_name
                        .as_deref()
                        .is_some_and(|s| s.eq_ignore_ascii_case(&p.display_name))
                {
                    m.active_speaker_name = None;
                    speaker_cleared = true;
                }
            }
            let build_updated_row = || {
                let rw = make_participant_row(&p.display_name, &status_lbl);
                if can_moderate_for_loop.get() && !is_self {
                    attach_moderator_menu(
                        &rw,
                        &p.id,
                        p.in_lobby,
                        can_assign_pres_for_loop.get(),
                        &active_backend_for_loop,
                        &rt_for_media,
                        &tx_for_media,
                    );
                }
                rw
            };
            let mut child = participants_list.first_child();
            let mut found = false;
            while let Some(w) = child {
                let next = w.next_sibling();
                let matches_id = w.widget_name() == p.id.as_str()
                    || w.first_child()
                        .is_some_and(|c| c.widget_name() == p.id.as_str());
                if matches_id {
                    let row_widget = build_updated_row();
                    if let Ok(lbr) = w.clone().downcast::<gtk4::ListBoxRow>() {
                        lbr.set_child(Some(&row_widget));
                    } else {
                        participants_list.remove(&w);
                        let row = gtk4::ListBoxRow::builder()
                            .name(&p.id)
                            .selectable(false)
                            .activatable(false)
                            .child(&row_widget)
                            .build();
                        participants_list.append(&row);
                    }
                    found = true;
                    break;
                }
                child = next;
            }
            let mut roster_changed = false;
            if !found {
                let mut m = media.borrow_mut();
                if !is_self
                    && !p.in_lobby
                    && !m.roster_participants.iter().any(|(id, _)| id == &p.id)
                {
                    m.roster_participants
                        .push((p.id.clone(), p.display_name.clone()));
                    roster_changed = true;
                }
                let row = gtk4::ListBoxRow::builder()
                    .name(&p.id)
                    .selectable(false)
                    .activatable(false)
                    .child(&build_updated_row())
                    .build();
                participants_list.append(&row);
            } else {
                let mut m = media.borrow_mut();
                if is_self || p.in_lobby {
                    let prev_len = m.roster_participants.len();
                    m.roster_participants.retain(|(id, _)| id != &p.id);
                    if m.roster_participants.len() != prev_len {
                        roster_changed = true;
                    }
                } else if let Some(entry) =
                    m.roster_participants.iter_mut().find(|(id, _)| id == &p.id)
                {
                    if entry.1 != p.display_name {
                        entry.1 = p.display_name.clone();
                        roster_changed = true;
                    }
                } else {
                    m.roster_participants
                        .push((p.id.clone(), p.display_name.clone()));
                    roster_changed = true;
                }
            }
            if roster_changed {
                let (count, unread) = {
                    let m = media.borrow();
                    (m.roster_participants.len(), m.unread_chat_count)
                };
                sync_chat_recipient_dropdown(
                    &chat_recipient_dd_for_loop,
                    &chat_recipients_for_loop,
                    &media.borrow().roster_participants,
                    true,
                );
                let tab = sidebar_stack_for_loop
                    .visible_child_name()
                    .map(|s| s.to_string())
                    .unwrap_or_else(|| "chat".into());
                sync_drawer_ui(
                    &sidebar_for_loop,
                    &sidebar_stack_for_loop,
                    &sidebar_title_for_loop,
                    &sidebar_dock_for_loop,
                    &people_dock_for_loop,
                    show_sidebar_for_loop.is_active(),
                    &tab,
                    count,
                    unread,
                );
            }
            let (newly_raised_hand, hand_changed) = {
                let mut m = media.borrow_mut();
                if p.hand_raised {
                    let ins = m.raised_hands.insert(p.id.clone());
                    (ins, ins)
                } else {
                    (false, m.raised_hands.remove(&p.id))
                }
            };
            if roster_changed || speaker_cleared || (hand_changed && !is_self) {
                rebuild_stage(
                    &stage_container,
                    &video_picture,
                    &local_preview_for_loop,
                    &media,
                    &layout_btn_for_loop,
                );
            }
            if is_self {
                ctx.meeting
                    .local_preview_hand_badge
                    .set_visible(p.hand_raised);
                let prev = *raised_state_for_loop.borrow();
                if prev != p.hand_raised {
                    *raised_state_for_loop.borrow_mut() = p.hand_raised;
                    if p.hand_raised {
                        set_dock_btn_state(
                            &raise_hand_btn_for_loop,
                            "conflux-hand-symbolic",
                            &tr("dock.lower_hand"),
                            DockStyle::Active,
                        );
                    } else {
                        set_dock_btn_state(
                            &raise_hand_btn_for_loop,
                            "conflux-hand-symbolic",
                            &tr("dock.raise_hand"),
                            DockStyle::Normal,
                        );
                    }
                }
            }
            if newly_raised_hand && !is_self {
                dispatch_notification(
                    &app_for_quit,
                    &window_for_loop,
                    &media,
                    NotificationSound::HandRaised,
                    "conflux-hand",
                    &format!("{} raised their hand", p.display_name),
                    "",
                );
            }
        }
        ConferenceEvent::ParticipantLeft { id } => {
            let (left_name, count, unread) = {
                let mut m = media.borrow_mut();
                let name = m
                    .roster_participants
                    .iter()
                    .find(|(pid, _)| pid == &id)
                    .map(|(_, n)| n.clone());
                m.roster_participants.retain(|(pid, _)| pid != &id);
                m.participant_meta.remove(&id);
                m.raised_hands.remove(&id);
                if let Some(ref departing) = name
                    && m.active_speaker_name
                        .as_deref()
                        .is_some_and(|s| s.eq_ignore_ascii_case(departing))
                {
                    m.active_speaker_name = None;
                }
                (name, m.roster_participants.len(), m.unread_chat_count)
            };
            if let Some(name) = left_name {
                dispatch_notification(
                    &app_for_quit,
                    &window_for_loop,
                    &media,
                    NotificationSound::ParticipantLeft,
                    "conflux-participant",
                    &format!("{name} left"),
                    "",
                );
            }
            let mut child = participants_list.first_child();
            while let Some(w) = child {
                let next = w.next_sibling();
                let matches_id = w.widget_name() == id.as_str()
                    || w.first_child()
                        .is_some_and(|c| c.widget_name() == id.as_str());
                if matches_id {
                    participants_list.remove(&w);
                    break;
                }
                child = next;
            }
            sync_chat_recipient_dropdown(
                &chat_recipient_dd_for_loop,
                &chat_recipients_for_loop,
                &media.borrow().roster_participants,
                true,
            );
            let tab = sidebar_stack_for_loop
                .visible_child_name()
                .map(|s| s.to_string())
                .unwrap_or_else(|| "chat".into());
            sync_drawer_ui(
                &sidebar_for_loop,
                &sidebar_stack_for_loop,
                &sidebar_title_for_loop,
                &sidebar_dock_for_loop,
                &people_dock_for_loop,
                show_sidebar_for_loop.is_active(),
                &tab,
                count,
                unread,
            );
            rebuild_stage(
                &stage_container,
                &video_picture,
                &local_preview_for_loop,
                &media,
                &layout_btn_for_loop,
            );
        }
        ConferenceEvent::ScreenShareStarted {
            presenter_id,
            presenter_name,
        } => {
            if let Some(sfb_c) = ctx.active_sfb_client()
                && sfb_c.try_read().ok().is_some_and(|c| c.is_vbss_enabled())
                && !presenter_id.starts_with('/')
            {
                // On VbSS-enabled SfB 2019/SE servers, ignore synthetic `"presenter"`
                // events from `conversation.activeModalities`; wait for the authoritative
                // `rel="applicationSharer"` event carrying the participant URI.
                return;
            }
            status_pill
                .set_tooltip_text(Some(&format!("{presenter_name} is sharing their screen")));
            let local_name = {
                let raw = name_entry_for_media.text().trim().to_string();
                if !raw.is_empty() {
                    raw
                } else {
                    let m = media.borrow();
                    let n = m.local_display_name.trim();
                    if n.is_empty() {
                        UserSettings::default().display_name
                    } else {
                        n.to_string()
                    }
                }
            };
            let remote_takeover = {
                let m = media.borrow();
                (m.screencast.is_some()
                    || m.screen_capture.is_some()
                    || m.webrtc_screen_tx.is_some()
                    || m.vbss_video_tx.is_some()
                    || m.fake_screen_sharing)
                    && !presenter_name.trim().eq_ignore_ascii_case(&local_name)
                    && presenter_name != "Presenter"
            };
            if remote_takeover {
                info!(%presenter_name, "Another participant took over screen sharing — stopping local share and switching to viewer");
                let (pw_to_hide, webrtc_cmd_tx) = {
                    let mut m = media.borrow_mut();
                    if let Some(h) = m.rdp_task.take() {
                        h.abort();
                    }
                    super::super::vbss::clear_vbss_state(&mut m, &rt_for_media);
                    m.stop_screen_audio();
                    m.fake_screen_sharing = false;
                    m.screen_capture = None;
                    m.screencast = None;
                    m.webrtc_screen_tx = None;
                    m.rdp_active = false;
                    (m.presenter_window.clone(), m.webrtc_cmd_tx.clone())
                };
                if let Some(cmd_tx) = webrtc_cmd_tx {
                    let _ =
                        cmd_tx.try_send(conflux_core::WebRtcMediaCommand::SetScreenShareActive {
                            active: false,
                            width: 0,
                            height: 0,
                            has_audio: false,
                        });
                }
                crate::presenter_window::restore_main_window_if_hidden(&media, &ctx.window);
                if let Some(pw) = pw_to_hide {
                    pw.hide();
                }
                presenter_dock_for_loop.set_visible(false);
                set_dock_btn_state(
                    &share_btn_for_loop,
                    "screen-shared-symbolic",
                    "Share",
                    DockStyle::Normal,
                );
                status_pill.set_tooltip_text(Some(&format!("Viewing {presenter_name}'s screen")));
            }
            if let Some(sfb_c) = ctx.active_sfb_client() {
                let is_self_sharer = presenter_name.trim().eq_ignore_ascii_case(&local_name);
                if !is_self_sharer {
                    let now_hhmm = chrono::Local::now().format("%H:%M").to_string();
                    append_chat_row_capped(
                        &chat_list,
                        &make_system_divider(
                            &format!("{presenter_name} started sharing"),
                            &now_hhmm,
                        ),
                        MAX_CHAT_ROWS,
                    );
                    super::super::vbss::spawn_sfb_screen_viewer(
                        ctx,
                        sfb_c,
                        presenter_id,
                        remote_takeover,
                    );
                }
            }
        }
        ConferenceEvent::ScreenShareStopped { presenter_id } => {
            super::screen_share::handle_screen_share_stopped(ctx, presenter_id);
        }
        ConferenceEvent::ScreenShareFailed { reason } => {
            super::super::vbss::handle_screen_share_failed(ctx, &reason);
        }

        ConferenceEvent::LocalAudioMuted(muted) => {
            if muted {
                {
                    let mut m = media.borrow_mut();
                    m.ptt_active = false;
                    m.prejoin_join_muted = true;
                    m.webrtc_mic_wanted_muted = true;
                    if let Some(ref mic) = m.webrtc_mic {
                        mic.set_muted(true);
                    }
                    // When a moderator force-mutes us on a single-audio-track
                    // `MixIntoMainAudio` backend (CMS), stop mixed screen audio
                    // rather than fighting the moderator with `SetMicMuted(false)`.
                    if m.webrtc_screen_audio_mode == conflux_core::ScreenAudioMode::MixIntoMainAudio
                        && m.screen_audio_active
                    {
                        m.stop_screen_audio();
                    }
                    m.sync_webrtc_server_mic_mute();
                    if let Some(ref pw) = m.presenter_window {
                        pw.sync_control_states(&m);
                    }
                }
                set_dock_btn_state(
                    &mic_btn_for_media,
                    "microphone-disabled-symbolic",
                    "Muted",
                    DockStyle::Danger,
                );
                status_pill.set_tooltip_text(Some("Microphone muted by moderator"));
                let toast_gen = reaction_gen_for_loop.get().wrapping_add(1);
                reaction_gen_for_loop.set(toast_gen);
                reaction_toast_for_loop.set_text("Microphone muted by host");
                reaction_toast_for_loop.set_visible(true);
                let toast_w = reaction_toast_for_loop.downgrade();
                let gen_ref = Rc::clone(&reaction_gen_for_loop);
                glib::timeout_add_seconds_local_once(4, move || {
                    if gen_ref.get() == toast_gen
                        && let Some(lbl) = toast_w.upgrade()
                    {
                        lbl.set_visible(false);
                    }
                });
            }
        }
        ConferenceEvent::ServerInfo {
            detail,
            media_ready,
        } => {
            info!(%detail, media_ready, "Conference server metadata updated");
            let badge = format_compact_protocol_badge(&detail);
            if !badge.is_empty() {
                protocol_badge_for_loop.set_text(&badge);
                if stack.visible_child_name().as_deref() == Some("meeting") {
                    protocol_badge_for_loop.set_visible(true);
                }
            }
            let start_webrtc = {
                let mut m = media.borrow_mut();
                m.last_media_detail = detail.clone();
                if media_ready && !m.webrtc_media_started {
                    if stack.visible_child_name().as_deref() == Some("meeting") {
                        m.webrtc_media_pending = false;
                        m.webrtc_media_started = true;
                        true
                    } else {
                        // Defer media start until admitted to the active Meeting
                        // stage so Lobby guests never start live mic/camera early
                        // or trigger media timeouts while waiting for admission.
                        m.webrtc_media_pending = true;
                        false
                    }
                } else {
                    false
                }
            };
            status_pill.set_tooltip_text(Some(&detail));
            if start_webrtc {
                let backend_slot = Arc::clone(&active_backend_for_loop);
                let gen_check = Arc::clone(&session_gen_for_loop);
                let start_gen = gen_check.load(std::sync::atomic::Ordering::SeqCst);
                let ws_gen_ref = Arc::clone(&webrtc_start_gen_for_loop);
                let my_ws_gen = ws_gen_ref.fetch_add(1, std::sync::atomic::Ordering::SeqCst) + 1;
                let tx = tx_for_media.clone();
                let handle = rt_for_media.spawn(async move {
                // Wait briefly if join() is still storing the newly-connected backend into active_slot
                let mut started = false;
                for _ in 0..80 {
                    if gen_check.load(std::sync::atomic::Ordering::SeqCst)
                        != start_gen
                        || ws_gen_ref
                            .load(std::sync::atomic::Ordering::SeqCst)
                            != my_ws_gen
                    {
                        return;
                    }
                    let guard = backend_slot.lock().await;
                    if let Some(backend) = guard.as_ref() {
                        match backend.start_webrtc_media().await {
                            Ok(Some(bridge)) => {
                                if gen_check
                                    .load(std::sync::atomic::Ordering::SeqCst)
                                    == start_gen
                                    && ws_gen_ref.load(
                                        std::sync::atomic::Ordering::SeqCst,
                                    ) == my_ws_gen
                                {
                                    let _ = tx
                                        .send(UiMsg::WebRtcMediaReady {
                                            start_gen: my_ws_gen,
                                            bridge,
                                        })
                                        .await;
                                } else {
                                    let _ = bridge.cmd_tx.try_send(
                                        conflux_core::WebRtcMediaCommand::Close,
                                    );
                                }
                                started = true;
                            }
                            Ok(None) => {}
                            Err(e) => {
                                error!(error = %e, "Failed to start WebRTC/LiveKit media bridge");
                            }
                        }
                        break;
                    }
                    drop(guard);
                    tokio::time::sleep(std::time::Duration::from_millis(50)).await;
                }
                if !started
                    && gen_check.load(std::sync::atomic::Ordering::SeqCst)
                        == start_gen
                    && ws_gen_ref.load(std::sync::atomic::Ordering::SeqCst)
                        == my_ws_gen
                {
                    let _ = tx
                        .send(UiMsg::WebRtcMediaFailed { start_gen: my_ws_gen })
                        .await;
                }
            });
                if let Ok(mut g) = webrtc_start_task_for_loop.lock()
                    && let Some(prev) = g.replace(handle)
                {
                    prev.abort();
                }
            }
        }
        ConferenceEvent::ParticipantVideoChanged {
            participant_id,
            display_name,
            video_msi,
            active,
        } => {
            let local_name = {
                let raw = name_entry_for_media.text().trim().to_string();
                if !raw.is_empty() {
                    raw
                } else {
                    let m = media.borrow();
                    let n = m.local_display_name.trim();
                    if n.is_empty() {
                        UserSettings::default().display_name
                    } else {
                        n.to_string()
                    }
                }
            };
            info!(%participant_id, ?display_name, ?video_msi, active, "UCWA ParticipantVideoChanged");
            if let Some(msi) = video_msi {
                let name = display_name.unwrap_or_else(|| format!("Participant {msi}"));
                if name.eq_ignore_ascii_case(&local_name) {
                    return;
                }
                let tiles_changed = {
                    let mut m = media.borrow_mut();
                    if !active {
                        let before = m.remote_tiles.len();
                        m.remote_tiles.retain(|t| t.ssrc != msi);
                        m.pinned_ssrcs.retain(|&s| s != msi);
                        m.remote_tiles.len() != before
                    } else if let Some(tile) = m.remote_tiles.iter_mut().find(|t| t.ssrc == msi) {
                        if tile.label != name {
                            tile.label = name.clone();
                            true
                        } else {
                            false
                        }
                    } else {
                        false
                    }
                };
                if tiles_changed {
                    ctx.rebuild_stage();
                }
                let msis = Arc::clone(&ctx.active_video_msis);
                rt_for_media.spawn(async move {
                    let mut guard = msis.lock().await;
                    if active {
                        guard.insert(msi, name);
                    } else {
                        guard.remove(&msi);
                    }
                });
            }
        }
        ConferenceEvent::AudioVideoNegotiated { sdp_answer } => {
            if media.borrow().srtp_audio.is_some() {
                info!("Ignoring mid-call renegotiation SDP answer (active SRTP bridges preserved)");
                return;
            }
            let nice_slot = Arc::clone(&ctx.nice_ice);
            let tx = tx_for_media.clone();
            let fallback_port = media.borrow().local_audio_port;
            let local_vkey_raw = media.borrow().local_video_srtp_key.raw;
            let msis_for_av = Arc::clone(&ctx.active_video_msis);
            let slot_labels_for_av = Arc::clone(&ctx.slot_labels);
            let vsr_slot = Arc::clone(&ctx.vsr_task);
            let srtp_gen = session_gen_for_loop.load(std::sync::atomic::Ordering::SeqCst);
            rt_for_media.spawn(async move {
                let mut guard = nice_slot.lock().await;
                if let Some(nice) = guard.as_mut()
                    && let Some(res) = activate_av_bridges(
                        nice,
                        &sdp_answer,
                        local_vkey_raw,
                        fallback_port,
                        msis_for_av,
                        slot_labels_for_av,
                    )
                    .await
                {
                    if let Some(prev) = std::mem::replace(&mut *vsr_slot.lock().await, res.vsr_task)
                    {
                        prev.abort();
                    }
                    if let Some(a) = res.audio {
                        let _ = tx
                            .send(UiMsg::SessionScoped {
                                session_gen: srtp_gen,
                                msg: Box::new(UiMsg::SrtpAudioReady {
                                    local_rx_port: a.local_rx_port,
                                    remote_tx_port: a.remote_tx_port,
                                    remote_key: a.remote_key,
                                    local_ssrc: a.local_ssrc,
                                }),
                            })
                            .await;
                    }
                    if let Some(v) = res.video {
                        let _ = tx
                            .send(UiMsg::SessionScoped {
                                session_gen: srtp_gen,
                                msg: Box::new(UiMsg::SrtpVideoReady {
                                    local_rx_port: v.local_rx_port,
                                    remote_tx_port: v.remote_tx_port,
                                    remote_key: v.remote_key,
                                    payload_type: v.payload_type,
                                    local_ssrc: v.local_ssrc,
                                    video_quality: res.video_quality,
                                }),
                            })
                            .await;
                    }
                }
            });
        }
        ConferenceEvent::ApplicationSharingNegotiated { sdp_answer } => {
            if sdp_answer.contains("m=video ") {
                if media.borrow().vbss_video_rx.is_some() || media.borrow().vbss_video_tx.is_some()
                {
                    info!("Ignoring duplicate VbSS ApplicationSharing SDP answer");
                    return;
                }
                super::super::vbss::spawn_vbss_answer_activation(ctx, sdp_answer);
                return;
            }
            if media.borrow().rdp_task.is_some() {
                info!("Ignoring duplicate/renegotiation ApplicationSharing SDP answer");
                return;
            }
            let Some(sfb_c) = ctx.active_sfb_client() else {
                return;
            };
            let offer_slot = Arc::clone(&ctx.app_sharing_offer);
            let rx_slot = Arc::clone(&ctx.sharer_frame_rx);
            let tx = tx_for_media.clone();
            let handle = rt_for_media.spawn(async move {
                let Some(offer) = offer_slot.lock().await.clone() else {
                    error!("ApplicationSharingNegotiated without local offer");
                    return;
                };
                let sharer_src = if offer.role == AppSharingRole::Sharer {
                    rx_slot
                        .lock()
                        .await
                        .take()
                        .map(|(frame_rx, width, height)| SharerFrameSource {
                            frame_rx,
                            width,
                            height,
                        })
                } else {
                    None
                };
                let (viewer_tx, mut viewer_rx) = tokio::sync::mpsc::channel::<RdpFrame>(8);
                let tx_fwd = tx.clone();
                let latest_slot: Arc<std::sync::Mutex<Option<RdpFrame>>> =
                    Arc::new(std::sync::Mutex::new(None));
                let pending_flag = Arc::new(std::sync::atomic::AtomicBool::new(false));
                let fwd = tokio::spawn(async move {
                    while let Some(frame) = viewer_rx.recv().await {
                        if let Ok(mut g) = latest_slot.lock() {
                            *g = Some(frame);
                        }
                        if !pending_flag.swap(true, std::sync::atomic::Ordering::AcqRel)
                            && tx_fwd
                                .send(UiMsg::RdpScreenFrameReady {
                                    slot: Arc::clone(&latest_slot),
                                    pending: Arc::clone(&pending_flag),
                                })
                                .await
                                .is_err()
                        {
                            break;
                        }
                    }
                });
                if let Err(e) =
                    run_appsharing_session(sfb_c, offer, &sdp_answer, sharer_src, Some(viewer_tx))
                        .await
                {
                    error!(error = %e, "ApplicationSharing session failed");
                }
                fwd.abort();
                let _ = tx.send(UiMsg::RdpScreenStopped).await;
            });
            media.borrow_mut().rdp_task = Some(handle);
        }
        ConferenceEvent::Error(err) => {
            error!(%err, "Conference backend error");
            if stack.visible_child_name().as_deref() == Some("join") {
                return;
            }
            let lower = err.to_ascii_lowercase();
            if err.starts_with("Reconnecting") || lower.contains("reconnecting") {
                let was_reconnecting = {
                    let mut m = media.borrow_mut();
                    let prev = m.is_reconnecting;
                    m.is_reconnecting = true;
                    prev
                };
                set_header_status(
                    &status_pill,
                    &status_dot,
                    &status_badge,
                    StatusKind::Waiting,
                    "Reconnecting…",
                    &err,
                );
                // Debounce ConnectionAlert sound/desktop notification to once per outage
                if !was_reconnecting {
                    dispatch_notification(
                        &app_for_quit,
                        &window_for_loop,
                        &media,
                        NotificationSound::ConnectionAlert,
                        "conflux-connection",
                        "Connection Interrupted",
                        &err,
                    );
                }
            } else {
                if lower.contains("disconnect")
                    || lower.contains("removed")
                    || lower.contains("kicked")
                {
                    media.borrow_mut().last_disconnect_error = Some(err.clone());
                }
                let is_terminal_media_loss = lower.contains("media disconnected")
                    || (media.borrow().is_reconnecting && lower.contains("disconnected"));
                if is_terminal_media_loss {
                    {
                        let mut m = media.borrow_mut();
                        m.is_reconnecting = false;
                        m.connected_since = None;
                    }
                    set_header_status(
                        &status_pill,
                        &status_dot,
                        &status_badge,
                        StatusKind::Off,
                        "Media lost",
                        &err,
                    );
                } else {
                    status_pill.set_tooltip_text(Some(&err));
                }
                // Surface non-reconnecting errors visibly via the stage toast banner
                reaction_toast_for_loop.set_text(&format!("⚠ {err}"));
                reaction_toast_for_loop.set_visible(true);
                let seq = reaction_gen_for_loop.get().wrapping_add(1);
                reaction_gen_for_loop.set(seq);
                let tl = reaction_toast_for_loop.clone();
                let tg = Rc::clone(&reaction_gen_for_loop);
                glib::timeout_add_seconds_local_once(5, move || {
                    if tg.get() == seq {
                        tl.set_visible(false);
                    }
                });
            }
        }
        _ => {}
    }
}
