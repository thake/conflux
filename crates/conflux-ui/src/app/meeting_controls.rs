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
use crate::i18n::{tr, tr_fmt};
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

pub(crate) fn wire_meeting_controls(ctx: &Rc<AppContext>) {
    let active_backend = Arc::clone(&ctx.active_backend);
    let active_breakouts = Arc::clone(&ctx.active_breakouts);
    let active_polls = Arc::clone(&ctx.active_polls);
    let active_slide_for_draw = Rc::clone(&ctx.active_slide_for_draw);
    let breakout_broadcast_btn = ctx.meeting.breakout_broadcast_btn.clone();
    let breakout_broadcast_entry = ctx.meeting.breakout_broadcast_entry.clone();
    let breakout_close_all_btn = ctx.meeting.breakout_close_all_btn.clone();
    let breakout_create_btn = ctx.meeting.breakout_create_btn.clone();
    let breakout_leave_btn = ctx.meeting.breakout_leave_btn.clone();
    let breakout_room_count_spin = ctx.meeting.breakout_room_count_spin.clone();
    let breakouts_dock_btn = ctx.meeting.breakouts_dock_btn.clone();
    let can_whiteboard_draw = Rc::clone(&ctx.can_whiteboard_draw);
    let chat_buffer = ctx.meeting.chat_buffer.clone();
    let chat_list = ctx.meeting.chat_list.clone();
    let chat_recipient_dropdown = ctx.meeting.chat_recipient_dropdown.clone();
    let chat_recipients = Rc::clone(&ctx.chat_recipients);
    let chat_send_btn = ctx.meeting.chat_send_btn.clone();
    let chat_view = ctx.meeting.chat_view.clone();
    let current_poll_id = Rc::clone(&ctx.current_poll_id);
    let in_breakout_mode = Arc::clone(&ctx.in_breakout_mode);
    let media = Rc::clone(&ctx.media);
    let mod_mute_all_btn = ctx.meeting.mod_mute_all_btn.clone();
    let people_dock_btn = ctx.meeting.people_dock_btn.clone();
    let poll_cancel_btn = ctx.meeting.poll_cancel_btn.clone();
    let poll_publish_btn = ctx.meeting.poll_publish_btn.clone();
    let poll_question_entry = ctx.meeting.poll_question_entry.clone();
    let poll_start_yn_btn = ctx.meeting.poll_start_yn_btn.clone();
    let polls_dock_btn = ctx.meeting.polls_dock_btn.clone();
    let raise_hand_btn = ctx.meeting.raise_hand_btn.clone();
    let raised_state = Rc::clone(&ctx.raised_state);
    let reaction_buttons = ctx.meeting.reaction_buttons.clone();
    let reactions_btn = ctx.meeting.reactions_btn.clone();
    let rt = Arc::clone(&ctx.rt);
    let session_gen = Arc::clone(&ctx.session_gen);
    let show_sidebar_check = ctx.header.show_sidebar_check.clone();
    let sidebar = ctx.meeting.sidebar.clone();
    let sidebar_dock_btn = ctx.meeting.sidebar_dock_btn.clone();
    let sidebar_stack = ctx.meeting.sidebar_stack.clone();
    let sidebar_title = ctx.meeting.sidebar_title.clone();
    let ui_tx = ctx.ui_tx.clone();
    let video_picture = ctx.meeting.video_picture.clone();
    let wb_clear_btn = ctx.meeting.wb_clear_btn.clone();
    let wb_color_btn = ctx.meeting.wb_color_btn.clone();
    let wb_color_idx = Rc::clone(&ctx.wb_color_idx);
    let wb_draw_toggle_btn = ctx.meeting.wb_draw_toggle_btn.clone();

    // --- Button Handlers ---
    // Wire Raise Hand dock button (capability-driven via MeetingBackend::set_raise_hand)
    {
        let backend_slot = Arc::clone(&active_backend);
        let rt_c = Arc::clone(&rt);
        let tx_rh = ui_tx.clone();
        let sgen_rh = Arc::clone(&session_gen);
        let raised_state = Rc::clone(&raised_state);
        let btn_c = raise_hand_btn.clone();
        let self_hand_badge = ctx.meeting.local_preview_hand_badge.clone();
        raise_hand_btn.connect_clicked(move |_| {
            let next = {
                let mut r = raised_state.borrow_mut();
                *r = !*r;
                *r
            };
            self_hand_badge.set_visible(next);
            if next {
                set_dock_btn_state(
                    &btn_c,
                    "conflux-hand-symbolic",
                    &tr("dock.lower_hand"),
                    DockStyle::Active,
                );
            } else {
                set_dock_btn_state(
                    &btn_c,
                    "conflux-hand-symbolic",
                    &tr("dock.raise_hand"),
                    DockStyle::Normal,
                );
            }
            let backend_slot = Arc::clone(&backend_slot);
            let tx_rh = tx_rh.clone();
            let sgen = sgen_rh.load(std::sync::atomic::Ordering::SeqCst);
            rt_c.spawn(async move {
                if let Some(backend) = backend_slot.lock().await.as_ref()
                    && let Err(e) = backend.set_raise_hand(next).await
                {
                    error!(error = %e, "Failed to toggle raise hand");
                    let _ = tx_rh
                        .send(UiMsg::SessionScoped {
                            session_gen: sgen,
                            msg: Box::new(UiMsg::RaiseHandFailed {
                                reverted_to: !next,
                                error: e.to_string(),
                            }),
                        })
                        .await;
                }
            });
        });
    }

    // Wire Breakouts dock button & moderator breakout controls (protocol-agnostic via BreakoutController)
    {
        let sidebar = sidebar.clone();
        let sidebar_stack = sidebar_stack.clone();
        let sidebar_title = sidebar_title.clone();
        let show_sidebar_check = show_sidebar_check.clone();
        let chat_dock_c = sidebar_dock_btn.clone();
        let people_dock_c = people_dock_btn.clone();
        let breakouts_btn_c = breakouts_dock_btn.clone();
        let polls_btn_c = polls_dock_btn.clone();
        let media_c = Rc::clone(&media);
        breakouts_dock_btn.connect_clicked(move |_| {
            let currently_open = show_sidebar_check.is_active()
                && sidebar_stack.visible_child_name().as_deref() == Some("breakouts");
            if currently_open {
                show_sidebar_check.set_active(false);
            } else {
                sidebar_stack.set_visible_child_name("breakouts");
                if !show_sidebar_check.is_active() {
                    show_sidebar_check.set_active(true);
                } else {
                    let (count, unread) = {
                        let m = media_c.borrow();
                        (m.roster_participants.len(), m.unread_chat_count)
                    };
                    sync_drawer_ui(
                        &sidebar,
                        &sidebar_stack,
                        &sidebar_title,
                        &chat_dock_c,
                        &people_dock_c,
                        true,
                        "breakouts",
                        count,
                        unread,
                    );
                    sidebar_title.set_text(&tr("sidebar.breakouts_title"));
                    set_dock_btn_state(
                        &breakouts_btn_c,
                        "view-grid-symbolic",
                        &tr("dock.rooms"),
                        DockStyle::Active,
                    );
                    let has_unread_poll = media_c.borrow().has_unread_poll;
                    let polls_lbl = if has_unread_poll {
                        "Polls •".to_string()
                    } else {
                        tr("dock.polls")
                    };
                    set_dock_btn_state(
                        &polls_btn_c,
                        "view-list-symbolic",
                        &polls_lbl,
                        if has_unread_poll {
                            DockStyle::Unread
                        } else {
                            DockStyle::Normal
                        },
                    );
                }
            }
        });
    }
    {
        let ctx_spin = Rc::downgrade(ctx);
        breakout_room_count_spin.connect_value_changed(move |_| {
            if let Some(c) = ctx_spin.upgrade() {
                super::breakout_templates::rebuild_breakout_room_name_rows(&c);
                super::breakout_assign::rebuild_breakout_assignment_panel(&c);
            }
        });
    }
    {
        let ctx_auto = Rc::downgrade(ctx);
        ctx.meeting
            .breakout_auto_assign_btn
            .connect_clicked(move |_| {
                if let Some(c) = ctx_auto.upgrade() {
                    let room_count = c
                        .meeting
                        .breakout_room_count_spin
                        .value_as_int()
                        .clamp(1, 24) as u32;
                    let user_ids: Vec<String> = c
                        .media
                        .borrow()
                        .roster_participants
                        .iter()
                        .map(|(id, _)| id.clone())
                        .collect();
                    c.breakout_plan
                        .borrow_mut()
                        .auto_assign_round_robin(&user_ids, room_count);
                    super::breakout_assign::rebuild_breakout_assignment_panel(&c);
                }
            });
    }
    {
        let ctx_clr = Rc::downgrade(ctx);
        ctx.meeting
            .breakout_clear_assign_btn
            .connect_clicked(move |_| {
                if let Some(c) = ctx_clr.upgrade() {
                    c.breakout_plan.borrow_mut().clear();
                    super::breakout_assign::rebuild_breakout_assignment_panel(&c);
                }
            });
    }
    {
        let br_slot = Arc::clone(&active_breakouts);
        let count_spin = breakout_room_count_spin.clone();
        let dur_spin = ctx.meeting.breakout_duration_spin.clone();
        let free_join_chk = ctx.meeting.breakout_free_join_check.clone();
        let can_dur = Rc::clone(&ctx.can_breakout_duration);
        let can_fj = Rc::clone(&ctx.can_breakout_free_join);
        let names_br = Rc::clone(&ctx.breakout_room_names);
        let plan_br = Rc::clone(&ctx.breakout_plan);
        let rt_c = Arc::clone(&rt);
        let tx_err = ui_tx.clone();
        let sgen_bc = Arc::clone(&session_gen);
        breakout_create_btn.connect_clicked(move |_| {
            let room_count = count_spin.value_as_int().clamp(1, 24) as u32;
            let duration_minutes = dur_spin.value_as_int().clamp(1, 180) as u32;
            let free_join = free_join_chk.is_active();
            let draft_names = names_br.borrow().clone();
            let assignments = plan_br.borrow().to_request_assignments(room_count);
            let req = super::breakout_templates::build_create_breakout_request(
                room_count,
                &draft_names,
                duration_minutes,
                free_join,
                can_dur.get(),
                can_fj.get(),
                assignments,
            );
            let br_slot = Arc::clone(&br_slot);
            let tx_err = tx_err.clone();
            let sgen = sgen_bc.load(std::sync::atomic::Ordering::SeqCst);
            rt_c.spawn(async move {
                if let Some(ctrl) = br_slot.lock().await.clone()
                    && let Err(e) = ctrl.create_rooms(req).await
                {
                    error!(error = %e, "Failed to create breakout rooms");
                    let _ = tx_err
                        .send(UiMsg::SessionScoped {
                            session_gen: sgen,
                            msg: Box::new(UiMsg::ActionErrorToast(tr_fmt(
                                "breakouts.err_create",
                                &[("err", &e.to_string())],
                            ))),
                        })
                        .await;
                }
            });
        });
    }
    {
        let br_slot = Arc::clone(&active_breakouts);
        let rt_c = Arc::clone(&rt);
        let tx_err = ui_tx.clone();
        let sgen_ex = Arc::clone(&session_gen);
        let ctx_ex = Rc::downgrade(ctx);
        ctx.meeting.breakout_extend_btn.connect_clicked(move |btn| {
            btn.set_sensitive(false);
            let btn_w = btn.downgrade();
            let ctx_w = ctx_ex.clone();
            let br_slot = Arc::clone(&br_slot);
            let tx_err = tx_err.clone();
            let sgen = sgen_ex.load(std::sync::atomic::Ordering::SeqCst);
            let (done_tx, done_rx) = tokio::sync::oneshot::channel::<bool>();
            rt_c.spawn(async move {
                let mut ok = false;
                if let Some(ctrl) = br_slot.lock().await.clone() {
                    match ctrl.extend_rooms(5).await {
                        Ok(()) => ok = true,
                        Err(e) => {
                            error!(error = %e, "Failed to extend breakout rooms");
                            let _ = tx_err
                                .send(UiMsg::SessionScoped {
                                    session_gen: sgen,
                                    msg: Box::new(UiMsg::ActionErrorToast(tr_fmt(
                                        "breakouts.err_extend",
                                        &[("err", &e.to_string())],
                                    ))),
                                })
                                .await;
                        }
                    }
                }
                let _ = done_tx.send(ok);
            });
            glib::spawn_future_local(async move {
                let ok = done_rx.await.unwrap_or(false);
                if let Some(b) = btn_w.upgrade() {
                    b.set_sensitive(true);
                }
                if ok && let Some(c) = ctx_w.upgrade() {
                    c.show_toast(&tr("breakouts.extended_toast"), 3);
                }
            });
        });
    }
    {
        let br_slot = Arc::clone(&active_breakouts);
        let rt_c = Arc::clone(&rt);
        let tx_err = ui_tx.clone();
        let sgen_cl = Arc::clone(&session_gen);
        breakout_close_all_btn.connect_clicked(move |_| {
            let br_slot = Arc::clone(&br_slot);
            let tx_err = tx_err.clone();
            let sgen = sgen_cl.load(std::sync::atomic::Ordering::SeqCst);
            rt_c.spawn(async move {
                if let Some(ctrl) = br_slot.lock().await.clone()
                    && let Err(e) = ctrl.close_all_rooms().await
                {
                    error!(error = %e, "Failed to close breakout rooms");
                    let _ = tx_err
                        .send(UiMsg::SessionScoped {
                            session_gen: sgen,
                            msg: Box::new(UiMsg::ActionErrorToast(tr_fmt(
                                "breakouts.err_close",
                                &[("err", &e.to_string())],
                            ))),
                        })
                        .await;
                }
            });
        });
    }
    {
        let br_slot = Arc::clone(&active_breakouts);
        let in_br = Arc::clone(&in_breakout_mode);
        let tx_ret = ui_tx.clone();
        let sgen_lv = Arc::clone(&session_gen);
        let rt_c = Arc::clone(&rt);
        breakout_leave_btn.connect_clicked(move |_| {
            let br_slot = Arc::clone(&br_slot);
            let in_br = Arc::clone(&in_br);
            let tx_ret = tx_ret.clone();
            let sgen = sgen_lv.load(std::sync::atomic::Ordering::SeqCst);
            rt_c.spawn(async move {
                if in_br.load(std::sync::atomic::Ordering::SeqCst) {
                    let _ = tx_ret
                        .send(UiMsg::SessionScoped {
                            session_gen: sgen,
                            msg: Box::new(UiMsg::ReturnToMainRoom),
                        })
                        .await;
                } else if let Some(ctrl) = br_slot.lock().await.clone()
                    && let Err(e) = ctrl.leave_room().await
                {
                    error!(error = %e, "Failed to leave breakout room");
                    let _ = tx_ret
                        .send(UiMsg::SessionScoped {
                            session_gen: sgen,
                            msg: Box::new(UiMsg::ActionErrorToast(tr_fmt(
                                "breakouts.err_leave",
                                &[("err", &e.to_string())],
                            ))),
                        })
                        .await;
                }
            });
        });
    }
    {
        let br_slot = Arc::clone(&active_breakouts);
        let entry = breakout_broadcast_entry.clone();
        let tx_bc = ui_tx.clone();
        let sgen_bd = Arc::clone(&session_gen);
        let rt_c = Arc::clone(&rt);
        breakout_broadcast_btn.connect_clicked(move |_| {
            let msg = entry.text().to_string();
            if msg.trim().is_empty() {
                return;
            }
            entry.set_text("");
            let br_slot = Arc::clone(&br_slot);
            let tx_bc = tx_bc.clone();
            let sgen = sgen_bd.load(std::sync::atomic::Ordering::SeqCst);
            rt_c.spawn(async move {
                if let Some(ctrl) = br_slot.lock().await.clone()
                    && let Err(e) = ctrl.send_broadcast_message(&msg).await
                {
                    error!(error = %e, "Failed to broadcast to breakouts");
                    let _ = tx_bc
                        .send(UiMsg::SessionScoped {
                            session_gen: sgen,
                            msg: Box::new(UiMsg::BreakoutBroadcastFailed {
                                text: msg,
                                error: e.to_string(),
                            }),
                        })
                        .await;
                }
            });
        });
        let bc_btn_enter = breakout_broadcast_btn.clone();
        breakout_broadcast_entry.connect_activate(move |_| {
            bc_btn_enter.emit_clicked();
        });
    }

    // Wire Polls dock button & moderator quick-poll controls (protocol-agnostic via PollController)
    {
        let sidebar = sidebar.clone();
        let sidebar_stack = sidebar_stack.clone();
        let sidebar_title = sidebar_title.clone();
        let show_sidebar_check = show_sidebar_check.clone();
        let chat_dock_c = sidebar_dock_btn.clone();
        let people_dock_c = people_dock_btn.clone();
        let breakouts_btn_c = breakouts_dock_btn.clone();
        let polls_btn_c = polls_dock_btn.clone();
        let media_c = Rc::clone(&media);
        polls_dock_btn.connect_clicked(move |_| {
            let currently_open = show_sidebar_check.is_active()
                && sidebar_stack.visible_child_name().as_deref() == Some("polls");
            if currently_open {
                show_sidebar_check.set_active(false);
            } else {
                sidebar_stack.set_visible_child_name("polls");
                media_c.borrow_mut().has_unread_poll = false;
                if !show_sidebar_check.is_active() {
                    show_sidebar_check.set_active(true);
                } else {
                    let (count, unread) = {
                        let m = media_c.borrow();
                        (m.roster_participants.len(), m.unread_chat_count)
                    };
                    sync_drawer_ui(
                        &sidebar,
                        &sidebar_stack,
                        &sidebar_title,
                        &chat_dock_c,
                        &people_dock_c,
                        true,
                        "polls",
                        count,
                        unread,
                    );
                    sidebar_title.set_text(&tr("sidebar.polls_title"));
                    set_dock_btn_state(
                        &breakouts_btn_c,
                        "view-grid-symbolic",
                        &tr("dock.rooms"),
                        DockStyle::Normal,
                    );
                    set_dock_btn_state(
                        &polls_btn_c,
                        "view-list-symbolic",
                        &tr("dock.polls"),
                        DockStyle::Active,
                    );
                }
            }
        });
    }
    {
        let polls_slot = Arc::clone(&active_polls);
        let entry = poll_question_entry.clone();
        let ctx_pc = Rc::downgrade(ctx);
        let tx_pc = ui_tx.clone();
        let sgen_pc = Arc::clone(&session_gen);
        let rt_c = Arc::clone(&rt);
        poll_start_yn_btn.connect_clicked(move |_| {
            let q = entry.text().trim().to_string();
            let question = if q.is_empty() {
                "Ready to proceed?".to_string()
            } else {
                entry.set_text("");
                q
            };
            let options = if let Some(c) = ctx_pc.upgrade() {
                let raw = super::polls_composer::collect_custom_poll_option_texts(
                    &c.meeting.poll_custom_options_list,
                );
                let built = super::polls_composer::build_poll_options(
                    &raw,
                    &tr("polls.yes"),
                    &tr("polls.no"),
                );
                super::polls_composer::reset_poll_composer_options(&c);
                built
            } else {
                vec![tr("polls.yes"), tr("polls.no")]
            };
            let polls_slot = Arc::clone(&polls_slot);
            let tx_pc = tx_pc.clone();
            let sgen = sgen_pc.load(std::sync::atomic::Ordering::SeqCst);
            rt_c.spawn(async move {
                if let Some(ctrl) = polls_slot.lock().await.clone()
                    && let Err(e) = ctrl.create_poll(&question, options).await
                {
                    error!(error = %e, "Failed to start poll");
                    let _ = tx_pc
                        .send(UiMsg::SessionScoped {
                            session_gen: sgen,
                            msg: Box::new(UiMsg::PollCreateFailed {
                                question,
                                error: e.to_string(),
                            }),
                        })
                        .await;
                }
            });
        });
        let poll_start_enter = poll_start_yn_btn.clone();
        poll_question_entry.connect_activate(move |_| {
            poll_start_enter.emit_clicked();
        });
    }
    {
        let polls_slot = Arc::clone(&active_polls);
        let poll_id_ref = Rc::clone(&current_poll_id);
        let tx_pp = ui_tx.clone();
        let sgen_pp = Arc::clone(&session_gen);
        let rt_c = Arc::clone(&rt);
        poll_publish_btn.connect_clicked(move |_| {
            let Some(pid) = poll_id_ref.borrow().clone() else {
                return;
            };
            let polls_slot = Arc::clone(&polls_slot);
            let tx_pp = tx_pp.clone();
            let sgen = sgen_pp.load(std::sync::atomic::Ordering::SeqCst);
            rt_c.spawn(async move {
                if let Some(ctrl) = polls_slot.lock().await.clone()
                    && let Err(e) = ctrl.publish_results(&pid).await
                {
                    error!(error = %e, "Failed to publish poll results");
                    let _ = tx_pp
                        .send(UiMsg::SessionScoped {
                            session_gen: sgen,
                            msg: Box::new(UiMsg::ActionErrorToast(format!(
                                "Publish poll failed: {e}"
                            ))),
                        })
                        .await;
                }
            });
        });
    }
    {
        let polls_slot = Arc::clone(&active_polls);
        let tx_px = ui_tx.clone();
        let sgen_px = Arc::clone(&session_gen);
        let rt_c = Arc::clone(&rt);
        poll_cancel_btn.connect_clicked(move |_| {
            let polls_slot = Arc::clone(&polls_slot);
            let tx_px = tx_px.clone();
            let sgen = sgen_px.load(std::sync::atomic::Ordering::SeqCst);
            rt_c.spawn(async move {
                if let Some(ctrl) = polls_slot.lock().await.clone()
                    && let Err(e) = ctrl.cancel_poll().await
                {
                    error!(error = %e, "Failed to end poll");
                    let _ = tx_px
                        .send(UiMsg::SessionScoped {
                            session_gen: sgen,
                            msg: Box::new(UiMsg::ActionErrorToast(format!("End poll failed: {e}"))),
                        })
                        .await;
                }
            });
        });
    }

    {
        let backend_slot = Arc::clone(&active_backend);
        let rt_chat = Arc::clone(&rt);
        let chat_buf_for_send = chat_buffer.clone();
        let chat_dd_for_send = chat_recipient_dropdown.clone();
        let chat_recips_for_send = Rc::clone(&chat_recipients);
        let chat_list_for_send = chat_list.clone();
        let tx_for_chat = ui_tx.clone();
        let sgen_chat = Arc::clone(&session_gen);
        let send_action = move || {
            let text = chat_buf_for_send
                .text(
                    &chat_buf_for_send.start_iter(),
                    &chat_buf_for_send.end_iter(),
                    false,
                )
                .to_string();
            if text.trim().is_empty() {
                return;
            }
            let selected_recipient_id = {
                let idx = chat_dd_for_send.selected() as usize;
                chat_recips_for_send
                    .borrow()
                    .get(idx)
                    .and_then(|(id, _)| id.clone())
            };
            // Privacy guard: block sending if the previously selected DM recipient has left
            if selected_recipient_id.as_deref() == Some(DEPARTED_RECIPIENT_SENTINEL) {
                let now_hhmm = jiff::Zoned::now().strftime("%H:%M").to_string();
                append_chat_row_capped(
                    &chat_list_for_send,
                    &make_system_divider(
                        "Private recipient has left — select a new recipient before sending",
                        &now_hhmm,
                    ),
                    MAX_CHAT_ROWS,
                );
                return;
            }
            chat_buf_for_send.set_text("");
            let backend_slot = Arc::clone(&backend_slot);
            let tx_chat = tx_for_chat.clone();
            let sgen = sgen_chat.load(std::sync::atomic::Ordering::SeqCst);
            rt_chat.spawn(async move {
                if let Some(backend) = backend_slot.lock().await.as_ref() {
                    let res = if let Some(ref rec_id) = selected_recipient_id {
                        backend.send_private_chat(rec_id, &text).await
                    } else {
                        backend.send_chat(&text).await
                    };
                    if let Err(e) = res {
                        error!(error = %e, "Failed to send chat via backend");
                        let _ = tx_chat
                            .send(UiMsg::SessionScoped {
                                session_gen: sgen,
                                msg: Box::new(UiMsg::ChatSendFailed {
                                    text,
                                    error: e.to_string(),
                                }),
                            })
                            .await;
                    }
                }
            });
        };
        let send_click = send_action.clone();
        chat_send_btn.connect_clicked(move |_| send_click());

        // Wire quick emoji reaction popover buttons (auto-dismiss popover after selection)
        for (emoji, btn) in reaction_buttons {
            let backend_r = Arc::clone(&active_backend);
            let tx_r = ui_tx.clone();
            let sgen_r = Arc::clone(&session_gen);
            let rt_r = Arc::clone(&rt);
            let reactions_pop_btn = reactions_btn.clone();
            btn.connect_clicked(move |_| {
                reactions_pop_btn.popdown();
                let b = Arc::clone(&backend_r);
                let tx_r = tx_r.clone();
                let em = emoji.clone();
                let sgen = sgen_r.load(std::sync::atomic::Ordering::SeqCst);
                rt_r.spawn(async move {
                    if let Some(backend) = b.lock().await.as_ref()
                        && let Err(e) = backend.send_reaction(&em).await
                    {
                        error!(error = %e, "Failed to send reaction");
                        let _ = tx_r
                            .send(UiMsg::SessionScoped {
                                session_gen: sgen,
                                msg: Box::new(UiMsg::ActionErrorToast(format!(
                                    "Failed to send reaction: {e}"
                                ))),
                            })
                            .await;
                    }
                });
            });
        }

        // Wire Moderator "Mute All" button
        {
            let backend_m = Arc::clone(&active_backend);
            let tx_m = ui_tx.clone();
            let sgen_m = Arc::clone(&session_gen);
            let rt_m = Arc::clone(&rt);
            mod_mute_all_btn.connect_clicked(move |_| {
                let b = Arc::clone(&backend_m);
                let tx_m = tx_m.clone();
                let sgen = sgen_m.load(std::sync::atomic::Ordering::SeqCst);
                rt_m.spawn(async move {
                    if let Some(backend) = b.lock().await.as_ref()
                        && let Some(mod_ctl) = backend.moderation()
                        && let Err(e) = mod_ctl.mute_all(true).await
                    {
                        error!(error = %e, "Moderator mute_all failed");
                        let _ = tx_m
                            .send(UiMsg::SessionScoped {
                                session_gen: sgen,
                                msg: Box::new(UiMsg::ActionErrorToast(format!(
                                    "Mute All failed: {e}"
                                ))),
                            })
                            .await;
                    }
                });
            });
        }

        // Wire Presenter Interactive Whiteboard Drawing toolbar & drag gesture
        {
            let wb_colors = [
                ("● Red", conflux_core::WhiteboardColor::RED),
                ("● Blue", conflux_core::WhiteboardColor::BLUE),
                ("● Black", conflux_core::WhiteboardColor::BLACK),
            ];
            let color_idx_btn = Rc::clone(&wb_color_idx);
            wb_color_btn.connect_clicked(move |btn| {
                let next = (color_idx_btn.get() + 1) % wb_colors.len();
                color_idx_btn.set(next);
                btn.set_label(wb_colors[next].0);
            });

            let slide_for_clear = Rc::clone(&active_slide_for_draw);
            let backend_clear = Arc::clone(&active_backend);
            let tx_clear = ui_tx.clone();
            let sgen_wb_c = Arc::clone(&session_gen);
            let rt_clear = Arc::clone(&rt);
            wb_clear_btn.connect_clicked(move |_| {
                let info = slide_for_clear.borrow().as_ref().map(|sl| {
                    let ids: Vec<String> = sl.annotations.iter().map(|a| a.id.clone()).collect();
                    (sl.page_id.clone(), ids)
                });
                if let Some((page_id, ids)) = info
                    && !ids.is_empty()
                {
                    let b = Arc::clone(&backend_clear);
                    let tx_clear = tx_clear.clone();
                    let sgen = sgen_wb_c.load(std::sync::atomic::Ordering::SeqCst);
                    rt_clear.spawn(async move {
                        if let Some(backend) = b.lock().await.as_ref()
                            && let Some(wb) = backend.whiteboard()
                            && let Err(e) = wb.delete_annotations(&page_id, ids).await
                        {
                            error!(error = %e, "Failed to clear whiteboard annotations");
                            let _ = tx_clear
                                .send(UiMsg::SessionScoped {
                                    session_gen: sgen,
                                    msg: Box::new(UiMsg::ActionErrorToast(format!(
                                        "Clear whiteboard failed: {e}"
                                    ))),
                                })
                                .await;
                        }
                    });
                }
            });

            let drag = gtk4::GestureDrag::new();
            let stroke_pts: Rc<RefCell<Vec<(f64, f64)>>> = Rc::new(RefCell::new(Vec::new()));
            let stroke_origin: Rc<RefCell<(f64, f64)>> = Rc::new(RefCell::new((0.0, 0.0)));
            let draw_toggle_b = wb_draw_toggle_btn.clone();
            let can_draw_b = Rc::clone(&can_whiteboard_draw);
            let media_draw_b = Rc::clone(&media);
            let vid_pic_b = video_picture.clone();
            let pts_begin = Rc::clone(&stroke_pts);
            let orig_begin = Rc::clone(&stroke_origin);
            drag.connect_drag_begin(move |_, sx, sy| {
                pts_begin.borrow_mut().clear();
                if !draw_toggle_b.is_active()
                    || !can_draw_b.get()
                    || media_draw_b.borrow().hide_whiteboard
                {
                    return;
                }
                let w = vid_pic_b.width().max(1) as f64;
                let h = vid_pic_b.height().max(1) as f64;
                *orig_begin.borrow_mut() = (sx, sy);
                pts_begin
                    .borrow_mut()
                    .push(crate::presentation::map_widget_point_to_whiteboard(
                        sx, sy, w, h,
                    ));
            });
            let draw_toggle_u = wb_draw_toggle_btn.clone();
            let can_draw_u = Rc::clone(&can_whiteboard_draw);
            let media_draw_u = Rc::clone(&media);
            let vid_pic_u = video_picture.clone();
            let pts_upd = Rc::clone(&stroke_pts);
            let orig_upd = Rc::clone(&stroke_origin);
            drag.connect_drag_update(move |_, ox, oy| {
                if !draw_toggle_u.is_active()
                    || !can_draw_u.get()
                    || media_draw_u.borrow().hide_whiteboard
                {
                    return;
                }
                let (sx, sy) = *orig_upd.borrow();
                let w = vid_pic_u.width().max(1) as f64;
                let h = vid_pic_u.height().max(1) as f64;
                let mut pts = pts_upd.borrow_mut();
                if pts.len() < 512 {
                    pts.push(crate::presentation::map_widget_point_to_whiteboard(
                        sx + ox,
                        sy + oy,
                        w,
                        h,
                    ));
                }
            });
            let draw_toggle_e = wb_draw_toggle_btn.clone();
            let can_draw_e = Rc::clone(&can_whiteboard_draw);
            let media_draw_e = Rc::clone(&media);
            let slide_end = Rc::clone(&active_slide_for_draw);
            let pts_end = Rc::clone(&stroke_pts);
            let color_idx_end = Rc::clone(&wb_color_idx);
            let backend_draw = Arc::clone(&active_backend);
            let tx_draw = ui_tx.clone();
            let sgen_wb_d = Arc::clone(&session_gen);
            let rt_draw = Arc::clone(&rt);
            drag.connect_drag_end(move |_, _, _| {
                if !draw_toggle_e.is_active()
                    || !can_draw_e.get()
                    || media_draw_e.borrow().hide_whiteboard
                {
                    return;
                }
                let points = std::mem::take(&mut *pts_end.borrow_mut());
                if points.len() < 2 {
                    return;
                }
                let Some(page_id) = slide_end.borrow().as_ref().map(|s| s.page_id.clone()) else {
                    return;
                };
                let color = match color_idx_end.get() % 3 {
                    1 => conflux_core::WhiteboardColor::BLUE,
                    2 => conflux_core::WhiteboardColor::BLACK,
                    _ => conflux_core::WhiteboardColor::RED,
                };
                // Standard tldraw-compatible 21-character shape ID (`shape:<21 chars>`).
                let shape_id = {
                    use std::hash::{BuildHasher, Hasher};
                    const ALPHABET: &[u8] =
                        b"ABCDEFGHIJKLMNOPQRSTUVWXYZabcdefghijklmnopqrstuvwxyz0123456789_-";
                    let mut out = String::with_capacity(27);
                    out.push_str("shape:");
                    let mut acc: u128 = 0;
                    for _ in 0..2 {
                        let h = std::collections::hash_map::RandomState::new()
                            .build_hasher()
                            .finish();
                        acc = (acc << 64) | u128::from(h);
                    }
                    for _ in 0..21 {
                        out.push(ALPHABET[(acc & 63) as usize] as char);
                        acc >>= 6;
                    }
                    out
                };
                let shape = conflux_core::WhiteboardShape {
                    id: shape_id,
                    color,
                    stroke_width: 3.5,
                    kind: conflux_core::WhiteboardShapeKind::Polyline { points },
                };
                let b = Arc::clone(&backend_draw);
                let tx_draw = tx_draw.clone();
                let sgen = sgen_wb_d.load(std::sync::atomic::Ordering::SeqCst);
                rt_draw.spawn(async move {
                    if let Some(backend) = b.lock().await.as_ref()
                        && let Some(wb) = backend.whiteboard()
                        && let Err(e) = wb.submit_annotation(&page_id, shape).await
                    {
                        error!(error = %e, "Failed to submit whiteboard drawing stroke");
                        let _ = tx_draw
                            .send(UiMsg::SessionScoped {
                                session_gen: sgen,
                                msg: Box::new(UiMsg::ActionErrorToast(format!(
                                    "Whiteboard stroke failed: {e}"
                                ))),
                            })
                            .await;
                    }
                });
            });
            video_picture.add_controller(drag);
        }

        // Enter sends immediately; Shift+Enter inserts a newline in the multi-line composer.
        let chat_key = EventControllerKey::new();
        chat_key.connect_key_pressed(move |_, key, _, mods| {
            if (key == gdk::Key::Return || key == gdk::Key::KP_Enter)
                && !mods.contains(gdk::ModifierType::SHIFT_MASK)
            {
                send_action();
                return glib::Propagation::Stop;
            }
            glib::Propagation::Proceed
        });
        chat_view.add_controller(chat_key);
    }
}
