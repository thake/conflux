use super::{TestHarnessHandles, fail, tick};
use crate::snapshot_demo::capture_window_snapshot;
use gtk4::prelude::*;
use std::rc::Rc;
use tracing::{error, info};

/// Protocol-neutral live UI interop peer driven via `CONFLUX_INTEROP_DIR`
/// (or legacy `CONFLUX_BBB_UI_INTEROP_DIR`).
pub(super) async fn run_interop_peer(h: TestHarnessHandles, interop_dir: String) {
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
    let leave_btn_b = h.leave_btn.clone();
    let sidebar_dock_b = h.sidebar_dock_btn.clone();
    let raise_hand_b = h.raise_hand_btn.clone();
    let protocol_badge_b = h.protocol_badge.clone();
    let mic_btn_b = h.mic_btn.clone();
    let speaker_btn_b = h.speaker_btn.clone();
    let cam_btn_b = h.cam_btn.clone();
    let share_btn_b = h.share_btn.clone();
    let local_pip_b = h.local_preview_picture.clone();
    let local_pip_frame_b = h.local_preview_frame.clone();
    let local_hand_b = h.local_preview_hand_badge.clone();
    let local_rx_b = h.local_preview_reaction_badge.clone();
    let reactions_btn_b = h.reactions_btn.clone();
    let presenter_dock_b = h.presenter_dock_btn.clone();
    let stage_container_b = h.stage_container.clone();
    let layout_btn_b = h.layout_btn.clone();
    let media_b = Rc::clone(&h.media);
    let app_handle = h.app.clone();
    let skip_probe = std::env::var("CONFLUX_SKIP_PROBE")
        .ok()
        .is_some_and(|v| v == "1" || v.eq_ignore_ascii_case("true"));
    if !skip_probe {
        info!("[ui-interop] Step 1: Probing meeting URL...");
        probe_btn_b.emit_clicked();
        for _ in 0..50 {
            tick().await;
            let t = join_status_b.text();
            if t.contains("BigBlueButton")
                || t.contains("Cisco Meeting Server")
                || t.contains("Jitsi Meet")
                || t.contains("MatrixRTC")
                || t.contains("LiveKit")
            {
                break;
            }
        }
        let probe_txt = join_status_b.text();
        if !(probe_txt.contains("BigBlueButton")
            || probe_txt.contains("Cisco Meeting Server")
            || probe_txt.contains("Jitsi Meet")
            || probe_txt.contains("MatrixRTC")
            || probe_txt.contains("LiveKit"))
        {
            fail(&format!(
                "Expected supported protocol probe summary in interop mode, got '{probe_txt}'"
            ));
        }
    }

    if let Ok(dn) = std::env::var("CONFLUX_INTEROP_DISPLAY_NAME")
        && !dn.trim().is_empty()
    {
        name_entry_b.set_text(dn.trim());
        tick().await;
    }
    info!("[ui-interop] Step 2: Joining meeting...");
    join_btn_b.emit_clicked();
    for _ in 0..80 {
        tick().await;
        if stack_b.visible_child_name().as_deref() == Some("meeting") {
            break;
        }
    }
    if stack_b.visible_child_name().as_deref() != Some("meeting") {
        fail(&format!(
            "Did not transition to 'meeting' view on interop join (stack={:?}, status='{}')",
            stack_b.visible_child_name(),
            join_status_b.text()
        ));
    }

    let dir = std::path::PathBuf::from(interop_dir);
    let _ = std::fs::create_dir_all(&dir);
    for _ in 0..80 {
        tick().await;
        if media_b.borrow().webrtc_outbound_tx.is_some() && media_b.borrow().webrtc_mic.is_some() {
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
            "nameEntrySensitive": name_entry_b.is_sensitive(),
            "nameEntryText": name_entry_b.text().to_string(),
            "selfHandVisible": local_hand_b.get_visible(),
            "selfReactionVisible": local_rx_b.get_visible(),
            "selfReactionText": local_rx_b.text().to_string(),
            "activeReactions": m.active_reaction_map(),
            "minimalBtnVisible": presenter_dock_b.get_visible(),
            "pinnedCount": m.pinned_ssrcs.len(),
            "layoutMode": format!("{:?}", m.layout_mode),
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
                    m.webrtc_screen_tx.is_some() || m.fake_screen_sharing || m.screencast.is_some()
                };
                if !is_ss {
                    share_btn_b.emit_clicked();
                }
            }
            "ss_off" => {
                let is_ss = {
                    let m = media_b.borrow();
                    m.webrtc_screen_tx.is_some() || m.fake_screen_sharing || m.screencast.is_some()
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
                if raise_hand_b.get_visible() {
                    raise_hand_b.emit_clicked();
                }
            }
            "sidebar" => {
                sidebar_dock_b.emit_clicked();
            }
            "minimal" => {
                if presenter_dock_b.get_visible() {
                    presenter_dock_b.emit_clicked();
                }
            }
            "unpin_all" => {
                media_b.borrow_mut().pinned_ssrcs.clear();
                crate::stage::rebuild_stage(
                    &stage_container_b,
                    &video_picture_b,
                    &local_pip_frame_b,
                    &media_b,
                    &layout_btn_b,
                );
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
                } else if let Some(emoji) = other.strip_prefix("react:") {
                    if let Some(pop) = reactions_btn_b.popover()
                        && let Some(grid) = pop.child()
                    {
                        let mut clicked = false;
                        let mut row = grid.first_child();
                        while let Some(r) = row {
                            let mut cell = r.first_child();
                            while let Some(w) = cell {
                                if let Ok(btn) = w.clone().downcast::<gtk4::Button>()
                                    && btn.label().as_deref() == Some(emoji)
                                {
                                    btn.emit_clicked();
                                    clicked = true;
                                    break;
                                }
                                cell = w.next_sibling();
                            }
                            if clicked {
                                break;
                            }
                            row = r.next_sibling();
                        }
                    }
                } else if let Some(n_str) = other.strip_prefix("pin_first:")
                    && let Ok(n) = n_str.parse::<usize>()
                {
                    {
                        let mut m = media_b.borrow_mut();
                        let ssrcs: Vec<u32> =
                            m.remote_tiles.iter().take(n).map(|t| t.ssrc).collect();
                        m.pinned_ssrcs = ssrcs;
                        m.layout_mode = crate::state::LayoutMode::Speaker;
                    }
                    crate::stage::rebuild_stage(
                        &stage_container_b,
                        &video_picture_b,
                        &local_pip_frame_b,
                        &media_b,
                        &layout_btn_b,
                    );
                } else if let Some(fname) = other.strip_prefix("snap:") {
                    let p = dir.join(fname);
                    let mut last_err = None;
                    for _ in 0..15 {
                        window_b.queue_draw();
                        tick().await;
                        match capture_window_snapshot(&window_b, &p) {
                            Ok(()) => {
                                last_err = None;
                                break;
                            }
                            Err(e) => {
                                last_err = Some(e);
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
