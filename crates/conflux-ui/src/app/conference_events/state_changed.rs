use super::*;
use crate::session_machine::{SessionEffect, SessionInput};

pub(super) fn handle_state_changed(ctx: &Rc<AppContext>, st: ConferenceState) {
    let active_backend_for_loop = Arc::clone(&ctx.active_backend);
    let app_for_quit = ctx.app.clone();
    let breakout_banner_for_loop = ctx.meeting.breakout_active_banner.clone();
    let chat_recipient_dd_for_loop = ctx.meeting.chat_recipient_dropdown.clone();
    let chat_recipients_for_loop = Rc::clone(&ctx.chat_recipients);
    let e2ee_entry_for_loop = ctx.prejoin.e2ee_entry.clone();
    let join_btn_for_loop = ctx.prejoin.join_btn.clone();
    let join_in_flight_for_loop = Rc::clone(&ctx.join_in_flight);
    let join_status = ctx.prejoin.join_status.clone();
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
    let sm_effects = match &st {
        ConferenceState::Connecting => ctx.drive_session(SessionInput::ServerConnecting {
            session_gen: cur_gen,
        }),
        ConferenceState::InLobby => ctx.drive_session(SessionInput::ServerInLobby {
            session_gen: cur_gen,
        }),
        ConferenceState::Connected => ctx.drive_session(SessionInput::ServerConnected {
            session_gen: cur_gen,
        }),
        ConferenceState::Denied { .. } => ctx.drive_session(SessionInput::ServerDenied {
            session_gen: cur_gen,
        }),
        ConferenceState::Left | ConferenceState::Idle => {
            ctx.drive_session(SessionInput::ServerLeft {
                session_gen: cur_gen,
            })
        }
        ConferenceState::Failed(_) => ctx.drive_session(SessionInput::ServerFailed {
            session_gen: cur_gen,
        }),
    };
    if sm_effects.contains(&SessionEffect::DropStaleEvent)
        && !(matches!(st, ConferenceState::Connecting)
            && stack.visible_child_name().as_deref() == Some("meeting"))
    {
        return;
    }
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
            let was_in_meeting = stack.visible_child_name().as_deref() == Some("meeting")
                || sm_effects.contains(&SessionEffect::TeardownMedia);
            let (preserve_muted, preserve_cam, had_webrtc, had_live_media) = {
                let m = media.borrow();
                let muted = if m.has_active_call_audio() {
                    m.is_mic_muted()
                } else {
                    m.prejoin_join_muted
                };
                let cam = m.is_camera_active() || m.prejoin_cam_wanted;
                let had_w = m.webrtc_media_started || m.webrtc_media_pending;
                let live = m.webrtc_mic.is_some()
                    || m.webrtc_cmd_tx.is_some()
                    || m.webrtc_video_tx.is_some()
                    || m.webrtc_screen_tx.is_some()
                    || m.webrtc_media_started
                    || m.native_media_started
                    || m.screencast.is_some()
                    || m.inhibit_active;
                (muted, cam, had_w, live)
            };
            if had_live_media || was_in_meeting {
                if had_live_media {
                    ctx.teardown_media();
                } else {
                    let popout_to_close = {
                        let mut m = media.borrow_mut();
                        m.reset_active_meeting();
                        m.popout_window.take()
                    };
                    if let Some(w) = popout_to_close {
                        w.set_child(None::<&gtk4::Widget>);
                        w.destroy();
                    }
                    ctx.meeting
                        .video_picture
                        .set_paintable(None::<&gtk4::gdk::Paintable>);
                    clear_slide_pixbuf_cache();
                    ctx.meeting.typing_label.set_visible(false);
                    ctx.meeting.typing_label.set_text("");
                    ctx.rebuild_stage();
                }
                ctx.meeting.chat_new_msgs_btn.set_visible(false);
                ctx.meeting.wb_color_btn.set_label("● Red");
                while let Some(child) = participants_list.first_child() {
                    participants_list.remove(&child);
                }
                while let Some(child) = ctx.meeting.breakouts_list.first_child() {
                    ctx.meeting.breakouts_list.remove(&child);
                }
                while let Some(child) = ctx.meeting.breakout_assign_list.first_child() {
                    ctx.meeting.breakout_assign_list.remove(&child);
                }
                ctx.main_room_breakout_caps
                    .set((false, false, false, false, false));
                *ctx.main_room_self_participant_id.borrow_mut() = None;
                *ctx.active_conference_url.borrow_mut() = None;
                ctx.can_moderate.set(false);
                ctx.can_assign_presenter.set(false);
                ctx.can_whiteboard_draw.set(false);
                ctx.can_breakout_control.set(false);
                ctx.can_breakout_duration.set(false);
                ctx.can_breakout_free_join.set(false);
                ctx.can_breakout_broadcast.set(false);
                ctx.can_audio.set(true);
                ctx.can_video.set(true);
                ctx.can_screenshare.set(true);
                ctx.meeting.breakout_assign_box.set_visible(false);
                ctx.sync_breakout_phase_visibility();
                popout_check_for_loop.set_active(false);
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
            ctx.sync_session_machine_media();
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
                let start_deferred = if (m.webrtc_media_pending && !m.webrtc_media_started)
                    || (sm_effects
                        .iter()
                        .any(|fx| matches!(fx, SessionEffect::StartWebRtcMedia { .. }))
                        && !m.webrtc_media_started)
                {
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
            ctx.sync_session_machine_media();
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
                        let guard = backend_slot.read().await;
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
                                    error!(error = %e, "Failed to start deferred WebRTC media bridge");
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
            // When connected via a backend providing a native media session, start its
            // media negotiation & transport pipelines (never started while in Lobby).
            if let Some(native) = ctx.active_native_media() {
                let start_cfg = {
                    let mut m = media.borrow_mut();
                    if m.native_media_started {
                        None
                    } else {
                        m.native_media_started = true;
                        m.native_media = Some(Arc::clone(&native));
                        let display_name = {
                            let raw = ctx.prejoin.name_entry.text().trim().to_string();
                            if !raw.is_empty() {
                                raw
                            } else {
                                m.local_display_name.clone()
                            }
                        };
                        Some(conflux_media::NativeMediaStartConfig {
                            mic_device: m.selected_mic.clone(),
                            speaker_device: m.selected_speaker.clone(),
                            camera_device: m.selected_camera.clone(),
                            initial_mic_muted: m.prejoin_join_muted,
                            initial_speaker_muted: false,
                            initial_camera_wanted: m.prejoin_cam_wanted,
                            audio_dsp: Arc::clone(&m.audio_dsp),
                            background_effect: Arc::clone(&m.background_effect),
                            can_audio: ctx.can_audio.get(),
                            can_video: ctx.can_video.get(),
                            self_participant_id: m.self_participant_id.clone(),
                            local_display_name: display_name,
                        })
                    }
                };
                if let Some(cfg) = start_cfg {
                    let my_wgen = ctx
                        .webrtc_start_gen
                        .fetch_add(1, std::sync::atomic::Ordering::SeqCst)
                        + 1;
                    let my_sgen = session_gen_for_loop.load(std::sync::atomic::Ordering::SeqCst);
                    let mut ev_rx = native.start(rt_for_media.handle(), cfg);
                    let tx = tx_for_media.clone();
                    let fwd = rt_for_media.spawn(async move {
                        while let Some(ev) = ev_rx.recv().await {
                            if tx
                                .send(UiMsg::MediaScoped {
                                    session_gen: my_sgen,
                                    webrtc_gen: my_wgen,
                                    msg: Box::new(UiMsg::NativeMedia(ev)),
                                })
                                .await
                                .is_err()
                            {
                                break;
                            }
                        }
                    });
                    if let Some(prev) = media.borrow_mut().native_media_task.replace(fwd) {
                        prev.abort();
                    }
                }
            }
        }
        ConferenceState::Denied { reason } => {
            let reason = conflux_common::redact_embedded_url_secrets(&reason);
            let (disconnect_backends, clear_passphrase) = sm_effects
                .iter()
                .find_map(|fx| match fx {
                    SessionEffect::CleanupSession {
                        disconnect_backends,
                        clear_passphrase,
                    } => Some((*disconnect_backends, *clear_passphrase)),
                    _ => None,
                })
                .unwrap_or((true, true));
            ctx.teardown_media();
            ctx.cleanup_session_on_exit(disconnect_backends, clear_passphrase);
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
                let (disconnect_backends, clear_passphrase) = sm_effects
                    .iter()
                    .find_map(|fx| match fx {
                        SessionEffect::CleanupSession {
                            disconnect_backends,
                            clear_passphrase,
                        } => Some((*disconnect_backends, *clear_passphrase)),
                        _ => None,
                    })
                    .unwrap_or((true, true));
                let disconnect_reason = media.borrow_mut().last_disconnect_error.take();
                ctx.teardown_media();
                ctx.cleanup_session_on_exit(disconnect_backends, clear_passphrase);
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
                let (disconnect_backends, clear_passphrase) = sm_effects
                    .iter()
                    .find_map(|fx| match fx {
                        SessionEffect::CleanupSession {
                            disconnect_backends,
                            clear_passphrase,
                        } => Some((*disconnect_backends, *clear_passphrase)),
                        _ => None,
                    })
                    .unwrap_or((true, true));
                let disconnect_reason = media.borrow_mut().last_disconnect_error.take();
                ctx.teardown_media();
                ctx.cleanup_session_on_exit(disconnect_backends, clear_passphrase);
                if let Some(reason) = disconnect_reason {
                    crate::prejoin_view::set_join_status_error(&join_status, &reason);
                }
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
            let err = conflux_common::redact_embedded_url_secrets(&err);
            let (disconnect_backends, clear_passphrase) = sm_effects
                .iter()
                .find_map(|fx| match fx {
                    SessionEffect::CleanupSession {
                        disconnect_backends,
                        clear_passphrase,
                    } => Some((*disconnect_backends, *clear_passphrase)),
                    _ => None,
                })
                .unwrap_or((true, false));
            ctx.teardown_media();
            ctx.cleanup_session_on_exit(
                disconnect_backends,
                clear_passphrase || error_requests_passcode(&err),
            );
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
