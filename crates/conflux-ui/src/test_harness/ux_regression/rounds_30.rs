use super::*;

async fn tick() {
    glib::timeout_future(std::time::Duration::from_millis(35)).await;
}

fn find_entry_in_row(row: &gtk4::Widget) -> Option<gtk4::Entry> {
    if let Ok(e) = row.clone().downcast::<gtk4::Entry>() {
        return Some(e);
    }
    let mut child = row.first_child();
    while let Some(c) = child {
        if let Some(found) = find_entry_in_row(&c) {
            return Some(found);
        }
        child = c.next_sibling();
    }
    None
}

fn find_dropdown_in_row(row: &gtk4::Widget) -> Option<gtk4::DropDown> {
    if let Ok(d) = row.clone().downcast::<gtk4::DropDown>() {
        return Some(d);
    }
    let mut child = row.first_child();
    while let Some(c) = child {
        if let Some(found) = find_dropdown_in_row(&c) {
            return Some(found);
        }
        child = c.next_sibling();
    }
    None
}

#[derive(Default)]
struct RecordingBreakoutCtrl {
    created: std::sync::Mutex<Vec<conflux_core::CreateBreakoutRoomsRequest>>,
    extended: std::sync::Mutex<Vec<u32>>,
}

impl conflux_core::BreakoutController for RecordingBreakoutCtrl {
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
        req: conflux_core::CreateBreakoutRoomsRequest,
    ) -> std::pin::Pin<
        Box<dyn std::future::Future<Output = conflux_core::CoreResult<()>> + Send + 'async_trait>,
    >
    where
        'life0: 'async_trait,
        Self: 'async_trait,
    {
        self.created.lock().unwrap().push(req);
        Box::pin(async { Ok(()) })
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
        Box::pin(async { Err(conflux_core::CoreError::NotConnected) })
    }

    fn leave_room<'life0, 'async_trait>(
        &'life0 self,
    ) -> std::pin::Pin<
        Box<dyn std::future::Future<Output = conflux_core::CoreResult<()>> + Send + 'async_trait>,
    >
    where
        'life0: 'async_trait,
        Self: 'async_trait,
    {
        Box::pin(async { Ok(()) })
    }

    fn close_all_rooms<'life0, 'async_trait>(
        &'life0 self,
    ) -> std::pin::Pin<
        Box<dyn std::future::Future<Output = conflux_core::CoreResult<()>> + Send + 'async_trait>,
    >
    where
        'life0: 'async_trait,
        Self: 'async_trait,
    {
        Box::pin(async { Ok(()) })
    }

    fn extend_rooms<'life0, 'async_trait>(
        &'life0 self,
        extra_minutes: u32,
    ) -> std::pin::Pin<
        Box<dyn std::future::Future<Output = conflux_core::CoreResult<()>> + Send + 'async_trait>,
    >
    where
        'life0: 'async_trait,
        Self: 'async_trait,
    {
        self.extended.lock().unwrap().push(extra_minutes);
        Box::pin(async { Ok(()) })
    }

    fn send_broadcast_message<'life0, 'life1, 'async_trait>(
        &'life0 self,
        _message: &'life1 str,
    ) -> std::pin::Pin<
        Box<dyn std::future::Future<Output = conflux_core::CoreResult<()>> + Send + 'async_trait>,
    >
    where
        'life0: 'async_trait,
        'life1: 'async_trait,
        Self: 'async_trait,
    {
        Box::pin(async { Ok(()) })
    }
}

pub(super) async fn run_rounds_30(
    h: &TestHarnessHandles,
    failures: &mut Vec<String>,
    ran_cases: &mut usize,
) {
    let ui_tx = h.ui_tx.clone();

    // R30.1: Saved Breakout Room Templates (save custom room names + room count, change count,
    // reload saved template, verify room names appear in Assign Attendees dropdown, then delete).
    if crate::test_harness::ux_should_run("R30.1") {
        *ran_cases += 1;
        h.stack.set_visible_child_name("meeting");
        let ctrl = Arc::new(RecordingBreakoutCtrl::default());
        {
            let ctrl_trait: Arc<dyn conflux_core::BreakoutController> = ctrl.clone();
            let slot = Arc::clone(&h.active_backend);
            h.rt.block_on(async move {
                *slot.write().await = Some(Box::new(crate::test_harness::StubControllerBackend {
                    breakouts: Some(ctrl_trait),
                    polls: None,
                }));
            });
        }
        let bbb_caps = conflux_core::Capabilities {
            breakout_rooms: true,
            breakout_control: true,
            breakout_duration: true,
            breakout_free_join: true,
            breakout_broadcast: true,
            ..Default::default()
        };
        let _ = ui_tx
            .send(UiMsg::Conference(ConferenceEvent::StateChanged(
                ConferenceState::Connected,
            )))
            .await;
        let _ = ui_tx.send(UiMsg::CapabilitiesUpdated(bbb_caps)).await;
        let _ = ui_tx
            .send(UiMsg::Conference(ConferenceEvent::ParticipantJoined(
                conflux_core::ConferenceParticipant {
                    id: "u-tpl-1".into(),
                    display_name: "Alice Mod".into(),
                    role: conflux_core::ConferenceRole::Attendee,
                    in_lobby: false,
                    audio_muted: true,
                    video_active: false,
                    screen_sharing: false,
                    hand_raised: false,
                    reaction_emoji: None,
                },
            )))
            .await;
        tick().await;

        // Room Names expander starts collapsed; Save button starts disabled until a name is entered.
        let initially_collapsed = !h.breakout_names_expander.is_expanded();
        let save_initially_disabled = !h.breakout_template_save_btn.is_sensitive();

        h.breakout_room_count_spin.set_value(3.0);
        tick().await;
        // Fill emoji + UTF-8 room names: 🚀 Design, 👩‍💻 Backend, 🧪 QA
        let expected_names = ["🚀 Design", "👩‍💻 Backend", "🧪 QA"];
        let mut row = h.breakout_names_list.first_child();
        let mut idx = 0usize;
        while let Some(r) = row {
            if let Some(entry) = find_entry_in_row(&r)
                && idx < expected_names.len()
            {
                entry.set_text(expected_names[idx]);
                idx += 1;
            }
            row = r.next_sibling();
        }
        tick().await;

        // Verify custom emoji room names sync in-place into Assign Attendees dropdown
        let assign_has_design = h
            .breakout_assign_list
            .first_child()
            .and_then(|r| find_dropdown_in_row(&r))
            .and_then(|dd| dd.model())
            .and_then(|m| m.downcast::<gtk4::StringList>().ok())
            .is_some_and(|sl| sl.string(1).as_deref() == Some("🚀 Design"));

        // Auto-Assign then Clear assignments -> resets attendee dropdowns back to Unassigned (0)
        h.breakout_auto_assign_btn.emit_clicked();
        tick().await;
        let clear_enabled_after_auto = h.breakout_clear_assign_btn.is_sensitive();
        h.breakout_clear_assign_btn.emit_clicked();
        tick().await;
        let clear_disabled_after_clear = !h.breakout_clear_assign_btn.is_sensitive();
        let cleared_back_to_unassigned = h
            .breakout_assign_list
            .first_child()
            .and_then(|r| find_dropdown_in_row(&r))
            .is_some_and(|dd| dd.selected() == 0);

        // Save template with emoji name -> label flips to "Update" once saved
        h.breakout_template_name_entry
            .set_text("🚀 Sprint Workshop");
        tick().await;
        let save_enabled_with_name = h.breakout_template_save_btn.is_sensitive();
        h.breakout_template_save_btn.emit_clicked();
        tick().await;
        let saved_count = h.media.borrow().settings.breakout_templates.len();
        let label_is_update = h
            .breakout_template_save_btn
            .child()
            .and_downcast::<gtk4::Label>()
            .is_some_and(|l| {
                l.text().as_str() == "Update" && l.ellipsize() == gtk4::pango::EllipsizeMode::End
            })
            && h.breakout_template_save_btn.tooltip_text().as_deref() == Some("Update");

        // Duplicate selected template -> creates "🚀 Sprint Workshop (Copy)" and selects it
        h.breakout_template_duplicate_btn.emit_clicked();
        tick().await;
        let dup_count = h.media.borrow().settings.breakout_templates.len();
        let dup_name = h.breakout_template_name_entry.text().to_string();
        // Delete the duplicate copy so the rest of the test exercises the original template
        h.breakout_template_delete_btn.emit_clicked();
        tick().await;
        h.breakout_template_dropdown.set_selected(1);
        tick().await;

        // Tweaking Settings default rooms must NOT overwrite an actively loaded saved template
        let prev_def_rooms = h.settings_br_rooms_spin.value();
        h.settings_br_rooms_spin.set_value(7.0);
        tick().await;
        let template_count_protected = h.breakout_room_count_spin.value_as_int() == 3;
        h.settings_br_rooms_spin.set_value(prev_def_rooms);

        // Switch away to Custom -> clears template name entry (prevents accidental overwrite)
        h.breakout_template_dropdown.set_selected(0);
        tick().await;
        let custom_cleared_name = h.breakout_template_name_entry.text().is_empty();
        h.breakout_names_expander.set_expanded(false);
        h.breakout_room_count_spin.set_value(1.0);
        tick().await;

        // Re-select saved template -> restores 3 rooms + emoji names AND auto-expands Room Names
        h.breakout_template_dropdown.set_selected(1);
        tick().await;

        let restored_count = h.breakout_room_count_spin.value_as_int();
        let auto_expanded_on_load = h.breakout_names_expander.is_expanded();
        let mut restored_names = Vec::new();
        let mut row2 = h.breakout_names_list.first_child();
        while let Some(r) = row2 {
            if let Some(entry) = find_entry_in_row(&r) {
                restored_names.push(entry.text().to_string());
            }
            row2 = r.next_sibling();
        }

        // Delete template and verify removal
        h.breakout_template_delete_btn.emit_clicked();
        tick().await;
        let after_del_count = h.media.borrow().settings.breakout_templates.len();

        if !initially_collapsed
            || !save_initially_disabled
            || !clear_enabled_after_auto
            || !clear_disabled_after_clear
            || !cleared_back_to_unassigned
            || !save_enabled_with_name
            || !label_is_update
            || dup_count != 2
            || dup_name != "🚀 Sprint Workshop (Copy)"
            || !template_count_protected
            || !custom_cleared_name
            || !auto_expanded_on_load
            || !assign_has_design
            || saved_count != 1
            || restored_count != 3
            || restored_names != vec!["🚀 Design", "👩‍💻 Backend", "🧪 QA"]
            || after_del_count != 0
        {
            failures.push(format!(
                "R30.1: Breakout template UX failed (collapsed={initially_collapsed}, save_dis={save_initially_disabled}, clr_en={clear_enabled_after_auto}, clr_dis={clear_disabled_after_clear}, clr_sel={cleared_back_to_unassigned}, save_en={save_enabled_with_name}, upd={label_is_update}, dup=({dup_count},{dup_name:?}), prot={template_count_protected}, clr={custom_cleared_name}, auto_exp={auto_expanded_on_load}, assign={assign_has_design}, saved={saved_count}, restored_count={restored_count}, restored_names={restored_names:?}, after_del={after_del_count})"
            ));
        }

        // Leaving must reset stale room names, template state, and expander cleanly (no cross-meeting leak)
        h.leave_btn.emit_clicked();
        tick().await;
        if !h.breakout_template_name_entry.text().is_empty()
            || h.breakout_names_expander.is_expanded()
            || h.breakout_template_dropdown.selected() != 0
        {
            failures.push(
                "R30.1b: Leave did not reset breakout template entry/dropdown/expander state"
                    .into(),
            );
        }
    }

    // R30.2: Phase-aware & per-protocol breakout options — BBB shows Setup (Duration + Free Join)
    // when idle and Active (+5 min Extend + Broadcast + Close All) when rooms exist; Jitsi hides
    // Duration, Free Join, Extend, and Broadcast in both phases while sending custom emoji names.
    if crate::test_harness::ux_should_run("R30.2") {
        *ran_cases += 1;
        h.stack.set_visible_child_name("meeting");
        let ctrl = Arc::new(RecordingBreakoutCtrl::default());
        {
            let ctrl_trait: Arc<dyn conflux_core::BreakoutController> = ctrl.clone();
            let slot = Arc::clone(&h.active_backend);
            h.rt.block_on(async move {
                *slot.write().await = Some(Box::new(crate::test_harness::StubControllerBackend {
                    breakouts: Some(ctrl_trait),
                    polls: None,
                }));
            });
        }
        let _ = ui_tx
            .send(UiMsg::Conference(ConferenceEvent::StateChanged(
                ConferenceState::Connected,
            )))
            .await;

        // 1. BBB Setup phase: setup visible, active controls hidden, duration + free_join visible
        let bbb_caps = conflux_core::Capabilities {
            breakout_rooms: true,
            breakout_control: true,
            breakout_duration: true,
            breakout_free_join: true,
            breakout_broadcast: true,
            ..Default::default()
        };
        let _ = ui_tx.send(UiMsg::CapabilitiesUpdated(bbb_caps)).await;
        tick().await;
        h.breakouts_dock_btn.emit_clicked();
        tick().await;
        let bbb_setup_vis = h.breakout_setup_box.is_visible();
        let bbb_active_hidden_idle = !h.breakout_active_controls_box.is_visible();
        let bbb_dur_vis = h.breakout_duration_row.is_visible();
        let bbb_fj_vis = h.breakout_free_join_check.is_visible();
        let bbb_names_vis = h.breakout_names_box.is_visible();
        h.breakout_room_count_spin.set_value(2.0);
        h.breakout_duration_spin.set_value(25.0);
        h.breakout_free_join_check.set_active(false);
        tick().await;
        if let Some(first_row) = h.breakout_names_list.first_child()
            && let Some(e) = find_entry_in_row(&first_row)
        {
            e.set_text("🚀 Alpha");
        }
        tick().await;
        h.breakout_create_btn.emit_clicked();
        for _ in 0..15 {
            tick().await;
            if !ctrl.created.lock().unwrap().is_empty() {
                break;
            }
        }
        let bbb_req = ctrl.created.lock().unwrap().first().cloned();

        // 2. BBB Active phase: rooms active -> setup hidden, active (+5m Extend + Broadcast) shown
        let _ = ui_tx
            .send(UiMsg::Conference(ConferenceEvent::BreakoutRoomsUpdated(
                vec![conflux_core::BreakoutRoom {
                    id: "br-1".into(),
                    name: "🚀 Alpha".into(),
                    sequence: 1,
                    duration_secs: 1500,
                    remaining_secs: Some(1500),
                    is_free_join: false,
                    join_url: None,
                    participants: vec![],
                }],
            )))
            .await;
        tick().await;
        let bbb_setup_hidden_active = !h.breakout_setup_box.is_visible();
        let bbb_active_vis = h.breakout_active_controls_box.is_visible();
        let bbb_extend_vis = h.breakout_extend_btn.is_visible();
        let bbb_bc_vis = h.breakout_broadcast_row.is_visible();
        h.breakout_extend_btn.emit_clicked();
        for _ in 0..15 {
            tick().await;
            if !ctrl.extended.lock().unwrap().is_empty() {
                break;
            }
        }
        let bbb_extended = ctrl.extended.lock().unwrap().clone();

        // 3. Jitsi Active phase: active controls visible, but Extend & Broadcast MUST be hidden
        let jitsi_caps = conflux_core::Capabilities {
            breakout_rooms: true,
            breakout_control: true,
            breakout_duration: false,
            breakout_free_join: false,
            breakout_broadcast: false,
            ..Default::default()
        };
        let _ = ui_tx.send(UiMsg::CapabilitiesUpdated(jitsi_caps)).await;
        tick().await;
        let jitsi_active_vis = h.breakout_active_controls_box.is_visible();
        let jitsi_extend_hidden = !h.breakout_extend_btn.is_visible();
        let jitsi_bc_hidden = !h.breakout_broadcast_row.is_visible();

        // 4. Jitsi Setup phase (rooms closed): duration & free_join hidden; request carries emoji name
        let _ = ui_tx
            .send(UiMsg::Conference(ConferenceEvent::BreakoutRoomsUpdated(
                vec![],
            )))
            .await;
        tick().await;
        let jitsi_dur_vis = h.breakout_duration_row.is_visible();
        let jitsi_fj_vis = h.breakout_free_join_check.is_visible();
        let jitsi_names_vis = h.breakout_names_box.is_visible();
        h.breakout_create_btn.emit_clicked();
        for _ in 0..15 {
            tick().await;
            if ctrl.created.lock().unwrap().len() >= 2 {
                break;
            }
        }
        let jitsi_req = ctrl.created.lock().unwrap().get(1).cloned();

        let bbb_ok = bbb_setup_vis
            && bbb_active_hidden_idle
            && bbb_dur_vis
            && bbb_fj_vis
            && bbb_names_vis
            && bbb_setup_hidden_active
            && bbb_active_vis
            && bbb_extend_vis
            && bbb_bc_vis
            && bbb_extended == vec![5]
            && bbb_req.as_ref().is_some_and(|r| {
                r.room_count == 2
                    && r.duration_minutes == 25
                    && !r.free_join
                    && !r.record
                    && r.room_names == vec!["🚀 Alpha", ""]
            });
        let jitsi_ok = jitsi_active_vis
            && jitsi_extend_hidden
            && jitsi_bc_hidden
            && !jitsi_dur_vis
            && !jitsi_fj_vis
            && jitsi_names_vis
            && jitsi_req.as_ref().is_some_and(|r| {
                r.room_count == 2
                    && r.duration_minutes == 0
                    && r.free_join
                    && !r.record
                    && r.room_names == vec!["🚀 Alpha", ""]
            });
        if !bbb_ok || !jitsi_ok {
            failures.push(format!(
                "R30.2: Per-protocol/phase breakout UX mismatch (bbb=({bbb_setup_vis},{bbb_active_hidden_idle},{bbb_dur_vis},{bbb_fj_vis},{bbb_setup_hidden_active},{bbb_active_vis},{bbb_extend_vis},{bbb_bc_vis},ext={bbb_extended:?}) req={bbb_req:?}; jitsi=({jitsi_active_vis},{jitsi_extend_hidden},{jitsi_bc_hidden},{jitsi_dur_vis},{jitsi_fj_vis}) req={jitsi_req:?})"
            ));
        }

        h.leave_btn.emit_clicked();
        tick().await;
    }

    // R30.3: Multi-Choice Custom-Option Polls Composer (works across BBB, Jitsi & Matrix):
    // Adding custom options switches "Start Yes/No" -> "Start Poll" and sends custom options;
    // blank custom options preserve 1-click Yes/No quick polls.
    if crate::test_harness::ux_should_run("R30.3") {
        *ran_cases += 1;
        #[derive(Default)]
        struct RecordingPollCtrl {
            created: std::sync::Mutex<Vec<(String, Vec<String>)>>,
        }
        impl conflux_core::PollController for RecordingPollCtrl {
            fn create_poll<'life0, 'life1, 'async_trait>(
                &'life0 self,
                question: &'life1 str,
                options: Vec<String>,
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
                self.created
                    .lock()
                    .unwrap()
                    .push((question.to_string(), options));
                Box::pin(async { Ok(()) })
            }
            fn vote<'life0, 'life1, 'async_trait>(
                &'life0 self,
                _poll_id: &'life1 str,
                _option_ids: Vec<u32>,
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
            fn publish_results<'life0, 'life1, 'async_trait>(
                &'life0 self,
                _poll_id: &'life1 str,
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
            fn cancel_poll<'life0, 'async_trait>(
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
        }

        h.stack.set_visible_child_name("meeting");
        let pctrl = Arc::new(RecordingPollCtrl::default());
        {
            let trait_obj: Arc<dyn conflux_core::PollController> = pctrl.clone();
            let slot = Arc::clone(&h.active_backend);
            h.rt.block_on(async move {
                *slot.write().await = Some(Box::new(crate::test_harness::StubControllerBackend {
                    breakouts: None,
                    polls: Some(trait_obj),
                }));
            });
        }
        let _ = ui_tx
            .send(UiMsg::Conference(ConferenceEvent::StateChanged(
                ConferenceState::Connected,
            )))
            .await;
        let _ = ui_tx
            .send(UiMsg::CapabilitiesUpdated(conflux_core::Capabilities {
                polls: true,
                poll_control: true,
                poll_publish: true,
                poll_cancel: true,
                ..Default::default()
            }))
            .await;
        tick().await;
        h.polls_dock_btn.emit_clicked();
        tick().await;

        // Expand custom options, add a 3rd option, populate 3 emoji choices
        h.poll_options_expander.set_expanded(true);
        h.poll_add_option_btn.emit_clicked();
        tick().await;
        let choices = ["🚀 Ship today", "🧪 More testing", "📅 Next week"];
        let mut r = h.poll_custom_options_list.first_child();
        let mut i = 0usize;
        while let Some(w) = r {
            if let Some(e) = find_entry_in_row(&w)
                && i < choices.len()
            {
                e.set_text(choices[i]);
                i += 1;
            }
            r = w.next_sibling();
        }
        tick().await;
        let label_switched_custom = h.poll_start_yn_btn.label().as_deref() == Some("Start Poll");
        h.poll_question_entry.set_text("Release timing?");
        h.poll_start_yn_btn.emit_clicked();
        for _ in 0..15 {
            tick().await;
            if !pctrl.created.lock().unwrap().is_empty() {
                break;
            }
        }
        // After sending custom poll, composer resets to 2 blank rows + "Start Yes/No"
        let reset_to_yn = h.poll_start_yn_btn.label().as_deref() == Some("Start Yes/No");
        h.poll_question_entry.set_text("Quick check?");
        h.poll_start_yn_btn.emit_clicked();
        for _ in 0..15 {
            tick().await;
            if pctrl.created.lock().unwrap().len() >= 2 {
                break;
            }
        }
        let recorded = pctrl.created.lock().unwrap().clone();
        let custom_ok = recorded.first().is_some_and(|(q, opts)| {
            q == "Release timing?"
                && opts == &vec!["🚀 Ship today", "🧪 More testing", "📅 Next week"]
        });
        let yn_ok = recorded
            .get(1)
            .is_some_and(|(q, opts)| q == "Quick check?" && opts == &vec!["Yes", "No"]);

        if !label_switched_custom || !reset_to_yn || !custom_ok || !yn_ok {
            failures.push(format!(
                "R30.3: Multi-choice poll composer failed (custom_lbl={label_switched_custom}, reset_yn={reset_to_yn}, recorded={recorded:?})"
            ));
        }

        h.leave_btn.emit_clicked();
        tick().await;
    }

    // R30.4: Settings -> Video Codec Preference dropdown updates runtime policy, persists
    // `video_codec_preference`, and connection popover displays negotiated codec even with cam off.
    if crate::test_harness::ux_should_run("R30.4") {
        let initial_sel = h.video_codec_dropdown.selected();
        let env_set = conflux_media::env_video_codec_policy().is_some();
        if !env_set {
            // Select H.264 (index 1) -> VP9 (index 3) -> Auto (index 0)
            h.video_codec_dropdown.set_selected(1);
            tick().await;
            let h264_ok = h.media.borrow().settings.video_codec_preference == "h264"
                && conflux_media::user_video_codec_policy()
                    == conflux_media::WebRtcVideoCodecPolicy::PreferH264;

            h.video_codec_dropdown.set_selected(3);
            tick().await;
            let vp9_ok = h.media.borrow().settings.video_codec_preference == "vp9"
                && conflux_media::user_video_codec_policy()
                    == conflux_media::WebRtcVideoCodecPolicy::PreferVp9;

            h.video_codec_dropdown.set_selected(0);
            tick().await;
            let auto_ok = h.media.borrow().settings.video_codec_preference == "auto"
                && conflux_media::user_video_codec_policy()
                    == conflux_media::WebRtcVideoCodecPolicy::Auto;

            if initial_sel != 0 || !h264_ok || !vp9_ok || !auto_ok {
                failures.push(format!(
                    "R30.4: Video codec dropdown failed (init={initial_sel}, h264={h264_ok}, vp9={vp9_ok}, auto={auto_ok})"
                ));
            }
        }
        // Connection popover must display negotiated codec even when camera is off.
        let (dummy_tx, _dummy_rx) = tokio::sync::mpsc::channel(2);
        {
            let mut m = h.media.borrow_mut();
            m.webrtc_outbound_tx = Some(dummy_tx);
            m.webrtc_video_tx = None;
            m.webrtc_video_codec = conflux_media::VideoCodec::H264;
        }
        h.stats_popover.set_visible(true);
        let mut saw_codec_label = false;
        for _ in 0..20 {
            gtk4::glib::timeout_future(std::time::Duration::from_millis(75)).await;
            tick().await;
            if h.stats_video_lbl.text().contains("Codec: H.264 (cam off)") {
                saw_codec_label = true;
                break;
            }
        }
        h.stats_popover.set_visible(false);
        {
            let mut m = h.media.borrow_mut();
            m.webrtc_outbound_tx = None;
            m.webrtc_video_codec = conflux_media::VideoCodec::Vp8;
        }
        if !saw_codec_label {
            failures.push(format!(
                "R30.4b: Connection popover did not display negotiated codec with cam off (got {:?})",
                h.stats_video_lbl.text()
            ));
        }
    }
}
