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
        _extra_minutes: u32,
    ) -> std::pin::Pin<
        Box<dyn std::future::Future<Output = conflux_core::CoreResult<()>> + Send + 'async_trait>,
    >
    where
        'life0: 'async_trait,
        Self: 'async_trait,
    {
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
            let slot = Arc::clone(&h.active_breakouts);
            h.rt.block_on(async move {
                *slot.lock().await = Some(ctrl_trait);
            });
        }
        let bbb_caps = conflux_core::Capabilities {
            breakout_rooms: true,
            breakout_control: true,
            breakout_duration: true,
            breakout_free_join: true,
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

        h.breakout_room_count_spin.set_value(3.0);
        tick().await;
        // Fill room names: Design, Backend, QA
        let expected_names = ["Design", "Backend", "QA"];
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

        // Verify custom room names show up immediately in Assign Attendees dropdown
        let assign_has_design = h
            .breakout_assign_list
            .first_child()
            .and_then(|r| find_dropdown_in_row(&r))
            .and_then(|dd| dd.model())
            .and_then(|m| m.downcast::<gtk4::StringList>().ok())
            .is_some_and(|sl| sl.string(1).as_deref() == Some("Design"));

        // Save template
        h.breakout_template_name_entry.set_text("Sprint Workshop");
        h.breakout_template_save_btn.emit_clicked();
        tick().await;
        let saved_count = h.media.borrow().settings.breakout_templates.len();

        // Switch away to Custom + 1 room, then re-select the saved template -> must restore 3 rooms + names
        h.breakout_template_dropdown.set_selected(0);
        h.breakout_room_count_spin.set_value(1.0);
        tick().await;
        h.breakout_template_dropdown.set_selected(1);
        tick().await;

        let restored_count = h.breakout_room_count_spin.value_as_int();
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

        if !assign_has_design
            || saved_count != 1
            || restored_count != 3
            || restored_names != vec!["Design", "Backend", "QA"]
            || after_del_count != 0
        {
            failures.push(format!(
                "R30.1: Breakout template save/reload/delete failed (assign_has_design={assign_has_design}, saved={saved_count}, restored_count={restored_count}, restored_names={restored_names:?}, after_del={after_del_count})"
            ));
        }

        h.leave_btn.emit_clicked();
        tick().await;
    }

    // R30.2: Per-protocol breakout room options — BBB shows & sends duration + free_join + custom
    // names; Jitsi hides duration + free_join while still sending room_count + custom names.
    if crate::test_harness::ux_should_run("R30.2") {
        *ran_cases += 1;
        h.stack.set_visible_child_name("meeting");
        let ctrl = Arc::new(RecordingBreakoutCtrl::default());
        {
            let ctrl_trait: Arc<dyn conflux_core::BreakoutController> = ctrl.clone();
            let slot = Arc::clone(&h.active_breakouts);
            h.rt.block_on(async move {
                *slot.lock().await = Some(ctrl_trait);
            });
        }
        let _ = ui_tx
            .send(UiMsg::Conference(ConferenceEvent::StateChanged(
                ConferenceState::Connected,
            )))
            .await;

        // 1. BBB capabilities: duration + free_join MUST be visible and reflected in request
        let bbb_caps = conflux_core::Capabilities {
            breakout_rooms: true,
            breakout_control: true,
            breakout_duration: true,
            breakout_free_join: true,
            ..Default::default()
        };
        let _ = ui_tx.send(UiMsg::CapabilitiesUpdated(bbb_caps)).await;
        tick().await;
        h.breakouts_dock_btn.emit_clicked();
        tick().await;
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
            e.set_text("Alpha");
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

        // 2. Jitsi capabilities: duration + free_join MUST be hidden; request carries custom names
        //    with duration_minutes=0 & free_join=true.
        let jitsi_caps = conflux_core::Capabilities {
            breakout_rooms: true,
            breakout_control: true,
            breakout_duration: false,
            breakout_free_join: false,
            ..Default::default()
        };
        let _ = ui_tx.send(UiMsg::CapabilitiesUpdated(jitsi_caps)).await;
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

        let bbb_ok = bbb_dur_vis
            && bbb_fj_vis
            && bbb_names_vis
            && bbb_req.as_ref().is_some_and(|r| {
                r.room_count == 2
                    && r.duration_minutes == 25
                    && !r.free_join
                    && !r.record
                    && r.room_names == vec!["Alpha", ""]
            });
        let jitsi_ok = !jitsi_dur_vis
            && !jitsi_fj_vis
            && jitsi_names_vis
            && jitsi_req.as_ref().is_some_and(|r| {
                r.room_count == 2
                    && r.duration_minutes == 0
                    && r.free_join
                    && !r.record
                    && r.room_names == vec!["Alpha", ""]
            });
        if !bbb_ok || !jitsi_ok {
            failures.push(format!(
                "R30.2: Per-protocol breakout options mismatch (bbb_vis=({bbb_dur_vis},{bbb_fj_vis}) req={bbb_req:?}; jitsi_vis=({jitsi_dur_vis},{jitsi_fj_vis}) req={jitsi_req:?})"
            ));
        }

        h.leave_btn.emit_clicked();
        tick().await;
    }
}
