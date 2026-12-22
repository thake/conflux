#![allow(unused_imports)]
use super::context::{
    AppContext, can_commit_breakout_transition, cleanup_failed_join_forwarder, disarm_sfb_if_owner,
    format_shortcut_hint,
};
use crate::chat::{
    MAX_CHAT_ROWS, append_chat_row_capped, make_chat_bubble, make_participant_row,
    make_system_divider, sync_drawer_ui, update_typing_label,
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
    activate_av_bridges, default_registry, renegotiate_av_video, run_appsharing_session,
    start_av_negotiation,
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

pub(crate) fn wire_session_actions(ctx: &Rc<AppContext>) {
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
    let client = Arc::clone(&ctx.client);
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
    let sfb_active_gen = Arc::clone(&ctx.sfb_active_gen);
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
        let client = Arc::clone(&client);
        let rt = Arc::clone(&rt);
        let url_entry = url_entry.clone();
        let join_status_p = join_status.clone();
        let tx = ui_tx.clone();
        probe_btn.connect_clicked(move |_| {
            let raw_url = url_entry.text().to_string();
            if raw_url.trim().is_empty() {
                join_status_p.set_text("Please enter a meeting link first.");
                join_status_p.set_visible(true);
                url_entry.grab_focus();
                return;
            }
            let url = normalize_meeting_url(&raw_url);
            let client = Arc::clone(&client);
            let tx = tx.clone();
            rt.spawn(async move {
                let registry = default_registry();
                let detected_provider = registry.detect(&url);
                if let Some(provider) = detected_provider
                    && provider.protocol_id() != "sfb"
                {
                    let res = match provider.create_backend() {
                        Ok(backend) => backend
                            .probe(&url)
                            .await
                            .map(|r| r.summary)
                            .map_err(|e| e.to_string()),
                        Err(e) => Err(e.to_string()),
                    };
                    let _ = tx.send(UiMsg::ProbeResult(res)).await;
                    return;
                }
                if detected_provider.is_none() {
                    let _ = tx
                        .send(UiMsg::ProbeResult(Err(
                            "Unsupported meeting link. Open Settings → Meeting Links to see supported URL formats."
                                .into(),
                        )))
                        .await;
                    return;
                }
                let guard = client.lock().await;
                let res = guard.probe(&url).await.map(|report| {
                    let info = &report.launcher;
                    let parsed = &report.meeting_url;
                    let oauth = report
                        .oauth_challenge
                        .as_ref()
                        .map(|o| format!(" | OAuth={}", o.grant_type))
                        .unwrap_or_default();
                    format!(
                        "Server: {} ({}) | valid={} | LWA={} | organizer={}{oauth}",
                        info.server_fqdn.as_deref().unwrap_or("unknown"),
                        info.server_build.as_deref().unwrap_or("unknown"),
                        info.valid_meeting,
                        info.is_lwa_enabled,
                        parsed.organizer
                    )
                });
                let _ = tx
                    .send(UiMsg::ProbeResult(res.map_err(|e| e.to_string())))
                    .await;
            });
        });
    }

    {
        let client = Arc::clone(&client);
        let backend_slot = Arc::clone(&active_backend);
        let main_task_join = Arc::clone(&main_event_task);
        let in_br_join = Arc::clone(&in_breakout_mode);
        let breakouts_slot = Arc::clone(&active_breakouts);
        let polls_slot = Arc::clone(&active_polls);
        let av_neg_join = Arc::clone(&av_neg_task);
        let as_init_join = Arc::clone(&as_init_task);
        let pending_leave_join = Arc::clone(&pending_leave_task);
        let session_gen_join = Arc::clone(&session_gen);
        let sfb_gen_join = Arc::clone(&sfb_active_gen);
        let rt = Arc::clone(&rt);
        let url_entry = url_entry.clone();
        let recent_box_j = recent_box.clone();
        let recent_btn_j = recent_btn.clone();
        let recent_pop_j = recent_popover.clone();
        let name_entry = name_entry.clone();
        let join_status_j = join_status.clone();
        let e2ee_entry_j = e2ee_entry.clone();
        let passphrase_mode_j = Rc::clone(&active_passphrase_mode);
        let prejoin_mic_test_j = prejoin_mic_test_btn.clone();
        let prejoin_mic_bar_j = prejoin_mic_bar.clone();
        let test_mic_btn_j = test_mic_btn.clone();
        let mic_level_bar_j = mic_level_bar.clone();
        let test_vid_btn_j = test_video_btn.clone();
        let test_vid_prev_j = test_video_preview.clone();
        let join_in_flight_j = Rc::clone(&join_in_flight);
        let join_btn_self = join_btn.clone();
        let ctx_rb = Rc::clone(ctx);
        let media_join = Rc::clone(&media);
        let tx = ui_tx.clone();
        join_btn.connect_clicked(move |_| {
            if join_in_flight_j.get() {
                return;
            }
            let raw_url = normalize_meeting_url(&url_entry.text());
            if raw_url.is_empty() {
                join_status_j.set_text("Please enter a meeting link first.");
                join_status_j.set_visible(true);
                url_entry.grab_focus();
                return;
            }
            if raw_url != url_entry.text().as_str() {
                url_entry.set_text(&raw_url);
            }
            let entered_secret = e2ee_entry_j.text();
            let effective_secret = if !entered_secret.trim().is_empty() {
                entered_secret.to_string()
            } else if passphrase_mode_j.get() == PassphraseMode::E2ee {
                extract_url_e2ee_secret(&raw_url).unwrap_or_default()
            } else {
                String::new()
            };
            if passphrase_mode_j.get() == PassphraseMode::E2ee && effective_secret.trim().is_empty()
            {
                join_status_j.set_text("This link requires an E2EE passphrase before joining.");
                join_status_j.set_visible(true);
                e2ee_entry_j.grab_focus();
                return;
            }
            join_in_flight_j.set(true);
            join_btn_self.set_sensitive(false);
            join_btn_self.set_label(&tr("app.status.joining"));
            join_status_j.set_text(&tr("app.status.joining"));
            join_status_j.set_visible(true);
            let my_gen = session_gen_join.fetch_add(1, std::sync::atomic::Ordering::SeqCst) + 1;
            let raw_name = name_entry.text().to_string();
            let name = if raw_name.trim().is_empty() {
                UserSettings::default().display_name
            } else {
                raw_name.trim().to_string()
            };
            let (url, e2ee_opt) = if passphrase_mode_j.get() == PassphraseMode::Passcode
                && !effective_secret.trim().is_empty()
            {
                (append_passcode_to_url(&raw_url, &effective_secret), None)
            } else if !effective_secret.trim().is_empty() {
                (raw_url.clone(), Some(effective_secret))
            } else {
                (raw_url.clone(), None)
            };
            conflux_media::set_global_e2ee_passphrase(e2ee_opt);
            prejoin_mic_test_j.set_label(&tr("prejoin.mic_test"));
            prejoin_mic_bar_j.set_fraction(0.0);
            test_mic_btn_j.set_label(&tr("settings.test_mic"));
            mic_level_bar_j.set_fraction(0.0);
            test_vid_prev_j.set_paintable(None::<&gdk::Paintable>);
            test_vid_prev_j.set_visible(false);
            test_vid_btn_j.set_label(&tr("settings.test_video"));
            let safe_url = redact_url_secrets(&url);
            info!(url = %safe_url, %name, "Join button clicked");
            let updated_recent = {
                let mut m = media_join.borrow_mut();
                m.local_display_name = name.clone();
                m.prejoin_video = None;
                m.settings_test_video = None;
                m.mic_monitor = None;
                m.webrtc_media_started = false;
                m.webrtc_media_pending = false;
                m.is_reconnecting = false;
                m.last_disconnect_error = None;
                m.e2ee_mismatch_warned = false;
                m.settings.record_host_display_name(&url, &name);
                m.settings.record_recent_meeting(&url);
                if m.persist_settings {
                    m.settings.save();
                }
                Some(m.settings.recent_meetings.clone())
            };
            if let Some(meetings) = updated_recent {
                refresh_recent_meetings_popover(
                    &recent_box_j,
                    &recent_btn_j,
                    &recent_pop_j,
                    &url_entry,
                    &meetings,
                );
            }
            ctx_rb.rebuild_rooms();
            let client = Arc::clone(&client);
            let backend_slot = Arc::clone(&backend_slot);
            let main_task_slot = Arc::clone(&main_task_join);
            let in_br_flag = Arc::clone(&in_br_join);
            let breakouts_slot = Arc::clone(&breakouts_slot);
            let polls_slot = Arc::clone(&polls_slot);
            let av_neg_slot = Arc::clone(&av_neg_join);
            let as_init_slot = Arc::clone(&as_init_join);
            let pending_leave_slot = Arc::clone(&pending_leave_join);
            let gen_join_ref = Arc::clone(&session_gen_join);
            let sfb_gen_ref = Arc::clone(&sfb_gen_join);
            sfb_gen_ref.store(0, std::sync::atomic::Ordering::SeqCst);
            let tx = tx.clone();
            rt.spawn(async move {
                // Serialize any in-flight leave() before starting a new join() so Leave never races & kills Meeting #2!
                if let Ok(mut g) = av_neg_slot.lock()
                    && let Some(h) = g.take()
                {
                    h.abort();
                }
                if let Ok(mut g) = as_init_slot.lock()
                    && let Some(h) = g.take()
                {
                    h.abort();
                }
                let pending_leave = pending_leave_slot.lock().ok().and_then(|mut g| g.take());
                if let Some(leave_h) = pending_leave {
                    let _ = leave_h.await;
                }
                if gen_join_ref.load(std::sync::atomic::Ordering::SeqCst) != my_gen {
                    return;
                }
                in_br_flag.store(false, std::sync::atomic::Ordering::SeqCst);
                if let Some(prev) = main_task_slot.lock().await.take() {
                    prev.abort();
                }
                if let Some(mut prev_b) = backend_slot.lock().await.take() {
                    let _ = prev_b.leave().await;
                }
                if gen_join_ref.load(std::sync::atomic::Ordering::SeqCst) != my_gen {
                    return;
                }
                let registry = default_registry();
                let detected_provider = registry.detect(&url);
                if let Some(provider) = detected_provider
                    && provider.protocol_id() != "sfb"
                {
                    let safe_url = redact_url_secrets(&url);
                    info!(protocol = provider.protocol_id(), url = %safe_url, "Joining via detected conference backend");
                    match provider.create_backend() {
                        Ok(mut backend) => {
                            let caps = backend.capabilities();
                            let _ = tx
                                .send(UiMsg::SessionScoped {
                                    session_gen: my_gen,
                                    msg: Box::new(UiMsg::CapabilitiesUpdated(caps)),
                                })
                                .await;
                            let _ = tx
                                .send(UiMsg::SessionScoped {
                                    session_gen: my_gen,
                                    msg: Box::new(UiMsg::ProtocolBadge(
                                        provider.display_name().to_string(),
                                    )),
                                })
                                .await;
                            let mut rx = backend.subscribe();
                            let tx_ev = tx.clone();
                            let in_br_ev = Arc::clone(&in_br_flag);
                            let gen_fwd = Arc::clone(&gen_join_ref);
                            let fwd_handle = tokio::spawn(async move {
                                loop {
                                    let ev = match rx.recv().await {
                                        Ok(ev) => ev,
                                        Err(tokio::sync::broadcast::error::RecvError::Lagged(skipped)) => {
                                            tracing::warn!(skipped, "Conference backend event forwarder lagged");
                                            continue;
                                        }
                                        Err(tokio::sync::broadcast::error::RecvError::Closed) => break,
                                    };
                                    if gen_fwd.load(std::sync::atomic::Ordering::SeqCst) != my_gen {
                                        break;
                                    }
                                    if in_br_ev.load(std::sync::atomic::Ordering::SeqCst) {
                                        match ev {
                                            ConferenceEvent::BreakoutRoomsUpdated(rooms) => {
                                                let empty = rooms.is_empty();
                                                if tx_ev
                                                    .send(UiMsg::SessionScoped {
                                                        session_gen: my_gen,
                                                        msg: Box::new(UiMsg::Conference(
                                                            ConferenceEvent::BreakoutRoomsUpdated(
                                                                rooms,
                                                            ),
                                                        )),
                                                    })
                                                    .await
                                                    .is_err()
                                                {
                                                    break;
                                                }
                                                if empty {
                                                    let _ = tx_ev
                                                        .send(UiMsg::SessionScoped {
                                                            session_gen: my_gen,
                                                            msg: Box::new(UiMsg::ReturnToMainRoom),
                                                        })
                                                        .await;
                                                }
                                            }
                                            ConferenceEvent::BreakoutRoomLeft => {
                                                let _ = tx_ev
                                                    .send(UiMsg::SessionScoped {
                                                        session_gen: my_gen,
                                                        msg: Box::new(UiMsg::ReturnToMainRoom),
                                                    })
                                                    .await;
                                            }
                                            _ => {}
                                        }
                                        continue;
                                    }
                                    if tx_ev
                                        .send(UiMsg::SessionScoped {
                                            session_gen: my_gen,
                                            msg: Box::new(UiMsg::Conference(ev)),
                                        })
                                        .await
                                        .is_err()
                                    {
                                        break;
                                    }
                                }
                            });
                            let fwd_abort = fwd_handle.abort_handle();
                            if let Some(prev) = main_task_slot.lock().await.replace(fwd_handle) {
                                prev.abort();
                            }
                            if let Err(e) = backend.join(&url, &name).await {
                                cleanup_failed_join_forwarder(
                                    &fwd_abort,
                                    &main_task_slot,
                                    &gen_join_ref,
                                    my_gen,
                                )
                                .await;
                                if gen_join_ref.load(std::sync::atomic::Ordering::SeqCst) == my_gen
                                {
                                    error!(error = %e, "Conference backend join failed");
                                    let _ = tx
                                        .send(UiMsg::SessionScoped {
                                            session_gen: my_gen,
                                            msg: Box::new(UiMsg::JoinError(e.to_string())),
                                        })
                                        .await;
                                }
                                return;
                            }
                            if gen_join_ref.load(std::sync::atomic::Ordering::SeqCst) != my_gen {
                                let _ = backend.leave().await;
                                return;
                            }
                            *breakouts_slot.lock().await = backend.breakouts();
                            *polls_slot.lock().await = backend.polls();
                            *backend_slot.lock().await = Some(backend);
                        }
                        Err(e) => {
                            if gen_join_ref.load(std::sync::atomic::Ordering::SeqCst) == my_gen {
                                error!(error = %e, "Conference backend creation failed");
                                let _ = tx
                                    .send(UiMsg::SessionScoped {
                                        session_gen: my_gen,
                                        msg: Box::new(UiMsg::JoinError(e.to_string())),
                                    })
                                    .await;
                            }
                        }
                    }
                    return;
                }
                if detected_provider.is_none() {
                    let _ = tx
                        .send(UiMsg::SessionScoped {
                            session_gen: my_gen,
                            msg: Box::new(UiMsg::JoinError(
                                "Unsupported meeting link. Open Settings → Meeting Links (or click '?' beside Meeting Link) to see supported URL formats."
                                    .into(),
                            )),
                        })
                        .await;
                    return;
                }
                *backend_slot.lock().await = None;
                *breakouts_slot.lock().await = None;
                *polls_slot.lock().await = None;
                let _ = tx
                    .send(UiMsg::SessionScoped {
                        session_gen: my_gen,
                        msg: Box::new(UiMsg::ProtocolBadge("SfB 2019 · SRTP".to_string())),
                    })
                    .await;
                let _ = tx
                    .send(UiMsg::SessionScoped {
                        session_gen: my_gen,
                        msg: Box::new(UiMsg::CapabilitiesUpdated(
                            conflux_core::sfb_backend::sfb_capabilities(),
                        )),
                    })
                    .await;
                let mut guard = client.lock().await;
                if gen_join_ref.load(std::sync::atomic::Ordering::SeqCst) != my_gen {
                    return;
                }
                sfb_gen_ref.store(my_gen, std::sync::atomic::Ordering::SeqCst);
                match guard.join(&url, &name).await {
                    Ok(_) => {
                        if gen_join_ref.load(std::sync::atomic::Ordering::SeqCst) != my_gen {
                            disarm_sfb_if_owner(&sfb_gen_ref, my_gen);
                            let _ = guard.leave().await;
                        }
                    }
                    Err(e) => {
                        disarm_sfb_if_owner(&sfb_gen_ref, my_gen);
                        if gen_join_ref.load(std::sync::atomic::Ordering::SeqCst) == my_gen {
                            let _ = tx
                                .send(UiMsg::SessionScoped {
                                    session_gen: my_gen,
                                    msg: Box::new(UiMsg::JoinError(e.to_string())),
                                })
                                .await;
                        }
                    }
                }
            });
        });
    }

    {
        let media = Rc::clone(&media);
        let mic_btn_clone = mic_btn.clone();
        let active_backend_mic = Arc::clone(&active_backend);
        let tx_mic_err = ui_tx.clone();
        mic_btn.connect_clicked(move |_| {
            let mut m = media.borrow_mut();
            m.ptt_active = false;
            if let Some(wmic) = m.webrtc_mic.as_ref() {
                let next = !wmic.is_muted();
                wmic.set_muted(next);
                m.webrtc_mic_wanted_muted = next;
                m.sync_webrtc_server_mic_mute();
                set_dock_btn_state(
                    &mic_btn_clone,
                    if next {
                        "microphone-disabled-symbolic"
                    } else {
                        "audio-input-microphone-symbolic"
                    },
                    if next { "Muted" } else { "Mic" },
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
            if active_backend_mic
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
                set_dock_btn_state(
                    &mic_btn_clone,
                    if next {
                        "microphone-disabled-symbolic"
                    } else {
                        "audio-input-microphone-symbolic"
                    },
                    if next { "Muted" } else { "Mic" },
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
                set_dock_btn_state(
                    &mic_btn_clone,
                    if next {
                        "microphone-disabled-symbolic"
                    } else {
                        "audio-input-microphone-symbolic"
                    },
                    if next { "Muted" } else { "Mic" },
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
        let client = Arc::clone(&client);
        let nice_ice = Arc::clone(&nice_ice);
        let rt = Arc::clone(&rt);
        let video_picture = video_picture.clone();
        let local_preview_picture = local_preview_picture.clone();
        let local_preview_frame = local_preview_frame.clone();
        let cam_btn_clone = cam_btn.clone();
        let active_backend_cam = Arc::clone(&active_backend);
        let tx_cam_err = ui_tx.clone();
        cam_btn.connect_clicked(move |_| {
            let mut m = media.borrow_mut();
            if m.webrtc_video_tx.is_some() {
                m.webrtc_video_tx = None;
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
                    "Camera",
                    DockStyle::Danger,
                );
                if let Some(ref pw) = m.presenter_window {
                    pw.sync_control_states(&m);
                }
                return;
            }
            if let Some(outbound_tx) = m.webrtc_outbound_tx.clone() {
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
                            let paintable = sink.property::<gdk::Paintable>("paintable");
                            local_preview_picture.set_paintable(Some(&paintable));
                            local_preview_frame.set_visible(!m.hide_self_view);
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
                            "Camera",
                            DockStyle::Normal,
                        );
                        if let Some(ref pw) = m.presenter_window {
                            pw.sync_control_states(&m);
                        }
                        return;
                    }
                    Err(e) => {
                        error!(error = %e, "Failed to start WebRTC/LiveKit webcam sender");
                        return;
                    }
                }
            }
            if m.webrtc_media_started {
                m.prejoin_cam_wanted = true;
                info!("WebRTC media bridge still connecting; queued webcam activation");
                return;
            }
            if active_backend_cam.try_lock().ok().is_some_and(|g| g.is_some()) {
                let _ = tx_cam_err.try_send(UiMsg::ActionErrorToast(
                    "Camera unavailable — video media is not connected".into(),
                ));
                return;
            }
            if m.srtp_video_tx.is_some() || m.video.is_some() {
                m.srtp_video_tx = None;
                m.video = None;
                local_preview_picture.set_paintable(None::<&gdk::Paintable>);
                local_preview_frame.set_visible(false);
                if m.srtp_video_rx.is_none() {
                    video_picture.set_paintable(None::<&gdk::Paintable>);
                }
                                set_dock_btn_state(
                                    &cam_btn_clone,
                                    "camera-disabled-symbolic",
                                    "Camera",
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
                    let client = Arc::clone(&client);
                    let nice_ice = Arc::clone(&nice_ice);
                    rt.spawn(async move {
                        let guard = nice_ice.lock().await;
                        if let Some(n) = guard.as_ref()
                            && let Err(e) =
                                renegotiate_av_video(&client, n, &ak, Some(&vk), ver, true).await
                            {
                                error!(error = %e, "Camera-off UCWA renegotiation failed");
                            }
                    });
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
                match SrtpVideoSender::new_webcam_with_device_and_effect(
                    &vcfg,
                    m.video_payload_type,
                    true,
                    m.selected_camera.as_deref(),
                    Some(Arc::clone(&m.background_effect)),
                ) {
                    Ok(tx) => {
                        if let Some(sink) = tx.preview_sink_element() {
                            let paintable = sink.property::<gdk::Paintable>("paintable");
                            local_preview_picture.set_paintable(Some(&paintable));
                            local_preview_frame.set_visible(!m.hide_self_view);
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
                                "Camera",
                                DockStyle::Normal,
                            );
                            if let Some(ref pw) = m.presenter_window {
                                pw.sync_control_states(&m);
                            }
                            if m.sdp_version > 1 {
                                m.sdp_version += 1;
                                let ver = m.sdp_version;
                                let ak = m.local_srtp_key.to_sdp_inline_base64();
                                let vk = m.local_video_srtp_key.to_sdp_inline_base64();
                                let client = Arc::clone(&client);
                                let nice_ice = Arc::clone(&nice_ice);
                                rt.spawn(async move {
                                    let guard = nice_ice.lock().await;
                                    if let Some(n) = guard.as_ref()
                                        && let Err(e) = renegotiate_av_video(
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
                    let paintable = vp.sink_element().property::<gdk::Paintable>("paintable");
                    local_preview_picture.set_paintable(Some(&paintable));
                    if let Err(e) = vp.start() {
                        error!(error = %e, "Failed to start webcam");
                        local_preview_picture.set_paintable(None::<&gdk::Paintable>);
                        local_preview_frame.set_visible(false);
                    } else {
                        local_preview_frame.set_visible(!m.hide_self_view);
                        m.video = Some(vp);
                        set_dock_btn_state(
                            &cam_btn_clone,
                            "camera-web-symbolic",
                            "Camera",
                            DockStyle::Normal,
                        );
                    }
                }
                Err(e) => error!(error = %e, "Failed to initialize webcam pipeline"),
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
                set_dock_btn_state(
                    &speaker_btn_clone,
                    if next {
                        "audio-volume-muted-symbolic"
                    } else {
                        "audio-volume-high-symbolic"
                    },
                    if next { "Muted" } else { "Audio" },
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
                set_dock_btn_state(
                    &speaker_btn_clone,
                    if next {
                        "audio-volume-muted-symbolic"
                    } else {
                        "audio-volume-high-symbolic"
                    },
                    if next { "Muted" } else { "Audio" },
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
                    let paintable = vp.sink_element().property::<gdk::Paintable>("paintable");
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

    {
        let rt = Arc::clone(&rt);
        let tx = ui_tx.clone();
        let sc_gen_share = Arc::clone(&session_gen);
        let media = Rc::clone(&media);
        let client = Arc::clone(&client);
        let offer_slot = Arc::clone(&app_sharing_offer);
        let share_btn_clone = share_btn.clone();
        let presenter_dock_share = presenter_dock_btn.clone();
        let sharer_rx_share = Arc::clone(&sharer_frame_rx);
        let status_pill_share = status_pill.clone();
        let active_backend_share = Arc::clone(&active_backend);
        share_btn.connect_clicked(move |_| {
            {
                let mut m = media.borrow_mut();
                if m.screencast.is_some()
                    || m.screen_capture.is_some()
                    || m.webrtc_screen_tx.is_some()
                    || m.fake_screen_sharing
                {
                    if let Some(h) = m.rdp_task.take() {
                        h.abort();
                    }
                    let was_webrtc = m.webrtc_cmd_tx.is_some();
                    m.stop_screen_audio();
                    if was_webrtc {
                        m.webrtc_screen_tx = None;
                        if let Some(ref cmd_tx) = m.webrtc_cmd_tx {
                            let _ = cmd_tx.try_send(
                                conflux_core::WebRtcMediaCommand::SetScreenShareActive {
                                    active: false,
                                    width: 0,
                                    height: 0,
                                    has_audio: false,
                                },
                            );
                        }
                    }
                    m.screen_capture = None;
                    m.screencast = None;
                    m.fake_screen_sharing = false;
                    if !m.stage_is_whiteboard {
                        m.rdp_active = false;
                    }
                    let pw_to_hide = m.presenter_window.clone();
                    drop(m);
                    if let Some(pw) = pw_to_hide {
                        pw.hide();
                    }
                    presenter_dock_share.set_visible(false);
                    set_dock_btn_state(
                        &share_btn_clone,
                        "screen-shared-symbolic",
                        "Share",
                        DockStyle::Normal,
                    );
                    status_pill_share.set_tooltip_text(Some("Connected to meeting"));
                    if was_webrtc {
                        return;
                    }
                    let client = Arc::clone(&client);
                    let offer_slot = Arc::clone(&offer_slot);
                    rt.spawn(async move {
                        *offer_slot.lock().await = None;
                        if let Err(e) = client.lock().await.stop_application_sharing().await {
                            error!(error = %e, "Stop RDP screen sharing failed");
                        }
                    });
                    return;
                }
                // Headless/synthetic test mode (`CONFLUX_FAKE_MEDIA=1`): drive the exact same
                // WebRTC or SfB screen-share pipeline with a test pattern instead of opening
                // an interactive Wayland xdg-desktop-portal picker, while keeping webcam active!
                if std::env::var("CONFLUX_FAKE_MEDIA").is_ok() {
                    if let Some(outbound_tx) = m.webrtc_outbound_tx.clone() {
                        if let Ok(vtx) = WebRtcVideoSender::start_with_codec(
                            VideoSource::TestPattern,
                            outbound_tx,
                            conflux_media::webrtc::WebRtcMediaKind::ScreenVideo,
                            m.webrtc_video_codec,
                            None,
                            None,
                            1280,
                            720,
                            15,
                        ) {
                            if let Some(kf) = m
                                .webrtc_screen_keyframe_flag
                                .as_ref()
                                .or(m.webrtc_keyframe_flag.as_ref())
                            {
                                vtx.set_keyframe_flag(Arc::clone(kf));
                            }
                            if let Some(ref q) = m.webrtc_quality {
                                vtx.set_quality_controller(Arc::clone(q));
                            }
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
                                "Stop Share",
                                DockStyle::Active,
                            );
                            status_pill_share
                                .set_tooltip_text(Some("Sharing screen over WebRTC (1280x720)"));
                            drop(m);
                            crate::presenter_window::show_presenter_window_deferred(&media, false);
                        }
                        return;
                    }
                    if active_backend_share
                        .try_lock()
                        .ok()
                        .is_some_and(|g| g.is_some())
                    {
                        let _ = tx.try_send(UiMsg::ActionErrorToast(
                            "Screen sharing unavailable — media is not connected".into(),
                        ));
                        return;
                    }
                    // SfB 2019 synthetic outbound screen share alongside active SRTP webcam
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
                            "Stop Share",
                            DockStyle::Active,
                        );
                        status_pill_share.set_tooltip_text(Some("Sharing screen (640x360)"));
                        drop(m);
                        crate::presenter_window::show_presenter_window_deferred(&media, false);
                        let c = Arc::clone(&client);
                        let offer_slot = Arc::clone(&offer_slot);
                        let rx_slot = Arc::clone(&sharer_rx_share);
                        rt.spawn(async move {
                            *rx_slot.lock().await = Some((frame_rx, 640, 360));
                            if let Ok(offer) = c
                                .lock()
                                .await
                                .start_application_sharing_with_role(AppSharingRole::Sharer)
                                .await
                            {
                                *offer_slot.lock().await = Some(offer);
                            }
                        });
                        return;
                    }
                }
            }
            if active_backend_share
                .try_lock()
                .ok()
                .is_some_and(|g| g.is_some())
                && media.borrow().webrtc_outbound_tx.is_none()
            {
                let _ = tx.try_send(UiMsg::ActionErrorToast(
                    "Screen sharing unavailable — media is not connected".into(),
                ));
                return;
            }
            let tx = tx.clone();
            let sc_session_gen = sc_gen_share.load(std::sync::atomic::Ordering::SeqCst);
            rt.spawn(async move {
                let res = request_wayland_screencast()
                    .await
                    .map_err(|e| e.to_string());
                let _ = tx
                    .send(UiMsg::SessionScoped {
                        session_gen: sc_session_gen,
                        msg: Box::new(UiMsg::ScreenCastReady(res)),
                    })
                    .await;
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
        let client = Arc::clone(&client);
        let backend_slot = Arc::clone(&active_backend);
        let parked_slot = Arc::clone(&parked_main_backend);
        let main_task_close = Arc::clone(&main_event_task);
        let br_task_close = Arc::clone(&breakout_event_task);
        let vsr_task_close = Arc::clone(&vsr_task);
        let av_neg_close = Arc::clone(&av_neg_task);
        let as_init_close = Arc::clone(&as_init_task);
        let nice_close = Arc::clone(&nice_ice);
        let settings_win_close = settings_window.clone();
        let save_room_win_close = save_room_dialog.window.clone();
        let ui_tx_close = ui_tx.clone();
        let app_close = app.clone();
        let rt = Arc::clone(&rt);
        let media = Rc::clone(&media);
        window.connect_close_request(move |_| {
            // Closing `ui_tx` immediately terminates the `glib::spawn_future_local` event loop
            // so `window`, `stack`, `media`, and all GLib timers drop cleanly on window close.
            ui_tx_close.close();
            conflux_media::set_global_e2ee_passphrase(None);
            clear_slide_pixbuf_cache();
            let (popout_to_close, pw_to_destroy) = {
                let mut m = media.borrow_mut();
                m.release_call_inhibit(&app_close);
                m.audio = None;
                m.srtp_audio = None;
                m.srtp_video_tx = None;
                m.srtp_video_rx = None;
                m.remote_tiles.clear();
                m.breakout_timers.clear();
                m.video = None;
                m.prejoin_video = None;
                m.mic_monitor = None;
                m.screencast = None;
                m.screen_capture = None;
                if let Some(cmd_tx) = m.webrtc_cmd_tx.take() {
                    let _ = cmd_tx.try_send(conflux_core::WebRtcMediaCommand::Close);
                }
                m.webrtc_outbound_tx = None;
                m.webrtc_mic = None;
                m.webrtc_video_tx = None;
                m.webrtc_screen_tx = None;
                m.stop_screen_audio();
                if let Some(h) = m.webrtc_rx_task.take() {
                    h.abort();
                }
                if let Some(h) = m.webrtc_speakers_task.take() {
                    h.abort();
                }
                if let Some(h) = m.rdp_task.take() {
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
            if let Ok(mut g) = av_neg_close.lock()
                && let Some(h) = g.take()
            {
                h.abort();
            }
            if let Ok(mut g) = as_init_close.lock()
                && let Some(h) = g.take()
            {
                h.abort();
            }
            let c = Arc::clone(&client);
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
                    *ni.lock().await = None;
                    if let Some(mut backend) = b.lock().await.take() {
                        let _ = backend.leave().await;
                    }
                    if let Some(mut main_b) = p.lock().await.take() {
                        let _ = main_b.leave().await;
                    }
                    let _ = c.lock().await.leave().await;
                })
                .await;
            });
            glib::Propagation::Proceed
        });
    }
    {
        let client = Arc::clone(&client);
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
                let _ = client.lock().await.leave().await;
            })
            .await;
            let _ = tx.send(UiMsg::Quit).await;
        });
    }
}
