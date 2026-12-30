#![allow(unused_variables, unused_imports)]
use super::*;

pub(super) async fn run_rounds_1_2(
    h: &TestHarnessHandles,
    failures: &mut Vec<String>,
    ran_cases: &mut usize,
) {
    let ui_tx_u = h.ui_tx.clone();
    let media_u = Rc::clone(&h.media);
    let stack_u = h.stack.clone();
    let leave_btn_u = h.leave_btn.clone();
    let join_btn_u = h.join_btn.clone();
    let join_in_flight_u = Rc::clone(&h.join_in_flight);
    let url_entry_u = h.url_entry.clone();
    let e2ee_entry_u = h.e2ee_entry.clone();
    let e2ee_hint_u = h.e2ee_active_hint.clone();
    let e2ee_badge_u = h.e2ee_badge.clone();
    let prejoin_cam_u = h.prejoin_cam_btn.clone();
    let prejoin_pic_u = h.prejoin_picture.clone();
    let prejoin_ph_u = h.prejoin_placeholder.clone();
    let save_dlg_win_u = h.save_room_dialog_window.clone();
    let save_dlg_name_u = h.save_room_dialog_name_entry.clone();
    let save_dlg_url_u = h.save_room_dialog_url_entry.clone();
    let save_dlg_save_u = h.save_room_dialog_save_btn.clone();
    let editing_id_u = Rc::clone(&h.editing_room_id);
    let test_vid_btn_u = h.test_video_btn.clone();
    let test_vid_prev_u = h.test_video_preview.clone();
    let lang_dd_u = h.lang_dropdown.clone();
    let lang_hint_u = h.lang_restart_hint.clone();
    let prejoin_bg_dd_u = h.prejoin_bg_dropdown.clone();
    let participants_list_u = h.participants_list.clone();
    let hide_wb_chk_u = h.hide_whiteboard_check.clone();
    let wb_draw_bar_u = h.whiteboard_draw_bar.clone();
    let wb_draw_toggle_u = h.wb_draw_toggle_btn.clone();
    let active_slide_u = Rc::clone(&h.active_slide_for_draw);
    let chat_recips_u = Rc::clone(&h.chat_recipients);
    let poll_pub_btn_u = h.poll_publish_btn.clone();
    let poll_cancel_btn_u = h.poll_cancel_btn.clone();
    let poll_controls_u = h.poll_controls_box.clone();
    let polls_dock_u = h.polls_dock_btn.clone();
    let show_sidebar_u = h.show_sidebar_check.clone();
    let toast_u = h.reaction_toast_label.clone();
    let share_btn_u = h.share_btn.clone();
    let stage_u = h.stage_container.clone();
    let video_pic_u = h.video_picture.clone();
    let local_prev_u = h.local_preview_frame.clone();
    let layout_btn_u = h.layout_btn.clone();
    let in_br_u = Arc::clone(&h.in_breakout_mode);
    let active_backend_u = Arc::clone(&h.active_backend);
    let chat_buf_u = h.chat_buffer.clone();
    let chat_list_u = h.chat_list.clone();
    let chat_send_btn_u = h.chat_send_btn.clone();
    let raise_hand_u = h.raise_hand_btn.clone();
    let raised_state_u = Rc::clone(&h.raised_state);
    let rt_u = Arc::clone(&h.rt);
    let tick = || async {
        glib::timeout_future(std::time::Duration::from_millis(60)).await;
    };
    // R1.1: Background effect restart persistence (SoftBlur, StrongBlur, Custom Image)
    if crate::test_harness::ux_should_run("R1.1") {
        *ran_cases += 1;
        for (eff, expected_idx, label) in [
            (BackgroundEffect::SoftBlur, 1u32, "SoftBlur"),
            (BackgroundEffect::StrongBlur, 2u32, "StrongBlur"),
            (
                BackgroundEffect::Image(std::path::PathBuf::from("/tmp/bg.png")),
                6u32,
                "CustomImage",
            ),
        ] {
            let s = UserSettings {
                background_effect: eff.as_key(),
                ..Default::default()
            };
            let pv = PreJoinView::new(&s, None);
            if pv.prejoin_bg_dropdown.selected() != expected_idx {
                failures.push(format!(
                        "R1.1({label}): expected prejoin_bg_dropdown idx {expected_idx} for key {:?}, got {}",
                        s.background_effect,
                        pv.prejoin_bg_dropdown.selected()
                    ));
            }
        }
    }

    // R1.2: Breakout transition must NOT leave prejoin_join_muted out of sync after Leave
    if crate::test_harness::ux_should_run("R1.2") {
        *ran_cases += 1;
        {
            let mut m = media_u.borrow_mut();
            m.settings.join_muted = true;
            m.prejoin_join_muted = false;
        }
        leave_btn_u.emit_clicked();
        tick().await;
        let m = media_u.borrow();
        if m.prejoin_join_muted != m.settings.join_muted {
            failures.push(format!(
                "R1.2: expected prejoin_join_muted={} after Leave, got {}",
                m.settings.join_muted, m.prejoin_join_muted
            ));
        }
    }

    // R1.3: wire_leave must reset e2ee_badge text and tooltip after a key mismatch
    if crate::test_harness::ux_should_run("R1.3") {
        *ran_cases += 1;
        e2ee_badge_u.set_text("⚠ E2EE Key Mismatch");
        e2ee_badge_u.set_tooltip_text(Some("Cannot decrypt"));
        e2ee_badge_u.set_visible(true);
        leave_btn_u.emit_clicked();
        tick().await;
        let expected_txt = format!("🔒 {}", tr("hud.e2ee_on"));
        if e2ee_badge_u.text().as_str() != expected_txt {
            failures.push(format!(
                "R1.3: expected e2ee_badge text {:?} after Leave, got {:?}",
                expected_txt,
                e2ee_badge_u.text()
            ));
        }
        if e2ee_badge_u.tooltip_text().as_deref() != Some(tr("prejoin.e2ee_active_hint").as_str()) {
            failures.push(format!(
                "R1.3: expected e2ee_badge tooltip reset after Leave, got {:?}",
                e2ee_badge_u.tooltip_text()
            ));
        }
    }

    // R1.4: prejoin_cam_btn / preview must reset cleanly after UiMsg::JoinError
    if crate::test_harness::ux_should_run("R1.4") {
        *ran_cases += 1;
        prejoin_cam_u.emit_clicked();
        tick().await;
        let _ = ui_tx_u
            .send(UiMsg::JoinError("simulated failure".into()))
            .await;
        tick().await;
        tick().await;
        if !prejoin_ph_u.is_visible()
            || prejoin_pic_u.paintable().is_some()
            || !prejoin_cam_u.has_css_class("dock-btn-danger")
        {
            failures.push(format!(
                    "R1.4: stale PreJoin camera UI after JoinError (ph_vis={}, has_paintable={}, danger={})",
                    prejoin_ph_u.is_visible(),
                    prejoin_pic_u.paintable().is_some(),
                    prejoin_cam_u.has_css_class("dock-btn-danger"),
                ));
        }
    }

    // R1.5: Early ConferenceState::Left while on "join" must un-wedge join_btn
    if crate::test_harness::ux_should_run("R1.5") {
        *ran_cases += 1;
        stack_u.set_visible_child_name("join");
        join_in_flight_u.set(true);
        join_btn_u.set_sensitive(false);
        join_btn_u.set_label(&tr("app.status.joining"));
        let _ = ui_tx_u
            .send(UiMsg::Conference(ConferenceEvent::StateChanged(
                ConferenceState::Left,
            )))
            .await;
        tick().await;
        tick().await;
        if !join_btn_u.is_sensitive() || join_in_flight_u.get() {
            failures.push(format!(
                "R1.5: join_btn remained wedged after early Left (sensitive={}, in_flight={})",
                join_btn_u.is_sensitive(),
                join_in_flight_u.get()
            ));
        }
        // Reset cleanly for following checks
        join_in_flight_u.set(false);
        join_btn_u.set_sensitive(true);
    }

    // R1.6: SaveRoomDialog normalizes scheme-less URLs & preserves editing_id on invalid save
    if crate::test_harness::ux_should_run("R1.6") {
        *ran_cases += 1;
        *editing_id_u.borrow_mut() = None;
        save_dlg_name_u.set_text("Standup");
        save_dlg_url_u.set_text("meet.jit.si/standup");
        save_dlg_win_u.set_visible(true);
        save_dlg_save_u.emit_clicked();
        tick().await;
        let saved_url = media_u
            .borrow()
            .settings
            .saved_rooms
            .first()
            .map(|r| r.url.clone())
            .unwrap_or_default();
        if saved_url != "https://meet.jit.si/standup" {
            failures.push(format!(
                "R1.6a: SaveRoomDialog did not normalize scheme-less URL, saved {:?}",
                saved_url
            ));
        }
        let room_id = media_u
            .borrow()
            .settings
            .saved_rooms
            .first()
            .map(|r| r.id.clone())
            .unwrap_or_else(|| "room-1".into());
        *editing_id_u.borrow_mut() = Some(room_id.clone());
        save_dlg_url_u.set_text("?token=abc");
        save_dlg_win_u.set_visible(true);
        save_dlg_save_u.emit_clicked();
        tick().await;
        if editing_id_u.borrow().as_deref() != Some(room_id.as_str()) {
            failures.push(format!(
                "R1.6b: SaveRoomDialog wiped editing_room_id on invalid URL (got {:?})",
                *editing_id_u.borrow()
            ));
        }
        save_dlg_win_u.set_visible(false);
    }

    // R1.7: Switching #e2ee=secretA -> #e2ee=secretB updates e2ee_entry & hint text updates
    if crate::test_harness::ux_should_run("R1.7") {
        *ran_cases += 1;
        url_entry_u.set_text("https://meet.jit.si/roomA#e2ee=secretA");
        tick().await;
        url_entry_u.set_text("https://meet.jit.si/roomB#e2ee=secretB");
        tick().await;
        if e2ee_entry_u.text().as_str() != "secretB" {
            failures.push(format!(
                "R1.7a: switching #e2ee URLs kept stale secret {:?}",
                e2ee_entry_u.text()
            ));
        }
        let expected_hint = format!("🔒 {}", tr("prejoin.e2ee_active_hint"));
        if e2ee_hint_u.text().as_str() != expected_hint {
            failures.push(format!(
                    "R1.7b: e2ee_active_hint did not update after passphrase present (got {:?}, expected {:?})",
                    e2ee_hint_u.text(),
                    expected_hint
                ));
        }
    }

    // R1.8: wire_leave resets test_video_btn/preview & preserves saved default_layout
    if crate::test_harness::ux_should_run("R1.8") {
        *ran_cases += 1;
        media_u.borrow_mut().settings.default_layout = "speaker".to_string();
        test_vid_btn_u.emit_clicked();
        tick().await;
        leave_btn_u.emit_clicked();
        tick().await;
        if test_vid_prev_u.is_visible()
            || test_vid_btn_u.label().as_deref() != Some(tr("settings.test_video").as_str())
        {
            failures.push(format!(
                "R1.8a: wire_leave left test_video UI stale (preview_vis={}, label={:?})",
                test_vid_prev_u.is_visible(),
                test_vid_btn_u.label()
            ));
        }
        if media_u.borrow().layout_mode != LayoutMode::Speaker {
            failures.push(format!(
                "R1.8b: wire_leave discarded saved default_layout=speaker (got {:?})",
                media_u.borrow().layout_mode
            ));
        }
    }

    // R1.9: Language dropdown must NOT mutate live ACTIVE_LANG mid-session & hides hint on revert
    if crate::test_harness::ux_should_run("R1.9") {
        *ran_cases += 1;
        let initial_lang = crate::i18n::current_language();
        let initial_idx = lang_dd_u.selected();
        let alt_idx = if initial_idx == 2 { 3 } else { 2 };
        lang_dd_u.set_selected(alt_idx);
        tick().await;
        let after_change = crate::i18n::current_language();
        if after_change != initial_lang {
            failures.push(format!(
                "R1.9a: lang_dropdown mutated live ACTIVE_LANG mid-session ({:?} -> {:?})",
                initial_lang, after_change
            ));
        }
        lang_dd_u.set_selected(initial_idx);
        tick().await;
        if lang_hint_u.is_visible() {
            failures.push(
                "R1.9b: lang_restart_hint remained visible after reverting to initial language"
                    .into(),
            );
        }
    }

    // R1.10: prejoin_bg_dropdown includes Custom Image & switching to Off clears BackgroundEffect
    if crate::test_harness::ux_should_run("R1.10") {
        *ran_cases += 1;
        let item_count = prejoin_bg_dd_u.model().map(|m| m.n_items()).unwrap_or(0);
        if item_count < 7 {
            failures.push(format!(
                    "R1.10: prejoin_bg_dropdown missing Custom Image entry (n_items={item_count}, expected >= 7)"
                ));
        }
    }

    // Helper to check if a GTK widget subtree contains a MenuButton
    fn has_menu_button(w: &gtk4::Widget) -> bool {
        if w.is::<gtk4::MenuButton>() {
            return true;
        }
        let mut child = w.first_child();
        while let Some(c) = child {
            if has_menu_button(&c) {
                return true;
            }
            child = c.next_sibling();
        }
        false
    }

    // R2.1: CapabilitiesChanged must add/remove moderator menus on already-rendered rows
    if crate::test_harness::ux_should_run("R2.1") {
        *ran_cases += 1;
        stack_u.set_visible_child_name("meeting");
        let base_caps = conflux_core::Capabilities {
            audio: true,
            video: true,
            screenshare: true,
            chat: true,
            moderator_controls: false,
            ..Default::default()
        };
        let _ = ui_tx_u
            .send(UiMsg::Conference(ConferenceEvent::CapabilitiesChanged(
                base_caps,
            )))
            .await;
        let _ = ui_tx_u
            .send(UiMsg::Conference(ConferenceEvent::ParticipantJoined(
                conflux_core::ConferenceParticipant {
                    id: "alice-r2".into(),
                    display_name: "Alice R2".into(),
                    role: conflux_core::ConferenceRole::Attendee,
                    audio_muted: false,
                    video_active: false,
                    screen_sharing: false,
                    in_lobby: false,
                    hand_raised: false,
                    reaction_emoji: None,
                },
            )))
            .await;
        tick().await;
        tick().await;
        let mut mod_caps = base_caps;
        mod_caps.moderator_controls = true;
        let _ = ui_tx_u
            .send(UiMsg::Conference(ConferenceEvent::CapabilitiesChanged(
                mod_caps,
            )))
            .await;
        tick().await;
        tick().await;
        let alice_has_menu_after_promote = participants_list_u
            .first_child()
            .is_some_and(|r| has_menu_button(&r));
        if !alice_has_menu_after_promote {
            failures.push(
                    "R2.1a: CapabilitiesChanged(mod=true) did not add moderator menu to existing participant row"
                        .into(),
                );
        }
        let _ = ui_tx_u
            .send(UiMsg::Conference(ConferenceEvent::CapabilitiesChanged(
                base_caps,
            )))
            .await;
        tick().await;
        tick().await;
        let alice_has_menu_after_demote = participants_list_u
            .first_child()
            .is_some_and(|r| has_menu_button(&r));
        if alice_has_menu_after_demote {
            failures.push(
                    "R2.1b: CapabilitiesChanged(mod=false) left stale moderator menu on existing participant row"
                        .into(),
                );
        }
    }

    // R2.2: hide_whiteboard_check ON must hide whiteboard_draw_bar & deactivate wb_draw_toggle_btn,
    // and PresentationUpdated must respect hide_whiteboard
    if crate::test_harness::ux_should_run("R2.2") {
        *ran_cases += 1;
        let wb_caps = conflux_core::Capabilities {
            audio: true,
            video: true,
            screenshare: true,
            presentation_view: true,
            whiteboard_draw: true,
            ..Default::default()
        };
        let _ = ui_tx_u
            .send(UiMsg::Conference(ConferenceEvent::CapabilitiesChanged(
                wb_caps,
            )))
            .await;
        let slide = conflux_core::PresentationSlide {
            presentation_id: "pres-r2".into(),
            page_id: "page-1".into(),
            page_num: 1,
            total_pages: 3,
            presentation_name: "Arch Deck".into(),
            image_url: None,
            image_bytes: None,
            width: 1280.0,
            height: 720.0,
            annotations: Vec::new(),
        };
        let _ = ui_tx_u
            .send(UiMsg::Conference(ConferenceEvent::PresentationUpdated(
                slide.clone(),
            )))
            .await;
        tick().await;
        tick().await;
        wb_draw_toggle_u.set_active(true);
        hide_wb_chk_u.set_active(true);
        tick().await;
        if wb_draw_bar_u.is_visible() || wb_draw_toggle_u.is_active() {
            failures.push(format!(
                "R2.2a: hide_whiteboard ON left wb_draw_bar/toggle active (bar_vis={}, toggle={})",
                wb_draw_bar_u.is_visible(),
                wb_draw_toggle_u.is_active()
            ));
        }
        let _ = ui_tx_u
            .send(UiMsg::Conference(ConferenceEvent::PresentationUpdated(
                slide,
            )))
            .await;
        tick().await;
        tick().await;
        if wb_draw_bar_u.is_visible() {
            failures.push(
                    "R2.2b: PresentationUpdated re-showed whiteboard_draw_bar while hide_whiteboard is ON"
                        .into(),
                );
        }
        hide_wb_chk_u.set_active(false);
        tick().await;
        if !wb_draw_bar_u.is_visible() {
            failures.push(
                "R2.2c: turning hide_whiteboard OFF did not restore whiteboard_draw_bar".into(),
            );
        }
    }

    // R2.3: SwitchToBreakoutRoom must clear wb_draw_bar, wb_draw_toggle, active_slide, and chat_recipients
    if crate::test_harness::ux_should_run("R2.3") {
        *ran_cases += 1;
        // Populate a participant so chat_recipients has > 1 entry before switching
        let _ = ui_tx_u
            .send(UiMsg::Conference(ConferenceEvent::ParticipantJoined(
                conflux_core::ConferenceParticipant {
                    id: "br-peer-1".into(),
                    display_name: "Breakout Peer".into(),
                    role: conflux_core::ConferenceRole::Attendee,
                    audio_muted: false,
                    video_active: false,
                    screen_sharing: false,
                    in_lobby: false,
                    hand_raised: false,
                    reaction_emoji: None,
                },
            )))
            .await;
        tick().await;
        wb_draw_toggle_u.set_active(true);
        // Bind a local listener that holds the connection open so breakout join stays in-flight
        // and ReturnToMainRoom does not mask missing cleanup in SwitchToBreakoutRoom.
        let hold_listener = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
        let hold_port = hold_listener.local_addr().unwrap().port();
        let _ = ui_tx_u
            .send(UiMsg::SwitchToBreakoutRoom {
                room_name: "Breakout 1".into(),
                join_url: format!("http://127.0.0.1:{hold_port}/b/br-room-r2"),
            })
            .await;
        tick().await;
        if wb_draw_bar_u.is_visible()
            || wb_draw_toggle_u.is_active()
            || active_slide_u.borrow().is_some()
            || chat_recips_u.borrow().len() > 1
        {
            failures.push(format!(
                    "R2.3: SwitchToBreakoutRoom leaked stale state (bar_vis={}, toggle={}, slide_some={}, recips={})",
                    wb_draw_bar_u.is_visible(),
                    wb_draw_toggle_u.is_active(),
                    active_slide_u.borrow().is_some(),
                    chat_recips_u.borrow().len()
                ));
        }
        drop(hold_listener);
        let _ = ui_tx_u.send(UiMsg::ReturnToMainRoom).await;
        tick().await;
        in_br_u.store(false, std::sync::atomic::Ordering::SeqCst);
    }

    // R2.4: Poll Publish/End buttons disabled when no active poll / ended poll, & Polls unread dot clears on end
    if crate::test_harness::ux_should_run("R2.4") {
        *ran_cases += 1;
        show_sidebar_u.set_active(false);
        let _ = ui_tx_u
            .send(UiMsg::Conference(ConferenceEvent::PollUpdated(None)))
            .await;
        tick().await;
        tick().await;
        if poll_pub_btn_u.is_sensitive() || poll_cancel_btn_u.is_sensitive() {
            failures.push(format!(
                    "R2.4a: poll Publish/End buttons remained sensitive with no active poll (pub={}, end={})",
                    poll_pub_btn_u.is_sensitive(),
                    poll_cancel_btn_u.is_sensitive()
                ));
        }
        let live_poll = conflux_core::ConferencePoll {
            id: "poll-r2".into(),
            question: "Ship it?".into(),
            multiple_response: false,
            ended: false,
            published: false,
            options: vec![
                conflux_core::PollOption {
                    id: 0,
                    key: "Yes".into(),
                    vote_count: 0,
                },
                conflux_core::PollOption {
                    id: 1,
                    key: "No".into(),
                    vote_count: 0,
                },
            ],
        };
        let _ = ui_tx_u
            .send(UiMsg::Conference(ConferenceEvent::PollUpdated(Some(
                live_poll.clone(),
            ))))
            .await;
        tick().await;
        tick().await;
        let mut ended_poll = live_poll;
        ended_poll.ended = true;
        let _ = ui_tx_u
            .send(UiMsg::Conference(ConferenceEvent::PollUpdated(Some(
                ended_poll,
            ))))
            .await;
        tick().await;
        tick().await;
        if poll_cancel_btn_u.is_sensitive() || polls_dock_u.has_css_class("dock-btn-unread") {
            failures.push(format!(
                    "R2.4b: ended poll left End sensitive or Polls unread dot stuck (end_sens={}, unread={})",
                    poll_cancel_btn_u.is_sensitive(),
                    polls_dock_u.has_css_class("dock-btn-unread")
                ));
        }
    }

    // R2.5: LocalAudioMuted(true) during CMS MixIntoMainAudio must NOT fight moderator with SetMicMuted(false)
    if crate::test_harness::ux_should_run("R2.5") {
        *ran_cases += 1;
        let (cmd_tx, mut cmd_rx) = tokio::sync::mpsc::channel(8);
        {
            let mut m = media_u.borrow_mut();
            m.webrtc_cmd_tx = Some(cmd_tx);
            m.webrtc_screen_audio_mode = conflux_core::ScreenAudioMode::MixIntoMainAudio;
            m.screen_audio_active = true;
        }
        let _ = ui_tx_u
            .send(UiMsg::Conference(ConferenceEvent::LocalAudioMuted(true)))
            .await;
        tick().await;
        tick().await;
        let mut sent_unmute = false;
        while let Ok(cmd) = cmd_rx.try_recv() {
            if matches!(cmd, conflux_core::WebRtcMediaCommand::SetMicMuted(false)) {
                sent_unmute = true;
            }
        }
        if sent_unmute {
            failures.push(
                    "R2.5: LocalAudioMuted(true) during MixIntoMainAudio fought moderator by sending SetMicMuted(false)"
                        .into(),
                );
        }
        media_u.borrow_mut().webrtc_cmd_tx = None;
        media_u.borrow_mut().screen_audio_active = false;
    }

    // R2.6: ScreenCastReady(Err) must show a visible toast in reaction_toast_label
    if crate::test_harness::ux_should_run("R2.6") {
        *ran_cases += 1;
        toast_u.set_visible(false);
        toast_u.set_text("");
        media_u.borrow_mut().connected_since = Some(std::time::Instant::now());
        let _ = ui_tx_u
            .send(UiMsg::ScreenCastReady(Err(
                "Portal permission denied".into()
            )))
            .await;
        tick().await;
        tick().await;
        if !toast_u.is_visible() || !toast_u.text().contains("Portal") {
            failures.push(format!(
                "R2.6: ScreenCastReady(Err) did not display visible toast (vis={}, text={:?})",
                toast_u.is_visible(),
                toast_u.text()
            ));
        }
    }

    // R2.7: caps.screenshare=false must hide/disable share_btn
    if crate::test_harness::ux_should_run("R2.7") {
        *ran_cases += 1;
        let no_ss_caps = conflux_core::Capabilities {
            audio: true,
            video: true,
            screenshare: false,
            ..Default::default()
        };
        let _ = ui_tx_u
            .send(UiMsg::Conference(ConferenceEvent::CapabilitiesChanged(
                no_ss_caps,
            )))
            .await;
        tick().await;
        tick().await;
        if share_btn_u.is_visible() && share_btn_u.is_sensitive() {
            failures
                .push("R2.7: caps.screenshare=false left share_btn visible and clickable".into());
        }
        let ss_caps = conflux_core::Capabilities {
            audio: true,
            video: true,
            screenshare: true,
            ..Default::default()
        };
        let _ = ui_tx_u
            .send(UiMsg::Conference(ConferenceEvent::CapabilitiesChanged(
                ss_caps,
            )))
            .await;
        tick().await;
    }

    // R2.8: Stopping local WebRTC screen share must NOT destroy an active BBB whiteboard
    if crate::test_harness::ux_should_run("R2.8") {
        *ran_cases += 1;
        {
            let mut m = media_u.borrow_mut();
            m.stage_content_active = true;
            m.stage_is_whiteboard = true;
            m.fake_screen_sharing = true;
        }
        share_btn_u.emit_clicked();
        tick().await;
        let m = media_u.borrow();
        if !m.stage_content_active || !m.stage_is_whiteboard {
            failures.push(format!(
                    "R2.8: stopping local screen share destroyed active whiteboard (stage_content_active={}, is_wb={})",
                    m.stage_content_active, m.stage_is_whiteboard
                ));
        }
    }

    // R2.9: rebuild_stage early return on empty roster must still refresh PresenterWindow to 0 tiles
    if crate::test_harness::ux_should_run("R2.9") {
        *ran_cases += 1;
        let pw_opt = media_u.borrow().presenter_window.clone();
        if let Some(pw) = pw_opt {
            {
                let mut m = media_u.borrow_mut();
                m.roster_participants = vec![("p1".into(), "Bob".into())];
                m.remote_tiles.clear();
                m.stage_content_active = false;
                m.stage_is_whiteboard = false;
            }
            pw.show(&media_u);
            tick().await;
            {
                let mut m = media_u.borrow_mut();
                m.roster_participants.clear();
            }
            rebuild_stage(
                &stage_u,
                &video_pic_u,
                &local_prev_u,
                &media_u,
                &layout_btn_u,
            );
            tick().await;
            if pw.tile_count() != 0 {
                failures.push(format!(
                        "R2.9: rebuild_stage early return left PresenterWindow frozen with {} stale tiles",
                        pw.tile_count()
                    ));
            }
            pw.hide();
        }
    }

    // R2.10: ScreenShareStopped for a departed remote presenter must NOT kill local active screen share
    if crate::test_harness::ux_should_run("R2.10") {
        *ran_cases += 1;
        {
            let mut m = media_u.borrow_mut();
            m.fake_screen_sharing = true;
            m.roster_participants.clear();
        }
        let _ = ui_tx_u
            .send(UiMsg::Conference(ConferenceEvent::ScreenShareStopped {
                presenter_id: "departed-remote-user".into(),
            }))
            .await;
        tick().await;
        tick().await;
        if !media_u.borrow().fake_screen_sharing {
            failures.push(
                    "R2.10: ScreenShareStopped for departed remote user killed local active screen share"
                        .into(),
                );
        }
        media_u.borrow_mut().fake_screen_sharing = false;
    }

    // R2.11: MatrixRTC poll_controls_box must be visible under matrix_capabilities()
    if crate::test_harness::ux_should_run("R2.11") {
        *ran_cases += 1;
        let _ = ui_tx_u
            .send(UiMsg::CapabilitiesUpdated(
                conflux_matrix::backend::matrix_capabilities(),
            ))
            .await;
        tick().await;
        tick().await;
        polls_dock_u.emit_clicked();
        tick().await;
        if !poll_controls_u.is_visible() {
            failures.push(
                    "R2.11: poll_controls_box hidden on MatrixRTC despite matrix_capabilities().polls == true"
                        .into(),
                );
        }
        show_sidebar_u.set_active(false);
        tick().await;
    }

    // R2.14: zoom_bar ("zoom-pill") must NOT collide with whiteboard_draw_bar at top-left (Start, Start)
    if crate::test_harness::ux_should_run("R2.14") {
        *ran_cases += 1;
        {
            let mut m = media_u.borrow_mut();
            m.stage_content_active = true;
            m.stage_is_whiteboard = true;
            m.hide_whiteboard = false;
            m.screen_zoom = 1.5;
        }
        rebuild_stage(
            &stage_u,
            &video_pic_u,
            &local_prev_u,
            &media_u,
            &layout_btn_u,
        );
        tick().await;
        fn find_zoom_bar(w: &gtk4::Widget) -> Option<gtk4::Widget> {
            if w.has_css_class("zoom-pill") {
                return Some(w.clone());
            }
            let mut c = w.first_child();
            while let Some(child) = c {
                if let Some(found) = find_zoom_bar(&child) {
                    return Some(found);
                }
                c = child.next_sibling();
            }
            None
        }
        match find_zoom_bar(stage_u.upcast_ref()) {
            None => {
                failures.push("R2.14: zoom-pill widget not found on zoomed screen card".into());
            }
            Some(zb) if zb.halign() == gtk4::Align::Start && zb.valign() == gtk4::Align::Start => {
                failures.push(
                        "R2.14: zoom-pill is anchored at top-left (Start, Start), overlapping whiteboard_draw_bar & diagnostics_hud"
                            .into(),
                    );
            }
            Some(_) => {}
        }
    }

    // R2.15 & R2.16: Chat send failure must restore draft + show error, & raise_hand failure must revert button
    if crate::test_harness::ux_should_run("R2.15 & R2.16") {
        *ran_cases += 1;
        let slot = Arc::clone(&active_backend_u);
        rt_u.block_on(async move {
            let mock_backend = default_registry()
                .create_backend_for_url("https://meet.jit.si/conflux-r2-disconnected")
                .expect("create disconnected Jitsi backend");
            *slot.lock().await = Some(mock_backend);
        });

        // R2.15: chat send failure restores draft and appends error row
        while let Some(c) = chat_list_u.first_child() {
            chat_list_u.remove(&c);
        }
        chat_buf_u.set_text("Important unsent draft");
        chat_send_btn_u.emit_clicked();
        tick().await;
        tick().await;
        let restored_text = chat_buf_u
            .text(&chat_buf_u.start_iter(), &chat_buf_u.end_iter(), false)
            .to_string();
        let has_chat_err = chat_list_u.first_child().is_some();
        if restored_text != "Important unsent draft" || !has_chat_err {
            failures.push(format!(
                    "R2.15: failed chat send discarded draft or gave no inline error (draft={restored_text:?}, err_row={has_chat_err})"
                ));
        }

        // R2.16: raise_hand failure reverts raised_state & raise_hand_btn active class
        *raised_state_u.borrow_mut() = false;
        raise_hand_u.emit_clicked();
        tick().await;
        tick().await;
        if *raised_state_u.borrow() || raise_hand_u.has_css_class("dock-btn-active") {
            failures.push(format!(
                    "R2.16: failed set_raise_hand left raise_hand_btn stuck raised (state={}, active_css={})",
                    *raised_state_u.borrow(),
                    raise_hand_u.has_css_class("dock-btn-active")
                ));
        }

        let slot2 = Arc::clone(&active_backend_u);
        rt_u.block_on(async move {
            *slot2.lock().await = None;
        });
    }

    // =========================================================================
}
