#![allow(unused_variables, unused_imports)]
use super::*;

pub(super) async fn run_rounds_6_9(
    h: &TestHarnessHandles,
    failures: &mut Vec<String>,
    ran_cases: &mut usize,
) {
    let ui_tx_u = h.ui_tx.clone();
    let media_u = Rc::clone(&h.media);
    let stack_u = h.stack.clone();
    let polls_dock_u = h.polls_dock_btn.clone();
    let show_sidebar_u = h.show_sidebar_check.clone();
    let toast_u = h.reaction_toast_label.clone();
    let stage_u = h.stage_container.clone();
    let video_pic_u = h.video_picture.clone();
    let local_prev_u = h.local_preview_frame.clone();
    let layout_btn_u = h.layout_btn.clone();
    let in_br_u = Arc::clone(&h.in_breakout_mode);
    let active_backend_u = Arc::clone(&h.active_backend);
    let rt_u = Arc::clone(&h.rt);
    let sidebar_u = h.sidebar.clone();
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
    let tick = || async {
        glib::timeout_future(std::time::Duration::from_millis(60)).await;
    };
    // ROUND 6 UX REGRESSION TESTS (R6.1 - R6.4)
    // =========================================================================

    // R6.1: SwitchToBreakoutRoom & ReturnToMainRoom must preserve connected_since & breakout_timers
    if crate::test_harness::ux_should_run("R6.1") {
        *ran_cases += 1;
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
            failures
                .push("R6.1e: Joining second breakout room lost breakout_active_deadline".into());
        }
        drop(hold);
        let _ = ui_tx_u.send(UiMsg::ReturnToMainRoom).await;
        tick().await;
        in_br_u.store(false, std::sync::atomic::Ordering::SeqCst);
    }

    // R6.2: Breakout room connection failure must show error toast instead of silent snap-back
    if crate::test_harness::ux_should_run("R6.2") {
        *ran_cases += 1;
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
    if crate::test_harness::ux_should_run("R6.3") {
        *ran_cases += 1;
        stack_u.set_visible_child_name("meeting");
        media_u.borrow_mut().stage_content_active = false;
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
    if crate::test_harness::ux_should_run("R6.4") {
        *ran_cases += 1;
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
    if crate::test_harness::ux_should_run("R7.1") {
        *ran_cases += 1;
        stack_u.set_visible_child_name("meeting");
        {
            let mut m = media_u.borrow_mut();
            m.stage_content_active = false;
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
        if stats_txt == "Screen Share: Inactive" || !stats_txt.contains("Alice (Screen Share)") {
            failures.push(format!(
                    "R7.1: Connection & Call Stats reported {:?} while viewing remote WebRTC screen share",
                    stats_txt
                ));
        }
    }

    // R7.2: ConferenceEvent::ScreenShareStopped must remove "{name} (Screen Share)" tiles and prune pinned_ssrcs
    if crate::test_harness::ux_should_run("R7.2") {
        *ran_cases += 1;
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
    if crate::test_harness::ux_should_run("R7.3") {
        *ran_cases += 1;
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
    if crate::test_harness::ux_should_run("R7.5") {
        *ran_cases += 1;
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
    if crate::test_harness::ux_should_run("R8.2") {
        *ran_cases += 1;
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
            m.stage_content_active = false;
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
            if w.has_css_class("name-pill") {
                if let Ok(lbl) = w.clone().downcast::<gtk4::Label>() {
                    return Some(lbl.text().to_string());
                }
                let mut pc = w.first_child();
                while let Some(child) = pc {
                    if let Ok(lbl) = child.clone().downcast::<gtk4::Label>() {
                        return Some(lbl.text().to_string());
                    }
                    pc = child.next_sibling();
                }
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
        let (vp_tx, mut vp_rx) = tokio::sync::mpsc::channel::<conflux_core::WebRtcMediaCommand>(16);
        let pw_to_hide = {
            let mut m = media_u.borrow_mut();
            m.layout_mode = LayoutMode::Focus;
            m.last_viewport_reports.clear();
            m.webrtc_cmd_tx = Some(vp_tx);
            m.presenter_window.clone()
        };
        if let Some(pw) = pw_to_hide {
            pw.hide();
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
    if crate::test_harness::ux_should_run("R8.3") {
        *ran_cases += 1;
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
    if crate::test_harness::ux_should_run("R9.1") {
        *ran_cases += 1;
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
        let (vp_tx, mut vp_rx) = tokio::sync::mpsc::channel::<conflux_core::WebRtcMediaCommand>(16);
        {
            let mut m = media_u.borrow_mut();
            m.stage_content_active = false;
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
        }
        let pw_to_hide = media_u.borrow().presenter_window.clone();
        if let Some(pw) = pw_to_hide {
            pw.hide();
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
    if crate::test_harness::ux_should_run("R9.2") {
        *ran_cases += 1;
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
    if crate::test_harness::ux_should_run("R9.3") {
        *ran_cases += 1;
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
}
