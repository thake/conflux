use super::TestHarnessHandles;
use crate::snapshot_demo::capture_window_snapshot;
use crate::stage::rebuild_stage;
use crate::state::{LayoutMode, hot_switch_audio_devices, hot_switch_camera_device};
use conflux_media::{BackgroundEffect, BackgroundPreset, NoiseSuppressionMode, VideoQualityTier};
use gtk4::prelude::*;
use gtk4::{Button, glib};
use std::rc::Rc;
use tracing::{error, info};

pub(crate) fn spawn_bbb_e2e_test(h: TestHarnessHandles) {
    let window_b = h.window.clone();
    let probe_btn_b = h.probe_btn.clone();
    let name_entry_b = h.name_entry.clone();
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
    let lobby_label_b = h.lobby_label.clone();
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
    let hw_accel_b = h.hw_accel_check.clone();
    let simulcast_b = h.simulcast_check.clone();
    let ns_dropdown_b = h.ns_dropdown.clone();
    let aec_check_b = h.aec_check.clone();
    let agc_check_b = h.agc_check.clone();
    let local_pip_b = h.local_preview_picture.clone();
    let local_pip_frame_b = h.local_preview_frame.clone();
    let media_b = Rc::clone(&h.media);
    let app_handle = h.app.clone();
    glib::spawn_future_local(async move {
        let fail = |msg: &str| -> ! {
            error!("[bbb-e2e] FAILED: {msg}");
            std::process::exit(1);
        };
        let tick = || glib::timeout_future(std::time::Duration::from_millis(120));

        let viewer_only = std::env::var("CONFLUX_BBB_VIEWER_ONLY").is_ok();
        let test_lk_media = std::env::var("CONFLUX_BBB_TEST_LIVEKIT_MEDIA").is_ok();
        let standalone_livekit = std::env::var("CONFLUX_LIVEKIT_UI_E2E").is_ok();
        let jitsi_ui_e2e = std::env::var("CONFLUX_JITSI_UI_E2E").is_ok();
        let matrix_ui_e2e = std::env::var("CONFLUX_MATRIX_UI_E2E").is_ok();
        let cms_ui_e2e = std::env::var("CONFLUX_CMS_UI_E2E").is_ok();
        let expect_fail = std::env::var("CONFLUX_UI_EXPECT_FAIL").ok();

        if let Some(expected_mode) = expect_fail {
            info!(mode = %expected_mode, "[ui-fault-e2e] Verifying real GTK4 UI fault recovery...");
            join_btn_b.emit_clicked();
            let mut handled = false;
            for _ in 0..80 {
                tick().await;
                let js = join_status_b.text().to_ascii_lowercase();
                let ll = lobby_label_b.text().to_ascii_lowercase();
                let cur = stack_b.visible_child_name().unwrap_or_default();
                if cur == "meeting" {
                    fail(&format!(
                        "UI unexpectedly entered 'meeting' during expected fault '{expected_mode}'"
                    ));
                }
                let matched = match expected_mode.as_str() {
                    "lobby_denied" => {
                        js.contains("denied")
                            || js.contains("reject")
                            || js.contains("declined")
                            || js.contains("not admitted")
                            || ll.contains("denied")
                            || ll.contains("reject")
                    }
                    "unreachable" => {
                        js.contains("fail")
                            || js.contains("error")
                            || js.contains("connect")
                            || js.contains("refused")
                            || js.contains("legacy")
                            || js.contains("2.")
                            || js.contains("unauthorized")
                            || js.contains("passcode")
                            || js.contains("401")
                    }
                    "auth_error" => {
                        js.contains("401")
                            || js.contains("unauthorized")
                            || js.contains("passcode")
                            || js.contains("auth")
                            || js.contains("denied")
                            || js.contains("fail")
                    }
                    "legacy_2x" => {
                        js.contains("2.")
                            || js.contains("legacy")
                            || js.contains("unsupported")
                            || js.contains("3.0")
                            || js.contains("fail")
                    }
                    _ => !js.is_empty(),
                };
                if matched {
                    info!(
                        mode = %expected_mode,
                        stack = %cur,
                        join_status = %join_status_b.text(),
                        lobby = %lobby_label_b.text(),
                        "[ui-fault-e2e] Clean GTK4 UI fault recovery verified!"
                    );
                    handled = true;
                    break;
                }
            }
            if !handled {
                fail(&format!(
                    "GTK4 UI did not surface fault '{expected_mode}' (stack={:?}, join_status='{}', lobby='{}')",
                    stack_b.visible_child_name(),
                    join_status_b.text(),
                    lobby_label_b.text()
                ));
            }
            app_handle.quit();
            return;
        }

        if matrix_ui_e2e {
            info!("[matrix-ui-e2e] Step 1: Probing MatrixRTC / Element Call URL...");
            probe_btn_b.emit_clicked();
            for _ in 0..50 {
                tick().await;
                if join_status_b.text().contains("MatrixRTC") {
                    break;
                }
            }
            if !join_status_b.text().contains("MatrixRTC") {
                fail(&format!(
                    "Expected MatrixRTC probe summary, got '{}'",
                    join_status_b.text()
                ));
            }
            info!("[matrix-ui-e2e] Step 2: Joining MatrixRTC room...");
            join_btn_b.emit_clicked();
            for _ in 0..90 {
                tick().await;
                if stack_b.visible_child_name().as_deref() == Some("meeting") {
                    break;
                }
            }
            if stack_b.visible_child_name().as_deref() != Some("meeting") {
                fail(&format!(
                    "Did not enter 'meeting' view on MatrixRTC join (status='{}')",
                    join_status_b.text()
                ));
            }
            for _ in 0..60 {
                tick().await;
                if media_b.borrow().webrtc_mic.is_some()
                    && media_b.borrow().webrtc_outbound_tx.is_some()
                {
                    break;
                }
            }
            if media_b.borrow().webrtc_mic.is_none() {
                fail("MatrixRTC WebRTC mic did not initialize in GTK4 UI");
            }
            if !sidebar_dock_b.get_visible() {
                fail("Chat dock button must be visible for MatrixRTC");
            }
            if hide_wb_check_b.get_visible() {
                fail("Hide Whiteboard option must be hidden for MatrixRTC");
            }
            if breakouts_dock_b.property::<bool>("visible") {
                fail("Breakouts dock button must be hidden for MatrixRTC");
            }
            if !polls_dock_b.property::<bool>("visible") {
                fail("Polls dock button must be visible for MatrixRTC");
            }
            if !raise_hand_b.is_visible() {
                fail("Raise Hand button must be visible for MatrixRTC");
            }
            if media_b
                .borrow()
                .webrtc_mic
                .as_ref()
                .is_some_and(|w| w.is_muted())
            {
                mic_btn_b.emit_clicked();
            }
            cam_btn_b.emit_clicked();
            let mut av_ok = false;
            for _ in 0..50 {
                tick().await;
                let m = media_b.borrow();
                if m.webrtc_mic
                    .as_ref()
                    .is_some_and(|w| w.sent_packet_count() >= 5)
                    && m.webrtc_video_tx
                        .as_ref()
                        .is_some_and(|v| v.sent_frame_count() >= 3)
                    && local_pip_b.paintable().is_some()
                {
                    av_ok = true;
                    break;
                }
            }
            if !av_ok {
                fail("MatrixRTC mic/webcam did not emit live Opus/VP8 frames in GTK4 UI");
            }
            let mut rx_ok = false;
            for _ in 0..90 {
                tick().await;
                let m = media_b.borrow();
                let audio_rx = m
                    .webrtc_audio_rx_packets
                    .load(std::sync::atomic::Ordering::Relaxed);
                let has_tile = m
                    .remote_tiles
                    .iter()
                    .any(|t| t.paintable.intrinsic_width() >= 160);
                if audio_rx >= 15 && has_tile {
                    rx_ok = true;
                    break;
                }
            }
            if !rx_ok {
                let m = media_b.borrow();
                fail(&format!(
                    "Live MatrixRTC GTK4 UI did not decode inbound Opus/VP8 via LiveKit SFU (audio_rx={}, remote_tiles={})",
                    m.webrtc_audio_rx_packets
                        .load(std::sync::atomic::Ordering::Relaxed),
                    m.remote_tiles.len()
                ));
            }
            chat_buf_b.set_text("Hello from GTK4 MatrixRTC UI!");
            chat_send_b.emit_clicked();
            for _ in 0..10 {
                tick().await;
            }
            leave_btn_b.emit_clicked();
            tick().await;
            if stack_b.visible_child_name().as_deref() != Some("join") {
                fail("Did not return to Pre-Join view after leaving MatrixRTC");
            }
            info!("[matrix-ui-e2e] ALL MatrixRTC / Element Call GTK4 UI assertions PASSED!");
            app_handle.quit();
            return;
        }

        if jitsi_ui_e2e {
            info!("[jitsi-ui-e2e] Step 1: Probing Jitsi Meet URL...");
            probe_btn_b.emit_clicked();
            for _ in 0..50 {
                tick().await;
                if join_status_b.text().contains("Jitsi Meet") {
                    break;
                }
            }
            if !join_status_b.text().contains("Jitsi Meet") {
                fail(&format!(
                    "Expected Jitsi Meet probe summary, got '{}'",
                    join_status_b.text()
                ));
            }
            info!("[jitsi-ui-e2e] Step 2: Joining Jitsi Meet room...");
            join_btn_b.emit_clicked();
            for _ in 0..80 {
                tick().await;
                if stack_b.visible_child_name().as_deref() == Some("meeting") {
                    break;
                }
            }
            if stack_b.visible_child_name().as_deref() != Some("meeting") {
                fail(&format!(
                    "Did not enter 'meeting' view on Jitsi Meet join (status='{}')",
                    join_status_b.text()
                ));
            }
            for _ in 0..60 {
                tick().await;
                if media_b.borrow().webrtc_mic.is_some()
                    && media_b.borrow().webrtc_outbound_tx.is_some()
                {
                    break;
                }
            }
            if media_b.borrow().webrtc_mic.is_none() {
                fail("Jitsi Meet WebRTC mic did not initialize in GTK4 UI");
            }
            if !sidebar_dock_b.get_visible() {
                fail("Chat dock button must be visible for Jitsi Meet");
            }
            if !raise_hand_b.is_visible() {
                fail("Raise Hand button must be visible for Jitsi Meet");
            }
            if hide_wb_check_b.get_visible() {
                fail("Hide Whiteboard option must be hidden for Jitsi Meet");
            }
            if !breakouts_dock_b.property::<bool>("visible") {
                fail("Breakouts dock button must be visible for Jitsi Meet");
            }
            if !polls_dock_b.property::<bool>("visible") {
                fail("Polls dock button must be visible for Jitsi Meet");
            }
            if media_b
                .borrow()
                .webrtc_mic
                .as_ref()
                .is_some_and(|w| w.is_muted())
            {
                mic_btn_b.emit_clicked();
            }
            cam_btn_b.emit_clicked();
            let mut av_ok = false;
            for _ in 0..50 {
                tick().await;
                let m = media_b.borrow();
                if m.webrtc_mic
                    .as_ref()
                    .is_some_and(|w| w.sent_packet_count() >= 5)
                    && m.webrtc_video_tx
                        .as_ref()
                        .is_some_and(|v| v.sent_frame_count() >= 3)
                    && local_pip_b.paintable().is_some()
                {
                    av_ok = true;
                    break;
                }
            }
            if !av_ok {
                fail("Jitsi Meet mic/webcam did not emit live Opus/VP8 frames in GTK4 UI");
            }
            // Wait for real remote JVB audio + decoded video tile from the live peer
            let mut rx_ok = false;
            for _ in 0..90 {
                tick().await;
                let m = media_b.borrow();
                let audio_rx = m
                    .webrtc_audio_rx_packets
                    .load(std::sync::atomic::Ordering::Relaxed);
                let has_tile = m
                    .remote_tiles
                    .iter()
                    .any(|t| t.paintable.intrinsic_width() >= 160);
                if audio_rx >= 15 && has_tile {
                    rx_ok = true;
                    break;
                }
            }
            if !rx_ok {
                let m = media_b.borrow();
                fail(&format!(
                    "Live Jitsi Meet GTK4 UI did not decode inbound Opus/VP8 via JVB (audio_rx={}, remote_tiles={})",
                    m.webrtc_audio_rx_packets
                        .load(std::sync::atomic::Ordering::Relaxed),
                    m.remote_tiles.len()
                ));
            }
            // Verify Raise Hand + Chat send over live Prosody MUC
            raise_hand_b.emit_clicked();
            tick().await;
            chat_buf_b.set_text("Hello from GTK4 Jitsi UI!");
            chat_send_b.emit_clicked();
            for _ in 0..8 {
                tick().await;
            }
            leave_btn_b.emit_clicked();
            tick().await;
            if stack_b.visible_child_name().as_deref() != Some("join") {
                fail("Did not return to Pre-Join view after leaving Jitsi Meet");
            }
            info!("[jitsi-ui-e2e] ALL Jitsi Meet GTK4 UI assertions PASSED!");
            app_handle.quit();
            return;
        }

        if standalone_livekit {
            info!("[livekit-ui-e2e] Step 1: Probing standalone LiveKit URL...");
            probe_btn_b.emit_clicked();
            for _ in 0..50 {
                tick().await;
                if join_status_b.text().contains("LiveKit") {
                    break;
                }
            }
            if !join_status_b.text().contains("LiveKit") {
                fail(&format!(
                    "Expected LiveKit probe summary, got '{}'",
                    join_status_b.text()
                ));
            }
            info!("[livekit-ui-e2e] Step 2: Joining standalone LiveKit room...");
            join_btn_b.emit_clicked();
            for _ in 0..80 {
                tick().await;
                if stack_b.visible_child_name().as_deref() == Some("meeting") {
                    break;
                }
            }
            if stack_b.visible_child_name().as_deref() != Some("meeting") {
                fail(&format!(
                    "Did not enter 'meeting' view on LiveKit join (status='{}')",
                    join_status_b.text()
                ));
            }
            // Wait for WebRTC media bridge
            for _ in 0..60 {
                tick().await;
                if media_b.borrow().webrtc_mic.is_some()
                    && media_b.borrow().webrtc_outbound_tx.is_some()
                {
                    break;
                }
            }
            if media_b.borrow().webrtc_mic.is_none() {
                fail("Standalone LiveKit WebRTC mic did not initialize in GTK4 UI");
            }
            // Capability-driven UI assertions: Standalone LiveKit supports DataChannel Chat,
            // while Whiteboard, Breakouts, Polls, and Raise Hand stay hidden.
            if !sidebar_dock_b.get_visible() {
                fail("Chat dock button must be visible for Standalone LiveKit DataChannel chat");
            }
            if hide_wb_check_b.get_visible() {
                fail("Hide Whiteboard option must be hidden for Standalone LiveKit");
            }
            if breakouts_dock_b.property::<bool>("visible") {
                fail("Breakouts dock button must be hidden for Standalone LiveKit");
            }
            if polls_dock_b.property::<bool>("visible") {
                fail("Polls dock button must be hidden for Standalone LiveKit");
            }
            if raise_hand_b.is_visible() {
                fail("Raise Hand button must be hidden for Standalone LiveKit");
            }
            // Unmute mic + Camera ON -> OFF -> ON + Screen Share ON -> OFF + Speaker mute
            if media_b
                .borrow()
                .webrtc_mic
                .as_ref()
                .is_some_and(|w| w.is_muted())
            {
                mic_btn_b.emit_clicked();
            }
            cam_btn_b.emit_clicked();
            let mut av_ok = false;
            for _ in 0..45 {
                tick().await;
                let m = media_b.borrow();
                if m.webrtc_mic
                    .as_ref()
                    .is_some_and(|w| w.sent_packet_count() >= 5)
                    && m.webrtc_video_tx
                        .as_ref()
                        .is_some_and(|v| v.sent_frame_count() >= 3)
                    && local_pip_b.paintable().is_some()
                {
                    av_ok = true;
                    break;
                }
            }
            if !av_ok {
                fail("Standalone LiveKit mic/webcam did not emit live Opus/VP8 frames in GTK4 UI");
            }
            if std::env::var("CONFLUX_EXPECT_REMOTE_LIVEKIT_AV").is_ok() {
                let mut rx_ok = false;
                for _ in 0..80 {
                    tick().await;
                    let m = media_b.borrow();
                    let audio_rx = m
                        .webrtc_audio_rx_packets
                        .load(std::sync::atomic::Ordering::Relaxed);
                    let has_tile = m
                        .remote_tiles
                        .iter()
                        .any(|t| t.paintable.intrinsic_width() >= 160);
                    if audio_rx >= 20 && has_tile {
                        rx_ok = true;
                        break;
                    }
                }
                if !rx_ok {
                    let m = media_b.borrow();
                    fail(&format!(
                        "Live Standalone LiveKit GTK4 UI did not decode inbound Opus/VP8 from remote peer (audio_rx={}, remote_tiles={})",
                        m.webrtc_audio_rx_packets
                            .load(std::sync::atomic::Ordering::Relaxed),
                        m.remote_tiles.len()
                    ));
                }
                // Verify GTK4 stage viewport tracking reported the remote LiveKit video mid
                // and updates priority/dimensions cleanly across layout switches (Gallery -> Speaker -> Gallery)
                {
                    let remote_mid = {
                        let m = media_b.borrow();
                        let Some(mid) = m.remote_tiles.iter().find_map(|t| t.mid.clone()) else {
                            fail("Live Standalone LiveKit remote tile is missing WebRTC mid");
                        };
                        if !m.last_viewport_reports.contains_key(&mid) {
                            fail(&format!(
                                "GTK4 stage did not emit receive-side viewport report for remote mid '{mid}'"
                            ));
                        }
                        mid
                    };
                    media_b.borrow_mut().layout_mode = LayoutMode::Speaker;
                    rebuild_stage(
                        &stage_container_b,
                        &video_picture_b,
                        &local_pip_frame_b,
                        &media_b,
                        &layout_btn_b,
                    );
                    tick().await;
                    let speaker_vp = media_b
                        .borrow()
                        .last_viewport_reports
                        .get(&remote_mid)
                        .copied();
                    if !speaker_vp
                        .is_some_and(|(w, h, vis, prio)| vis && w >= 320 && h >= 240 && prio == 1)
                    {
                        fail(&format!(
                            "Speaker spotlight viewport did not promote remote mid '{remote_mid}' to priority=1: {speaker_vp:?}"
                        ));
                    }
                    media_b.borrow_mut().layout_mode = LayoutMode::Gallery;
                    rebuild_stage(
                        &stage_container_b,
                        &video_picture_b,
                        &local_pip_frame_b,
                        &media_b,
                        &layout_btn_b,
                    );
                    tick().await;
                }
            }
            // Verify protocol-independent Audio DSP (AI Studio DeepFilterNet3 default + live RNNoise hot-switch)
            // and upgraded video background effects (Guided Filter blur & virtual BG) on Standalone LiveKit!
            {
                let stats = media_b
                    .borrow()
                    .webrtc_mic
                    .as_ref()
                    .map(|m| m.dsp_stats())
                    .expect("Standalone LiveKit webrtc_mic missing");
                if stats.df3_frame_count() < 5 {
                    fail(&format!(
                        "Standalone LiveKit mic did not run DeepFilterNet3 AI Studio by default (df3_frames={})",
                        stats.df3_frame_count()
                    ));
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
                    fail("Standalone LiveKit mic did not hot-switch to RNNoise AI Fast mid-call");
                }
                *media_b.borrow().background_effect.write().unwrap() = BackgroundEffect::StrongBlur;
                tick().await;
                tick().await;
                *media_b.borrow().background_effect.write().unwrap() =
                    BackgroundEffect::Preset(BackgroundPreset::ModernOffice);
                tick().await;
                tick().await;
                *media_b.borrow().background_effect.write().unwrap() = BackgroundEffect::Off;
            }
            // Simultaneous Webcam + Screen Share + Presenter Companion on Standalone LiveKit!
            let cam_frames_before = media_b
                .borrow()
                .webrtc_video_tx
                .as_ref()
                .map(|v| v.sent_frame_count())
                .unwrap_or(0);
            share_btn_b.emit_clicked();
            let mut ss_ok = false;
            for _ in 0..40 {
                tick().await;
                let m = media_b.borrow();
                let cam_still_flowing = m
                    .webrtc_video_tx
                    .as_ref()
                    .is_some_and(|v| v.sent_frame_count() > cam_frames_before + 2);
                let ss_flowing = m
                    .webrtc_screen_tx
                    .as_ref()
                    .is_some_and(|v| v.sent_frame_count() >= 2);
                let pw_open = m
                    .presenter_window
                    .as_ref()
                    .is_some_and(|pw| pw.is_visible());
                if m.fake_screen_sharing
                    && ss_flowing
                    && m.screen_audio_active
                    && m.screen_audio_tx_packets() >= 3
                    && cam_still_flowing
                    && local_pip_b.paintable().is_some()
                    && pw_open
                {
                    ss_ok = true;
                    break;
                }
            }
            if !ss_ok {
                let m = media_b.borrow();
                fail(&format!(
                    "Standalone LiveKit simultaneous webcam + screen share + screen audio + Presenter Companion failed in GTK4 UI: fake_ss={} ss_frames={:?} sa_active={} sa_pkts={} cam_before={} cam_now={:?} pip={} pw_open={}",
                    m.fake_screen_sharing,
                    m.webrtc_screen_tx.as_ref().map(|v| v.sent_frame_count()),
                    m.screen_audio_active,
                    m.screen_audio_tx_packets(),
                    cam_frames_before,
                    m.webrtc_video_tx.as_ref().map(|v| v.sent_frame_count()),
                    local_pip_b.paintable().is_some(),
                    m.presenter_window
                        .as_ref()
                        .is_some_and(|pw| pw.is_visible()),
                ));
            }
            {
                let m = media_b.borrow();
                let Some(ref v) = m.webrtc_video_tx else {
                    fail("Standalone LiveKit webrtc_video_tx missing");
                };
                if !v.is_simulcast()
                    || v.active_simulcast_rids() != vec!["q", "h", "f"]
                    || v.layer_sent_frames().iter().any(|(_, c)| *c == 0)
                {
                    fail(&format!(
                        "Standalone LiveKit multi-layer simulcast (q/h/f) did not encode all 3 layers: active={:?} counts={:?}",
                        v.active_simulcast_rids(),
                        v.layer_sent_frames()
                    ));
                }
            }
            {
                if media_b.borrow_mut().toggle_screen_audio() {
                    fail("Standalone LiveKit toggle_screen_audio() did not mute");
                }
                if !media_b.borrow_mut().toggle_screen_audio() {
                    fail("Standalone LiveKit toggle_screen_audio() did not unmute");
                }
            }
            // Verify live adaptive VP8 bitrate downscale & full-round recovery to High on Standalone LiveKit
            {
                let q = media_b
                    .borrow()
                    .webrtc_quality
                    .clone()
                    .expect("Standalone LiveKit webrtc_quality missing");
                q.on_bwe_estimate(190_000);
            }
            let mut lk_adapted_down = false;
            for _ in 0..25 {
                tick().await;
                let m = media_b.borrow();
                if m.webrtc_video_tx
                    .as_ref()
                    .is_some_and(|v| v.current_bitrate_bps() <= 160_000)
                {
                    lk_adapted_down = true;
                    break;
                }
            }
            if !lk_adapted_down {
                fail("Standalone LiveKit live vp8enc bitrate did not adapt down under low BWE");
            }
            if media_b
                .borrow()
                .webrtc_video_tx
                .as_ref()
                .map(|v| v.active_simulcast_rids())
                .unwrap_or_default()
                != vec!["q".to_string()]
            {
                fail("Standalone LiveKit simulcast did not suspend h & f layers under low BWE");
            }
            let lk_frames_degraded_start = media_b
                .borrow()
                .webrtc_video_tx
                .as_ref()
                .map(|v| v.sent_frame_count())
                .unwrap_or(0);
            for _ in 0..4 {
                tick().await;
            }
            let lk_frames_degraded_end = media_b
                .borrow()
                .webrtc_video_tx
                .as_ref()
                .map(|v| v.sent_frame_count())
                .unwrap_or(0);
            if lk_frames_degraded_end < lk_frames_degraded_start + 3 {
                fail("Standalone LiveKit webcam stopped producing VP8 frames at adapted bitrate");
            }
            {
                let q = media_b.borrow().webrtc_quality.clone().unwrap();
                for _ in 0..10 {
                    q.on_bwe_estimate(1_800_000);
                }
            }
            let mut lk_recovered = false;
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
                    lk_recovered = true;
                    break;
                }
            }
            if !lk_recovered {
                fail(
                    "Standalone LiveKit live vp8enc bitrate did not recover back to High quality after BWE restored",
                );
            }
            let lk_frames_rec_start = media_b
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
                < lk_frames_rec_start + 3
            {
                fail("Standalone LiveKit webcam stopped producing VP8 frames after High recovery");
            }
            if media_b
                .borrow()
                .webrtc_video_tx
                .as_ref()
                .map(|v| v.active_simulcast_rids())
                .unwrap_or_default()
                != vec!["q".to_string(), "h".to_string(), "f".to_string()]
            {
                fail(
                    "Standalone LiveKit simulcast did not resume all 3 layers (q/h/f) after High recovery",
                );
            }
            // Verify Settings -> Simulcast toggle (false -> single-layer, true -> 3-layer) + HW-Accel CPU fallback + Standard NS / AEC / AGC
            simulcast_b.set_active(false);
            tick().await;
            if media_b
                .borrow()
                .webrtc_video_tx
                .as_ref()
                .is_some_and(|v| v.is_simulcast())
            {
                fail("Disabling Simulcast setting did not rebuild single-layer webcam encoder");
            }
            simulcast_b.set_active(true);
            tick().await;
            if !media_b
                .borrow()
                .webrtc_video_tx
                .as_ref()
                .is_some_and(|v| v.is_simulcast())
            {
                fail("Re-enabling Simulcast setting did not restore 3-layer simulcast encoder");
            }
            hw_accel_b.set_active(false);
            tick().await;
            if conflux_media::is_hw_accel_enabled() {
                fail("Disabling HW-Accel did not switch to CPU fallback on Standalone LiveKit");
            }
            hw_accel_b.set_active(true);
            tick().await;
            ns_dropdown_b.set_selected(2);
            aec_check_b.set_active(false);
            agc_check_b.set_active(false);
            tick().await;
            ns_dropdown_b.set_selected(0);
            aec_check_b.set_active(true);
            agc_check_b.set_active(true);
            tick().await;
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
                        "Standalone LiveKit screen share stop did not clean up screen sender, screen audio & Presenter Companion",
                    );
                }
                if m.webrtc_video_tx.is_none() || local_pip_b.paintable().is_none() {
                    fail(
                        "Standalone LiveKit webcam did not remain active after stopping screen share",
                    );
                }
            }
            cam_btn_b.emit_clicked();
            tick().await;
            speaker_btn_b.emit_clicked();
            tick().await;
            if !media_b
                .borrow()
                .webrtc_speaker_muted
                .load(std::sync::atomic::Ordering::Relaxed)
            {
                fail("Speaker mute did not toggle on Standalone LiveKit");
            }
            speaker_btn_b.emit_clicked();
            tick().await;
            leave_btn_b.emit_clicked();
            tick().await;
            if stack_b.visible_child_name().as_deref() != Some("join") {
                fail("Did not return to Pre-Join view after leaving Standalone LiveKit");
            }
            info!("[livekit-ui-e2e] ALL Standalone LiveKit GTK4 UI assertions PASSED!");
            app_handle.quit();
            return;
        }

        if cms_ui_e2e {
            info!("[cms-ui-e2e] Step 1: Probing Cisco Meeting Server URL...");
            probe_btn_b.emit_clicked();
            for _ in 0..50 {
                tick().await;
                if join_status_b.text().contains("Cisco Meeting Server") {
                    break;
                }
            }
            if !join_status_b.text().contains("Cisco Meeting Server") {
                fail(&format!(
                    "Expected Cisco Meeting Server probe summary, got '{}'",
                    join_status_b.text()
                ));
            }

            info!("[cms-ui-e2e] Step 2: Joining Cisco Meeting Server room...");
            let expect_cms_bidir = std::env::var("CONFLUX_EXPECT_CMS_BIDIR").is_ok();
            join_btn_b.emit_clicked();
            let mut saw_cms_lobby = false;
            for _ in 0..80 {
                tick().await;
                match stack_b.visible_child_name().as_deref() {
                    Some("lobby") => saw_cms_lobby = true,
                    Some("meeting") if !expect_cms_bidir || saw_cms_lobby => break,
                    _ => {}
                }
            }
            if expect_cms_bidir && !saw_cms_lobby {
                fail("Expected CMS Waiting Room / Lobby page before meeting admission");
            }
            if stack_b.visible_child_name().as_deref() != Some("meeting") {
                fail(&format!(
                    "Did not enter 'meeting' view on CMS join (status='{}')",
                    join_status_b.text()
                ));
            }
            for _ in 0..60 {
                tick().await;
                if media_b.borrow().webrtc_mic.is_some()
                    && media_b.borrow().webrtc_outbound_tx.is_some()
                {
                    break;
                }
            }
            if media_b.borrow().webrtc_mic.is_none() {
                fail("CMS WebRTC mic did not initialize in GTK4 UI");
            }

            // Capability-driven UI assertions: CMS exposes Raise Hand + Chat, NOT Breakouts, Polls, or BBB Whiteboard
            if breakouts_dock_b.property::<bool>("visible") {
                fail("Breakouts dock button must be hidden for Cisco Meeting Server");
            }
            if polls_dock_b.property::<bool>("visible") {
                fail("Polls dock button must be hidden for Cisco Meeting Server");
            }
            if hide_wb_check_b.get_visible() {
                fail("Hide Whiteboard option must be hidden for Cisco Meeting Server");
            }
            if !raise_hand_b.get_visible() {
                fail("Raise Hand button must be visible for Cisco Meeting Server");
            }
            // Exercise Raise Hand toggle
            raise_hand_b.emit_clicked();
            tick().await;
            raise_hand_b.emit_clicked();
            tick().await;

            // Exercise Chat send & rendered row
            chat_buf_b.set_text("Hello CMS from GTK4 UI!");
            chat_send_b.emit_clicked();
            let mut chat_rendered = false;
            for _ in 0..35 {
                tick().await;
                let mut child = chat_list_b.first_child();
                while let Some(w) = child {
                    if w.first_child().is_some() {
                        chat_rendered = true;
                        break;
                    }
                    child = w.next_sibling();
                }
                if chat_rendered {
                    break;
                }
            }
            if !chat_rendered {
                fail("CMS chat message did not render in GTK4 chat list");
            }

            // Unmute mic + Camera ON
            if media_b
                .borrow()
                .webrtc_mic
                .as_ref()
                .is_some_and(|w| w.is_muted())
            {
                mic_btn_b.emit_clicked();
            }
            cam_btn_b.emit_clicked();
            let mut av_ok = false;
            for _ in 0..45 {
                tick().await;
                let m = media_b.borrow();
                if m.webrtc_mic
                    .as_ref()
                    .is_some_and(|w| w.sent_packet_count() >= 5)
                    && m.webrtc_video_tx
                        .as_ref()
                        .is_some_and(|v| v.sent_frame_count() >= 3)
                    && local_pip_b.paintable().is_some()
                {
                    av_ok = true;
                    break;
                }
            }
            if !av_ok {
                fail("CMS mic/webcam did not emit live Opus/VP8 frames in GTK4 UI");
            }
            if expect_cms_bidir {
                let mut cms_rx_ok = false;
                for _ in 0..60 {
                    tick().await;
                    let m = media_b.borrow();
                    let rx_a = m
                        .webrtc_audio_rx_packets
                        .load(std::sync::atomic::Ordering::Relaxed);
                    let has_tile = m
                        .remote_tiles
                        .iter()
                        .any(|t| t.paintable.intrinsic_width() >= 320);
                    if rx_a >= 10 && has_tile {
                        cms_rx_ok = true;
                        break;
                    }
                }
                if !cms_rx_ok {
                    let m = media_b.borrow();
                    fail(&format!(
                        "CMS GTK4 UI did not decode inbound DTLS-SRTP Opus/VP8 from remote peer (rx_audio={}, tiles={})",
                        m.webrtc_audio_rx_packets
                            .load(std::sync::atomic::Ordering::Relaxed),
                        m.remote_tiles.len()
                    ));
                }
            }

            // Verify protocol-independent Audio DSP (DeepFilterNet3 AI Studio default + RNNoise hot-switch)
            // and Guided-Filter video background effects on CMS!
            {
                let stats = media_b
                    .borrow()
                    .webrtc_mic
                    .as_ref()
                    .map(|m| m.dsp_stats())
                    .expect("CMS webrtc_mic missing");
                if stats.df3_frame_count() < 5 {
                    fail(&format!(
                        "CMS mic did not run DeepFilterNet3 AI Studio by default (df3_frames={})",
                        stats.df3_frame_count()
                    ));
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
                    fail("CMS mic did not hot-switch to RNNoise AI Fast mid-call");
                }
                *media_b.borrow().background_effect.write().unwrap() = BackgroundEffect::StrongBlur;
                tick().await;
                tick().await;
                *media_b.borrow().background_effect.write().unwrap() =
                    BackgroundEffect::Preset(BackgroundPreset::ModernOffice);
                tick().await;
                tick().await;
                *media_b.borrow().background_effect.write().unwrap() = BackgroundEffect::Off;
            }

            // Simultaneous Webcam + Screen Share + Presenter Companion on CMS!
            let cam_frames_before = media_b
                .borrow()
                .webrtc_video_tx
                .as_ref()
                .map(|v| v.sent_frame_count())
                .unwrap_or(0);
            share_btn_b.emit_clicked();
            let mut ss_ok = false;
            for _ in 0..40 {
                tick().await;
                let m = media_b.borrow();
                let cam_still_flowing = m
                    .webrtc_video_tx
                    .as_ref()
                    .is_some_and(|v| v.sent_frame_count() > cam_frames_before + 2);
                let ss_flowing = m
                    .webrtc_screen_tx
                    .as_ref()
                    .is_some_and(|v| v.sent_frame_count() >= 2);
                let pw_open = m
                    .presenter_window
                    .as_ref()
                    .is_some_and(|pw| pw.is_visible());
                if m.fake_screen_sharing
                    && ss_flowing
                    && m.screen_audio_active
                    && m.screen_audio_tx_packets() >= 3
                    && cam_still_flowing
                    && local_pip_b.paintable().is_some()
                    && pw_open
                {
                    ss_ok = true;
                    break;
                }
            }
            if !ss_ok {
                fail(
                    "CMS simultaneous webcam + screen share + screen audio + Presenter Companion failed in GTK4 UI",
                );
            }
            {
                if media_b.borrow_mut().toggle_screen_audio() {
                    fail("CMS toggle_screen_audio() did not mute");
                }
                if !media_b.borrow_mut().toggle_screen_audio() {
                    fail("CMS toggle_screen_audio() did not unmute");
                }
                // Verify CMS MixIntoMainAudio Screen Share Audio keeps streaming while mic is muted!
                mic_btn_b.emit_clicked();
                tick().await;
                let sa_before = media_b.borrow().screen_audio_tx_packets();
                glib::timeout_future(std::time::Duration::from_millis(320)).await;
                {
                    let m = media_b.borrow();
                    let mic_muted = m.webrtc_mic.as_ref().is_some_and(|w| w.is_muted());
                    if !mic_muted || m.screen_audio_tx_packets() <= sa_before {
                        fail("CMS Screen Share Audio did not keep flowing while mic was muted");
                    }
                }
                mic_btn_b.emit_clicked();
                tick().await;
            }

            // Adaptive VP8 bitrate full round (Degraded -> Recovered to High) on CMS!
            {
                let q = media_b
                    .borrow()
                    .webrtc_quality
                    .clone()
                    .expect("CMS webrtc_quality missing");
                q.on_bwe_estimate(190_000);
            }
            let mut cms_adapted_down = false;
            for _ in 0..25 {
                tick().await;
                let m = media_b.borrow();
                if m.webrtc_video_tx
                    .as_ref()
                    .is_some_and(|v| v.current_bitrate_bps() <= 160_000)
                {
                    cms_adapted_down = true;
                    break;
                }
            }
            if !cms_adapted_down {
                fail("CMS live vp8enc bitrate did not adapt down under low BWE");
            }
            {
                let q = media_b.borrow().webrtc_quality.clone().unwrap();
                for _ in 0..10 {
                    q.on_bwe_estimate(1_800_000);
                }
            }
            let mut cms_recovered = false;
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
                    cms_recovered = true;
                    break;
                }
            }
            if !cms_recovered {
                fail("CMS live vp8enc bitrate did not recover back to High quality");
            }

            // Stop Screen Share -> verify webcam stays active & Presenter Companion closes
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
                        "CMS screen share stop did not clean up screen sender, screen audio & Presenter Companion",
                    );
                }
                if m.webrtc_video_tx.is_none() || local_pip_b.paintable().is_none() {
                    fail("CMS webcam did not remain active after stopping screen share");
                }
            }

            cam_btn_b.emit_clicked();
            tick().await;
            if media_b.borrow().webrtc_video_tx.is_some() {
                fail("CMS Camera OFF did not stop WebRTC webcam sender");
            }
            cam_btn_b.emit_clicked();
            tick().await;
            if media_b.borrow().webrtc_video_tx.is_none() {
                fail("CMS Camera ON did not restart WebRTC webcam sender");
            }
            // Speaker mute, mid-call device hot-switch, and HW-Accel CPU fallback on CMS
            speaker_btn_b.emit_clicked();
            tick().await;
            if !media_b
                .borrow()
                .webrtc_speaker_muted
                .load(std::sync::atomic::Ordering::Relaxed)
            {
                fail("CMS Speaker mute button did not mute WebRTC audio player");
            }
            speaker_btn_b.emit_clicked();
            tick().await;
            {
                let mut m = media_b.borrow_mut();
                hot_switch_audio_devices(&mut m);
                hot_switch_camera_device(&mut m, &local_pip_b, &local_pip_frame_b);
                if m.webrtc_mic.is_none() || m.webrtc_video_tx.is_none() {
                    fail("CMS mid-call device hot-switch lost mic or camera pipeline");
                }
            }
            hw_accel_b.set_active(false);
            tick().await;
            hw_accel_b.set_active(true);
            tick().await;
            cam_btn_b.emit_clicked();
            tick().await;
            leave_btn_b.emit_clicked();
            tick().await;
            if stack_b.visible_child_name().as_deref() != Some("join") {
                fail("Did not return to Pre-Join view after leaving Cisco Meeting Server");
            }
            info!("[cms-ui-e2e] ALL Cisco Meeting Server GTK4 UI assertions PASSED!");
            app_handle.quit();
            return;
        }

        let is_interop = std::env::var("CONFLUX_BBB_UI_INTEROP_DIR").is_ok();
        let skip_probe = std::env::var("CONFLUX_SKIP_PROBE")
            .ok()
            .is_some_and(|v| v == "1" || v.eq_ignore_ascii_case("true"));
        if !skip_probe {
            info!("[bbb-e2e] Step 1: Probing meeting URL...");
            probe_btn_b.emit_clicked();
            for _ in 0..50 {
                tick().await;
                let t = join_status_b.text();
                if t.contains("BigBlueButton") || (is_interop && t.contains("Cisco Meeting Server"))
                {
                    break;
                }
            }
            let probe_txt = join_status_b.text();
            if !(probe_txt.contains("BigBlueButton")
                || (is_interop && probe_txt.contains("Cisco Meeting Server")))
            {
                fail(&format!(
                    "Expected BigBlueButton or Cisco Meeting Server probe summary, got '{probe_txt}'"
                ));
            }
        }

        if let Ok(dn) = std::env::var("CONFLUX_INTEROP_DISPLAY_NAME")
            && !dn.trim().is_empty()
        {
            name_entry_b.set_text(dn.trim());
            tick().await;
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

        // Live interop mode (`CONFLUX_BBB_UI_INTEROP_DIR`): drive the REAL GTK4 UI via
        // command files so external browser-interop harnesses (Playwright + BBB 3.0/4.0)
        // can exercise every real button handler, inspect live GTK4 remote video paintables,
        // and capture authentic GTK4 window PNG snapshots.
        if let Ok(interop_dir) = std::env::var("CONFLUX_BBB_UI_INTEROP_DIR") {
            let dir = std::path::PathBuf::from(interop_dir);
            let _ = std::fs::create_dir_all(&dir);
            for _ in 0..80 {
                tick().await;
                if media_b.borrow().webrtc_outbound_tx.is_some()
                    && media_b.borrow().webrtc_mic.is_some()
                {
                    break;
                }
            }
            if media_b.borrow().webrtc_outbound_tx.is_none() {
                fail("WebRTC media bridge did not initialize in live UI interop mode");
            }
            let write_metrics = |path: &std::path::Path| {
                let m = media_b.borrow();
                let mut chat_count = 0usize;
                let mut c = chat_list_b.first_child();
                while let Some(w) = c {
                    chat_count += 1;
                    c = w.next_sibling();
                }
                let tiles: Vec<serde_json::Value> = m
                    .remote_tiles
                    .iter()
                    .map(|t| {
                        serde_json::json!({
                            "ssrc": t.ssrc,
                            "label": t.label,
                            "width": t.paintable.intrinsic_width(),
                            "height": t.paintable.intrinsic_height(),
                        })
                    })
                    .collect();
                let payload = serde_json::json!({
                    "protocolBadge": protocol_badge_b.text().to_string(),
                    "micMuted": m.webrtc_mic.as_ref().map(|w| w.is_muted()).unwrap_or(true),
                    "micSentPackets": m.webrtc_mic.as_ref().map(|w| w.sent_packet_count()).unwrap_or(0),
                    "audioRxPackets": m.webrtc_audio_rx_packets.load(std::sync::atomic::Ordering::Relaxed),
                    "videoTxFrames": m.webrtc_video_tx.as_ref().map(|v| v.sent_frame_count()).unwrap_or(0),
                    "simulcastEnabled": m.webrtc_video_tx.as_ref().is_some_and(|v| v.is_simulcast()),
                    "simulcastActiveRids": m.webrtc_video_tx.as_ref().map(|v| v.active_simulcast_rids()).unwrap_or_default(),
                    "simulcastLayerFrames": m.webrtc_video_tx.as_ref().map(|v| {
                        v.layer_sent_frames().into_iter().collect::<std::collections::BTreeMap<_, _>>()
                    }).unwrap_or_default(),
                    "screenTxFrames": m.webrtc_screen_tx.as_ref().map(|v| v.sent_frame_count()).unwrap_or(0),
                    "screenAudioActive": m.screen_audio_active,
                    "screenAudioTxPackets": m.screen_audio_tx_packets(),
                    "camActive": m.webrtc_video_tx.is_some(),
                    "screenSharing": m.webrtc_screen_tx.is_some() || m.fake_screen_sharing || m.screencast.is_some(),
                    "presenterWindowVisible": m.presenter_window.as_ref().is_some_and(|pw| pw.is_visible()),
                    "stageIsWhiteboard": m.stage_is_whiteboard,
                    "stageWidth": video_picture_b.paintable().map(|p| p.intrinsic_width()).unwrap_or(0),
                    "stageHeight": video_picture_b.paintable().map(|p| p.intrinsic_height()).unwrap_or(0),
                    "speakerMuted": m.webrtc_speaker_muted.load(std::sync::atomic::Ordering::Relaxed),
                    "hwAccelEnabled": conflux_media::is_hw_accel_enabled(),
                    "localPipVisible": local_pip_frame_b.is_visible(),
                    "localPipWidth": local_pip_b.paintable().map(|p| p.intrinsic_width()).unwrap_or(0),
                    "localPipHeight": local_pip_b.paintable().map(|p| p.intrinsic_height()).unwrap_or(0),
                    "chatCount": chat_count,
                    "remoteTiles": tiles,
                });
                let _ = std::fs::write(
                    path,
                    serde_json::to_string_pretty(&payload).unwrap_or_default(),
                );
            };
            let cmd_file = dir.join("cmd.txt");
            let ack_file = dir.join("ack.txt");
            let metrics_file = dir.join("metrics.json");
            let status_file = dir.join("status.txt");
            write_metrics(&metrics_file);
            let _ = std::fs::write(&status_file, "joined");
            let mut last_seq = String::new();
            for _ in 0..1500 {
                tick().await;
                write_metrics(&metrics_file);
                let Ok(raw) = std::fs::read_to_string(&cmd_file) else {
                    continue;
                };
                let trimmed = raw.trim().to_string();
                if trimmed.is_empty() || trimmed == last_seq {
                    continue;
                }
                last_seq = trimmed.clone();
                let (seq, cmd) = trimmed.split_once(':').unwrap_or(("0", trimmed.as_str()));
                info!(seq, cmd, "[bbb-e2e][ui-interop] Executing UI command");
                match cmd {
                    "mic_on" => {
                        if media_b
                            .borrow()
                            .webrtc_mic
                            .as_ref()
                            .is_some_and(|w| w.is_muted())
                        {
                            mic_btn_b.emit_clicked();
                        }
                    }
                    "mic_off" => {
                        if media_b
                            .borrow()
                            .webrtc_mic
                            .as_ref()
                            .is_some_and(|w| !w.is_muted())
                        {
                            mic_btn_b.emit_clicked();
                        }
                    }
                    "cam_on" => {
                        let is_cam = media_b.borrow().webrtc_video_tx.is_some();
                        if !is_cam {
                            cam_btn_b.emit_clicked();
                        }
                    }
                    "cam_off" => {
                        let is_cam = media_b.borrow().webrtc_video_tx.is_some();
                        if is_cam {
                            cam_btn_b.emit_clicked();
                        }
                    }
                    "ss_on" => {
                        let is_ss = {
                            let m = media_b.borrow();
                            m.webrtc_screen_tx.is_some()
                                || m.fake_screen_sharing
                                || m.screencast.is_some()
                        };
                        if !is_ss {
                            share_btn_b.emit_clicked();
                        }
                    }
                    "ss_off" => {
                        let is_ss = {
                            let m = media_b.borrow();
                            m.webrtc_screen_tx.is_some()
                                || m.fake_screen_sharing
                                || m.screencast.is_some()
                        };
                        if is_ss {
                            share_btn_b.emit_clicked();
                        }
                    }
                    "sa_toggle" => {
                        media_b.borrow_mut().toggle_screen_audio();
                    }
                    "speaker_toggle" => {
                        speaker_btn_b.emit_clicked();
                    }
                    "hw_accel_off" => {
                        conflux_media::set_hw_accel_enabled(false);
                    }
                    "hw_accel_on" => {
                        conflux_media::set_hw_accel_enabled(true);
                    }
                    "hand_toggle" => {
                        if raise_hand_b.is_visible() {
                            raise_hand_b.emit_clicked();
                        }
                    }
                    "sidebar" => {
                        sidebar_dock_b.emit_clicked();
                    }
                    "leave" => {
                        write_metrics(&metrics_file);
                        leave_btn_b.emit_clicked();
                        for _ in 0..25 {
                            tick().await;
                            if stack_b.visible_child_name().as_deref() == Some("join") {
                                break;
                            }
                        }
                        let _ = std::fs::write(&ack_file, format!("{seq}:ok"));
                        let _ = std::fs::write(&status_file, "left");
                        app_handle.quit();
                        return;
                    }
                    other => {
                        if let Some(msg) = other.strip_prefix("chat:") {
                            chat_buf_b.set_text(msg);
                            chat_send_b.emit_clicked();
                        } else if let Some(fname) = other.strip_prefix("snap:") {
                            let p = dir.join(fname);
                            let mut last_err = None;
                            for _ in 0..5 {
                                match capture_window_snapshot(&window_b, &p) {
                                    Ok(()) => {
                                        last_err = None;
                                        break;
                                    }
                                    Err(e) => {
                                        last_err = Some(e);
                                        tick().await;
                                    }
                                }
                            }
                            if let Some(e) = last_err {
                                error!(error = %e, "UI interop snapshot failed");
                            }
                        }
                    }
                }
                tick().await;
                write_metrics(&metrics_file);
                let _ = std::fs::write(&ack_file, format!("{seq}:ok"));
            }
            fail("Timed out waiting for 'leave' command in CONFLUX_BBB_UI_INTEROP_DIR mode");
        }

        info!("[bbb-e2e] Step 3: Verifying Breakouts capability & Read-Only Whiteboard...");
        for _ in 0..60 {
            tick().await;
            if breakouts_dock_b.property::<bool>("visible")
                && media_b.borrow().rdp_active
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
        if !media_b.borrow().rdp_active || video_picture_b.paintable().is_none() {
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
                if !v.is_simulcast()
                    || v.active_simulcast_rids() != vec!["q", "h", "f"]
                    || v.layer_sent_frames().iter().any(|(_, c)| *c == 0)
                {
                    fail(&format!(
                        "BBB 4.0 LiveKit multi-layer simulcast (q/h/f) did not encode all 3 layers: active={:?} counts={:?}",
                        v.active_simulcast_rids(),
                        v.layer_sent_frames()
                    ));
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
            info!(
                "[bbb-e2e] Step 5b: Testing Live Polls drawer (create -> vote -> publish -> end)..."
            );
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
    });
}
