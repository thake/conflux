use super::*;

#[allow(unused_variables)]
pub(super) fn handle_screencast_ready(ctx: &Rc<AppContext>, sc: conflux_media::ScreenCastSession) {
    let active_backend_for_loop = Arc::clone(&ctx.active_backend);
    let as_offer_for_media = Arc::clone(&ctx.app_sharing_offer);
    let cam_btn_for_media = ctx.meeting.cam_btn.clone();
    let e2ee_badge_for_loop = ctx.header.e2ee_badge.clone();
    let layout_btn_for_loop = ctx.header.layout_btn.clone();
    let local_preview_for_loop = ctx.meeting.local_preview_frame.clone();
    let local_preview_pic_for_loop = ctx.meeting.local_preview_picture.clone();
    let media = Rc::clone(&ctx.media);
    let mic_btn_for_media = ctx.meeting.mic_btn.clone();
    let msis_for_media = Arc::clone(&ctx.active_video_msis);
    let popout_check_for_loop = ctx.header.popout_screen_check.clone();
    let presenter_dock_for_loop = ctx.meeting.presenter_dock_btn.clone();
    let prog_layout_for_loop = Rc::clone(&ctx.programmatic_layout);
    let reaction_gen_for_loop = Rc::clone(&ctx.reaction_toast_gen);
    let reaction_toast_for_loop = ctx.meeting.reaction_toast_label.clone();
    let rt_for_media = Arc::clone(&ctx.rt);
    let session_gen_for_loop = Arc::clone(&ctx.session_gen);
    let share_btn_for_loop = ctx.meeting.share_btn.clone();
    let sharer_rx_for_media = Arc::clone(&ctx.sharer_frame_rx);
    let side_by_side_for_loop = ctx.header.side_by_side_btn.clone();
    let slot_labels_for_media = Arc::clone(&ctx.slot_labels);
    let stack = ctx.stack.clone();
    let stage_container = ctx.meeting.stage_container.clone();
    let status_badge = ctx.header.status_badge.clone();
    let status_dot = ctx.header.status_dot.clone();
    let status_pill = ctx.header.status_pill.clone();
    let tx_for_media = ctx.ui_tx.clone();
    let video_picture = ctx.meeting.video_picture.clone();
    let webrtc_start_gen_for_loop = Arc::clone(&ctx.webrtc_start_gen);

    if stack.visible_child_name().as_deref() != Some("meeting") || !ctx.can_screenshare.get() {
        drop(sc);
        return;
    }
    let node_id = sc.node_id;
    let fd = sc.raw_fd();
    let (share_w, share_h) = (sc.width, sc.height);
    let (sc_is_monitor, sc_pos, sc_size) = (sc.is_monitor, sc.position, sc.portal_size);
    let (webrtc_outbound, webrtc_codec) = {
        let m = media.borrow();
        (m.webrtc_outbound_tx.clone(), m.webrtc_video_codec)
    };
    if let Some(outbound_tx) = webrtc_outbound {
        // Keep any active webcam running concurrently alongside the screen share
        match WebRtcVideoSender::start_with_codec(
            VideoSource::PipeWireNode { fd, node_id },
            outbound_tx,
            conflux_media::webrtc::WebRtcMediaKind::ScreenVideo,
            webrtc_codec,
            None,
            None,
            (share_w as i32).clamp(320, 1920),
            (share_h as i32).clamp(240, 1080),
            15,
        ) {
            Ok(vtx) => {
                let end_tx = tx_for_media.clone();
                let end_gen = session_gen_for_loop.load(std::sync::atomic::Ordering::SeqCst);
                vtx.set_on_stream_ended(move || {
                    let _ = end_tx.try_send(UiMsg::SessionScoped {
                        session_gen: end_gen,
                        msg: Box::new(UiMsg::ScreenCastEndedExternally),
                    });
                });
                let screen_quality = Arc::new(conflux_media::AdaptiveVideoQuality::new(
                    conflux_media::AdaptiveBitrateConfig::webrtc_screenshare(),
                ));
                let mut m = media.borrow_mut();
                if let Some(kf) = m
                    .webrtc_screen_keyframe_flag
                    .as_ref()
                    .or(m.webrtc_keyframe_flag.as_ref())
                {
                    vtx.set_keyframe_flag(Arc::clone(kf));
                }
                vtx.set_quality_controller(Arc::clone(&screen_quality));
                m.webrtc_screen_quality = Some(screen_quality);
                m.webrtc_screen_tx = Some(vtx);
                m.screencast = Some(sc);
                let has_audio = m.start_screen_audio();
                if let Some(ref cmd_tx) = m.webrtc_cmd_tx {
                    let _ =
                        cmd_tx.try_send(conflux_core::WebRtcMediaCommand::SetScreenShareActive {
                            active: true,
                            width: share_w as u32,
                            height: share_h as u32,
                            has_audio,
                        });
                }
                presenter_dock_for_loop.set_visible(true);
                set_dock_btn_state(
                    &share_btn_for_loop,
                    "screen-shared-symbolic",
                    "Stop Share",
                    DockStyle::Active,
                );
                status_pill.set_tooltip_text(Some(&format!(
                    "Sharing screen over WebRTC ({share_w}x{share_h})"
                )));
                drop(m);
                ctx.apply_share_started_window_mode(sc_is_monitor, sc_pos, sc_size);
            }
            Err(e) => {
                error!(error = %e, "WebRTC PipeWire screen share start failed");
                let toast_gen = reaction_gen_for_loop.get().wrapping_add(1);
                reaction_gen_for_loop.set(toast_gen);
                reaction_toast_for_loop.set_text(&format!("Screen capture failed: {e}"));
                reaction_toast_for_loop.set_visible(true);
                let toast_w = reaction_toast_for_loop.downgrade();
                let gen_ref = Rc::clone(&reaction_gen_for_loop);
                glib::timeout_add_seconds_local_once(5, move || {
                    if gen_ref.get() == toast_gen
                        && let Some(lbl) = toast_w.upgrade()
                    {
                        lbl.set_visible(false);
                    }
                });
            }
        }
        return;
    }
    if ctx.active_sfb_client().is_none()
        && active_backend_for_loop
            .try_lock()
            .ok()
            .is_some_and(|g| g.is_some())
    {
        drop(sc);
        let toast_gen = reaction_gen_for_loop.get().wrapping_add(1);
        reaction_gen_for_loop.set(toast_gen);
        reaction_toast_for_loop.set_text("Screen sharing unavailable — media is not connected");
        reaction_toast_for_loop.set_visible(true);
        let toast_w = reaction_toast_for_loop.downgrade();
        let gen_ref = Rc::clone(&reaction_gen_for_loop);
        glib::timeout_add_seconds_local_once(4, move || {
            if gen_ref.get() == toast_gen
                && let Some(lbl) = toast_w.upgrade()
            {
                lbl.set_visible(false);
            }
        });
        return;
    }
    let mut sc_opt = Some(sc);
    if crate::app::vbss::try_start_vbss_screencast(ctx, &mut sc_opt) {
        return;
    }
    let sc = sc_opt.expect("screencast preserved for RDP");
    match ScreenCaptureSource::new_pipewire(fd, node_id, share_w, share_h) {
        Ok((cap, frame_rx)) => {
            let end_tx = tx_for_media.clone();
            let end_gen = session_gen_for_loop.load(std::sync::atomic::Ordering::SeqCst);
            cap.set_on_stream_ended(move || {
                let _ = end_tx.try_send(UiMsg::SessionScoped {
                    session_gen: end_gen,
                    msg: Box::new(UiMsg::ScreenCastEndedExternally),
                });
            });
            let cleared_rdp = {
                let mut m = media.borrow_mut();
                if let Some(h) = m.rdp_task.take() {
                    h.abort();
                }
                let was_rdp = m.rdp_active;
                m.rdp_active = false;
                if was_rdp {
                    m.screen_popped_out = false;
                    m.rdp_resolution = None;
                    m.screen_zoom = 1.0;
                }
                m.screen_capture = Some(cap);
                m.screencast = Some(sc);
                m.start_screen_audio();
                was_rdp
            };
            if cleared_rdp {
                ctx.meeting
                    .video_picture
                    .set_paintable(None::<&gdk::Paintable>);
                ctx.header.popout_screen_check.set_active(false);
                sync_popout_window(
                    &ctx.meeting.stage_container,
                    &ctx.meeting.video_picture,
                    &ctx.meeting.local_preview_frame,
                    &ctx.media,
                    &ctx.header.layout_btn,
                    &ctx.header.popout_screen_check,
                );
            }
            presenter_dock_for_loop.set_visible(true);
            set_dock_btn_state(
                &share_btn_for_loop,
                "screen-shared-symbolic",
                "Stop Share",
                DockStyle::Active,
            );
            status_pill.set_tooltip_text(Some(&format!("Sharing screen ({share_w}x{share_h})")));
            ctx.apply_share_started_window_mode(sc_is_monitor, sc_pos, sc_size);
            let Some(c) = ctx.active_sfb_client() else {
                return;
            };
            let offer_slot = Arc::clone(&as_offer_for_media);
            let rx_slot = Arc::clone(&sharer_rx_for_media);
            let tx = tx_for_media.clone();
            let sgen = ctx.session_gen.load(std::sync::atomic::Ordering::SeqCst);
            rt_for_media.spawn(async move {
                let _ = c.read().await.stop_application_sharing().await;
                tokio::time::sleep(std::time::Duration::from_millis(300)).await;
                *rx_slot.lock().await = Some((frame_rx, share_w, share_h));
                match c
                    .read()
                    .await
                    .start_application_sharing_with_role(AppSharingRole::Sharer)
                    .await
                {
                    Ok(offer) => {
                        info!("GTK4 sent addApplicationSharing SHARER offer (Wayland RDP)");
                        *offer_slot.lock().await = Some(offer);
                        let _ = tx
                            .send(UiMsg::SessionScoped {
                                session_gen: sgen,
                                msg: Box::new(UiMsg::MediaStatus("Sharing Screen (RDP)".into())),
                            })
                            .await;
                    }
                    Err(e) => {
                        error!(error = %e, "Failed to start RDP screen sharing");
                        let _ = tx
                            .send(UiMsg::SessionScoped {
                                session_gen: sgen,
                                msg: Box::new(UiMsg::MediaStatus(format!(
                                    "Screen Share Failed: {e}"
                                ))),
                            })
                            .await;
                    }
                }
            });
        }
        Err(e) => {
            error!(error = %e, "PipeWire RGBA screen capture init failed");
            let toast_gen = reaction_gen_for_loop.get().wrapping_add(1);
            reaction_gen_for_loop.set(toast_gen);
            reaction_toast_for_loop.set_text(&format!("Screen capture failed: {e}"));
            reaction_toast_for_loop.set_visible(true);
            let toast_w = reaction_toast_for_loop.downgrade();
            let gen_ref = Rc::clone(&reaction_gen_for_loop);
            glib::timeout_add_seconds_local_once(5, move || {
                if gen_ref.get() == toast_gen
                    && let Some(lbl) = toast_w.upgrade()
                {
                    lbl.set_visible(false);
                }
            });
        }
    }
}
