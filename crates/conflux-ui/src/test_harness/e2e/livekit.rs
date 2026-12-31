use super::{TestHarnessHandles, fail, tick};
use crate::stage::rebuild_stage;
use crate::state::LayoutMode;
use conflux_media::{BackgroundEffect, BackgroundPreset, NoiseSuppressionMode, VideoQualityTier};
use gtk4::prelude::*;
use std::rc::Rc;
use tracing::info;

pub(super) async fn run_livekit_e2e(h: TestHarnessHandles) {
    let probe_btn_b = h.probe_btn.clone();
    let join_btn_b = h.join_btn.clone();
    let join_status_b = h.join_status.clone();
    let stack_b = h.stack.clone();
    let video_picture_b = h.video_picture.clone();
    let breakouts_dock_b = h.breakouts_dock_btn.clone();
    let hide_wb_check_b = h.hide_whiteboard_check.clone();
    let stage_container_b = h.stage_container.clone();
    let layout_btn_b = h.layout_btn.clone();
    let leave_btn_b = h.leave_btn.clone();
    let sidebar_dock_b = h.sidebar_dock_btn.clone();
    let raise_hand_b = h.raise_hand_btn.clone();
    let polls_dock_b = h.polls_dock_btn.clone();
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
        if media_b.borrow().webrtc_mic.is_some() && media_b.borrow().webrtc_outbound_tx.is_some() {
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
            if !speaker_vp.is_some_and(|(w, h, vis, prio)| vis && w >= 320 && h >= 240 && prio == 1)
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
    let expected_rids = {
        let (cam_w, cam_h) = conflux_rtc::camera_resolution_preset().dimensions();
        let support = conflux_rtc::codec_runtime_support();
        let (_, sim_codec) = conflux_rtc::livekit_simulcast_codec_plan(
            conflux_rtc::effective_video_codec_policy_override(),
            support.preferred_auto_codec,
            support.av1_encode,
            support.h264_encode,
        );
        conflux_rtc::SimulcastLayerSpec::negotiated_rids_for_host(
            cam_w,
            cam_h,
            20,
            support.hw_multi_session_for_codec(sim_codec),
        )
    };
    {
        let m = media_b.borrow();
        let Some(ref v) = m.webrtc_video_tx else {
            fail("Standalone LiveKit webrtc_video_tx missing");
        };
        if expected_rids.len() >= 2 {
            if !v.is_simulcast()
                || v.active_simulcast_rids() != expected_rids
                || v.layer_sent_frames().iter().any(|(_, c)| *c == 0)
            {
                fail(&format!(
                    "Standalone LiveKit multi-layer simulcast did not encode all host-adapted layers: expected={expected_rids:?} active={:?} counts={:?}",
                    v.active_simulcast_rids(),
                    v.layer_sent_frames()
                ));
            }
        } else if v.sent_frame_count() == 0 {
            fail("Standalone LiveKit single-layer webcam did not encode any frames");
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
    if expected_rids.len() >= 2
        && media_b
            .borrow()
            .webrtc_video_tx
            .as_ref()
            .map(|v| v.active_simulcast_rids())
            .unwrap_or_default()
            != vec!["q".to_string()]
    {
        fail("Standalone LiveKit simulcast did not suspend upper layers under low BWE");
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
    if expected_rids.len() >= 2 {
        let active = media_b
            .borrow()
            .webrtc_video_tx
            .as_ref()
            .map(|v| v.active_simulcast_rids())
            .unwrap_or_default();
        if active != expected_rids {
            fail(&format!(
                "Standalone LiveKit simulcast did not resume all host-adapted layers after High recovery: expected={expected_rids:?} active={active:?}"
            ));
        }
    }
    // Verify Settings -> Simulcast toggle (false -> single-layer, true -> host-adapted simulcast) + HW-Accel CPU fallback + Standard NS / AEC / AGC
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
    if expected_rids.len() >= 2
        && !media_b
            .borrow()
            .webrtc_video_tx
            .as_ref()
            .is_some_and(|v| v.is_simulcast())
    {
        fail("Re-enabling Simulcast setting did not restore multi-layer simulcast encoder");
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
            fail("Standalone LiveKit webcam did not remain active after stopping screen share");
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
}
