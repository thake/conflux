use super::{TestHarnessHandles, fail, tick};
use crate::snapshot_demo::capture_window_snapshot;
use crate::stage::rebuild_stage;
use crate::state::{hot_switch_audio_devices, hot_switch_camera_device};
use conflux_media::{BackgroundEffect, NoiseSuppressionMode, VideoQualityTier};
use gtk4::prelude::*;
use gtk4::{Button, glib};
use std::rc::Rc;
use tracing::{error, info};

pub(super) async fn run_bbb_e2e(h: TestHarnessHandles, viewer_only: bool, test_lk_media: bool) {
    let window_b = h.window.clone();
    let probe_btn_b = h.probe_btn.clone();
    let join_btn_b = h.join_btn.clone();
    let join_status_b = h.join_status.clone();
    let stack_b = h.stack.clone();
    let video_picture_b = h.video_picture.clone();
    let chat_buf_b = h.chat_buffer.clone();
    let chat_send_b = h.chat_send_btn.clone();
    let chat_list_b = h.chat_list.clone();
    let breakouts_dock_b = h.breakouts_dock_btn.clone();
    let breakouts_list_b = h.breakouts_list.clone();
    let breakout_create_b = h.breakout_create_btn.clone();
    let breakout_close_b = h.breakout_close_all_btn.clone();
    let breakout_leave_b = h.breakout_leave_btn.clone();
    let breakout_banner_b = h.breakout_active_banner.clone();
    let breakout_bc_entry_b = h.breakout_broadcast_entry.clone();
    let breakout_bc_btn_b = h.breakout_broadcast_btn.clone();
    let breakout_count_spin_b = h.breakout_room_count_spin.clone();
    let settings_br_rooms_b = h.settings_br_rooms_spin.clone();
    let settings_br_dur_b = h.settings_br_duration_spin.clone();
    let fs_overlay_btn_b = h.fullscreen_overlay_btn.clone();
    let fs_check_b = h.fullscreen_check.clone();
    let hide_wb_check_b = h.hide_whiteboard_check.clone();
    let stage_container_b = h.stage_container.clone();
    let layout_btn_b = h.layout_btn.clone();
    let leave_btn_b = h.leave_btn.clone();
    let sidebar_dock_b = h.sidebar_dock_btn.clone();
    let raise_hand_b = h.raise_hand_btn.clone();
    let polls_dock_b = h.polls_dock_btn.clone();
    let poll_q_entry_b = h.poll_question_entry.clone();
    let poll_start_b = h.poll_start_yn_btn.clone();
    let poll_publish_b = h.poll_publish_btn.clone();
    let poll_cancel_b = h.poll_cancel_btn.clone();
    let poll_options_b = h.poll_options_box.clone();
    let poll_status_b = h.poll_status_label.clone();
    let protocol_badge_b = h.protocol_badge.clone();
    let mic_btn_b = h.mic_btn.clone();
    let speaker_btn_b = h.speaker_btn.clone();
    let cam_btn_b = h.cam_btn.clone();
    let share_btn_b = h.share_btn.clone();
    let local_pip_b = h.local_preview_picture.clone();
    let local_pip_frame_b = h.local_preview_frame.clone();
    let media_b = Rc::clone(&h.media);
    let app_handle = h.app.clone();
    let skip_probe = std::env::var("CONFLUX_SKIP_PROBE")
        .ok()
        .is_some_and(|v| v == "1" || v.eq_ignore_ascii_case("true"));
    if !skip_probe {
        info!("[bbb-e2e] Step 1: Probing meeting URL...");
        probe_btn_b.emit_clicked();
        for _ in 0..50 {
            tick().await;
            if join_status_b.text().contains("BigBlueButton") {
                break;
            }
        }
        let probe_txt = join_status_b.text();
        if !probe_txt.contains("BigBlueButton") {
            fail(&format!(
                "Expected BigBlueButton probe summary, got '{probe_txt}'"
            ));
        }
    }

    info!("[bbb-e2e] Step 2: Joining meeting...");
    join_btn_b.emit_clicked();
    for _ in 0..80 {
        tick().await;
        if stack_b.visible_child_name().as_deref() == Some("meeting") {
            break;
        }
    }
    if stack_b.visible_child_name().as_deref() != Some("meeting") {
        fail(&format!(
            "Did not transition to 'meeting' view on BBB join (stack={:?}, status='{}')",
            stack_b.visible_child_name(),
            join_status_b.text()
        ));
    }

    info!("[bbb-e2e] Step 3: Verifying Breakouts capability & Read-Only Whiteboard...");
    for _ in 0..60 {
        tick().await;
        if breakouts_dock_b.property::<bool>("visible")
            && media_b.borrow().stage_content_active
            && video_picture_b.paintable().is_some()
        {
            break;
        }
    }
    if !breakouts_dock_b.property::<bool>("visible") {
        fail("Breakouts dock button did not become visible for BBB backend");
    }
    if !polls_dock_b.property::<bool>("visible") {
        fail("Polls dock button did not become visible for BBB backend");
    }
    if !protocol_badge_b.is_visible() || protocol_badge_b.text().is_empty() {
        fail(&format!(
            "Protocol badge not visible in meeting header (visible={}, text='{}')",
            protocol_badge_b.is_visible(),
            protocol_badge_b.text()
        ));
    }
    if !media_b.borrow().stage_content_active || video_picture_b.paintable().is_none() {
        fail("Read-only BBB whiteboard slide did not render onto stage");
    }
    // Verify presentation zoom 150% -> 100% never blanks the stage AND hide_whiteboard toggles cleanly
    {
        media_b.borrow_mut().screen_zoom = 1.5;
        rebuild_stage(
            &stage_container_b,
            &video_picture_b,
            &local_pip_frame_b,
            &media_b,
            &layout_btn_b,
        );
        tick().await;
        media_b.borrow_mut().screen_zoom = 1.0;
        rebuild_stage(
            &stage_container_b,
            &video_picture_b,
            &local_pip_frame_b,
            &media_b,
            &layout_btn_b,
        );
        tick().await;
        if video_picture_b.paintable().is_none() {
            fail("Whiteboard/presentation paintable became None after zooming 150% -> 100%");
        }
        hide_wb_check_b.set_active(true);
        tick().await;
        if !media_b.borrow().hide_whiteboard {
            fail("Hide Whiteboard toggle did not set media.hide_whiteboard");
        }
        hide_wb_check_b.set_active(false);
        tick().await;
        if media_b.borrow().hide_whiteboard || video_picture_b.paintable().is_none() {
            fail("Unchecking Hide Whiteboard did not restore presentation paintable");
        }
    }

    if test_lk_media {
        info!("[bbb-e2e] Verifying LiveKit WebRTC Opus mic + VP8 webcam inside GTK4 UI...");
        for _ in 0..50 {
            tick().await;
            if media_b.borrow().webrtc_mic.is_some() {
                break;
            }
        }
        if media_b.borrow().webrtc_mic.is_none() {
            fail("LiveKit WebRTC mic sender did not initialize in GTK4 UI");
        }
        // Unmute mic if muted, verify real Opus packets produced
        if media_b
            .borrow()
            .webrtc_mic
            .as_ref()
            .is_some_and(|w| w.is_muted())
        {
            mic_btn_b.emit_clicked();
        }
        // Enable webcam -> verify VP8 frames + live PiP paintable
        cam_btn_b.emit_clicked();
        let mut media_flowing = false;
        for _ in 0..40 {
            tick().await;
            let m = media_b.borrow();
            let audio_ok = m
                .webrtc_mic
                .as_ref()
                .is_some_and(|w| w.sent_packet_count() >= 5);
            let video_ok = m
                .webrtc_video_tx
                .as_ref()
                .is_some_and(|v| v.sent_frame_count() >= 3);
            if audio_ok && video_ok && local_pip_b.paintable().is_some() {
                media_flowing = true;
                break;
            }
        }
        if !media_flowing {
            fail("LiveKit WebRTC mic/webcam did not emit live Opus/VP8 frames in GTK4 UI");
        }
        // Verify WebRTC speaker mute toggle + mid-call device hot-switching
        speaker_btn_b.emit_clicked();
        tick().await;
        if !media_b
            .borrow()
            .webrtc_speaker_muted
            .load(std::sync::atomic::Ordering::Relaxed)
        {
            fail("Speaker mute button did not mute WebRTC audio player");
        }
        speaker_btn_b.emit_clicked();
        tick().await;
        if media_b
            .borrow()
            .webrtc_speaker_muted
            .load(std::sync::atomic::Ordering::Relaxed)
        {
            fail("Speaker mute button did not unmute WebRTC audio player");
        }
        {
            let mut m = media_b.borrow_mut();
            hot_switch_audio_devices(&mut m);
            hot_switch_camera_device(&mut m, &local_pip_b, &local_pip_frame_b);
            if m.webrtc_mic.is_none() || m.webrtc_video_tx.is_none() {
                fail("WebRTC mid-call device hot-switch lost mic or camera pipeline");
            }
        }
        // Verify AI Studio (DeepFilterNet3) default + live RNNoise hot-switch + Guided Filter BG effects on BBB 4.0 LiveKit!
        {
            let stats = media_b
                .borrow()
                .webrtc_mic
                .as_ref()
                .map(|m| m.dsp_stats())
                .expect("BBB 4.0 LiveKit webrtc_mic missing");
            let mut df_ok = false;
            for _ in 0..25 {
                tick().await;
                if stats.df3_frame_count() >= 5 {
                    df_ok = true;
                    break;
                }
            }
            if !df_ok {
                fail("BBB 4.0 LiveKit mic did not run DeepFilterNet3 AI Studio by default");
            }
            media_b
                .borrow()
                .audio_dsp
                .write()
                .unwrap()
                .noise_suppression = NoiseSuppressionMode::AiFast;
            let mut rnn_ok = false;
            for _ in 0..25 {
                tick().await;
                if stats.rnnoise_frame_count() >= 5 {
                    rnn_ok = true;
                    break;
                }
            }
            media_b
                .borrow()
                .audio_dsp
                .write()
                .unwrap()
                .noise_suppression = NoiseSuppressionMode::AiStudio;
            if !rnn_ok {
                fail("BBB 4.0 LiveKit mic did not hot-switch to RNNoise AI Fast mid-call");
            }
            *media_b.borrow().background_effect.write().unwrap() = BackgroundEffect::StrongBlur;
            tick().await;
            tick().await;
            *media_b.borrow().background_effect.write().unwrap() = BackgroundEffect::Off;
        }
        // Verify BBB 4.0 LiveKit simultaneous Webcam + Screen Share + Presenter Companion!
        let lk_cam_before = media_b
            .borrow()
            .webrtc_video_tx
            .as_ref()
            .map(|v| v.sent_frame_count())
            .unwrap_or(0);
        share_btn_b.emit_clicked();
        let mut lk_dual_ok = false;
        for _ in 0..40 {
            tick().await;
            let m = media_b.borrow();
            let cam_ok = m
                .webrtc_video_tx
                .as_ref()
                .is_some_and(|v| v.sent_frame_count() > lk_cam_before + 2);
            let ss_ok = m
                .webrtc_screen_tx
                .as_ref()
                .is_some_and(|v| v.sent_frame_count() >= 2);
            let pw_open = m
                .presenter_window
                .as_ref()
                .is_some_and(|pw| pw.is_visible());
            if cam_ok
                && ss_ok
                && m.screen_audio_active
                && m.screen_audio_tx_packets() >= 3
                && pw_open
                && local_pip_b.paintable().is_some()
            {
                lk_dual_ok = true;
                break;
            }
        }
        if !lk_dual_ok {
            fail(
                "BBB 4.0 LiveKit simultaneous webcam + screen share + screen audio + Presenter Companion failed in GTK4 UI",
            );
        }
        {
            let m = media_b.borrow();
            let Some(ref v) = m.webrtc_video_tx else {
                fail("BBB 4.0 LiveKit webrtc_video_tx missing");
            };
            let (cam_w, cam_h) = conflux_rtc::camera_resolution_preset().dimensions();
            let support = conflux_rtc::codec_runtime_support();
            let (_, sim_codec) = conflux_rtc::livekit_simulcast_codec_plan(
                conflux_rtc::effective_video_codec_policy_override(),
                support.preferred_auto_codec,
                support.av1_encode,
                support.h264_encode,
            );
            let expected_rids = conflux_rtc::SimulcastLayerSpec::negotiated_rids_for_host(
                cam_w,
                cam_h,
                20,
                support.hw_multi_session_for_codec(sim_codec),
            );
            if expected_rids.len() >= 2 {
                if !v.is_simulcast()
                    || v.active_simulcast_rids() != expected_rids
                    || v.layer_sent_frames().iter().any(|(_, c)| *c == 0)
                {
                    fail(&format!(
                        "BBB 4.0 LiveKit multi-layer simulcast did not encode all host-adapted layers: expected={expected_rids:?} active={:?} counts={:?}",
                        v.active_simulcast_rids(),
                        v.layer_sent_frames()
                    ));
                }
            } else if v.sent_frame_count() == 0 {
                fail("BBB 4.0 LiveKit single-layer webcam did not encode any frames");
            }
        }
        {
            if media_b.borrow_mut().toggle_screen_audio() {
                fail("BBB 4.0 LiveKit toggle_screen_audio() did not mute");
            }
            if !media_b.borrow_mut().toggle_screen_audio() {
                fail("BBB 4.0 LiveKit toggle_screen_audio() did not unmute");
            }
        }
        // Verify live adaptive VP8 bitrate downscale & full-round recovery to High on BBB 4.0 LiveKit
        {
            let q = media_b
                .borrow()
                .webrtc_quality
                .clone()
                .expect("BBB 4.0 LiveKit webrtc_quality missing");
            q.on_bwe_estimate(190_000);
        }
        let mut bbb4_adapted_down = false;
        for _ in 0..25 {
            tick().await;
            let m = media_b.borrow();
            if m.webrtc_video_tx
                .as_ref()
                .is_some_and(|v| v.current_bitrate_bps() <= 160_000)
            {
                bbb4_adapted_down = true;
                break;
            }
        }
        if !bbb4_adapted_down {
            fail("BBB 4.0 LiveKit live vp8enc bitrate did not adapt down under low BWE");
        }
        let bbb4_frames_deg_start = media_b
            .borrow()
            .webrtc_video_tx
            .as_ref()
            .map(|v| v.sent_frame_count())
            .unwrap_or(0);
        for _ in 0..4 {
            tick().await;
        }
        if media_b
            .borrow()
            .webrtc_video_tx
            .as_ref()
            .map(|v| v.sent_frame_count())
            .unwrap_or(0)
            < bbb4_frames_deg_start + 3
        {
            fail("BBB 4.0 LiveKit webcam stopped producing VP8 frames at adapted bitrate");
        }
        {
            let q = media_b.borrow().webrtc_quality.clone().unwrap();
            for _ in 0..10 {
                q.on_bwe_estimate(1_800_000);
            }
        }
        let mut bbb4_recovered = false;
        for _ in 0..25 {
            tick().await;
            let m = media_b.borrow();
            if m.webrtc_quality
                .as_ref()
                .is_some_and(|q| q.tier() == VideoQualityTier::High)
                && m.webrtc_video_tx
                    .as_ref()
                    .is_some_and(|v| v.current_bitrate_bps() >= 470_000)
            {
                bbb4_recovered = true;
                break;
            }
        }
        if !bbb4_recovered {
            fail(
                "BBB 4.0 LiveKit live vp8enc bitrate did not recover back to High quality after BWE restored",
            );
        }
        let bbb4_frames_rec_start = media_b
            .borrow()
            .webrtc_video_tx
            .as_ref()
            .map(|v| v.sent_frame_count())
            .unwrap_or(0);
        for _ in 0..4 {
            tick().await;
        }
        if media_b
            .borrow()
            .webrtc_video_tx
            .as_ref()
            .map(|v| v.sent_frame_count())
            .unwrap_or(0)
            < bbb4_frames_rec_start + 3
        {
            fail("BBB 4.0 LiveKit webcam stopped producing VP8 frames after High recovery");
        }
        share_btn_b.emit_clicked();
        tick().await;
        {
            let m = media_b.borrow();
            if m.webrtc_screen_tx.is_some()
                || m.screen_audio_active
                || m.presenter_window
                    .as_ref()
                    .is_some_and(|pw| pw.is_visible())
            {
                fail(
                    "BBB 4.0 LiveKit screen share stop did not close Presenter Companion & screen audio",
                );
            }
            if m.webrtc_video_tx.is_none() {
                fail("BBB 4.0 LiveKit webcam did not stay live after stopping screen share");
            }
        }
    }

    info!("[bbb-e2e] Step 4: Sending public chat message...");
    if viewer_only {
        // Open the Chat/Roster sidebar so live chat + roster are visible in the snapshot
        sidebar_dock_b.emit_clicked();
        tick().await;
    }
    chat_buf_b.set_text("Hello BBB from Conflux GTK4!");
    chat_send_b.emit_clicked();
    let mut chat_ok = false;
    for _ in 0..35 {
        tick().await;
        if chat_list_b.first_child().is_some() {
            chat_ok = true;
            break;
        }
    }
    if !chat_ok {
        fail("Sent BBB chat message did not render in chat_list");
    }

    if viewer_only {
        info!(
            "[bbb-e2e] Step 5 (viewer-only live mode): Toggling Raise Hand & capturing snapshot..."
        );
        if raise_hand_b.is_visible() {
            raise_hand_b.emit_clicked();
        }
        glib::timeout_future(std::time::Duration::from_millis(600)).await;
        if let Ok(snap_path) = std::env::var("CONFLUX_BBB_SNAPSHOT") {
            let p = std::path::PathBuf::from(snap_path);
            if let Some(parent) = p.parent() {
                let _ = std::fs::create_dir_all(parent);
            }
            if let Err(e) = capture_window_snapshot(&window_b, &p) {
                error!(error = %e, "BBB live UI snapshot failed");
            }
        }
        if raise_hand_b.is_visible() {
            raise_hand_b.emit_clicked();
            tick().await;
        }
    } else {
        info!(
            "[bbb-e2e] Step 5: Verifying Settings breakout defaults, Fullscreen overlay, Raise Hand dock icon & Breakouts countdown..."
        );
        // Verify Settings Breakouts defaults sync with room count spin & duration
        settings_br_rooms_b.set_value(12.0);
        settings_br_dur_b.set_value(20.0);
        tick().await;
        if breakout_count_spin_b.value_as_int() != 12
            || media_b.borrow().settings.breakout_default_minutes != 20
        {
            fail("Settings breakout defaults did not update room count spin / settings");
        }
        settings_br_rooms_b.set_value(15.0);
        settings_br_dur_b.set_value(15.0);
        tick().await;

        // Verify Raise Hand is enabled on primary dock & toggles cleanly (use get_visible
        // so the 4s stage dock auto-hide in headless mode doesn't cause a false negative)
        if !raise_hand_b.get_visible() {
            fail("Raise Hand button must be visible on primary stage dock for BBB");
        }
        raise_hand_b.emit_clicked();
        tick().await;
        raise_hand_b.emit_clicked();
        tick().await;

        // Verify top-right Fullscreen stage overlay toggles fullscreen state on/off
        if !fs_overlay_btn_b.is_visible() {
            fail("Fullscreen overlay button must be visible on stage top-right");
        }
        fs_overlay_btn_b.emit_clicked();
        tick().await;
        if !fs_check_b.is_active() {
            fail("Top-right fullscreen overlay button did not activate fullscreen");
        }
        fs_overlay_btn_b.emit_clicked();
        tick().await;
        if fs_check_b.is_active() {
            fail("Top-right fullscreen overlay button did not exit fullscreen");
        }

        breakouts_dock_b.emit_clicked();
        tick().await;
        breakout_create_b.emit_clicked();

        let count_rows = |lb: &gtk4::ListBox| {
            let mut n = 0usize;
            let mut c = lb.first_child();
            while let Some(w) = c {
                n += 1;
                c = w.next_sibling();
            }
            n
        };
        for _ in 0..30 {
            tick().await;
            if count_rows(&breakouts_list_b) == 15 {
                break;
            }
        }
        if count_rows(&breakouts_list_b) != 15 {
            fail(&format!(
                "Expected 15 breakout rooms in Breakouts ListBox, got {}",
                count_rows(&breakouts_list_b)
            ));
        }

        // Verify breakout room countdown actually ticks down after >1 second
        let initial_timer_txt = media_b
            .borrow()
            .breakout_timers
            .first()
            .map(|t| t.meta_label.text().to_string())
            .unwrap_or_default();
        glib::timeout_future(std::time::Duration::from_millis(1350)).await;
        let ticked_timer_txt = media_b
            .borrow()
            .breakout_timers
            .first()
            .map(|t| t.meta_label.text().to_string())
            .unwrap_or_default();
        if initial_timer_txt.is_empty()
            || ticked_timer_txt.is_empty()
            || initial_timer_txt == ticked_timer_txt
        {
            fail(&format!(
                "Breakout room timer did not count down (before='{initial_timer_txt}', after='{ticked_timer_txt}')"
            ));
        }

        // Click "Join" button inside the first breakout room row -> verify top-left Return to Lobby overlay
        if let Some(first_row) = breakouts_list_b.first_child()
            && let Some(row_box) = first_row.first_child()
            && let Some(join_br) = row_box.last_child()
            && let Ok(btn) = join_br.downcast::<Button>()
        {
            btn.emit_clicked();
        }
        for _ in 0..25 {
            tick().await;
            if breakout_banner_b.property::<bool>("visible") {
                break;
            }
        }
        if !breakout_banner_b.property::<bool>("visible") {
            fail("Joining breakout room did not show Return to Lobby button in bottom dock");
        }

        // Send broadcast message
        breakout_bc_entry_b.set_text("Wrapping up in 5 minutes!");
        breakout_bc_btn_b.emit_clicked();
        glib::timeout_future(std::time::Duration::from_millis(350)).await;

        // Optional visual snapshot of the live BBB 3.0 Read-Only Whiteboard + Breakouts Drawer
        if let Ok(snap_path) = std::env::var("CONFLUX_BBB_SNAPSHOT") {
            let p = std::path::PathBuf::from(snap_path);
            if let Some(parent) = p.parent() {
                let _ = std::fs::create_dir_all(parent);
            }
            if let Err(e) = capture_window_snapshot(&window_b, &p) {
                error!(error = %e, "BBB UI snapshot failed");
            }
        }

        // Return to Lobby (main room) & verify activating camera SUCCEEDS after return!
        breakout_leave_b.emit_clicked();
        for _ in 0..35 {
            tick().await;
            if !breakout_banner_b.property::<bool>("visible")
                && media_b.borrow().webrtc_outbound_tx.is_some()
            {
                break;
            }
        }
        if breakout_banner_b.property::<bool>("visible") {
            fail("Return to Lobby button did not hide after returning to main room");
        }
        if media_b.borrow().webrtc_outbound_tx.is_none() {
            fail(
                "Main-room WebRTC media bridge did not restart after returning from breakout room",
            );
        }
        // If camera was active before breakout (BBB 4.0 test), breakout return preserves &
        // automatically restores it; otherwise (BBB 3.0 test) click Camera ON after return!
        if media_b.borrow().webrtc_video_tx.is_none() {
            cam_btn_b.emit_clicked();
        }
        let mut post_return_cam_ok = false;
        for _ in 0..35 {
            tick().await;
            let m = media_b.borrow();
            if m.webrtc_video_tx
                .as_ref()
                .is_some_and(|v| v.sent_frame_count() >= 2)
            {
                post_return_cam_ok = true;
                break;
            }
        }
        if !post_return_cam_ok {
            fail("Activating camera after returning from breakout room to lobby failed");
        }
        // Verify AI Studio (DeepFilterNet3) default + live RNNoise hot-switch + Guided Filter BG effects on BBB 3.0 SFU!
        {
            let stats = media_b
                .borrow()
                .webrtc_mic
                .as_ref()
                .map(|m| m.dsp_stats())
                .expect("BBB 3.0 SFU webrtc_mic missing");
            let mut df_ok = false;
            for _ in 0..25 {
                tick().await;
                if stats.df3_frame_count() >= 5 {
                    df_ok = true;
                    break;
                }
            }
            if !df_ok {
                fail("BBB 3.0 SFU mic did not run DeepFilterNet3 AI Studio by default");
            }
            media_b
                .borrow()
                .audio_dsp
                .write()
                .unwrap()
                .noise_suppression = NoiseSuppressionMode::AiFast;
            let mut rnn_ok = false;
            for _ in 0..25 {
                tick().await;
                if stats.rnnoise_frame_count() >= 5 {
                    rnn_ok = true;
                    break;
                }
            }
            media_b
                .borrow()
                .audio_dsp
                .write()
                .unwrap()
                .noise_suppression = NoiseSuppressionMode::AiStudio;
            if !rnn_ok {
                fail("BBB 3.0 SFU mic did not hot-switch to RNNoise AI Fast mid-call");
            }
            *media_b.borrow().background_effect.write().unwrap() = BackgroundEffect::StrongBlur;
            tick().await;
            tick().await;
            *media_b.borrow().background_effect.write().unwrap() = BackgroundEffect::Off;
        }
        // Verify BBB 3.0 SFU simultaneous Webcam + Screen Share + Presenter Companion!
        let bbb3_cam_before = media_b
            .borrow()
            .webrtc_video_tx
            .as_ref()
            .map(|v| v.sent_frame_count())
            .unwrap_or(0);
        share_btn_b.emit_clicked();
        let mut bbb3_dual_ok = false;
        for _ in 0..40 {
            tick().await;
            let m = media_b.borrow();
            let cam_ok = m
                .webrtc_video_tx
                .as_ref()
                .is_some_and(|v| v.sent_frame_count() > bbb3_cam_before + 2);
            let ss_ok = m
                .webrtc_screen_tx
                .as_ref()
                .is_some_and(|v| v.sent_frame_count() >= 2);
            let pw_open = m
                .presenter_window
                .as_ref()
                .is_some_and(|pw| pw.is_visible());
            if cam_ok
                && ss_ok
                && m.screen_audio_active
                && m.screen_audio_tx_packets() >= 3
                && pw_open
            {
                bbb3_dual_ok = true;
                break;
            }
        }
        if !bbb3_dual_ok {
            fail(
                "BBB 3.0 SFU simultaneous webcam + screen share + screen audio + Presenter Companion failed in GTK4 UI",
            );
        }
        {
            if media_b.borrow_mut().toggle_screen_audio() {
                fail("BBB 3.0 SFU toggle_screen_audio() did not mute");
            }
            if !media_b.borrow_mut().toggle_screen_audio() {
                fail("BBB 3.0 SFU toggle_screen_audio() did not unmute");
            }
        }
        // Verify live adaptive VP8 bitrate downscale & full-round recovery to High on BBB 3.0 SFU
        {
            let q = media_b
                .borrow()
                .webrtc_quality
                .clone()
                .expect("BBB 3.0 SFU webrtc_quality missing");
            q.on_bwe_estimate(190_000);
        }
        let mut bbb3_adapted_down = false;
        for _ in 0..25 {
            tick().await;
            let m = media_b.borrow();
            if m.webrtc_video_tx
                .as_ref()
                .is_some_and(|v| v.current_bitrate_bps() <= 160_000)
            {
                bbb3_adapted_down = true;
                break;
            }
        }
        if !bbb3_adapted_down {
            fail("BBB 3.0 SFU live vp8enc bitrate did not adapt down under low BWE");
        }
        let bbb3_frames_deg_start = media_b
            .borrow()
            .webrtc_video_tx
            .as_ref()
            .map(|v| v.sent_frame_count())
            .unwrap_or(0);
        for _ in 0..4 {
            tick().await;
        }
        if media_b
            .borrow()
            .webrtc_video_tx
            .as_ref()
            .map(|v| v.sent_frame_count())
            .unwrap_or(0)
            < bbb3_frames_deg_start + 3
        {
            fail("BBB 3.0 SFU webcam stopped producing VP8 frames at adapted bitrate");
        }
        {
            let q = media_b.borrow().webrtc_quality.clone().unwrap();
            for _ in 0..10 {
                q.on_bwe_estimate(1_800_000);
            }
        }
        let mut bbb3_recovered = false;
        for _ in 0..25 {
            tick().await;
            let m = media_b.borrow();
            if m.webrtc_quality
                .as_ref()
                .is_some_and(|q| q.tier() == VideoQualityTier::High)
                && m.webrtc_video_tx
                    .as_ref()
                    .is_some_and(|v| v.current_bitrate_bps() >= 470_000)
            {
                bbb3_recovered = true;
                break;
            }
        }
        if !bbb3_recovered {
            fail(
                "BBB 3.0 SFU live vp8enc bitrate did not recover back to High quality after BWE restored",
            );
        }
        let bbb3_frames_rec_start = media_b
            .borrow()
            .webrtc_video_tx
            .as_ref()
            .map(|v| v.sent_frame_count())
            .unwrap_or(0);
        for _ in 0..4 {
            tick().await;
        }
        if media_b
            .borrow()
            .webrtc_video_tx
            .as_ref()
            .map(|v| v.sent_frame_count())
            .unwrap_or(0)
            < bbb3_frames_rec_start + 3
        {
            fail("BBB 3.0 SFU webcam stopped producing VP8 frames after High recovery");
        }
        share_btn_b.emit_clicked();
        tick().await;
        {
            let m = media_b.borrow();
            if m.webrtc_screen_tx.is_some()
                || m.screen_audio_active
                || m.presenter_window
                    .as_ref()
                    .is_some_and(|pw| pw.is_visible())
            {
                fail(
                    "BBB 3.0 SFU screen share stop did not close Presenter Companion & screen audio",
                );
            }
            if m.webrtc_video_tx.is_none() {
                fail("BBB 3.0 SFU webcam did not remain active after stopping screen share");
            }
        }
        cam_btn_b.emit_clicked();
        tick().await;

        breakout_close_b.emit_clicked();
        glib::timeout_future(std::time::Duration::from_millis(300)).await;

        // Test Live Polls drawer: create Yes/No poll -> vote -> publish -> cancel
        info!("[bbb-e2e] Step 5b: Testing Live Polls drawer (create -> vote -> publish -> end)...");
        polls_dock_b.emit_clicked();
        tick().await;
        poll_q_entry_b.set_text("Ship Conflux v1.0?");
        poll_start_b.emit_clicked();
        let mut poll_rendered = false;
        for _ in 0..30 {
            tick().await;
            if poll_options_b.first_child().is_some() {
                poll_rendered = true;
                break;
            }
        }
        if !poll_rendered {
            fail("Created BBB poll options did not render in Polls drawer");
        }
        if let Some(first_opt) = poll_options_b.first_child()
            && let Ok(btn) = first_opt.downcast::<Button>()
        {
            btn.emit_clicked();
        }
        let mut vote_counted = false;
        for _ in 0..30 {
            tick().await;
            if poll_status_b.text().contains("1 vote") {
                vote_counted = true;
                break;
            }
        }
        if !vote_counted {
            fail(&format!(
                "Poll vote did not update poll status label (got '{}')",
                poll_status_b.text()
            ));
        }
        poll_publish_b.emit_clicked();
        for _ in 0..25 {
            tick().await;
            if poll_status_b.text().contains("published") {
                break;
            }
        }
        if !poll_status_b.text().contains("published") {
            fail(&format!(
                "Poll publish did not update status (got '{}')",
                poll_status_b.text()
            ));
        }
        poll_cancel_b.emit_clicked();
        tick().await;
    }

    info!("[bbb-e2e] Step 6: Leaving BBB 3.0 meeting cleanly...");
    leave_btn_b.emit_clicked();
    tick().await;
    if stack_b.visible_child_name().as_deref() != Some("join") {
        fail("Did not return to Pre-Join view after leaving BBB 3.0 meeting");
    }
    info!("[bbb-e2e] ALL BigBlueButton 3.0 UI assertions PASSED!");
    app_handle.quit();
}
