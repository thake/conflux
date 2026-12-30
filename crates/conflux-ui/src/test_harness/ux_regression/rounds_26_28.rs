#![allow(unused_variables, unused_imports)]
use super::*;
use gtk4::glib::translate::IntoGlib;
use std::sync::atomic::Ordering;

fn find_first_descendant<T: IsA<gtk4::Widget>>(root: &gtk4::Widget) -> Option<T> {
    if let Ok(matched) = root.clone().downcast::<T>() {
        return Some(matched);
    }
    let mut child = root.first_child();
    while let Some(c) = child {
        if let Some(found) = find_first_descendant::<T>(&c) {
            return Some(found);
        }
        child = c.next_sibling();
    }
    None
}

fn find_button_by_tooltip(root: &gtk4::Widget, tooltip: &str) -> Option<gtk4::Button> {
    if let Ok(btn) = root.clone().downcast::<gtk4::Button>()
        && btn.tooltip_text().as_deref() == Some(tooltip)
    {
        return Some(btn);
    }
    let mut child = root.first_child();
    while let Some(c) = child {
        if let Some(found) = find_button_by_tooltip(&c, tooltip) {
            return Some(found);
        }
        child = c.next_sibling();
    }
    None
}

fn find_window_key_controller(win: &gtk4::ApplicationWindow) -> Option<gtk4::EventControllerKey> {
    let list = win.observe_controllers();
    for i in 0..list.n_items() {
        if let Some(obj) = list.item(i)
            && let Ok(ctrl) = obj.downcast::<gtk4::EventControllerKey>()
        {
            return Some(ctrl);
        }
    }
    None
}

pub(super) async fn run_rounds_26_28(
    h: &TestHarnessHandles,
    failures: &mut Vec<String>,
    ran_cases: &mut usize,
) {
    let ui_tx_u = h.ui_tx.clone();
    let media_u = Rc::clone(&h.media);
    let leave_btn_u = h.leave_btn.clone();
    let session_gen_u = Arc::clone(&h.session_gen);
    let tick = || async {
        glib::timeout_future(std::time::Duration::from_millis(60)).await;
    };

    // =========================================================================
    // ROUND 3 (R26.x): Settings Sidebar, Devices, Shortcuts & Secondary Themes
    // =========================================================================

    // R26.1: Pop-out Shared Screen & Presenter Companion windows must receive and stay in sync
    // with Appearance / Theme classes (.conflux-dark / .conflux-light).
    if crate::test_harness::ux_should_run("R26.1") {
        *ran_cases += 1;
        h.appearance_dropdown.set_selected(0); // Dark
        tick().await;
        let _ = ui_tx_u
            .send(UiMsg::Conference(ConferenceEvent::StateChanged(
                ConferenceState::Connected,
            )))
            .await;
        tick().await;
        media_u.borrow_mut().stage_content_active = true;
        h.popout_screen_check.set_active(true);
        tick().await;

        let check_classes = || {
            let m = media_u.borrow();
            let pop_dark = m
                .popout_window
                .as_ref()
                .is_some_and(|w| w.has_css_class("conflux-dark"));
            let pop_light = m
                .popout_window
                .as_ref()
                .is_some_and(|w| w.has_css_class("conflux-light"));
            let pw_dark = m
                .presenter_window
                .as_ref()
                .is_some_and(|pw| pw.window().has_css_class("conflux-dark"));
            let pw_light = m
                .presenter_window
                .as_ref()
                .is_some_and(|pw| pw.window().has_css_class("conflux-light"));
            (pop_dark, pop_light, pw_dark, pw_light)
        };
        let (pop_d1, pop_l1, pw_d1, pw_l1) = check_classes();

        // Switch to Light mode
        h.appearance_dropdown.set_selected(1);
        tick().await;
        let (pop_d2, pop_l2, pw_d2, pw_l2) = check_classes();

        // Switch back to Dark mode
        h.appearance_dropdown.set_selected(0);
        tick().await;
        let (pop_d3, pop_l3, pw_d3, pw_l3) = check_classes();

        if !(pop_d1 && !pop_l1 && pw_d1 && !pw_l1)
            || !(!pop_d2 && pop_l2 && !pw_d2 && pw_l2)
            || !(pop_d3 && !pop_l3 && pw_d3 && !pw_l3)
        {
            failures.push(format!(
                "R26.1: secondary windows missed theme classes (dark1={pop_d1}/{pw_d1}, light2={pop_l2}/{pw_l2} d2={pop_d2}/{pw_d2}, dark3={pop_d3}/{pw_d3})"
            ));
        }
        h.popout_screen_check.set_active(false);
        leave_btn_u.emit_clicked();
        tick().await;
    }

    // R26.2: Settings Stack must not be vhomogeneous, and switching from a tall page (`help`)
    // to a shorter page (`general`) must reset the content ScrolledWindow vertical offset to 0.
    if crate::test_harness::ux_should_run("R26.2") {
        *ran_cases += 1;
        h.settings_window.present();
        h.settings_stack.set_visible_child_name("help");
        tick().await;
        tick().await;
        let content_scroll = h
            .settings_stack
            .ancestor(gtk4::ScrolledWindow::static_type())
            .and_then(|w| w.downcast::<gtk4::ScrolledWindow>().ok())
            .expect("settings_stack ancestor ScrolledWindow");
        let vadj = content_scroll.vadjustment();
        let scroll_target = (vadj.upper() - vadj.page_size()).max(120.0);
        vadj.set_value(scroll_target);
        tick().await;
        let scrolled_on_help = vadj.value();
        h.settings_stack.set_visible_child_name("general");
        tick().await;
        let vhomog = h.settings_stack.is_vhomogeneous();
        let val_on_general = vadj.value();
        if vhomog || scrolled_on_help <= 1.0 || val_on_general > 1.0 {
            failures.push(format!(
                "R26.2: Settings page switch left blank scroll (vhomogeneous={vhomog}, scrolled_help={scrolled_on_help:.1}, val_general={val_on_general:.1})"
            ));
        }
        h.settings_window.close();
        tick().await;
    }

    // R26.3: Switching away from Settings -> Video must stop `settings_test_video`, and
    // transitioning to `InLobby` must reset `test_mic_btn` / `prejoin_mic_test_btn` / `mic_level_bar`.
    if crate::test_harness::ux_should_run("R26.3") {
        *ran_cases += 1;
        // Part A: Settings tab switch stops settings_test_video
        h.settings_window.present();
        h.settings_stack.set_visible_child_name("video");
        tick().await;
        h.test_video_btn.emit_clicked();
        tick().await;
        let started_vid = media_u.borrow().settings_test_video.is_some();
        h.settings_stack.set_visible_child_name("audio");
        tick().await;
        let leaked_vid = media_u.borrow().settings_test_video.is_some();
        let vid_preview_vis = h.test_video_preview.is_visible();
        let vid_btn_lbl = h.test_video_btn.label().map(|s| s.to_string());
        h.settings_window.close();
        tick().await;

        // Part B: InLobby drops mic_monitor AND resets Test Mic UI widgets
        let _ = ui_tx_u
            .send(UiMsg::Conference(ConferenceEvent::StateChanged(
                ConferenceState::Connected,
            )))
            .await;
        tick().await;
        h.test_mic_btn.emit_clicked();
        h.mic_level_bar.set_fraction(0.55);
        h.prejoin_mic_bar.set_fraction(0.45);
        tick().await;
        let started_mic = media_u.borrow().mic_monitor.is_some();
        let _ = ui_tx_u
            .send(UiMsg::Conference(ConferenceEvent::StateChanged(
                ConferenceState::InLobby,
            )))
            .await;
        tick().await;
        let mic_after_lobby = media_u.borrow().mic_monitor.is_some();
        let test_mic_lbl = h.test_mic_btn.label().map(|s| s.to_string());
        let prejoin_mic_lbl = h.prejoin_mic_test_btn.label().map(|s| s.to_string());
        let mic_bar_frac = h.mic_level_bar.fraction();
        let expected_vid = tr("settings.test_video");
        let expected_mic = tr("settings.test_mic");
        let expected_pj_mic = tr("prejoin.mic_test");
        if !started_vid
            || leaked_vid
            || vid_preview_vis
            || vid_btn_lbl.as_deref() != Some(expected_vid.as_str())
            || !started_mic
            || mic_after_lobby
            || test_mic_lbl.as_deref() != Some(expected_mic.as_str())
            || prejoin_mic_lbl.as_deref() != Some(expected_pj_mic.as_str())
            || mic_bar_frac > 0.001
        {
            failures.push(format!(
                "R26.3: test media leaked across tab/lobby (started_vid={started_vid}, leaked_vid={leaked_vid}, vid_vis={vid_preview_vis}, vid_lbl={vid_btn_lbl:?}, started_mic={started_mic}, mic_after={mic_after_lobby}, mic_lbl={test_mic_lbl:?}, pj_lbl={prejoin_mic_lbl:?}, bar={mic_bar_frac:.2})"
            ));
        }
        media_u.borrow_mut().settings_test_video = None;
        leave_btn_u.emit_clicked();
        tick().await;
    }

    // R26.4: Function-key shortcuts (`F2`) must work while typing inside Chat/Entry, AND
    // active modified Push-to-Talk (`Ctrl+Space`) must still consume `(Space, empty)` auto-repeat
    // if the modifier is lifted before the base key.
    if crate::test_harness::ux_should_run("R26.4") {
        *ran_cases += 1;
        let _ = ui_tx_u
            .send(UiMsg::Conference(ConferenceEvent::StateChanged(
                ConferenceState::Connected,
            )))
            .await;
        tick().await;
        // Open Chat sidebar and focus the chat TextView so `typing == true`
        if !h.show_sidebar_check.is_active() {
            h.sidebar_dock_btn.emit_clicked();
            tick().await;
        }
        let chat_view = find_first_descendant::<gtk4::TextView>(h.sidebar.upcast_ref());
        if let Some(ref tv) = chat_view {
            tv.grab_focus();
        }
        tick().await;

        let orig_shortcuts = media_u.borrow().settings.shortcuts.clone();
        {
            let mut m = media_u.borrow_mut();
            m.settings.shortcuts.toggle_mic = "F2".into();
            m.settings.shortcuts.push_to_talk = "Ctrl+Space".into();
        }

        let key_ctrl = find_window_key_controller(&h.window).expect("window EventControllerKey");
        // Part A: F2 while focused in Chat TextView must be consumed (`Stop` -> true)
        let f2_handled = key_ctrl.emit_by_name::<bool>(
            "key-pressed",
            &[
                &gdk::Key::F2.into_glib(),
                &0u32,
                &gdk::ModifierType::empty(),
            ],
        );

        // Part B: Active Ctrl+Space PTT must consume (Space, empty) auto-repeat
        GtkWindowExt::set_focus(&h.window, None::<&gtk4::Widget>);
        tick().await;
        media_u.borrow_mut().ptt_active = true;
        let ptt_repeat_handled = key_ctrl.emit_by_name::<bool>(
            "key-pressed",
            &[
                &gdk::Key::space.into_glib(),
                &0u32,
                &gdk::ModifierType::empty(),
            ],
        );
        {
            let mut m = media_u.borrow_mut();
            m.ptt_active = false;
            m.settings.shortcuts = orig_shortcuts;
        }
        if !f2_handled || !ptt_repeat_handled {
            failures.push(format!(
                "R26.4: shortcut handling failed (f2_while_typing={f2_handled}, ptt_repeat_consumed={ptt_repeat_handled})"
            ));
        }
        leave_btn_u.emit_clicked();
        tick().await;
    }

    // =========================================================================
    // ROUND 5 (R28.x): Capabilities, Cross-Session Isolation, Lifecycle & i18n
    // =========================================================================

    // R28.1: Mid-call `CapabilitiesChanged` revoking `private_chat`, `polls`, `breakout_rooms`,
    // `raise_hand`, and `chat` must exit revoked sidebar tabs, reset DM recipient dropdown to
    // Everyone (preventing permanent DEPARTED_RECIPIENT_SENTINEL chat lockout), clear raised_state,
    // and hide PresenterWindow's chat button when `!caps.chat`.
    if crate::test_harness::ux_should_run("R28.1") {
        *ran_cases += 1;
        let full_caps = conflux_core::Capabilities {
            chat: true,
            private_chat: true,
            polls: true,
            breakout_rooms: true,
            reactions: true,
            raise_hand: true,
            screenshare: true,
            ..Default::default()
        };
        let _ = ui_tx_u.send(UiMsg::CapabilitiesUpdated(full_caps)).await;
        let _ = ui_tx_u
            .send(UiMsg::Conference(ConferenceEvent::StateChanged(
                ConferenceState::Connected,
            )))
            .await;
        tick().await;
        let _ = ui_tx_u
            .send(UiMsg::Conference(ConferenceEvent::ParticipantJoined(
                conflux_core::ConferenceParticipant {
                    id: "p-alice-r28".into(),
                    display_name: "Alice R28".into(),
                    role: conflux_core::ConferenceRole::Attendee,
                    audio_muted: false,
                    video_active: false,
                    screen_sharing: false,
                    hand_raised: false,
                    in_lobby: false,
                    reaction_emoji: None,
                },
            )))
            .await;
        tick().await;
        h.chat_recipient_dropdown.set_selected(1); // Select Alice for DM
        h.polls_dock_btn.emit_clicked(); // Open sidebar on "polls"
        media_u.borrow_mut().raised_state = true;
        tick().await;

        // Revoke private_chat, polls, breakout_rooms, reactions, raise_hand
        let restricted = conflux_core::Capabilities {
            chat: true,
            private_chat: false,
            polls: false,
            breakout_rooms: false,
            reactions: false,
            raise_hand: false,
            screenshare: true,
            ..Default::default()
        };
        let _ = ui_tx_u
            .send(UiMsg::Conference(ConferenceEvent::CapabilitiesChanged(
                restricted,
            )))
            .await;
        tick().await;
        let tab_after_polls_revoked = h.sidebar_stack.visible_child_name().map(|s| s.to_string());
        let dm_sel_after_revoke = h.chat_recipient_dropdown.selected();
        let raised_after_revoke = media_u.borrow().raised_state;

        // Now Alice leaves: must NOT leave DEPARTED_RECIPIENT_SENTINEL locked in chat_recipients
        let _ = ui_tx_u
            .send(UiMsg::Conference(ConferenceEvent::ParticipantLeft {
                id: "p-alice-r28".into(),
            }))
            .await;
        tick().await;
        let has_departed_sentinel = h
            .chat_recipients
            .borrow()
            .iter()
            .any(|(id, _)| id.as_deref() == Some(DEPARTED_RECIPIENT_SENTINEL));

        // Re-enable breakouts, open "breakouts" tab, then revoke breakout_rooms + chat
        let br_caps = conflux_core::Capabilities {
            chat: true,
            breakout_rooms: true,
            ..Default::default()
        };
        let _ = ui_tx_u
            .send(UiMsg::Conference(ConferenceEvent::CapabilitiesChanged(
                br_caps,
            )))
            .await;
        tick().await;
        h.breakouts_dock_btn.emit_clicked();
        tick().await;
        let no_br_chat = conflux_core::Capabilities {
            chat: false,
            breakout_rooms: false,
            ..Default::default()
        };
        let _ = ui_tx_u
            .send(UiMsg::Conference(ConferenceEvent::CapabilitiesChanged(
                no_br_chat,
            )))
            .await;
        tick().await;
        let tab_after_br_revoked = h.sidebar_stack.visible_child_name().map(|s| s.to_string());
        let pw_chat_vis = media_u
            .borrow()
            .presenter_window
            .as_ref()
            .and_then(|pw| {
                find_button_by_tooltip(pw.window().upcast_ref(), &tr("presenter.open_chat_tooltip"))
            })
            .is_some_and(|b| b.property::<bool>("visible"));

        if tab_after_polls_revoked.as_deref() != Some("people")
            || dm_sel_after_revoke != 0
            || has_departed_sentinel
            || raised_after_revoke
            || tab_after_br_revoked.as_deref() != Some("people")
            || pw_chat_vis
        {
            failures.push(format!(
                "R28.1: capability revocation left stale UI (tab_polls={tab_after_polls_revoked:?}, dm_sel={dm_sel_after_revoke}, sentinel={has_departed_sentinel}, raised={raised_after_revoke}, tab_br={tab_after_br_revoked:?}, pw_chat_vis={pw_chat_vis})"
            ));
        }
        leave_btn_u.emit_clicked();
        tick().await;
    }

    // R28.2: Leaving Meeting #1 must clear `reaction_toast_label`, `poll_question_entry`, and
    // `breakout_broadcast_entry`; late `ActionErrorToast`/`MediaStatus` on `"join"` must be
    // ignored; stale `SessionScoped` `ChatSendFailed` from Meeting #1 must NOT leak into Meeting #2.
    if crate::test_harness::ux_should_run("R28.2") {
        *ran_cases += 1;
        let _ = ui_tx_u
            .send(UiMsg::Conference(ConferenceEvent::StateChanged(
                ConferenceState::Connected,
            )))
            .await;
        tick().await;
        let gen1 = session_gen_u.load(Ordering::SeqCst);
        let _ = ui_tx_u
            .send(UiMsg::ActionErrorToast("Meeting 1 error toast".into()))
            .await;
        h.poll_question_entry.set_text("Secret poll draft");
        h.breakout_broadcast_entry
            .set_text("Secret broadcast draft");
        tick().await;

        leave_btn_u.emit_clicked();
        tick().await;
        let toast_vis_after_leave = h.reaction_toast_label.is_visible();
        let poll_draft_after_leave = h.poll_question_entry.text().to_string();
        let br_draft_after_leave = h.breakout_broadcast_entry.text().to_string();

        // Late ActionErrorToast / MediaStatus arriving while on "join" must be ignored
        let _ = ui_tx_u
            .send(UiMsg::ActionErrorToast("Late error on join".into()))
            .await;
        let _ = ui_tx_u
            .send(UiMsg::MediaStatus("Stale media detail".into()))
            .await;
        tick().await;
        let toast_vis_on_join = h.reaction_toast_label.is_visible();
        let stale_media_detail = media_u.borrow().last_media_detail.clone();

        // Join Meeting #2 (`session_gen > gen1`) and inject stale SessionScoped ChatSendFailed
        let _ = ui_tx_u
            .send(UiMsg::Conference(ConferenceEvent::StateChanged(
                ConferenceState::Connected,
            )))
            .await;
        tick().await;
        let _ = ui_tx_u
            .send(UiMsg::SessionScoped {
                session_gen: gen1,
                msg: Box::new(UiMsg::ChatSendFailed {
                    text: "Meeting 1 confidential secret".into(),
                    error: "timeout".into(),
                }),
            })
            .await;
        tick().await;
        let (s, e) = h.chat_buffer.bounds();
        let leaked_chat = h.chat_buffer.text(&s, &e, false).to_string();
        let has_chat_row = h.chat_list.first_child().is_some();

        if toast_vis_after_leave
            || !poll_draft_after_leave.is_empty()
            || !br_draft_after_leave.is_empty()
            || toast_vis_on_join
            || stale_media_detail == "Stale media detail"
            || !leaked_chat.is_empty()
            || has_chat_row
        {
            failures.push(format!(
                "R28.2: cross-session leak on exit/join (toast_leave={toast_vis_after_leave}, poll_draft={poll_draft_after_leave:?}, br_draft={br_draft_after_leave:?}, toast_join={toast_vis_on_join}, detail={stale_media_detail:?}, chat={leaked_chat:?}, row={has_chat_row})"
            ));
        }
        leave_btn_u.emit_clicked();
        tick().await;
    }

    // R28.3: Session lifecycle invariants:
    // (a) `InLobby` from an active Breakout Room clears `in_breakout_mode` & hides breakout banner/label.
    // (b) Mid-call `Connecting` sets `is_reconnecting = true` and keeps `"Reconnecting…"` past 1s tick.
    // (c) Transient `Failed("WebSocket closed")` preserves typed E2EE passphrase in `e2ee_entry`.
    if crate::test_harness::ux_should_run("R28.3") {
        *ran_cases += 1;
        let _ = ui_tx_u
            .send(UiMsg::Conference(ConferenceEvent::StateChanged(
                ConferenceState::Connected,
            )))
            .await;
        tick().await;
        h.in_breakout_mode.store(true, Ordering::SeqCst);
        let _ = ui_tx_u
            .send(UiMsg::Conference(ConferenceEvent::BreakoutRoomJoined {
                room_id: "br-1".into(),
                room_name: "Room 1".into(),
            }))
            .await;
        tick().await;
        let _ = ui_tx_u
            .send(UiMsg::Conference(ConferenceEvent::StateChanged(
                ConferenceState::InLobby,
            )))
            .await;
        tick().await;
        let br_banner_vis = h.breakout_active_banner.is_visible();
        let br_label_vis = h.breakout_active_label.is_visible();
        let still_in_br = h.in_breakout_mode.load(Ordering::SeqCst);
        let br_name_still_set = media_u.borrow().breakout_active_name.is_some();

        // Part B: Re-admitted -> mid-call Connecting -> wait 1.15s for 1s timer tick
        let _ = ui_tx_u
            .send(UiMsg::Conference(ConferenceEvent::StateChanged(
                ConferenceState::Connected,
            )))
            .await;
        tick().await;
        let _ = ui_tx_u
            .send(UiMsg::Conference(ConferenceEvent::StateChanged(
                ConferenceState::Connecting,
            )))
            .await;
        glib::timeout_future(std::time::Duration::from_millis(1150)).await;
        let is_reconn = media_u.borrow().is_reconnecting;
        let badge_after_tick = h.status_badge.text().to_string();

        // Part C: Transient Failed preserves typed E2EE passphrase
        h.e2ee_entry.set_text("r28-preserve-secret");
        let _ = ui_tx_u
            .send(UiMsg::Conference(ConferenceEvent::StateChanged(
                ConferenceState::Failed("WebSocket closed unexpectedly".into()),
            )))
            .await;
        tick().await;
        let preserved_e2ee = h.e2ee_entry.text().to_string();

        if br_banner_vis
            || br_label_vis
            || still_in_br
            || br_name_still_set
            || !is_reconn
            || badge_after_tick != "Reconnecting…"
            || preserved_e2ee != "r28-preserve-secret"
        {
            failures.push(format!(
                "R28.3: lifecycle drift (br_banner={br_banner_vis}, br_lbl={br_label_vis}, in_br={still_in_br}, br_name={br_name_still_set}, reconn={is_reconn}, badge={badge_after_tick:?}, e2ee={preserved_e2ee:?})"
            ));
        }
        h.e2ee_entry.set_text("");
        h.in_breakout_mode.store(false, Ordering::SeqCst);
        tick().await;
    }

    // R28.4: Localization parity — `tr("chat.everyone")` must resolve to a real translated string,
    // and leaving a call under German locale must preserve localized German dock tooltips rather
    // than overwriting them with hardcoded English strings.
    if crate::test_harness::ux_should_run("R28.4") {
        *ran_cases += 1;
        let chat_everyone = tr("chat.everyone");
        crate::i18n::set_language(crate::i18n::Language::De);
        let _ = ui_tx_u
            .send(UiMsg::Conference(ConferenceEvent::StateChanged(
                ConferenceState::Connected,
            )))
            .await;
        tick().await;
        leave_btn_u.emit_clicked();
        tick().await;
        let mic_tt = h.mic_btn.tooltip_text().map(|s| s.to_string());
        let cam_tt = h.cam_btn.tooltip_text().map(|s| s.to_string());
        let share_tt = h.share_btn.tooltip_text().map(|s| s.to_string());
        let hand_tt = h.raise_hand_btn.tooltip_text().map(|s| s.to_string());
        let exp_mic = tr("dock.muted");
        let exp_cam = tr("dock.camera");
        let exp_share = tr("dock.share");
        let exp_hand = tr("dock.raise_hand");
        // Restore English locale & clean state
        crate::i18n::set_language(crate::i18n::Language::En);
        leave_btn_u.emit_clicked();
        tick().await;

        if chat_everyone == "chat.everyone"
            || mic_tt.as_deref() != Some(exp_mic.as_str())
            || cam_tt.as_deref() != Some(exp_cam.as_str())
            || share_tt.as_deref() != Some(exp_share.as_str())
            || hand_tt.as_deref() != Some(exp_hand.as_str())
        {
            failures.push(format!(
                "R28.4: i18n clobbered (chat_everyone={chat_everyone:?}, mic={mic_tt:?}/{exp_mic:?}, cam={cam_tt:?}/{exp_cam:?}, share={share_tt:?}/{exp_share:?}, hand={hand_tt:?}/{exp_hand:?})"
            ));
        }
    }
}
