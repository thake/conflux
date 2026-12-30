use super::*;

pub(super) fn handle_collaboration(ctx: &Rc<AppContext>, ev: ConferenceEvent) {
    let media = Rc::clone(&ctx.media);
    match ev {
        ConferenceEvent::ChatReceived(chat) => {
            let time = chat
                .timestamp
                .to_zoned(jiff::tz::TimeZone::system())
                .strftime("%H:%M")
                .to_string();
            let display_sender = match &chat.recipient_name {
                Some(rec) if chat.is_self => {
                    format!("{} (Private → {})", chat.sender_name, rec)
                }
                Some(_) => format!("{} (Private)", chat.sender_name),
                None => chat.sender_name.clone(),
            };
            let chat_list = &ctx.meeting.chat_list;
            let chat_visible = ctx.stack.visible_child_name().as_deref() == Some("meeting")
                && ctx.window.is_visible()
                && ctx.meeting.sidebar.is_visible()
                && ctx.meeting.sidebar_stack.visible_child_name().as_deref() == Some("chat");
            let adj = ctx.meeting.chat_scroll.vadjustment();
            let prev_val = adj.value();
            let is_self = chat.is_self;
            let should_autoscroll = chat_visible
                && (is_self
                    || (adj.upper() - adj.page_size()) <= 1.0
                    || (prev_val + adj.page_size() >= adj.upper() - 48.0));
            append_chat_row_capped(
                chat_list,
                &make_chat_bubble(&display_sender, &chat.text, &time, is_self),
                MAX_CHAT_ROWS,
            );
            let appended_row = chat_list.last_child();
            if should_autoscroll {
                ctx.meeting.chat_new_msgs_btn.set_visible(false);
                let scroll_c = ctx.meeting.chat_scroll.clone();
                glib::idle_add_local_once(move || {
                    let adj = scroll_c.vadjustment();
                    // Respect a user who scrolled upward before this idle callback ran.
                    if !is_self && adj.value() + 48.0 < prev_val {
                        return;
                    }
                    let snapped = (adj.upper() - adj.page_size()).max(0.0);
                    adj.set_value(snapped);
                    let scroll_c2 = scroll_c.clone();
                    glib::timeout_add_local_once(std::time::Duration::from_millis(25), move || {
                        let adj = scroll_c2.vadjustment();
                        // Never yank the viewport back down if the user scrolled up during the 25ms layout settle window.
                        if !is_self && adj.value() + 48.0 < snapped {
                            return;
                        }
                        adj.set_value((adj.upper() - adj.page_size()).max(0.0));
                    });
                });
            } else if chat_visible && !is_self {
                ctx.meeting.chat_new_msgs_btn.set_visible(true);
            }
            let (count, unread) = {
                let mut m = media.borrow_mut();
                m.typing_users.remove(&chat.sender_name);
                update_typing_label(&ctx.meeting.typing_label, &m.typing_users);
                if !chat.is_self && !chat_visible {
                    let existing_valid = m
                        .first_unread_chat_row
                        .as_ref()
                        .and_then(|wr| wr.upgrade())
                        .is_some_and(|w| w.parent().is_some());
                    if !existing_valid {
                        let target_row = if m.unread_chat_count > 0 {
                            chat_list.first_child().or(appended_row)
                        } else {
                            appended_row
                        };
                        m.first_unread_chat_row = target_row.map(|w| w.downgrade());
                    }
                    m.unread_chat_count += 1;
                    if let Some(ref pw) = m.presenter_window {
                        pw.sync_control_states(&m);
                    }
                }
                (m.participant_meta.len(), m.unread_chat_count)
            };
            if !chat.is_self && !chat_visible {
                let tab = ctx
                    .meeting
                    .sidebar_stack
                    .visible_child_name()
                    .map(|s| s.to_string())
                    .unwrap_or_else(|| "chat".into());
                ctx.sync_drawer(
                    ctx.header.show_sidebar_check.is_active(),
                    &tab,
                    count,
                    unread,
                );
            }
            if !chat.is_self {
                dispatch_notification(
                    &ctx.app,
                    &ctx.window,
                    &media,
                    NotificationSound::Chat,
                    "conflux-chat",
                    &format!("Chat from {}", chat.sender_name),
                    &chat.text,
                );
            }
        }
        ConferenceEvent::ReactionReceived {
            participant_id,
            participant_name,
            emoji,
        } => {
            let local_name = {
                let raw = ctx.prejoin.name_entry.text().trim().to_string();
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
            let is_self = {
                let mut m = media.borrow_mut();
                m.set_active_reaction(&participant_id, &participant_name, &emoji, false);
                match m.self_participant_id.as_deref() {
                    Some(sid) if !participant_id.is_empty() => sid == participant_id.as_str(),
                    _ => participant_name.trim().eq_ignore_ascii_case(&local_name),
                }
            };
            if is_self {
                let trimmed = emoji.trim();
                let show = !trimmed.is_empty() && !trimmed.eq_ignore_ascii_case("none");
                ctx.meeting.local_preview_reaction_badge.set_text(trimmed);
                ctx.meeting.local_preview_reaction_badge.set_visible(show);
            } else {
                ctx.rebuild_stage();
            }
            // Mirror transient reaction in the People list row status label.
            refresh_participant_row_reaction(
                &ctx.meeting.participants_list,
                &media.borrow(),
                &participant_id,
                &participant_name,
            );

            ctx.show_toast(&format!("{participant_name}  {emoji}"), 4);
        }
        ConferenceEvent::TypingStatus {
            participant_name,
            is_typing,
        } => {
            let local_name = {
                let raw = ctx.prejoin.name_entry.text().trim().to_string();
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
            if !participant_name.trim().eq_ignore_ascii_case(&local_name) {
                let mut m = media.borrow_mut();
                if is_typing {
                    m.typing_users
                        .insert(participant_name, std::time::Instant::now());
                } else {
                    m.typing_users.remove(&participant_name);
                }
                update_typing_label(&ctx.meeting.typing_label, &m.typing_users);
            }
        }
        ConferenceEvent::PresentationUpdated(slide) => {
            if ctx.stack.visible_child_name().as_deref() != Some("meeting") {
                return;
            }
            crate::app::presentation_controls::sync_presentation_toolbar(ctx, &slide);
            let should_schedule = {
                let mut m = media.borrow_mut();
                m.active_slide_for_draw = Some(slide.clone());
                // Latest-only coalescing so rapid whiteboard drag strokes never pile up
                // redundant 3.68 MB Cairo rasterizations on the GTK main thread.
                m.latest_presentation = Some(slide);
                !std::mem::replace(&mut m.presentation_render_pending, true)
            };
            ctx.sync_whiteboard_toolbar_visibility();
            if should_schedule {
                let stack_chk = ctx.stack.clone();
                let video_pic_p = ctx.meeting.video_picture.clone();
                let stage_p = ctx.meeting.stage_container.clone();
                let local_prev_p = ctx.meeting.local_preview_frame.clone();
                let media_p = Rc::clone(&media);
                let layout_btn_p = ctx.header.layout_btn.clone();
                let popout_chk_p = ctx.header.popout_screen_check.clone();
                glib::idle_add_local_once(move || {
                    let (slide_opt, has_active_slide) = {
                        let mut m = media_p.borrow_mut();
                        m.presentation_render_pending = false;
                        (
                            m.latest_presentation.take(),
                            m.active_slide_for_draw.is_some(),
                        )
                    };
                    let Some(slide) = slide_opt else {
                        return;
                    };
                    // Guard against stale slide render firing after Leave/Clear/Lobby
                    if !has_active_slide
                        || stack_chk.visible_child_name().as_deref() != Some("meeting")
                    {
                        return;
                    }
                    if let Some(tex) =
                        crate::presentation::render_presentation_slide_texture_for_widget(
                            &slide,
                            Some(video_pic_p.upcast_ref()),
                        )
                    {
                        // Never overwrite an active non-whiteboard RDP/VbSS screen share with
                        // background presentation updates; the slide remains cached in
                        // `active_slide_for_draw` for when sharing ends.
                        let active_non_wb_stage_content = {
                            let m = media_p.borrow();
                            m.stage_content_active && !m.stage_is_whiteboard
                        };
                        if active_non_wb_stage_content {
                            return;
                        }
                        video_pic_p.set_paintable(Some(&tex));
                        let needs_rebuild = {
                            let mut m = media_p.borrow_mut();
                            let was_wb = m.stage_content_active && m.stage_is_whiteboard;
                            let new_res = Some((
                                crate::presentation::WHITEBOARD_TEX_W as u32,
                                crate::presentation::WHITEBOARD_TEX_H as u32,
                            ));
                            let res_changed = m.stage_content_resolution != new_res;
                            m.stage_content_active = true;
                            m.stage_is_whiteboard = true;
                            m.stage_content_resolution = new_res;
                            !was_wb || (res_changed && m.screen_zoom > 1.05)
                        };
                        if needs_rebuild {
                            sync_popout_window(
                                &stage_p,
                                &video_pic_p,
                                &local_prev_p,
                                &media_p,
                                &layout_btn_p,
                                &popout_chk_p,
                            );
                            rebuild_stage(
                                &stage_p,
                                &video_pic_p,
                                &local_prev_p,
                                &media_p,
                                &layout_btn_p,
                            );
                        }
                    }
                });
            }
        }
        ConferenceEvent::PresentationCleared => {
            {
                let mut m = media.borrow_mut();
                m.active_slide_for_draw = None;
                m.latest_presentation = None;
            }
            crate::app::presentation_controls::reset_presentation_toolbar(ctx);
            ctx.meeting.wb_draw_toggle_btn.set_active(false);
            ctx.sync_whiteboard_toolbar_visibility();
            clear_slide_pixbuf_cache();
            ctx.meeting
                .video_picture
                .set_paintable(None::<&gdk::Paintable>);
            let clear_popout = {
                let mut m = media.borrow_mut();
                let was_wb = m.stage_is_whiteboard;
                let has_webrtc_ss = m
                    .remote_tiles
                    .iter()
                    .any(|t| crate::state::is_screen_share_tile(t.ssrc, &t.label));
                m.stage_content_active = false;
                m.stage_is_whiteboard = false;
                m.stage_content_resolution = None;
                m.screen_zoom = 1.0;
                if was_wb && !has_webrtc_ss {
                    m.screen_popped_out = false;
                    true
                } else {
                    false
                }
            };
            if clear_popout {
                ctx.header.popout_screen_check.set_active(false);
            }
            sync_popout_window(
                &ctx.meeting.stage_container,
                &ctx.meeting.video_picture,
                &ctx.meeting.local_preview_frame,
                &media,
                &ctx.header.layout_btn,
                &ctx.header.popout_screen_check,
            );
            ctx.rebuild_stage();
        }
        ConferenceEvent::BreakoutRoomsUpdated(rooms) => {
            ctx.media.borrow_mut().active_breakout_rooms = rooms;
            rebuild_breakout_rooms_list(ctx);
            super::super::breakout_templates::rebuild_breakout_room_name_rows(ctx);
            super::super::breakout_assign::rebuild_breakout_assignment_panel(ctx);
        }
        ConferenceEvent::BreakoutRoomMoveRequested {
            room_name,
            join_url,
            ..
        } => {
            if ctx.stack.visible_child_name().as_deref() == Some("meeting") {
                let in_br = ctx
                    .in_breakout_mode
                    .load(std::sync::atomic::Ordering::SeqCst);
                let main_url_norm = ctx
                    .active_conference_url
                    .borrow()
                    .as_deref()
                    .map(|u| u.trim().trim_end_matches('/').to_ascii_lowercase());
                let targets_main = join_url.as_deref().is_some_and(|u| {
                    let norm = u.trim().trim_end_matches('/').to_ascii_lowercase();
                    main_url_norm
                        .as_deref()
                        .is_some_and(|m| !m.is_empty() && norm == m)
                });
                if let Some(url) = join_url.filter(|_| !targets_main) {
                    super::super::breakouts::handle_switch_to_breakout_room(ctx, room_name, url);
                } else if in_br {
                    super::super::breakouts::handle_return_to_main_room(ctx);
                }
            }
        }
        ConferenceEvent::BreakoutRoomJoined { room_name, .. } => {
            {
                let mut m = media.borrow_mut();
                m.breakout_active_name = Some(room_name.clone());
                if m.breakout_active_deadline.is_none() {
                    m.breakout_active_deadline = m.breakout_timers.first().and_then(|t| t.deadline);
                }
            }
            ctx.meeting.breakout_active_label.set_text(&room_name);
            ctx.meeting.breakout_active_banner.set_visible(true);
            sync_breakout_room_button_states(ctx);
            let conf_url = crate::app::background_rules::current_conference_url(ctx);
            let _ = crate::app::background_rules::apply_for_context(
                ctx,
                conf_url.as_deref(),
                Some(room_name.as_str()),
                true,
            );
        }
        ConferenceEvent::BreakoutRoomLeft => {
            media.borrow_mut().breakout_active_name = None;
            ctx.meeting.breakout_active_banner.set_visible(false);
            sync_breakout_room_button_states(ctx);
            let conf_url = crate::app::background_rules::current_conference_url(ctx);
            let _ = crate::app::background_rules::apply_for_context(
                ctx,
                conf_url.as_deref(),
                None,
                true,
            );
        }
        ConferenceEvent::PollUpdated(poll_opt) => {
            let poll_options_for_loop = &ctx.meeting.poll_options_box;
            while let Some(child) = poll_options_for_loop.first_child() {
                poll_options_for_loop.remove(&child);
            }
            if let Some(poll) = poll_opt {
                let (is_new_poll, voted_opt_ids) = {
                    let mut m = media.borrow_mut();
                    let is_new = m.current_poll_id.as_deref() != Some(poll.id.as_str());
                    m.current_poll_id = Some(poll.id.clone());
                    if is_new || poll.ended {
                        m.voted_poll_options = None;
                    }
                    let ids = m
                        .voted_poll_options
                        .as_ref()
                        .filter(|(pid, _)| pid == &poll.id)
                        .map(|(_, ids)| ids.clone())
                        .unwrap_or_default();
                    (is_new, ids)
                };
                let is_multi = poll.multiple_response;
                ctx.meeting.poll_publish_btn.set_sensitive(!poll.published);
                ctx.meeting.poll_cancel_btn.set_sensitive(!poll.ended);
                let q = if poll.question.trim().is_empty() {
                    tr("polls.active_fallback")
                } else {
                    poll.question.clone()
                };
                ctx.meeting.poll_question_label.set_text(&q);
                let total_votes: u32 = poll.options.iter().map(|o| o.vote_count).sum();
                let state_lbl = if poll.published {
                    tr("polls.status_published")
                } else if poll.ended {
                    tr("polls.status_ended")
                } else {
                    tr("polls.status_live")
                };
                let votes_lbl = tr_fmt("polls.votes_count", &[("n", &total_votes.to_string())]);
                ctx.meeting
                    .poll_status_label
                    .set_text(&format!("{state_lbl} · {votes_lbl}"));
                for opt in poll.options {
                    let pct = (opt.vote_count * 100).checked_div(total_votes).unwrap_or(0);
                    let btn_lbl = if total_votes > 0 {
                        format!("{}  ({} · {pct}%)", opt.key, opt.vote_count)
                    } else {
                        opt.key.clone()
                    };
                    let is_voted = voted_opt_ids.contains(&opt.id);
                    let display_lbl = if is_voted {
                        format!("✓ {btn_lbl}")
                    } else {
                        btn_lbl.clone()
                    };
                    let vote_lbl = Label::builder()
                        .label(&display_lbl)
                        .wrap(true)
                        .wrap_mode(gtk4::pango::WrapMode::WordChar)
                        .xalign(0.0)
                        .hexpand(true)
                        .build();
                    let vote_btn = Button::builder()
                        .name(opt.id.to_string())
                        .child(&vote_lbl)
                        .sensitive(!poll.ended)
                        .hexpand(true)
                        .build();
                    if is_voted {
                        vote_btn.add_css_class("suggested-action");
                    }
                    let pid = poll.id.clone();
                    let oid = opt.id;
                    let backend_slot = Arc::clone(&ctx.active_backend);
                    let rt_p = Arc::clone(&ctx.rt);
                    let tx_p = ctx.ui_tx.clone();
                    let vote_sgen = Arc::clone(&ctx.session_gen);
                    let opt_box_c = poll_options_for_loop.clone();
                    let vote_lbl_c = vote_lbl.clone();
                    let raw_lbl = btn_lbl.clone();
                    let media_vote = Rc::clone(&media);
                    vote_btn.connect_clicked(move |btn| {
                        let (prev_ids, next_ids, now_selected) = {
                            let mut m = media_vote.borrow_mut();
                            let prev = m
                                .voted_poll_options
                                .as_ref()
                                .filter(|(p, _)| p == &pid)
                                .map(|(_, ids)| ids.clone())
                                .unwrap_or_default();
                            let mut next = if is_multi { prev.clone() } else { Vec::new() };
                            let selected = if is_multi && next.contains(&oid) {
                                next.retain(|id| *id != oid);
                                false
                            } else {
                                if !next.contains(&oid) {
                                    next.push(oid);
                                }
                                true
                            };
                            m.voted_poll_options = if next.is_empty() {
                                None
                            } else {
                                Some((pid.clone(), next.clone()))
                            };
                            (prev, next, selected)
                        };
                        if !is_multi {
                            let mut c = opt_box_c.first_child();
                            while let Some(w) = c {
                                w.remove_css_class("suggested-action");
                                if let Some(sb) = w.downcast_ref::<Button>()
                                    && let Some(sl) = sb.child().and_downcast::<Label>()
                                {
                                    let cur = sl.text();
                                    if let Some(stripped) = cur.strip_prefix("✓ ") {
                                        sl.set_text(stripped);
                                    }
                                }
                                c = w.next_sibling();
                            }
                        }
                        if now_selected {
                            btn.add_css_class("suggested-action");
                            vote_lbl_c.set_text(&format!("✓ {raw_lbl}"));
                        } else {
                            btn.remove_css_class("suggested-action");
                            vote_lbl_c.set_text(&raw_lbl);
                        }
                        let pid_err = pid.clone();
                        let pid = pid.clone();
                        let submit_ids = next_ids.clone();
                        let expected_ids = submit_ids.clone();
                        let backend_slot = Arc::clone(&backend_slot);
                        let tx_p = tx_p.clone();
                        let sgen = vote_sgen.load(std::sync::atomic::Ordering::SeqCst);
                        let vote_sgen_err = Arc::clone(&vote_sgen);
                        let opt_box_err = opt_box_c.downgrade();
                        let media_err = Rc::clone(&media_vote);
                        let (res_tx, res_rx) = tokio::sync::oneshot::channel::<bool>();
                        rt_p.spawn(async move {
                            let mut ok = true;
                            if let Some(backend) = backend_slot.read().await.as_ref() {
                                let msg = match backend
                                    .send_command(conflux_core::MeetingCommand::VotePoll {
                                        poll_id: pid,
                                        option_ids: submit_ids,
                                    })
                                    .await
                                {
                                    Ok(()) => UiMsg::ActionStatusToast(tr("polls.vote_submitted")),
                                    Err(e) => {
                                        ok = false;
                                        error!(error = %e, "Failed to submit poll vote");
                                        UiMsg::ActionErrorToast(format!("Poll vote failed: {e}"))
                                    }
                                };
                                let _ = tx_p
                                    .send(UiMsg::SessionScoped {
                                        session_gen: sgen,
                                        msg: Box::new(msg),
                                    })
                                    .await;
                            }
                            let _ = res_tx.send(ok);
                        });
                        glib::spawn_future_local(async move {
                            if !res_rx.await.unwrap_or(true) {
                                if vote_sgen_err.load(std::sync::atomic::Ordering::SeqCst) != sgen
                                    || media_err.borrow().current_poll_id.as_deref()
                                        != Some(pid_err.as_str())
                                {
                                    return;
                                }
                                let still_current = {
                                    let mut m = media_err.borrow_mut();
                                    let matches = if expected_ids.is_empty() {
                                        m.voted_poll_options.is_none()
                                    } else {
                                        m.voted_poll_options.as_ref().is_some_and(|(p, ids)| {
                                            p == &pid_err && ids == &expected_ids
                                        })
                                    };
                                    if matches {
                                        m.voted_poll_options = if prev_ids.is_empty() {
                                            None
                                        } else {
                                            Some((pid_err, prev_ids.clone()))
                                        };
                                    }
                                    matches
                                };
                                if still_current && let Some(box_w) = opt_box_err.upgrade() {
                                    let mut c = box_w.first_child();
                                    while let Some(w) = c {
                                        if let Some(sb) = w.downcast_ref::<Button>()
                                            && let Ok(bid) =
                                                sb.widget_name().as_str().parse::<u32>()
                                        {
                                            let want = prev_ids.contains(&bid);
                                            if want {
                                                sb.add_css_class("suggested-action");
                                            } else {
                                                sb.remove_css_class("suggested-action");
                                            }
                                            if let Some(sl) = sb.child().and_downcast::<Label>() {
                                                let cur = sl.text();
                                                let clean =
                                                    cur.strip_prefix("✓ ").unwrap_or(cur.as_str());
                                                if want {
                                                    sl.set_text(&format!("✓ {clean}"));
                                                } else {
                                                    sl.set_text(clean);
                                                }
                                            }
                                        }
                                        c = w.next_sibling();
                                    }
                                }
                            }
                        });
                    });
                    poll_options_for_loop.append(&vote_btn);
                }
                let on_polls = ctx.header.show_sidebar_check.is_active()
                    && ctx.window.is_visible()
                    && ctx.meeting.sidebar_stack.visible_child_name().as_deref() == Some("polls");
                if !poll.ended && !on_polls && is_new_poll {
                    media.borrow_mut().has_unread_poll = true;
                    ctx.meeting.more_btn.add_css_class("dock-btn-unread");
                    ctx.show_toast(&format!("{}: {q}", tr("dock.polls")), 6);
                    set_dock_btn_state(
                        &ctx.meeting.polls_dock_btn,
                        "view-list-symbolic",
                        &format!("{} •", tr("dock.polls")),
                        DockStyle::Unread,
                    );
                } else if poll.ended {
                    media.borrow_mut().has_unread_poll = false;
                    ctx.sync_lobby_guest_badge();
                    if !on_polls {
                        set_dock_btn_state(
                            &ctx.meeting.polls_dock_btn,
                            "view-list-symbolic",
                            &tr("dock.polls"),
                            DockStyle::Normal,
                        );
                    }
                }
            } else {
                {
                    let mut m = media.borrow_mut();
                    m.current_poll_id = None;
                    m.has_unread_poll = false;
                }
                ctx.sync_lobby_guest_badge();
                ctx.meeting.poll_publish_btn.set_sensitive(false);
                ctx.meeting.poll_cancel_btn.set_sensitive(false);
                ctx.meeting
                    .poll_question_label
                    .set_text(&tr("polls.no_active"));
                ctx.meeting
                    .poll_status_label
                    .set_text(&tr("polls.waiting_hint"));
                let on_polls = ctx.header.show_sidebar_check.is_active()
                    && ctx.meeting.sidebar_stack.visible_child_name().as_deref() == Some("polls");
                set_dock_btn_state(
                    &ctx.meeting.polls_dock_btn,
                    "view-list-symbolic",
                    &tr("dock.polls"),
                    if on_polls {
                        DockStyle::Active
                    } else {
                        DockStyle::Normal
                    },
                );
            }
        }
        ConferenceEvent::CapabilitiesChanged(caps) => {
            ctx.apply_capabilities(&caps, false);
            super::super::breakout_templates::rebuild_breakout_room_name_rows(ctx);
            super::super::breakout_assign::rebuild_breakout_assignment_panel(ctx);
        }
        _ => {}
    }
}

/// Refreshes the status subtitle of a matching People list row so transient reactions appear
/// and clear in sync with stage tiles.
pub(crate) fn refresh_participant_row_reaction(
    participants_list: &gtk4::ListBox,
    m: &crate::state::MediaState,
    participant_id: &str,
    participant_name: &str,
) {
    let mut child = participants_list.first_child();
    while let Some(w) = child {
        let next = w.next_sibling();
        if let Ok(lbr) = w.clone().downcast::<gtk4::ListBoxRow>() {
            let pid = lbr.widget_name();
            let meta = m.participant_meta.get(pid.as_str());
            let matches = if !participant_id.is_empty() {
                pid.as_str() == participant_id
            } else {
                meta.is_some_and(|(n, _, _)| n.eq_ignore_ascii_case(participant_name))
            };
            if matches
                && let Some((dname, base_status, _)) = meta
                && let Some(row_box) = lbr.child().and_downcast::<GtkBox>()
                && let Some(text_col) = row_box
                    .first_child()
                    .and_then(|c| c.next_sibling())
                    .and_downcast::<GtkBox>()
                && let Some(sub_lbl) = text_col.last_child().and_downcast::<Label>()
            {
                let rx = m.reaction_for_participant(pid.as_str(), dname);
                let combined = match rx {
                    Some(em) if !base_status.contains(em) => format!("{base_status} · {em}"),
                    _ => base_status.clone(),
                };
                sub_lbl.set_text(&combined);
            }
        }
        child = next;
    }
}

/// Updates existing breakout room rows' `"In Room"` / `"Join"` labels and button sensitivity
/// in-place without tearing down widgets or losing scroll position.
pub(crate) fn sync_breakout_room_button_states(ctx: &AppContext) {
    let active_name = ctx.media.borrow().breakout_active_name.clone();
    let in_room_lbl = tr("breakouts.in_room");
    let join_lbl = tr("breakouts.join");
    let mut row = ctx.meeting.breakouts_list.first_child();
    while let Some(w) = row {
        let next = w.next_sibling();
        if let Ok(lbr) = w.downcast::<gtk4::ListBoxRow>()
            && let Some(hbox) = lbr.child().and_downcast::<GtkBox>()
            && let Some(info_col) = hbox.first_child().and_downcast::<GtkBox>()
            && let Some(title_lbl) = info_col.first_child().and_downcast::<Label>()
            && let Some(btn) = hbox.last_child().and_downcast::<Button>()
        {
            let room_title = title_lbl.text();
            let is_current = active_name
                .as_deref()
                .is_some_and(|active| active.eq_ignore_ascii_case(room_title.as_str()));
            btn.set_label(if is_current { &in_room_lbl } else { &join_lbl });
            btn.set_sensitive(!is_current);
        }
        row = next;
    }
}

/// Rebuilds the active Breakout Rooms list from `ctx.media.borrow().active_breakout_rooms` and
/// `breakout_active_name` so `"In Room"` / `"Join"` labels and button sensitivity always match
/// the user's current room across room joins, switches, and returns to Main Room.
pub(crate) fn rebuild_breakout_rooms_list(ctx: &Rc<AppContext>) {
    let breakouts_list = &ctx.meeting.breakouts_list;
    while let Some(child) = breakouts_list.first_child() {
        breakouts_list.remove(&child);
    }
    let rooms = ctx.media.borrow().active_breakout_rooms.clone();
    let now = std::time::Instant::now();
    let mut timer_entries = Vec::new();
    let mut first_deadline: Option<std::time::Instant> = None;
    if rooms.is_empty() {
        {
            let mut m = ctx.media.borrow_mut();
            m.breakout_timers.clear();
            m.breakout_active_deadline = None;
        }
        breakouts_list.append(
            &Label::builder()
                .label(tr("breakouts.no_active"))
                .css_classes(["dim-label"])
                .wrap(true)
                .xalign(0.0)
                .margin_top(12)
                .build(),
        );
        return;
    }
    let active_name = ctx.media.borrow().breakout_active_name.clone();
    for room in rooms {
        let row = GtkBox::builder()
            .orientation(Orientation::Horizontal)
            .spacing(8)
            .margin_top(4)
            .margin_bottom(4)
            .margin_start(4)
            .margin_end(4)
            .build();
        let info_col = GtkBox::new(Orientation::Vertical, 2);
        info_col.set_hexpand(true);
        let title = Label::builder()
            .label(&room.name)
            .tooltip_text(&room.name)
            .xalign(0.0)
            .ellipsize(gtk4::pango::EllipsizeMode::End)
            .css_classes(["heading"])
            .build();
        let rem_secs = room
            .remaining_secs
            .or_else(|| (room.duration_secs > 0).then_some(room.duration_secs));
        let deadline = rem_secs.map(|s| now + std::time::Duration::from_secs(u64::from(s)));
        let is_current_room = active_name
            .as_deref()
            .is_some_and(|active| active.eq_ignore_ascii_case(&room.name));
        if first_deadline.is_none() || is_current_room {
            first_deadline = deadline;
        }
        let meta_text = super::super::breakout_templates::format_breakout_room_meta(
            room.participants.len(),
            rem_secs.map(u64::from),
            room.duration_secs,
        );
        let meta = Label::builder()
            .label(meta_text)
            .xalign(0.0)
            .ellipsize(gtk4::pango::EllipsizeMode::End)
            .css_classes(["dim-label", "chat-time"])
            .build();
        timer_entries.push(BreakoutTimerEntry {
            participant_count: room.participants.len(),
            deadline,
            duration_secs: room.duration_secs,
            meta_label: meta.clone(),
        });
        info_col.append(&title);
        info_col.append(&meta);
        if !room.participants.is_empty() {
            let names = room
                .participants
                .iter()
                .map(|p| p.display_name.as_str())
                .collect::<Vec<_>>()
                .join(", ");
            info_col.append(
                &Label::builder()
                    .label(&names)
                    .xalign(0.0)
                    .ellipsize(gtk4::pango::EllipsizeMode::End)
                    .css_classes(["dim-label", "chat-time"])
                    .build(),
            );
        }

        let join_br_btn = Button::builder()
            .label(if is_current_room {
                tr("breakouts.in_room")
            } else {
                tr("breakouts.join")
            })
            .sensitive(!is_current_room)
            .valign(gtk4::Align::Center)
            .build();
        let rid = room.id.clone();
        let backend_slot = Arc::clone(&ctx.active_backend);
        let parked_slot = Arc::clone(&ctx.parked_main_backend);
        let br_gen_click = Arc::clone(&ctx.session_gen);
        let rt_br = Arc::clone(&ctx.rt);
        let tx_br = ctx.ui_tx.clone();
        join_br_btn.connect_clicked(move |btn| {
            btn.set_sensitive(false);
            let btn_weak = btn.downgrade();
            let rid = rid.clone();
            let backend_slot = Arc::clone(&backend_slot);
            let parked_slot = Arc::clone(&parked_slot);
            let gen_ref = Arc::clone(&br_gen_click);
            let expected_gen = gen_ref.load(std::sync::atomic::Ordering::SeqCst);
            let tx_br = tx_br.clone();
            let (done_tx, done_rx) = tokio::sync::oneshot::channel::<bool>();
            rt_br.spawn(async move {
                let mut ok = false;
                let ctrl_opt = {
                    let parked_g = parked_slot.read().await;
                    let from_parked = parked_g.as_ref().and_then(|b| b.breakouts());
                    drop(parked_g);
                    if from_parked.is_some() {
                        from_parked
                    } else {
                        let guard = backend_slot.read().await;
                        guard.as_ref().and_then(|b| b.breakouts())
                    }
                };
                if let Some(ctrl) = ctrl_opt {
                    match ctrl.join_room(&rid).await {
                        Ok(target) => {
                            if gen_ref.load(std::sync::atomic::Ordering::SeqCst) == expected_gen {
                                let _ = tx_br
                                    .send(UiMsg::SessionScoped {
                                        session_gen: expected_gen,
                                        msg: Box::new(UiMsg::SwitchToBreakoutRoom {
                                            room_name: target.room_name,
                                            join_url: target.join_url,
                                        }),
                                    })
                                    .await;
                                ok = true;
                            }
                        }
                        Err(e) => {
                            error!(error = %e, "Failed to join breakout room");
                            if gen_ref.load(std::sync::atomic::Ordering::SeqCst) == expected_gen {
                                let _ = tx_br
                                    .send(UiMsg::SessionScoped {
                                        session_gen: expected_gen,
                                        msg: Box::new(UiMsg::ActionErrorToast(tr_fmt(
                                            "breakouts.err_join",
                                            &[("err", &e.to_string())],
                                        ))),
                                    })
                                    .await;
                            }
                        }
                    }
                }
                let _ = done_tx.send(ok);
            });
            glib::spawn_future_local(async move {
                if !done_rx.await.unwrap_or(false)
                    && let Some(b) = btn_weak.upgrade()
                {
                    b.set_sensitive(true);
                }
            });
        });
        row.append(&info_col);
        row.append(&join_br_btn);
        breakouts_list.append(&row);
    }
    let mut m = ctx.media.borrow_mut();
    m.breakout_timers = timer_entries;
    m.breakout_active_deadline = first_deadline;
}
