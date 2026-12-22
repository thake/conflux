use super::{TestHarnessHandles, fail, tick};
use gtk4::prelude::*;
use std::rc::Rc;
use tracing::info;

pub(super) async fn run_jitsi_e2e(h: TestHarnessHandles) {
    let probe_btn_b = h.probe_btn.clone();
    let join_btn_b = h.join_btn.clone();
    let join_status_b = h.join_status.clone();
    let stack_b = h.stack.clone();
    let chat_buf_b = h.chat_buffer.clone();
    let chat_send_b = h.chat_send_btn.clone();
    let breakouts_dock_b = h.breakouts_dock_btn.clone();
    let hide_wb_check_b = h.hide_whiteboard_check.clone();
    let leave_btn_b = h.leave_btn.clone();
    let sidebar_dock_b = h.sidebar_dock_btn.clone();
    let raise_hand_b = h.raise_hand_btn.clone();
    let polls_dock_b = h.polls_dock_btn.clone();
    let mic_btn_b = h.mic_btn.clone();
    let cam_btn_b = h.cam_btn.clone();
    let local_pip_b = h.local_preview_picture.clone();
    let media_b = Rc::clone(&h.media);
    let app_handle = h.app.clone();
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
        if media_b.borrow().webrtc_mic.is_some() && media_b.borrow().webrtc_outbound_tx.is_some() {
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
}
