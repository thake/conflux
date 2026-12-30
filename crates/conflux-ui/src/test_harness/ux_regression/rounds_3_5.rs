#![allow(unused_variables, unused_imports)]
use super::*;

pub(super) async fn run_rounds_3_5(
    h: &TestHarnessHandles,
    failures: &mut Vec<String>,
    ran_cases: &mut usize,
) {
    let ui_tx_u = h.ui_tx.clone();
    let media_u = Rc::clone(&h.media);
    let stack_u = h.stack.clone();
    let leave_btn_u = h.leave_btn.clone();
    let url_entry_u = h.url_entry.clone();
    let e2ee_hint_u = h.e2ee_active_hint.clone();
    let save_dlg_name_u = h.save_room_dialog_name_entry.clone();
    let save_dlg_url_u = h.save_room_dialog_url_entry.clone();
    let save_dlg_save_u = h.save_room_dialog_save_btn.clone();
    let hide_wb_chk_u = h.hide_whiteboard_check.clone();
    let wb_draw_bar_u = h.whiteboard_draw_bar.clone();
    let chat_recips_u = Rc::clone(&h.chat_recipients);
    let poll_pub_btn_u = h.poll_publish_btn.clone();
    let poll_cancel_btn_u = h.poll_cancel_btn.clone();
    let polls_dock_u = h.polls_dock_btn.clone();
    let show_sidebar_u = h.show_sidebar_check.clone();
    let share_btn_u = h.share_btn.clone();
    let stage_u = h.stage_container.clone();
    let video_pic_u = h.video_picture.clone();
    let local_prev_u = h.local_preview_frame.clone();
    let layout_btn_u = h.layout_btn.clone();
    let in_br_u = Arc::clone(&h.in_breakout_mode);
    let active_backend_u = Arc::clone(&h.active_backend);
    let chat_buf_u = h.chat_buffer.clone();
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
    let webrtc_start_gen_u = Arc::clone(&h.webrtc_start_gen);
    let cam_btn_u = h.cam_btn.clone();
    let join_status_u = h.join_status.clone();
    let tick = || async {
        glib::timeout_future(std::time::Duration::from_millis(60)).await;
    };
    // ROUND 3 UX REGRESSION TESTS (R3.1 - R3.28)
    // =========================================================================

    // R3.4: Manually typed Display Name (before pasting a URL) must NOT be clobbered when URL is pasted
    if crate::test_harness::ux_should_run("R3.4") {
        *ran_cases += 1;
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
    if crate::test_harness::ux_should_run("R3.6") {
        *ran_cases += 1;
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
    if crate::test_harness::ux_should_run("R3.9") {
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
    if crate::test_harness::ux_should_run("R3.10") {
        *ran_cases += 1;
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
    if crate::test_harness::ux_should_run("R3.12") {
        *ran_cases += 1;
        {
            let mut m = media_u.borrow_mut();
            m.stage_content_active = true;
            m.stage_is_whiteboard = true;
            m.hide_whiteboard = false;
        }
        popout_chk_u.set_active(true);
        tick().await;
        hide_wb_chk_u.set_active(true);
        tick().await;
        if media_u.borrow().popout_window.is_some() {
            failures.push(
                "R3.12a: checking hide_whiteboard left popped-out Whiteboard window open".into(),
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
    if crate::test_harness::ux_should_run("R3.13") {
        *ran_cases += 1;
        show_sidebar_u.set_active(true);
        tick().await;
        fullscreen_chk_u.set_active(true);
        tick().await;
        if show_sidebar_u.is_active() {
            failures.push(
                "R3.13a: entering fullscreen hid sidebar but left show_sidebar_check active".into(),
            );
        }
        sidebar_dock_u.emit_clicked();
        tick().await;
        if !sidebar_u.is_visible() {
            failures
                .push("R3.13b: first Chat dock click in fullscreen failed to open sidebar".into());
        }
        fullscreen_chk_u.set_active(false);
        show_sidebar_u.set_active(false);
        tick().await;
    }

    // R3.14: 1-on-1 DM recipient leaving must keep DEPARTED_RECIPIENT_SENTINEL, NOT silently switch to Public
    if crate::test_harness::ux_should_run("R3.14") {
        *ran_cases += 1;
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
    if crate::test_harness::ux_should_run("R3.15") {
        *ran_cases += 1;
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
    if crate::test_harness::ux_should_run("R3.17a") {
        *ran_cases += 1;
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
    if crate::test_harness::ux_should_run("R3.17b") {
        *ran_cases += 1;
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
    if crate::test_harness::ux_should_run("R3.20-UI") {
        *ran_cases += 1;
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
    if crate::test_harness::ux_should_run("R3.22") {
        *ran_cases += 1;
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
            failures.push("R3.22: ConferenceEvent::Error did not set is_reconnecting=true".into());
        }
        media_u.borrow_mut().is_reconnecting = false;
    }

    // R3.23: WebRtcMediaFailed must prevent 1s call timer from overwriting 'Media error'
    if crate::test_harness::ux_should_run("R3.23") {
        *ran_cases += 1;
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
    if crate::test_harness::ux_should_run("R3.26") {
        *ran_cases += 1;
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
                "R3.26b: ParticipantLeft left departed speaker stuck in active_speaker_name".into(),
            );
        }
    }

    // R3.27: Whitespace-padded Display Name must still match self and NOT add self to roster_participants
    if crate::test_harness::ux_should_run("R3.27") {
        *ran_cases += 1;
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
    if crate::test_harness::ux_should_run("R3.28a") {
        *ran_cases += 1;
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
    if crate::test_harness::ux_should_run("R4.2") {
        *ran_cases += 1;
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
    if crate::test_harness::ux_should_run("R4.4") {
        *ran_cases += 1;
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
    if crate::test_harness::ux_should_run("R4.5") {
        *ran_cases += 1;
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
    if crate::test_harness::ux_should_run("R4.6") {
        *ran_cases += 1;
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
    if crate::test_harness::ux_should_run("R4.10") {
        *ran_cases += 1;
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
    if crate::test_harness::ux_should_run("R4.13") {
        *ran_cases += 1;
        let _ = ui_tx_u
            .send(UiMsg::CapabilitiesUpdated(
                conflux_jitsi::backend::jitsi_capabilities(true),
            ))
            .await;
        tick().await;
        tick().await;
        if poll_pub_btn_u.property::<bool>("visible") {
            failures.push(
                "R4.13: poll_publish_btn remained visible under jitsi_capabilities(true)".into(),
            );
        }
    }

    // R4.18: SfB ScreenShareStarted with self name when name_entry is whitespace-padded must NOT kill local share
    if crate::test_harness::ux_should_run("R4.18") {
        *ran_cases += 1;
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
    if crate::test_harness::ux_should_run("R5.1") {
        *ran_cases += 1;
        let _ = ui_tx_u
            .send(UiMsg::CapabilitiesUpdated(
                conflux_bbb::backend::bbb_capabilities(false),
            ))
            .await;
        tick().await;
        let _ = ui_tx_u
            .send(UiMsg::Conference(ConferenceEvent::CapabilitiesChanged(
                conflux_bbb::backend::bbb_capabilities(true),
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
    if crate::test_harness::ux_should_run("R5.3") {
        *ran_cases += 1;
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
                    timestamp: jiff::Timestamp::now(),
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
    if crate::test_harness::ux_should_run("R5.6") {
        *ran_cases += 1;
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
    if crate::test_harness::ux_should_run("R5.5") {
        *ran_cases += 1;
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
}
