//! Round 29 UX regression cases (real live BBB 3.0 test-drive findings applied across all protocols):
//! - R29.1: Always-on start-screen mic meter (no visible Test Mic button on Pre-Join; stops on meeting/lobby, auto-restarts on returning to Join).
//! - R29.2: High-contrast Pre-Join error banner (`.join-status-error` + `⚠` prefix on invalid URL, cleared when typing).
//! - R29.3: Stale whiteboard `stage_content_active=true && stage_is_whiteboard=true` never reports `"Screen Share: ..."` in connection popover, AND screen share uses an independent bitrate controller unaffected by webcam `cameraQualityThresholds`.
//! - R29.4: Raised-hand `✋` badges render on remote video tiles, avatar tiles, Minimal Presenter Companion tiles, AND local self-view PiP.
//! - R29.5: Simplified Minimal Presenter Companion prioritizes `recent_speakers`, centers footer `chat_btn`, and "Full Window" restores `main_window`.
//! - R29.6: Full-monitor share auto-hides `main_window` (keeping app alive) + shows Minimal Mode, and `UiMsg::ScreenCastEndedExternally` cleanly stops share & restores `main_window`.

use super::*;

fn collect_all_labels(w: &gtk4::Widget, out: &mut Vec<String>) {
    if let Ok(lbl) = w.clone().downcast::<gtk4::Label>() {
        let t = lbl.text().to_string();
        if !t.is_empty() {
            out.push(t);
        }
    }
    let mut c = w.first_child();
    while let Some(child) = c {
        collect_all_labels(&child, out);
        c = child.next_sibling();
    }
}

pub(super) async fn run_rounds_29(
    h: &TestHarnessHandles,
    failures: &mut Vec<String>,
    ran_cases: &mut usize,
) {
    let tick = || glib::timeout_future(std::time::Duration::from_millis(60));
    let media_u = Rc::clone(&h.media);
    let ui_tx_u = h.ui_tx.clone();

    // R29.1: Start-screen mic meter is always on without a Pre-Join Test Mic button,
    // stops on entering meeting/lobby, and resumes automatically on returning to join.
    if crate::test_harness::ux_should_run("R29.1") {
        *ran_cases += 1;
        h.stack.set_visible_child_name("join");
        tick().await;
        let btn_hidden = !h.prejoin_mic_test_btn.is_visible();
        let active_on_join = media_u.borrow().mic_monitor.is_some();
        let _ = ui_tx_u
            .send(UiMsg::Conference(ConferenceEvent::StateChanged(
                ConferenceState::Connected,
            )))
            .await;
        tick().await;
        let stopped_in_meeting = media_u.borrow().mic_monitor.is_none();
        h.leave_btn.emit_clicked();
        tick().await;
        let resumed_after_leave = media_u.borrow().mic_monitor.is_some();
        if !btn_hidden || !active_on_join || !stopped_in_meeting || !resumed_after_leave {
            failures.push(format!(
                "R29.1: always-on Pre-Join mic meter failed (btn_hidden={btn_hidden}, active_on_join={active_on_join}, stopped_in_meeting={stopped_in_meeting}, resumed_after_leave={resumed_after_leave})"
            ));
        }
    }

    // R29.2: Invalid URL surfaces high-contrast `.join-status-error` banner with `⚠` prefix,
    // and editing the URL clears both the text and `.join-status-error` class.
    if crate::test_harness::ux_should_run("R29.2") {
        *ran_cases += 1;
        h.stack.set_visible_child_name("join");
        tick().await;
        h.url_entry.set_text("not-a-valid-meeting-url-at-all");
        tick().await;
        h.join_btn.emit_clicked();
        tick().await;
        let visible_err = h.join_status.is_visible();
        let has_err_class = h.join_status.has_css_class("join-status-error");
        let err_txt = h.join_status.text().to_string();
        h.url_entry.set_text("https://meet.jit.si/conflux-r29");
        tick().await;
        let cleared_vis = !h.join_status.is_visible();
        let cleared_class = !h.join_status.has_css_class("join-status-error");
        if !visible_err
            || !has_err_class
            || !err_txt.starts_with('⚠')
            || !cleared_vis
            || !cleared_class
        {
            failures.push(format!(
                "R29.2: Pre-Join error banner styling failed (vis={visible_err}, err_cls={has_err_class}, txt={err_txt:?}, cleared_vis={cleared_vis}, cleared_cls={cleared_class})"
            ));
        }
        h.url_entry.set_text("");
    }

    // R29.3: Whiteboard `stage_content_active=true && stage_is_whiteboard=true` must NOT report
    // `"Screen Share: ..."` in the connection popover, AND screen share must use its own
    // `webrtc_screen_quality` controller unaffected by webcam `cameraQualityThresholds`.
    if crate::test_harness::ux_should_run("R29.3") {
        *ran_cases += 1;
        let _ = ui_tx_u
            .send(UiMsg::Conference(ConferenceEvent::StateChanged(
                ConferenceState::Connected,
            )))
            .await;
        tick().await;
        let webcam_q = Arc::new(conflux_media::AdaptiveVideoQuality::new(
            conflux_media::AdaptiveBitrateConfig::webrtc_camera(),
        ));
        webcam_q.set_external_cap_bps(100_000);
        let (out_tx, _out_rx) = tokio::sync::mpsc::channel(8);
        {
            let mut m = media_u.borrow_mut();
            m.stage_content_active = true;
            m.stage_is_whiteboard = true;
            m.stage_content_resolution = Some((1280, 960));
            m.webrtc_quality = Some(Arc::clone(&webcam_q));
            m.webrtc_outbound_tx = Some(out_tx);
        }
        // Open stats popover briefly so the 1s polling timer populates `stats_screen_lbl`.
        h.stats_popover.popup();
        glib::timeout_future(std::time::Duration::from_millis(1150)).await;
        let wb_screen_txt = h.stats_screen_lbl.text().to_string();
        h.stats_popover.popdown();

        // Start fake WebRTC screen share and verify its quality controller is NOT capped at 120k!
        let prev_fake = std::env::var("CONFLUX_FAKE_MEDIA").ok();
        // SAFETY: test harness runs single-threaded on the GTK main thread.
        unsafe { std::env::set_var("CONFLUX_FAKE_MEDIA", "1") };
        h.share_btn.emit_clicked();
        tick().await;
        let screen_q_bps = media_u
            .borrow()
            .webrtc_screen_quality
            .as_ref()
            .map(|q| q.target_bps());
        let webcam_q_bps = webcam_q.target_bps();
        h.share_btn.emit_clicked();
        tick().await;
        match prev_fake {
            Some(v) => unsafe { std::env::set_var("CONFLUX_FAKE_MEDIA", v) },
            None => unsafe { std::env::remove_var("CONFLUX_FAKE_MEDIA") },
        }
        if wb_screen_txt != "Screen Share: Inactive"
            || webcam_q_bps > 120_000
            || screen_q_bps.unwrap_or(0) < 1_000_000
        {
            failures.push(format!(
                "R29.3: whiteboard popover or screen-share quality isolation failed (wb_txt={wb_screen_txt:?}, webcam_bps={webcam_q_bps}, screen_bps={screen_q_bps:?})"
            ));
        }
        h.leave_btn.emit_clicked();
        tick().await;
    }

    // R29.4: Raised-hand `✋` badge renders on remote video tiles, remote avatar tiles,
    // Minimal Presenter Companion tiles, AND local self-view PiP.
    if crate::test_harness::ux_should_run("R29.4") {
        *ran_cases += 1;
        let _ = ui_tx_u
            .send(UiMsg::Conference(ConferenceEvent::StateChanged(
                ConferenceState::Connected,
            )))
            .await;
        tick().await;
        let dummy_tex: gdk::Paintable = gdk::MemoryTexture::new(
            2,
            2,
            gdk::MemoryFormat::R8g8b8a8,
            &glib::Bytes::from(&[0u8; 16]),
            8,
        )
        .upcast();
        let _ = ui_tx_u
            .send(UiMsg::Conference(ConferenceEvent::ParticipantJoined(
                conflux_core::ConferenceParticipant {
                    id: "p_echo".into(),
                    display_name: "Echo Bot".into(),
                    role: conflux_core::ConferenceRole::Attendee,
                    in_lobby: false,
                    audio_muted: false,
                    video_active: true,
                    screen_sharing: false,
                    hand_raised: true,
                    reaction_emoji: None,
                },
            )))
            .await;
        tick().await;
        // Avatar tile check first (no video yet)
        let mut avatar_labels = Vec::new();
        collect_all_labels(h.stage_container.upcast_ref(), &mut avatar_labels);
        let hand_on_avatar = avatar_labels.iter().any(|l| l == "✋");

        // Now attach a video tile for Echo Bot and rebuild stage + Presenter Companion
        {
            let mut m = media_u.borrow_mut();
            m.remote_tiles = vec![crate::state::RemoteTileData {
                ssrc: 9294,
                mid: Some("m_echo".into()),
                label: "Echo Bot".into(),
                paintable: dummy_tex,
            }];
        }
        rebuild_stage(
            &h.stage_container,
            &h.video_picture,
            &h.local_preview_frame,
            &media_u,
            &h.layout_btn,
        );
        let mut video_labels = Vec::new();
        collect_all_labels(h.stage_container.upcast_ref(), &mut video_labels);
        let hand_on_video = video_labels.iter().any(|l| l == "✋");

        let mut pw_labels = Vec::new();
        let pw_opt = media_u.borrow().presenter_window.clone();
        if let Some(pw) = pw_opt {
            pw.refresh(&media_u.borrow());
            collect_all_labels(pw.tiles_box().upcast_ref(), &mut pw_labels);
        }
        let hand_on_presenter = pw_labels.iter().any(|l| l == "✋");

        // Toggle local Raise Hand with self-view PiP active -> `✋` badge shows, then lowers -> hides
        h.local_preview_frame.set_visible(true);
        h.raise_hand_btn.emit_clicked();
        tick().await;
        let self_hand_shown = h.local_preview_hand_badge.is_visible();
        h.raise_hand_btn.emit_clicked();
        tick().await;
        let self_hand_hidden = !h.local_preview_hand_badge.is_visible();
        h.local_preview_frame.set_visible(false);

        if !hand_on_avatar
            || !hand_on_video
            || !hand_on_presenter
            || !self_hand_shown
            || !self_hand_hidden
        {
            failures.push(format!(
                "R29.4: raised-hand badge missing (avatar={hand_on_avatar}, video={hand_on_video}, presenter={hand_on_presenter}, self_on={self_hand_shown}, self_off={self_hand_hidden})"
            ));
        }
        h.leave_btn.emit_clicked();
        tick().await;
    }

    // R29.5: Minimal Presenter Companion prioritizes `recent_speakers` (MRU order even when
    // active_speaker_name is None), centers `chat_btn`'s child box, and "Full Window" restores main window.
    if crate::test_harness::ux_should_run("R29.5") {
        *ran_cases += 1;
        let _ = ui_tx_u
            .send(UiMsg::Conference(ConferenceEvent::StateChanged(
                ConferenceState::Connected,
            )))
            .await;
        tick().await;
        let mk_tex = || -> gdk::Paintable {
            gdk::MemoryTexture::new(
                2,
                2,
                gdk::MemoryFormat::R8g8b8a8,
                &glib::Bytes::from(&[0u8; 16]),
                8,
            )
            .upcast()
        };
        {
            let mut m = media_u.borrow_mut();
            m.roster_participants = vec![
                ("p1".into(), "Alpha".into()),
                ("p2".into(), "Bravo".into()),
                ("p3".into(), "Charlie".into()),
                ("p4".into(), "Delta".into()),
                ("p5".into(), "Echo".into()),
            ];
            m.remote_tiles = m
                .roster_participants
                .iter()
                .enumerate()
                .map(|(i, (_, name))| crate::state::RemoteTileData {
                    ssrc: 9300 + i as u32,
                    mid: Some(format!("m_{i}")),
                    label: name.clone(),
                    paintable: mk_tex(),
                })
                .collect();
        }
        // Speak in order Delta -> Echo -> silence: Echo must be #1, Delta #2 in Minimal Mode!
        let _ = ui_tx_u
            .send(UiMsg::WebRtcSpeakers(vec!["Delta".into()]))
            .await;
        tick().await;
        let _ = ui_tx_u
            .send(UiMsg::WebRtcSpeakers(vec!["Echo".into()]))
            .await;
        tick().await;
        let _ = ui_tx_u.send(UiMsg::WebRtcSpeakers(vec![])).await;
        tick().await;

        let pw_opt = media_u.borrow().presenter_window.clone();
        if let Some(pw) = pw_opt {
            // Clicking Minimal Mode dock toggle must open Minimal Presenter AND hide the main window
            // (main window and Minimal Presenter are strictly mutually exclusive).
            h.presenter_dock_btn.set_visible(true);
            h.presenter_dock_btn.emit_clicked();
            tick().await;
            let main_hidden_in_minimal = !h.window.is_visible() && pw.is_visible();
            let mut labels = Vec::new();
            collect_all_labels(pw.tiles_box().upcast_ref(), &mut labels);
            let recent_order_ok = labels.first().map(String::as_str) == Some("Echo")
                && labels.get(1).map(String::as_str) == Some("Delta");
            let chat_centered = pw
                .chat_btn()
                .child()
                .is_some_and(|c| c.halign() == gtk4::Align::Center);

            pw.full_window_btn().emit_clicked();
            tick().await;
            let main_restored = h.window.is_visible();
            let pw_hidden = !pw.is_visible();
            h.presenter_dock_btn.set_visible(false);
            if !main_hidden_in_minimal
                || !recent_order_ok
                || !chat_centered
                || !main_restored
                || !pw_hidden
            {
                failures.push(format!(
                    "R29.5: Minimal Presenter Companion failed (main_hidden={main_hidden_in_minimal}, labels={labels:?}, chat_centered={chat_centered}, main_restored={main_restored}, pw_hidden={pw_hidden})"
                ));
            }
        } else {
            failures.push("R29.5: presenter_window missing".into());
        }
        h.leave_btn.emit_clicked();
        tick().await;
    }

    // R29.6: Full-monitor share auto-hides `main_window` (keeping app alive) + shows Minimal Mode,
    // and `UiMsg::ScreenCastEndedExternally` (GNOME top-bar stop) cleanly tears down share & restores main window.
    if crate::test_harness::ux_should_run("R29.6") {
        *ran_cases += 1;
        let _ = ui_tx_u
            .send(UiMsg::Conference(ConferenceEvent::StateChanged(
                ConferenceState::Connected,
            )))
            .await;
        tick().await;
        let (out_tx, _out_rx) = tokio::sync::mpsc::channel(8);
        let (cmd_tx, mut cmd_rx) = tokio::sync::mpsc::channel(8);
        {
            let mut m = media_u.borrow_mut();
            m.webrtc_outbound_tx = Some(out_tx);
            m.webrtc_cmd_tx = Some(cmd_tx);
            m.fake_screen_sharing = true;
            m.screencast = conflux_media::ScreenCastSession::synthetic_monitor_for_test(
                1920,
                1080,
                Some((0, 0)),
            );
            m.main_window_hold_guard = Some(h.app.hold());
            m.main_window_hidden_for_share = true;
        }
        h.presenter_dock_btn.set_visible(true);
        h.window.set_visible(false);
        let pw_opt = media_u.borrow().presenter_window.clone();
        if let Some(pw) = pw_opt {
            pw.show(&media_u);
        }
        tick().await;
        let hidden_during_share = !h.window.is_visible();
        let pw_open_during_share = media_u
            .borrow()
            .presenter_window
            .as_ref()
            .is_some_and(|pw| pw.is_visible());

        // Simulate GNOME top-bar "Stop Sharing" -> PipeWire EOS / not-negotiated -> ScreenCastEndedExternally
        let sgen = h.session_gen.load(std::sync::atomic::Ordering::SeqCst);
        let sc_gen = h.screencast_gen.load(std::sync::atomic::Ordering::SeqCst);
        // Stale screencast_gen must be ignored without stopping the active share
        let _ = ui_tx_u
            .send(UiMsg::SessionScoped {
                session_gen: sgen,
                msg: Box::new(UiMsg::ScreenCastEndedExternally(sc_gen.wrapping_add(99))),
            })
            .await;
        tick().await;
        let survived_stale = media_u.borrow().screencast.is_some();
        let _ = ui_tx_u
            .send(UiMsg::SessionScoped {
                session_gen: sgen,
                msg: Box::new(UiMsg::ScreenCastEndedExternally(sc_gen)),
            })
            .await;
        tick().await;
        if !survived_stale {
            failures.push(
                "R29.6: stale ScreenCastEndedExternally generation stopped active share".into(),
            );
        }

        let main_restored = h.window.is_visible();
        let pw_closed = media_u
            .borrow()
            .presenter_window
            .as_ref()
            .is_none_or(|pw| !pw.is_visible());
        let dock_hidden = !h.presenter_dock_btn.is_visible();
        let share_cleared = {
            let m = media_u.borrow();
            !m.fake_screen_sharing && m.screencast.is_none() && !m.main_window_hidden_for_share
        };
        let got_stop_cmd = matches!(
            cmd_rx.try_recv(),
            Ok(conflux_core::WebRtcMediaCommand::SetScreenShareActive { active: false, .. })
        );
        if !hidden_during_share
            || !pw_open_during_share
            || !main_restored
            || !pw_closed
            || !dock_hidden
            || !share_cleared
            || !got_stop_cmd
        {
            failures.push(format!(
                "R29.6: external screen-share stop / auto-hide recovery failed (hidden={hidden_during_share}, pw_open={pw_open_during_share}, restored={main_restored}, pw_closed={pw_closed}, dock_hidden={dock_hidden}, cleared={share_cleared}, stop_cmd={got_stop_cmd})"
            ));
        }
        h.leave_btn.emit_clicked();
        tick().await;
    }

    // R29.7: Activating the Pre-Join camera preview with a high-res (1280x720) frame must NOT
    // cause a UI layout jump (the preview card must keep its exact 430x242 natural & allocated size).
    if crate::test_harness::ux_should_run("R29.7") {
        *ran_cases += 1;
        h.stack.set_visible_child_name("join");
        h.prejoin_picture.set_paintable(gdk::Paintable::NONE);
        h.prejoin_placeholder.set_visible(true);
        tick().await;

        let overlay = h
            .prejoin_picture
            .parent()
            .expect("R29.7: prejoin_picture must be inside prejoin_overlay");
        let (min_w_before, nat_w_before, _, _) = overlay.measure(gtk4::Orientation::Horizontal, -1);
        let (min_h_before, nat_h_before, _, _) = overlay.measure(gtk4::Orientation::Vertical, -1);
        let alloc_w_before = overlay.width();
        let alloc_h_before = overlay.height();

        let hd_pixels = vec![0x33u8; 1280 * 720 * 4];
        let hd_tex: gdk::Paintable = gdk::MemoryTexture::new(
            1280,
            720,
            gdk::MemoryFormat::R8g8b8a8,
            &glib::Bytes::from(&hd_pixels),
            1280 * 4,
        )
        .upcast();
        h.prejoin_picture.set_paintable(Some(&hd_tex));
        h.prejoin_placeholder.set_visible(false);
        tick().await;

        let (min_w_after, nat_w_after, _, _) = overlay.measure(gtk4::Orientation::Horizontal, -1);
        let (min_h_after, nat_h_after, _, _) = overlay.measure(gtk4::Orientation::Vertical, -1);
        let alloc_w_after = overlay.width();
        let alloc_h_after = overlay.height();

        h.prejoin_picture.set_paintable(gdk::Paintable::NONE);
        h.prejoin_placeholder.set_visible(true);
        tick().await;

        if nat_w_before != nat_w_after
            || nat_h_before != nat_h_after
            || min_w_before != min_w_after
            || min_h_before != min_h_after
            || alloc_w_before != alloc_w_after
            || alloc_h_before != alloc_h_after
            || alloc_w_after != 360
            || alloc_h_after != 204
        {
            failures.push(format!(
                "R29.7: Pre-Join camera activation caused layout jump (before: min={min_w_before}x{min_h_before} nat={nat_w_before}x{nat_h_before} alloc={alloc_w_before}x{alloc_h_before}, after: min={min_w_after}x{min_h_after} nat={nat_w_after}x{nat_h_after} alloc={alloc_w_after}x{alloc_h_after})"
            ));
        }
    }

    // R29.8: Gallery/Filmstrip paging works across ALL 5 view modes (Gallery, Speaker, TopStrip,
    // SideBySide, Focus) with 19 remote cameras: renders pager controls, advances pages on click,
    // updates SetRemoteVideoViewport visibility (pausing off-page streams), and clamps on removal.
    if crate::test_harness::ux_should_run("R29.8") {
        *ran_cases += 1;
        let _ = ui_tx_u
            .send(UiMsg::Conference(ConferenceEvent::StateChanged(
                ConferenceState::Connected,
            )))
            .await;
        tick().await;
        let (cmd_tx, mut cmd_rx) = tokio::sync::mpsc::channel(128);
        let mk_tex = || -> gdk::Paintable {
            gdk::MemoryTexture::new(
                2,
                2,
                gdk::MemoryFormat::R8g8b8a8,
                &glib::Bytes::from(&[0u8; 16]),
                8,
            )
            .upcast()
        };
        {
            let mut m = media_u.borrow_mut();
            m.webrtc_cmd_tx = Some(cmd_tx);
            m.last_viewport_reports.clear();
            m.pinned_ssrcs.clear();
            m.stage_page = 0;
            m.remote_tiles = (1..=19)
                .map(|i| crate::state::RemoteTileData {
                    ssrc: 9500 + i as u32,
                    mid: Some(format!("cam_{i}")),
                    label: format!("Participant {i:02}"),
                    paintable: mk_tex(),
                })
                .collect();
        }

        fn find_pager_next_btn(root: &gtk4::Widget) -> Option<gtk4::Button> {
            let next_tip = crate::i18n::tr("stage.next_page");
            let mut stack = vec![root.clone()];
            while let Some(w) = stack.pop() {
                if let Ok(btn) = w.clone().downcast::<gtk4::Button>()
                    && btn.tooltip_text().as_deref() == Some(next_tip.as_str())
                {
                    return Some(btn);
                }
                let mut child = w.first_child();
                while let Some(c) = child {
                    stack.push(c.clone());
                    child = c.next_sibling();
                }
            }
            None
        }

        let mut mode_errors = Vec::new();
        for mode in [
            crate::state::LayoutMode::Gallery,
            crate::state::LayoutMode::Speaker,
            crate::state::LayoutMode::TopStrip,
            crate::state::LayoutMode::StripLeft,
            crate::state::LayoutMode::SideBySide,
            crate::state::LayoutMode::Focus,
        ] {
            {
                let mut m = media_u.borrow_mut();
                m.layout_mode = mode;
                m.stage_page = 0;
                m.last_viewport_reports.clear();
            }
            while cmd_rx.try_recv().is_ok() {}
            rebuild_stage(
                &h.stage_container,
                &h.video_picture,
                &h.local_preview_frame,
                &media_u,
                &h.layout_btn,
            );
            tick().await;
            let page_cap = media_u.borrow().last_stage_page_capacity.max(1);
            let (expected_p0_label, expected_p1_label) = match mode {
                crate::state::LayoutMode::Gallery => (
                    "Participant 01".to_string(),
                    format!("Participant {:02}", 1 + page_cap),
                ),
                crate::state::LayoutMode::Speaker
                | crate::state::LayoutMode::TopStrip
                | crate::state::LayoutMode::StripLeft
                | crate::state::LayoutMode::SideBySide => (
                    "Participant 02".to_string(),
                    format!("Participant {:02}", 2 + page_cap),
                ),
                crate::state::LayoutMode::Focus => {
                    ("Participant 01".to_string(), "Participant 02".to_string())
                }
            };
            let mut p0_labels = Vec::new();
            collect_all_labels(h.stage_container.upcast_ref(), &mut p0_labels);
            let p0_ok = p0_labels.iter().any(|l| l == &expected_p0_label)
                && !p0_labels.iter().any(|l| l == &expected_p1_label);
            let next_btn = find_pager_next_btn(h.controls_wrap.upcast_ref());
            let dock_visible = h.controls_wrap.is_visible();
            if let Some(btn) = next_btn {
                while cmd_rx.try_recv().is_ok() {}
                btn.emit_clicked();
                tick().await;
                let mut p1_labels = Vec::new();
                collect_all_labels(h.stage_container.upcast_ref(), &mut p1_labels);
                let p1_ok = p1_labels.iter().any(|l| l == &expected_p1_label);
                let mut paused_any = false;
                let mut activated_any = false;
                while let Ok(cmd) = cmd_rx.try_recv() {
                    if let conflux_core::WebRtcMediaCommand::SetRemoteVideoViewport {
                        visible,
                        ..
                    } = cmd
                    {
                        if visible {
                            activated_any = true;
                        } else {
                            paused_any = true;
                        }
                    }
                }
                if !p0_ok || !p1_ok || !paused_any || !activated_any || !dock_visible {
                    mode_errors.push(format!(
                        "{mode:?}(p0_ok={p0_ok}, p1_ok={p1_ok}, paused={paused_any}, activated={activated_any}, dock_visible={dock_visible})"
                    ));
                }
            } else {
                mode_errors.push(format!("{mode:?}(missing_pager_next_btn_in_controls_wrap)"));
            }
        }

        // Verify page clamps cleanly and pager hides when tiles shrink back to 1
        {
            let mut m = media_u.borrow_mut();
            m.layout_mode = crate::state::LayoutMode::Gallery;
            m.stage_page = 5;
            m.remote_tiles.truncate(1);
        }
        rebuild_stage(
            &h.stage_container,
            &h.video_picture,
            &h.local_preview_frame,
            &media_u,
            &h.layout_btn,
        );
        tick().await;
        let clamped_zero = media_u.borrow().stage_page == 0;
        let pager_hidden_single = find_pager_next_btn(h.controls_wrap.upcast_ref()).is_none();

        if !mode_errors.is_empty() || !clamped_zero || !pager_hidden_single {
            failures.push(format!(
                "R29.8: Stage paging failed (mode_errors={mode_errors:?}, clamped_zero={clamped_zero}, pager_hidden_single={pager_hidden_single})"
            ));
        }
        h.leave_btn.emit_clicked();
        tick().await;
    }

    // R29.9: Moderator Breakout Room attendee assignment (pre-creation Auto-Assign ->
    // CreateBreakoutRoomsRequest.assignments) and live Move Attendees dropdown (move_participant).
    if crate::test_harness::ux_should_run("R29.9") {
        *ran_cases += 1;
        #[derive(Default)]
        struct RecordingBreakoutCtrl {
            created: std::sync::Mutex<Vec<conflux_core::CreateBreakoutRoomsRequest>>,
            moved: std::sync::Mutex<Vec<(String, String)>>,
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
                Box::pin(async { Err(conflux_core::CoreError::Protocol("unused".into())) })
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
                Box::pin(async { Ok(()) })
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
                Box::pin(async { Ok(()) })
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
                _message: &'life1 str,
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
            fn move_participant<'life0, 'life1, 'life2, 'async_trait>(
                &'life0 self,
                user_id: &'life1 str,
                target_room_id: &'life2 str,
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
                self.moved
                    .lock()
                    .unwrap()
                    .push((user_id.to_string(), target_room_id.to_string()));
                Box::pin(async { Ok(()) })
            }
        }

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
        let caps = conflux_core::Capabilities {
            breakout_rooms: true,
            breakout_control: true,
            ..Default::default()
        };
        let _ = ui_tx_u
            .send(UiMsg::Conference(ConferenceEvent::StateChanged(
                ConferenceState::Connected,
            )))
            .await;
        let _ = ui_tx_u.send(UiMsg::CapabilitiesUpdated(caps)).await;
        let _ = ui_tx_u
            .send(UiMsg::Conference(ConferenceEvent::ParticipantJoined(
                conflux_core::ConferenceParticipant {
                    id: "att-1".into(),
                    display_name: "Alice Attendee".into(),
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
        let _ = ui_tx_u
            .send(UiMsg::Conference(ConferenceEvent::ParticipantJoined(
                conflux_core::ConferenceParticipant {
                    id: "att-2".into(),
                    display_name: "Bob Attendee".into(),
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

        h.breakout_room_count_spin.set_value(2.0);
        tick().await;
        let title_before = h.breakout_assign_title.text().to_string();
        h.breakout_auto_assign_btn.emit_clicked();
        tick().await;
        h.breakout_create_btn.emit_clicked();
        for _ in 0..15 {
            tick().await;
            if !ctrl.created.lock().unwrap().is_empty() {
                break;
            }
        }

        let created_assignments = ctrl
            .created
            .lock()
            .unwrap()
            .first()
            .map(|r| r.assignments.clone())
            .unwrap_or_default();

        // Simulate server broadcasting 2 active rooms (att-1 in Room 1) -> panel switches to Move Attendees
        let _ = ui_tx_u
            .send(UiMsg::Conference(ConferenceEvent::BreakoutRoomsUpdated(
                vec![
                    conflux_core::BreakoutRoom {
                        id: "br-1".into(),
                        name: "Room 1".into(),
                        sequence: 1,
                        duration_secs: 600,
                        remaining_secs: Some(600),
                        is_free_join: true,
                        join_url: None,
                        participants: vec![conflux_core::BreakoutParticipant {
                            user_id: "att-1".into(),
                            display_name: "Alice Attendee".into(),
                        }],
                    },
                    conflux_core::BreakoutRoom {
                        id: "br-2".into(),
                        name: "Room 2".into(),
                        sequence: 2,
                        duration_secs: 600,
                        remaining_secs: Some(600),
                        is_free_join: true,
                        join_url: None,
                        participants: vec![],
                    },
                ],
            )))
            .await;
        for _ in 0..15 {
            tick().await;
            if h.breakout_assign_title.text() == crate::i18n::tr("breakouts.move_heading") {
                break;
            }
        }
        let title_active = h.breakout_assign_title.text().to_string();

        // Find first attendee's Move DropDown (FIFO traversal -> att-1) and select Room 2
        fn find_first_dropdown(root: &gtk4::Widget) -> Option<gtk4::DropDown> {
            let mut queue = std::collections::VecDeque::from([root.clone()]);
            while let Some(w) = queue.pop_front() {
                if let Ok(dd) = w.clone().downcast::<gtk4::DropDown>() {
                    return Some(dd);
                }
                let mut child = w.first_child();
                while let Some(c) = child {
                    queue.push_back(c.clone());
                    child = c.next_sibling();
                }
            }
            None
        }
        if let Some(dd) = find_first_dropdown(h.breakout_assign_list.upcast_ref()) {
            dd.set_selected(2);
            for _ in 0..15 {
                tick().await;
                if !ctrl.moved.lock().unwrap().is_empty() {
                    break;
                }
            }
        }
        let moved = ctrl.moved.lock().unwrap().clone();

        let assign_ok = created_assignments == vec![(1, "att-1".into()), (2, "att-2".into())];
        let move_ok = moved == vec![("att-1".into(), "br-2".into())];
        if !assign_ok
            || !move_ok
            || title_before != crate::i18n::tr("breakouts.assign_heading")
            || title_active != crate::i18n::tr("breakouts.move_heading")
        {
            failures.push(format!(
                "R29.9: Breakout assign/move UX failed (title_before='{title_before}', title_active='{title_active}', assignments={created_assignments:?}, moved={moved:?})"
            ));
        }
        h.leave_btn.emit_clicked();
        tick().await;
    }
}
