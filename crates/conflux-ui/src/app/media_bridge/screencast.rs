use super::*;

/// Maximum outbound WebRTC screenshare bounds (matches official BigBlueButton 3.0 HTML5
/// `kurento.screenshare.constraints`: `2560 × 1600`).
const MAX_SCREENSHARE_WIDTH: i32 = 2560;
const MAX_SCREENSHARE_HEIGHT: i32 = 1600;

/// Proportionally scales `(src_w, src_h)` to fit within `2560 × 1600` without upscaling or
/// distorting aspect ratio (e.g. 16:10, 21:9 ultrawide, or portrait windows), rounding to even
/// pixel dimensions required by YUV420 hardware/software video encoders.
pub(crate) fn scale_screenshare_dimensions(src_w: u32, src_h: u32) -> (i32, i32) {
    if src_w == 0 || src_h == 0 {
        return (1920, 1080);
    }
    let sw = src_w as f64;
    let sh = src_h as f64;
    let scale = (f64::from(MAX_SCREENSHARE_WIDTH) / sw)
        .min(f64::from(MAX_SCREENSHARE_HEIGHT) / sh)
        .min(1.0);
    let w = (((sw * scale).round() as i32) & !1).clamp(64, MAX_SCREENSHARE_WIDTH);
    let h = (((sh * scale).round() as i32) & !1).clamp(64, MAX_SCREENSHARE_HEIGHT);
    (w, h)
}

#[allow(unused_variables)]
pub(super) fn handle_screencast_ready(
    ctx: &Rc<AppContext>,
    mut sc: conflux_media::ScreenCastSession,
) {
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

    ctx.screencast_request_in_flight.set(None);
    if stack.visible_child_name().as_deref() != Some("meeting") || !ctx.can_screenshare.get() {
        rt_for_media.spawn_blocking(move || drop(sc));
        return;
    }
    let sc_gen = ctx
        .screencast_gen
        .fetch_add(1, std::sync::atomic::Ordering::SeqCst)
        + 1;
    let portal_gen = ctx
        .portal_session_gen
        .fetch_add(1, std::sync::atomic::Ordering::SeqCst)
        + 1;
    // Watch xdg-desktop-portal `Session.Closed` (e.g., GNOME top-bar orange "Stop" button),
    // scoped by `portal_session_gen` so mid-share codec switches (which only bump
    // `screencast_gen`) never orphan portal stop detection.
    if let Some(portal_closed_rx) = sc.take_closed_receiver() {
        let end_tx = tx_for_media.clone();
        let end_gen = session_gen_for_loop.load(std::sync::atomic::Ordering::SeqCst);
        rt_for_media.spawn(async move {
            if portal_closed_rx.await.is_ok() {
                let _ = end_tx
                    .send(UiMsg::SessionScoped {
                        session_gen: end_gen,
                        msg: Box::new(UiMsg::PortalScreenCastClosed(portal_gen)),
                    })
                    .await;
            }
        });
    }
    let node_id = sc.node_id;
    let fd = sc.raw_fd();
    let (share_w, share_h) = (sc.width, sc.height);
    let (sc_is_monitor, sc_pos, sc_size, sc_is_x11, sc_x11_crop) = (
        sc.is_monitor,
        sc.position,
        sc.portal_size,
        sc.is_x11,
        sc.x11_crop_bounds(),
    );
    let (webrtc_outbound, webrtc_codec, webrtc_screen_fps) = {
        let m = media.borrow();
        (
            m.webrtc_outbound_tx.clone(),
            m.webrtc_video_codec,
            m.webrtc_screenshare_fps.clamp(5, 30) as i32,
        )
    };
    if let Some(outbound_tx) = webrtc_outbound {
        // Use the un-clamped Wayland portal dimensions (`portal_size`, e.g. 2560x1440) when
        // available so WebRTC screenshare transports up to 2560x1600 proportionally (matching
        // BBB 3.0) instead of inheriting the legacy 1920x1080 RDP cap from `sc.width/height`.
        let (raw_w, raw_h) = match sc_size {
            Some((pw, ph)) if pw > 0 && ph > 0 => (pw as u32, ph as u32),
            _ => (u32::from(share_w), u32::from(share_h)),
        };
        let (enc_w, enc_h) = scale_screenshare_dimensions(raw_w, raw_h);
        let screen_src = if sc_is_x11 {
            VideoSource::X11Screen { crop: sc_x11_crop }
        } else {
            VideoSource::PipeWireNode { fd, node_id }
        };
        // Keep any active webcam running concurrently alongside the screen share
        match WebRtcVideoSender::start_with_codec(
            screen_src,
            outbound_tx,
            conflux_media::webrtc::WebRtcMediaKind::ScreenVideo,
            webrtc_codec,
            None,
            None,
            enc_w,
            enc_h,
            webrtc_screen_fps,
        ) {
            Ok(vtx) => {
                vtx.set_portal_fd_owner(sc.owned_fd());
                let end_tx = tx_for_media.clone();
                let end_gen = session_gen_for_loop.load(std::sync::atomic::Ordering::SeqCst);
                vtx.set_on_stream_ended(move || {
                    let _ = end_tx.try_send(UiMsg::SessionScoped {
                        session_gen: end_gen,
                        msg: Box::new(UiMsg::ScreenCastEndedExternally(sc_gen)),
                    });
                });
                let mut m = media.borrow_mut();
                m.stop_screenshare_pipelines_async(&rt_for_media);
                let screen_quality = m.webrtc_screen_quality.clone().unwrap_or_else(|| {
                    Arc::new(conflux_media::AdaptiveVideoQuality::new(
                        conflux_media::AdaptiveBitrateConfig::webrtc_screenshare(),
                    ))
                });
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
                            width: enc_w as u32,
                            height: enc_h as u32,
                            has_audio,
                        });
                }
                presenter_dock_for_loop.set_visible(true);
                set_dock_btn_state(
                    &share_btn_for_loop,
                    "screen-shared-symbolic",
                    &tr("dock.stop_share"),
                    DockStyle::Danger,
                );
                status_pill.set_tooltip_text(Some(&format!(
                    "Sharing screen over WebRTC ({enc_w}x{enc_h})"
                )));
                drop(m);
                ctx.apply_share_started_window_mode(sc_is_monitor, sc_pos, sc_size);
                if sc_is_x11 {
                    let msg = if sc_x11_crop.is_some() {
                        format!("Sharing current monitor via X11 fallback ({enc_w}×{enc_h})")
                    } else {
                        format!("Sharing full X11 desktop via fallback ({enc_w}×{enc_h})")
                    };
                    if let Some(ref pw) = media.borrow().presenter_window {
                        pw.set_status_notice(&msg);
                    }
                    let toast_gen = reaction_gen_for_loop.get().wrapping_add(1);
                    reaction_gen_for_loop.set(toast_gen);
                    reaction_toast_for_loop.set_text(&msg);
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
        rt_for_media.spawn_blocking(move || drop(sc));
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
    let cap_res = if sc.is_x11 {
        ScreenCaptureSource::new_x11(share_w, share_h, sc.x11_crop_bounds())
    } else {
        ScreenCaptureSource::new_pipewire(fd, node_id, share_w, share_h)
    };
    match cap_res {
        Ok((cap, frame_rx)) => {
            cap.set_portal_fd_owner(sc.owned_fd());
            let end_tx = tx_for_media.clone();
            let end_gen = session_gen_for_loop.load(std::sync::atomic::Ordering::SeqCst);
            cap.set_on_stream_ended(move || {
                let _ = end_tx.try_send(UiMsg::SessionScoped {
                    session_gen: end_gen,
                    msg: Box::new(UiMsg::ScreenCastEndedExternally(sc_gen)),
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
                m.stop_screenshare_pipelines_async(&rt_for_media);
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
                &tr("dock.stop_share"),
                DockStyle::Danger,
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
            let task = rt_for_media.spawn(async move {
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
                        *rx_slot.lock().await = None;
                        let _ = tx
                            .send(UiMsg::SessionScoped {
                                session_gen: sgen,
                                msg: Box::new(UiMsg::Conference(
                                    ConferenceEvent::ScreenShareFailed {
                                        reason: e.to_string(),
                                    },
                                )),
                            })
                            .await;
                    }
                }
            });
            if let Ok(mut g) = ctx.as_init_task.lock()
                && let Some(prev) = g.replace(task)
            {
                prev.abort();
            }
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

#[cfg(test)]
mod tests {
    use super::scale_screenshare_dimensions;

    #[test]
    fn scales_screenshare_proportionally_within_2560x1600_even_dimensions() {
        assert_eq!(scale_screenshare_dimensions(1920, 1080), (1920, 1080));
        assert_eq!(scale_screenshare_dimensions(2560, 1440), (2560, 1440));
        assert_eq!(scale_screenshare_dimensions(2560, 1600), (2560, 1600));
        assert_eq!(scale_screenshare_dimensions(1920, 1200), (1920, 1200));
        assert_eq!(scale_screenshare_dimensions(1280, 800), (1280, 800));
        // 4K 16:9 downscales proportionally to 2560x1440
        assert_eq!(scale_screenshare_dimensions(3840, 2160), (2560, 1440));
        // 21:9 ultrawide preserves aspect ratio without squashing to 16:9
        assert_eq!(scale_screenshare_dimensions(3440, 1440), (2560, 1072));
        // Tall portrait window fits inside max height 1600 proportionally
        assert_eq!(scale_screenshare_dimensions(1000, 2000), (800, 1600));
        // Odd window dimensions round down to even pixels for YUV420 encoders
        assert_eq!(scale_screenshare_dimensions(1367, 769), (1366, 768));
        assert_eq!(scale_screenshare_dimensions(0, 0), (1920, 1080));
    }
}
