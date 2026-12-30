use super::*;

impl AppContext {
    /// Programmatically syncs the View menu layout radio button without persisting
    /// `settings.default_layout` or closing unrelated popovers.
    pub(crate) fn sync_layout_radio(&self, mode: LayoutMode) {
        self.programmatic_layout.set(true);
        match mode {
            LayoutMode::Gallery => self.header.gallery_mode_btn.set_active(true),
            LayoutMode::Speaker => self.header.speaker_mode_btn.set_active(true),
            LayoutMode::TopStrip => self.header.top_strip_btn.set_active(true),
            LayoutMode::StripLeft => self.header.strip_left_btn.set_active(true),
            LayoutMode::SideBySide => self.header.side_by_side_btn.set_active(true),
            LayoutMode::Focus => self.header.focus_mode_btn.set_active(true),
        }
        self.programmatic_layout.set(false);
    }

    pub(crate) fn sync_lobby_guest_badge(&self) {
        let proj = self
            .media
            .borrow()
            .active
            .dock_projection(self.can_moderate.get());
        crate::ui_helpers::sync_lobby_guest_badge(
            &self.meeting.people_dock_btn,
            &self.meeting.more_btn,
            self.can_moderate.get(),
            proj.lobby_guest_count,
            proj.polls_unread,
        );
    }

    /// Single source of truth for Breakouts sidebar phase visibility (Setup vs. Active Rooms)
    /// and protocol-specific moderator controls (duration, free-join, extend, broadcast).
    pub(crate) fn sync_breakout_phase_visibility(&self) {
        let can_ctrl = self.can_breakout_control.get();
        let rooms_empty = self.media.borrow().active_breakout_rooms.is_empty();
        let show_setup = can_ctrl && rooms_empty;
        let show_active = can_ctrl && !rooms_empty;

        self.meeting.breakout_setup_box.set_visible(show_setup);
        self.meeting
            .breakout_duration_row
            .set_visible(show_setup && self.can_breakout_duration.get());
        self.meeting
            .breakout_free_join_check
            .set_visible(show_setup && self.can_breakout_free_join.get());
        self.meeting.breakout_names_box.set_visible(show_setup);

        self.meeting
            .breakout_active_controls_box
            .set_visible(show_active);
        self.meeting
            .breakout_extend_btn
            .set_visible(show_active && self.can_breakout_duration.get());
        self.meeting
            .breakout_broadcast_row
            .set_visible(show_active && self.can_breakout_broadcast.get());

        // Hide the "No active breakout rooms" placeholder during moderator setup so the setup
        // form and Assign Attendees list stay clean; viewers and active rooms always see the list.
        self.meeting
            .breakouts_list
            .set_visible(!can_ctrl || !rooms_empty);
    }

    /// Rebuilds the quick-reaction popover buttons to match the active protocol's official
    /// client emoji palette (`Capabilities::reaction_emojis`), arranging up to 6 emojis per row.
    pub(crate) fn rebuild_reaction_buttons(&self, emojis: &[&str]) {
        while let Some(child) = self.meeting.reactions_grid.first_child() {
            self.meeting.reactions_grid.remove(&child);
        }
        for chunk in emojis.chunks(6) {
            let row = gtk4::Box::builder()
                .orientation(gtk4::Orientation::Horizontal)
                .spacing(4)
                .build();
            for &emoji in chunk {
                let btn = gtk4::Button::builder()
                    .label(emoji)
                    .focus_on_click(false)
                    .css_classes(["flat", "reaction-emoji-btn"])
                    .build();
                let backend_r = Arc::clone(&self.active_backend);
                let tx_r = self.ui_tx.clone();
                let sgen_r = Arc::clone(&self.session_gen);
                let rt_r = Arc::clone(&self.rt);
                let reactions_pop_btn = self.meeting.reactions_btn.clone();
                let media_r = Rc::clone(&self.media);
                let self_rx_badge = self.meeting.local_preview_reaction_badge.clone();
                let name_r = self.prejoin.name_entry.clone();
                let em = emoji.to_string();
                btn.connect_clicked(move |_| {
                    reactions_pop_btn.popdown();
                    let local_name = name_r.text().trim().to_string();
                    {
                        let mut m = media_r.borrow_mut();
                        let sid = m.self_participant_id.clone().unwrap_or_default();
                        let resolved_name = if local_name.is_empty() {
                            m.local_display_name.clone()
                        } else {
                            local_name
                        };
                        m.set_active_reaction(&sid, &resolved_name, &em, false);
                    }
                    self_rx_badge.set_text(&em);
                    self_rx_badge.set_visible(true);
                    let b = Arc::clone(&backend_r);
                    let tx_r = tx_r.clone();
                    let em = em.clone();
                    let sgen = sgen_r.load(Ordering::SeqCst);
                    rt_r.spawn(async move {
                        if let Some(backend) = b.read().await.as_ref()
                            && let Err(e) = backend.send_reaction(&em).await
                        {
                            tracing::error!(error = %e, "Failed to send reaction");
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
                row.append(&btn);
            }
            self.meeting.reactions_grid.append(&row);
        }
    }
}

pub(crate) async fn cleanup_failed_join_forwarder(
    fwd_abort: &tokio::task::AbortHandle,
    main_task_slot: &tokio::sync::Mutex<Option<tokio::task::JoinHandle<()>>>,
    session_gen: &AtomicU64,
    my_gen: u64,
) {
    fwd_abort.abort();
    let mut slot = main_task_slot.lock().await;
    if session_gen.load(Ordering::SeqCst) == my_gen
        && let Some(h) = slot.take()
    {
        h.abort();
    }
}

pub(crate) fn can_commit_breakout_transition(
    session_gen: &AtomicU64,
    expected_session_gen: u64,
    breakout_gen: &AtomicU64,
    expected_breakout_gen: u64,
) -> bool {
    session_gen.load(Ordering::SeqCst) == expected_session_gen
        && breakout_gen.load(Ordering::SeqCst) == expected_breakout_gen
}

pub(crate) async fn abort_and_clear_session_slots(
    gen_ref: &AtomicU64,
    expected_gen: u64,
    in_br_slot: &AtomicBool,
    br_task_slot: &tokio::sync::Mutex<Option<tokio::task::JoinHandle<()>>>,
    main_task_slot: &tokio::sync::Mutex<Option<tokio::task::JoinHandle<()>>>,
) -> bool {
    let still_owner = || gen_ref.load(Ordering::SeqCst) == expected_gen;
    if !still_owner() {
        return false;
    }
    in_br_slot.store(false, Ordering::SeqCst);
    {
        let mut g = br_task_slot.lock().await;
        if !still_owner() {
            return false;
        }
        if let Some(h) = g.take() {
            h.abort();
        }
    }
    {
        let mut g = main_task_slot.lock().await;
        if !still_owner() {
            return false;
        }
        if let Some(h) = g.take() {
            h.abort();
        }
    }
    still_owner()
}

/// Dispatches a main-room breakout moderator command (`CreateBreakoutRooms`,
/// `ExtendBreakoutDuration`, `CloseBreakoutRooms`, `BroadcastBreakoutMessage`, or
/// `MoveParticipantToBreakout`) to the parked main-room backend when the user is currently
/// inside a breakout room, falling back to `active_backend` otherwise.
pub(crate) async fn dispatch_main_room_breakout_command(
    active_backend: &tokio::sync::RwLock<Option<Box<dyn conflux_core::MeetingBackend>>>,
    parked_main_backend: &tokio::sync::RwLock<Option<Box<dyn conflux_core::MeetingBackend>>>,
    cmd: conflux_core::MeetingCommand,
) -> Option<conflux_core::CoreResult<()>> {
    let parked_g = parked_main_backend.read().await;
    if let Some(main_b) = parked_g.as_ref() {
        return Some(main_b.send_command(cmd).await);
    }
    drop(parked_g);
    let active_g = active_backend.read().await;
    if let Some(active_b) = active_g.as_ref() {
        return Some(active_b.send_command(cmd).await);
    }
    None
}

/// Outcome of [`repark_or_leave`] when a stale breakout return yields control of `main_backend`.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum ReparkOutcome {
    Reparked,
    RestoredToActive,
    LeftStale,
}

/// Atomically checks `session_gen` and `in_breakout_mode` inside `parked_slot.write()` +
/// `active_slot.write()` before deciding whether to re-park `backend`, recover it into
/// `active_slot` (when a superseded `Switch` failed and a subsequent `Return` left both slots
/// empty), or call `backend.leave().await` outside the lock so `Leave` never leaks a zombie.
pub(crate) async fn repark_or_leave(
    active_slot: &tokio::sync::RwLock<Option<Box<dyn conflux_core::MeetingBackend>>>,
    parked_slot: &tokio::sync::RwLock<Option<Box<dyn conflux_core::MeetingBackend>>>,
    in_breakout_mode: &std::sync::atomic::AtomicBool,
    session_gen: &AtomicU64,
    expected_gen: u64,
    backend: Box<dyn conflux_core::MeetingBackend>,
) -> ReparkOutcome {
    let decision = {
        let mut parked_g = parked_slot.write().await;
        let mut active_g = active_slot.write().await;
        if session_gen.load(Ordering::SeqCst) != expected_gen {
            Err(backend)
        } else if in_breakout_mode.load(Ordering::SeqCst) {
            if parked_g.is_none() {
                *parked_g = Some(backend);
                Ok(ReparkOutcome::Reparked)
            } else {
                Err(backend)
            }
        } else if active_g.is_none() && parked_g.is_none() {
            *active_g = Some(backend);
            Ok(ReparkOutcome::RestoredToActive)
        } else {
            Err(backend)
        }
    };
    match decision {
        Ok(outcome) => outcome,
        Err(mut stale_b) => {
            let _ = stale_b.leave().await;
            ReparkOutcome::LeftStale
        }
    }
}

/// Calls [`repark_or_leave`] and, when an orphaned `main_backend` was recovered straight into
/// `active_slot` (e.g. a superseded `Return` followed by a failed `Switch` + empty `Return`),
/// restarts its WebRTC media and notifies the server of breakout exit cleanly.
pub(crate) async fn repark_or_recover_main_backend(
    active_slot: &tokio::sync::RwLock<Option<Box<dyn conflux_core::MeetingBackend>>>,
    parked_slot: &tokio::sync::RwLock<Option<Box<dyn conflux_core::MeetingBackend>>>,
    in_br_flag: &std::sync::atomic::AtomicBool,
    session: (&AtomicU64, u64),
    ret_ws_gen_ref: &AtomicU64,
    tx_ret: &async_channel::Sender<crate::state::UiMsg>,
    main_backend: Box<dyn conflux_core::MeetingBackend>,
) {
    let (ret_gen_ref, expected_ret_gen) = session;
    if repark_or_leave(
        active_slot,
        parked_slot,
        in_br_flag,
        ret_gen_ref,
        expected_ret_gen,
        main_backend,
    )
    .await
        != ReparkOutcome::RestoredToActive
    {
        return;
    }
    if ret_gen_ref.load(Ordering::SeqCst) != expected_ret_gen || in_br_flag.load(Ordering::SeqCst) {
        return;
    }
    let ws_gen = ret_ws_gen_ref.fetch_add(1, Ordering::SeqCst) + 1;
    let active_g = active_slot.read().await;
    let Some(main_b) = active_g.as_ref() else {
        return;
    };
    match main_b.start_webrtc_media().await {
        Ok(Some(bridge)) => {
            let _ = tx_ret
                .send(crate::state::UiMsg::WebRtcMediaReady {
                    start_gen: ws_gen,
                    bridge,
                })
                .await;
        }
        Ok(None) | Err(_) => {
            let _ = tx_ret
                .send(crate::state::UiMsg::WebRtcMediaFailed { start_gen: ws_gen })
                .await;
        }
    }
    let _ = main_b
        .send_command(conflux_core::MeetingCommand::LeaveBreakoutRoom)
        .await;
}

/// Validates a server-supplied breakout `join_url` via `ProtocolRegistry` before switching
/// backends (rejects link-local/unspecified hosts and enforces origin + protocol parity).
pub(crate) fn validate_breakout_join_url(
    main_url: Option<&str>,
    join_url: &str,
) -> Result<(), String> {
    crate::registry::default_registry().validate_breakout_join_url(main_url, join_url)
}

#[cfg(test)]
mod r18_tests {
    use super::{
        ReparkOutcome, abort_and_clear_session_slots, can_commit_breakout_transition,
        cleanup_failed_join_forwarder, repark_or_leave, validate_breakout_join_url,
    };

    #[test]
    fn rejects_cross_origin_and_cross_protocol_breakout_urls() {
        let bbb_main = "https://bbb.example.org/b/main-room";
        let jitsi_main = "jitsi://meet.example.com/standup";
        assert!(
            validate_breakout_join_url(Some(jitsi_main), "jitsi://meet.example.com/room1?jwt=abc")
                .is_ok(),
            "custom-domain jitsi:// breakout URL on the same host must be accepted"
        );
        assert!(
            validate_breakout_join_url(
                Some(bbb_main),
                "https://bbb.example.org/html5client/join?sessionToken=abc"
            )
            .is_ok()
        );
        assert!(
            validate_breakout_join_url(
                Some(bbb_main),
                "http://127.0.0.1:8080/html5client/join?sessionToken=abc"
            )
            .is_err()
        );
        assert!(
            validate_breakout_join_url(
                Some(bbb_main),
                "https://evil.example.org/html5client/join?sessionToken=abc"
            )
            .is_err()
        );
        assert!(
            validate_breakout_join_url(Some(bbb_main), "https://bbb.example.org/invited.sf?id=123")
                .is_err()
        );
        assert!(
            validate_breakout_join_url(None, "http://169.254.169.254/latest/meta-data/").is_err()
        );
    }
    use std::sync::Arc;
    use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};

    #[tokio::test]
    async fn r18_3_stale_join_error_cleanup_must_not_abort_newer_forwarder() {
        let session_gen = AtomicU64::new(1);
        let main_task_slot: tokio::sync::Mutex<Option<tokio::task::JoinHandle<()>>> =
            tokio::sync::Mutex::new(None);

        let fwd1 = tokio::spawn(std::future::pending::<()>());
        let fwd1_abort = fwd1.abort_handle();
        *main_task_slot.lock().await = Some(fwd1);

        session_gen.store(2, Ordering::SeqCst);
        let fwd2 = tokio::spawn(std::future::pending::<()>());
        let fwd2_abort = fwd2.abort_handle();
        if let Some(prev) = main_task_slot.lock().await.replace(fwd2) {
            prev.abort();
        }

        cleanup_failed_join_forwarder(&fwd1_abort, &main_task_slot, &session_gen, 1).await;
        tokio::task::yield_now().await;

        let slot = main_task_slot.lock().await;
        let still_present = slot.is_some();
        let still_alive = slot.as_ref().is_some_and(|h| !h.is_finished());
        drop(slot);
        fwd2_abort.abort();

        assert!(
            still_present && still_alive,
            "R18.3: stale Join #1 error cleanup stole/aborted Join #2's active forwarder (present={still_present}, alive={still_alive})"
        );
    }

    #[test]
    fn r19_3_stale_breakout_join_must_not_commit_after_return_to_main_room() {
        let session_gen = AtomicU64::new(1);
        let breakout_gen = AtomicU64::new(1);
        assert!(can_commit_breakout_transition(
            &session_gen,
            1,
            &breakout_gen,
            1
        ));
        breakout_gen.fetch_add(1, Ordering::SeqCst);
        assert!(
            !can_commit_breakout_transition(&session_gen, 1, &breakout_gen, 1),
            "R19.3: abandoned SwitchToBreakoutRoom(br_gen=1) must NOT commit over ReturnToMainRoom(br_gen=2)"
        );
    }

    #[tokio::test]
    async fn r21_3_cleanup_session_on_exit_must_not_abort_newer_session_slots() {
        let session_gen = Arc::new(AtomicU64::new(1));
        let in_br = Arc::new(AtomicBool::new(false));
        let br_task = Arc::new(tokio::sync::Mutex::new(None));
        let main_task = Arc::new(tokio::sync::Mutex::new(None));

        let hold_br = br_task.lock().await;
        let cleanup_fut = tokio::spawn({
            let gen_c = Arc::clone(&session_gen);
            let in_br_c = Arc::clone(&in_br);
            let br_t_c = Arc::clone(&br_task);
            let main_t_c = Arc::clone(&main_task);
            async move { abort_and_clear_session_slots(&gen_c, 1, &in_br_c, &br_t_c, &main_t_c).await }
        });
        tokio::task::yield_now().await;

        session_gen.store(2, Ordering::SeqCst);
        let fwd2 = tokio::spawn(std::future::pending::<()>());
        let fwd2_abort = fwd2.abort_handle();
        *main_task.lock().await = Some(fwd2);

        drop(hold_br);
        let _ = cleanup_fut.await;
        tokio::task::yield_now().await;

        let slot = main_task.lock().await;
        let still_present = slot.is_some();
        let still_alive = slot.as_ref().is_some_and(|h| !h.is_finished());
        drop(slot);
        fwd2_abort.abort();

        assert!(
            still_present && still_alive,
            "R21.3: delayed cleanup_session_on_exit aborted Session #2's main_task forwarder (present={still_present}, alive={still_alive})"
        );
    }

    struct DummyMainBackend {
        left_called: Arc<AtomicBool>,
        ev_tx: tokio::sync::broadcast::Sender<conflux_core::ConferenceEvent>,
    }

    impl DummyMainBackend {
        fn new(left_called: Arc<AtomicBool>) -> Self {
            let (ev_tx, _) = tokio::sync::broadcast::channel(4);
            Self { left_called, ev_tx }
        }
    }

    impl conflux_core::MeetingBackend for DummyMainBackend {
        fn protocol_id(&self) -> &'static str {
            "bbb"
        }
        fn display_name(&self) -> &'static str {
            "BBB Test"
        }
        fn capabilities(&self) -> conflux_core::Capabilities {
            conflux_core::Capabilities::default()
        }
        fn subscribe(&self) -> tokio::sync::broadcast::Receiver<conflux_core::ConferenceEvent> {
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
            self.left_called.store(true, Ordering::SeqCst);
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
            Box::pin(async { Vec::new() })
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
            Box::pin(async { Ok(None) })
        }
    }

    #[tokio::test]
    async fn repark_or_leave_restores_main_backend_to_active_when_not_in_breakout_and_slots_empty()
    {
        let active_slot: tokio::sync::RwLock<Option<Box<dyn conflux_core::MeetingBackend>>> =
            tokio::sync::RwLock::new(None);
        let parked_slot: tokio::sync::RwLock<Option<Box<dyn conflux_core::MeetingBackend>>> =
            tokio::sync::RwLock::new(None);
        let in_br = AtomicBool::new(false);
        let session_gen = AtomicU64::new(7);
        let left_called = Arc::new(AtomicBool::new(false));

        // Return #1 superseded by failed Switch #2 + Return #2 (`!in_br`, both slots None):
        // main_backend MUST be restored into `active_slot`, NOT trapped in `parked_slot`.
        let outcome = repark_or_leave(
            &active_slot,
            &parked_slot,
            &in_br,
            &session_gen,
            7,
            Box::new(DummyMainBackend::new(Arc::clone(&left_called))),
        )
        .await;
        assert_eq!(outcome, ReparkOutcome::RestoredToActive);
        assert!(active_slot.read().await.is_some());
        assert!(parked_slot.read().await.is_none());
        assert!(!left_called.load(Ordering::SeqCst));

        // While actively in breakout (`in_br == true`), repark goes back to `parked_slot`.
        in_br.store(true, Ordering::SeqCst);
        let left_park = Arc::new(AtomicBool::new(false));
        let outcome2 = repark_or_leave(
            &active_slot,
            &parked_slot,
            &in_br,
            &session_gen,
            7,
            Box::new(DummyMainBackend::new(Arc::clone(&left_park))),
        )
        .await;
        assert_eq!(outcome2, ReparkOutcome::Reparked);
        assert!(parked_slot.read().await.is_some());
        assert!(!left_park.load(Ordering::SeqCst));

        // Stale session_gen leaves the backend instead of reparking/restoring.
        let left_stale = Arc::new(AtomicBool::new(false));
        let outcome3 = repark_or_leave(
            &active_slot,
            &parked_slot,
            &in_br,
            &session_gen,
            6,
            Box::new(DummyMainBackend::new(Arc::clone(&left_stale))),
        )
        .await;
        assert_eq!(outcome3, ReparkOutcome::LeftStale);
        assert!(left_stale.load(Ordering::SeqCst));
    }
}
