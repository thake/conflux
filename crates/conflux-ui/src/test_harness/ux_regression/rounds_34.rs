use super::*;
use crate::test_harness::ux_should_run as should_run;

/// Round 34: Regression tests for UX Round 2 & Round 3 fixes:
/// - R34.1: Multi-select poll vote failure rolls back optimistic state, and stale failures after
///   a newer poll replaces `current_poll_id` never corrupt the new poll's buttons
/// - R34.2: Deferred participant row swap while moderator popover is open + cleanup on `ParticipantLeft`
/// - R34.3: Hiding the whiteboard toolbar resets draw toggle active state and clears crosshair cursor
/// - R34.4: `PresenterWindow::hide()` resets custom status notice title and tooltip
/// - R34.5: Shortcut capture button toggles into capture state and clears cleanly on reset
pub(super) async fn run_rounds_34(
    h: &TestHarnessHandles,
    failures: &mut Vec<String>,
    ran_cases: &mut usize,
) {
    let tick = || glib::timeout_future(std::time::Duration::from_millis(75));
    let ui_tx = h.ui_tx.clone();

    // R34.1: Multi-select poll failure rollback + stale-poll guard
    if should_run("R34.1") {
        *ran_cases += 1;
        struct FailingPollCtrl {
            gate: Option<Arc<tokio::sync::Notify>>,
        }
        impl conflux_core::PollController for FailingPollCtrl {
            fn create_poll<'life0, 'life1, 'async_trait>(
                &'life0 self,
                _question: &'life1 str,
                _options: Vec<String>,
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
                let gate = self.gate.clone();
                Box::pin(async move {
                    if let Some(g) = gate {
                        g.notified().await;
                    }
                    Err(conflux_core::CoreError::Protocol(
                        "simulated vote rejection".into(),
                    ))
                })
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
        let _ = ui_tx
            .send(UiMsg::Conference(ConferenceEvent::StateChanged(
                ConferenceState::Connected,
            )))
            .await;
        let _ = ui_tx
            .send(UiMsg::CapabilitiesUpdated(conflux_core::Capabilities {
                polls: true,
                ..Default::default()
            }))
            .await;

        // 1. Immediate vote failure must roll back optimistic `voted_poll_options` & button CSS
        *h.active_backend.write().await =
            Some(Box::new(crate::test_harness::StubControllerBackend {
                breakouts: None,
                polls: Some(Arc::new(FailingPollCtrl { gate: None })),
            }));
        let _ = ui_tx
            .send(UiMsg::Conference(ConferenceEvent::PollUpdated(Some(
                conflux_core::ConferencePoll {
                    id: "poll-r34-a".into(),
                    question: "Pick any".into(),
                    options: vec![
                        conflux_core::PollOption {
                            id: 0,
                            key: "Alpha".into(),
                            vote_count: 0,
                        },
                        conflux_core::PollOption {
                            id: 1,
                            key: "Beta".into(),
                            vote_count: 0,
                        },
                    ],
                    multiple_response: true,
                    ended: false,
                    published: false,
                },
            ))))
            .await;
        tick().await;
        if let Some(btn) = h
            .poll_options_box
            .first_child()
            .and_then(|w| w.downcast::<gtk4::Button>().ok())
        {
            btn.emit_clicked();
            tick().await;
            tick().await;
            if h.media.borrow().voted_poll_options.is_some() {
                failures.push(format!(
                    "R34.1: failed vote did not roll back voted_poll_options: {:?}",
                    h.media.borrow().voted_poll_options
                ));
            }
            if btn.has_css_class("suggested-action") {
                failures
                    .push("R34.1: failed vote left suggested-action on rolled-back button".into());
            }
        } else {
            failures.push("R34.1: expected poll option button for poll-r34-a".into());
        }

        // 2. Delayed vote failure after poll-r34-b replaces poll-r34-a must NOT touch poll-r34-b
        let gate = Arc::new(tokio::sync::Notify::new());
        *h.active_backend.write().await =
            Some(Box::new(crate::test_harness::StubControllerBackend {
                breakouts: None,
                polls: Some(Arc::new(FailingPollCtrl {
                    gate: Some(Arc::clone(&gate)),
                })),
            }));
        if let Some(btn) = h
            .poll_options_box
            .first_child()
            .and_then(|w| w.downcast::<gtk4::Button>().ok())
        {
            btn.emit_clicked();
            tick().await;
        }
        let _ = ui_tx
            .send(UiMsg::Conference(ConferenceEvent::PollUpdated(Some(
                conflux_core::ConferencePoll {
                    id: "poll-r34-b".into(),
                    question: "Second poll".into(),
                    options: vec![conflux_core::PollOption {
                        id: 0,
                        key: "Gamma".into(),
                        vote_count: 0,
                    }],
                    multiple_response: true,
                    ended: false,
                    published: false,
                },
            ))))
            .await;
        tick().await;
        h.media.borrow_mut().voted_poll_options = Some(("poll-r34-b".into(), vec![0]));
        gate.notify_waiters();
        tick().await;
        tick().await;
        if h.media
            .borrow()
            .voted_poll_options
            .as_ref()
            .map(|(p, _)| p.as_str())
            != Some("poll-r34-b")
        {
            failures.push(
                "R34.1: stale vote failure from poll-r34-a clobbered newer poll-r34-b state".into(),
            );
        }
        *h.active_backend.write().await = None;
    }

    // R34.2: Deferred participant row swap while popover is open + cleanup on ParticipantLeft
    if should_run("R34.2") {
        *ran_cases += 1;
        h.stack.set_visible_child_name("meeting");
        let _ = ui_tx
            .send(UiMsg::Conference(ConferenceEvent::StateChanged(
                ConferenceState::Connected,
            )))
            .await;
        let _ = ui_tx
            .send(UiMsg::CapabilitiesUpdated(conflux_core::Capabilities {
                moderator_controls: true,
                ..Default::default()
            }))
            .await;
        let p = conflux_core::ConferenceParticipant {
            id: "p-r34-defer".into(),
            display_name: "Defer Guest".into(),
            role: conflux_core::ConferenceRole::Attendee,
            in_lobby: false,
            audio_muted: false,
            video_active: false,
            screen_sharing: false,
            hand_raised: false,
            reaction_emoji: None,
        };
        let _ = ui_tx
            .send(UiMsg::Conference(ConferenceEvent::ParticipantJoined(
                p.clone(),
            )))
            .await;
        tick().await;

        // Simulate an active moderator popover holding a deferred swap for `p-r34-defer`
        {
            let mut m = h.media.borrow_mut();
            let dummy = gtk4::Box::new(gtk4::Orientation::Horizontal, 0);
            m.pending_participant_row_swaps
                .insert("p-r34-defer".into(), dummy);
        }
        let _ = ui_tx
            .send(UiMsg::Conference(ConferenceEvent::ParticipantLeft {
                id: "p-r34-defer".into(),
            }))
            .await;
        tick().await;
        if h.media
            .borrow()
            .pending_participant_row_swaps
            .contains_key("p-r34-defer")
        {
            failures.push(
                "R34.2: ParticipantLeft failed to prune pending_participant_row_swaps entry".into(),
            );
        }
    }

    // R34.3: Hiding whiteboard toolbar resets draw toggle active state & clears crosshair cursor
    if should_run("R34.3") {
        *ran_cases += 1;
        h.stack.set_visible_child_name("meeting");
        let _ = ui_tx
            .send(UiMsg::Conference(ConferenceEvent::StateChanged(
                ConferenceState::Connected,
            )))
            .await;
        let _ = ui_tx
            .send(UiMsg::CapabilitiesUpdated(conflux_core::Capabilities {
                whiteboard_draw: true,
                ..Default::default()
            }))
            .await;
        let _ = ui_tx
            .send(UiMsg::Conference(ConferenceEvent::PresentationUpdated(
                conflux_core::PresentationSlide {
                    presentation_id: "pres-r34".into(),
                    page_id: "page-1".into(),
                    presentation_name: "R34 Slide".into(),
                    page_num: 1,
                    total_pages: 1,
                    image_url: None,
                    image_bytes: None,
                    width: 800.0,
                    height: 600.0,
                    annotations: Vec::new(),
                },
            )))
            .await;
        tick().await;
        h.wb_draw_toggle_btn.set_active(true);
        tick().await;
        let cursor_while_drawing = h
            .video_picture
            .cursor()
            .and_then(|c| c.name())
            .map(|s| s.to_string());
        if cursor_while_drawing.as_deref() != Some("crosshair") {
            failures.push(format!(
                "R34.3: enabling wb_draw_toggle_btn should set crosshair cursor, got {cursor_while_drawing:?}"
            ));
        }

        // Revoking whiteboard_draw hides toolbar -> must deactivate toggle and clear cursor
        let _ = ui_tx
            .send(UiMsg::CapabilitiesUpdated(conflux_core::Capabilities {
                whiteboard_draw: false,
                ..Default::default()
            }))
            .await;
        tick().await;
        if h.wb_draw_toggle_btn.is_active() {
            failures.push("R34.3: hiding whiteboard toolbar left wb_draw_toggle_btn active".into());
        }
        if h.video_picture.cursor().is_some() {
            failures.push("R34.3: hiding whiteboard toolbar left stale crosshair cursor".into());
        }
    }

    // R34.4: PresenterWindow::hide() resets status notice window title and tooltip
    if should_run("R34.4") {
        *ran_cases += 1;
        let pw = h.media.borrow().presenter_window.clone();
        if let Some(pw) = pw {
            pw.set_status_notice("Temporary R34 warning notice");
            pw.hide();
            let (title, tooltip) = pw.status_notice_state();
            if title.as_deref() != Some(tr("presenter.window_title").as_str()) {
                failures.push(format!(
                    "R34.4: PresenterWindow::hide() left stale title: {title:?}"
                ));
            }
            if tooltip.is_some() {
                failures.push(format!(
                    "R34.4: PresenterWindow::hide() left stale tooltip: {tooltip:?}"
                ));
            }
        } else {
            failures.push("R34.4: expected PresenterWindow instance on MediaState".into());
        }
    }

    // R34.5: Shortcut capture button enters capture mode and clears cleanly on toggle/reset
    if should_run("R34.5") {
        *ran_cases += 1;
        if let Some(ref btn) = h.first_shortcut_btn {
            let orig_lbl = btn.label().map(|s| s.to_string()).unwrap_or_default();
            btn.emit_clicked();
            tick().await;
            let entered_capture = h.capturing_shortcut.borrow().is_some()
                && btn.label().as_deref() == Some(tr("shortcuts.press_keys").as_str());
            if !entered_capture {
                failures.push(format!(
                    "R34.5: clicking shortcut button did not enter capture mode (lbl={:?})",
                    btn.label()
                ));
            }
            // Clicking Reset cancels capture and restores default binding label
            h.shortcuts_reset_btn.emit_clicked();
            tick().await;
            if h.capturing_shortcut.borrow().is_some() {
                failures.push("R34.5: Reset did not clear active shortcut capture".into());
            }
            if btn.label().as_deref() != Some(orig_lbl.as_str()) {
                failures.push(format!(
                    "R34.5: expected original shortcut label '{orig_lbl}' after reset, got {:?}",
                    btn.label()
                ));
            }
        } else {
            failures.push("R34.5: expected first_shortcut_btn handle".into());
        }
    }
}
