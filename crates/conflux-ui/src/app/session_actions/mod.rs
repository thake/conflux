pub(super) use crate::app::context::{AppContext, cleanup_failed_join_forwarder};
pub(super) use crate::config::{UserSettings, redact_url_secrets};
pub(super) use crate::i18n::tr;
pub(super) use crate::prejoin_view::{
    PassphraseMode, append_passcode_to_url, extract_url_e2ee_secret, normalize_meeting_url,
    refresh_recent_meetings_popover,
};
pub(super) use crate::presentation::clear_slide_pixbuf_cache;
pub(super) use crate::registry::default_registry;
pub(super) use crate::stage::rebuild_stage;
pub(super) use crate::state::UiMsg;
pub(super) use crate::theme::{DockStyle, set_dock_btn_state};
pub(super) use conflux_core::{ConferenceEvent, ConferenceState};
pub(super) use conflux_media::{AudioPipeline, VideoPipeline, VideoSource, WebRtcVideoSender};
pub(super) use gtk4::gdk;
pub(super) use gtk4::glib;
pub(super) use gtk4::prelude::*;
pub(super) use std::rc::Rc;
pub(super) use std::sync::Arc;
pub(super) use tracing::{error, info};

mod av_controls;
mod join;

pub(crate) fn wire_session_actions(ctx: &Rc<AppContext>) {
    join::wire_probe_and_join(ctx);
    av_controls::wire_av_controls(ctx);
    let active_backend = Arc::clone(&ctx.active_backend);
    let app = ctx.app.clone();
    let breakout_event_task = Arc::clone(&ctx.breakout_event_task);
    let native_media_slot = Arc::clone(&ctx.native_media_ctrl);
    let main_event_task = Arc::clone(&ctx.main_event_task);
    let media = Rc::clone(&ctx.media);
    let parked_main_backend = Arc::clone(&ctx.parked_main_backend);
    let presenter_dock_btn = ctx.meeting.presenter_dock_btn.clone();
    let rt = Arc::clone(&ctx.rt);
    let save_room_dialog = &ctx.save_room;
    let session_gen = Arc::clone(&ctx.session_gen);
    let settings_window = ctx.settings.window.clone();
    let share_btn = ctx.meeting.share_btn.clone();
    let status_pill = ctx.header.status_pill.clone();
    let ui_tx = ctx.ui_tx.clone();
    let window = ctx.window.clone();

    {
        let rt = Arc::clone(&rt);
        let tx = ui_tx.clone();
        let sc_gen_share = Arc::clone(&session_gen);
        let media = Rc::clone(&media);
        let native_share = Arc::clone(&native_media_slot);
        let share_btn_clone = share_btn.clone();
        let presenter_dock_share = presenter_dock_btn.clone();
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
                    let native_opt = native_share.lock().ok().and_then(|g| g.clone());
                    if let Some(native) = native_opt {
                        let share_audio =
                            m.settings.share_screen_audio && ctx_share.can_audio.get();
                        m.fake_screen_sharing = true;
                        drop(m);
                        if let Err(err) = native.start_fake_screenshare(rt.handle(), share_audio) {
                            media.borrow_mut().fake_screen_sharing = false;
                            let _ = tx.try_send(UiMsg::ActionErrorToast(format!(
                                "Screen share failed: {err}"
                            )));
                        }
                        return;
                    }
                    if active_backend_share
                        .try_read()
                        .ok()
                        .is_some_and(|g| g.is_some())
                    {
                        let _ = tx.try_send(UiMsg::ActionErrorToast(
                            "Screen sharing unavailable — media is not connected".into(),
                        ));
                        return;
                    }
                    // Synthetic offline UI test mode (no backend connected): flip local share UI
                    // state cleanly without opening an interactive Wayland portal dialog.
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
                    return;
                }
            }
            if native_share.lock().ok().is_none_or(|g| g.is_none())
                && (!matches!(active_backend_share.try_read(), Ok(g) if g.is_none())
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
                .and_then(|s| {
                    gtk4::prelude::WidgetExt::display(&ctx_share.window).monitor_at_surface(&s)
                })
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
        let native_close = Arc::clone(&native_media_slot);
        let backend_slot = Arc::clone(&active_backend);
        let parked_slot = Arc::clone(&parked_main_backend);
        let main_task_close = Arc::clone(&main_event_task);
        let br_task_close = Arc::clone(&breakout_event_task);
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
                if let Some(h) = m.native_media_task.take() {
                    h.abort();
                }
                if let Some(native) = m.native_media.take() {
                    native.shutdown(rt.handle());
                }
                if let Some(h) = m.webrtc_rx_task.take() {
                    h.abort();
                }
                if let Some(h) = m.webrtc_speakers_task.take() {
                    h.abort();
                }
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
            if let Ok(mut g) = native_close.lock()
                && let Some(native) = g.take()
            {
                native.shutdown(rt.handle());
            }
            let b = Arc::clone(&backend_slot);
            let p = Arc::clone(&parked_slot);
            let mt = Arc::clone(&main_task_close);
            let bt = Arc::clone(&br_task_close);
            rt.block_on(async move {
                let _ = tokio::time::timeout(std::time::Duration::from_secs(2), async move {
                    if let Some(h) = mt.lock().await.take() {
                        h.abort();
                    }
                    if let Some(h) = bt.lock().await.take() {
                        h.abort();
                    }
                    if let Some(mut backend) = b.write().await.take() {
                        let _ = backend.leave().await;
                    }
                    if let Some(mut main_b) = p.write().await.take() {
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
                if let Some(mut backend) = backend_slot.write().await.take() {
                    let _ = backend.leave().await;
                }
                if let Some(mut main_b) = parked_slot.write().await.take() {
                    let _ = main_b.leave().await;
                }
            })
            .await;
            let _ = tx.send(UiMsg::Quit).await;
        });
    }
}
