#![allow(unused_imports)]
use super::context::{
    AppContext, can_commit_breakout_transition, cleanup_failed_join_forwarder, format_shortcut_hint,
};
use crate::chat::{
    MAX_CHAT_ROWS, append_chat_row_capped, make_chat_bubble, make_participant_row,
    make_system_divider, sync_drawer_ui, update_typing_label,
};
use crate::config::{
    NotificationSettings, UserSettings, extract_host_key, parse_tags, redact_url_secrets,
    suggest_room_name,
};
use crate::i18n::tr;
use crate::prejoin_view::{
    PassphraseMode, RoomListAction, append_passcode_to_url, detect_url_passphrase_mode,
    error_requests_passcode, extract_url_e2ee_secret, normalize_meeting_url,
    refresh_recent_meetings_popover, refresh_rooms_list,
};
use crate::presentation::{clear_slide_pixbuf_cache, render_presentation_slide_texture};
use crate::shortcuts::{
    ShortcutAction, assign_binding_resolving_conflicts, format_binding, matches_binding,
    matches_key_only,
};
use crate::stage::{rebuild_stage, sync_popout_window};
use crate::state::{
    BreakoutTimerEntry, LayoutMode, UiMsg, format_breakout_countdown,
    hot_switch_audio_devices_selective, hot_switch_camera_device,
};
use crate::theme::{
    DockStyle, StatusKind, apply_appearance, set_dock_btn_state, set_header_status,
    set_self_pip_speaking,
};
use crate::ui_helpers::{
    DEPARTED_RECIPIENT_SENTINEL, attach_moderator_menu, dispatch_notification,
    format_compact_protocol_badge, format_participant_status_label, sync_chat_recipient_dropdown,
};
use conflux_core::{
    ConferenceEvent, ConferenceState, CreateBreakoutRoomsRequest, SharerFrameSource,
    activate_av_bridges, default_registry, renegotiate_av_video, run_appsharing_session,
    start_av_negotiation,
};
use conflux_media::{
    AudioPipeline, BackgroundEffect, BackgroundPreset, MicLevelMonitor, MultiStreamVideoReceiver,
    NotificationSound, RdpFrame, RemoteVideoStream, ScreenCaptureSource, SrtpAudioTransport,
    SrtpEndpointConfig, SrtpVideoSender, VideoPipeline, VideoSource, WebRtcAudioPlayer,
    WebRtcMicSender, WebRtcVideoDecoderTile, WebRtcVideoSender, play_sound_cue, play_test_chime,
    request_wayland_screencast,
};
use conflux_sfb::{AppSharingRole, MeetingEvent, MeetingState, NiceIceSession, SrtpKeyMaterial};
use gtk4::gdk;
use gtk4::gio;
use gtk4::glib;
use gtk4::prelude::*;
use gtk4::{Box as GtkBox, Button, CheckButton, EventControllerKey, Label, Orientation};
use std::cell::RefCell;
use std::rc::Rc;
use std::sync::Arc;
use tracing::{error, info};

pub(crate) fn handle_switch_to_breakout_room(
    ctx: &Rc<AppContext>,
    room_name: String,
    join_url: String,
) {
    if let Err(reason) =
        validate_breakout_join_url(ctx.main_session_scope.borrow().as_ref(), &join_url)
    {
        tracing::warn!(
            url = %conflux_common::redact_url_query(&join_url),
            %reason,
            "Blocked unsafe breakout room join URL"
        );
        ctx.show_toast(&reason, 5);
        return;
    }
    let active_backend_for_loop = Arc::clone(&ctx.active_backend);
    let active_polls_for_loop = Arc::clone(&ctx.active_polls);
    let active_slide_for_loop = Rc::clone(&ctx.active_slide_for_draw);
    let app_for_quit = ctx.app.clone();
    let breakout_banner_for_loop = ctx.meeting.breakout_active_banner.clone();
    let breakout_gen_for_loop = Arc::clone(&ctx.breakout_gen);
    let breakout_label_for_loop = ctx.meeting.breakout_active_label.clone();
    let breakout_task_for_loop = Arc::clone(&ctx.breakout_event_task);
    let breakouts_list_for_loop = ctx.meeting.breakouts_list.clone();
    let chat_list = ctx.meeting.chat_list.clone();
    let chat_recipient_dd_for_loop = ctx.meeting.chat_recipient_dropdown.clone();
    let chat_recipients_for_loop = Rc::clone(&ctx.chat_recipients);
    let current_poll_id_for_loop = Rc::clone(&ctx.current_poll_id);
    let in_breakout_for_loop = Arc::clone(&ctx.in_breakout_mode);
    let media = Rc::clone(&ctx.media);
    let mic_bar_for_loop = ctx.settings.mic_level_bar.clone();
    let name_entry_for_media = ctx.prejoin.name_entry.clone();
    let parked_main_for_loop = Arc::clone(&ctx.parked_main_backend);
    let participants_list = ctx.meeting.participants_list.clone();
    let people_dock_for_loop = ctx.meeting.people_dock_btn.clone();
    let poll_cancel_for_loop = ctx.meeting.poll_cancel_btn.clone();
    let poll_options_for_loop = ctx.meeting.poll_options_box.clone();
    let poll_publish_for_loop = ctx.meeting.poll_publish_btn.clone();
    let poll_question_for_loop = ctx.meeting.poll_question_label.clone();
    let poll_status_for_loop = ctx.meeting.poll_status_label.clone();
    let polls_dock_for_loop = ctx.meeting.polls_dock_btn.clone();
    let popout_check_for_loop = ctx.header.popout_screen_check.clone();
    let prejoin_mic_bar_for_loop = ctx.prejoin.prejoin_mic_bar.clone();
    let prejoin_mic_test_for_loop = ctx.prejoin.prejoin_mic_test_btn.clone();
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
    let test_mic_for_loop = ctx.settings.test_mic_btn.clone();
    let tx_for_media = ctx.ui_tx.clone();
    let wb_draw_bar_for_loop = ctx.meeting.whiteboard_draw_bar.clone();
    let wb_draw_toggle_for_loop = ctx.meeting.wb_draw_toggle_btn.clone();
    let window_for_loop = ctx.window.clone();

    if stack.visible_child_name().as_deref() != Some("meeting") {
        return;
    }
    let safe_url = redact_url_secrets(&join_url);
    info!(%room_name, join_url = %safe_url, "Switching in-place to breakout room");
    {
        let mut m = media.borrow_mut();
        m.breakout_active_name = Some(room_name.clone());
        if m.breakout_active_deadline.is_none() {
            m.breakout_active_deadline = m.breakout_timers.first().and_then(|t| t.deadline);
        }
    }
    {
        let conf_url = crate::app::background_rules::current_conference_url(ctx);
        let _ = crate::app::background_rules::apply_for_context(
            ctx,
            conf_url.as_deref(),
            Some(room_name.as_str()),
            true,
        );
    }
    // Snapshot live mute, camera, call timer, and breakout countdown timers
    // BEFORE `teardown_media` so switching to a breakout room never silently
    // unmutes, loses an active webcam, resets the call timer, or freezes
    // breakout countdowns!
    let (preserve_muted, preserve_cam, preserve_since, preserve_timers) = {
        let mut m = media.borrow_mut();
        let muted = m
            .webrtc_mic
            .as_ref()
            .map_or(m.prejoin_join_muted, |w| w.is_muted());
        let cam = m.webrtc_video_tx.is_some() || m.prejoin_cam_wanted;
        let since = m.connected_since;
        let timers = std::mem::take(&mut m.breakout_timers);
        (muted, cam, since, timers)
    };
    breakout_label_for_loop.set_text(&room_name);
    breakout_banner_for_loop.set_visible(true);
    ctx.teardown_media();
    {
        let mut m = media.borrow_mut();
        m.acquire_call_inhibit(&app_for_quit, &window_for_loop);
        m.prejoin_join_muted = preserve_muted;
        m.prejoin_cam_wanted = preserve_cam;
        m.connected_since = preserve_since;
        m.breakout_timers = preserve_timers;
    }
    prejoin_mic_test_for_loop.set_label(&tr("prejoin.mic_test"));
    prejoin_mic_bar_for_loop.set_fraction(0.0);
    test_mic_for_loop.set_label(&tr("settings.test_mic"));
    mic_bar_for_loop.set_fraction(0.0);
    *active_slide_for_loop.borrow_mut() = None;
    wb_draw_toggle_for_loop.set_active(false);
    wb_draw_bar_for_loop.set_visible(false);
    popout_check_for_loop.set_active(false);
    *current_poll_id_for_loop.borrow_mut() = None;
    media.borrow_mut().has_unread_poll = false;
    poll_publish_for_loop.set_sensitive(false);
    poll_cancel_for_loop.set_sensitive(false);
    poll_question_for_loop.set_text(&tr("polls.no_active"));
    poll_status_for_loop.set_text(&tr("polls.waiting_hint"));
    while let Some(child) = poll_options_for_loop.first_child() {
        poll_options_for_loop.remove(&child);
    }
    let on_polls = show_sidebar_for_loop.is_active()
        && sidebar_stack_for_loop.visible_child_name().as_deref() == Some("polls");
    set_dock_btn_state(
        &polls_dock_for_loop,
        "view-list-symbolic",
        &tr("dock.polls"),
        if on_polls {
            DockStyle::Active
        } else {
            DockStyle::Normal
        },
    );
    fn enable_br_buttons(w: &gtk4::Widget) {
        if let Ok(b) = w.clone().downcast::<gtk4::Button>() {
            b.set_sensitive(true);
        }
        let mut c = w.first_child();
        while let Some(child) = c {
            enable_br_buttons(&child);
            c = child.next_sibling();
        }
    }
    enable_br_buttons(breakouts_list_for_loop.upcast_ref());
    sync_chat_recipient_dropdown(
        &chat_recipient_dd_for_loop,
        &chat_recipients_for_loop,
        &[],
        false,
    );
    *raised_state_for_loop.borrow_mut() = false;
    set_dock_btn_state(
        &raise_hand_for_loop,
        "conflux-hand-symbolic",
        "Raise Hand",
        DockStyle::Normal,
    );
    while let Some(child) = participants_list.first_child() {
        participants_list.remove(&child);
    }
    while let Some(child) = chat_list.first_child() {
        chat_list.remove(&child);
    }
    {
        let mut m = media.borrow_mut();
        m.unread_chat_count = 0;
        m.first_unread_chat_row = None;
    }
    let cur_tab = sidebar_stack_for_loop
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
        &cur_tab,
        0,
        0,
    );
    in_breakout_for_loop.store(true, std::sync::atomic::Ordering::SeqCst);
    let active_slot = Arc::clone(&active_backend_for_loop);
    let parked_slot = Arc::clone(&parked_main_for_loop);
    let br_task_slot = Arc::clone(&breakout_task_for_loop);
    let br_polls_slot = Arc::clone(&active_polls_for_loop);
    let in_br_flag = Arc::clone(&in_breakout_for_loop);
    let expected_br_gen = session_gen_for_loop.load(std::sync::atomic::Ordering::SeqCst);
    let br_gen_ref = Arc::clone(&session_gen_for_loop);
    let my_br_op_gen = breakout_gen_for_loop.fetch_add(1, std::sync::atomic::Ordering::SeqCst) + 1;
    let br_op_gen_ref = Arc::clone(&breakout_gen_for_loop);
    let tx_br = tx_for_media.clone();
    let display_name = {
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
    rt_for_media.spawn(async move {
    if !can_commit_breakout_transition(
        &br_gen_ref,
        expected_br_gen,
        &br_op_gen_ref,
        my_br_op_gen,
    ) {
        return;
    }
    // Abort any previous breakout event forwarder
    if let Some(prev_task) = br_task_slot.lock().await.take() {
        prev_task.abort();
    }
    // Park the main room backend (or leave a previous breakout if hopping rooms)
    {
        let mut parked = parked_slot.lock().await;
        let current = active_slot.lock().await.take();
        if parked.is_none() {
            *parked = current;
        } else if let Some(mut prev_br) = current {
            let _ = prev_br.leave().await;
        }
    }
    if !can_commit_breakout_transition(
        &br_gen_ref,
        expected_br_gen,
        &br_op_gen_ref,
        my_br_op_gen,
    ) {
        return;
    }
    let registry = default_registry();
    match registry.create_backend_for_url(&join_url) {
        Ok(mut br_backend) => {
            let mut rx = br_backend.subscribe();
            let tx_ev = tx_br.clone();
            let flag = Arc::clone(&in_br_flag);
            let fwd_sess_gen = Arc::clone(&br_gen_ref);
            let fwd_op_gen = Arc::clone(&br_op_gen_ref);
            let fwd = tokio::spawn(async move {
                let mut saw_connected = false;
                loop {
                    let ev = match rx.recv().await {
                        Ok(ev) => ev,
                        Err(tokio::sync::broadcast::error::RecvError::Lagged(skipped)) => {
                            tracing::warn!(skipped, "Breakout room event forwarder lagged");
                            continue;
                        }
                        Err(tokio::sync::broadcast::error::RecvError::Closed) => break,
                    };
                    if !flag.load(std::sync::atomic::Ordering::SeqCst)
                        || !can_commit_breakout_transition(
                            &fwd_sess_gen,
                            expected_br_gen,
                            &fwd_op_gen,
                            my_br_op_gen,
                        )
                    {
                        break;
                    }
                    match ev {
                        ConferenceEvent::StateChanged(ConferenceState::Connected) => {
                            saw_connected = true;
                            if tx_ev
                                .send(UiMsg::BreakoutScoped {
                                    session_gen: expected_br_gen,
                                    breakout_gen: my_br_op_gen,
                                    msg: Box::new(UiMsg::Conference(
                                        ConferenceEvent::StateChanged(
                                            ConferenceState::Connected,
                                        ),
                                    )),
                                })
                                .await
                                .is_err()
                            {
                                break;
                            }
                        }
                        ConferenceEvent::StateChanged(ConferenceState::Left)
                            if saw_connected =>
                        {
                            let _ = tx_ev
                                .send(UiMsg::BreakoutScoped {
                                    session_gen: expected_br_gen,
                                    breakout_gen: my_br_op_gen,
                                    msg: Box::new(UiMsg::ReturnToMainRoom),
                                })
                                .await;
                            break;
                        }
                        ConferenceEvent::StateChanged(
                            ConferenceState::Failed(reason)
                            | ConferenceState::Denied { reason },
                        ) => {
                            let _ = tx_ev
                                .send(UiMsg::BreakoutScoped {
                                    session_gen: expected_br_gen,
                                    breakout_gen: my_br_op_gen,
                                    msg: Box::new(UiMsg::ActionErrorToast(
                                        format!(
                                            "Breakout room ended: {reason}"
                                        ),
                                    )),
                                })
                                .await;
                            let _ = tx_ev
                                .send(UiMsg::BreakoutScoped {
                                    session_gen: expected_br_gen,
                                    breakout_gen: my_br_op_gen,
                                    msg: Box::new(UiMsg::ReturnToMainRoom),
                                })
                                .await;
                            break;
                        }
                        ConferenceEvent::StateChanged(
                            ConferenceState::Connecting
                            | ConferenceState::InLobby
                            | ConferenceState::Idle
                            | ConferenceState::Left,
                        ) => {}
                        // Keep main-room breakout controls & banner authoritative
                        ConferenceEvent::BreakoutRoomsUpdated(_)
                        | ConferenceEvent::CapabilitiesChanged(_) => {}
                        other => {
                            if tx_ev
                                .send(UiMsg::BreakoutScoped {
                                    session_gen: expected_br_gen,
                                    breakout_gen: my_br_op_gen,
                                    msg: Box::new(UiMsg::Conference(other)),
                                })
                                .await
                                .is_err()
                            {
                                break;
                            }
                        }
                    }
                }
            });
            let fwd_abort = fwd.abort_handle();
            {
                let mut br_g = br_task_slot.lock().await;
                if !can_commit_breakout_transition(
                    &br_gen_ref,
                    expected_br_gen,
                    &br_op_gen_ref,
                    my_br_op_gen,
                ) {
                    fwd_abort.abort();
                    return;
                }
                if let Some(prev) = br_g.replace(fwd) {
                    prev.abort();
                }
            }
            if let Err(e) = br_backend.join(&join_url, &display_name).await {
                fwd_abort.abort();
                if can_commit_breakout_transition(
                    &br_gen_ref,
                    expected_br_gen,
                    &br_op_gen_ref,
                    my_br_op_gen,
                ) {
                    error!(error = %e, "Failed to connect to breakout room; returning to main room");
                    let _ = tx_br
                        .send(UiMsg::BreakoutScoped {
                            session_gen: expected_br_gen,
                            breakout_gen: my_br_op_gen,
                            msg: Box::new(UiMsg::ActionErrorToast(format!(
                                "Failed to join breakout room: {e}"
                            ))),
                        })
                        .await;
                    let _ = tx_br
                        .send(UiMsg::BreakoutScoped {
                            session_gen: expected_br_gen,
                            breakout_gen: my_br_op_gen,
                            msg: Box::new(UiMsg::ReturnToMainRoom),
                        })
                        .await;
                }
                return;
            }
            let stale_br = {
                let mut active_g = active_slot.lock().await;
                if can_commit_breakout_transition(
                    &br_gen_ref,
                    expected_br_gen,
                    &br_op_gen_ref,
                    my_br_op_gen,
                ) {
                    *br_polls_slot.lock().await = br_backend.polls();
                    *active_g = Some(br_backend);
                    None
                } else {
                    Some(br_backend)
                }
            };
            if let Some(mut stale_b) = stale_br {
                fwd_abort.abort();
                let _ = stale_b.leave().await;
            }
        }
        Err(e) => {
            error!(error = %e, "Unsupported breakout room URL; returning to main room");
            if can_commit_breakout_transition(
                &br_gen_ref,
                expected_br_gen,
                &br_op_gen_ref,
                my_br_op_gen,
            ) {
                let _ = tx_br
                    .send(UiMsg::BreakoutScoped {
                        session_gen: expected_br_gen,
                        breakout_gen: my_br_op_gen,
                        msg: Box::new(UiMsg::ActionErrorToast(format!(
                            "Failed to join breakout room: {e}"
                        ))),
                    })
                    .await;
                let _ = tx_br
                    .send(UiMsg::BreakoutScoped {
                        session_gen: expected_br_gen,
                        breakout_gen: my_br_op_gen,
                        msg: Box::new(UiMsg::ReturnToMainRoom),
                    })
                    .await;
            }
        }
    }
});
}

pub(crate) fn handle_return_to_main_room(ctx: &Rc<AppContext>) {
    let active_backend_for_loop = Arc::clone(&ctx.active_backend);
    let active_breakouts_for_loop = Arc::clone(&ctx.active_breakouts);
    let active_polls_for_loop = Arc::clone(&ctx.active_polls);
    let active_slide_for_loop = Rc::clone(&ctx.active_slide_for_draw);
    let app_for_quit = ctx.app.clone();
    let breakout_banner_for_loop = ctx.meeting.breakout_active_banner.clone();
    let breakout_gen_for_loop = Arc::clone(&ctx.breakout_gen);
    let breakout_task_for_loop = Arc::clone(&ctx.breakout_event_task);
    let breakouts_list_for_loop = ctx.meeting.breakouts_list.clone();
    let chat_list = ctx.meeting.chat_list.clone();
    let chat_recipient_dd_for_loop = ctx.meeting.chat_recipient_dropdown.clone();
    let chat_recipients_for_loop = Rc::clone(&ctx.chat_recipients);
    let current_poll_id_for_loop = Rc::clone(&ctx.current_poll_id);
    let in_breakout_for_loop = Arc::clone(&ctx.in_breakout_mode);
    let media = Rc::clone(&ctx.media);
    let mic_bar_for_loop = ctx.settings.mic_level_bar.clone();
    let parked_main_for_loop = Arc::clone(&ctx.parked_main_backend);
    let participants_list = ctx.meeting.participants_list.clone();
    let people_dock_for_loop = ctx.meeting.people_dock_btn.clone();
    let poll_cancel_for_loop = ctx.meeting.poll_cancel_btn.clone();
    let poll_options_for_loop = ctx.meeting.poll_options_box.clone();
    let poll_publish_for_loop = ctx.meeting.poll_publish_btn.clone();
    let poll_question_for_loop = ctx.meeting.poll_question_label.clone();
    let poll_status_for_loop = ctx.meeting.poll_status_label.clone();
    let polls_dock_for_loop = ctx.meeting.polls_dock_btn.clone();
    let popout_check_for_loop = ctx.header.popout_screen_check.clone();
    let prejoin_mic_bar_for_loop = ctx.prejoin.prejoin_mic_bar.clone();
    let prejoin_mic_test_for_loop = ctx.prejoin.prejoin_mic_test_btn.clone();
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
    let test_mic_for_loop = ctx.settings.test_mic_btn.clone();
    let tx_for_media = ctx.ui_tx.clone();
    let wb_draw_bar_for_loop = ctx.meeting.whiteboard_draw_bar.clone();
    let wb_draw_toggle_for_loop = ctx.meeting.wb_draw_toggle_btn.clone();
    let webrtc_start_gen_for_loop = Arc::clone(&ctx.webrtc_start_gen);
    let window_for_loop = ctx.window.clone();

    breakout_banner_for_loop.set_visible(false);
    media.borrow_mut().breakout_active_name = None;
    if stack.visible_child_name().as_deref() != Some("meeting") {
        in_breakout_for_loop.store(false, std::sync::atomic::Ordering::SeqCst);
        return;
    }
    if !in_breakout_for_loop.swap(false, std::sync::atomic::Ordering::SeqCst) {
        return;
    }
    {
        let conf_url = crate::app::background_rules::current_conference_url(ctx);
        let _ =
            crate::app::background_rules::apply_for_context(ctx, conf_url.as_deref(), None, true);
    }
    info!("Returning from breakout room to main room");
    let (preserve_muted, preserve_cam, preserve_since, preserve_timers) = {
        let mut m = media.borrow_mut();
        let muted = m
            .webrtc_mic
            .as_ref()
            .map_or(m.prejoin_join_muted, |w| w.is_muted());
        let cam = m.webrtc_video_tx.is_some() || m.prejoin_cam_wanted;
        let since = m.connected_since;
        let timers = std::mem::take(&mut m.breakout_timers);
        (muted, cam, since, timers)
    };
    ctx.teardown_media();
    // Keep `webrtc_media_started = true`, restore live mute + camera state (`C2`),
    // preserve `connected_since` and `breakout_timers` so the call timer and
    // sidebar breakout countdowns keep running, and re-acquire screen-sleep
    // inhibition since we are still in the call.
    {
        let mut m = media.borrow_mut();
        m.acquire_call_inhibit(&app_for_quit, &window_for_loop);
        m.webrtc_media_started = true;
        m.prejoin_join_muted = preserve_muted;
        m.prejoin_cam_wanted = preserve_cam;
        m.connected_since = Some(preserve_since.unwrap_or_else(std::time::Instant::now));
        m.breakout_timers = preserve_timers;
        m.breakout_active_deadline = None;
    }
    prejoin_mic_test_for_loop.set_label(&tr("prejoin.mic_test"));
    prejoin_mic_bar_for_loop.set_fraction(0.0);
    test_mic_for_loop.set_label(&tr("settings.test_mic"));
    mic_bar_for_loop.set_fraction(0.0);
    *active_slide_for_loop.borrow_mut() = None;
    wb_draw_toggle_for_loop.set_active(false);
    wb_draw_bar_for_loop.set_visible(false);
    popout_check_for_loop.set_active(false);
    *current_poll_id_for_loop.borrow_mut() = None;
    media.borrow_mut().has_unread_poll = false;
    poll_publish_for_loop.set_sensitive(false);
    poll_cancel_for_loop.set_sensitive(false);
    poll_question_for_loop.set_text(&tr("polls.no_active"));
    poll_status_for_loop.set_text(&tr("polls.waiting_hint"));
    while let Some(child) = poll_options_for_loop.first_child() {
        poll_options_for_loop.remove(&child);
    }
    let on_polls = show_sidebar_for_loop.is_active()
        && sidebar_stack_for_loop.visible_child_name().as_deref() == Some("polls");
    set_dock_btn_state(
        &polls_dock_for_loop,
        "view-list-symbolic",
        &tr("dock.polls"),
        if on_polls {
            DockStyle::Active
        } else {
            DockStyle::Normal
        },
    );
    fn enable_br_buttons(w: &gtk4::Widget) {
        if let Ok(b) = w.clone().downcast::<gtk4::Button>() {
            b.set_sensitive(true);
        }
        let mut c = w.first_child();
        while let Some(child) = c {
            enable_br_buttons(&child);
            c = child.next_sibling();
        }
    }
    enable_br_buttons(breakouts_list_for_loop.upcast_ref());
    sync_chat_recipient_dropdown(
        &chat_recipient_dd_for_loop,
        &chat_recipients_for_loop,
        &[],
        false,
    );
    *raised_state_for_loop.borrow_mut() = false;
    set_dock_btn_state(
        &raise_hand_for_loop,
        "conflux-hand-symbolic",
        "Raise Hand",
        DockStyle::Normal,
    );
    while let Some(child) = participants_list.first_child() {
        participants_list.remove(&child);
    }
    while let Some(child) = chat_list.first_child() {
        chat_list.remove(&child);
    }
    {
        let mut m = media.borrow_mut();
        m.unread_chat_count = 0;
        m.first_unread_chat_row = None;
    }
    let ret_tab = sidebar_stack_for_loop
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
        &ret_tab,
        0,
        0,
    );
    // Re-enable any breakout room "Join" buttons that were disabled on click
    fn enable_all_buttons(w: &gtk4::Widget) {
        if let Ok(b) = w.clone().downcast::<gtk4::Button>() {
            b.set_sensitive(true);
        }
        let mut c = w.first_child();
        while let Some(child) = c {
            enable_all_buttons(&child);
            c = child.next_sibling();
        }
    }
    enable_all_buttons(breakouts_list_for_loop.upcast_ref());
    let active_slot = Arc::clone(&active_backend_for_loop);
    let parked_slot = Arc::clone(&parked_main_for_loop);
    let br_task_slot = Arc::clone(&breakout_task_for_loop);
    let br_ctrl_slot = Arc::clone(&active_breakouts_for_loop);
    let ret_polls_slot = Arc::clone(&active_polls_for_loop);
    let expected_ret_gen = session_gen_for_loop.load(std::sync::atomic::Ordering::SeqCst);
    let ret_gen_ref = Arc::clone(&session_gen_for_loop);
    let my_ret_op_gen = breakout_gen_for_loop.fetch_add(1, std::sync::atomic::Ordering::SeqCst) + 1;
    let ret_op_gen_ref = Arc::clone(&breakout_gen_for_loop);
    let ret_ws_gen_ref = Arc::clone(&webrtc_start_gen_for_loop);
    let my_ret_ws_gen = ret_ws_gen_ref.fetch_add(1, std::sync::atomic::Ordering::SeqCst) + 1;
    let tx_ret = tx_for_media.clone();
    rt_for_media.spawn(async move {
    if !can_commit_breakout_transition(
        &ret_gen_ref,
        expected_ret_gen,
        &ret_op_gen_ref,
        my_ret_op_gen,
    ) {
        return;
    }
    if let Some(h) = br_task_slot.lock().await.take() {
        h.abort();
    }
    if let Some(mut br_backend) = active_slot.lock().await.take() {
        let _ = br_backend.leave().await;
    }
    if let Some(mut main_backend) = parked_slot.lock().await.take() {
        if !can_commit_breakout_transition(
            &ret_gen_ref,
            expected_ret_gen,
            &ret_op_gen_ref,
            my_ret_op_gen,
        ) {
            if ret_gen_ref.load(std::sync::atomic::Ordering::SeqCst)
                == expected_ret_gen
            {
                *parked_slot.lock().await = Some(main_backend);
            } else {
                let _ = main_backend.leave().await;
            }
            return;
        }
        for p in main_backend.participants().await {
            if !can_commit_breakout_transition(
                &ret_gen_ref,
                expected_ret_gen,
                &ret_op_gen_ref,
                my_ret_op_gen,
            ) {
                if ret_gen_ref.load(std::sync::atomic::Ordering::SeqCst)
                    == expected_ret_gen
                {
                    *parked_slot.lock().await = Some(main_backend);
                } else {
                    let _ = main_backend.leave().await;
                }
                return;
            }
            let _ = tx_ret
                .send(UiMsg::BreakoutScoped {
                    session_gen: expected_ret_gen,
                    breakout_gen: my_ret_op_gen,
                    msg: Box::new(UiMsg::Conference(
                        ConferenceEvent::ParticipantJoined(p),
                    )),
                })
                .await;
        }
        if let Some(pres) = main_backend.presentation()
            && let Ok(Some(slide)) = pres.current_slide().await
        {
            if !can_commit_breakout_transition(
                &ret_gen_ref,
                expected_ret_gen,
                &ret_op_gen_ref,
                my_ret_op_gen,
            ) {
                if ret_gen_ref.load(std::sync::atomic::Ordering::SeqCst)
                    == expected_ret_gen
                {
                    *parked_slot.lock().await = Some(main_backend);
                } else {
                    let _ = main_backend.leave().await;
                }
                return;
            }
            let _ = tx_ret
                .send(UiMsg::BreakoutScoped {
                    session_gen: expected_ret_gen,
                    breakout_gen: my_ret_op_gen,
                    msg: Box::new(UiMsg::Conference(
                        ConferenceEvent::PresentationUpdated(slide),
                    )),
                })
                .await;
        }
        let mut media_res = main_backend.start_webrtc_media().await;
        if media_res.is_err()
            && can_commit_breakout_transition(
                &ret_gen_ref,
                expected_ret_gen,
                &ret_op_gen_ref,
                my_ret_op_gen,
            )
        {
            tokio::time::sleep(std::time::Duration::from_millis(400)).await;
            if can_commit_breakout_transition(
                &ret_gen_ref,
                expected_ret_gen,
                &ret_op_gen_ref,
                my_ret_op_gen,
            ) {
                media_res = main_backend.start_webrtc_media().await;
            }
        }
        // Commit main_backend inside `active_slot.lock()` BEFORE awaiting `tx_ret.send(...).await`
        // so a concurrent Leave or breakout switch can never leave `main_backend` overwriting the
        // newer transition or orphaned without `leave()`.
        let stale_main = {
            let mut active_g = active_slot.lock().await;
            if can_commit_breakout_transition(
                &ret_gen_ref,
                expected_ret_gen,
                &ret_op_gen_ref,
                my_ret_op_gen,
            ) {
                *ret_polls_slot.lock().await = main_backend.polls();
                *active_g = Some(main_backend);
                None
            } else {
                Some(main_backend)
            }
        };
        if let Some(mut stale_b) = stale_main {
            if let Ok(Some(bridge)) = media_res {
                let _ = bridge
                    .cmd_tx
                    .try_send(conflux_core::WebRtcMediaCommand::Close);
            }
            if ret_gen_ref.load(std::sync::atomic::Ordering::SeqCst) == expected_ret_gen {
                *parked_slot.lock().await = Some(stale_b);
            } else {
                let _ = stale_b.leave().await;
            }
            return;
        }
        match media_res {
            Ok(Some(bridge)) => {
                let _ = tx_ret
                    .send(UiMsg::WebRtcMediaReady {
                        start_gen: my_ret_ws_gen,
                        bridge,
                    })
                    .await;
            }
            Ok(None) => {
                let _ = tx_ret
                    .send(UiMsg::WebRtcMediaFailed { start_gen: my_ret_ws_gen })
                    .await;
            }
            Err(e) => {
                tracing::warn!(error = %e, "Failed to restart main-room media after returning from breakout");
                let _ = tx_ret
                    .send(UiMsg::WebRtcMediaFailed { start_gen: my_ret_ws_gen })
                    .await;
            }
        }
    }
    if can_commit_breakout_transition(
        &ret_gen_ref,
        expected_ret_gen,
        &ret_op_gen_ref,
        my_ret_op_gen,
    ) && let Some(ctrl) = br_ctrl_slot.lock().await.clone()
    {
        let _ = ctrl.leave_room().await;
    }
});
}

/// Validates a server-supplied breakout `join_url` before switching backends.
///
/// Prevents SSRF and cross-protocol pivots by rejecting link-local/unspecified hosts globally
/// and enforcing exact origin + `protocol_id` parity whenever `main_scope` is recorded.
pub(crate) fn validate_breakout_join_url(
    main_scope: Option<&(String, String)>,
    join_url: &str,
) -> Result<(), String> {
    let parsed_origin = conflux_common::derive_http_origin(join_url)
        .ok_or_else(|| "Refused invalid breakout room URL".to_string())?;
    let host = parsed_origin
        .split("://")
        .nth(1)
        .unwrap_or("")
        .split(':')
        .next()
        .unwrap_or("");
    if conflux_common::is_link_local_or_unspecified_host(host) {
        return Err("Refused unsafe breakout room host".to_string());
    }
    if let Some((main_origin, main_proto)) = main_scope {
        if !conflux_common::is_same_origin(main_origin, join_url) {
            return Err("Refused cross-origin breakout room URL".to_string());
        }
        let detected = default_registry().detect(join_url).map(|p| p.protocol_id());
        if detected != Some(main_proto.as_str()) {
            return Err("Refused cross-protocol breakout room URL".to_string());
        }
    }
    Ok(())
}

#[cfg(test)]
mod breakout_security_tests {
    use super::validate_breakout_join_url;

    #[test]
    fn rejects_cross_origin_and_cross_protocol_breakout_urls() {
        let scope = ("https://bbb.example.org".to_string(), "bbb".to_string());
        assert!(
            validate_breakout_join_url(
                Some(&scope),
                "https://bbb.example.org/html5client/join?sessionToken=abc"
            )
            .is_ok()
        );
        // Cross-origin SSRF / external host rejected
        assert!(
            validate_breakout_join_url(
                Some(&scope),
                "http://127.0.0.1:8080/html5client/join?sessionToken=abc"
            )
            .is_err()
        );
        assert!(
            validate_breakout_join_url(
                Some(&scope),
                "https://evil.example.org/html5client/join?sessionToken=abc"
            )
            .is_err()
        );
        // Cross-protocol pivot on same host rejected (e.g. BBB -> SfB/CMS)
        assert!(
            validate_breakout_join_url(Some(&scope), "https://bbb.example.org/invited.sf?id=123")
                .is_err()
        );
        // Link-local metadata host rejected even without main_scope
        assert!(
            validate_breakout_join_url(None, "http://169.254.169.254/latest/meta-data/").is_err()
        );
    }
}
