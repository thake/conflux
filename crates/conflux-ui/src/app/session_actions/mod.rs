#![allow(unused_imports)]
use crate::app::context::{
    AppContext, can_commit_breakout_transition, cleanup_failed_join_forwarder, format_shortcut_hint,
};
use crate::chat::{
    MAX_CHAT_ROWS, append_chat_row_capped, make_chat_bubble, make_system_divider, sync_drawer_ui,
    update_typing_label,
};
use crate::config::{
    NotificationSettings, UserSettings, extract_host_key, parse_tags, redact_url_secrets,
    suggest_room_name,
};
use crate::i18n::tr;
use crate::prejoin_view::{
    PassphraseMode, RoomListAction, append_passcode_to_url, detect_url_passphrase_mode,
    error_requests_passcode, extract_url_e2ee_secret, normalize_meeting_url,
    refresh_recent_meetings_popover, refresh_rooms_list,
};
use crate::presentation::{clear_slide_pixbuf_cache, render_presentation_slide_texture};
use crate::shortcuts::{
    ShortcutAction, assign_binding_resolving_conflicts, format_binding, matches_binding,
    matches_key_only,
};
use crate::stage::{rebuild_stage, sync_popout_window};
use crate::state::{
    BreakoutTimerEntry, LayoutMode, UiMsg, format_breakout_countdown,
    hot_switch_audio_devices_selective, hot_switch_camera_device,
};
use crate::theme::{
    DockStyle, StatusKind, apply_appearance, set_dock_btn_state, set_header_status,
    set_self_pip_speaking,
};
use crate::ui_helpers::{
    DEPARTED_RECIPIENT_SENTINEL, attach_moderator_menu, dispatch_notification,
    format_compact_protocol_badge, format_participant_status_label, sync_chat_recipient_dropdown,
};
use conflux_core::{
    ConferenceEvent, ConferenceState, CreateBreakoutRoomsRequest, SharerFrameSource,
    activate_av_bridges, default_registry, renegotiate_av_video_rw, run_appsharing_session,
    start_av_negotiation_rw,
};
use conflux_media::{
    AudioPipeline, BackgroundEffect, BackgroundPreset, MicLevelMonitor, MultiStreamVideoReceiver,
    NotificationSound, RdpFrame, RemoteVideoStream, ScreenCaptureSource, SrtpAudioTransport,
    SrtpEndpointConfig, SrtpVideoSender, VideoPipeline, VideoSource, WebRtcAudioPlayer,
    WebRtcMicSender, WebRtcVideoDecoderTile, WebRtcVideoSender, play_sound_cue, play_test_chime,
    request_wayland_screencast,
};
use conflux_sfb::{AppSharingRole, MeetingEvent, MeetingState, NiceIceSession, SrtpKeyMaterial};
use gtk4::gdk;
use gtk4::gio;
use gtk4::glib;
use gtk4::prelude::*;
use gtk4::{Box as GtkBox, Button, CheckButton, EventControllerKey, Label, Orientation};
use std::cell::RefCell;
use std::rc::Rc;
use std::sync::Arc;
use tracing::{error, info};

mod av_controls;
mod join;

#[allow(unused_variables)]
pub(crate) fn wire_session_actions(ctx: &Rc<AppContext>) {
    join::wire_probe_and_join(ctx);
    av_controls::wire_av_controls(ctx);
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
        let rt = Arc::clone(&rt);
        let tx = ui_tx.clone();
        let sc_gen_share = Arc::clone(&session_gen);
        let media = Rc::clone(&media);
        let sfb_share = Arc::clone(&sfb_client_slot);
        let offer_slot = Arc::clone(&app_sharing_offer);
        let share_btn_clone = share_btn.clone();
        let presenter_dock_share = presenter_dock_btn.clone();
        let sharer_rx_share = Arc::clone(&sharer_frame_rx);
        let status_pill_share = status_pill.clone();
        let active_backend_share = Arc::clone(&active_backend);
        let ctx_share = Rc::clone(ctx);
        share_btn.connect_clicked(move |_| {
            {
                if ctx_share.stop_local_screen_share() {
                    return;
                }
                // Headless/synthetic test mode (`CONFLUX_FAKE_MEDIA=1`): drive the exact same
                // WebRTC or SfB screen-share pipeline with a test pattern instead of opening
                // an interactive Wayland xdg-desktop-portal picker, while keeping webcam active!
                if std::env::var("CONFLUX_FAKE_MEDIA").is_ok() {
                    let mut m = media.borrow_mut();
                    if let Some(outbound_tx) = m.webrtc_outbound_tx.clone() {
                        let screen_fps = m.webrtc_screenshare_fps.clamp(5, 30) as i32;
                        if let Ok(vtx) = WebRtcVideoSender::start_with_codec(
                            VideoSource::TestPattern,
                            outbound_tx,
                            conflux_media::webrtc::WebRtcMediaKind::ScreenVideo,
                            m.webrtc_video_codec,
                            None,
                            None,
                            1280,
                            720,
                            screen_fps,
                        ) {
                            if let Some(kf) = m
                                .webrtc_screen_keyframe_flag
                                .as_ref()
                                .or(m.webrtc_keyframe_flag.as_ref())
                            {
                                vtx.set_keyframe_flag(Arc::clone(kf));
                            }
                            let sq = m.webrtc_screen_quality.clone().unwrap_or_else(|| {
                                Arc::new(conflux_media::AdaptiveVideoQuality::new(
                                    conflux_media::AdaptiveBitrateConfig::webrtc_screenshare(),
                                ))
                            });
                            vtx.set_quality_controller(Arc::clone(&sq));
                            m.webrtc_screen_quality = Some(sq);
                            m.webrtc_screen_tx = Some(vtx);
                            m.fake_screen_sharing = true;
                            let has_audio = m.start_screen_audio();
                            if let Some(ref cmd_tx) = m.webrtc_cmd_tx {
                                let _ = cmd_tx.try_send(
                                    conflux_core::WebRtcMediaCommand::SetScreenShareActive {
                                        active: true,
                                        width: 1280,
                                        height: 720,
                                        has_audio,
                                    },
                                );
                            }
                            presenter_dock_share.set_visible(true);
                            set_dock_btn_state(
                                &share_btn_clone,
                                "screen-shared-symbolic",
                                &tr("dock.stop_share"),
                                DockStyle::Danger,
                            );
                            status_pill_share
                                .set_tooltip_text(Some("Sharing screen over WebRTC (1280x720)"));
                            drop(m);
                            crate::presenter_window::show_presenter_window_deferred(&media, false);
                        }
                        return;
                    }
                    let is_sfb = sfb_share.lock().ok().is_some_and(|g| g.is_some());
                    if !is_sfb
                        && active_backend_share
                            .try_lock()
                            .ok()
                            .is_some_and(|g| g.is_some())
                    {
                        let _ = tx.try_send(UiMsg::ActionErrorToast(
                            "Screen sharing unavailable — media is not connected".into(),
                        ));
                        return;
                    }
                    // SfB 2019 / SE (or synthetic test) outbound screen share alongside active SRTP webcam
                    drop(m);
                    if crate::app::vbss::try_start_fake_vbss_share(&ctx_share) {
                        return;
                    }
                    let mut m = media.borrow_mut();
                    if let Ok((cap, frame_rx)) =
                        ScreenCaptureSource::new_test_pattern("smpte", 640, 360)
                    {
                        m.screen_capture = Some(cap);
                        m.fake_screen_sharing = true;
                        m.start_screen_audio();
                        presenter_dock_share.set_visible(true);
                        set_dock_btn_state(
                            &share_btn_clone,
                            "screen-shared-symbolic",
                            &tr("dock.stop_share"),
                            DockStyle::Danger,
                        );
                        status_pill_share.set_tooltip_text(Some("Sharing screen (640x360)"));
                        drop(m);
                        crate::presenter_window::show_presenter_window_deferred(&media, false);
                        if let Some(c) = sfb_share.lock().ok().and_then(|g| g.clone()) {
                            let offer_slot = Arc::clone(&offer_slot);
                            let rx_slot = Arc::clone(&sharer_rx_share);
                            let tx_rdp = tx.clone();
                            let sgen_rdp = sc_gen_share.load(std::sync::atomic::Ordering::SeqCst);
                            rt.spawn(async move {
                                *rx_slot.lock().await = Some((frame_rx, 640, 360));
                                match c
                                    .read()
                                    .await
                                    .start_application_sharing_with_role(AppSharingRole::Sharer)
                                    .await
                                {
                                    Ok(offer) => {
                                        *offer_slot.lock().await = Some(offer);
                                    }
                                    Err(e) => {
                                        error!(error = %e, "Failed to start fake RDP screen sharing");
                                        let _ = tx_rdp
                                            .send(UiMsg::SessionScoped {
                                                session_gen: sgen_rdp,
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
                        }
                        return;
                    }
                }
            }
            if sfb_share.lock().ok().is_none_or(|g| g.is_none())
                && (!matches!(active_backend_share.try_lock(), Ok(g) if g.is_none())
                    || media.borrow().webrtc_media_started)
                && media.borrow().webrtc_outbound_tx.is_none()
            {
                let _ = tx.try_send(UiMsg::ActionErrorToast(
                    "Screen sharing unavailable — media is not connected".into(),
                ));
                return;
            }
            let sc_session_gen = sc_gen_share.load(std::sync::atomic::Ordering::SeqCst);
            let sc_webrtc_gen = ctx_share
                .webrtc_start_gen
                .load(std::sync::atomic::Ordering::SeqCst);
            if ctx_share.screencast_request_in_flight.get() == Some((sc_session_gen, sc_webrtc_gen))
            {
                return;
            }
            ctx_share
                .screencast_request_in_flight
                .set(Some((sc_session_gen, sc_webrtc_gen)));
            let tx = tx.clone();
            let rt_sc = Arc::clone(&rt);
            // Capture the active monitor's physical X11 geometry on the GTK thread so an X11
            // `ximagesrc` fallback crops cleanly to this monitor instead of the whole virtual root.
            let x11_mon_rect = ctx_share
                .window
                .surface()
                .and_then(|s| gtk4::prelude::WidgetExt::display(&ctx_share.window).monitor_at_surface(&s))
                .or_else(|| {
                    gtk4::prelude::WidgetExt::display(&ctx_share.window)
                        .monitors()
                        .item(0)
                        .and_then(|o| o.downcast::<gtk4::gdk::Monitor>().ok())
                })
                .map(|mon| {
                    let g = mon.geometry();
                    let sf = mon.scale_factor().max(1);
                    (g.x() * sf, g.y() * sf, g.width() * sf, g.height() * sf)
                });
            crate::desktop_env::export_window_identifier(&ctx_share.window, move |parent_id| {
                rt_sc.spawn(async move {
                    let res = conflux_media::request_wayland_screencast_with_parent_and_x11_rect(
                        parent_id,
                        x11_mon_rect,
                    )
                    .await
                    .map_err(|e| e.to_string());
                    let _ = tx
                        .send(UiMsg::MediaScoped {
                            session_gen: sc_session_gen,
                            webrtc_gen: sc_webrtc_gen,
                            msg: Box::new(UiMsg::ScreenCastReady(res)),
                        })
                        .await;
                });
            });
        });
    }

    for btn in [&ctx.meeting.leave_btn, &ctx.lobby.lobby_cancel_btn] {
        let ctx_leave = Rc::clone(ctx);
        btn.connect_clicked(move |_| {
            ctx_leave.leave_session();
        });
    }

    // Cleanly disconnect from the meeting if the window is closed or the process receives SIGTERM/SIGINT.
    {
        let sfb_close = Arc::clone(&sfb_client_slot);
        let backend_slot = Arc::clone(&active_backend);
        let parked_slot = Arc::clone(&parked_main_backend);
        let main_task_close = Arc::clone(&main_event_task);
        let br_task_close = Arc::clone(&breakout_event_task);
        let vsr_task_close = Arc::clone(&vsr_task);
        let av_neg_close = Arc::clone(&av_neg_task);
        let as_init_close = Arc::clone(&as_init_task);
        let nice_close = Arc::clone(&nice_ice);
        let webrtc_start_gen_close = Arc::clone(&ctx.webrtc_start_gen);
        let webrtc_start_task_close = Arc::clone(&ctx.webrtc_start_task);
        let stage_close = ctx.meeting.stage_container.clone();
        let settings_win_close = settings_window.clone();
        let save_room_win_close = save_room_dialog.window.clone();
        let ui_tx_close = ui_tx.clone();
        let ctx_close = Rc::clone(ctx);
        let app_close = app.clone();
        let rt = Arc::clone(&rt);
        let media = Rc::clone(&media);
        window.connect_close_request(move |_| {
            // Closing `ui_tx` BEFORE detaching `device_hotplug_watcher` immediately wakes any
            // blocked UI sender and terminates the `glib::spawn_future_local` event loop so
            // `window`, `stack`, `media`, and all GLib timers drop cleanly on window close.
            ui_tx_close.close();
            if let Some(watcher) = ctx_close.device_hotplug_watcher.borrow_mut().take() {
                rt.spawn_blocking(move || drop(watcher));
            }
            webrtc_start_gen_close.fetch_add(1, std::sync::atomic::Ordering::SeqCst);
            if let Ok(mut g) = webrtc_start_task_close.lock()
                && let Some(h) = g.take()
            {
                h.abort();
            }
            while let Some(child) = stage_close.first_child() {
                stage_close.remove(&child);
            }
            conflux_media::set_global_e2ee_passphrase(None);
            clear_slide_pixbuf_cache();
            let (popout_to_close, pw_to_destroy) = {
                let mut m = media.borrow_mut();
                m.release_call_inhibit(&app_close);
                let _ = m.take_restore_main_window();
                m.remote_tiles.clear();
                m.breakout_timers.clear();
                m.unread_chat_count = 0;
                m.first_unread_chat_row = None;
                m.stop_screenshare_pipelines_async(&rt);
                if let Some(cmd_tx) = m.webrtc_cmd_tx.take() {
                    let _ = cmd_tx.try_send(conflux_core::WebRtcMediaCommand::Close);
                }
                m.webrtc_outbound_tx = None;
                m.drain_media_pipelines_async(&rt);
                if let Some(h) = m.webrtc_rx_task.take() {
                    h.abort();
                }
                if let Some(h) = m.webrtc_speakers_task.take() {
                    h.abort();
                }
                if let Some(h) = m.rdp_task.take() {
                    h.abort();
                }
                crate::app::vbss::clear_vbss_state(&mut m, &rt, &ctx_close.vbss_gen);
                (m.popout_window.take(), m.presenter_window.take())
            };
            if let Some(pw) = pw_to_destroy {
                pw.destroy();
            }
            settings_win_close.set_hide_on_close(false);
            settings_win_close.destroy();
            save_room_win_close.set_hide_on_close(false);
            save_room_win_close.destroy();
            if let Some(w) = popout_to_close {
                w.set_child(None::<&gtk4::Widget>);
                w.destroy();
            }
            if let Ok(mut g) = av_neg_close.lock()
                && let Some(h) = g.take()
            {
                h.abort();
            }
            if let Ok(mut g) = ctx_close.av_act_task.lock()
                && let Some(h) = g.take()
            {
                h.abort();
            }
            if let Ok(mut g) = as_init_close.lock()
                && let Some(h) = g.take()
            {
                h.abort();
            }
            if let Ok(mut g) = sfb_close.lock() {
                *g = None;
            }
            let b = Arc::clone(&backend_slot);
            let p = Arc::clone(&parked_slot);
            let mt = Arc::clone(&main_task_close);
            let bt = Arc::clone(&br_task_close);
            let vt = Arc::clone(&vsr_task_close);
            let ni = Arc::clone(&nice_close);
            rt.block_on(async move {
                let _ = tokio::time::timeout(std::time::Duration::from_secs(2), async move {
                    if let Some(h) = mt.lock().await.take() {
                        h.abort();
                    }
                    if let Some(h) = bt.lock().await.take() {
                        h.abort();
                    }
                    if let Some(h) = vt.lock().await.take() {
                        h.abort();
                    }
                    let taken_nice = ni.lock().await.take();
                    if let Some(nice) = taken_nice {
                        let _ = tokio::task::spawn_blocking(move || drop(nice)).await;
                    }
                    if let Some(mut backend) = b.lock().await.take() {
                        let _ = backend.leave().await;
                    }
                    if let Some(mut main_b) = p.lock().await.take() {
                        let _ = main_b.leave().await;
                    }
                })
                .await;
            });
            glib::Propagation::Proceed
        });
    }
    {
        let backend_slot = Arc::clone(&active_backend);
        let parked_slot = Arc::clone(&parked_main_backend);
        let tx = ui_tx.clone();
        rt.spawn(async move {
            #[cfg(unix)]
            {
                let mut sigterm =
                    tokio::signal::unix::signal(tokio::signal::unix::SignalKind::terminate()).ok();
                tokio::select! {
                    _ = tokio::signal::ctrl_c() => {}
                    _ = async {
                        if let Some(ref mut s) = sigterm {
                            let _ = s.recv().await;
                        } else {
                            std::future::pending::<()>().await;
                        }
                    } => {}
                }
            }
            #[cfg(not(unix))]
            {
                let _ = tokio::signal::ctrl_c().await;
            }
            info!("Signal received (SIGINT/SIGTERM) — leaving meeting cleanly...");
            let _ = tokio::time::timeout(std::time::Duration::from_secs(2), async {
                if let Some(mut backend) = backend_slot.lock().await.take() {
                    let _ = backend.leave().await;
                }
                if let Some(mut main_b) = parked_slot.lock().await.take() {
                    let _ = main_b.leave().await;
                }
            })
            .await;
            let _ = tx.send(UiMsg::Quit).await;
        });
    }
}
