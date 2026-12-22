use super::{TestHarnessHandles, fail, tick};
use crate::state::{hot_switch_audio_devices, hot_switch_camera_device};
use conflux_media::{BackgroundEffect, BackgroundPreset, NoiseSuppressionMode, VideoQualityTier};
use gtk4::glib;
use gtk4::prelude::*;
use std::rc::Rc;
use tracing::info;

pub(super) async fn run_cms_e2e(h: TestHarnessHandles) {
    let probe_btn_b = h.probe_btn.clone();
    let join_btn_b = h.join_btn.clone();
    let join_status_b = h.join_status.clone();
    let stack_b = h.stack.clone();
    let chat_buf_b = h.chat_buffer.clone();
    let chat_send_b = h.chat_send_btn.clone();
    let chat_list_b = h.chat_list.clone();
    let breakouts_dock_b = h.breakouts_dock_btn.clone();
    let hide_wb_check_b = h.hide_whiteboard_check.clone();
    let leave_btn_b = h.leave_btn.clone();
    let raise_hand_b = h.raise_hand_btn.clone();
    let polls_dock_b = h.polls_dock_btn.clone();
    let mic_btn_b = h.mic_btn.clone();
    let speaker_btn_b = h.speaker_btn.clone();
    let cam_btn_b = h.cam_btn.clone();
    let share_btn_b = h.share_btn.clone();
    let hw_accel_b = h.hw_accel_check.clone();
    let local_pip_b = h.local_preview_picture.clone();
    let local_pip_frame_b = h.local_preview_frame.clone();
    let media_b = Rc::clone(&h.media);
    let app_handle = h.app.clone();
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
        if media_b.borrow().webrtc_mic.is_some() && media_b.borrow().webrtc_outbound_tx.is_some() {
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
}
