use super::TestHarnessHandles;
use crate::config::UserSettings;
use crate::i18n::tr;
use crate::prejoin_view::PreJoinView;
use crate::stage::rebuild_stage;
use crate::state::{LayoutMode, UiMsg};
use crate::theme::{DockStyle, set_dock_btn_state};
use crate::ui_helpers::DEPARTED_RECIPIENT_SENTINEL;
use conflux_core::{ConferenceEvent, ConferenceState, default_registry};
use conflux_media::BackgroundEffect;
use gtk4::prelude::*;
use gtk4::{gdk, glib};
use std::rc::Rc;
use std::sync::Arc;
use tracing::{error, info};

pub(crate) fn spawn_ux_regression_test(h: TestHarnessHandles) {
    let app_u = h.app.clone();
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
    let name_entry_u = h.name_entry.clone();
    let prejoin_mic_u = h.prejoin_mic_btn.clone();
    let diag_hud_u = h.diagnostics_hud.clone();
    let popout_chk_u = h.popout_screen_check.clone();
    let fullscreen_chk_u = h.fullscreen_check.clone();
    let sidebar_u = h.sidebar.clone();
    let sidebar_dock_u = h.sidebar_dock_btn.clone();
    let people_dock_u = h.people_dock_btn.clone();
    let chat_dd_u = h.chat_recipient_dropdown.clone();
    let passphrase_box_u = h.passphrase_box.clone();
    let passphrase_lbl_u = h.passphrase_label.clone();
    let breakouts_list_u = h.breakouts_list.clone();
    let share_audio_chk_u = h.share_screen_audio_check.clone();
    let mic_btn_u = h.mic_btn.clone();
    let controls_wrap_u = h.controls_wrap.clone();
    let webrtc_start_gen_u = Arc::clone(&h.webrtc_start_gen);
    let session_gen_u = Arc::clone(&h.session_gen);
    let hide_self_chk_u = h.hide_self_check.clone();
    let presenter_dock_u = h.presenter_dock_btn.clone();
    let status_pill_u = h.status_pill.clone();
    let cam_btn_u = h.cam_btn.clone();
    let join_status_u = h.join_status.clone();
    let stats_popover_u = h.stats_popover.clone();
    let stats_screen_u = h.stats_screen_lbl.clone();
    let sidebar_stack_u = h.sidebar_stack.clone();
    let active_breakouts_u = Arc::clone(&h.active_breakouts);
    let breakout_create_btn_u = h.breakout_create_btn.clone();
    let breakout_close_all_btn_u = h.breakout_close_all_btn.clone();
    let breakout_leave_btn_u = h.breakout_leave_btn.clone();
    let reactions_btn_u = h.reactions_btn.clone();
    let test_mic_btn_u = h.test_mic_btn.clone();
    let mic_level_bar_u = h.mic_level_bar.clone();
    let prejoin_mic_test_u = h.prejoin_mic_test_btn.clone();
    let prejoin_mic_bar_u = h.prejoin_mic_bar.clone();
    let parked_main_u = Arc::clone(&h.parked_main_backend);
    let status_badge_u = h.status_badge.clone();
    let breakout_banner_u = h.breakout_active_banner.clone();
    let breakout_lbl_u = h.breakout_active_label.clone();
    glib::spawn_future_local(async move {
        let tick = || async {
            glib::timeout_future(std::time::Duration::from_millis(60)).await;
        };
        let mut failures: Vec<String> = Vec::new();
        let mut ran_cases: usize = 0;

        // R1.1: Background effect restart persistence (SoftBlur, StrongBlur, Custom Image)
        if super::ux_should_run("R1.1") {
            ran_cases += 1;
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
        if super::ux_should_run("R1.2") {
            ran_cases += 1;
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
        if super::ux_should_run("R1.3") {
            ran_cases += 1;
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
            if e2ee_badge_u.tooltip_text().as_deref()
                != Some(tr("prejoin.e2ee_active_hint").as_str())
            {
                failures.push(format!(
                    "R1.3: expected e2ee_badge tooltip reset after Leave, got {:?}",
                    e2ee_badge_u.tooltip_text()
                ));
            }
        }

        // R1.4: prejoin_cam_btn / preview must reset cleanly after UiMsg::JoinError
        if super::ux_should_run("R1.4") {
            ran_cases += 1;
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
        if super::ux_should_run("R1.5") {
            ran_cases += 1;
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
        if super::ux_should_run("R1.6") {
            ran_cases += 1;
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
        if super::ux_should_run("R1.7") {
            ran_cases += 1;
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
        if super::ux_should_run("R1.8") {
            ran_cases += 1;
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
        if super::ux_should_run("R1.9") {
            ran_cases += 1;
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
        if super::ux_should_run("R1.10") {
            ran_cases += 1;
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
        if super::ux_should_run("R2.1") {
            ran_cases += 1;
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
        if super::ux_should_run("R2.2") {
            ran_cases += 1;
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
        if super::ux_should_run("R2.3") {
            ran_cases += 1;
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
        if super::ux_should_run("R2.4") {
            ran_cases += 1;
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
        if super::ux_should_run("R2.5") {
            ran_cases += 1;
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
        if super::ux_should_run("R2.6") {
            ran_cases += 1;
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
        if super::ux_should_run("R2.7") {
            ran_cases += 1;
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
                failures.push(
                    "R2.7: caps.screenshare=false left share_btn visible and clickable".into(),
                );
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
        if super::ux_should_run("R2.8") {
            ran_cases += 1;
            {
                let mut m = media_u.borrow_mut();
                m.rdp_active = true;
                m.stage_is_whiteboard = true;
                m.fake_screen_sharing = true;
            }
            share_btn_u.emit_clicked();
            tick().await;
            let m = media_u.borrow();
            if !m.rdp_active || !m.stage_is_whiteboard {
                failures.push(format!(
                    "R2.8: stopping local screen share destroyed active whiteboard (rdp_active={}, is_wb={})",
                    m.rdp_active, m.stage_is_whiteboard
                ));
            }
        }

        // R2.9: rebuild_stage early return on empty roster must still refresh PresenterWindow to 0 tiles
        if super::ux_should_run("R2.9") {
            ran_cases += 1;
            let pw_opt = media_u.borrow().presenter_window.clone();
            if let Some(pw) = pw_opt {
                {
                    let mut m = media_u.borrow_mut();
                    m.roster_participants = vec![("p1".into(), "Bob".into())];
                    m.remote_tiles.clear();
                    m.rdp_active = false;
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
        if super::ux_should_run("R2.10") {
            ran_cases += 1;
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
        if super::ux_should_run("R2.11") {
            ran_cases += 1;
            let _ = ui_tx_u
                .send(UiMsg::CapabilitiesUpdated(
                    conflux_core::matrix_backend::matrix_capabilities(),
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
        if super::ux_should_run("R2.14") {
            ran_cases += 1;
            {
                let mut m = media_u.borrow_mut();
                m.rdp_active = true;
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
                Some(zb)
                    if zb.halign() == gtk4::Align::Start && zb.valign() == gtk4::Align::Start =>
                {
                    failures.push(
                        "R2.14: zoom-pill is anchored at top-left (Start, Start), overlapping whiteboard_draw_bar & diagnostics_hud"
                            .into(),
                    );
                }
                Some(_) => {}
            }
        }

        // R2.15 & R2.16: Chat send failure must restore draft + show error, & raise_hand failure must revert button
        if super::ux_should_run("R2.15 & R2.16") {
            ran_cases += 1;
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
        // ROUND 3 UX REGRESSION TESTS (R3.1 - R3.28)
        // =========================================================================

        // R3.4: Manually typed Display Name (before pasting a URL) must NOT be clobbered when URL is pasted
        if super::ux_should_run("R3.4") {
            ran_cases += 1;
            {
                let mut m = media_u.borrow_mut();
                m.settings
                    .host_display_names
                    .insert("host-r3.example.org".into(), "Old Remembered Name".into());
            }
            url_entry_u.set_text("");
            tick().await;
            name_entry_u.set_text("Custom User Name");
            tick().await;
            url_entry_u.set_text("https://host-r3.example.org/room2");
            tick().await;
            if name_entry_u.text().as_str() != "Custom User Name" {
                failures.push(format!(
                    "R3.4: pasting URL clobbered manually typed Display Name (got {:?})",
                    name_entry_u.text()
                ));
            }
        }

        // R3.6: SaveRoomDialog must NOT enable Save button for hostless invalid URL ("standup")
        if super::ux_should_run("R3.6") {
            ran_cases += 1;
            save_dlg_name_u.set_text("Bad Room");
            save_dlg_url_u.set_text("standup");
            tick().await;
            if save_dlg_save_u.is_sensitive() {
                failures.push(
                    "R3.6: SaveRoomDialog enabled Save button for invalid hostless URL 'standup'"
                        .into(),
                );
            }
            save_dlg_url_u.set_text("");
            tick().await;
        }

        // R3.9: zoom-pill must NOT collide with fullscreen_overlay_btn at top-right (End, Start, margin_end < 54)
        if super::ux_should_run("R3.9") {
            ran_cases += 1;
            {
                let mut m = media_u.borrow_mut();
                m.rdp_active = true;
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
            fn find_zoom_pill(w: &gtk4::Widget) -> Option<gtk4::Widget> {
                if w.has_css_class("zoom-pill") {
                    return Some(w.clone());
                }
                let mut c = w.first_child();
                while let Some(child) = c {
                    if let Some(found) = find_zoom_pill(&child) {
                        return Some(found);
                    }
                    c = child.next_sibling();
                }
                None
            }
            if let Some(zp) = find_zoom_pill(stage_u.upcast_ref())
                && zp.halign() == gtk4::Align::End
                && zp.valign() == gtk4::Align::Start
                && zp.margin_end() < 54
            {
                failures.push(format!(
                    "R3.9: zoom-pill collides with top-right fullscreen_overlay_btn (margin_end={})",
                    zp.margin_end()
                ));
            }
        }

        // R3.10: diagnostics_hud must NOT share exact top-left (Start, Start, margin_top<=48) with whiteboard_draw_bar
        if super::ux_should_run("R3.10") {
            ran_cases += 1;
            if diag_hud_u.halign() == wb_draw_bar_u.halign()
                && diag_hud_u.valign() == wb_draw_bar_u.valign()
                && (diag_hud_u.margin_top() - wb_draw_bar_u.margin_top()).abs() < 40
            {
                failures.push(format!(
                    "R3.10: diagnostics_hud overlaps whiteboard_draw_bar at top-left (diag_top={}, wb_top={})",
                    diag_hud_u.margin_top(),
                    wb_draw_bar_u.margin_top()
                ));
            }
        }

        // R3.12: hide_whiteboard closes popout & PresentationCleared resets popout_screen_check
        if super::ux_should_run("R3.12") {
            ran_cases += 1;
            {
                let mut m = media_u.borrow_mut();
                m.rdp_active = true;
                m.stage_is_whiteboard = true;
                m.hide_whiteboard = false;
            }
            popout_chk_u.set_active(true);
            tick().await;
            hide_wb_chk_u.set_active(true);
            tick().await;
            if media_u.borrow().popout_window.is_some() {
                failures.push(
                    "R3.12a: checking hide_whiteboard left popped-out Whiteboard window open"
                        .into(),
                );
            }
            hide_wb_chk_u.set_active(false);
            tick().await;
            let _ = ui_tx_u
                .send(UiMsg::Conference(ConferenceEvent::PresentationCleared))
                .await;
            tick().await;
            tick().await;
            if popout_chk_u.is_active() || media_u.borrow().screen_popped_out {
                failures.push(format!(
                    "R3.12b: PresentationCleared left popout_screen_check stuck active (chk={}, state={})",
                    popout_chk_u.is_active(),
                    media_u.borrow().screen_popped_out
                ));
            }
        }

        // R3.13: Entering fullscreen with sidebar open must sync show_sidebar_check=false so 1 click re-opens Chat
        if super::ux_should_run("R3.13") {
            ran_cases += 1;
            show_sidebar_u.set_active(true);
            tick().await;
            fullscreen_chk_u.set_active(true);
            tick().await;
            if show_sidebar_u.is_active() {
                failures.push(
                    "R3.13a: entering fullscreen hid sidebar but left show_sidebar_check active"
                        .into(),
                );
            }
            sidebar_dock_u.emit_clicked();
            tick().await;
            if !sidebar_u.is_visible() {
                failures.push(
                    "R3.13b: first Chat dock click in fullscreen failed to open sidebar".into(),
                );
            }
            fullscreen_chk_u.set_active(false);
            show_sidebar_u.set_active(false);
            tick().await;
        }

        // R3.14: 1-on-1 DM recipient leaving must keep DEPARTED_RECIPIENT_SENTINEL, NOT silently switch to Public
        if super::ux_should_run("R3.14") {
            ran_cases += 1;
            leave_btn_u.emit_clicked();
            tick().await;
            let _ = ui_tx_u
                .send(UiMsg::Conference(ConferenceEvent::ParticipantJoined(
                    conflux_core::ConferenceParticipant {
                        id: "dm-alice".into(),
                        display_name: "DM Alice".into(),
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
            chat_dd_u.set_selected(1); // Select DM Alice
            tick().await;
            let _ = ui_tx_u
                .send(UiMsg::Conference(ConferenceEvent::ParticipantLeft {
                    id: "dm-alice".into(),
                }))
                .await;
            tick().await;
            let sel_idx = chat_dd_u.selected() as usize;
            let sel_id = chat_recips_u
                .borrow()
                .get(sel_idx)
                .and_then(|(id, _)| id.clone());
            if sel_id.as_deref() != Some(DEPARTED_RECIPIENT_SENTINEL) {
                failures.push(format!(
                    "R3.14: 1-on-1 ParticipantLeft silently reverted DM recipient to {sel_id:?} instead of DEPARTED sentinel"
                ));
            }
        }

        // R3.15: Polls unread badge ('Polls •') must survive switching to People tab
        if super::ux_should_run("R3.15") {
            ran_cases += 1;
            show_sidebar_u.set_active(false);
            tick().await;
            let live_poll = conflux_core::ConferencePoll {
                id: "poll-r3".into(),
                question: "Lunch?".into(),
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
                    live_poll,
                ))))
                .await;
            tick().await;
            tick().await;
            people_dock_u.emit_clicked();
            tick().await;
            if !polls_dock_u.has_css_class("dock-btn-unread") {
                failures.push(
                    "R3.15: switching to People tab erased unread Polls badge before user opened Polls"
                        .into(),
                );
            }
            show_sidebar_u.set_active(false);
            tick().await;
        }

        // R3.17a: cleanup_session_on_exit (ConferenceState::Left) must clear unsent chat_buffer draft
        if super::ux_should_run("R3.17a") {
            ran_cases += 1;
            stack_u.set_visible_child_name("meeting");
            tick().await;
            chat_buf_u.set_text("Secret draft from Meeting 1");
            let _ = ui_tx_u
                .send(UiMsg::Conference(ConferenceEvent::StateChanged(
                    ConferenceState::Left,
                )))
                .await;
            tick().await;
            tick().await;
            let leftover = chat_buf_u
                .text(&chat_buf_u.start_iter(), &chat_buf_u.end_iter(), false)
                .to_string();
            if !leftover.is_empty() {
                failures.push(format!(
                    "R3.17a: ConferenceState::Left leaked unsent chat_buffer draft {leftover:?} into next meeting"
                ));
            }
        }

        // R3.17b: ReturnToMainRoom must preserve connected_since so call duration timer does not freeze
        if super::ux_should_run("R3.17b") {
            ran_cases += 1;
            media_u.borrow_mut().connected_since = Some(std::time::Instant::now());
            in_br_u.store(true, std::sync::atomic::Ordering::SeqCst);
            let _ = ui_tx_u.send(UiMsg::ReturnToMainRoom).await;
            tick().await;
            tick().await;
            if media_u.borrow().connected_since.is_none() {
                failures.push(
                    "R3.17b: ReturnToMainRoom cleared connected_since, freezing the header call timer"
                        .into(),
                );
            }
        }

        // R3.20-UI: ConferenceState::Denied with password/passcode reason must reveal passphrase_box
        if super::ux_should_run("R3.20-UI") {
            ran_cases += 1;
            passphrase_box_u.set_visible(false);
            let _ = ui_tx_u
                .send(UiMsg::Conference(ConferenceEvent::StateChanged(
                    ConferenceState::Denied {
                        reason: "Room password required (not-authorized)".into(),
                    },
                )))
                .await;
            tick().await;
            tick().await;
            if !passphrase_box_u.is_visible() {
                failures.push(
                    "R3.20: ConferenceState::Denied for password-protected room left passphrase_box hidden"
                        .into(),
                );
            }
        }

        // R3.22: ConferenceEvent::Error("Reconnecting...") must set is_reconnecting=true so 1s timer won't clobber 'Reconnecting…'
        if super::ux_should_run("R3.22") {
            ran_cases += 1;
            stack_u.set_visible_child_name("meeting");
            media_u.borrow_mut().is_reconnecting = false;
            let _ = ui_tx_u
                .send(UiMsg::Conference(ConferenceEvent::Error(
                    "Reconnecting after UCWA poll timeout".into(),
                )))
                .await;
            tick().await;
            tick().await;
            if !media_u.borrow().is_reconnecting {
                failures
                    .push("R3.22: ConferenceEvent::Error did not set is_reconnecting=true".into());
            }
            media_u.borrow_mut().is_reconnecting = false;
        }

        // R3.23: WebRtcMediaFailed must prevent 1s call timer from overwriting 'Media error'
        if super::ux_should_run("R3.23") {
            ran_cases += 1;
            stack_u.set_visible_child_name("meeting");
            media_u.borrow_mut().connected_since = Some(std::time::Instant::now());
            let cur_ws_gen = webrtc_start_gen_u.load(std::sync::atomic::Ordering::SeqCst);
            let _ = ui_tx_u
                .send(UiMsg::WebRtcMediaFailed {
                    start_gen: cur_ws_gen,
                })
                .await;
            tick().await;
            tick().await;
            if media_u.borrow().connected_since.is_some() {
                failures.push(
                    "R3.23: WebRtcMediaFailed left connected_since=Some, allowing 1s timer to erase 'Media error'"
                        .into(),
                );
            }
        }

        // R3.26: ParticipantLeft & ParticipantUpdated(audio_muted=true) must clear active_speaker_name
        if super::ux_should_run("R3.26") {
            ran_cases += 1;
            let _ = ui_tx_u
                .send(UiMsg::Conference(ConferenceEvent::ParticipantJoined(
                    conflux_core::ConferenceParticipant {
                        id: "spk-1".into(),
                        display_name: "Loud Speaker".into(),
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
            media_u.borrow_mut().active_speaker_name = Some("Loud Speaker".into());
            let _ = ui_tx_u
                .send(UiMsg::Conference(ConferenceEvent::ParticipantUpdated(
                    conflux_core::ConferenceParticipant {
                        id: "spk-1".into(),
                        display_name: "Loud Speaker".into(),
                        role: conflux_core::ConferenceRole::Attendee,
                        audio_muted: true,
                        video_active: false,
                        screen_sharing: false,
                        in_lobby: false,
                        hand_raised: false,
                        reaction_emoji: None,
                    },
                )))
                .await;
            tick().await;
            if media_u.borrow().active_speaker_name.is_some() {
                failures.push(
                    "R3.26a: ParticipantUpdated(audio_muted=true) left active_speaker_name stuck"
                        .into(),
                );
            }
            media_u.borrow_mut().active_speaker_name = Some("Loud Speaker".into());
            let _ = ui_tx_u
                .send(UiMsg::Conference(ConferenceEvent::ParticipantLeft {
                    id: "spk-1".into(),
                }))
                .await;
            tick().await;
            if media_u.borrow().active_speaker_name.is_some() {
                failures.push(
                    "R3.26b: ParticipantLeft left departed speaker stuck in active_speaker_name"
                        .into(),
                );
            }
        }

        // R3.27: Whitespace-padded Display Name must still match self and NOT add self to roster_participants
        if super::ux_should_run("R3.27") {
            ran_cases += 1;
            leave_btn_u.emit_clicked();
            tick().await;
            name_entry_u.set_text("  Alice Padded  ");
            tick().await;
            let _ = ui_tx_u
                .send(UiMsg::Conference(ConferenceEvent::ParticipantJoined(
                    conflux_core::ConferenceParticipant {
                        id: "self-alice".into(),
                        display_name: "Alice Padded".into(),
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
            if media_u
                .borrow()
                .roster_participants
                .iter()
                .any(|(id, _)| id == "self-alice")
            {
                failures.push(
                    "R3.27: whitespace-padded Display Name caused self to be duplicated into roster_participants"
                        .into(),
                );
            }
        }

        // R3.28a: Clicking mic_btn / cam_btn after WebRtcMediaFailed while WebRTC backend active must NOT activate local-only fallback
        if super::ux_should_run("R3.28a") {
            ran_cases += 1;
            let slot = Arc::clone(&active_backend_u);
            rt_u.block_on(async move {
                let b = default_registry()
                    .create_backend_for_url("https://meet.jit.si/conflux-r3-nomedia")
                    .expect("create Jitsi backend");
                *slot.lock().await = Some(b);
            });
            {
                let mut m = media_u.borrow_mut();
                m.webrtc_cmd_tx = None;
                m.webrtc_mic = None;
                m.webrtc_outbound_tx = None;
                m.audio = None;
                m.video = None;
                m.srtp_audio = None;
                m.srtp_video_tx = None;
            }
            mic_btn_u.emit_clicked();
            cam_btn_u.emit_clicked();
            tick().await;
            if media_u.borrow().audio.is_some() || media_u.borrow().video.is_some() {
                failures.push(
                    "R3.28a: mic_btn/cam_btn fell through to local-only AudioPipeline/VideoPipeline after WebRtcMediaFailed"
                        .into(),
                );
            }
            let slot2 = Arc::clone(&active_backend_u);
            rt_u.block_on(async move {
                *slot2.lock().await = None;
            });
            let _ = &prejoin_mic_u;
        }

        // =========================================================================
        // ROUND 4 UX REGRESSION TESTS (R4.1 - R4.19)
        // =========================================================================

        // R4.2: Denied/Failed passcode prompt must NOT display literal untranslated i18n keys
        if super::ux_should_run("R4.2") {
            ran_cases += 1;
            let _ = ui_tx_u
                .send(UiMsg::Conference(ConferenceEvent::StateChanged(
                    ConferenceState::Denied {
                        reason: "Room password required (not-authorized)".into(),
                    },
                )))
                .await;
            tick().await;
            tick().await;
            if passphrase_lbl_u.text().as_str() == "prejoin.passcode_label"
                || e2ee_hint_u.text().as_str() == "prejoin.passcode_hint"
            {
                failures.push(format!(
                    "R4.2: passcode Denied rendered raw i18n keys (lbl={:?}, hint={:?})",
                    passphrase_lbl_u.text(),
                    e2ee_hint_u.text()
                ));
            }
        }

        // R4.4: Breakout room Join button disabled on click must be re-enabled on ReturnToMainRoom
        if super::ux_should_run("R4.4") {
            ran_cases += 1;
            stack_u.set_visible_child_name("meeting");
            let _ = ui_tx_u
                .send(UiMsg::Conference(ConferenceEvent::BreakoutRoomsUpdated(
                    vec![conflux_core::BreakoutRoom {
                        id: "br-r4".into(),
                        name: "Room R4".into(),
                        sequence: 1,
                        duration_secs: 600,
                        remaining_secs: Some(600),
                        is_free_join: true,
                        join_url: Some("https://bbb.example.org/b/br-r4".into()),
                        participants: Vec::new(),
                    }],
                )))
                .await;
            tick().await;
            tick().await;
            fn find_join_button(w: &gtk4::Widget) -> Option<gtk4::Button> {
                if let Ok(b) = w.clone().downcast::<gtk4::Button>()
                    && b.label().as_deref() == Some("Join")
                {
                    return Some(b);
                }
                let mut c = w.first_child();
                while let Some(child) = c {
                    if let Some(found) = find_join_button(&child) {
                        return Some(found);
                    }
                    c = child.next_sibling();
                }
                None
            }
            if let Some(jbtn) = find_join_button(breakouts_list_u.upcast_ref()) {
                jbtn.set_sensitive(false);
                in_br_u.store(true, std::sync::atomic::Ordering::SeqCst);
                let _ = ui_tx_u.send(UiMsg::ReturnToMainRoom).await;
                tick().await;
                tick().await;
                if !jbtn.is_sensitive() {
                    failures.push(
                        "R4.4: breakout room Join button remained permanently disabled after ReturnToMainRoom"
                            .into(),
                    );
                }
            } else {
                failures.push("R4.4: breakout room Join button not found".into());
            }
        }

        // R4.5: Clicking share_btn after WebRtcMediaFailed while WebRTC backend active must NOT start SfB share
        if super::ux_should_run("R4.5") {
            ran_cases += 1;
            let slot = Arc::clone(&active_backend_u);
            rt_u.block_on(async move {
                let b = default_registry()
                    .create_backend_for_url("https://meet.jit.si/conflux-r4-noshare")
                    .expect("create Jitsi backend");
                *slot.lock().await = Some(b);
            });
            {
                let mut m = media_u.borrow_mut();
                m.webrtc_outbound_tx = None;
                m.webrtc_cmd_tx = None;
                m.screen_capture = None;
                m.screencast = None;
                m.webrtc_screen_tx = None;
                m.fake_screen_sharing = false;
            }
            share_btn_u.emit_clicked();
            tick().await;
            let leaked_share = {
                let m = media_u.borrow();
                m.fake_screen_sharing || m.screen_capture.is_some()
            };
            if leaked_share {
                failures.push(
                    "R4.5: share_btn fell through to SfB RDP share after WebRtcMediaFailed".into(),
                );
                let mut m = media_u.borrow_mut();
                m.screen_capture = None;
                m.fake_screen_sharing = false;
            }
            let slot2 = Arc::clone(&active_backend_u);
            rt_u.block_on(async move {
                *slot2.lock().await = None;
            });
        }

        // R4.6: Toggling share_screen_audio_check ON mid-WebRTC-share must send SetScreenShareActive(has_audio=true)
        if super::ux_should_run("R4.6") {
            ran_cases += 1;
            let (cmd_tx, mut cmd_rx) = tokio::sync::mpsc::channel(8);
            let (out_tx, _out_rx) = tokio::sync::mpsc::channel(8);
            share_audio_chk_u.set_active(false);
            tick().await;
            {
                let mut m = media_u.borrow_mut();
                m.webrtc_outbound_tx = Some(out_tx);
                m.webrtc_cmd_tx = Some(cmd_tx);
                m.webrtc_screen_audio_mode = conflux_core::ScreenAudioMode::DedicatedTrack;
                m.fake_screen_sharing = true;
            }
            share_audio_chk_u.set_active(true);
            tick().await;
            let mut sent_audio_true = false;
            while let Ok(cmd) = cmd_rx.try_recv() {
                if matches!(
                    cmd,
                    conflux_core::WebRtcMediaCommand::SetScreenShareActive {
                        active: true,
                        has_audio: true,
                        ..
                    }
                ) {
                    sent_audio_true = true;
                }
            }
            if !sent_audio_true {
                failures.push(
                    "R4.6: toggling share_screen_audio_check mid-share did not send SetScreenShareActive(has_audio=true)"
                        .into(),
                );
            }
            {
                let mut m = media_u.borrow_mut();
                m.webrtc_outbound_tx = None;
                m.webrtc_cmd_tx = None;
                m.fake_screen_sharing = false;
                m.stop_screen_audio();
            }
        }

        // R4.10: Receiving ParticipantJoined while in Lobby (with show_sidebar_check=true) must NOT set sidebar visible=false
        if super::ux_should_run("R4.10") {
            ran_cases += 1;
            show_sidebar_u.set_active(true);
            stack_u.set_visible_child_name("lobby");
            tick().await;
            let _ = ui_tx_u
                .send(UiMsg::Conference(ConferenceEvent::ParticipantJoined(
                    conflux_core::ConferenceParticipant {
                        id: "lobby-peer-r4".into(),
                        display_name: "Lobby Peer".into(),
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
            if !sidebar_u.property::<bool>("visible") {
                failures.push(
                    "R4.10: pre-connect ParticipantJoined in Lobby set sidebar visible=false while show_sidebar_check=true"
                        .into(),
                );
            }
            stack_u.set_visible_child_name("meeting");
            show_sidebar_u.set_active(false);
            tick().await;
        }

        // R4.13: Under jitsi_capabilities(true), poll_publish_btn must be hidden (not a dead no-op)
        if super::ux_should_run("R4.13") {
            ran_cases += 1;
            let _ = ui_tx_u
                .send(UiMsg::CapabilitiesUpdated(
                    conflux_core::jitsi_backend::jitsi_capabilities(true),
                ))
                .await;
            tick().await;
            tick().await;
            if poll_pub_btn_u.property::<bool>("visible") {
                failures.push(
                    "R4.13: poll_publish_btn remained visible under jitsi_capabilities(true)"
                        .into(),
                );
            }
        }

        // R4.18: SfB ScreenShareStarted with self name when name_entry is whitespace-padded must NOT kill local share
        if super::ux_should_run("R4.18") {
            ran_cases += 1;
            name_entry_u.set_text("  Alice SfB  ");
            {
                let mut m = media_u.borrow_mut();
                m.local_display_name = "Alice SfB".into();
                m.fake_screen_sharing = true;
            }
            let _ = ui_tx_u
                .send(UiMsg::Conference(ConferenceEvent::ScreenShareStarted {
                    presenter_id: "self-sfb".into(),
                    presenter_name: "Alice SfB".into(),
                }))
                .await;
            tick().await;
            tick().await;
            if !media_u.borrow().fake_screen_sharing {
                failures.push(
                    "R4.18: SfB ScreenShareStarted with whitespace-padded name_entry killed our own local screen share"
                        .into(),
                );
            }
            media_u.borrow_mut().fake_screen_sharing = false;
        }

        // =========================================================================
        // ROUND 5 UX REGRESSION TESTS (R5.1 - R5.7)
        // =========================================================================

        // R5.1: CapabilitiesChanged(bbb_capabilities(true)) must restore poll_publish_btn visibility
        if super::ux_should_run("R5.1") {
            ran_cases += 1;
            let _ = ui_tx_u
                .send(UiMsg::CapabilitiesUpdated(
                    conflux_core::bbb_backend::bbb_capabilities(false),
                ))
                .await;
            tick().await;
            let _ = ui_tx_u
                .send(UiMsg::Conference(ConferenceEvent::CapabilitiesChanged(
                    conflux_core::bbb_backend::bbb_capabilities(true),
                )))
                .await;
            tick().await;
            tick().await;
            if !poll_pub_btn_u.property::<bool>("visible") {
                failures.push(
                    "R5.1: CapabilitiesChanged(bbb_capabilities(true)) left poll_publish_btn hidden"
                        .into(),
                );
            }
        }

        // R5.3: SfB MeetingEvent::ChatReceived while in Lobby with show_sidebar_check=true must NOT hide sidebar
        if super::ux_should_run("R5.3") {
            ran_cases += 1;
            show_sidebar_u.set_active(true);
            stack_u.set_visible_child_name("lobby");
            tick().await;
            let _ = ui_tx_u
                .send(UiMsg::Conference(ConferenceEvent::ChatReceived(
                    conflux_core::ConferenceChatMessage {
                        id: "msg-r5".into(),
                        sender_id: "sip:bob@contoso.com".into(),
                        sender_name: "Bob SfB".into(),
                        text: "Hello from lobby".into(),
                        timestamp: chrono::Utc::now(),
                        is_self: false,
                        recipient_id: None,
                        recipient_name: None,
                    },
                )))
                .await;
            tick().await;
            tick().await;
            if !sidebar_u.property::<bool>("visible") {
                failures.push(
                    "R5.3: SfB MeetingEvent::ChatReceived in Lobby hid sidebar while show_sidebar_check=true"
                        .into(),
                );
            }
            stack_u.set_visible_child_name("meeting");
            show_sidebar_u.set_active(false);
            tick().await;
        }

        // R5.6: SwitchToBreakoutRoom must clear stale Poll UI & re-enable prior breakout Join buttons
        if super::ux_should_run("R5.6") {
            ran_cases += 1;
            let live_poll = conflux_core::ConferencePoll {
                id: "poll-r5".into(),
                question: "Main room poll".into(),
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
                    live_poll,
                ))))
                .await;
            tick().await;
            let _ = ui_tx_u
                .send(UiMsg::Conference(ConferenceEvent::BreakoutRoomsUpdated(
                    vec![conflux_core::BreakoutRoom {
                        id: "br-r5-1".into(),
                        name: "Room 1".into(),
                        sequence: 1,
                        duration_secs: 600,
                        remaining_secs: Some(600),
                        is_free_join: true,
                        join_url: Some("https://bbb.example.org/b/br-r5-1".into()),
                        participants: Vec::new(),
                    }],
                )))
                .await;
            tick().await;
            fn find_first_btn(w: &gtk4::Widget) -> Option<gtk4::Button> {
                if let Ok(b) = w.clone().downcast::<gtk4::Button>() {
                    return Some(b);
                }
                let mut c = w.first_child();
                while let Some(child) = c {
                    if let Some(found) = find_first_btn(&child) {
                        return Some(found);
                    }
                    c = child.next_sibling();
                }
                None
            }
            let br_btn = find_first_btn(breakouts_list_u.upcast_ref());
            if let Some(ref b) = br_btn {
                b.set_sensitive(false);
            }
            let hold = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
            let port = hold.local_addr().unwrap().port();
            let _ = ui_tx_u
                .send(UiMsg::SwitchToBreakoutRoom {
                    room_name: "Room 2".into(),
                    join_url: format!("http://127.0.0.1:{port}/b/br-r5-2"),
                })
                .await;
            tick().await;
            if poll_pub_btn_u.is_sensitive()
                || poll_cancel_btn_u.is_sensitive()
                || media_u.borrow().has_unread_poll
            {
                failures.push(format!(
                    "R5.6b: SwitchToBreakoutRoom leaked stale Poll UI (pub={}, end={}, unread={})",
                    poll_pub_btn_u.is_sensitive(),
                    poll_cancel_btn_u.is_sensitive(),
                    media_u.borrow().has_unread_poll
                ));
            }
            if br_btn.as_ref().is_some_and(|b| !b.is_sensitive()) {
                failures.push(
                    "R5.6a: SwitchToBreakoutRoom left previous breakout room Join button permanently disabled"
                        .into(),
                );
            }
            drop(hold);
            let _ = ui_tx_u.send(UiMsg::ReturnToMainRoom).await;
            tick().await;
            in_br_u.store(false, std::sync::atomic::Ordering::SeqCst);
        }

        // R5.5: CMS SessionEnded Error("Disconnected by Cisco Meeting Server: removedByHost") + Left must show reason in join_status
        if super::ux_should_run("R5.5") {
            ran_cases += 1;
            stack_u.set_visible_child_name("meeting");
            tick().await;
            let _ = ui_tx_u
                .send(UiMsg::Conference(ConferenceEvent::Error(
                    "Disconnected by Cisco Meeting Server: removedByHost".into(),
                )))
                .await;
            let _ = ui_tx_u
                .send(UiMsg::Conference(ConferenceEvent::StateChanged(
                    ConferenceState::Left,
                )))
                .await;
            tick().await;
            tick().await;
            if !join_status_u.is_visible() || !join_status_u.text().contains("removedByHost") {
                failures.push(format!(
                    "R5.5: ConferenceState::Left wiped prior CMS disconnect reason (vis={}, text={:?})",
                    join_status_u.is_visible(),
                    join_status_u.text()
                ));
            }
        }

        // =========================================================================
        // ROUND 6 UX REGRESSION TESTS (R6.1 - R6.4)
        // =========================================================================

        // R6.1: SwitchToBreakoutRoom & ReturnToMainRoom must preserve connected_since & breakout_timers
        if super::ux_should_run("R6.1") {
            ran_cases += 1;
            stack_u.set_visible_child_name("meeting");
            tick().await;
            let long_ago = std::time::Instant::now()
                .checked_sub(std::time::Duration::from_secs(90))
                .unwrap_or_else(std::time::Instant::now);
            media_u.borrow_mut().connected_since = Some(long_ago);
            let _ = ui_tx_u
                .send(UiMsg::Conference(ConferenceEvent::BreakoutRoomsUpdated(
                    vec![
                        conflux_core::BreakoutRoom {
                            id: "br-r6-1".into(),
                            name: "Room 1".into(),
                            sequence: 1,
                            duration_secs: 600,
                            remaining_secs: Some(600),
                            is_free_join: true,
                            join_url: Some("https://bbb.example.org/b/br-r6-1".into()),
                            participants: Vec::new(),
                        },
                        conflux_core::BreakoutRoom {
                            id: "br-r6-2".into(),
                            name: "Room 2".into(),
                            sequence: 2,
                            duration_secs: 600,
                            remaining_secs: Some(600),
                            is_free_join: true,
                            join_url: Some("https://bbb.example.org/b/br-r6-2".into()),
                            participants: Vec::new(),
                        },
                    ],
                )))
                .await;
            tick().await;
            let hold = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
            let port = hold.local_addr().unwrap().port();
            let _ = ui_tx_u
                .send(UiMsg::SwitchToBreakoutRoom {
                    room_name: "Room 1".into(),
                    join_url: format!("http://127.0.0.1:{port}/b/br-r6-1"),
                })
                .await;
            tick().await;
            {
                let m = media_u.borrow();
                if m.connected_since.is_none_or(|t| t.elapsed().as_secs() < 80) {
                    failures.push(format!(
                        "R6.1a: SwitchToBreakoutRoom wiped/reset connected_since ({:?})",
                        m.connected_since.map(|t| t.elapsed().as_secs())
                    ));
                }
                if m.breakout_timers.len() != 2 {
                    failures.push(format!(
                        "R6.1b: SwitchToBreakoutRoom cleared breakout_timers (len={})",
                        m.breakout_timers.len()
                    ));
                }
            }
            let _ = ui_tx_u.send(UiMsg::ReturnToMainRoom).await;
            tick().await;
            {
                let m = media_u.borrow();
                if m.connected_since.is_none_or(|t| t.elapsed().as_secs() < 80) {
                    failures.push(format!(
                        "R6.1c: ReturnToMainRoom lost connected_since ({:?})",
                        m.connected_since.map(|t| t.elapsed().as_secs())
                    ));
                }
                if m.breakout_timers.len() != 2 {
                    failures.push(format!(
                        "R6.1d: ReturnToMainRoom cleared breakout_timers (len={})",
                        m.breakout_timers.len()
                    ));
                }
            }
            // Joining Room 2 after returning must still populate breakout_active_deadline
            let _ = ui_tx_u
                .send(UiMsg::SwitchToBreakoutRoom {
                    room_name: "Room 2".into(),
                    join_url: format!("http://127.0.0.1:{port}/b/br-r6-2"),
                })
                .await;
            tick().await;
            if media_u.borrow().breakout_active_deadline.is_none() {
                failures.push(
                    "R6.1e: Joining second breakout room lost breakout_active_deadline".into(),
                );
            }
            drop(hold);
            let _ = ui_tx_u.send(UiMsg::ReturnToMainRoom).await;
            tick().await;
            in_br_u.store(false, std::sync::atomic::Ordering::SeqCst);
        }

        // R6.2: Breakout room connection failure must show error toast instead of silent snap-back
        if super::ux_should_run("R6.2") {
            ran_cases += 1;
            toast_u.set_text("");
            toast_u.set_visible(false);
            let _ = ui_tx_u
                .send(UiMsg::SwitchToBreakoutRoom {
                    room_name: "Broken Room".into(),
                    join_url: "not-a-valid-protocol://broken.invalid/room".into(),
                })
                .await;
            for _ in 0..8 {
                tick().await;
            }
            if !toast_u.is_visible() || toast_u.text().trim().is_empty() {
                failures.push(format!(
                    "R6.2: Breakout room failure silently snapped back without toast (vis={}, text={:?})",
                    toast_u.is_visible(),
                    toast_u.text()
                ));
            }
            in_br_u.store(false, std::sync::atomic::Ordering::SeqCst);
        }

        // R6.3: Connection & Call Stats popover must report active WebRTC screen share
        if super::ux_should_run("R6.3") {
            ran_cases += 1;
            stack_u.set_visible_child_name("meeting");
            media_u.borrow_mut().rdp_active = false;
            media_u.borrow_mut().screen_capture = None;
            media_u.borrow_mut().fake_screen_sharing = true;
            stats_popover_u.popup();
            glib::timeout_future(std::time::Duration::from_millis(1200)).await;
            let stats_txt = stats_screen_u.text().to_string();
            stats_popover_u.popdown();
            media_u.borrow_mut().fake_screen_sharing = false;
            if !stats_txt.contains("Sharing your screen") {
                failures.push(format!(
                    "R6.3: Connection & Call Stats reported {:?} while WebRTC screen share was active",
                    stats_txt
                ));
            }
        }

        // R6.4: PollUpdated(None), SwitchToBreakoutRoom, ReturnToMainRoom must preserve Polls dock active highlight when Polls tab is open
        if super::ux_should_run("R6.4") {
            ran_cases += 1;
            stack_u.set_visible_child_name("meeting");
            show_sidebar_u.set_active(true);
            sidebar_u.set_visible(true);
            sidebar_stack_u.set_visible_child_name("polls");
            set_dock_btn_state(
                &polls_dock_u,
                "view-list-symbolic",
                &tr("dock.polls"),
                DockStyle::Active,
            );
            tick().await;
            let _ = ui_tx_u
                .send(UiMsg::Conference(ConferenceEvent::PollUpdated(None)))
                .await;
            tick().await;
            if !polls_dock_u.has_css_class("dock-btn-active") {
                failures.push(
                    "R6.4a: PollUpdated(None) stripped dock-btn-active from Polls dock while Polls tab was open"
                        .into(),
                );
            }
            set_dock_btn_state(
                &polls_dock_u,
                "view-list-symbolic",
                &tr("dock.polls"),
                DockStyle::Active,
            );
            let hold = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
            let port = hold.local_addr().unwrap().port();
            let _ = ui_tx_u
                .send(UiMsg::SwitchToBreakoutRoom {
                    room_name: "Room Polls".into(),
                    join_url: format!("http://127.0.0.1:{port}/b/br-r6-polls"),
                })
                .await;
            tick().await;
            if !polls_dock_u.has_css_class("dock-btn-active") {
                failures.push(
                    "R6.4b: SwitchToBreakoutRoom stripped dock-btn-active from Polls dock while Polls tab was open"
                        .into(),
                );
            }
            set_dock_btn_state(
                &polls_dock_u,
                "view-list-symbolic",
                &tr("dock.polls"),
                DockStyle::Active,
            );
            let _ = ui_tx_u.send(UiMsg::ReturnToMainRoom).await;
            tick().await;
            if !polls_dock_u.has_css_class("dock-btn-active") {
                failures.push(
                    "R6.4c: ReturnToMainRoom stripped dock-btn-active from Polls dock while Polls tab was open"
                        .into(),
                );
            }
            drop(hold);
            in_br_u.store(false, std::sync::atomic::Ordering::SeqCst);
            show_sidebar_u.set_active(false);
            tick().await;
        }

        // =========================================================================
        // ROUND 7 UX REGRESSION TESTS (R7.1, R7.2, R7.3, R7.5)
        // =========================================================================

        // R7.1: Connection & Call Stats popover must report inbound remote WebRTC screen share
        if super::ux_should_run("R7.1") {
            ran_cases += 1;
            stack_u.set_visible_child_name("meeting");
            {
                let mut m = media_u.borrow_mut();
                m.rdp_active = false;
                m.screen_capture = None;
                m.webrtc_screen_tx = None;
                m.fake_screen_sharing = false;
                let dummy_tex: gtk4::gdk::Paintable = gtk4::gdk::MemoryTexture::new(
                    2,
                    2,
                    gtk4::gdk::MemoryFormat::R8g8b8a8,
                    &glib::Bytes::from(&[0u8; 16]),
                    8,
                )
                .upcast();
                m.remote_tiles.push(crate::state::RemoteTileData {
                    ssrc: 9007,
                    mid: Some("TR_SC_r71".into()),
                    label: "Alice (Screen Share)".into(),
                    paintable: dummy_tex,
                });
            }
            stats_popover_u.popup();
            glib::timeout_future(std::time::Duration::from_millis(1200)).await;
            let stats_txt = stats_screen_u.text().to_string();
            stats_popover_u.popdown();
            media_u.borrow_mut().remote_tiles.retain(|t| t.ssrc != 9007);
            if stats_txt == "Screen Share: Inactive" || !stats_txt.contains("Alice (Screen Share)")
            {
                failures.push(format!(
                    "R7.1: Connection & Call Stats reported {:?} while viewing remote WebRTC screen share",
                    stats_txt
                ));
            }
        }

        // R7.2: ConferenceEvent::ScreenShareStopped must remove "{name} (Screen Share)" tiles and prune pinned_ssrcs
        if super::ux_should_run("R7.2") {
            ran_cases += 1;
            {
                let mut m = media_u.borrow_mut();
                let dummy_tex: gtk4::gdk::Paintable = gtk4::gdk::MemoryTexture::new(
                    2,
                    2,
                    gtk4::gdk::MemoryFormat::R8g8b8a8,
                    &glib::Bytes::from(&[0u8; 16]),
                    8,
                )
                .upcast();
                m.remote_tiles.push(crate::state::RemoteTileData {
                    ssrc: 9005,
                    mid: Some("TR_SC_r72".into()),
                    label: "Alice (Screen Share)".into(),
                    paintable: dummy_tex,
                });
                m.pinned_ssrcs.push(9005);
            }
            let _ = ui_tx_u
                .send(UiMsg::Conference(ConferenceEvent::ScreenShareStopped {
                    presenter_id: "alice-id".into(),
                }))
                .await;
            tick().await;
            tick().await;
            let m = media_u.borrow();
            if m.remote_tiles.iter().any(|t| t.ssrc == 9005) {
                failures.push(
                    "R7.2a: ScreenShareStopped left remote 'Alice (Screen Share)' tile stuck in remote_tiles"
                        .into(),
                );
            }
            if m.pinned_ssrcs.contains(&9005) {
                failures.push(
                    "R7.2b: ScreenShareStopped leaked removed screen-share SSRC 9005 in pinned_ssrcs"
                        .into(),
                );
            }
            drop(m);
            media_u.borrow_mut().remote_tiles.retain(|t| t.ssrc != 9005);
            media_u.borrow_mut().pinned_ssrcs.retain(|s| *s != 9005);
        }

        // R7.3: show_presenter_window_deferred must NOT pop up orphaned Presenter Companion when sharing already stopped
        if super::ux_should_run("R7.3") {
            ran_cases += 1;
            let pw_opt = media_u.borrow().presenter_window.clone();
            if let Some(ref pw) = pw_opt {
                pw.hide();
            }
            {
                let mut m = media_u.borrow_mut();
                m.settings.presenter_window_on_share = true;
                m.webrtc_screen_tx = None;
                m.screen_capture = None;
                m.screencast = None;
                m.fake_screen_sharing = false;
            }
            crate::presenter_window::show_presenter_window_deferred(&media_u, false);
            tick().await;
            tick().await;
            if let Some(ref pw) = pw_opt
                && pw.is_visible()
            {
                failures.push(
                    "R7.3: show_presenter_window_deferred popped up orphaned Presenter Companion when no screen share is active"
                        .into(),
                );
                pw.hide();
            }
        }

        // R7.5: Breakout moderator buttons (Create Rooms, Close All, Leave Breakout) must show ActionErrorToast on failure
        if super::ux_should_run("R7.5") {
            ran_cases += 1;
            struct FailingBreakoutCtrl;
            impl conflux_core::BreakoutController for FailingBreakoutCtrl {
                fn list_rooms<'life0, 'async_trait>(
                    &'life0 self,
                ) -> std::pin::Pin<
                    Box<
                        dyn std::future::Future<
                                Output = conflux_core::CoreResult<Vec<conflux_core::BreakoutRoom>>,
                            > + Send
                            + 'async_trait,
                    >,
                >
                where
                    'life0: 'async_trait,
                    Self: 'async_trait,
                {
                    Box::pin(async { Ok(Vec::new()) })
                }
                fn create_rooms<'life0, 'async_trait>(
                    &'life0 self,
                    _req: conflux_core::CreateBreakoutRoomsRequest,
                ) -> std::pin::Pin<
                    Box<
                        dyn std::future::Future<Output = conflux_core::CoreResult<()>>
                            + Send
                            + 'async_trait,
                    >,
                >
                where
                    'life0: 'async_trait,
                    Self: 'async_trait,
                {
                    Box::pin(async {
                        Err(conflux_core::CoreError::Protocol(
                            "moderator permission denied".into(),
                        ))
                    })
                }
                fn join_room<'life0, 'life1, 'async_trait>(
                    &'life0 self,
                    _room_id: &'life1 str,
                ) -> std::pin::Pin<
                    Box<
                        dyn std::future::Future<
                                Output = conflux_core::CoreResult<conflux_core::BreakoutJoinTarget>,
                            > + Send
                            + 'async_trait,
                    >,
                >
                where
                    'life0: 'async_trait,
                    'life1: 'async_trait,
                    Self: 'async_trait,
                {
                    Box::pin(async { Err(conflux_core::CoreError::Protocol("join denied".into())) })
                }
                fn leave_room<'life0, 'async_trait>(
                    &'life0 self,
                ) -> std::pin::Pin<
                    Box<
                        dyn std::future::Future<Output = conflux_core::CoreResult<()>>
                            + Send
                            + 'async_trait,
                    >,
                >
                where
                    'life0: 'async_trait,
                    Self: 'async_trait,
                {
                    Box::pin(async {
                        Err(conflux_core::CoreError::Protocol(
                            "leave breakout rejected".into(),
                        ))
                    })
                }
                fn close_all_rooms<'life0, 'async_trait>(
                    &'life0 self,
                ) -> std::pin::Pin<
                    Box<
                        dyn std::future::Future<Output = conflux_core::CoreResult<()>>
                            + Send
                            + 'async_trait,
                    >,
                >
                where
                    'life0: 'async_trait,
                    Self: 'async_trait,
                {
                    Box::pin(async {
                        Err(conflux_core::CoreError::Protocol(
                            "close breakout rejected".into(),
                        ))
                    })
                }
                fn extend_rooms<'life0, 'async_trait>(
                    &'life0 self,
                    _extra_minutes: u32,
                ) -> std::pin::Pin<
                    Box<
                        dyn std::future::Future<Output = conflux_core::CoreResult<()>>
                            + Send
                            + 'async_trait,
                    >,
                >
                where
                    'life0: 'async_trait,
                    Self: 'async_trait,
                {
                    Box::pin(async { Ok(()) })
                }
                fn send_broadcast_message<'life0, 'life1, 'async_trait>(
                    &'life0 self,
                    _text: &'life1 str,
                ) -> std::pin::Pin<
                    Box<
                        dyn std::future::Future<Output = conflux_core::CoreResult<()>>
                            + Send
                            + 'async_trait,
                    >,
                >
                where
                    'life0: 'async_trait,
                    'life1: 'async_trait,
                    Self: 'async_trait,
                {
                    Box::pin(async {
                        Err(conflux_core::CoreError::Protocol(
                            "broadcast rejected".into(),
                        ))
                    })
                }
            }
            *active_breakouts_u.lock().await = Some(Arc::new(FailingBreakoutCtrl));
            in_br_u.store(false, std::sync::atomic::Ordering::SeqCst);

            for (label, btn) in [
                ("R7.5a create_rooms", &breakout_create_btn_u),
                ("R7.5b close_all_rooms", &breakout_close_all_btn_u),
                ("R7.5c leave_room", &breakout_leave_btn_u),
            ] {
                toast_u.set_text("");
                toast_u.set_visible(false);
                btn.emit_clicked();
                tick().await;
                tick().await;
                if !toast_u.is_visible() || toast_u.text().trim().is_empty() {
                    failures.push(format!(
                        "{label}: failed breakout action silently swallowed error without toast (vis={}, text={:?})",
                        toast_u.is_visible(),
                        toast_u.text()
                    ));
                }
            }
            *active_breakouts_u.lock().await = None;
        }

        // =========================================================================
        // ROUND 8 UX REGRESSION TESTS (R8.2, R8.3)
        // =========================================================================

        // R8.2: Speaker & Focus layouts must spotlight active_speaker_name (and Focus must not pause active speaker's SFU viewport)
        if super::ux_should_run("R8.2") {
            ran_cases += 1;
            stack_u.set_visible_child_name("meeting");
            let dummy_tex = || -> gtk4::gdk::Paintable {
                gtk4::gdk::MemoryTexture::new(
                    2,
                    2,
                    gtk4::gdk::MemoryFormat::R8g8b8a8,
                    &glib::Bytes::from(&[0u8; 16]),
                    8,
                )
                .upcast()
            };
            {
                let mut m = media_u.borrow_mut();
                m.rdp_active = false;
                m.pinned_ssrcs.clear();
                m.remote_tiles.clear();
                m.remote_tiles.push(crate::state::RemoteTileData {
                    ssrc: 9000,
                    mid: Some("mid_alice".into()),
                    label: "Alice".into(),
                    paintable: dummy_tex(),
                });
                m.remote_tiles.push(crate::state::RemoteTileData {
                    ssrc: 9001,
                    mid: Some("mid_bob".into()),
                    label: "Bob".into(),
                    paintable: dummy_tex(),
                });
                m.layout_mode = LayoutMode::Speaker;
            }
            let _ = ui_tx_u
                .send(UiMsg::WebRtcSpeakers(vec!["Bob".into()]))
                .await;
            tick().await;
            tick().await;

            // Inspect first label inside the spotlight (first child of vbox in stage_container)
            fn first_tile_name_label(w: &gtk4::Widget) -> Option<String> {
                if let Ok(lbl) = w.clone().downcast::<gtk4::Label>()
                    && lbl.has_css_class("name-pill")
                {
                    return Some(lbl.text().to_string());
                }
                let mut c = w.first_child();
                while let Some(child) = c {
                    if let Some(found) = first_tile_name_label(&child) {
                        return Some(found);
                    }
                    c = child.next_sibling();
                }
                None
            }
            let spot_name = stage_u
                .first_child()
                .and_then(|vbox| vbox.first_child())
                .and_then(|spot| first_tile_name_label(&spot));
            if spot_name.as_deref() != Some("Bob") {
                failures.push(format!(
                    "R8.2a: Speaker layout spotlighted {:?} instead of active speaker \"Bob\"",
                    spot_name
                ));
            }

            // Switch to Focus mode and capture SetRemoteVideoViewport commands
            let (vp_tx, mut vp_rx) =
                tokio::sync::mpsc::channel::<conflux_core::WebRtcMediaCommand>(16);
            {
                let mut m = media_u.borrow_mut();
                m.layout_mode = LayoutMode::Focus;
                m.last_viewport_reports.clear();
                m.webrtc_cmd_tx = Some(vp_tx);
                if let Some(ref pw) = m.presenter_window {
                    pw.hide();
                }
            }
            crate::stage::rebuild_stage(
                &stage_u,
                &video_pic_u,
                &local_prev_u,
                &media_u,
                &layout_btn_u,
            );
            let mut bob_vp: Option<(bool, u32)> = None;
            let mut alice_vp: Option<(bool, u32)> = None;
            while let Ok(cmd) = vp_rx.try_recv() {
                if let conflux_core::WebRtcMediaCommand::SetRemoteVideoViewport {
                    mid,
                    visible,
                    priority,
                    ..
                } = cmd
                {
                    if mid == "mid_bob" {
                        bob_vp = Some((visible, priority));
                    } else if mid == "mid_alice" {
                        alice_vp = Some((visible, priority));
                    }
                }
            }
            if bob_vp != Some((true, 1)) || alice_vp != Some((false, 0)) {
                failures.push(format!(
                    "R8.2b: Focus layout sent wrong SFU viewports for active speaker Bob (bob={bob_vp:?}, alice={alice_vp:?})"
                ));
            }
            {
                let mut m = media_u.borrow_mut();
                m.webrtc_cmd_tx = None;
                m.remote_tiles.clear();
                m.active_speaker_name = None;
                m.layout_mode = LayoutMode::Gallery;
            }
        }

        // R8.3: Failed emoji reaction must show ActionErrorToast instead of silently swallowing error
        if super::ux_should_run("R8.3") {
            ran_cases += 1;
            let slot = Arc::clone(&active_backend_u);
            rt_u.block_on(async move {
                let disconnected_jitsi = default_registry()
                    .create_backend_for_url("https://meet.jit.si/r83-reaction-fail")
                    .unwrap();
                *slot.lock().await = Some(disconnected_jitsi);
            });
            toast_u.set_text("");
            toast_u.set_visible(false);
            fn find_first_btn_r83(w: &gtk4::Widget) -> Option<gtk4::Button> {
                if let Ok(b) = w.clone().downcast::<gtk4::Button>() {
                    return Some(b);
                }
                let mut c = w.first_child();
                while let Some(child) = c {
                    if let Some(found) = find_first_btn_r83(&child) {
                        return Some(found);
                    }
                    c = child.next_sibling();
                }
                None
            }
            if let Some(pop) = reactions_btn_u.popover()
                && let Some(btn) = find_first_btn_r83(pop.upcast_ref())
            {
                btn.emit_clicked();
            }
            tick().await;
            tick().await;
            if !toast_u.is_visible() || toast_u.text().trim().is_empty() {
                failures.push(format!(
                    "R8.3: Failed emoji reaction silently swallowed error without toast (vis={}, text={:?})",
                    toast_u.is_visible(),
                    toast_u.text()
                ));
            }
            let slot2 = Arc::clone(&active_backend_u);
            rt_u.block_on(async move {
                *slot2.lock().await = None;
            });
        }

        // =========================================================================
        // ROUND 9 UX REGRESSION TESTS (R9.1, R9.2, R9.3)
        // =========================================================================

        // R9.1: UiMsg::WebRtcSpeakers(["PA_self", "PA_bob"]) must NOT drop active remote speaker when self also speaks
        if super::ux_should_run("R9.1") {
            ran_cases += 1;
            stack_u.set_visible_child_name("meeting");
            let dummy_tex = || -> gtk4::gdk::Paintable {
                gtk4::gdk::MemoryTexture::new(
                    2,
                    2,
                    gtk4::gdk::MemoryFormat::R8g8b8a8,
                    &glib::Bytes::from(&[0u8; 16]),
                    8,
                )
                .upcast()
            };
            let (vp_tx, mut vp_rx) =
                tokio::sync::mpsc::channel::<conflux_core::WebRtcMediaCommand>(16);
            {
                let mut m = media_u.borrow_mut();
                m.rdp_active = false;
                m.pinned_ssrcs.clear();
                m.roster_participants = vec![
                    ("PA_alice".into(), "Alice".into()),
                    ("PA_bob".into(), "Bob".into()),
                ];
                m.remote_tiles = vec![
                    crate::state::RemoteTileData {
                        ssrc: 9000,
                        mid: Some("mid_alice".into()),
                        label: "Alice".into(),
                        paintable: dummy_tex(),
                    },
                    crate::state::RemoteTileData {
                        ssrc: 9001,
                        mid: Some("mid_bob".into()),
                        label: "Bob".into(),
                        paintable: dummy_tex(),
                    },
                ];
                m.active_speaker_name = None;
                m.layout_mode = LayoutMode::Focus;
                m.last_viewport_reports.clear();
                m.webrtc_cmd_tx = Some(vp_tx);
                if let Some(ref pw) = m.presenter_window {
                    pw.hide();
                }
            }
            let _ = ui_tx_u
                .send(UiMsg::WebRtcSpeakers(vec![
                    "PA_self".into(),
                    "PA_bob".into(),
                ]))
                .await;
            tick().await;
            tick().await;
            let active_spk = media_u.borrow().active_speaker_name.clone();
            let mut bob_vp: Option<(bool, u32)> = None;
            while let Ok(cmd) = vp_rx.try_recv() {
                if let conflux_core::WebRtcMediaCommand::SetRemoteVideoViewport {
                    mid,
                    visible,
                    priority,
                    ..
                } = cmd
                    && mid == "mid_bob"
                {
                    bob_vp = Some((visible, priority));
                }
            }
            if active_spk.as_deref() != Some("Bob") || bob_vp != Some((true, 1)) {
                failures.push(format!(
                    "R9.1: WebRtcSpeakers([PA_self, PA_bob]) dropped remote active speaker (active={active_spk:?}, bob_vp={bob_vp:?})"
                ));
            }
            {
                let mut m = media_u.borrow_mut();
                m.webrtc_cmd_tx = None;
                m.remote_tiles.clear();
                m.roster_participants.clear();
                m.active_speaker_name = None;
                m.layout_mode = LayoutMode::Gallery;
            }
        }

        // R9.2: PresenterWindow::refresh must promote active_speaker_name for audio-only attendees & match case-insensitively
        if super::ux_should_run("R9.2") {
            ran_cases += 1;
            let pw_opt = media_u.borrow().presenter_window.clone();
            if let Some(pw) = pw_opt {
                let dummy_tex: gtk4::gdk::Paintable = gtk4::gdk::MemoryTexture::new(
                    2,
                    2,
                    gtk4::gdk::MemoryFormat::R8g8b8a8,
                    &glib::Bytes::from(&[0u8; 16]),
                    8,
                )
                .upcast();
                // R9.2a: Audio-only Speaker Only mode must show active speaker "Bob", not silent "Alice"
                {
                    let mut m = media_u.borrow_mut();
                    m.remote_tiles.clear();
                    m.roster_participants =
                        vec![("p1".into(), "Alice".into()), ("p2".into(), "Bob".into())];
                    m.active_speaker_name = Some("Bob".into());
                }
                {
                    let m = media_u.borrow();
                    pw.set_expanded(false, &m);
                    pw.set_speaker_only(true, &m);
                }
                fn collect_labels_r92(w: &gtk4::Widget, out: &mut Vec<String>) {
                    if let Ok(lbl) = w.clone().downcast::<gtk4::Label>() {
                        let t = lbl.text().to_string();
                        if !t.is_empty() {
                            out.push(t);
                        }
                    }
                    let mut c = w.first_child();
                    while let Some(child) = c {
                        collect_labels_r92(&child, out);
                        c = child.next_sibling();
                    }
                }
                let mut labels = Vec::new();
                collect_labels_r92(pw.tiles_box().upcast_ref(), &mut labels);
                if !labels.iter().any(|l| l == "Bob") {
                    failures.push(format!(
                        "R9.2a: PresenterWindow Speaker-Only audio-only view hid active speaker 'Bob' (labels={labels:?})"
                    ));
                }

                // R9.2b: Case-insensitive roster/tile matching must not duplicate audio chip & must apply speaking class
                {
                    let mut m = media_u.borrow_mut();
                    m.roster_participants = vec![("p1".into(), "Alice".into())];
                    m.remote_tiles = vec![crate::state::RemoteTileData {
                        ssrc: 9010,
                        mid: Some("m_alice".into()),
                        label: "alice".into(),
                        paintable: dummy_tex,
                    }];
                    m.active_speaker_name = Some("Alice".into());
                }
                {
                    let m = media_u.borrow();
                    pw.set_speaker_only(false, &m);
                }
                fn has_speaking_class(w: &gtk4::Widget) -> bool {
                    if w.has_css_class("video-tile-speaking") {
                        return true;
                    }
                    let mut c = w.first_child();
                    while let Some(child) = c {
                        if has_speaking_class(&child) {
                            return true;
                        }
                        c = child.next_sibling();
                    }
                    false
                }
                if pw.tile_count() != 1 || !has_speaking_class(pw.tiles_box().upcast_ref()) {
                    failures.push(format!(
                        "R9.2b: PresenterWindow case-sensitive match duplicated tile or missed speaking ring (count={}, speaking={})",
                        pw.tile_count(),
                        has_speaking_class(pw.tiles_box().upcast_ref())
                    ));
                }
                pw.hide();
                let mut m = media_u.borrow_mut();
                m.remote_tiles.clear();
                m.roster_participants.clear();
                m.active_speaker_name = None;
            }
        }

        // R9.3: SfB MeetingState::Connected must reset Test Microphone button labels & level bars after dropping mic_monitor
        if super::ux_should_run("R9.3") {
            ran_cases += 1;
            stack_u.set_visible_child_name("lobby");
            prejoin_mic_test_u.set_label(&tr("prejoin.mic_test_stop"));
            prejoin_mic_bar_u.set_fraction(0.65);
            test_mic_btn_u.set_label(&tr("settings.stop_test"));
            mic_level_bar_u.set_fraction(0.65);
            media_u.borrow_mut().av_started = true; // avoid spawning SfB ICE gather during synthetic state check
            let _ = ui_tx_u
                .send(UiMsg::Conference(ConferenceEvent::StateChanged(
                    ConferenceState::Connected,
                )))
                .await;
            tick().await;
            tick().await;
            if test_mic_btn_u.label().as_deref() != Some(tr("settings.test_mic").as_str())
                || prejoin_mic_test_u.label().as_deref() != Some(tr("prejoin.mic_test").as_str())
                || mic_level_bar_u.fraction() > 0.01
                || prejoin_mic_bar_u.fraction() > 0.01
            {
                failures.push(format!(
                    "R9.3: SfB MeetingState::Connected left Test Microphone stuck (settings={:?}/{:.2}, prejoin={:?}/{:.2})",
                    test_mic_btn_u.label(),
                    mic_level_bar_u.fraction(),
                    prejoin_mic_test_u.label(),
                    prejoin_mic_bar_u.fraction(),
                ));
            }
            media_u.borrow_mut().av_started = false;
        }

        // =========================================================================
        // ROUND 10 UX REGRESSION TESTS (R10.2, R10.3)
        // =========================================================================

        // R10.2: Leaving while UiMsg::ReturnToMainRoom is in-flight must not leak parked main_backend or flash Media error on Green Room
        if super::ux_should_run("R10.2") {
            ran_cases += 1;
            struct SlowFailingMainBackend {
                left_called: Arc<std::sync::atomic::AtomicBool>,
                ev_tx: tokio::sync::broadcast::Sender<ConferenceEvent>,
            }
            impl conflux_core::MeetingBackend for SlowFailingMainBackend {
                fn protocol_id(&self) -> &'static str {
                    "bbb"
                }
                fn display_name(&self) -> &'static str {
                    "BigBlueButton (Test)"
                }
                fn capabilities(&self) -> conflux_core::Capabilities {
                    conflux_core::Capabilities::default()
                }
                fn subscribe(&self) -> tokio::sync::broadcast::Receiver<ConferenceEvent> {
                    self.ev_tx.subscribe()
                }
                fn probe<'life0, 'life1, 'async_trait>(
                    &'life0 self,
                    _raw_url: &'life1 str,
                ) -> std::pin::Pin<
                    Box<
                        dyn std::future::Future<
                                Output = conflux_core::CoreResult<conflux_core::BackendProbeReport>,
                            > + Send
                            + 'async_trait,
                    >,
                >
                where
                    'life0: 'async_trait,
                    'life1: 'async_trait,
                    Self: 'async_trait,
                {
                    Box::pin(async { Err(conflux_core::CoreError::Protocol("unused".into())) })
                }
                fn join<'life0, 'life1, 'life2, 'async_trait>(
                    &'life0 mut self,
                    _raw_url: &'life1 str,
                    _display_name: &'life2 str,
                ) -> std::pin::Pin<
                    Box<
                        dyn std::future::Future<Output = conflux_core::CoreResult<()>>
                            + Send
                            + 'async_trait,
                    >,
                >
                where
                    'life0: 'async_trait,
                    'life1: 'async_trait,
                    'life2: 'async_trait,
                    Self: 'async_trait,
                {
                    Box::pin(async { Ok(()) })
                }
                fn leave<'life0, 'async_trait>(
                    &'life0 mut self,
                ) -> std::pin::Pin<
                    Box<
                        dyn std::future::Future<Output = conflux_core::CoreResult<()>>
                            + Send
                            + 'async_trait,
                    >,
                >
                where
                    'life0: 'async_trait,
                    Self: 'async_trait,
                {
                    self.left_called
                        .store(true, std::sync::atomic::Ordering::SeqCst);
                    Box::pin(async { Ok(()) })
                }
                fn send_chat<'life0, 'life1, 'async_trait>(
                    &'life0 self,
                    _text: &'life1 str,
                ) -> std::pin::Pin<
                    Box<
                        dyn std::future::Future<Output = conflux_core::CoreResult<()>>
                            + Send
                            + 'async_trait,
                    >,
                >
                where
                    'life0: 'async_trait,
                    'life1: 'async_trait,
                    Self: 'async_trait,
                {
                    Box::pin(async { Ok(()) })
                }
                fn send_typing<'life0, 'async_trait>(
                    &'life0 self,
                ) -> std::pin::Pin<
                    Box<
                        dyn std::future::Future<Output = conflux_core::CoreResult<()>>
                            + Send
                            + 'async_trait,
                    >,
                >
                where
                    'life0: 'async_trait,
                    Self: 'async_trait,
                {
                    Box::pin(async { Ok(()) })
                }
                fn participants<'life0, 'async_trait>(
                    &'life0 self,
                ) -> std::pin::Pin<
                    Box<
                        dyn std::future::Future<Output = Vec<conflux_core::ConferenceParticipant>>
                            + Send
                            + 'async_trait,
                    >,
                >
                where
                    'life0: 'async_trait,
                    Self: 'async_trait,
                {
                    Box::pin(async {
                        vec![conflux_core::ConferenceParticipant {
                            id: "ghost-r10".into(),
                            display_name: "Ghost Alice".into(),
                            role: conflux_core::ConferenceRole::Attendee,
                            audio_muted: false,
                            video_active: false,
                            screen_sharing: false,
                            in_lobby: false,
                            hand_raised: false,
                            reaction_emoji: None,
                        }]
                    })
                }
                fn start_webrtc_media<'life0, 'async_trait>(
                    &'life0 self,
                ) -> std::pin::Pin<
                    Box<
                        dyn std::future::Future<
                                Output = conflux_core::CoreResult<
                                    Option<conflux_core::ConferenceMediaBridge>,
                                >,
                            > + Send
                            + 'async_trait,
                    >,
                >
                where
                    'life0: 'async_trait,
                    Self: 'async_trait,
                {
                    Box::pin(async {
                        tokio::time::sleep(std::time::Duration::from_millis(160)).await;
                        Err(conflux_core::CoreError::Media(
                            "simulated media failure".into(),
                        ))
                    })
                }
            }

            let left_called = Arc::new(std::sync::atomic::AtomicBool::new(false));
            let left_chk = Arc::clone(&left_called);
            let parked_slot = Arc::clone(&parked_main_u);
            rt_u.block_on(async move {
                let (ev_tx, _) = tokio::sync::broadcast::channel(8);
                *parked_slot.lock().await = Some(Box::new(SlowFailingMainBackend {
                    left_called: left_chk,
                    ev_tx,
                }));
            });
            stack_u.set_visible_child_name("meeting");
            in_br_u.store(true, std::sync::atomic::Ordering::SeqCst);
            let _ = ui_tx_u.send(UiMsg::ReturnToMainRoom).await;
            tick().await;
            // User clicks Leave while ReturnToMainRoom's start_webrtc_media() is still in flight
            leave_btn_u.emit_clicked();
            glib::timeout_future(std::time::Duration::from_millis(650)).await;
            tick().await;
            tick().await;

            let leaked_backend = {
                let slot = Arc::clone(&active_backend_u);
                rt_u.block_on(async move { slot.lock().await.is_some() })
            };
            let left_was_called = left_called.load(std::sync::atomic::Ordering::SeqCst);
            let leaked_roster = !media_u.borrow().roster_participants.is_empty();
            let badge_txt = status_badge_u.text().to_string();
            if leaked_backend || !left_was_called || leaked_roster || badge_txt == "Media error" {
                failures.push(format!(
                    "R10.2: Leave during in-flight ReturnToMainRoom leaked state (active_backend={leaked_backend}, left_called={left_was_called}, roster_nonempty={leaked_roster}, badge={badge_txt:?})"
                ));
            }
            let slot_clean = Arc::clone(&active_backend_u);
            rt_u.block_on(async move {
                *slot_clean.lock().await = None;
            });
        }

        // R10.3: Breakout transitions & wire_leave must reset Test Microphone button & mic_level_bar
        if super::ux_should_run("R10.3") {
            ran_cases += 1;
            // R10.3a: ReturnToMainRoom resets test_mic_btn & mic_level_bar
            stack_u.set_visible_child_name("meeting");
            test_mic_btn_u.set_label(&tr("prejoin.mic_test_stop"));
            mic_level_bar_u.set_fraction(0.65);
            in_br_u.store(true, std::sync::atomic::Ordering::SeqCst);
            let _ = ui_tx_u.send(UiMsg::ReturnToMainRoom).await;
            tick().await;
            tick().await;
            if test_mic_btn_u.label().as_deref() != Some(tr("settings.test_mic").as_str())
                || mic_level_bar_u.fraction() > 0.01
            {
                failures.push(format!(
                    "R10.3a: ReturnToMainRoom left Settings Test Microphone stuck (label={:?}, frac={:.2})",
                    test_mic_btn_u.label(),
                    mic_level_bar_u.fraction()
                ));
            }
            in_br_u.store(false, std::sync::atomic::Ordering::SeqCst);

            // R10.3b: wire_leave resets mic_level_bar to 0.0 even when unmapped
            mic_level_bar_u.set_fraction(0.65);
            leave_btn_u.emit_clicked();
            tick().await;
            if mic_level_bar_u.fraction() > 0.01 {
                failures.push(format!(
                    "R10.3b: wire_leave left Settings mic_level_bar frozen at {:.2}",
                    mic_level_bar_u.fraction()
                ));
            }
        }

        // =========================================================================
        // ROUND 11 UX REGRESSION TESTS (R11.1, R11.2)
        // =========================================================================

        // R11.1: Queued UiMsg::SwitchToBreakoutRoom arriving after Leave must NOT show breakout banner on Green Room or leak in_breakout_mode
        if super::ux_should_run("R11.1") {
            ran_cases += 1;
            leave_btn_u.emit_clicked();
            tick().await;
            let _ = ui_tx_u
                .send(UiMsg::SwitchToBreakoutRoom {
                    room_name: "Stale Breakout".into(),
                    join_url: "https://bbb.example.org/html5client/?sessionToken=stale".into(),
                })
                .await;
            tick().await;
            tick().await;
            let leaked_banner = breakout_banner_u.is_visible() || breakout_lbl_u.is_visible();
            let leaked_name = media_u.borrow().breakout_active_name.is_some();
            let leaked_in_br = in_br_u.load(std::sync::atomic::Ordering::SeqCst);
            if leaked_banner || leaked_name || leaked_in_br {
                failures.push(format!(
                    "R11.1: Stale SwitchToBreakoutRoom after Leave corrupted Green Room (banner={leaked_banner}, name={leaked_name}, in_br={leaked_in_br})"
                ));
            }
            breakout_banner_u.set_visible(false);
            media_u.borrow_mut().breakout_active_name = None;
            in_br_u.store(false, std::sync::atomic::Ordering::SeqCst);
        }

        // R11.2: Queued GalleryStreamLabeledAdded & RdpScreenFrameReady arriving after Leave must NOT pollute remote_tiles or video_picture
        if super::ux_should_run("R11.2") {
            ran_cases += 1;
            leave_btn_u.emit_clicked();
            tick().await;
            let _tile_r112 = conflux_media::WebRtcVideoDecoderTile::start("VP8").ok();
            if let Some(ref tile) = _tile_r112 {
                let _ = ui_tx_u
                    .send(UiMsg::GalleryStreamLabeledAdded {
                        stream: conflux_media::RemoteVideoStream {
                            ssrc: 9999,
                            sink: tile.sink_element().clone(),
                        },
                        mid: Some("mid_ghost".into()),
                        label: "Ghost Tile".into(),
                    })
                    .await;
            }
            let frame_slot = Arc::new(std::sync::Mutex::new(Some(conflux_media::RdpFrame {
                width: 4,
                height: 4,
                rgba: vec![255u8; 64],
            })));
            let pending_flag = Arc::new(std::sync::atomic::AtomicBool::new(true));
            let _ = ui_tx_u
                .send(UiMsg::RdpScreenFrameReady {
                    slot: frame_slot,
                    pending: pending_flag,
                })
                .await;
            tick().await;
            tick().await;
            let leaked_tile = !media_u.borrow().remote_tiles.is_empty();
            let leaked_rdp = media_u.borrow().rdp_active || video_pic_u.paintable().is_some();
            if leaked_tile || leaked_rdp {
                failures.push(format!(
                    "R11.2: Queued media frames after Leave leaked into Green Room (tiles={}, rdp={}, pic={})",
                    media_u.borrow().remote_tiles.len(),
                    media_u.borrow().rdp_active,
                    video_pic_u.paintable().is_some()
                ));
            }
            media_u.borrow_mut().remote_tiles.clear();
            media_u.borrow_mut().rdp_active = false;
            video_pic_u.set_paintable(None::<&gdk::Paintable>);
        }

        // =========================================================================
        // ROUND 12 UX REGRESSION TESTS (R12.1)
        // =========================================================================

        // R12.1: Stale UiMsg::ReturnToMainRoom arriving after Leave must NOT set webrtc_media_started or connected_since on Green Room
        if super::ux_should_run("R12.1") {
            ran_cases += 1;
            leave_btn_u.emit_clicked();
            tick().await;
            in_br_u.store(true, std::sync::atomic::Ordering::SeqCst);
            let _ = ui_tx_u.send(UiMsg::ReturnToMainRoom).await;
            tick().await;
            tick().await;
            let leaked_started = media_u.borrow().webrtc_media_started;
            let leaked_since = media_u.borrow().connected_since.is_some();
            if leaked_started || leaked_since {
                failures.push(format!(
                    "R12.1: Stale ReturnToMainRoom after Leave corrupted Green Room (webrtc_media_started={leaked_started}, connected_since={leaked_since})"
                ));
            }
            media_u.borrow_mut().webrtc_media_started = false;
            media_u.borrow_mut().connected_since = None;
            in_br_u.store(false, std::sync::atomic::Ordering::SeqCst);
        }

        // =========================================================================
        // ROUND 13 UX REGRESSION TESTS (R13.1)
        // =========================================================================

        // R13.1: Host/server LocalAudioMuted(true) before WebRtcMediaReady must NOT be reverted to live unmuted
        if super::ux_should_run("R13.1") {
            ran_cases += 1;
            stack_u.set_visible_child_name("meeting");
            {
                let mut m = media_u.borrow_mut();
                m.webrtc_mic = None;
                m.prejoin_join_muted = false;
                m.webrtc_mic_wanted_muted = false;
            }
            let _ = ui_tx_u
                .send(UiMsg::Conference(ConferenceEvent::LocalAudioMuted(true)))
                .await;
            tick().await;
            let (outbound_tx, _outbound_rx) = tokio::sync::mpsc::channel(8);
            let (_inbound_tx, inbound_rx) = tokio::sync::broadcast::channel(8);
            let (_speakers_tx, speakers_rx) = tokio::sync::broadcast::channel(8);
            let (cmd_tx, mut cmd_rx) = tokio::sync::mpsc::channel(16);
            let (_codec_tx, negotiated_video_codec) =
                tokio::sync::watch::channel(conflux_media::VideoCodec::Vp8);
            let (_rids_tx, negotiated_simulcast_rids) =
                tokio::sync::watch::channel(Vec::<String>::new());
            let bridge = conflux_core::ConferenceMediaBridge {
                outbound_tx,
                inbound_rx,
                speakers_rx,
                cmd_tx,
                keyframe_requested: Arc::new(std::sync::atomic::AtomicBool::new(false)),
                screen_keyframe_requested: Arc::new(std::sync::atomic::AtomicBool::new(false)),
                quality: Arc::new(conflux_media::AdaptiveVideoQuality::new(
                    conflux_media::AdaptiveBitrateConfig::webrtc_camera(),
                )),
                sfu_subscribed_simulcast_mask: Arc::new(std::sync::atomic::AtomicU8::new(
                    conflux_media::SIMULCAST_MASK_ALL,
                )),
                negotiated_video_codec,
                negotiated_simulcast_rids,
                screen_audio_mode: conflux_core::ScreenAudioMode::DedicatedTrack,
                e2ee: None,
            };
            let cur_ws_gen = webrtc_start_gen_u.load(std::sync::atomic::Ordering::SeqCst);
            let _ = ui_tx_u
                .send(UiMsg::WebRtcMediaReady {
                    start_gen: cur_ws_gen,
                    bridge,
                })
                .await;
            tick().await;
            tick().await;
            let mut sent_unmute = false;
            while let Ok(cmd) = cmd_rx.try_recv() {
                if matches!(cmd, conflux_core::WebRtcMediaCommand::SetMicMuted(false)) {
                    sent_unmute = true;
                }
            }
            let (wanted_muted, mic_live_unmuted) = {
                let m = media_u.borrow();
                (
                    m.webrtc_mic_wanted_muted,
                    m.webrtc_mic.as_ref().is_some_and(|w| !w.is_muted()),
                )
            };
            if !wanted_muted || mic_live_unmuted || sent_unmute {
                failures.push(format!(
                    "R13.1: WebRtcMediaReady overrode prior host mute LocalAudioMuted(true) (wanted_muted={wanted_muted}, mic_live_unmuted={mic_live_unmuted}, sent_unmute={sent_unmute})"
                ));
            }
            leave_btn_u.emit_clicked();
            tick().await;
        }

        // =========================================================================
        // ROUND 14 UX REGRESSION TESTS (R14.2)
        // =========================================================================

        // R14.2: ScreenShareStopped must stop BOTH screencast AND webrtc_screen_tx (no `||` short-circuit leak!)
        if super::ux_should_run("R14.2") {
            ran_cases += 1;
            stack_u.set_visible_child_name("meeting");
            let (out_tx, _out_rx) = tokio::sync::mpsc::channel(8);
            let vtx = conflux_media::WebRtcVideoSender::start_with_kind(
                conflux_media::VideoSource::TestPattern,
                out_tx,
                conflux_media::webrtc::WebRtcMediaKind::ScreenVideo,
                None,
                None,
                320,
                240,
                10,
            )
            .ok();
            let sc = conflux_media::ScreenCastSession::synthetic_for_test(1280, 720);
            if let (Some(vtx), Some(sc)) = (vtx, sc) {
                {
                    let mut m = media_u.borrow_mut();
                    m.screencast = Some(sc);
                    m.webrtc_screen_tx = Some(vtx);
                }
                let _ = ui_tx_u
                    .send(UiMsg::Conference(ConferenceEvent::ScreenShareStopped {
                        presenter_id: String::new(),
                    }))
                    .await;
                tick().await;
                tick().await;
                let m = media_u.borrow();
                if m.screencast.is_some() || m.webrtc_screen_tx.is_some() {
                    failures.push(format!(
                        "R14.2: ScreenShareStopped leaked live screen encoder due to || short-circuit (screencast={}, webrtc_screen_tx={})",
                        m.screencast.is_some(),
                        m.webrtc_screen_tx.is_some()
                    ));
                }
                drop(m);
                let mut m = media_u.borrow_mut();
                m.screencast = None;
                m.webrtc_screen_tx = None;
            } else {
                failures
                    .push("R14.2: failed to initialize test screencast + WebRtcVideoSender".into());
            }
        }

        // =========================================================================
        // ROUND 15 UX REGRESSION TESTS (R15.3)
        // =========================================================================

        // R15.3: E2EE header badge must appear in Meeting, hide on Meeting -> InLobby, and reappear on InLobby -> Connected
        if super::ux_should_run("R15.3") {
            ran_cases += 1;
            stack_u.set_visible_child_name("meeting");
            tick().await;
            let (outbound_tx, _outbound_rx) = tokio::sync::mpsc::channel(8);
            let (_inbound_tx, inbound_rx) = tokio::sync::broadcast::channel(8);
            let (_speakers_tx, speakers_rx) = tokio::sync::broadcast::channel(8);
            let (cmd_tx, _cmd_rx) = tokio::sync::mpsc::channel(8);
            let (_codec_tx, negotiated_video_codec) =
                tokio::sync::watch::channel(conflux_media::VideoCodec::Vp8);
            let (_rids_tx, negotiated_simulcast_rids) =
                tokio::sync::watch::channel(Vec::<String>::new());
            let cryptor = conflux_media::e2ee::FrameCryptor::from_passphrase(
                "r15-secret",
                b"conflux-test-salt",
            );
            let bridge = conflux_core::ConferenceMediaBridge {
                outbound_tx,
                inbound_rx,
                speakers_rx,
                cmd_tx,
                keyframe_requested: Arc::new(std::sync::atomic::AtomicBool::new(false)),
                screen_keyframe_requested: Arc::new(std::sync::atomic::AtomicBool::new(false)),
                quality: Arc::new(conflux_media::AdaptiveVideoQuality::new(
                    conflux_media::AdaptiveBitrateConfig::webrtc_camera(),
                )),
                sfu_subscribed_simulcast_mask: Arc::new(std::sync::atomic::AtomicU8::new(
                    conflux_media::SIMULCAST_MASK_ALL,
                )),
                negotiated_video_codec,
                negotiated_simulcast_rids,
                screen_audio_mode: conflux_core::ScreenAudioMode::DedicatedTrack,
                e2ee: Some(cryptor),
            };
            let cur_ws_gen = webrtc_start_gen_u.load(std::sync::atomic::Ordering::SeqCst);
            let _ = ui_tx_u
                .send(UiMsg::WebRtcMediaReady {
                    start_gen: cur_ws_gen,
                    bridge,
                })
                .await;
            tick().await;
            if !e2ee_badge_u.is_visible() {
                failures.push(
                    "R15.3a: WebRtcMediaReady on Meeting screen did not show E2EE badge".into(),
                );
            }
            let _ = ui_tx_u
                .send(UiMsg::Conference(ConferenceEvent::StateChanged(
                    ConferenceState::InLobby,
                )))
                .await;
            tick().await;
            if e2ee_badge_u.is_visible() {
                failures.push(
                    "R15.3b: E2EE badge leaked onto Lobby screen after Meeting -> InLobby".into(),
                );
            }
            let _ = ui_tx_u
                .send(UiMsg::Conference(ConferenceEvent::StateChanged(
                    ConferenceState::Connected,
                )))
                .await;
            tick().await;
            // Re-deliver fresh E2EE media bridge after Lobby re-admission (R19.1 tears down media in Lobby)
            let (outbound_tx2, _outbound_rx2) = tokio::sync::mpsc::channel(8);
            let (_inbound_tx2, inbound_rx2) = tokio::sync::broadcast::channel(8);
            let (_speakers_tx2, speakers_rx2) = tokio::sync::broadcast::channel(8);
            let (cmd_tx2, _cmd_rx2) = tokio::sync::mpsc::channel(8);
            let (_codec_tx2, negotiated_video_codec2) =
                tokio::sync::watch::channel(conflux_media::VideoCodec::Vp8);
            let (_rids_tx2, negotiated_simulcast_rids2) =
                tokio::sync::watch::channel(Vec::<String>::new());
            let bridge2 = conflux_core::ConferenceMediaBridge {
                outbound_tx: outbound_tx2,
                inbound_rx: inbound_rx2,
                speakers_rx: speakers_rx2,
                cmd_tx: cmd_tx2,
                keyframe_requested: Arc::new(std::sync::atomic::AtomicBool::new(false)),
                screen_keyframe_requested: Arc::new(std::sync::atomic::AtomicBool::new(false)),
                quality: Arc::new(conflux_media::AdaptiveVideoQuality::new(
                    conflux_media::AdaptiveBitrateConfig::webrtc_camera(),
                )),
                sfu_subscribed_simulcast_mask: Arc::new(std::sync::atomic::AtomicU8::new(
                    conflux_media::SIMULCAST_MASK_ALL,
                )),
                negotiated_video_codec: negotiated_video_codec2,
                negotiated_simulcast_rids: negotiated_simulcast_rids2,
                screen_audio_mode: conflux_core::ScreenAudioMode::DedicatedTrack,
                e2ee: Some(conflux_media::e2ee::FrameCryptor::from_passphrase(
                    "r15-secret",
                    b"conflux-test-salt",
                )),
            };
            let cur_ws_gen2 = webrtc_start_gen_u.load(std::sync::atomic::Ordering::SeqCst);
            let _ = ui_tx_u
                .send(UiMsg::WebRtcMediaReady {
                    start_gen: cur_ws_gen2,
                    bridge: bridge2,
                })
                .await;
            tick().await;
            if !e2ee_badge_u.is_visible() {
                failures.push(
                    "R15.3c: E2EE badge permanently disappeared after Meeting -> InLobby -> Connected"
                        .into(),
                );
            }
            leave_btn_u.emit_clicked();
            tick().await;
        }

        // =========================================================================
        // ROUND 16 UX REGRESSION TESTS (R16.3, R16.4)
        // =========================================================================

        // R16.3: Server-initiated exit (cleanup_session_on_exit) must stop settings_test_video & restore default_layout
        if super::ux_should_run("R16.3") {
            ran_cases += 1;
            stack_u.set_visible_child_name("meeting");
            {
                let mut m = media_u.borrow_mut();
                m.settings.default_layout = "speaker".to_string();
                m.layout_mode = LayoutMode::Focus;
            }
            test_vid_btn_u.emit_clicked();
            tick().await;
            let _ = ui_tx_u
                .send(UiMsg::Conference(ConferenceEvent::StateChanged(
                    ConferenceState::Failed("Removed by server".into()),
                )))
                .await;
            tick().await;
            tick().await;
            let (test_vid_still_on, layout_now) = {
                let m = media_u.borrow();
                (m.settings_test_video.is_some(), m.layout_mode)
            };
            if test_vid_still_on
                || test_vid_prev_u.is_visible()
                || test_vid_btn_u.label().as_deref() != Some(tr("settings.test_video").as_str())
            {
                failures.push(format!(
                    "R16.3a: cleanup_session_on_exit leaked settings_test_video / stale Test Video UI (active={test_vid_still_on}, vis={}, lbl={:?})",
                    test_vid_prev_u.is_visible(),
                    test_vid_btn_u.label()
                ));
            }
            if layout_now != LayoutMode::Speaker {
                failures.push(format!(
                    "R16.3b: cleanup_session_on_exit did not restore default_layout=speaker (got {layout_now:?})"
                ));
            }
            // Clean up in case RED test leaked it
            media_u.borrow_mut().settings_test_video = None;
            test_vid_prev_u.set_visible(false);
            test_vid_btn_u.set_label(&tr("settings.test_video"));
        }

        // R16.4: 1s E2EE key-mismatch timer must NOT leak e2ee_badge onto Lobby or burn toast before entering Meeting
        if super::ux_should_run("R16.4") {
            ran_cases += 1;
            stack_u.set_visible_child_name("lobby");
            tick().await;
            let cryptor = conflux_media::e2ee::FrameCryptor::from_passphrase(
                "r16-wrong-passphrase",
                b"conflux-test-salt",
            );
            for _ in 0..12 {
                let _ = cryptor.decrypt_frame(
                    conflux_media::e2ee::E2eeMediaCodec::Opus,
                    &[
                        0x01, 0x02, 0x03, 0x04, 0x05, 0x06, 0x07, 0x08, 0x09, 0x0a, 0x0b, 0x0c,
                    ],
                );
            }
            {
                let mut m = media_u.borrow_mut();
                m.webrtc_e2ee = Some(cryptor);
                m.e2ee_mismatch_warned = false;
            }
            glib::timeout_future(std::time::Duration::from_millis(1200)).await;
            let lobby_badge_vis = e2ee_badge_u.is_visible();
            let lobby_warned = media_u.borrow().e2ee_mismatch_warned;
            if lobby_badge_vis || lobby_warned {
                failures.push(format!(
                    "R16.4a: 1s E2EE mismatch timer leaked onto Lobby (badge_vis={lobby_badge_vis}, warned={lobby_warned})"
                ));
            }
            // Now enter Meeting -> mismatch badge & warned flag must fire within next 1s tick
            stack_u.set_visible_child_name("meeting");
            glib::timeout_future(std::time::Duration::from_millis(1200)).await;
            if !e2ee_badge_u.is_visible() || !media_u.borrow().e2ee_mismatch_warned {
                failures.push(format!(
                    "R16.4b: E2EE mismatch warning failed to fire after entering Meeting (badge_vis={}, warned={})",
                    e2ee_badge_u.is_visible(),
                    media_u.borrow().e2ee_mismatch_warned
                ));
            }
            leave_btn_u.emit_clicked();
            tick().await;
        }

        // R17.4: Late ConferenceState::Connecting after JoinError must NOT overwrite "Error" pill on Join screen,
        // and ConferenceState::Left on Join screen while stuck on "Connecting…" must reset header pill to "Ready".
        if super::ux_should_run("R17.4") {
            ran_cases += 1;
            stack_u.set_visible_child_name("join");
            tick().await;
            let _ = ui_tx_u
                .send(UiMsg::JoinError("Invalid passcode".into()))
                .await;
            tick().await;
            let _ = ui_tx_u
                .send(UiMsg::Conference(ConferenceEvent::StateChanged(
                    ConferenceState::Connecting,
                )))
                .await;
            tick().await;
            let pill_after_late_connecting = status_badge_u.text().to_string();
            if pill_after_late_connecting == "Connecting…" {
                failures.push(format!(
                    "R17.4a: stale ConferenceState::Connecting overwrote Error pill on Join screen (pill={pill_after_late_connecting:?})"
                ));
            }

            // Now simulate pill stuck on Connecting… when ConferenceState::Left arrives on Join screen
            status_badge_u.set_text("Connecting…");
            let _ = ui_tx_u
                .send(UiMsg::Conference(ConferenceEvent::StateChanged(
                    ConferenceState::Left,
                )))
                .await;
            tick().await;
            let pill_after_left = status_badge_u.text().to_string();
            if pill_after_left == "Connecting…" {
                failures.push(format!(
                    "R17.4b: ConferenceState::Left on Join screen left header pill stuck on Connecting… (pill={pill_after_left:?})"
                ));
            }
        }

        // R18.1: Push-to-Talk green speaking highlight (`dock-btn-speaking`) must NOT be stripped by the 200ms VAD timer while PTT is held
        if super::ux_should_run("R18.1") {
            ran_cases += 1;
            stack_u.set_visible_child_name("meeting");
            tick().await;
            media_u.borrow_mut().ptt_active = true;
            set_dock_btn_state(
                &mic_btn_u,
                "audio-input-microphone-symbolic",
                "Mic (PTT)",
                DockStyle::Speaking,
            );
            glib::timeout_future(std::time::Duration::from_millis(280)).await;
            if !mic_btn_u.has_css_class("dock-btn-speaking") {
                failures.push(
                    "R18.1: 200ms VAD timer stripped dock-btn-speaking while Push-to-Talk was held"
                        .to_string(),
                );
            }
            media_u.borrow_mut().ptt_active = false;
            set_dock_btn_state(
                &mic_btn_u,
                "microphone-disabled-symbolic",
                "Muted",
                DockStyle::Danger,
            );
        }

        // R18.2: SfB MeetingState::Resolving/Joining must NOT clobber Error pill on Join screen,
        // and MeetingState::Left on Join screen must reset "Joining..." pill back to "Ready".
        if super::ux_should_run("R18.2") {
            ran_cases += 1;
            stack_u.set_visible_child_name("join");
            tick().await;
            let _ = ui_tx_u
                .send(UiMsg::JoinError("Invalid SfB URL".into()))
                .await;
            tick().await;
            let _ = ui_tx_u
                .send(UiMsg::Conference(ConferenceEvent::StateChanged(
                    ConferenceState::Connecting,
                )))
                .await;
            tick().await;
            let sfb_pill = status_badge_u.text().to_string();
            if sfb_pill == "Resolving..." || sfb_pill == "Joining..." || sfb_pill == "Connecting…"
            {
                failures.push(format!(
                    "R18.2a: stale Connecting overwrote Error pill on Join screen (pill={sfb_pill:?})"
                ));
            }

            status_badge_u.set_text("Joining...");
            let _ = ui_tx_u
                .send(UiMsg::Conference(ConferenceEvent::StateChanged(
                    ConferenceState::Left,
                )))
                .await;
            tick().await;
            let sfb_pill_left = status_badge_u.text().to_string();
            if sfb_pill_left == "Joining..." {
                failures.push(format!(
                    "R18.2b: SfB MeetingState::Left on Join screen left header pill stuck on Joining... (pill={sfb_pill_left:?})"
                ));
            }
        }

        // R18.4: WebRtcMediaFailed and WebRtcMediaReady arriving while on Lobby must NOT clobber "In Lobby"
        // or start live mic/camera in the waiting room.
        if super::ux_should_run("R18.4") {
            ran_cases += 1;
            let _ = ui_tx_u
                .send(UiMsg::Conference(ConferenceEvent::StateChanged(
                    ConferenceState::InLobby,
                )))
                .await;
            tick().await;
            let cur_ws_gen = webrtc_start_gen_u.load(std::sync::atomic::Ordering::SeqCst);
            let _ = ui_tx_u
                .send(UiMsg::WebRtcMediaFailed {
                    start_gen: cur_ws_gen,
                })
                .await;
            tick().await;
            let lobby_pill = status_badge_u.text().to_string();
            if lobby_pill != "In Lobby" {
                failures.push(format!(
                    "R18.4a: WebRtcMediaFailed while in Lobby clobbered In Lobby pill (pill={lobby_pill:?})"
                ));
            }

            let (outbound_tx, _outbound_rx) = tokio::sync::mpsc::channel(4);
            let (_inbound_tx, inbound_rx) = tokio::sync::broadcast::channel(4);
            let (_speakers_tx, speakers_rx) = tokio::sync::broadcast::channel(4);
            let (cmd_tx, mut cmd_rx) = tokio::sync::mpsc::channel(8);
            let (_codec_tx, negotiated_video_codec) =
                tokio::sync::watch::channel(conflux_media::VideoCodec::Vp8);
            let (_sim_tx, negotiated_simulcast_rids) =
                tokio::sync::watch::channel(Vec::<String>::new());
            let bridge = conflux_core::ConferenceMediaBridge {
                outbound_tx,
                inbound_rx,
                speakers_rx,
                cmd_tx,
                keyframe_requested: Arc::new(std::sync::atomic::AtomicBool::new(false)),
                screen_keyframe_requested: Arc::new(std::sync::atomic::AtomicBool::new(false)),
                quality: Arc::new(conflux_media::AdaptiveVideoQuality::new(
                    conflux_media::AdaptiveBitrateConfig::webrtc_camera(),
                )),
                sfu_subscribed_simulcast_mask: Arc::new(std::sync::atomic::AtomicU8::new(
                    conflux_media::SIMULCAST_MASK_ALL,
                )),
                negotiated_video_codec,
                negotiated_simulcast_rids,
                screen_audio_mode: conflux_core::ScreenAudioMode::DedicatedTrack,
                e2ee: None,
            };
            let cur_ws_gen = webrtc_start_gen_u.load(std::sync::atomic::Ordering::SeqCst);
            let _ = ui_tx_u
                .send(UiMsg::WebRtcMediaReady {
                    start_gen: cur_ws_gen,
                    bridge,
                })
                .await;
            tick().await;
            tick().await;
            let started_in_lobby = media_u.borrow().webrtc_cmd_tx.is_some();
            let mut sent_close = false;
            while let Ok(cmd) = cmd_rx.try_recv() {
                if matches!(cmd, conflux_core::WebRtcMediaCommand::Close) {
                    sent_close = true;
                }
            }
            if started_in_lobby || !sent_close {
                failures.push(format!(
                    "R18.4b: WebRtcMediaReady while in Lobby started live media instead of closing/deferring (started={started_in_lobby}, closed={sent_close})"
                ));
            }
            leave_btn_u.emit_clicked();
            tick().await;
        }

        // R19.1: Entering Lobby after live WebRTC media is active (e.g. CMS Connected -> InLobby or
        // host moving participant back to lobby) must tear down live mic/camera/media, release
        // call inhibition, and re-arm webrtc_media_pending so re-admission restarts media cleanly.
        if super::ux_should_run("R19.1") {
            ran_cases += 1;
            let _ = ui_tx_u
                .send(UiMsg::Conference(ConferenceEvent::StateChanged(
                    ConferenceState::Connected,
                )))
                .await;
            tick().await;
            media_u.borrow_mut().prejoin_join_muted = false;
            let (outbound_tx, _outbound_rx) = tokio::sync::mpsc::channel(4);
            let (_inbound_tx, inbound_rx) = tokio::sync::broadcast::channel(4);
            let (_speakers_tx, speakers_rx) = tokio::sync::broadcast::channel(4);
            let (cmd_tx, mut cmd_rx) = tokio::sync::mpsc::channel(8);
            let (_codec_tx, negotiated_video_codec) =
                tokio::sync::watch::channel(conflux_media::VideoCodec::Vp8);
            let (_sim_tx, negotiated_simulcast_rids) =
                tokio::sync::watch::channel(Vec::<String>::new());
            let bridge = conflux_core::ConferenceMediaBridge {
                outbound_tx,
                inbound_rx,
                speakers_rx,
                cmd_tx,
                keyframe_requested: Arc::new(std::sync::atomic::AtomicBool::new(false)),
                screen_keyframe_requested: Arc::new(std::sync::atomic::AtomicBool::new(false)),
                quality: Arc::new(conflux_media::AdaptiveVideoQuality::new(
                    conflux_media::AdaptiveBitrateConfig::webrtc_camera(),
                )),
                sfu_subscribed_simulcast_mask: Arc::new(std::sync::atomic::AtomicU8::new(
                    conflux_media::SIMULCAST_MASK_ALL,
                )),
                negotiated_video_codec,
                negotiated_simulcast_rids,
                screen_audio_mode: conflux_core::ScreenAudioMode::DedicatedTrack,
                e2ee: None,
            };
            let cur_ws_gen = webrtc_start_gen_u.load(std::sync::atomic::Ordering::SeqCst);
            let _ = ui_tx_u
                .send(UiMsg::WebRtcMediaReady {
                    start_gen: cur_ws_gen,
                    bridge,
                })
                .await;
            tick().await;
            tick().await;

            // Now transition to InLobby while media is live
            let _ = ui_tx_u
                .send(UiMsg::Conference(ConferenceEvent::StateChanged(
                    ConferenceState::InLobby,
                )))
                .await;
            tick().await;
            tick().await;
            let mut sent_close = false;
            while let Ok(cmd) = cmd_rx.try_recv() {
                if matches!(cmd, conflux_core::WebRtcMediaCommand::Close) {
                    sent_close = true;
                }
            }
            let (mic_still_on, cmd_still_on, inhibit_still_on, started_now, pending_now) = {
                let m = media_u.borrow();
                (
                    m.webrtc_mic.is_some(),
                    m.webrtc_cmd_tx.is_some(),
                    m.inhibit_active,
                    m.webrtc_media_started,
                    m.webrtc_media_pending,
                )
            };
            if mic_still_on
                || cmd_still_on
                || !sent_close
                || inhibit_still_on
                || started_now
                || !pending_now
            {
                failures.push(format!(
                    "R19.1: ConferenceState::InLobby left live media/inhibit active in waiting room (mic={mic_still_on}, cmd={cmd_still_on}, closed={sent_close}, inhibit={inhibit_still_on}, started={started_now}, pending={pending_now})"
                ));
            }
            leave_btn_u.emit_clicked();
            tick().await;
        }

        // R19.2a: Trailing SfB MeetingEvent::Error arriving on Join screen must NOT overwrite Ready pill with "Reconnecting…"
        if super::ux_should_run("R19.2a") {
            ran_cases += 1;
            stack_u.set_visible_child_name("join");
            tick().await;
            let _ = ui_tx_u
                .send(UiMsg::Conference(ConferenceEvent::Error(
                    "Reconnecting after UCWA poll failed".into(),
                )))
                .await;
            tick().await;
            let pill_now = status_badge_u.text().to_string();
            let reconn_now = media_u.borrow().is_reconnecting;
            if pill_now == "Reconnecting…" || reconn_now {
                failures.push(format!(
                    "R19.2a: trailing SfB MeetingEvent::Error clobbered Join screen (pill={pill_now:?}, is_reconnecting={reconn_now})"
                ));
            }
        }

        // R20.1: Meeting -> InLobby -> Connected must clear coupled participant/popout/raise-hand widgets
        // (no duplicate/ghost participant rows) and SrtpAudioReady/SrtpVideoReady must be ignored on Lobby.
        if super::ux_should_run("R20.1") {
            ran_cases += 1;
            let _ = ui_tx_u
                .send(UiMsg::Conference(ConferenceEvent::StateChanged(
                    ConferenceState::Connected,
                )))
                .await;
            tick().await;
            let alice = conflux_core::ConferenceParticipant {
                id: "alice-r20".into(),
                display_name: "Alice R20".into(),
                role: conflux_core::ConferenceRole::Attendee,
                audio_muted: false,
                video_active: false,
                screen_sharing: false,
                hand_raised: false,
                in_lobby: false,
                reaction_emoji: None,
            };
            let _ = ui_tx_u
                .send(UiMsg::Conference(ConferenceEvent::ParticipantJoined(
                    alice.clone(),
                )))
                .await;
            tick().await;
            popout_chk_u.set_active(true);
            *raised_state_u.borrow_mut() = true;
            set_dock_btn_state(
                &raise_hand_u,
                "conflux-hand-symbolic",
                "Lower Hand",
                DockStyle::Active,
            );
            // Force live media flag so InLobby triggers teardown_media
            media_u.borrow_mut().webrtc_media_started = true;
            let _ = ui_tx_u
                .send(UiMsg::Conference(ConferenceEvent::StateChanged(
                    ConferenceState::InLobby,
                )))
                .await;
            tick().await;
            tick().await;
            let mut rows_in_lobby = 0usize;
            let mut c = participants_list_u.first_child();
            while let Some(child) = c {
                rows_in_lobby += 1;
                c = child.next_sibling();
            }
            if rows_in_lobby != 0 || popout_chk_u.is_active() || *raised_state_u.borrow() {
                failures.push(format!(
                    "R20.1a: ConferenceState::InLobby left stale widgets after teardown (rows={rows_in_lobby}, popout={}, raised={})",
                    popout_chk_u.is_active(),
                    *raised_state_u.borrow()
                ));
            }
            // Re-admit and verify join + leave leaves 0 ghost rows
            let _ = ui_tx_u
                .send(UiMsg::Conference(ConferenceEvent::StateChanged(
                    ConferenceState::Connected,
                )))
                .await;
            let _ = ui_tx_u
                .send(UiMsg::Conference(ConferenceEvent::ParticipantJoined(alice)))
                .await;
            tick().await;
            let _ = ui_tx_u
                .send(UiMsg::Conference(ConferenceEvent::ParticipantLeft {
                    id: "alice-r20".into(),
                }))
                .await;
            tick().await;
            let mut ghost_rows = 0usize;
            let mut c = participants_list_u.first_child();
            while let Some(child) = c {
                ghost_rows += 1;
                c = child.next_sibling();
            }
            if ghost_rows != 0 {
                failures.push(format!(
                    "R20.1b: Meeting -> InLobby -> Connected left {ghost_rows} ghost participant row(s) after ParticipantLeft"
                ));
            }

            // While on Lobby, SrtpAudioReady / SrtpVideoReady must be ignored
            let _ = ui_tx_u
                .send(UiMsg::Conference(ConferenceEvent::StateChanged(
                    ConferenceState::InLobby,
                )))
                .await;
            tick().await;
            let _ = ui_tx_u
                .send(UiMsg::SrtpAudioReady {
                    local_rx_port: 54321,
                    remote_tx_port: 54322,
                    remote_key: [0u8; 30],
                })
                .await;
            let _ = ui_tx_u
                .send(UiMsg::SrtpVideoReady {
                    local_rx_port: 54323,
                    remote_tx_port: 54324,
                    remote_key: [0u8; 30],
                    payload_type: 121,
                    video_quality: None,
                })
                .await;
            tick().await;
            let (ep_set, vport_set) = {
                let m = media_u.borrow();
                (m.audio_endpoint.is_some(), m.video_tx_port.is_some())
            };
            if ep_set || vport_set {
                failures.push(format!(
                    "R20.1c: SrtpAudioReady/SrtpVideoReady activated SRTP media while on Lobby (audio_ep={ep_set}, video_port={vport_set})"
                ));
            }
            leave_btn_u.emit_clicked();
            tick().await;
        }

        // R20.2: Stale queued WebRtcMediaReady / WebRtcMediaFailed from an older webrtc_start_gen
        // must be rejected even while staying on "meeting" (e.g. after SwitchToBreakoutRoom teardown).
        if super::ux_should_run("R20.2") {
            ran_cases += 1;
            let _ = ui_tx_u
                .send(UiMsg::Conference(ConferenceEvent::StateChanged(
                    ConferenceState::Connected,
                )))
                .await;
            tick().await;
            let old_ws_gen = webrtc_start_gen_u.load(std::sync::atomic::Ordering::SeqCst);
            let _ = ui_tx_u
                .send(UiMsg::SwitchToBreakoutRoom {
                    room_name: "Breakout R20".into(),
                    join_url: "http://127.0.0.1:9/b/br-r20".into(),
                })
                .await;
            tick().await;
            // Deliver a stale WebRtcMediaReady from old_ws_gen -> must be closed without setting webrtc_media_started
            let (outbound_tx, _outbound_rx) = tokio::sync::mpsc::channel(4);
            let (_inbound_tx, inbound_rx) = tokio::sync::broadcast::channel(4);
            let (_speakers_tx, speakers_rx) = tokio::sync::broadcast::channel(4);
            let (cmd_tx, mut cmd_rx) = tokio::sync::mpsc::channel(8);
            let (_codec_tx, negotiated_video_codec) =
                tokio::sync::watch::channel(conflux_media::VideoCodec::Vp8);
            let (_sim_tx, negotiated_simulcast_rids) =
                tokio::sync::watch::channel(Vec::<String>::new());
            let stale_bridge = conflux_core::ConferenceMediaBridge {
                outbound_tx,
                inbound_rx,
                speakers_rx,
                cmd_tx,
                keyframe_requested: Arc::new(std::sync::atomic::AtomicBool::new(false)),
                screen_keyframe_requested: Arc::new(std::sync::atomic::AtomicBool::new(false)),
                quality: Arc::new(conflux_media::AdaptiveVideoQuality::new(
                    conflux_media::AdaptiveBitrateConfig::webrtc_camera(),
                )),
                sfu_subscribed_simulcast_mask: Arc::new(std::sync::atomic::AtomicU8::new(
                    conflux_media::SIMULCAST_MASK_ALL,
                )),
                negotiated_video_codec,
                negotiated_simulcast_rids,
                screen_audio_mode: conflux_core::ScreenAudioMode::DedicatedTrack,
                e2ee: None,
            };
            let _ = ui_tx_u
                .send(UiMsg::WebRtcMediaReady {
                    start_gen: old_ws_gen,
                    bridge: stale_bridge,
                })
                .await;
            // Deliver a stale WebRtcMediaFailed from old_ws_gen -> must NOT clobber active breakout with "Media error"
            let _ = ui_tx_u
                .send(UiMsg::WebRtcMediaFailed {
                    start_gen: old_ws_gen,
                })
                .await;
            tick().await;
            let mut closed_stale = false;
            while let Ok(cmd) = cmd_rx.try_recv() {
                if matches!(cmd, conflux_core::WebRtcMediaCommand::Close) {
                    closed_stale = true;
                }
            }
            let pill_after_stale_fail = status_badge_u.text().to_string();
            let (since_after_stale_fail, cmd_tx_installed) = {
                let m = media_u.borrow();
                (m.connected_since.is_some(), m.webrtc_cmd_tx.is_some())
            };
            if !closed_stale
                || cmd_tx_installed
                || pill_after_stale_fail == "Media error"
                || !since_after_stale_fail
            {
                failures.push(format!(
                    "R20.2: stale WebRtcMediaReady/Failed clobbered active meeting/breakout (closed={closed_stale}, cmd_tx={cmd_tx_installed}, pill={pill_after_stale_fail:?}, connected_since={since_after_stale_fail})"
                ));
            }
            leave_btn_u.emit_clicked();
            tick().await;
        }

        // R20.4: Auto-hidden floating call dock (`controls_wrap`) must reappear when entering a new meeting
        if super::ux_should_run("R20.4") {
            ran_cases += 1;
            let _ = ui_tx_u
                .send(UiMsg::Conference(ConferenceEvent::StateChanged(
                    ConferenceState::Connected,
                )))
                .await;
            tick().await;
            // Simulate 4s pointer-inactivity auto-hide in Meeting #1
            controls_wrap_u.set_visible(false);
            // Exit Meeting #1 cleanly (server-ended or Ctrl+Shift+Q)
            let _ = ui_tx_u
                .send(UiMsg::Conference(ConferenceEvent::StateChanged(
                    ConferenceState::Left,
                )))
                .await;
            tick().await;
            // Enter Meeting #2 -> bottom control dock MUST be visible again!
            let _ = ui_tx_u
                .send(UiMsg::Conference(ConferenceEvent::StateChanged(
                    ConferenceState::Connected,
                )))
                .await;
            tick().await;
            if !controls_wrap_u.is_visible() {
                failures.push(
                    "R20.4: auto-hidden controls_wrap remained invisible when entering Meeting #2"
                        .to_string(),
                );
            }
            controls_wrap_u.set_visible(true);
            leave_btn_u.emit_clicked();
            tick().await;
        }

        // R21.1: PresentationUpdated arriving while on Lobby must NOT populate active_slide or show wb_draw_bar
        if super::ux_should_run("R21.1") {
            ran_cases += 1;
            let wb_caps = conflux_core::Capabilities {
                whiteboard_draw: true,
                ..Default::default()
            };
            let _ = ui_tx_u.send(UiMsg::CapabilitiesUpdated(wb_caps)).await;
            let _ = ui_tx_u
                .send(UiMsg::Conference(ConferenceEvent::StateChanged(
                    ConferenceState::InLobby,
                )))
                .await;
            tick().await;
            let slide = conflux_core::PresentationSlide {
                presentation_id: "pres-r21".into(),
                page_id: "page-r21".into(),
                page_num: 1,
                total_pages: 1,
                presentation_name: "Deck R21".into(),
                image_url: None,
                image_bytes: None,
                width: 640.0,
                height: 480.0,
                annotations: Vec::new(),
            };
            let _ = ui_tx_u
                .send(UiMsg::Conference(ConferenceEvent::PresentationUpdated(
                    slide,
                )))
                .await;
            tick().await;
            tick().await;
            let _ = ui_tx_u
                .send(UiMsg::Conference(ConferenceEvent::StateChanged(
                    ConferenceState::Connected,
                )))
                .await;
            tick().await;
            if wb_draw_bar_u.is_visible() || active_slide_u.borrow().is_some() {
                failures.push(format!(
                    "R21.1: PresentationUpdated in Lobby leaked wb_draw_bar / active_slide over blank stage (wb_vis={}, slide_some={})",
                    wb_draw_bar_u.is_visible(),
                    active_slide_u.borrow().is_some()
                ));
            }
            leave_btn_u.emit_clicked();
            tick().await;
        }

        // R21.2: SessionScoped messages already queued in ui_tx from a previous session_gen must be
        // dropped after Leave (must NOT yank user back to "meeting" or append ghost participants).
        if super::ux_should_run("R21.2") {
            ran_cases += 1;
            let stale_gen = session_gen_u.load(std::sync::atomic::Ordering::SeqCst);
            let _ = ui_tx_u
                .send(UiMsg::SessionScoped {
                    session_gen: stale_gen,
                    msg: Box::new(UiMsg::Conference(ConferenceEvent::StateChanged(
                        ConferenceState::Connected,
                    ))),
                })
                .await;
            let _ = ui_tx_u
                .send(UiMsg::SessionScoped {
                    session_gen: stale_gen,
                    msg: Box::new(UiMsg::Conference(ConferenceEvent::ParticipantJoined(
                        conflux_core::ConferenceParticipant {
                            id: "ghost-r21".into(),
                            display_name: "Ghost R21".into(),
                            role: conflux_core::ConferenceRole::Attendee,
                            audio_muted: false,
                            video_active: false,
                            screen_sharing: false,
                            hand_raised: false,
                            in_lobby: false,
                            reaction_emoji: None,
                        },
                    ))),
                })
                .await;
            // User clicks Leave BEFORE those queued events are drained (bumping session_gen)
            leave_btn_u.emit_clicked();
            tick().await;
            tick().await;
            let cur_page = stack_u.visible_child_name().map(|s| s.to_string());
            let inhibit_leaked = media_u.borrow().inhibit_active;
            let ghost_present = participants_list_u.first_child().is_some();
            if cur_page.as_deref() != Some("join") || inhibit_leaked || ghost_present {
                failures.push(format!(
                    "R21.2: stale queued SessionScoped events after Leave corrupted Join screen (page={cur_page:?}, inhibit={inhibit_leaked}, ghost={ghost_present})"
                ));
            }
            leave_btn_u.emit_clicked();
            tick().await;
        }

        // R21.4: Spending >= 4s on Join screen (with controls_wrap already visible=true) and then
        // entering Meeting must reset the dock inactivity timer so controls_wrap stays visible past 1.2s.
        if super::ux_should_run("R21.4") {
            ran_cases += 1;
            stack_u.set_visible_child_name("join");
            controls_wrap_u.set_visible(true);
            glib::timeout_future(std::time::Duration::from_millis(4150)).await;
            let _ = ui_tx_u
                .send(UiMsg::Conference(ConferenceEvent::StateChanged(
                    ConferenceState::Connected,
                )))
                .await;
            tick().await;
            glib::timeout_future(std::time::Duration::from_millis(1250)).await;
            if !controls_wrap_u.is_visible() {
                failures.push(
                    "R21.4: controls_wrap vanished within <=1.2s of entering Meeting after >=4s on Join screen"
                        .to_string(),
                );
            }
            controls_wrap_u.set_visible(true);
            leave_btn_u.emit_clicked();
            tick().await;
        }

        // R22.1: cleanup_session_on_exit (server-initiated Failed/Denied/Left) must bump session_gen
        // so trailing SessionScoped Connected/ParticipantJoined events queued behind it are dropped.
        if super::ux_should_run("R22.1") {
            ran_cases += 1;
            let _ = ui_tx_u
                .send(UiMsg::Conference(ConferenceEvent::StateChanged(
                    ConferenceState::Connected,
                )))
                .await;
            tick().await;
            let cur_gen = session_gen_u.load(std::sync::atomic::Ordering::SeqCst);
            let _ = ui_tx_u
                .send(UiMsg::SessionScoped {
                    session_gen: cur_gen,
                    msg: Box::new(UiMsg::Conference(ConferenceEvent::StateChanged(
                        ConferenceState::Failed("Kicked by host".into()),
                    ))),
                })
                .await;
            let _ = ui_tx_u
                .send(UiMsg::SessionScoped {
                    session_gen: cur_gen,
                    msg: Box::new(UiMsg::Conference(ConferenceEvent::StateChanged(
                        ConferenceState::Connected,
                    ))),
                })
                .await;
            let _ = ui_tx_u
                .send(UiMsg::SessionScoped {
                    session_gen: cur_gen,
                    msg: Box::new(UiMsg::Conference(ConferenceEvent::ParticipantJoined(
                        conflux_core::ConferenceParticipant {
                            id: "ghost-r22".into(),
                            display_name: "Ghost R22".into(),
                            role: conflux_core::ConferenceRole::Attendee,
                            audio_muted: false,
                            video_active: false,
                            screen_sharing: false,
                            hand_raised: false,
                            in_lobby: false,
                            reaction_emoji: None,
                        },
                    ))),
                })
                .await;
            tick().await;
            tick().await;
            let cur_page = stack_u.visible_child_name().map(|s| s.to_string());
            let (inhibit_leaked, roster_nonempty) = {
                let m = media_u.borrow();
                (m.inhibit_active, !m.roster_participants.is_empty())
            };
            if cur_page.as_deref() != Some("join") || inhibit_leaked || roster_nonempty {
                failures.push(format!(
                    "R22.1: server-initiated Failed did not bump session_gen, allowing trailing queued events to yank back to meeting (page={cur_page:?}, inhibit={inhibit_leaked}, roster={roster_nonempty})"
                ));
            }
            leave_btn_u.emit_clicked();
            tick().await;
        }

        // R22.2: Unscoped async callbacks (ChatSendFailed, RaiseHandFailed, RdpScreenStopped)
        // arriving after Leave (on Join screen) must NOT leak chat text, flip Raise Hand, or clobber status tooltip.
        if super::ux_should_run("R22.2") {
            ran_cases += 1;
            stack_u.set_visible_child_name("join");
            tick().await;
            let _ = ui_tx_u
                .send(UiMsg::ChatSendFailed {
                    text: "meeting-1 secret".into(),
                    error: "closed".into(),
                })
                .await;
            let _ = ui_tx_u
                .send(UiMsg::RaiseHandFailed {
                    reverted_to: true,
                    error: "closed".into(),
                })
                .await;
            let _ = ui_tx_u.send(UiMsg::RdpScreenStopped).await;
            tick().await;
            let leaked_chat = chat_buf_u
                .text(&chat_buf_u.start_iter(), &chat_buf_u.end_iter(), false)
                .to_string();
            let leaked_raise = *raised_state_u.borrow();
            let leaked_tip = status_pill_u
                .tooltip_text()
                .map(|s| s.to_string())
                .unwrap_or_default();
            if !leaked_chat.is_empty() || leaked_raise || leaked_tip == "Connected to meeting" {
                failures.push(format!(
                    "R22.2: post-Leave ChatSendFailed/RaiseHandFailed/RdpScreenStopped leaked onto Join (chat={leaked_chat:?}, raised={leaked_raise}, tip={leaked_tip:?})"
                ));
            }
            chat_buf_u.set_text("");
            *raised_state_u.borrow_mut() = false;
            leave_btn_u.emit_clicked();
            tick().await;
        }

        // R22.3: Revoking caps.screenshare mid-share must stop active local screen share & hide presenter_dock_btn
        if super::ux_should_run("R22.3") {
            ran_cases += 1;
            let ss_caps = conflux_core::Capabilities {
                screenshare: true,
                ..Default::default()
            };
            let _ = ui_tx_u
                .send(UiMsg::Conference(ConferenceEvent::StateChanged(
                    ConferenceState::Connected,
                )))
                .await;
            let _ = ui_tx_u
                .send(UiMsg::Conference(ConferenceEvent::CapabilitiesChanged(
                    ss_caps,
                )))
                .await;
            tick().await;
            share_btn_u.emit_clicked();
            tick().await;
            tick().await;
            let was_sharing = media_u.borrow().fake_screen_sharing;
            let no_ss_caps = conflux_core::Capabilities {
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
            let still_sharing = media_u.borrow().fake_screen_sharing;
            let pres_vis = presenter_dock_u.is_visible();
            if !was_sharing || still_sharing || pres_vis || share_btn_u.is_visible() {
                failures.push(format!(
                    "R22.3: revoking caps.screenshare hid share_btn while leaving local share/presenter running (was={was_sharing}, still={still_sharing}, pres_vis={pres_vis}, share_vis={})",
                    share_btn_u.is_visible()
                ));
            }
            leave_btn_u.emit_clicked();
            tick().await;
        }

        // R22.4: Permanent LiveKit media disconnect after Reconnecting must clear orange "Reconnecting…" pill
        if super::ux_should_run("R22.4") {
            ran_cases += 1;
            let _ = ui_tx_u
                .send(UiMsg::Conference(ConferenceEvent::StateChanged(
                    ConferenceState::Connected,
                )))
                .await;
            tick().await;
            let _ = ui_tx_u
                .send(UiMsg::Conference(ConferenceEvent::Error(
                    "Reconnecting LiveKit (attempt 1)…".into(),
                )))
                .await;
            tick().await;
            let _ = ui_tx_u
                .send(UiMsg::Conference(ConferenceEvent::Error(
                    "LiveKit media disconnected: server leave".into(),
                )))
                .await;
            tick().await;
            let reconn_stuck = media_u.borrow().is_reconnecting;
            let badge_after_disc = status_badge_u.text().to_string();
            if reconn_stuck || badge_after_disc == "Reconnecting…" {
                failures.push(format!(
                    "R22.4: terminal LiveKit media disconnect left header stuck on Reconnecting… (is_reconnecting={reconn_stuck}, badge={badge_after_disc:?})"
                ));
            }
            leave_btn_u.emit_clicked();
            tick().await;
        }

        // R22.5: Toggling "Hide Self-View" ON then OFF must restore local camera PiP even when using MediaState.video fallback
        if super::ux_should_run("R22.5") {
            ran_cases += 1;
            let _ = ui_tx_u
                .send(UiMsg::Conference(ConferenceEvent::StateChanged(
                    ConferenceState::Connected,
                )))
                .await;
            tick().await;
            cam_btn_u.emit_clicked();
            tick().await;
            let had_video_fallback = media_u.borrow().video.is_some();
            hide_self_chk_u.set_active(true);
            tick().await;
            hide_self_chk_u.set_active(false);
            tick().await;
            if !had_video_fallback || !local_prev_u.is_visible() {
                failures.push(format!(
                    "R22.5: toggling Hide Self-View OFF failed to restore local PiP for MediaState.video (video_some={had_video_fallback}, pip_vis={})",
                    local_prev_u.is_visible()
                ));
            }
            leave_btn_u.emit_clicked();
            tick().await;
        }

        if failures.is_empty() {
            info!(
                ran_cases,
                "[ux-regression] ALL filtered UX assertions PASSED!"
            );
            app_u.quit();
        } else {
            for f in &failures {
                error!("[ux-regression] FAILED: {f}");
            }
            std::process::exit(1);
        }
    });
}
