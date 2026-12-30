use super::TestHarnessHandles;
use crate::state::{LayoutMode, hot_switch_audio_devices, hot_switch_camera_device};
use conflux_media::{BackgroundEffect, BackgroundPreset, NoiseSuppressionMode, VideoQualityTier};
use gtk4::glib;
use gtk4::prelude::*;
use std::rc::Rc;
use tracing::{error, info};

pub(crate) fn spawn_media_e2e_test(h: TestHarnessHandles) {
    let bg_off_m = h.bg_off_radio.clone();
    let bg_soft_m = h.bg_soft_radio.clone();
    let prejoin_cam_m = h.prejoin_cam_btn.clone();
    let prejoin_pic_m = h.prejoin_picture.clone();
    let join_btn_m = h.join_btn.clone();
    let mic_btn_m = h.mic_btn.clone();
    let speaker_btn_m = h.speaker_btn.clone();
    let cam_btn_m = h.cam_btn.clone();
    let hw_accel_m = h.hw_accel_check.clone();
    let share_btn_m = h.share_btn.clone();
    let leave_btn_m = h.leave_btn.clone();
    let side_by_side_m = h.side_by_side_btn.clone();
    let focus_m = h.focus_mode_btn.clone();
    let stack_m = h.stack.clone();
    let local_preview_pic_m = h.local_preview_picture.clone();
    let local_preview_frame_m = h.local_preview_frame.clone();
    let video_picture_m = h.video_picture.clone();
    let media_m = Rc::clone(&h.media);
    let app_handle = h.app.clone();
    glib::spawn_future_local(async move {
        let fail = |msg: &str| -> ! {
            error!("[media-e2e] FAILED: {msg}");
            std::process::exit(1);
        };
        let expected_streams: usize = std::env::var("CONFLUX_EXPECT_REMOTE_STREAMS")
            .ok()
            .and_then(|v| v.parse().ok())
            .unwrap_or(2);
        let expect_screenshare =
            std::env::var("CONFLUX_EXPECT_SCREENSHARE").ok().as_deref() == Some("1");
        let expect_vbss_screen =
            std::env::var("CONFLUX_EXPECT_VBSS_SCREEN").ok().as_deref() == Some("1");

        info!("[media-e2e] Step 1: Enabling Soft Blur & starting simulated Pre-Join camera...");
        bg_soft_m.set_active(true);
        prejoin_cam_m.emit_clicked();
        for _ in 0..40 {
            glib::timeout_future(std::time::Duration::from_millis(100)).await;
            if prejoin_pic_m.paintable().is_some() && media_m.borrow().prejoin_video.is_some() {
                break;
            }
        }
        if prejoin_pic_m.paintable().is_none() || media_m.borrow().prejoin_video.is_none() {
            fail("Simulated Pre-Join camera + AI blur did not attach a live paintable");
        }
        info!("[media-e2e] Pre-Join simulated camera + Soft Blur active");
        // Reset effect to Off before joining so debug-mode ONNX loading doesn't delay
        // the first outbound H.264 keyframe during the short E2E call window.
        bg_off_m.set_active(true);

        info!("[media-e2e] Step 2: Joining meeting & negotiating ICE + SRTP...");
        join_btn_m.emit_clicked();
        for _ in 0..80 {
            glib::timeout_future(std::time::Duration::from_millis(100)).await;
            if stack_m.visible_child_name().as_deref() == Some("meeting") {
                break;
            }
        }
        if stack_m.visible_child_name().as_deref() != Some("meeting") {
            fail("Did not transition to 'meeting' view");
        }

        info!(
            expected_streams,
            expect_screenshare,
            "[media-e2e] Step 3: Waiting for bidirectional G.722 audio + multi-SSRC H.264 video..."
        );
        let mut audio_rx_ok = false;
        let mut local_vad_ok = false;
        let mut local_video_tx_ok = false;
        let mut multi_remote_tiles_ok = false;
        let mut screenshare_ok = !expect_screenshare && !expect_vbss_screen;
        for _ in 0..300 {
            glib::timeout_future(std::time::Duration::from_millis(100)).await;
            let m = media_m.borrow();
            let tel = m.native_media.as_ref().map(|n| n.telemetry());
            if let Some(ref t) = tel {
                if t.rx_audio_frames > 0 {
                    audio_rx_ok = true;
                }
                if t.local_speaking {
                    local_vad_ok = true;
                }
                if t.camera_active && local_preview_pic_m.paintable().is_some() {
                    local_video_tx_ok = true;
                }
            }
            if m.remote_tiles.len() >= expected_streams {
                multi_remote_tiles_ok = true;
            }
            if expect_screenshare
                && m.stage_content_active
                && m.stage_content_resolution.is_some()
                && video_picture_m.paintable().is_some()
            {
                screenshare_ok = true;
            }
            if expect_vbss_screen
                && m.stage_content_active
                && tel.as_ref().is_some_and(|t| t.rx_screen_video_frames > 0)
                && video_picture_m.paintable().is_some()
            {
                screenshare_ok = true;
            }
            if audio_rx_ok
                && local_vad_ok
                && local_video_tx_ok
                && multi_remote_tiles_ok
                && screenshare_ok
            {
                break;
            }
        }

        let (rx_frames, tile_count, rdp_res) = {
            let m = media_m.borrow();
            let rx = m
                .native_media
                .as_ref()
                .map(|n| n.telemetry().rx_audio_frames)
                .unwrap_or(0);
            (rx, m.remote_tiles.len(), m.stage_content_resolution)
        };
        info!(
            audio_rx_ok,
            rx_frames,
            local_vad_ok,
            local_video_tx_ok,
            multi_remote_tiles_ok,
            tile_count,
            screenshare_ok,
            ?rdp_res,
            "[media-e2e] Stream telemetry"
        );

        if !audio_rx_ok {
            fail("No inbound G.722 SRTP audio frames were received & decrypted");
        }
        if !local_vad_ok {
            fail("Simulated 440Hz mic did not trigger local VAD speaking indicator");
        }
        if !local_video_tx_ok {
            fail("Outbound SRTP H.264 simulated webcam + local preview did not start");
        }
        if !multi_remote_tiles_ok {
            fail(&format!(
                "Expected >= {expected_streams} concurrent remote gallery video tiles, got {tile_count}"
            ));
        }
        if !screenshare_ok {
            fail(&format!(
                "Expected live encrypted RDP screen share frame, got stage_content_resolution={rdp_res:?}"
            ));
        }

        if expect_screenshare {
            info!(
                "[media-e2e] Step 3b: Testing Side-by-Side & Focus layouts with live screen share..."
            );
            side_by_side_m.set_active(true);
            glib::timeout_future(std::time::Duration::from_millis(120)).await;
            if media_m.borrow().layout_mode != LayoutMode::SideBySide {
                fail("Failed to switch to SideBySide layout with active screen share");
            }
            focus_m.set_active(true);
            glib::timeout_future(std::time::Duration::from_millis(120)).await;
            if media_m.borrow().layout_mode != LayoutMode::Focus {
                fail("Failed to switch to Focus layout with active screen share");
            }

            info!(
                "[media-e2e] Step 3c: Testing simultaneous SfB webcam + outbound screen share + Presenter Companion..."
            );
            share_btn_m.emit_clicked();
            let mut presenter_ok = false;
            for _ in 0..30 {
                glib::timeout_future(std::time::Duration::from_millis(100)).await;
                let m = media_m.borrow();
                let tel = m.native_media.as_ref().map(|n| n.telemetry());
                if m.fake_screen_sharing
                    && tel.as_ref().is_some_and(|t| {
                        t.screen_sharing_local && t.screen_audio_active && t.camera_active
                    })
                    && m.screen_audio_tx_packets() >= 3
                    && local_preview_pic_m.paintable().is_some()
                    && m.presenter_window
                        .as_ref()
                        .is_some_and(|pw| pw.is_visible() && pw.tile_count() >= 4)
                {
                    presenter_ok = true;
                    break;
                }
            }
            if !presenter_ok {
                fail(
                    "SfB simultaneous webcam + screen share + screen audio + Presenter Companion (with >=4 live tiles) did not activate",
                );
            }
            // Verify live Presenter Companion screen-audio toggle (OFF -> ON) on SfB
            {
                let off = media_m.borrow_mut().toggle_screen_audio();
                if off {
                    fail("SfB toggle_screen_audio() did not mute screen audio");
                }
                let on = media_m.borrow_mut().toggle_screen_audio();
                if !on {
                    fail("SfB toggle_screen_audio() did not unmute screen audio");
                }
                // Verify SfB Screen Share Audio keeps capturing & mixing even when mic is muted!
                mic_btn_m.emit_clicked();
                glib::timeout_future(std::time::Duration::from_millis(120)).await;
                let sa_before_mute = media_m.borrow().screen_audio_tx_packets();
                glib::timeout_future(std::time::Duration::from_millis(320)).await;
                {
                    let m = media_m.borrow();
                    let mic_muted = m.is_mic_muted();
                    if !mic_muted || m.screen_audio_tx_packets() <= sa_before_mute {
                        fail("SfB Screen Share Audio did not keep flowing while mic was muted");
                    }
                }
                mic_btn_m.emit_clicked();
                glib::timeout_future(std::time::Duration::from_millis(120)).await;
            }
            // Verify Strip <-> Speaker-only mode toggle on Presenter Companion
            {
                let pw = media_m.borrow().presenter_window.clone().unwrap();
                {
                    let m = media_m.borrow();
                    pw.set_speaker_only(true, &m);
                }
                if pw.tile_count() != 1 {
                    fail(&format!(
                        "Presenter Companion Speaker-only mode expected 1 tile, got {}",
                        pw.tile_count()
                    ));
                }
                {
                    let m = media_m.borrow();
                    pw.set_speaker_only(false, &m);
                }
                if pw.tile_count() < 4 {
                    fail(&format!(
                        "Presenter Companion Strip mode expected >= 4 tiles, got {}",
                        pw.tile_count()
                    ));
                }
            }
            // Stop sharing -> Presenter Companion hides while SfB webcam stays active!
            share_btn_m.emit_clicked();
            glib::timeout_future(std::time::Duration::from_millis(150)).await;
            {
                let m = media_m.borrow();
                let tel = m.native_media.as_ref().map(|n| n.telemetry());
                if m.fake_screen_sharing
                    || tel
                        .as_ref()
                        .is_some_and(|t| t.screen_sharing_local || t.screen_audio_active)
                    || m.screen_audio_active
                {
                    fail("Stopping SfB screen share did not clear screen capture & screen audio");
                }
                if m.presenter_window
                    .as_ref()
                    .is_some_and(|pw| pw.is_visible())
                {
                    fail("Presenter Companion did not hide after stopping SfB screen share");
                }
                if !m.is_camera_active() || local_preview_pic_m.paintable().is_none() {
                    fail("SfB webcam did not stay active after stopping screen share");
                }
            }

            info!(
                "[media-e2e] Step 3d: Verifying live SfB adaptive H.264 full round (degrade on RTCP loss -> recover to High on clean RRs)..."
            );
            let mut sfb_adapted = false;
            for _ in 0..45 {
                glib::timeout_future(std::time::Duration::from_millis(100)).await;
                let m = media_m.borrow();
                let tel = m.native_media.as_ref().map(|n| n.telemetry());
                if let Some(ref t) = tel
                    && t.tx_video_quality
                        .as_ref()
                        .is_some_and(|q| q.adaptation_count() >= 1 && q.target_bps() < 250_000)
                    && t.tx_video_bitrate_bps.is_some_and(|bps| bps < 250_000)
                {
                    sfb_adapted = true;
                    break;
                }
            }
            if !sfb_adapted {
                let diag = {
                    let m = media_m.borrow();
                    let tel = m.native_media.as_ref().map(|n| n.telemetry());
                    format!(
                        "quality={:?}, tx_bps={:?}",
                        tel.as_ref().and_then(|t| {
                            t.tx_video_quality
                                .as_ref()
                                .map(|q| (q.target_bps(), q.adaptation_count()))
                        }),
                        tel.as_ref().and_then(|t| t.tx_video_bitrate_bps)
                    )
                };
                fail(&format!(
                    "SfB live x264enc bitrate did not adapt down from encrypted RTCP loss reports ({diag})"
                ));
            }
            // Let the adapted low-bitrate H.264 stream flow to the remote receiver, then signal recovery phase!
            glib::timeout_future(std::time::Duration::from_millis(700)).await;
            if let Ok(phase_file) = std::env::var("CONFLUX_RTCP_PHASE_FILE") {
                let _ = std::fs::write(&phase_file, b"recover");
                let mut sfb_recovered = false;
                for _ in 0..60 {
                    glib::timeout_future(std::time::Duration::from_millis(100)).await;
                    let m = media_m.borrow();
                    let tel = m.native_media.as_ref().map(|n| n.telemetry());
                    if let Some(ref t) = tel
                        && t.tx_video_quality.as_ref().is_some_and(|q| {
                            q.target_bps() >= 260_000 && q.tier() == VideoQualityTier::High
                        })
                        && t.tx_video_bitrate_bps.is_some_and(|bps| bps >= 260_000)
                    {
                        sfb_recovered = true;
                        break;
                    }
                }
                if !sfb_recovered {
                    let diag = {
                        let m = media_m.borrow();
                        let tel = m.native_media.as_ref().map(|n| n.telemetry());
                        format!(
                            "quality={:?}, tx_bps={:?}",
                            tel.as_ref().and_then(|t| {
                                t.tx_video_quality
                                    .as_ref()
                                    .map(|q| (q.target_bps(), q.tier(), q.adaptation_count()))
                            }),
                            tel.as_ref().and_then(|t| t.tx_video_bitrate_bps)
                        )
                    };
                    fail(&format!(
                        "SfB live x264enc bitrate did not recover back to High quality on clean RTCP RRs ({diag})"
                    ));
                }
                // Let the recovered High-quality H.264 stream flow to the remote receiver
                glib::timeout_future(std::time::Duration::from_millis(700)).await;
            }
        }

        info!(
            "[media-e2e] Step 3e: Verifying protocol-independent Audio DSP (AI Studio DeepFilterNet3 default + live AI Fast RNNoise hot-switch)..."
        );
        {
            let dsp_stats = {
                let m = media_m.borrow();
                if m.audio_dsp
                    .read()
                    .map(|c| c.noise_suppression)
                    .unwrap_or(NoiseSuppressionMode::Off)
                    != NoiseSuppressionMode::AiStudio
                {
                    fail("Audio DSP did not default to AI Studio (DeepFilterNet3)");
                }
                m.native_media
                    .as_ref()
                    .and_then(|n| n.telemetry().audio_dsp_stats)
            };
            if let Some(stats) = dsp_stats {
                if stats.df3_frame_count() < 5 {
                    fail(&format!(
                        "SfB SRTP audio did not process live DeepFilterNet3 frames by default (df3_frames={})",
                        stats.df3_frame_count()
                    ));
                }
                // Live hot-switch mid-call to AI Fast (RNNoise)
                media_m
                    .borrow()
                    .audio_dsp
                    .write()
                    .unwrap()
                    .noise_suppression = NoiseSuppressionMode::AiFast;
                let mut rnn_ok = false;
                for _ in 0..25 {
                    glib::timeout_future(std::time::Duration::from_millis(80)).await;
                    if stats.rnnoise_frame_count() >= 5 {
                        rnn_ok = true;
                        break;
                    }
                }
                media_m
                    .borrow()
                    .audio_dsp
                    .write()
                    .unwrap()
                    .noise_suppression = NoiseSuppressionMode::AiStudio;
                if !rnn_ok {
                    fail(&format!(
                        "SfB SRTP audio did not hot-switch to RNNoise mid-call (rnnoise_frames={})",
                        stats.rnnoise_frame_count()
                    ));
                }
            } else {
                fail("native audio DSP stats missing during Audio DSP verification");
            }
        }

        info!(
            "[media-e2e] Step 4: Testing Mute/Unmute, Speaker Mute, Device Hot-Switch, HW-Accel CPU fallback, Virtual BG & Cam OFF->ON on live SRTP..."
        );
        mic_btn_m.emit_clicked();
        glib::timeout_future(std::time::Duration::from_millis(200)).await;
        {
            let m = media_m.borrow();
            let Some(t) = m
                .native_media
                .as_ref()
                .map(|n| n.telemetry())
                .filter(|t| t.audio_active)
            else {
                fail("native audio disappeared after clicking Mute");
            };
            if !t.mic_muted || t.local_speaking {
                fail("Clicking Mute did not mute SRTP audio & clear speaking state");
            }
        }
        mic_btn_m.emit_clicked();
        glib::timeout_future(std::time::Duration::from_millis(300)).await;
        {
            let m = media_m.borrow();
            let Some(t) = m
                .native_media
                .as_ref()
                .map(|n| n.telemetry())
                .filter(|t| t.audio_active)
            else {
                fail("native audio disappeared after unmuting");
            };
            if t.mic_muted {
                fail("Clicking Mic again did not unmute SRTP audio");
            }
        }
        speaker_btn_m.emit_clicked();
        glib::timeout_future(std::time::Duration::from_millis(100)).await;
        if !media_m
            .borrow()
            .native_media
            .as_ref()
            .is_some_and(|n| n.telemetry().speaker_muted)
        {
            fail("SfB Speaker button did not mute SRTP speaker");
        }
        speaker_btn_m.emit_clicked();
        glib::timeout_future(std::time::Duration::from_millis(100)).await;
        if media_m
            .borrow()
            .native_media
            .as_ref()
            .is_some_and(|n| n.telemetry().speaker_muted)
        {
            fail("SfB Speaker button did not unmute SRTP speaker");
        }
        // Mid-call Virtual Background + Device Hot-Switch + HW-Accel toggle + Camera OFF -> ON
        {
            *media_m.borrow().background_effect.write().unwrap() =
                BackgroundEffect::Preset(BackgroundPreset::ModernOffice);
            glib::timeout_future(std::time::Duration::from_millis(200)).await;
            *media_m.borrow().background_effect.write().unwrap() = BackgroundEffect::Off;
            let mut m = media_m.borrow_mut();
            hot_switch_audio_devices(&mut m);
            hot_switch_camera_device(&mut m, &local_preview_pic_m, &local_preview_frame_m);
            if !m.has_active_call_audio() || !m.is_camera_active() {
                fail("SfB SRTP mid-call device hot-switch lost audio or video pipeline");
            }
        }
        hw_accel_m.set_active(false);
        glib::timeout_future(std::time::Duration::from_millis(150)).await;
        if conflux_media::is_hw_accel_enabled() || !media_m.borrow().is_camera_active() {
            fail("SfB HW-Accel disable did not switch to CPU encoder cleanly");
        }
        hw_accel_m.set_active(true);
        glib::timeout_future(std::time::Duration::from_millis(150)).await;
        cam_btn_m.emit_clicked();
        glib::timeout_future(std::time::Duration::from_millis(150)).await;
        if media_m.borrow().is_camera_active() {
            fail("SfB Camera button OFF did not stop SRTP video sender");
        }
        cam_btn_m.emit_clicked();
        glib::timeout_future(std::time::Duration::from_millis(200)).await;
        if !media_m.borrow().is_camera_active() || local_preview_pic_m.paintable().is_none() {
            fail("SfB Camera button ON did not restart SRTP video sender & local PiP");
        }

        info!("[media-e2e] Step 5: Leaving meeting cleanly...");
        leave_btn_m.emit_clicked();
        glib::timeout_future(std::time::Duration::from_millis(300)).await;
        if stack_m.visible_child_name().as_deref() != Some("join") {
            fail("Did not return to Pre-Join view after Leave");
        }

        info!("[media-e2e] ALL bidirectional audio + multi-stream video assertions PASSED!");
        app_handle.quit();
    });
}
