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
        let m = self.media.borrow();
        let lobby_count = m
            .participant_meta
            .values()
            .filter(|(_, _, in_lobby)| *in_lobby)
            .count();
        crate::ui_helpers::sync_lobby_guest_badge(
            &self.meeting.people_dock_btn,
            &self.meeting.more_btn,
            self.can_moderate.get(),
            lobby_count,
            m.has_unread_poll,
        );
    }

    /// Single source of truth for Breakouts sidebar phase visibility (Setup vs. Active Rooms)
    /// and protocol-specific moderator controls (duration, free-join, extend, broadcast).
    pub(crate) fn sync_breakout_phase_visibility(&self) {
        let can_ctrl = self.can_breakout_control.get();
        let rooms_empty = self.active_breakout_rooms.borrow().is_empty();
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
                        if let Some(backend) = b.lock().await.as_ref()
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

#[allow(clippy::too_many_arguments)]
pub(crate) async fn abort_and_clear_session_slots(
    gen_ref: &AtomicU64,
    expected_gen: u64,
    in_br_slot: &AtomicBool,
    av_neg_slot: &std::sync::Mutex<Option<tokio::task::JoinHandle<()>>>,
    av_act_slot: &std::sync::Mutex<Option<tokio::task::JoinHandle<()>>>,
    as_init_slot: &std::sync::Mutex<Option<tokio::task::JoinHandle<()>>>,
    br_task_slot: &tokio::sync::Mutex<Option<tokio::task::JoinHandle<()>>>,
    main_task_slot: &tokio::sync::Mutex<Option<tokio::task::JoinHandle<()>>>,
    vsr_slot: &tokio::sync::Mutex<Option<tokio::task::JoinHandle<()>>>,
    nice_slot: &tokio::sync::Mutex<Option<NiceIceSession>>,
    offer_slot: &tokio::sync::Mutex<Option<conflux_sfb::AppSharingOffer>>,
    msis_slot: &tokio::sync::Mutex<HashMap<u32, String>>,
    labels_slot: &tokio::sync::Mutex<HashMap<u32, String>>,
    br_slot: &tokio::sync::Mutex<Option<Arc<dyn BreakoutController>>>,
    polls_slot: &tokio::sync::Mutex<Option<Arc<dyn PollController>>>,
) -> bool {
    let still_owner = || gen_ref.load(Ordering::SeqCst) == expected_gen;
    if !still_owner() {
        return false;
    }
    in_br_slot.store(false, Ordering::SeqCst);
    if let Ok(mut g) = av_neg_slot.lock() {
        if !still_owner() {
            return false;
        }
        if let Some(h) = g.take() {
            h.abort();
        }
    }
    if let Ok(mut g) = av_act_slot.lock() {
        if !still_owner() {
            return false;
        }
        if let Some(h) = g.take() {
            h.abort();
        }
    }
    if let Ok(mut g) = as_init_slot.lock() {
        if !still_owner() {
            return false;
        }
        if let Some(h) = g.take() {
            h.abort();
        }
    }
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
    {
        let mut g = vsr_slot.lock().await;
        if !still_owner() {
            return false;
        }
        if let Some(h) = g.take() {
            h.abort();
        }
    }
    {
        let taken_nice = {
            let mut g = nice_slot.lock().await;
            if !still_owner() {
                return false;
            }
            g.take()
        };
        if let Some(nice) = taken_nice {
            let _ = tokio::task::spawn_blocking(move || drop(nice)).await;
        }
    }
    {
        let mut g = offer_slot.lock().await;
        if !still_owner() {
            return false;
        }
        *g = None;
    }
    {
        let mut g = msis_slot.lock().await;
        if !still_owner() {
            return false;
        }
        g.clear();
    }
    {
        let mut g = labels_slot.lock().await;
        if !still_owner() {
            return false;
        }
        g.clear();
    }
    {
        let mut g = br_slot.lock().await;
        if !still_owner() {
            return false;
        }
        *g = None;
    }
    {
        let mut g = polls_slot.lock().await;
        if !still_owner() {
            return false;
        }
        *g = None;
    }
    still_owner()
}

/// Atomically checks `session_gen` inside `parked_slot.lock()` before re-parking `backend`.
/// If the session already ended, calls `backend.leave().await` outside the lock so `Leave` never
/// leaks a zombie backend in `parked_slot`.
pub(crate) async fn repark_or_leave(
    parked_slot: &tokio::sync::Mutex<Option<Box<dyn conflux_core::MeetingBackend>>>,
    session_gen: &AtomicU64,
    expected_gen: u64,
    backend: Box<dyn conflux_core::MeetingBackend>,
) {
    let stale = {
        let mut parked_g = parked_slot.lock().await;
        if session_gen.load(Ordering::SeqCst) == expected_gen {
            *parked_g = Some(backend);
            None
        } else {
            Some(backend)
        }
    };
    if let Some(mut stale_b) = stale {
        let _ = stale_b.leave().await;
    }
}

/// Validates a server-supplied breakout `join_url` before switching backends.
///
/// Prevents SSRF and cross-protocol pivots by rejecting link-local/unspecified hosts globally
/// and enforcing exact origin + `protocol_id` parity whenever `main_scope` is recorded.
pub(crate) fn validate_breakout_join_url(
    main_scope: Option<&(String, String)>,
    join_url: &str,
) -> Result<(), String> {
    let parsed_origin = conflux_common::derive_http_origin(join_url)
        .ok_or_else(|| "Refused invalid breakout room URL".to_string())?;
    let authority = parsed_origin.split("://").nth(1).unwrap_or("");
    let host = if let Some(rest) = authority.strip_prefix('[') {
        rest.split(']').next().unwrap_or("")
    } else {
        authority.split(':').next().unwrap_or("")
    };
    if conflux_common::is_link_local_or_unspecified_host(host) {
        return Err("Refused unsafe breakout room host".to_string());
    }
    if let Some((main_origin, main_proto)) = main_scope {
        if !conflux_common::is_same_origin(main_origin, &parsed_origin) {
            return Err("Refused cross-origin breakout room URL".to_string());
        }
        let detected = conflux_core::default_registry()
            .detect(join_url)
            .map(|p| p.protocol_id());
        if detected != Some(main_proto.as_str()) {
            return Err("Refused cross-protocol breakout room URL".to_string());
        }
    }
    Ok(())
}

#[cfg(test)]
mod r18_tests {
    use super::{
        abort_and_clear_session_slots, can_commit_breakout_transition,
        cleanup_failed_join_forwarder, validate_breakout_join_url,
    };

    #[test]
    fn rejects_cross_origin_and_cross_protocol_breakout_urls() {
        let scope = ("https://bbb.example.org".to_string(), "bbb".to_string());
        let jitsi_scope = (
            conflux_common::derive_http_origin("jitsi://meet.example.com/standup").unwrap(),
            "jitsi".to_string(),
        );
        assert!(
            validate_breakout_join_url(
                Some(&jitsi_scope),
                "jitsi://meet.example.com/room1?jwt=abc"
            )
            .is_ok(),
            "custom-domain jitsi:// breakout URL on the same host must be accepted"
        );
        assert!(
            validate_breakout_join_url(
                Some(&scope),
                "https://bbb.example.org/html5client/join?sessionToken=abc"
            )
            .is_ok()
        );
        assert!(
            validate_breakout_join_url(
                Some(&scope),
                "http://127.0.0.1:8080/html5client/join?sessionToken=abc"
            )
            .is_err()
        );
        assert!(
            validate_breakout_join_url(
                Some(&scope),
                "https://evil.example.org/html5client/join?sessionToken=abc"
            )
            .is_err()
        );
        assert!(
            validate_breakout_join_url(Some(&scope), "https://bbb.example.org/invited.sf?id=123")
                .is_err()
        );
        assert!(
            validate_breakout_join_url(None, "http://169.254.169.254/latest/meta-data/").is_err()
        );
    }
    use std::collections::HashMap;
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
        let av_neg = Arc::new(std::sync::Mutex::new(None));
        let av_act = Arc::new(std::sync::Mutex::new(None));
        let as_init = Arc::new(std::sync::Mutex::new(None));
        let br_task = Arc::new(tokio::sync::Mutex::new(None));
        let main_task = Arc::new(tokio::sync::Mutex::new(None));
        let vsr_task = Arc::new(tokio::sync::Mutex::new(None));
        let nice_slot = Arc::new(tokio::sync::Mutex::new(None));
        let offer_slot = Arc::new(tokio::sync::Mutex::new(None));
        let msis_slot = Arc::new(tokio::sync::Mutex::new(HashMap::new()));
        let labels_slot = Arc::new(tokio::sync::Mutex::new(HashMap::new()));
        let br_slot = Arc::new(tokio::sync::Mutex::new(None));
        let polls_slot = Arc::new(tokio::sync::Mutex::new(None));

        let hold_br = br_task.lock().await;
        let cleanup_fut = tokio::spawn({
            let gen_c = Arc::clone(&session_gen);
            let in_br_c = Arc::clone(&in_br);
            let av_c = Arc::clone(&av_neg);
            let av_act_c = Arc::clone(&av_act);
            let as_c = Arc::clone(&as_init);
            let br_t_c = Arc::clone(&br_task);
            let main_t_c = Arc::clone(&main_task);
            let vsr_c = Arc::clone(&vsr_task);
            let nice_c = Arc::clone(&nice_slot);
            let offer_c = Arc::clone(&offer_slot);
            let msis_c = Arc::clone(&msis_slot);
            let labels_c = Arc::clone(&labels_slot);
            let br_s_c = Arc::clone(&br_slot);
            let polls_c = Arc::clone(&polls_slot);
            async move {
                abort_and_clear_session_slots(
                    &gen_c, 1, &in_br_c, &av_c, &av_act_c, &as_c, &br_t_c, &main_t_c, &vsr_c,
                    &nice_c, &offer_c, &msis_c, &labels_c, &br_s_c, &polls_c,
                )
                .await
            }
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
}
