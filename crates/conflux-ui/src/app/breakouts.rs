use super::context::{
    AppContext, can_commit_breakout_transition, repark_or_recover_main_backend,
    validate_breakout_join_url,
};
use crate::chat::sync_drawer_ui;
use crate::config::{UserSettings, redact_url_secrets};
use crate::i18n::tr;
use crate::registry::default_registry;
use crate::session_machine::{Page, SessionEffect, SessionInput};
use crate::state::UiMsg;
use crate::theme::{DockStyle, set_dock_btn_state};
use crate::ui_helpers::sync_chat_recipient_dropdown;
use conflux_core::{ConferenceEvent, ConferenceState};
use gtk4::prelude::*;
use std::rc::Rc;
use std::sync::Arc;
use tracing::{error, info};

pub(crate) fn handle_switch_to_breakout_room(
    ctx: &Rc<AppContext>,
    room_name: String,
    join_url: String,
) {
    if let Err(reason) =
        validate_breakout_join_url(ctx.active_conference_url.borrow().as_deref(), &join_url)
    {
        tracing::warn!(
            url = %conflux_common::redact_url_query(&join_url),
            %reason,
            "Blocked unsafe breakout room join URL"
        );
        ctx.show_toast(&reason, 5);
        super::conference_events::collaboration::sync_breakout_room_button_states(ctx);
        return;
    }
    let active_backend_for_loop = Arc::clone(&ctx.active_backend);
    let app_for_quit = ctx.app.clone();
    let breakout_banner_for_loop = ctx.meeting.breakout_active_banner.clone();
    let breakout_gen_for_loop = Arc::clone(&ctx.breakout_gen);
    let breakout_label_for_loop = ctx.meeting.breakout_active_label.clone();
    let breakout_task_for_loop = Arc::clone(&ctx.breakout_event_task);
    let chat_list = ctx.meeting.chat_list.clone();
    let chat_recipient_dd_for_loop = ctx.meeting.chat_recipient_dropdown.clone();
    let chat_recipients_for_loop = Rc::clone(&ctx.chat_recipients);
    let in_breakout_for_loop = Arc::clone(&ctx.in_breakout_mode);
    let media = Rc::clone(&ctx.media);
    let mic_bar_for_loop = ctx.settings.mic_level_bar.clone();
    let name_entry_for_media = ctx.prejoin.name_entry.clone();
    let parked_main_for_loop = Arc::clone(&ctx.parked_main_backend);
    let participants_list = ctx.meeting.participants_list.clone();
    let people_dock_for_loop = ctx.meeting.people_dock_btn.clone();
    let popout_check_for_loop = ctx.header.popout_screen_check.clone();
    let prejoin_mic_bar_for_loop = ctx.prejoin.prejoin_mic_bar.clone();
    let prejoin_mic_test_for_loop = ctx.prejoin.prejoin_mic_test_btn.clone();
    let raise_hand_for_loop = ctx.meeting.raise_hand_btn.clone();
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

    if stack.visible_child_name().as_deref() != Some("meeting") {
        return;
    }
    ctx.session_sm.borrow_mut().sync_page(Page::Meeting);
    let br_effects = ctx.drive_session(SessionInput::BreakoutSwitchStarted);
    if br_effects.contains(&SessionEffect::RejectStaleBreakout) {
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
    // Snapshot live mute, camera, call timer, breakout room list/plan/names, and countdown
    // timers BEFORE `teardown_media` (which calls `reset_active_meeting()`) so switching to a
    // breakout room never silently unmutes, loses an active webcam, resets the call timer, or
    // wipes main-room breakout sidebar state!
    let (
        preserve_muted,
        preserve_cam,
        preserve_since,
        preserve_timers,
        preserve_rooms,
        preserve_plan,
        preserve_room_names,
        preserve_br_name,
        preserve_br_deadline,
    ) = {
        let mut m = media.borrow_mut();
        let muted = m
            .webrtc_mic
            .as_ref()
            .map_or(m.prejoin_join_muted, |w| w.is_muted());
        let cam = m.webrtc_video_tx.is_some() || m.prejoin_cam_wanted;
        let since = m.connected_since;
        let timers = std::mem::take(&mut m.breakout_timers);
        let rooms = std::mem::take(&mut m.active_breakout_rooms);
        let plan = std::mem::take(&mut m.breakout_plan);
        let room_names = std::mem::take(&mut m.breakout_room_names);
        let br_name = m.breakout_active_name.take();
        let br_deadline = m.breakout_active_deadline.take();
        (
            muted,
            cam,
            since,
            timers,
            rooms,
            plan,
            room_names,
            br_name,
            br_deadline,
        )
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
        m.active_breakout_rooms = preserve_rooms;
        m.breakout_plan = preserve_plan;
        m.breakout_room_names = preserve_room_names;
        m.breakout_active_name = preserve_br_name;
        m.breakout_active_deadline = preserve_br_deadline;
    }
    ctx.sync_session_machine_media();
    prejoin_mic_test_for_loop.set_label(&tr("prejoin.mic_test"));
    prejoin_mic_bar_for_loop.set_fraction(0.0);
    test_mic_for_loop.set_label(&tr("settings.test_mic"));
    mic_bar_for_loop.set_fraction(0.0);
    wb_draw_toggle_for_loop.set_active(false);
    wb_draw_bar_for_loop.set_visible(false);
    popout_check_for_loop.set_active(false);
    ctx.reset_poll_ui(true);
    ctx.meeting.participants_search.set_text("");
    ctx.meeting.chat_new_msgs_btn.set_visible(false);
    super::conference_events::collaboration::sync_breakout_room_button_states(ctx);
    sync_chat_recipient_dropdown(
        &chat_recipient_dd_for_loop,
        &chat_recipients_for_loop,
        &[],
        false,
    );
    set_dock_btn_state(
        &raise_hand_for_loop,
        "conflux-hand-symbolic",
        &tr("dock.raise_hand"),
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
    let in_br_flag = Arc::clone(&in_breakout_for_loop);
    let expected_br_gen = session_gen_for_loop.load(std::sync::atomic::Ordering::SeqCst);
    let br_gen_ref = Arc::clone(&session_gen_for_loop);
    let my_br_op_gen = breakout_gen_for_loop.fetch_add(1, std::sync::atomic::Ordering::SeqCst) + 1;
    let br_op_gen_ref = Arc::clone(&breakout_gen_for_loop);
    let switch_effects = ctx.drive_session(SessionInput::BreakoutSwitchCommit {
        session_gen: expected_br_gen,
        breakout_gen: my_br_op_gen,
    });
    for fx in &switch_effects {
        if let SessionEffect::StartWebRtcMedia { start_gen } = fx {
            webrtc_start_gen_for_loop.store(*start_gen, std::sync::atomic::Ordering::SeqCst);
        }
    }
    ctx.sync_session_machine_media();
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
    let main_br_caps = ctx.main_room_breakout_caps.get();
    rt_for_media.spawn(async move {
    if !can_commit_breakout_transition(
        &br_gen_ref,
        expected_br_gen,
        &br_op_gen_ref,
        my_br_op_gen,
    ) {
        return;
    }
    // Abort any previous breakout event forwarder only if this transition is still current
    {
        let mut br_g = br_task_slot.lock().await;
        if !can_commit_breakout_transition(
            &br_gen_ref,
            expected_br_gen,
            &br_op_gen_ref,
            my_br_op_gen,
        ) {
            return;
        }
        if let Some(prev_task) = br_g.take() {
            prev_task.abort();
        }
    }
    // Park the main room backend (or take a previous breakout to leave outside locks)
    let prev_br_to_leave = {
        let mut parked = parked_slot.write().await;
        let mut active_g = active_slot.write().await;
        if !can_commit_breakout_transition(
            &br_gen_ref,
            expected_br_gen,
            &br_op_gen_ref,
            my_br_op_gen,
        ) {
            return;
        }
        let current = active_g.take();
        if parked.is_none() {
            *parked = current;
            None
        } else {
            current
        }
    };
    if let Some(mut prev_br) = prev_br_to_leave {
        let _ = prev_br.leave().await;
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
                        // Keep main-room breakout controls & banner authoritative, while merging
                        // breakout room collaboration capabilities (e.g. BBB promotes viewers to
                        // Moderator+Presenter inside breakouts for whiteboard, polls, screenshare).
                        ConferenceEvent::BreakoutRoomsUpdated(_) => {}
                        ConferenceEvent::CapabilitiesChanged(mut br_caps) => {
                            br_caps.breakout_rooms = main_br_caps.0;
                            br_caps.breakout_control = main_br_caps.1;
                            br_caps.breakout_duration = main_br_caps.2;
                            br_caps.breakout_free_join = main_br_caps.3;
                            br_caps.breakout_broadcast = main_br_caps.4;
                            if tx_ev
                                .send(UiMsg::BreakoutScoped {
                                    session_gen: expected_br_gen,
                                    breakout_gen: my_br_op_gen,
                                    msg: Box::new(UiMsg::CapabilitiesUpdated(br_caps)),
                                })
                                .await
                                .is_err()
                            {
                                break;
                            }
                        }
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
                let mut active_g = active_slot.write().await;
                if can_commit_breakout_transition(
                    &br_gen_ref,
                    expected_br_gen,
                    &br_op_gen_ref,
                    my_br_op_gen,
                ) {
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
    let app_for_quit = ctx.app.clone();
    let breakout_banner_for_loop = ctx.meeting.breakout_active_banner.clone();
    let breakout_gen_for_loop = Arc::clone(&ctx.breakout_gen);
    let breakout_task_for_loop = Arc::clone(&ctx.breakout_event_task);
    let chat_list = ctx.meeting.chat_list.clone();
    let chat_recipient_dd_for_loop = ctx.meeting.chat_recipient_dropdown.clone();
    let chat_recipients_for_loop = Rc::clone(&ctx.chat_recipients);
    let in_breakout_for_loop = Arc::clone(&ctx.in_breakout_mode);
    let media = Rc::clone(&ctx.media);
    let mic_bar_for_loop = ctx.settings.mic_level_bar.clone();
    let parked_main_for_loop = Arc::clone(&ctx.parked_main_backend);
    let participants_list = ctx.meeting.participants_list.clone();
    let people_dock_for_loop = ctx.meeting.people_dock_btn.clone();
    let popout_check_for_loop = ctx.header.popout_screen_check.clone();
    let prejoin_mic_bar_for_loop = ctx.prejoin.prejoin_mic_bar.clone();
    let prejoin_mic_test_for_loop = ctx.prejoin.prejoin_mic_test_btn.clone();
    let raise_hand_for_loop = ctx.meeting.raise_hand_btn.clone();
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
    ctx.session_sm.borrow_mut().sync_page(Page::Meeting);
    let ret_effects = ctx.drive_session(SessionInput::ReturnToMainStarted);
    if ret_effects.contains(&SessionEffect::RejectStaleBreakout) {
        return;
    }
    {
        let conf_url = crate::app::background_rules::current_conference_url(ctx);
        let _ =
            crate::app::background_rules::apply_for_context(ctx, conf_url.as_deref(), None, true);
    }
    info!("Returning from breakout room to main room");
    let (
        preserve_muted,
        preserve_cam,
        preserve_since,
        preserve_timers,
        preserve_rooms,
        preserve_plan,
        preserve_room_names,
    ) = {
        let mut m = media.borrow_mut();
        let muted = m
            .webrtc_mic
            .as_ref()
            .map_or(m.prejoin_join_muted, |w| w.is_muted());
        let cam = m.webrtc_video_tx.is_some() || m.prejoin_cam_wanted;
        let since = m.connected_since;
        let timers = std::mem::take(&mut m.breakout_timers);
        let rooms = std::mem::take(&mut m.active_breakout_rooms);
        let plan = std::mem::take(&mut m.breakout_plan);
        let room_names = std::mem::take(&mut m.breakout_room_names);
        (muted, cam, since, timers, rooms, plan, room_names)
    };
    ctx.teardown_media();
    // Keep `webrtc_media_started = true`, restore live mute + camera state (`C2`),
    // preserve `connected_since`, `breakout_timers`, and main-room breakout sidebar state so the
    // call timer and sidebar breakout countdowns/lists keep running, and re-acquire screen-sleep
    // inhibition since we are still in the call.
    {
        let mut m = media.borrow_mut();
        m.acquire_call_inhibit(&app_for_quit, &window_for_loop);
        m.webrtc_media_started = true;
        m.prejoin_join_muted = preserve_muted;
        m.prejoin_cam_wanted = preserve_cam;
        m.connected_since = Some(preserve_since.unwrap_or_else(std::time::Instant::now));
        m.breakout_timers = preserve_timers;
        m.active_breakout_rooms = preserve_rooms;
        m.breakout_plan = preserve_plan;
        m.breakout_room_names = preserve_room_names;
        m.breakout_active_deadline = None;
    }
    prejoin_mic_test_for_loop.set_label(&tr("prejoin.mic_test"));
    prejoin_mic_bar_for_loop.set_fraction(0.0);
    test_mic_for_loop.set_label(&tr("settings.test_mic"));
    mic_bar_for_loop.set_fraction(0.0);
    wb_draw_toggle_for_loop.set_active(false);
    wb_draw_bar_for_loop.set_visible(false);
    popout_check_for_loop.set_active(false);
    ctx.reset_poll_ui(true);
    ctx.meeting.participants_search.set_text("");
    ctx.meeting.chat_new_msgs_btn.set_visible(false);
    super::conference_events::collaboration::sync_breakout_room_button_states(ctx);
    sync_chat_recipient_dropdown(
        &chat_recipient_dd_for_loop,
        &chat_recipients_for_loop,
        &[],
        false,
    );
    set_dock_btn_state(
        &raise_hand_for_loop,
        "conflux-hand-symbolic",
        &tr("dock.raise_hand"),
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
    let active_slot = Arc::clone(&active_backend_for_loop);
    let parked_slot = Arc::clone(&parked_main_for_loop);
    let br_task_slot = Arc::clone(&breakout_task_for_loop);
    let in_br_flag = Arc::clone(&in_breakout_for_loop);
    let expected_ret_gen = session_gen_for_loop.load(std::sync::atomic::Ordering::SeqCst);
    let ret_gen_ref = Arc::clone(&session_gen_for_loop);
    let my_ret_op_gen = breakout_gen_for_loop.fetch_add(1, std::sync::atomic::Ordering::SeqCst) + 1;
    let ret_op_gen_ref = Arc::clone(&breakout_gen_for_loop);
    let ret_ws_gen_ref = Arc::clone(&webrtc_start_gen_for_loop);
    let commit_effects = ctx.drive_session(SessionInput::ReturnToMainCommit {
        session_gen: expected_ret_gen,
        breakout_gen: my_ret_op_gen,
    });
    let my_ret_ws_gen = commit_effects
        .iter()
        .find_map(|fx| match fx {
            SessionEffect::StartWebRtcMedia { start_gen } => {
                ret_ws_gen_ref.store(*start_gen, std::sync::atomic::Ordering::SeqCst);
                Some(*start_gen)
            }
            _ => None,
        })
        .unwrap_or_else(|| ret_ws_gen_ref.fetch_add(1, std::sync::atomic::Ordering::SeqCst) + 1);
    ctx.sync_session_machine_media();
    let saved_main_self_id = ctx.main_room_self_participant_id.borrow().clone();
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
    {
        let mut br_g = br_task_slot.lock().await;
        if !can_commit_breakout_transition(
            &ret_gen_ref,
            expected_ret_gen,
            &ret_op_gen_ref,
            my_ret_op_gen,
        ) {
            return;
        }
        if let Some(h) = br_g.take() {
            h.abort();
        }
    }
    // Lock `parked_slot` then `active_slot` together (same lock order as switch) so an immediate
    // Return before the switch task parked `main_backend` reclaims `main_backend` instead of
    // calling `leave()` on it!
    let (br_to_leave, parked_main) = {
        let mut parked_g = parked_slot.write().await;
        let mut active_g = active_slot.write().await;
        if !can_commit_breakout_transition(
            &ret_gen_ref,
            expected_ret_gen,
            &ret_op_gen_ref,
            my_ret_op_gen,
        ) {
            return;
        }
        if let Some(main_b) = parked_g.take() {
            (active_g.take(), Some(main_b))
        } else {
            (None, active_g.take())
        }
    };
    if let Some(mut br_backend) = br_to_leave {
        let _ = br_backend.leave().await;
    }
    if let Some(main_backend) = parked_main {
        if !can_commit_breakout_transition(
            &ret_gen_ref,
            expected_ret_gen,
            &ret_op_gen_ref,
            my_ret_op_gen,
        ) {
            repark_or_recover_main_backend(
                &active_slot,
                &parked_slot,
                &in_br_flag,
                (&ret_gen_ref, expected_ret_gen),
                &ret_ws_gen_ref,
                &tx_ret,
                main_backend,
            )
            .await;
            return;
        }
        let main_caps = main_backend.capabilities();
        let _ = tx_ret
            .send(UiMsg::BreakoutScoped {
                session_gen: expected_ret_gen,
                breakout_gen: my_ret_op_gen,
                msg: Box::new(UiMsg::CapabilitiesUpdated(main_caps)),
            })
            .await;
        if let Some(self_id) = saved_main_self_id {
            let _ = tx_ret
                .send(UiMsg::BreakoutScoped {
                    session_gen: expected_ret_gen,
                    breakout_gen: my_ret_op_gen,
                    msg: Box::new(UiMsg::Conference(ConferenceEvent::SelfParticipantId(
                        self_id,
                    ))),
                })
                .await;
        }
        for p in main_backend.participants().await {
            if !can_commit_breakout_transition(
                &ret_gen_ref,
                expected_ret_gen,
                &ret_op_gen_ref,
                my_ret_op_gen,
            ) {
                repark_or_recover_main_backend(
                    &active_slot,
                    &parked_slot,
                    &in_br_flag,
                    (&ret_gen_ref, expected_ret_gen),
                    &ret_ws_gen_ref,
                    &tx_ret,
                    main_backend,
                )
                .await;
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
                repark_or_recover_main_backend(
                    &active_slot,
                    &parked_slot,
                    &in_br_flag,
                    (&ret_gen_ref, expected_ret_gen),
                    &ret_ws_gen_ref,
                    &tx_ret,
                    main_backend,
                )
                .await;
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
        // Commit main_backend inside `active_slot.write()` BEFORE awaiting `tx_ret.send(...).await`
        // so a concurrent Leave or breakout switch can never leave `main_backend` overwriting the
        // newer transition or orphaned without `leave()`.
        let stale_main = {
            let mut active_g = active_slot.write().await;
            if can_commit_breakout_transition(
                &ret_gen_ref,
                expected_ret_gen,
                &ret_op_gen_ref,
                my_ret_op_gen,
            ) {
                *active_g = Some(main_backend);
                None
            } else {
                Some(main_backend)
            }
        };
        if let Some(stale_b) = stale_main {
            if let Ok(Some(bridge)) = media_res {
                let _ = bridge
                    .cmd_tx
                    .try_send(conflux_core::WebRtcMediaCommand::Close);
            }
            repark_or_recover_main_backend(
                &active_slot,
                &parked_slot,
                &in_br_flag,
                (&ret_gen_ref, expected_ret_gen),
                &ret_ws_gen_ref,
                &tx_ret,
                stale_b,
            )
            .await;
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
    ) && let Some(main_b) = active_slot.read().await.as_ref()
    {
        let _ = main_b
            .send_command(conflux_core::MeetingCommand::LeaveBreakoutRoom)
            .await;
    }
});
}
