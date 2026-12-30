use super::*;
use crate::test_harness::ux_should_run as should_run;
use conflux_core::MeetingBackend;
use std::sync::atomic::{AtomicBool, Ordering};

/// Round 35: Deterministic regression tests for Milestone 2 architectural invariants:
/// - R35.1: `Meeting -> InLobby` clears all `ActiveMeetingState` fields and breakout widgets
///   atomically even when `had_live_media` was false.
/// - R35.2: `ReturnToMainRoom` preserves main-room breakout state (`active_breakout_rooms`,
///   `breakout_plan`, `breakout_room_names`, `breakout_timers`) across `teardown_media()` while
///   clearing transient state and dispatching `MeetingCommand::LeaveBreakoutRoom` on `main_backend`.
/// - R35.3: UI controls route `CreatePoll`, `PublishPollResults`, `CancelPoll`,
///   `CreateBreakoutRooms`, `ExtendBreakoutDuration`, `CloseBreakoutRooms`,
///   `BroadcastBreakoutMessage`, `SetRaiseHand`, and `SendChat` through
///   `MeetingBackend::send_command` under `active_backend.read()` without blocking concurrent commands.
pub(super) async fn run_rounds_35(
    h: &TestHarnessHandles,
    failures: &mut Vec<String>,
    ran_cases: &mut usize,
) {
    let ui_tx = h.ui_tx.clone();
    let tick = || glib::timeout_future(std::time::Duration::from_millis(20));

    // R35.1: Meeting -> InLobby atomic teardown without live media
    if should_run("R35.1") {
        *ran_cases += 1;
        h.stack.set_visible_child_name("meeting");
        let _ = ui_tx
            .send(UiMsg::Conference(ConferenceEvent::StateChanged(
                ConferenceState::Connected,
            )))
            .await;
        for _ in 0..100 {
            if h.stack.visible_child_name().as_deref() == Some("meeting") {
                break;
            }
            tick().await;
        }

        // Populate ActiveMeetingState + breakout widgets + chat recipients with zero live media
        {
            let mut m = h.media.borrow_mut();
            m.webrtc_mic = None;
            m.webrtc_cmd_tx = None;
            m.webrtc_video_tx = None;
            m.webrtc_screen_tx = None;
            m.webrtc_media_started = false;
            m.native_media_started = false;
            m.screencast = None;
            m.inhibit_active = false;

            m.active_breakout_rooms.push(conflux_core::BreakoutRoom {
                id: "br-35-1".into(),
                name: "Room Alpha".into(),
                sequence: 1,
                duration_secs: 300,
                remaining_secs: Some(300),
                is_free_join: true,
                join_url: None,
                participants: Vec::new(),
            });
            m.breakout_plan.set("p-35", Some(1));
            m.breakout_room_names.push("Custom Alpha".into());
            m.current_poll_id = Some("poll-35-1".into());
            m.raised_state = true;
            m.active_slide_for_draw = Some(conflux_core::PresentationSlide {
                presentation_id: "pres-35".into(),
                page_id: "page-1".into(),
                presentation_name: "Deck".into(),
                page_num: 1,
                total_pages: 1,
                image_url: None,
                image_bytes: None,
                width: 800.0,
                height: 600.0,
                annotations: Vec::new(),
            });
            m.latest_presentation = m.active_slide_for_draw.clone();
            m.wb_color_idx = 3;
            m.last_media_detail = "LiveKit SFU".into();
            m.self_participant_id = Some("self-35".into());
        }
        h.breakouts_list
            .append(&gtk4::Label::new(Some("Room Alpha")));
        h.breakout_assign_list
            .append(&gtk4::Label::new(Some("Guest Row")));
        *h.chat_recipients.borrow_mut() = vec![
            (None, "Everyone".into()),
            (Some("p-35".into()), "Peer".into()),
        ];
        h.typing_label.set_text("Alice is typing...");
        h.typing_label.set_visible(true);
        let chat_new_msgs_btn = h
            .chat_scroll
            .next_sibling()
            .and_then(|w| w.downcast::<gtk4::Button>().ok());
        let wb_color_btn = h
            .wb_draw_toggle_btn
            .next_sibling()
            .and_then(|w| w.downcast::<gtk4::Button>().ok());
        if let Some(ref btn) = chat_new_msgs_btn {
            btn.set_visible(true);
        } else {
            failures.push("R35.1: could not locate chat_new_msgs_btn overlay sibling".into());
        }
        if let Some(ref btn) = wb_color_btn {
            btn.set_label("● Blue");
        } else {
            failures.push("R35.1: could not locate wb_color_btn sibling".into());
        }

        let _ = ui_tx
            .send(UiMsg::Conference(ConferenceEvent::StateChanged(
                ConferenceState::InLobby,
            )))
            .await;
        for _ in 0..150 {
            if h.stack.visible_child_name().as_deref() == Some("lobby") {
                break;
            }
            tick().await;
        }
        tick().await;

        let r35_1_err = {
            let m = h.media.borrow();
            let typing_leaked = h.typing_label.is_visible() || !h.typing_label.text().is_empty();
            let new_msgs_leaked = chat_new_msgs_btn.as_ref().is_some_and(|b| b.is_visible());
            let wb_color_leaked = wb_color_btn
                .as_ref()
                .is_some_and(|b| b.label().as_deref() != Some("● Red"));
            let leaked = !m.active_breakout_rooms.is_empty()
                || !m.breakout_plan.is_empty()
                || !m.breakout_room_names.is_empty()
                || m.current_poll_id.is_some()
                || m.raised_state
                || m.active_slide_for_draw.is_some()
                || m.latest_presentation.is_some()
                || m.wb_color_idx != 0
                || m.last_media_detail != "Not connected"
                || m.self_participant_id.is_some()
                || h.breakouts_list.first_child().is_some()
                || h.breakout_assign_list.first_child().is_some()
                || h.chat_recipients.borrow().len() > 1
                || typing_leaked
                || new_msgs_leaked
                || wb_color_leaked;
            if leaked || h.stack.visible_child_name().as_deref() != Some("lobby") {
                Some(format!(
                    "R35.1: Meeting->InLobby leaked ephemeral state (rooms={}, plan_empty={}, names={}, poll={:?}, raised={}, slide={}, wb_color={}, detail={:?}, br_child={}, assign_child={}, recips={}, typing_leaked={typing_leaked}, new_msgs_leaked={new_msgs_leaked}, wb_color_leaked={wb_color_leaked})",
                    m.active_breakout_rooms.len(),
                    m.breakout_plan.is_empty(),
                    m.breakout_room_names.len(),
                    m.current_poll_id,
                    m.raised_state,
                    m.active_slide_for_draw.is_some(),
                    m.wb_color_idx,
                    m.last_media_detail,
                    h.breakouts_list.first_child().is_some(),
                    h.breakout_assign_list.first_child().is_some(),
                    h.chat_recipients.borrow().len(),
                ))
            } else {
                None
            }
        };
        if let Some(err) = r35_1_err {
            failures.push(err);
        }
        h.leave_btn.emit_clicked();
        tick().await;
    }

    // Command-recording MeetingBackend for R35.2, R35.3, R35.4, and R35.5
    struct SpyBackend {
        recorded: Arc<tokio::sync::Mutex<Vec<String>>>,
        cmd_notify: Arc<tokio::sync::Notify>,
        slow_create_poll_entered: Option<Arc<AtomicBool>>,
        slow_create_poll_gate: Option<Arc<tokio::sync::Notify>>,
        slow_part: Option<(
            Arc<std::sync::atomic::AtomicUsize>,
            Arc<AtomicBool>,
            Arc<tokio::sync::Notify>,
        )>,
        ev_tx: tokio::sync::broadcast::Sender<ConferenceEvent>,
    }
    impl SpyBackend {
        fn plain(
            recorded: Arc<tokio::sync::Mutex<Vec<String>>>,
            cmd_notify: Arc<tokio::sync::Notify>,
        ) -> Self {
            let (ev_tx, _) = tokio::sync::broadcast::channel(8);
            Self {
                recorded,
                cmd_notify,
                slow_create_poll_entered: None,
                slow_create_poll_gate: None,
                slow_part: None,
                ev_tx,
            }
        }
        fn cmd_tag(cmd: &conflux_core::MeetingCommand) -> &'static str {
            match cmd {
                conflux_core::MeetingCommand::CreatePoll { .. } => "CreatePoll",
                conflux_core::MeetingCommand::PublishPollResults { .. } => "PublishPollResults",
                conflux_core::MeetingCommand::CancelPoll => "CancelPoll",
                conflux_core::MeetingCommand::CreateBreakoutRooms(_) => "CreateBreakoutRooms",
                conflux_core::MeetingCommand::ExtendBreakoutDuration { .. } => {
                    "ExtendBreakoutDuration"
                }
                conflux_core::MeetingCommand::CloseBreakoutRooms => "CloseBreakoutRooms",
                conflux_core::MeetingCommand::BroadcastBreakoutMessage { .. } => {
                    "BroadcastBreakoutMessage"
                }
                conflux_core::MeetingCommand::LeaveBreakoutRoom => "LeaveBreakoutRoom",
                conflux_core::MeetingCommand::SetRaiseHand(_) => "SetRaiseHand",
                conflux_core::MeetingCommand::SendChat { .. } => "SendChat",
                _ => "Other",
            }
        }
    }
    impl conflux_core::MeetingBackend for SpyBackend {
        fn protocol_id(&self) -> &'static str {
            "bbb"
        }
        fn display_name(&self) -> &'static str {
            "Spy Backend"
        }
        fn capabilities(&self) -> conflux_core::Capabilities {
            conflux_core::Capabilities {
                polls: true,
                poll_publish: true,
                breakout_rooms: true,
                breakout_duration: true,
                breakout_free_join: true,
                breakout_broadcast: true,
                raise_hand: true,
                ..Default::default()
            }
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
            Box::pin(async { Err(conflux_core::CoreError::NotConnected) })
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
            let slow = self.slow_part.clone();
            Box::pin(async move {
                if let Some((calls, entered, gate)) = slow
                    && calls.fetch_add(1, Ordering::SeqCst) == 0
                {
                    entered.store(true, Ordering::SeqCst);
                    gate.notified().await;
                }
                Vec::new()
            })
        }
        fn send_command<'life0, 'async_trait>(
            &'life0 self,
            cmd: conflux_core::MeetingCommand,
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
            let tag = Self::cmd_tag(&cmd).to_string();
            let rec = Arc::clone(&self.recorded);
            let notify = Arc::clone(&self.cmd_notify);
            let is_create_poll = matches!(cmd, conflux_core::MeetingCommand::CreatePoll { .. });
            let entered = self.slow_create_poll_entered.clone();
            let gate = self.slow_create_poll_gate.clone();
            Box::pin(async move {
                if is_create_poll
                    && let Some(e) = entered
                    && let Some(g) = gate
                {
                    e.store(true, Ordering::SeqCst);
                    g.notified().await;
                }
                rec.lock().await.push(tag);
                notify.notify_waiters();
                Ok(())
            })
        }
    }

    // R35.2: ReturnToMainRoom preserves main-room breakout state & dispatches LeaveBreakoutRoom
    if should_run("R35.2") {
        *ran_cases += 1;
        let recorded = Arc::new(tokio::sync::Mutex::new(Vec::new()));
        let cmd_notify = Arc::new(tokio::sync::Notify::new());
        let parked_slot = Arc::clone(&h.parked_main_backend);
        let rec_clone = Arc::clone(&recorded);
        let notify_clone = Arc::clone(&cmd_notify);
        h.rt.block_on(async move {
            *parked_slot.write().await = Some(Box::new(SpyBackend::plain(rec_clone, notify_clone)));
        });
        h.stack.set_visible_child_name("meeting");
        let _ = ui_tx
            .send(UiMsg::Conference(ConferenceEvent::StateChanged(
                ConferenceState::Connected,
            )))
            .await;
        tick().await;
        h.in_breakout_mode.store(true, Ordering::SeqCst);
        {
            let mut m = h.media.borrow_mut();
            m.active_breakout_rooms.push(conflux_core::BreakoutRoom {
                id: "br-35-2".into(),
                name: "Main Room Copy".into(),
                sequence: 1,
                duration_secs: 600,
                remaining_secs: Some(600),
                is_free_join: true,
                join_url: None,
                participants: Vec::new(),
            });
            m.breakout_plan.set("p-35-2", Some(1));
            m.breakout_room_names.push("Saved Breakout Name".into());
            m.breakout_timers.push(crate::state::BreakoutTimerEntry {
                participant_count: 2,
                deadline: Some(std::time::Instant::now() + std::time::Duration::from_secs(300)),
                duration_secs: 600,
                meta_label: gtk4::Label::new(Some("5:00")),
            });
            m.current_poll_id = Some("stale-br-poll".into());
            m.wb_color_idx = 2;
        }

        let _ = ui_tx.send(UiMsg::ReturnToMainRoom).await;
        for _ in 0..200 {
            let done = {
                let rec = Arc::clone(&recorded);
                h.rt.block_on(
                    async move { rec.lock().await.iter().any(|c| c == "LeaveBreakoutRoom") },
                )
            };
            if done {
                break;
            }
            tick().await;
        }
        let (has_leave_cmd, backend_committed) = {
            let rec = Arc::clone(&recorded);
            let ab = Arc::clone(&h.active_backend);
            h.rt.block_on(async move {
                (
                    rec.lock().await.iter().any(|c| c == "LeaveBreakoutRoom"),
                    ab.read().await.is_some(),
                )
            })
        };
        let (preserved_ok, transient_cleared) = {
            let m = h.media.borrow();
            (
                m.active_breakout_rooms.len() == 1
                    && !m.breakout_plan.is_empty()
                    && m.breakout_room_names == vec!["Saved Breakout Name".to_string()]
                    && m.breakout_timers.len() == 1,
                m.current_poll_id.is_none() && m.wb_color_idx == 0,
            )
        };
        if !has_leave_cmd || !backend_committed || !preserved_ok || !transient_cleared {
            failures.push(format!(
                "R35.2: ReturnToMainRoom failed invariants (leave_cmd={has_leave_cmd}, committed={backend_committed}, preserved={preserved_ok}, cleared={transient_cleared})"
            ));
        }
        h.leave_btn.emit_clicked();
        for _ in 0..150 {
            let cleared = {
                let ab = Arc::clone(&h.active_backend);
                let pb = Arc::clone(&h.parked_main_backend);
                h.rt.block_on(async move { ab.read().await.is_none() && pb.read().await.is_none() })
            };
            if cleared {
                break;
            }
            tick().await;
        }
    }

    // R35.3: MeetingCommand routing & non-blocking RwLock read concurrency
    if should_run("R35.3") {
        *ran_cases += 1;
        let recorded = Arc::new(tokio::sync::Mutex::new(Vec::new()));
        let cmd_notify = Arc::new(tokio::sync::Notify::new());
        let create_poll_entered = Arc::new(AtomicBool::new(false));
        let create_poll_gate = Arc::new(tokio::sync::Notify::new());
        let mut spy = SpyBackend::plain(Arc::clone(&recorded), Arc::clone(&cmd_notify));
        spy.slow_create_poll_entered = Some(Arc::clone(&create_poll_entered));
        spy.slow_create_poll_gate = Some(Arc::clone(&create_poll_gate));
        let caps = spy.capabilities();
        {
            let ab = Arc::clone(&h.active_backend);
            h.rt.block_on(async move {
                *ab.write().await = Some(Box::new(spy));
            });
        }
        h.stack.set_visible_child_name("meeting");
        let _ = ui_tx
            .send(UiMsg::Conference(ConferenceEvent::StateChanged(
                ConferenceState::Connected,
            )))
            .await;
        let _ = ui_tx.send(UiMsg::CapabilitiesUpdated(caps)).await;
        for _ in 0..100 {
            if h.stack.visible_child_name().as_deref() == Some("meeting")
                && h.breakout_create_btn.is_sensitive()
            {
                break;
            }
            tick().await;
        }

        // Start a gated CreatePoll so `active_backend.read()` stays held across `.await`
        h.poll_question_entry.set_text("R35 Concurrent Poll?");
        h.poll_start_yn_btn.emit_clicked();
        for _ in 0..150 {
            if create_poll_entered.load(Ordering::SeqCst) {
                break;
            }
            tick().await;
        }
        if !create_poll_entered.load(Ordering::SeqCst) {
            failures.push("R35.3: CreatePoll did not reach SpyBackend::send_command".into());
        }

        // While CreatePoll is awaiting, a second RwLock read (`try_read` + RaiseHand) MUST NOT block!
        let try_read_ok = h.active_backend.try_read().is_ok();
        h.raise_hand_btn.emit_clicked();
        for _ in 0..150 {
            let has_rh = {
                let rec = Arc::clone(&recorded);
                h.rt.block_on(async move { rec.lock().await.iter().any(|c| c == "SetRaiseHand") })
            };
            if has_rh {
                break;
            }
            tick().await;
        }
        let concurrent_rh_ok = {
            let rec = Arc::clone(&recorded);
            h.rt.block_on(async move { rec.lock().await.iter().any(|c| c == "SetRaiseHand") })
        };
        create_poll_gate.notify_waiters();

        // Dispatch remaining MeetingCommand UI controls
        h.media.borrow_mut().current_poll_id = Some("poll-r35".into());
        h.poll_publish_btn.emit_clicked();
        h.poll_cancel_btn.emit_clicked();
        h.breakout_create_btn.emit_clicked();
        h.breakout_extend_btn.emit_clicked();
        h.breakout_broadcast_entry.set_text("R35 Broadcast");
        h.breakout_broadcast_btn.emit_clicked();
        h.breakout_close_all_btn.emit_clicked();
        h.chat_buffer.set_text("R35 Chat");
        h.chat_send_btn.emit_clicked();

        let expected = [
            "CreatePoll",
            "SetRaiseHand",
            "PublishPollResults",
            "CancelPoll",
            "CreateBreakoutRooms",
            "ExtendBreakoutDuration",
            "BroadcastBreakoutMessage",
            "CloseBreakoutRooms",
            "SendChat",
        ];
        for _ in 0..200 {
            let all_seen = {
                let rec = Arc::clone(&recorded);
                h.rt.block_on(async move {
                    let guard = rec.lock().await;
                    expected.iter().all(|k| guard.iter().any(|g| g == k))
                })
            };
            if all_seen {
                break;
            }
            tick().await;
        }
        let seen = {
            let rec = Arc::clone(&recorded);
            h.rt.block_on(async move { rec.lock().await.clone() })
        };
        let missing: Vec<&str> = expected
            .iter()
            .copied()
            .filter(|k| !seen.iter().any(|s| s == k))
            .collect();
        if !try_read_ok || !concurrent_rh_ok || !missing.is_empty() {
            failures.push(format!(
                "R35.3: MeetingCommand / RwLock verification failed (try_read={try_read_ok}, concurrent_rh={concurrent_rh_ok}, missing={missing:?}, seen={seen:?})"
            ));
        }
        h.leave_btn.emit_clicked();
        for _ in 0..150 {
            let cleared = {
                let ab = Arc::clone(&h.active_backend);
                h.rt.block_on(async move { ab.read().await.is_none() })
            };
            if cleared {
                break;
            }
            tick().await;
        }
    }

    // R35.4: Breakout room moderator commands route to parked_main_backend while in a breakout room
    if should_run("R35.4") {
        *ran_cases += 1;
        let main_recorded = Arc::new(tokio::sync::Mutex::new(Vec::new()));
        let main_notify = Arc::new(tokio::sync::Notify::new());
        let child_recorded = Arc::new(tokio::sync::Mutex::new(Vec::new()));
        let child_notify = Arc::new(tokio::sync::Notify::new());
        let main_spy = SpyBackend::plain(Arc::clone(&main_recorded), Arc::clone(&main_notify));
        let child_spy = SpyBackend::plain(Arc::clone(&child_recorded), Arc::clone(&child_notify));
        let caps = main_spy.capabilities();
        {
            let pb = Arc::clone(&h.parked_main_backend);
            let ab = Arc::clone(&h.active_backend);
            h.rt.block_on(async move {
                *pb.write().await = Some(Box::new(main_spy));
                *ab.write().await = Some(Box::new(child_spy));
            });
        }
        h.stack.set_visible_child_name("meeting");
        let _ = ui_tx
            .send(UiMsg::Conference(ConferenceEvent::StateChanged(
                ConferenceState::Connected,
            )))
            .await;
        let _ = ui_tx.send(UiMsg::CapabilitiesUpdated(caps)).await;
        for _ in 0..100 {
            if h.stack.visible_child_name().as_deref() == Some("meeting")
                && h.breakout_create_btn.is_sensitive()
            {
                break;
            }
            tick().await;
        }
        h.in_breakout_mode.store(true, Ordering::SeqCst);

        h.breakout_broadcast_entry
            .set_text("R35.4 Main Room Broadcast");
        h.breakout_broadcast_btn.emit_clicked();
        h.breakout_create_btn.emit_clicked();
        h.breakout_extend_btn.emit_clicked();
        h.breakout_close_all_btn.emit_clicked();

        let expected = [
            "BroadcastBreakoutMessage",
            "CreateBreakoutRooms",
            "ExtendBreakoutDuration",
            "CloseBreakoutRooms",
        ];
        for _ in 0..200 {
            let all_seen = {
                let rec = Arc::clone(&main_recorded);
                h.rt.block_on(async move {
                    let guard = rec.lock().await;
                    expected.iter().all(|k| guard.iter().any(|g| g == k))
                })
            };
            if all_seen {
                break;
            }
            tick().await;
        }
        let (main_seen, child_seen) = {
            let mr = Arc::clone(&main_recorded);
            let cr = Arc::clone(&child_recorded);
            h.rt.block_on(async move { (mr.lock().await.clone(), cr.lock().await.clone()) })
        };
        let missing: Vec<&str> = expected
            .iter()
            .copied()
            .filter(|k| !main_seen.iter().any(|s| s == k))
            .collect();
        if !missing.is_empty() || !child_seen.is_empty() {
            failures.push(format!(
                "R35.4: breakout moderator commands did not route strictly to parked_main_backend (missing={missing:?}, main_seen={main_seen:?}, child_seen={child_seen:?})"
            ));
        }

        h.leave_btn.emit_clicked();
        for _ in 0..150 {
            let cleared = {
                let ab = Arc::clone(&h.active_backend);
                let pb = Arc::clone(&h.parked_main_backend);
                h.rt.block_on(async move { ab.read().await.is_none() && pb.read().await.is_none() })
            };
            if cleared {
                break;
            }
            tick().await;
        }
    }

    // R35.5: Superseded ReturnToMainRoom (#1) recovers main_backend into active_backend when !in_breakout_mode
    if should_run("R35.5") {
        *ran_cases += 1;
        let part_entered = Arc::new(AtomicBool::new(false));
        let part_gate = Arc::new(tokio::sync::Notify::new());
        let mut slow_main = SpyBackend::plain(
            Arc::new(tokio::sync::Mutex::new(Vec::new())),
            Arc::new(tokio::sync::Notify::new()),
        );
        slow_main.slow_part = Some((
            Arc::new(std::sync::atomic::AtomicUsize::new(0)),
            Arc::clone(&part_entered),
            Arc::clone(&part_gate),
        ));
        let child_spy = SpyBackend::plain(
            Arc::new(tokio::sync::Mutex::new(Vec::new())),
            Arc::new(tokio::sync::Notify::new()),
        );

        let br2_hit = Arc::new(AtomicBool::new(false));
        let br2_hit_srv = Arc::clone(&br2_hit);
        let (fail_addr, fail_srv) = h.rt.block_on(async move {
            use tokio::io::{AsyncReadExt, AsyncWriteExt};
            let listener = tokio::net::TcpListener::bind("127.0.0.1:0")
                .await
                .expect("bind fail listener");
            let addr = listener.local_addr().unwrap();
            let h_srv = tokio::spawn(async move {
                while let Ok((mut s, _)) = listener.accept().await {
                    br2_hit_srv.store(true, Ordering::SeqCst);
                    let mut buf = [0u8; 1024];
                    let _ = s.read(&mut buf).await;
                    let _ = s
                        .write_all(b"HTTP/1.1 500 Internal Server Error\r\nContent-Length: 4\r\nConnection: close\r\n\r\nfail")
                        .await;
                }
            });
            (addr, h_srv)
        });

        {
            let pb = Arc::clone(&h.parked_main_backend);
            let ab = Arc::clone(&h.active_backend);
            h.rt.block_on(async move {
                *pb.write().await = Some(Box::new(slow_main));
                *ab.write().await = Some(Box::new(child_spy));
            });
        }
        h.stack.set_visible_child_name("meeting");
        let _ = ui_tx
            .send(UiMsg::Conference(ConferenceEvent::StateChanged(
                ConferenceState::Connected,
            )))
            .await;
        tick().await;
        h.in_breakout_mode.store(true, Ordering::SeqCst);

        // 1. Trigger ReturnToMainRoom #1 and wait until it pauses inside `participants()`
        let _ = ui_tx.send(UiMsg::ReturnToMainRoom).await;
        for _ in 0..200 {
            if part_entered.load(Ordering::SeqCst) {
                break;
            }
            tick().await;
        }
        if !part_entered.load(Ordering::SeqCst) {
            failures.push(
                "R35.5: ReturnToMainRoom #1 never entered SlowReturnMainBackend::participants()"
                    .into(),
            );
        }

        // 2. Supersede with SwitchToBreakoutRoom #2 (fails on HTTP 500 -> triggers ReturnToMainRoom #2)
        let _ = ui_tx
            .send(UiMsg::SwitchToBreakoutRoom {
                room_name: "Fail Breakout #2".into(),
                join_url: format!("http://{fail_addr}/b/fail-br-35-5"),
            })
            .await;
        for _ in 0..200 {
            if br2_hit.load(Ordering::SeqCst) && !h.in_breakout_mode.load(Ordering::SeqCst) {
                break;
            }
            tick().await;
        }
        if !br2_hit.load(Ordering::SeqCst) || h.in_breakout_mode.load(Ordering::SeqCst) {
            failures.push(format!(
                "R35.5: failing SwitchToBreakoutRoom #2 + ReturnToMainRoom #2 did not settle (br2_hit={}, in_br={})",
                br2_hit.load(Ordering::SeqCst),
                h.in_breakout_mode.load(Ordering::SeqCst),
            ));
        }

        // 3. Release ReturnToMainRoom #1 gate -> superseded task must recover `main_backend` into `active_backend`!
        part_gate.notify_waiters();
        let mut recovered = false;
        for _ in 0..200 {
            let (active_some, parked_none) = {
                let ab = Arc::clone(&h.active_backend);
                let pb = Arc::clone(&h.parked_main_backend);
                h.rt.block_on(async move { (ab.read().await.is_some(), pb.read().await.is_none()) })
            };
            if active_some && parked_none {
                recovered = true;
                break;
            }
            tick().await;
        }
        fail_srv.abort();
        if !recovered {
            let (active_some, parked_none) = {
                let ab = Arc::clone(&h.active_backend);
                let pb = Arc::clone(&h.parked_main_backend);
                h.rt.block_on(async move { (ab.read().await.is_some(), pb.read().await.is_none()) })
            };
            failures.push(format!(
                "R35.5: superseded ReturnToMainRoom #1 orphaned main_backend (active_some={active_some}, parked_none={parked_none})"
            ));
        }

        h.leave_btn.emit_clicked();
        for _ in 0..150 {
            let cleared = {
                let ab = Arc::clone(&h.active_backend);
                let pb = Arc::clone(&h.parked_main_backend);
                h.rt.block_on(async move { ab.read().await.is_none() && pb.read().await.is_none() })
            };
            if cleared {
                break;
            }
            tick().await;
        }
    }
}
