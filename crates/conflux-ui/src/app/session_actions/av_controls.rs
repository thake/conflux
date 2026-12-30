use super::*;

#[allow(unused_variables)]
pub(super) fn wire_av_controls(ctx: &Rc<AppContext>) {
    let active_backend = Arc::clone(&ctx.active_backend);
    let active_breakouts = Arc::clone(&ctx.active_breakouts);
    let active_passphrase_mode = Rc::clone(&ctx.active_passphrase_mode);
    let active_polls = Arc::clone(&ctx.active_polls);
    let app = ctx.app.clone();
    let app_sharing_offer = Arc::clone(&ctx.app_sharing_offer);
    let as_init_task = Arc::clone(&ctx.as_init_task);
    let av_neg_task = Arc::clone(&ctx.av_neg_task);
    let breakout_event_task = Arc::clone(&ctx.breakout_event_task);
    let cam_btn = ctx.meeting.cam_btn.clone();
    let sfb_client_slot = Arc::clone(&ctx.sfb_client);
    let e2ee_entry = ctx.prejoin.e2ee_entry.clone();
    let in_breakout_mode = Arc::clone(&ctx.in_breakout_mode);
    let join_btn = ctx.prejoin.join_btn.clone();
    let join_in_flight = Rc::clone(&ctx.join_in_flight);
    let join_status = ctx.prejoin.join_status.clone();
    let local_preview_frame = ctx.meeting.local_preview_frame.clone();
    let local_preview_picture = ctx.meeting.local_preview_picture.clone();
    let main_event_task = Arc::clone(&ctx.main_event_task);
    let media = Rc::clone(&ctx.media);
    let mic_btn = ctx.meeting.mic_btn.clone();
    let mic_level_bar = ctx.settings.mic_level_bar.clone();
    let name_entry = ctx.prejoin.name_entry.clone();
    let nice_ice = Arc::clone(&ctx.nice_ice);
    let parked_main_backend = Arc::clone(&ctx.parked_main_backend);
    let pending_leave_task = Arc::clone(&ctx.pending_leave_task);
    let prejoin_mic_bar = ctx.prejoin.prejoin_mic_bar.clone();
    let prejoin_mic_test_btn = ctx.prejoin.prejoin_mic_test_btn.clone();
    let presenter_dock_btn = ctx.meeting.presenter_dock_btn.clone();
    let probe_btn = ctx.prejoin.probe_btn.clone();
    let recent_box = ctx.prejoin.recent_box.clone();
    let recent_btn = ctx.prejoin.recent_btn.clone();
    let recent_popover = ctx.prejoin.recent_popover.clone();
    let rt = Arc::clone(&ctx.rt);
    let save_room_dialog = &ctx.save_room;
    let session_gen = Arc::clone(&ctx.session_gen);
    let settings_window = ctx.settings.window.clone();
    let share_btn = ctx.meeting.share_btn.clone();
    let sharer_frame_rx = Arc::clone(&ctx.sharer_frame_rx);
    let speaker_btn = ctx.meeting.speaker_btn.clone();
    let status_pill = ctx.header.status_pill.clone();
    let test_mic_btn = ctx.settings.test_mic_btn.clone();
    let test_video_btn = ctx.settings.test_video_btn.clone();
    let test_video_preview = ctx.settings.test_video_preview.clone();
    let ui_tx = ctx.ui_tx.clone();
    let url_entry = ctx.prejoin.url_entry.clone();
    let video_picture = ctx.meeting.video_picture.clone();
    let vsr_task = Arc::clone(&ctx.vsr_task);
    let window = ctx.window.clone();

    {
        let media = Rc::clone(&media);
        let mic_btn_clone = mic_btn.clone();
        let active_backend_mic = Arc::clone(&active_backend);
        let sfb_mic = Arc::clone(&sfb_client_slot);
        let tx_mic_err = ui_tx.clone();
        let can_audio_mic = Rc::clone(&ctx.can_audio);
        mic_btn.connect_clicked(move |_| {
            if !can_audio_mic.get() {
                return;
            }
            let mut m = media.borrow_mut();
            m.ptt_active = false;
            if let Some(wmic) = m.webrtc_mic.as_ref() {
                let next = !wmic.is_muted();
                wmic.set_muted(next);
                m.webrtc_mic_wanted_muted = next;
                m.sync_webrtc_server_mic_mute();
                let mic_lbl = tr(if next { "dock.muted" } else { "dock.mic" });
                set_dock_btn_state(
                    &mic_btn_clone,
                    if next {
                        "microphone-disabled-symbolic"
                    } else {
                        "audio-input-microphone-symbolic"
                    },
                    &mic_lbl,
                    if next {
                        DockStyle::Danger
                    } else {
                        DockStyle::Normal
                    },
                );
                if let Some(ref pw) = m.presenter_window {
                    pw.sync_control_states(&m);
                }
                return;
            }
            if let Some(outbound_tx) = m
                .webrtc_outbound_tx
                .as_ref()
                .filter(|tx| !tx.is_closed())
                .cloned()
            {
                match conflux_media::WebRtcMicSender::start_with_dsp_and_aec(
                    outbound_tx,
                    m.selected_mic.as_deref(),
                    false,
                    Arc::clone(&m.audio_dsp),
                    m.webrtc_aec_clock.as_ref(),
                ) {
                    Ok(wmic) => {
                        m.webrtc_mic = Some(wmic);
                        m.webrtc_mic_wanted_muted = false;
                        m.sync_webrtc_server_mic_mute();
                        set_dock_btn_state(
                            &mic_btn_clone,
                            "audio-input-microphone-symbolic",
                            &tr("dock.mic"),
                            DockStyle::Normal,
                        );
                        if let Some(ref pw) = m.presenter_window {
                            pw.sync_control_states(&m);
                        }
                    }
                    Err(e) => {
                        error!(error = %e, "Failed to lazily start WebRTC microphone");
                        let _ = tx_mic_err
                            .try_send(UiMsg::ActionErrorToast(tr("media.mic_switch_failed")));
                    }
                }
                return;
            }
            if sfb_mic.lock().ok().is_none_or(|g| g.is_none())
                && active_backend_mic
                    .try_lock()
                    .ok()
                    .is_some_and(|g| g.is_some())
            {
                let _ = tx_mic_err.try_send(UiMsg::ActionErrorToast(
                    "Microphone unavailable — audio media is not connected".into(),
                ));
                return;
            }
            if let Some(srtp) = m.srtp_audio.as_mut() {
                let next = !srtp.is_muted();
                srtp.set_muted(next);
                let mic_lbl = tr(if next { "dock.muted" } else { "dock.mic" });
                set_dock_btn_state(
                    &mic_btn_clone,
                    if next {
                        "microphone-disabled-symbolic"
                    } else {
                        "audio-input-microphone-symbolic"
                    },
                    &mic_lbl,
                    if next {
                        DockStyle::Danger
                    } else {
                        DockStyle::Normal
                    },
                );
                if let Some(ref pw) = m.presenter_window {
                    pw.sync_control_states(&m);
                }
                return;
            }
            if m.audio.is_none() {
                match AudioPipeline::new() {
                    Ok(a) => {
                        let _ = a.start();
                        m.audio = Some(a);
                    }
                    Err(e) => {
                        error!(error = %e, "Failed to open audio pipeline");
                        return;
                    }
                }
            }
            if let Some(audio) = m.audio.as_mut() {
                let next = !audio.is_muted();
                audio.set_muted(next);
                let mic_lbl = tr(if next { "dock.muted" } else { "dock.mic" });
                set_dock_btn_state(
                    &mic_btn_clone,
                    if next {
                        "microphone-disabled-symbolic"
                    } else {
                        "audio-input-microphone-symbolic"
                    },
                    &mic_lbl,
                    if next {
                        DockStyle::Danger
                    } else {
                        DockStyle::Normal
                    },
                );
            }
        });
    }

    {
        let media = Rc::clone(&media);
        let sfb_cam = Arc::clone(&sfb_client_slot);
        let nice_ice = Arc::clone(&nice_ice);
        let rt = Arc::clone(&rt);
        let video_picture = video_picture.clone();
        let stage_container_cam = ctx.meeting.stage_container.clone();
        let layout_btn_cam = ctx.header.layout_btn.clone();
        let local_preview_picture = local_preview_picture.clone();
        let local_preview_frame = local_preview_frame.clone();
        let cam_btn_clone = cam_btn.clone();
        let active_backend_cam = Arc::clone(&active_backend);
        let tx_cam_err = ui_tx.clone();
        let can_video_cam = Rc::clone(&ctx.can_video);
        cam_btn.connect_clicked(move |_| {
            if !can_video_cam.get() {
                return;
            }
            let mut m = media.borrow_mut();
            if let Some(old_vtx) = m.webrtc_video_tx.take() {
                rt.spawn_blocking(move || drop(old_vtx));
                local_preview_picture.set_paintable(None::<&gdk::Paintable>);
                local_preview_frame.set_visible(false);
                if let Some(ref cmd_tx) = m.webrtc_cmd_tx {
                    let _ = cmd_tx.try_send(conflux_core::WebRtcMediaCommand::SetCameraActive {
                        active: false,
                        width: 640,
                        height: 480,
                    });
                }
                set_dock_btn_state(
                    &cam_btn_clone,
                    "camera-disabled-symbolic",
                    &tr("dock.camera"),
                    DockStyle::Danger,
                );
                if let Some(ref pw) = m.presenter_window {
                    pw.sync_control_states(&m);
                }
                let need_stage_sync = m.settings.enlarge_self_view || m.docked_self_tile.is_some();
                drop(m);
                if need_stage_sync {
                    rebuild_stage(
                        &stage_container_cam,
                        &video_picture,
                        &local_preview_frame,
                        &media,
                        &layout_btn_cam,
                    );
                }
                return;
            }
            if let Some(outbound_tx) = m.webrtc_outbound_tx.clone() {
                if outbound_tx.is_closed() {
                    drop(m);
                    let _ = tx_cam_err.try_send(UiMsg::ActionErrorToast(
                        "Camera unavailable — video media is not connected".into(),
                    ));
                    return;
                }
                let preset = conflux_media::camera_resolution_preset();
                let (cw, ch) = preset.dimensions();
                let cfps = preset.fps();
                let sim_specs = m.desired_webcam_simulcast_specs(cw, ch, cfps);
                match WebRtcVideoSender::start_with_simulcast(
                    VideoSource::Webcam,
                    outbound_tx,
                    conflux_media::webrtc::WebRtcMediaKind::Video,
                    m.webrtc_video_codec,
                    &sim_specs,
                    m.selected_camera.as_deref(),
                    Some(Arc::clone(&m.background_effect)),
                    cw,
                    ch,
                    cfps,
                ) {
                    Ok(vtx) => {
                        if let Some(ref kf) = m.webrtc_keyframe_flag {
                            vtx.set_keyframe_flag(Arc::clone(kf));
                        }
                        if let Some(ref q) = m.webrtc_quality {
                            vtx.set_quality_controller(Arc::clone(q));
                        }
                        if let Some(ref mask) = m.webrtc_sfu_subscribed_mask {
                            mask.store(
                                conflux_media::SIMULCAST_MASK_ALL,
                                std::sync::atomic::Ordering::Relaxed,
                            );
                            vtx.set_sfu_subscribed_mask(Arc::clone(mask));
                        }
                        if let Some(sink) = vtx.preview_sink_element() {
                            let paintable = crate::video_paintable::coalesce_video_paintable(
                                sink.property::<gdk::Paintable>("paintable"),
                            );
                            local_preview_picture.set_paintable(Some(&paintable));
                            local_preview_frame.set_visible(m.should_show_floating_self_pip());
                        }
                        m.webrtc_video_tx = Some(vtx);
                        if let Some(ref cmd_tx) = m.webrtc_cmd_tx {
                            let _ = cmd_tx.try_send(
                                conflux_core::WebRtcMediaCommand::SetCameraActive {
                                    active: true,
                                    width: cw as u32,
                                    height: ch as u32,
                                },
                            );
                        }
                        set_dock_btn_state(
                            &cam_btn_clone,
                            "camera-web-symbolic",
                            &tr("dock.camera"),
                            DockStyle::Normal,
                        );
                        if let Some(ref pw) = m.presenter_window {
                            pw.sync_control_states(&m);
                        }
                        let need_stage_sync = m.settings.enlarge_self_view;
                        drop(m);
                        if need_stage_sync {
                            rebuild_stage(
                                &stage_container_cam,
                                &video_picture,
                                &local_preview_frame,
                                &media,
                                &layout_btn_cam,
                            );
                        }
                        return;
                    }
                    Err(e) => {
                        error!(error = %e, "Failed to start WebRTC/LiveKit webcam sender");
                        let _ = tx_cam_err.try_send(UiMsg::ActionErrorToast(crate::i18n::tr_fmt(
                            "media.camera_failed",
                            &[("err", &e.to_string())],
                        )));
                        return;
                    }
                }
            }
            if m.webrtc_media_started {
                m.prejoin_cam_wanted = true;
                info!("WebRTC media bridge still connecting; queued webcam activation");
                return;
            }
            if sfb_cam.lock().ok().is_none_or(|g| g.is_none())
                && active_backend_cam
                    .try_lock()
                    .ok()
                    .is_some_and(|g| g.is_some())
            {
                let _ = tx_cam_err.try_send(UiMsg::ActionErrorToast(
                    "Camera unavailable — video media is not connected".into(),
                ));
                return;
            }
            if m.srtp_video_tx.is_some() || m.video.is_some() {
                let old_srtp = m.srtp_video_tx.take();
                let old_vid = m.video.take();
                rt.spawn_blocking(move || {
                    drop(old_srtp);
                    drop(old_vid);
                });
                local_preview_picture.set_paintable(None::<&gdk::Paintable>);
                local_preview_frame.set_visible(false);
                if m.srtp_video_rx.is_none() {
                    video_picture.set_paintable(None::<&gdk::Paintable>);
                }
                                set_dock_btn_state(
                                    &cam_btn_clone,
                                    "camera-disabled-symbolic",
                                    &tr("dock.camera"),
                                    DockStyle::Danger,
                                );
                                if let Some(ref pw) = m.presenter_window {
                                    pw.sync_control_states(&m);
                                }
                                if m.video_tx_port.is_some() {
                    m.sdp_version += 1;
                    let ver = m.sdp_version;
                    let ak = m.local_srtp_key.to_sdp_inline_base64();
                    let vk = m.local_video_srtp_key.to_sdp_inline_base64();
                    let sfb_opt = sfb_cam.lock().ok().and_then(|g| g.clone());
                    let nice_ice = Arc::clone(&nice_ice);
                    if let Some(client) = sfb_opt {
                        rt.spawn(async move {
                            let guard = nice_ice.lock().await;
                            if let Some(n) = guard.as_ref()
                                && let Err(e) =
                                    renegotiate_av_video_rw(&client, n, &ak, Some(&vk), ver, true)
                                        .await
                            {
                                error!(error = %e, "Camera-off UCWA renegotiation failed");
                            }
                        });
                    }
                }
                let need_stage_sync = m.settings.enlarge_self_view || m.docked_self_tile.is_some();
                drop(m);
                if need_stage_sync {
                    rebuild_stage(
                        &stage_container_cam,
                        &video_picture,
                        &local_preview_frame,
                        &media,
                        &layout_btn_cam,
                    );
                }
                return;
            }
            if let Some(v_tx_port) = m.video_tx_port {
                let vcfg = SrtpEndpointConfig {
                    local_bind_port: 0,
                    remote_host: "127.0.0.1".into(),
                    remote_port: v_tx_port,
                    local_key: m.local_video_srtp_key.raw,
                    remote_key: m.local_video_srtp_key.raw,
                };
                match SrtpVideoSender::new_webcam_with_device_effect_and_ssrc(
                    &vcfg,
                    m.video_payload_type,
                    true,
                    m.selected_camera.as_deref(),
                    Some(Arc::clone(&m.background_effect)),
                    m.local_video_ssrc,
                ) {
                    Ok(tx) => {
                        if let Some(sink) = tx.preview_sink_element() {
                            let paintable = crate::video_paintable::coalesce_video_paintable(
                                sink.property::<gdk::Paintable>("paintable"),
                            );
                            local_preview_picture.set_paintable(Some(&paintable));
                            local_preview_frame.set_visible(m.should_show_floating_self_pip());
                        }
                        if let Some(ref q) = m.srtp_video_quality {
                            tx.set_quality_controller(Arc::clone(q));
                        }
                        if let Err(e) = tx.start() {
                            error!(error = %e, "Failed to start live SRTP webcam sender");
                            local_preview_picture.set_paintable(None::<&gdk::Paintable>);
                            local_preview_frame.set_visible(false);
                        } else {
                            info!("Started live SRTP webcam sender (pt={})", m.video_payload_type);
                            m.srtp_video_tx = Some(tx);
                            set_dock_btn_state(
                                &cam_btn_clone,
                                "camera-web-symbolic",
                                &tr("dock.camera"),
                                DockStyle::Normal,
                            );
                            if let Some(ref pw) = m.presenter_window {
                                pw.sync_control_states(&m);
                            }
                            if m.sdp_version > 0 {
                                m.sdp_version += 1;
                                let ver = m.sdp_version;
                                let ak = m.local_srtp_key.to_sdp_inline_base64();
                                let vk = m.local_video_srtp_key.to_sdp_inline_base64();
                                let sfb_opt = sfb_cam.lock().ok().and_then(|g| g.clone());
                                let nice_ice = Arc::clone(&nice_ice);
                                if let Some(client) = sfb_opt {
                                    rt.spawn(async move {
                                        let guard = nice_ice.lock().await;
                                        if let Some(n) = guard.as_ref()
                                            && let Err(e) = renegotiate_av_video_rw(
                                                &client,
                                                n,
                                                &ak,
                                                Some(&vk),
                                                ver,
                                                false,
                                            )
                                            .await
                                        {
                                            error!(error = %e, "Camera-on UCWA renegotiation failed");
                                        }
                                    });
                                }
                            }
                            let need_stage_sync = m.settings.enlarge_self_view;
                            drop(m);
                            if need_stage_sync {
                                rebuild_stage(
                                    &stage_container_cam,
                                    &video_picture,
                                    &local_preview_frame,
                                    &media,
                                    &layout_btn_cam,
                                );
                            }
                            return;
                        }
                    }
                    Err(e) => error!(error = %e, "SRTP webcam sender init failed, falling back to local preview"),
                }
            }
            match VideoPipeline::new_with_device_and_effect(
                VideoSource::Webcam,
                m.selected_camera.as_deref(),
                Some(Arc::clone(&m.background_effect)),
            ) {
                Ok(vp) => {
                    let paintable = crate::video_paintable::coalesce_video_paintable(
                        vp.sink_element().property::<gdk::Paintable>("paintable"),
                    );
                    local_preview_picture.set_paintable(Some(&paintable));
                    if let Err(e) = vp.start() {
                        error!(error = %e, "Failed to start webcam");
                        local_preview_picture.set_paintable(None::<&gdk::Paintable>);
                        local_preview_frame.set_visible(false);
                        let _ = tx_cam_err.try_send(UiMsg::ActionErrorToast(crate::i18n::tr_fmt(
                            "media.camera_failed",
                            &[("err", &e.to_string())],
                        )));
                    } else {
                        local_preview_frame.set_visible(m.should_show_floating_self_pip());
                        m.video = Some(vp);
                        set_dock_btn_state(
                            &cam_btn_clone,
                            "camera-web-symbolic",
                            &tr("dock.camera"),
                            DockStyle::Normal,
                        );
                        let need_stage_sync = m.settings.enlarge_self_view;
                        drop(m);
                        if need_stage_sync {
                            rebuild_stage(
                                &stage_container_cam,
                                &video_picture,
                                &local_preview_frame,
                                &media,
                                &layout_btn_cam,
                            );
                        }
                    }
                }
                Err(e) => {
                    error!(error = %e, "Failed to initialize webcam pipeline");
                    let _ = tx_cam_err.try_send(UiMsg::ActionErrorToast(crate::i18n::tr_fmt(
                        "media.camera_failed",
                        &[("err", &e.to_string())],
                    )));
                }
            }
        });
    }

    {
        let media = Rc::clone(&media);
        let speaker_btn_clone = speaker_btn.clone();
        speaker_btn.connect_clicked(move |_| {
            let mut m = media.borrow_mut();
            if m.webrtc_mic.is_some() || m.webrtc_speaker_dev_tx.is_some() {
                let prev = m
                    .webrtc_speaker_muted
                    .load(std::sync::atomic::Ordering::Relaxed);
                let next = !prev;
                m.webrtc_speaker_muted
                    .store(next, std::sync::atomic::Ordering::Relaxed);
                let spk_lbl = tr(if next { "dock.muted" } else { "dock.audio" });
                set_dock_btn_state(
                    &speaker_btn_clone,
                    if next {
                        "audio-volume-muted-symbolic"
                    } else {
                        "audio-volume-high-symbolic"
                    },
                    &spk_lbl,
                    if next {
                        DockStyle::Danger
                    } else {
                        DockStyle::Normal
                    },
                );
                return;
            }
            if let Some(srtp) = m.srtp_audio.as_mut() {
                let next = !srtp.is_speaker_muted();
                srtp.set_speaker_muted(next);
                let spk_lbl = tr(if next { "dock.muted" } else { "dock.audio" });
                set_dock_btn_state(
                    &speaker_btn_clone,
                    if next {
                        "audio-volume-muted-symbolic"
                    } else {
                        "audio-volume-high-symbolic"
                    },
                    &spk_lbl,
                    if next {
                        DockStyle::Danger
                    } else {
                        DockStyle::Normal
                    },
                );
            }
        });
    }

    {
        let media = Rc::clone(&media);
        let test_vid_prev = test_video_preview.clone();
        test_video_btn.connect_clicked(move |btn| {
            let mut m = media.borrow_mut();
            if m.settings_test_video.take().is_some() {
                test_vid_prev.set_paintable(None::<&gdk::Paintable>);
                test_vid_prev.set_visible(false);
                btn.set_label(&tr("settings.test_video"));
                return;
            }
            match VideoPipeline::new(VideoSource::TestPattern) {
                Ok(vp) => {
                    let paintable = crate::video_paintable::coalesce_video_paintable(
                        vp.sink_element().property::<gdk::Paintable>("paintable"),
                    );
                    test_vid_prev.set_paintable(Some(&paintable));
                    if let Err(e) = vp.start() {
                        error!(error = %e, "Failed to start Settings test video preview");
                        test_vid_prev.set_paintable(None::<&gdk::Paintable>);
                        test_vid_prev.set_visible(false);
                    } else {
                        info!("Started isolated Settings test video preview");
                        test_vid_prev.set_visible(true);
                        btn.set_label(&tr("prejoin.mic_test_stop"));
                        m.settings_test_video = Some(vp);
                    }
                }
                Err(e) => error!(error = %e, "Failed to create Settings test video pipeline"),
            }
        });
    }
}
