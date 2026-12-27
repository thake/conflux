//! Round 29 UX regression cases (real live BBB 3.0 test-drive findings applied across all protocols):
//! - R29.1: Always-on start-screen mic meter (no visible Test Mic button on Pre-Join; stops on meeting/lobby, auto-restarts on returning to Join).
//! - R29.2: High-contrast Pre-Join error banner (`.join-status-error` + `⚠` prefix on invalid URL, cleared when typing).
//! - R29.3: Stale whiteboard `rdp_active=true && stage_is_whiteboard=true` never reports `"Screen Share: ..."` in connection popover, AND screen share uses an independent bitrate controller unaffected by webcam `cameraQualityThresholds`.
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

    // R29.3: Whiteboard `rdp_active=true && stage_is_whiteboard=true` must NOT report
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
            m.rdp_active = true;
            m.stage_is_whiteboard = true;
            m.rdp_resolution = Some((1280, 960));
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
            pw.show(&media_u);
            tick().await;
            let mut labels = Vec::new();
            collect_all_labels(pw.tiles_box().upcast_ref(), &mut labels);
            let recent_order_ok = labels.first().map(String::as_str) == Some("Echo")
                && labels.get(1).map(String::as_str) == Some("Delta");
            let chat_centered = pw
                .chat_btn()
                .child()
                .is_some_and(|c| c.halign() == gtk4::Align::Center);

            // Hide main window as if auto-hidden for share, then click "Full Window"
            {
                let mut m = media_u.borrow_mut();
                m.main_window_hold_guard = Some(h.app.hold());
                m.main_window_hidden_for_share = true;
            }
            h.window.set_visible(false);
            tick().await;
            pw.full_window_btn().emit_clicked();
            tick().await;
            let main_restored = h.window.is_visible();
            let pw_hidden = !pw.is_visible();
            if !recent_order_ok || !chat_centered || !main_restored || !pw_hidden {
                failures.push(format!(
                    "R29.5: Minimal Presenter Companion failed (labels={labels:?}, chat_centered={chat_centered}, main_restored={main_restored}, pw_hidden={pw_hidden})"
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
        let _ = ui_tx_u
            .send(UiMsg::SessionScoped {
                session_gen: sgen,
                msg: Box::new(UiMsg::ScreenCastEndedExternally),
            })
            .await;
        tick().await;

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
}
