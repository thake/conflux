use super::*;

pub(super) fn handle_state_changed(ctx: &Rc<AppContext>, st: ConferenceState) {
    let active_backend_for_loop = Arc::clone(&ctx.active_backend);
    let active_slide_for_loop = Rc::clone(&ctx.active_slide_for_draw);
    let app_for_quit = ctx.app.clone();
    let breakout_banner_for_loop = ctx.meeting.breakout_active_banner.clone();
    let chat_recipient_dd_for_loop = ctx.meeting.chat_recipient_dropdown.clone();
    let chat_recipients_for_loop = Rc::clone(&ctx.chat_recipients);
    let e2ee_entry_for_loop = ctx.prejoin.e2ee_entry.clone();
    let join_btn_for_loop = ctx.prejoin.join_btn.clone();
    let join_in_flight_for_loop = Rc::clone(&ctx.join_in_flight);
    let join_status = ctx.prejoin.join_status.clone();
    let latest_presentation = Rc::clone(&ctx.latest_presentation);
    let layout_btn_for_loop = ctx.header.layout_btn.clone();
    let lobby_label = ctx.lobby.lobby_label.clone();
    let media = Rc::clone(&ctx.media);
    let mic_bar_for_loop = ctx.settings.mic_level_bar.clone();
    let participants_list = ctx.meeting.participants_list.clone();
    let people_dock_for_loop = ctx.meeting.people_dock_btn.clone();
    let popout_check_for_loop = ctx.header.popout_screen_check.clone();
    let pp_box_for_loop = ctx.prejoin.passphrase_box.clone();
    let pp_hint_for_loop = ctx.prejoin.e2ee_active_hint.clone();
    let pp_lbl_for_loop = ctx.prejoin.passphrase_label.clone();
    let pp_mode_for_loop = Rc::clone(&ctx.active_passphrase_mode);
    let prejoin_mic_bar_for_loop = ctx.prejoin.prejoin_mic_bar.clone();
    let prejoin_mic_test_for_loop = ctx.prejoin.prejoin_mic_test_btn.clone();
    let protocol_badge_for_loop = ctx.header.protocol_badge.clone();
    let raise_hand_for_loop = ctx.meeting.raise_hand_btn.clone();
    let raised_state_for_loop = Rc::clone(&ctx.raised_state);
    let rt_for_media = Arc::clone(&ctx.rt);
    let session_gen_for_loop = Arc::clone(&ctx.session_gen);
    let show_sidebar_for_loop = ctx.header.show_sidebar_check.clone();
    let sidebar_dock_for_loop = ctx.meeting.sidebar_dock_btn.clone();
    let sidebar_for_loop = ctx.meeting.sidebar.clone();
    let sidebar_stack_for_loop = ctx.meeting.sidebar_stack.clone();
    let sidebar_title_for_loop = ctx.meeting.sidebar_title.clone();
    let stack = ctx.stack.clone();
    let status_badge = ctx.header.status_badge.clone();
    let status_dot = ctx.header.status_dot.clone();
    let status_pill = ctx.header.status_pill.clone();
    let test_mic_for_loop = ctx.settings.test_mic_btn.clone();
    let tx_for_media = ctx.ui_tx.clone();
    let wb_draw_bar_for_loop = ctx.meeting.whiteboard_draw_bar.clone();
    let wb_draw_toggle_for_loop = ctx.meeting.wb_draw_toggle_btn.clone();
    let webrtc_start_gen_for_loop = Arc::clone(&ctx.webrtc_start_gen);
    let webrtc_start_task_for_loop = Arc::clone(&ctx.webrtc_start_task);
    let window_for_loop = ctx.window.clone();
    let cur_gen = ctx.session_gen.load(std::sync::atomic::Ordering::SeqCst);
    let _ = match &st {
        ConferenceState::Connecting => {
            ctx.drive_session(crate::session_machine::SessionInput::ServerConnecting {
                session_gen: cur_gen,
            })
        }
        ConferenceState::InLobby => {
            ctx.drive_session(crate::session_machine::SessionInput::ServerInLobby {
                session_gen: cur_gen,
            })
        }
        ConferenceState::Connected => {
            ctx.drive_session(crate::session_machine::SessionInput::ServerConnected {
                session_gen: cur_gen,
            })
        }
        ConferenceState::Denied { .. } => {
            ctx.drive_session(crate::session_machine::SessionInput::ServerDenied {
                session_gen: cur_gen,
            })
        }
        ConferenceState::Left | ConferenceState::Idle => {
            ctx.drive_session(crate::session_machine::SessionInput::ServerLeft {
                session_gen: cur_gen,
            })
        }
        ConferenceState::Failed(_) => {
            ctx.drive_session(crate::session_machine::SessionInput::ServerFailed {
                session_gen: cur_gen,
            })
        }
    };
    match st {
        ConferenceState::Connecting => {
            // Ignore late `Connecting` events arriving on the Join screen after
            // a fast `JoinError` or `leave()` cleared `join_in_flight`.
            let cur_page = stack.visible_child_name();
            if cur_page.as_deref() == Some("meeting") {
                media.borrow_mut().is_reconnecting = true;
                set_header_status(
                    &status_pill,
                    &status_dot,
                    &status_badge,
                    StatusKind::Waiting,
                    "Reconnecting…",
                    "Reconnecting to meeting",
                );
            } else if join_in_flight_for_loop.get() || cur_page.as_deref() != Some("join") {
                set_header_status(
                    &status_pill,
                    &status_dot,
                    &status_badge,
                    StatusKind::Waiting,
                    "Connecting…",
                    "Connecting to meeting",
                );
            }
        }
        ConferenceState::InLobby => {
            join_in_flight_for_loop.set(false);
            join_btn_for_loop.set_sensitive(true);
            join_btn_for_loop.set_label(&tr("prejoin.join_now"));
            ctx.in_breakout_mode
                .store(false, std::sync::atomic::Ordering::SeqCst);
            ctx.breakout_gen
                .fetch_add(1, std::sync::atomic::Ordering::SeqCst);
            breakout_banner_for_loop.set_visible(false);
            ctx.meeting.breakout_active_label.set_visible(false);
            ctx.reaction_toast_gen
                .set(ctx.reaction_toast_gen.get().wrapping_add(1));
            ctx.meeting.reaction_toast_label.set_visible(false);
            ctx.meeting.reaction_toast_label.set_text("");
            let (preserve_muted, preserve_cam, had_webrtc, had_live_media) = {
                let m = media.borrow();
                let muted = if let Some(ref w) = m.webrtc_mic {
                    w.is_muted()
                } else if let Some(ref s) = m.srtp_audio {
                    s.is_muted()
                } else {
                    m.prejoin_join_muted
                };
                let cam = m.webrtc_video_tx.is_some()
                    || m.srtp_video_tx.is_some()
                    || m.prejoin_cam_wanted;
                let had_w = m.webrtc_media_started || m.webrtc_media_pending;
                let live = m.webrtc_mic.is_some()
                    || m.webrtc_cmd_tx.is_some()
                    || m.webrtc_video_tx.is_some()
                    || m.webrtc_screen_tx.is_some()
                    || m.webrtc_media_started
                    || m.srtp_audio.is_some()
                    || m.srtp_video_tx.is_some()
                    || m.srtp_video_rx.is_some()
                    || m.vbss_video_tx.is_some()
                    || m.vbss_video_rx.is_some()
                    || m.screencast.is_some()
                    || m.screen_capture.is_some()
                    || m.rdp_task.is_some()
                    || m.inhibit_active;
                (muted, cam, had_w, live)
            };
            if had_live_media {
                ctx.teardown_media();
                while let Some(child) = participants_list.first_child() {
                    participants_list.remove(&child);
                }
                popout_check_for_loop.set_active(false);
                *raised_state_for_loop.borrow_mut() = false;
                ctx.meeting.local_preview_hand_badge.set_visible(false);
                ctx.meeting.local_preview_reaction_badge.set_visible(false);
                ctx.meeting.local_preview_reaction_badge.set_text("");
                set_dock_btn_state(
                    &raise_hand_for_loop,
                    "conflux-hand-symbolic",
                    &tr("dock.raise_hand"),
                    DockStyle::Normal,
                );
                sync_chat_recipient_dropdown(
                    &chat_recipient_dd_for_loop,
                    &chat_recipients_for_loop,
                    &[],
                    false,
                );
                *active_slide_for_loop.borrow_mut() = None;
                *latest_presentation.borrow_mut() = None;
                wb_draw_toggle_for_loop.set_active(false);
                wb_draw_bar_for_loop.set_visible(false);
                ctx.meeting.participants_search.set_text("");
                ctx.reset_poll_ui(false);
                let lobby_tab = sidebar_stack_for_loop
                    .visible_child_name()
                    .map(|s| s.to_string())
                    .unwrap_or_else(|| "chat".into());
                let unread = media.borrow().unread_chat_count;
                sync_drawer_ui(
                    &sidebar_for_loop,
                    &sidebar_stack_for_loop,
                    &sidebar_title_for_loop,
                    &sidebar_dock_for_loop,
                    &people_dock_for_loop,
                    show_sidebar_for_loop.is_active(),
                    &lobby_tab,
                    0,
                    unread,
                );
            }
            {
                let mut m = media.borrow_mut();
                m.connected_since = None;
                m.is_reconnecting = false;
                m.breakout_active_name = None;
                m.breakout_active_deadline = None;
                m.prejoin_join_muted = preserve_muted;
                m.prejoin_cam_wanted = preserve_cam;
                if had_webrtc {
                    m.webrtc_media_pending = true;
                }
            }
            stack.set_visible_child_name("lobby");
            layout_btn_for_loop.set_visible(false);
            lobby_label.set_text("Waiting for moderator admission…");
            set_header_status(
                &status_pill,
                &status_dot,
                &status_badge,
                StatusKind::Waiting,
                "In Lobby",
                "Waiting for moderator admission",
            );
        }
        ConferenceState::Connected => {
            join_in_flight_for_loop.set(false);
            join_btn_for_loop.set_sensitive(true);
            join_btn_for_loop.set_label(&tr("prejoin.join_now"));
            let was_lobby = stack.visible_child_name().as_deref() == Some("lobby");
            stack.set_visible_child_name("meeting");
            layout_btn_for_loop.set_visible(true);
            ctx.sync_whiteboard_toolbar_visibility();
            let (elapsed_badge, start_deferred_webrtc) = {
                let mut m = media.borrow_mut();
                m.acquire_call_inhibit(&app_for_quit, &window_for_loop);
                m.drain_prejoin_and_test_pipelines_async(&rt_for_media);
                m.is_reconnecting = false;
                m.last_disconnect_error = None;
                let start_deferred = if m.webrtc_media_pending && !m.webrtc_media_started {
                    m.webrtc_media_pending = false;
                    m.webrtc_media_started = true;
                    true
                } else {
                    false
                };
                let started = *m
                    .connected_since
                    .get_or_insert_with(std::time::Instant::now);
                let secs = started.elapsed().as_secs();
                let mins = secs / 60;
                let badge = if mins >= 60 {
                    format!("{:02}:{:02}:{:02}", mins / 60, mins % 60, secs % 60)
                } else {
                    format!("{:02}:{:02}", mins, secs % 60)
                };
                (badge, start_deferred)
            };
            prejoin_mic_test_for_loop.set_label(&tr("prejoin.mic_test"));
            prejoin_mic_bar_for_loop.set_fraction(0.0);
            test_mic_for_loop.set_label(&tr("settings.test_mic"));
            mic_bar_for_loop.set_fraction(0.0);
            ctx.settings
                .test_video_preview
                .set_paintable(None::<&gdk::Paintable>);
            ctx.settings.test_video_preview.set_visible(false);
            ctx.settings
                .test_video_btn
                .set_label(&tr("settings.test_video"));
            set_header_status(
                &status_pill,
                &status_dot,
                &status_badge,
                StatusKind::Live,
                &elapsed_badge,
                "Connected to meeting",
            );
            if start_deferred_webrtc {
                let backend_slot = Arc::clone(&active_backend_for_loop);
                let gen_check = Arc::clone(&session_gen_for_loop);
                let start_gen = gen_check.load(std::sync::atomic::Ordering::SeqCst);
                let ws_gen_ref = Arc::clone(&webrtc_start_gen_for_loop);
                let my_ws_gen = ws_gen_ref.fetch_add(1, std::sync::atomic::Ordering::SeqCst) + 1;
                let tx = tx_for_media.clone();
                let handle = rt_for_media.spawn(async move {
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
                                    if gen_check.load(
                                        std::sync::atomic::Ordering::SeqCst,
                                    ) == start_gen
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
                                    error!(error = %e, "Failed to start deferred WebRTC/LiveKit media bridge");
                                }
                            }
                            break;
                        }
                        drop(guard);
                        tokio::time::sleep(std::time::Duration::from_millis(
                            50,
                        ))
                        .await;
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
            if was_lobby {
                dispatch_notification(
                    &app_for_quit,
                    &window_for_loop,
                    &media,
                    NotificationSound::LobbyAdmitted,
                    "conflux-admitted",
                    "Admitted to Meeting",
                    "You have been admitted from the lobby.",
                );
            }
            // When connected via SfB 2019 (`SfbBackend`), start UCWA ICE/SRTP A/V
            // negotiation and viewer application-sharing subscription.
            if let Some(sfb_c) = ctx.active_sfb_client() {
                let should_start_av = {
                    let mut m = media.borrow_mut();
                    if m.av_started {
                        false
                    } else {
                        m.av_started = true;
                        true
                    }
                };
                if should_start_av {
                    // Bump `webrtc_start_gen` so any prior `teardown_media()` async cleanup task
                    // from a Lobby/reconnect transition cannot clear this session's `nice_ice`,
                    // `vsr_task`, or `app_sharing_offer`.
                    ctx.webrtc_start_gen
                        .fetch_add(1, std::sync::atomic::Ordering::SeqCst);
                    let c = Arc::clone(&sfb_c);
                    let nice_slot = Arc::clone(&ctx.nice_ice);
                    let tx = tx_for_media.clone();
                    let (local_key_b64, local_vkey_b64) = {
                        let m = media.borrow();
                        (
                            m.local_srtp_key.to_sdp_inline_base64(),
                            m.local_video_srtp_key.to_sdp_inline_base64(),
                        )
                    };
                    let av_neg_slot = Arc::clone(&ctx.av_neg_task);
                    let mras_session_gen =
                        session_gen_for_loop.load(std::sync::atomic::Ordering::SeqCst);
                    let handle = rt_for_media.spawn(async move {
                        tokio::time::sleep(std::time::Duration::from_millis(150)).await;
                        let mras = c.read().await.fetch_media_relay_token().await.ok();
                        if let Some(ref tok) = mras {
                            let relay_summary = tok
                                .relays
                                .first()
                                .map(|r| r.host_name.clone())
                                .unwrap_or_else(|| "direct".into());
                            info!(relay = %relay_summary, "GTK4 session acquired MRAS TURN token");
                            let _ = tx
                                .send(UiMsg::SessionScoped {
                                    session_gen: mras_session_gen,
                                    msg: Box::new(UiMsg::MediaStatus(format!(
                                        "Connected (ICE / {relay_summary})"
                                    ))),
                                })
                                .await;
                        }
                        match start_av_negotiation_rw(
                            &c,
                            mras.as_ref(),
                            &local_key_b64,
                            Some(&local_vkey_b64),
                            true,
                            false,
                            false,
                        )
                        .await
                        {
                            Ok(nice) => {
                                *nice_slot.lock().await = Some(nice);
                            }
                            Err(e) => error!(error = %e, "GTK4 A/V negotiation failed"),
                        }
                    });
                    if let Ok(mut guard) = av_neg_slot.lock()
                        && let Some(prev) = guard.replace(handle)
                    {
                        prev.abort();
                    }
                }
                let should_start_as = {
                    let mut m = media.borrow_mut();
                    if !m.app_sharing_started {
                        m.app_sharing_started = true;
                        true
                    } else {
                        false
                    }
                };
                if should_start_as {
                    let c = Arc::clone(&sfb_c);
                    let offer_slot = Arc::clone(&ctx.app_sharing_offer);
                    let handle = rt_for_media.spawn(async move {
                        tokio::time::sleep(std::time::Duration::from_millis(600)).await;
                        if c.read().await.vbss_enabled().await {
                            // VbSS servers (`RTCASMCU`) connect on demand when a
                            // `ScreenShareStarted` event arrives or the user clicks Share.
                            return;
                        }
                        match c.read().await.start_application_sharing().await {
                            Ok(o) => {
                                info!("GTK4 sent addApplicationSharing viewer offer");
                                *offer_slot.lock().await = Some(o);
                            }
                            Err(e) => {
                                info!(error = %e, "addApplicationSharing not started on initial connect (will retry on ScreenShareStarted)");
                            }
                        }
                    });
                    if let Ok(mut g) = ctx.as_init_task.lock()
                        && let Some(prev) = g.replace(handle)
                    {
                        prev.abort();
                    }
                }
            }
        }
        ConferenceState::Denied { reason } => {
            let reason = conflux_common::redact_url_secrets(&reason);
            ctx.teardown_media();
            ctx.cleanup_session_on_exit(true, true);
            *latest_presentation.borrow_mut() = None;
            stack.set_visible_child_name("join");
            ctx.ensure_prejoin_mic_monitor();
            layout_btn_for_loop.set_visible(false);
            protocol_badge_for_loop.set_visible(false);
            breakout_banner_for_loop.set_visible(false);
            crate::prejoin_view::set_join_status_error(
                &join_status,
                &format!("Entry denied: {reason}"),
            );
            if error_requests_passcode(&reason) {
                pp_mode_for_loop.set(PassphraseMode::Passcode);
                pp_lbl_for_loop.set_text(&tr("prejoin.passcode_required"));
                e2ee_entry_for_loop.set_placeholder_text(Some(&tr("prejoin.passcode_placeholder")));
                pp_hint_for_loop.set_text(&tr("prejoin.passcode_detected_hint"));
                pp_hint_for_loop.set_visible(true);
                pp_box_for_loop.set_visible(true);
                e2ee_entry_for_loop.grab_focus();
            }
            set_header_status(
                &status_pill,
                &status_dot,
                &status_badge,
                StatusKind::Off,
                "Denied",
                &reason,
            );
        }
        ConferenceState::Left | ConferenceState::Idle => {
            let was_in_flight = join_in_flight_for_loop.get();
            join_in_flight_for_loop.set(false);
            join_btn_for_loop.set_sensitive(true);
            join_btn_for_loop.set_label(&tr("prejoin.join_now"));
            if stack.visible_child_name().as_deref() != Some("join") {
                let disconnect_reason = media.borrow_mut().last_disconnect_error.take();
                ctx.teardown_media();
                ctx.cleanup_session_on_exit(true, true);
                *latest_presentation.borrow_mut() = None;
                if let Some(reason) = disconnect_reason {
                    crate::prejoin_view::set_join_status_error(&join_status, &reason);
                } else {
                    crate::prejoin_view::clear_join_status(&join_status);
                }
                stack.set_visible_child_name("join");
                ctx.ensure_prejoin_mic_monitor();
                layout_btn_for_loop.set_visible(false);
                protocol_badge_for_loop.set_visible(false);
                breakout_banner_for_loop.set_visible(false);
                set_header_status(
                    &status_pill,
                    &status_dot,
                    &status_badge,
                    StatusKind::Off,
                    "Ready",
                    "Left meeting",
                );
            } else if was_in_flight
                || matches!(
                    status_badge.text().as_str(),
                    "Connecting…" | "Joining..." | "Resolving..."
                )
            {
                protocol_badge_for_loop.set_visible(false);
                set_header_status(
                    &status_pill,
                    &status_dot,
                    &status_badge,
                    StatusKind::Off,
                    "Ready",
                    "Disconnected",
                );
            }
        }
        ConferenceState::Failed(err) => {
            let err = conflux_common::redact_url_secrets(&err);
            ctx.teardown_media();
            ctx.cleanup_session_on_exit(true, error_requests_passcode(&err));
            *latest_presentation.borrow_mut() = None;
            stack.set_visible_child_name("join");
            ctx.ensure_prejoin_mic_monitor();
            layout_btn_for_loop.set_visible(false);
            protocol_badge_for_loop.set_visible(false);
            breakout_banner_for_loop.set_visible(false);
            crate::prejoin_view::set_join_status_error(
                &join_status,
                &format!("Connection failed: {err}"),
            );
            if error_requests_passcode(&err) {
                pp_mode_for_loop.set(PassphraseMode::Passcode);
                pp_lbl_for_loop.set_text(&tr("prejoin.passcode_required"));
                e2ee_entry_for_loop.set_placeholder_text(Some(&tr("prejoin.passcode_placeholder")));
                pp_hint_for_loop.set_text(&tr("prejoin.passcode_detected_hint"));
                pp_hint_for_loop.set_visible(true);
                pp_box_for_loop.set_visible(true);
                e2ee_entry_for_loop.grab_focus();
            }
            set_header_status(
                &status_pill,
                &status_dot,
                &status_badge,
                StatusKind::Off,
                "Error",
                &err,
            );
        }
    }
}
