#![allow(unused_imports)]
use super::context::{
    AppContext, can_commit_breakout_transition, cleanup_failed_join_forwarder, format_shortcut_hint,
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
    BreakoutTimerEntry, LayoutMode, RemoteTileData, UiMsg, format_breakout_countdown,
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
use std::collections::HashMap;
use std::rc::Rc;
use std::sync::Arc;
use tracing::{error, info};

pub(crate) fn handle_media_msg(ctx: &Rc<AppContext>, msg: UiMsg) {
    let active_backend_for_loop = Arc::clone(&ctx.active_backend);
    let as_offer_for_media = Arc::clone(&ctx.app_sharing_offer);
    let cam_btn_for_media = ctx.meeting.cam_btn.clone();
    let e2ee_badge_for_loop = ctx.header.e2ee_badge.clone();
    let gallery_btn_for_loop = ctx.header.gallery_mode_btn.clone();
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

    match msg {
        UiMsg::GalleryStreamAdded(stream) => {
            if stack.visible_child_name().as_deref() != Some("meeting") {
                return;
            }
            let added = {
                let mut m = media.borrow_mut();
                if m.remote_tiles.iter().any(|t| t.ssrc == stream.ssrc) {
                    false
                } else {
                    let tile_idx = m.remote_tiles.len() + 1;
                    let label = slot_labels_for_media
                        .try_lock()
                        .ok()
                        .and_then(|g| g.get(&stream.ssrc).cloned())
                        .or_else(|| {
                            msis_for_media
                                .try_lock()
                                .ok()
                                .and_then(|g| g.get(&stream.ssrc).cloned())
                        })
                        .unwrap_or_else(|| format!("Participant {tile_idx}"));
                    let paintable = stream.sink.property::<gdk::Paintable>("paintable");
                    m.remote_tiles.push(RemoteTileData {
                        ssrc: stream.ssrc,
                        mid: None,
                        label: label.clone(),
                        paintable,
                    });
                    info!(ssrc = stream.ssrc, %label, tiles = m.remote_tiles.len(), "Added remote video tile to Gallery View");
                    true
                }
            };
            if added {
                rebuild_stage(
                    &stage_container,
                    &video_picture,
                    &local_preview_for_loop,
                    &media,
                    &layout_btn_for_loop,
                );
            }
        }
        UiMsg::GalleryStreamLabeledAdded { stream, mid, label } => {
            if stack.visible_child_name().as_deref() != Some("meeting") {
                return;
            }
            let added = {
                let mut m = media.borrow_mut();
                if m.remote_tiles.iter().any(|t| t.ssrc == stream.ssrc) {
                    false
                } else {
                    let paintable = stream.sink.property::<gdk::Paintable>("paintable");
                    m.remote_tiles.push(RemoteTileData {
                        ssrc: stream.ssrc,
                        mid,
                        label: label.clone(),
                        paintable,
                    });
                    info!(ssrc = stream.ssrc, %label, tiles = m.remote_tiles.len(), "Added labeled remote WebRTC video tile");
                    true
                }
            };
            if added {
                rebuild_stage(
                    &stage_container,
                    &video_picture,
                    &local_preview_for_loop,
                    &media,
                    &layout_btn_for_loop,
                );
            }
        }
        UiMsg::GalleryStreamRemoved(ssrc) => {
            let removed = {
                let mut m = media.borrow_mut();
                let before = m.remote_tiles.len();
                m.remote_tiles.retain(|t| t.ssrc != ssrc);
                m.pinned_ssrcs.retain(|&s| s != ssrc);
                m.remote_tiles.len() != before
            };
            if removed {
                info!(ssrc, "Removed ended remote WebRTC video tile");
                rebuild_stage(
                    &stage_container,
                    &video_picture,
                    &local_preview_for_loop,
                    &media,
                    &layout_btn_for_loop,
                );
            }
        }
        UiMsg::WebRtcMediaReady {
            start_gen,
            mut bridge,
        } => {
            let cur_gen = webrtc_start_gen_for_loop.load(std::sync::atomic::Ordering::SeqCst);
            let cur_page = stack.visible_child_name();
            if start_gen != cur_gen || cur_page.as_deref() != Some("meeting") {
                let _ = bridge
                    .cmd_tx
                    .try_send(conflux_core::WebRtcMediaCommand::Close);
                if start_gen == cur_gen {
                    let mut m = media.borrow_mut();
                    m.webrtc_media_started = false;
                    if cur_page.as_deref() == Some("lobby") {
                        m.webrtc_media_pending = true;
                    }
                }
                return;
            }
            let (join_muted, cam_wanted, mic_dev, spk_dev, audio_dsp_handle, echo_probe) = {
                let mut m = media.borrow_mut();
                let cam = m.prejoin_cam_wanted;
                m.prejoin_cam_wanted = false;
                m.webrtc_media_started = true;
                let probe_name = format!(
                    "conflux-webrtc-echo-probe-{}",
                    std::time::SystemTime::now()
                        .duration_since(std::time::UNIX_EPOCH)
                        .map(|d| d.subsec_nanos())
                        .unwrap_or(1)
                );
                m.webrtc_echo_probe = Some(probe_name.clone());
                (
                    m.prejoin_join_muted,
                    cam,
                    m.selected_mic.clone(),
                    m.selected_speaker.clone(),
                    Arc::clone(&m.audio_dsp),
                    probe_name,
                )
            };
            // Spawn background inbound pump FIRST so `webrtcechoprobe` registers before
            // `webrtcdsp` looks it up on the WebRTC mic pipeline!
            let tx_gal = tx_for_media.clone();
            let speaker_muted_flag = Arc::clone(&media.borrow().webrtc_speaker_muted);
            let audio_rx_counter = Arc::clone(&media.borrow().webrtc_audio_rx_packets);
            audio_rx_counter.store(0, std::sync::atomic::Ordering::Relaxed);
            speaker_muted_flag.store(false, std::sync::atomic::Ordering::Relaxed);
            let (spk_dev_tx, mut spk_dev_rx) =
                tokio::sync::watch::channel::<Option<String>>(spk_dev.clone());
            let echo_probe_rx = echo_probe.clone();
            let initial_audio_player = WebRtcAudioPlayer::start_with_mute_and_probe(
                spk_dev.as_deref(),
                Arc::clone(&speaker_muted_flag),
                Some(&echo_probe_rx),
            )
            .ok();
            let effective_mic_muted = match WebRtcMicSender::start_with_dsp(
                bridge.outbound_tx.clone(),
                mic_dev.as_deref(),
                join_muted,
                audio_dsp_handle,
                Some(&echo_probe),
            ) {
                Ok(mic) => {
                    {
                        let mut m = media.borrow_mut();
                        m.webrtc_mic = Some(mic);
                        m.webrtc_mic_wanted_muted = join_muted;
                    }
                    set_dock_btn_state(
                        &mic_btn_for_media,
                        if join_muted {
                            "microphone-disabled-symbolic"
                        } else {
                            "audio-input-microphone-symbolic"
                        },
                        if join_muted { "Muted" } else { "Mic" },
                        if join_muted {
                            DockStyle::Danger
                        } else {
                            DockStyle::Normal
                        },
                    );
                    join_muted
                }
                Err(e) => {
                    error!(error = %e, "Failed to start WebRTC Opus mic sender");
                    media.borrow_mut().webrtc_mic_wanted_muted = true;
                    set_dock_btn_state(
                        &mic_btn_for_media,
                        "microphone-disabled-symbolic",
                        "Muted",
                        DockStyle::Danger,
                    );
                    let toast_gen = reaction_gen_for_loop.get().wrapping_add(1);
                    reaction_gen_for_loop.set(toast_gen);
                    reaction_toast_for_loop.set_text(&format!("Microphone unavailable: {e}"));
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
                    true
                }
            };
            let _ = bridge
                .cmd_tx
                .try_send(conflux_core::WebRtcMediaCommand::SetMicMuted(
                    effective_mic_muted,
                ));

            let initial_codec = *bridge.negotiated_video_codec.borrow();
            let initial_sim_rids = bridge.negotiated_simulcast_rids.borrow().clone();
            let mut codec_rx = bridge.negotiated_video_codec.clone();
            let mut sim_rids_rx = bridge.negotiated_simulcast_rids.clone();
            let mut cur_spk_dev = spk_dev;
            let rx_session_gen = session_gen_for_loop.load(std::sync::atomic::Ordering::SeqCst);
            let rx_task = rt_for_media.spawn(async move {
            const MAX_AUDIO_PLAYERS: usize = 16;
            const IDLE_AUDIO_TTL: std::time::Duration =
                std::time::Duration::from_secs(60);
            let mut primary_audio_player = initial_audio_player;
            let mut audio_players: HashMap<
                String,
                (WebRtcAudioPlayer, std::time::Instant),
            > = HashMap::new();
            let mut video_tiles: HashMap<String, (u32, WebRtcVideoDecoderTile)> =
                HashMap::new();
            let mut failed_video_mids: HashMap<String, std::time::Instant> =
                HashMap::new();
            let mut next_ssrc: u32 = 9000;
            let mut audio_reap_tick =
                tokio::time::interval(std::time::Duration::from_secs(15));
            audio_reap_tick
                .set_missed_tick_behavior(tokio::time::MissedTickBehavior::Delay);
            audio_reap_tick.tick().await;
            loop {
                tokio::select! {
                    _ = audio_reap_tick.tick() => {
                        let now = std::time::Instant::now();
                        audio_players.retain(|_, (_, last_rx)| {
                            now.saturating_duration_since(*last_rx) < IDLE_AUDIO_TTL
                        });
                        failed_video_mids.retain(|_, t| {
                            now.saturating_duration_since(*t)
                                < std::time::Duration::from_secs(30)
                        });
                    }
                    Ok(()) = codec_rx.changed() => {
                        let next_codec = *codec_rx.borrow_and_update();
                        let _ = tx_gal.try_send(UiMsg::SessionScoped {
                            session_gen: rx_session_gen,
                            msg: Box::new(UiMsg::WebRtcVideoCodecChanged(next_codec)),
                        });
                    }
                    Ok(()) = sim_rids_rx.changed() => {
                        let next_rids = sim_rids_rx.borrow_and_update().clone();
                        let _ = tx_gal.try_send(UiMsg::SessionScoped {
                            session_gen: rx_session_gen,
                            msg: Box::new(UiMsg::WebRtcSimulcastChanged(next_rids)),
                        });
                    }
                    Ok(()) = spk_dev_rx.changed() => {
                        cur_spk_dev = spk_dev_rx.borrow().clone();
                        audio_players.clear();
                        drop(primary_audio_player.take());
                        primary_audio_player = WebRtcAudioPlayer::start_with_mute_and_probe(
                            cur_spk_dev.as_deref(),
                            Arc::clone(&speaker_muted_flag),
                            Some(&echo_probe_rx),
                        )
                        .ok();
                    }
                    res = bridge.inbound_rx.recv() => {
                        let sample = match res {
                            Ok(sample) => sample,
                            Err(tokio::sync::broadcast::error::RecvError::Lagged(skipped)) => {
                                tracing::warn!(skipped, "WebRTC inbound media receiver lagged");
                                continue;
                            }
                            Err(tokio::sync::broadcast::error::RecvError::Closed) => break,
                        };
                        match sample.kind {
                            conflux_media::webrtc::WebRtcMediaKind::Audio
                            | conflux_media::webrtc::WebRtcMediaKind::ScreenAudio => {
                                if sample.ended {
                                    audio_players.remove(&sample.mid);
                                    continue;
                                }
                                audio_rx_counter.fetch_add(1, std::sync::atomic::Ordering::Relaxed);
                                let now = std::time::Instant::now();
                                if let Some((p, last_rx)) = audio_players.get_mut(&sample.mid) {
                                    *last_rx = now;
                                    p.push_opus(sample.data);
                                } else {
                                    if audio_players.len() >= MAX_AUDIO_PLAYERS
                                        && let Some(oldest_mid) = audio_players
                                            .iter()
                                            .min_by_key(|(_, (_, t))| *t)
                                            .map(|(k, _)| k.clone())
                                    {
                                        audio_players.remove(&oldest_mid);
                                    }
                                    if let Some(p) = primary_audio_player.take() {
                                        p.push_opus(sample.data);
                                        audio_players.insert(sample.mid, (p, now));
                                    } else if let Ok(p) = WebRtcAudioPlayer::start_with_mute(
                                        cur_spk_dev.as_deref(),
                                        Arc::clone(&speaker_muted_flag),
                                    ) {
                                        p.push_opus(sample.data);
                                        audio_players.insert(sample.mid, (p, now));
                                    }
                                }
                            }
                            conflux_media::webrtc::WebRtcMediaKind::Video
                            | conflux_media::webrtc::WebRtcMediaKind::ScreenVideo => {
                                if sample.ended {
                                    failed_video_mids.remove(&sample.mid);
                                    if let Some((ssrc, _tile)) = video_tiles.remove(&sample.mid) {
                                        let _ = tx_gal.try_send(UiMsg::SessionScoped {
                                            session_gen: rx_session_gen,
                                            msg: Box::new(UiMsg::GalleryStreamRemoved(ssrc)),
                                        });
                                    }
                                    continue;
                                }
                                if !video_tiles.contains_key(&sample.mid) {
                                    if let Some(last_fail) = failed_video_mids.get(&sample.mid)
                                        && last_fail.elapsed() < std::time::Duration::from_secs(5)
                                    {
                                        continue;
                                    }
                                    match WebRtcVideoDecoderTile::start(&sample.codec) {
                                        Ok(tile) => {
                                            failed_video_mids.remove(&sample.mid);
                                            let is_ss = sample.kind
                                                == conflux_media::webrtc::WebRtcMediaKind::ScreenVideo
                                                || sample.mid == "screenshare";
                                            let ssrc = if is_ss
                                                && !video_tiles
                                                    .values()
                                                    .any(|(s, _)| *s == 0x5353_0001)
                                            {
                                                0x5353_0001
                                            } else {
                                                let s = next_ssrc;
                                                next_ssrc += 1;
                                                s
                                            };
                                            let label = sample.label.clone().unwrap_or_else(|| {
                                                if is_ss {
                                                    "Screen Share".to_string()
                                                } else {
                                                    format!("Participant {}", ssrc.saturating_sub(8999))
                                                }
                                            });
                                            let _ = tx_gal.try_send(UiMsg::SessionScoped {
                                                session_gen: rx_session_gen,
                                                msg: Box::new(UiMsg::GalleryStreamLabeledAdded {
                                                    stream: RemoteVideoStream {
                                                        ssrc,
                                                        sink: tile.sink_element().clone(),
                                                    },
                                                    mid: Some(sample.mid.clone()),
                                                    label,
                                                }),
                                            });
                                            video_tiles.insert(sample.mid.clone(), (ssrc, tile));
                                        }
                                        Err(e) => {
                                            failed_video_mids.insert(
                                                sample.mid.clone(),
                                                std::time::Instant::now(),
                                            );
                                            error!(
                                                mid = %sample.mid,
                                                codec = %sample.codec,
                                                error = %e,
                                                "Failed to start WebRTC video decoder tile (cooling down 5 s)"
                                            );
                                        }
                                    }
                                }
                                if let Some((_, tile)) = video_tiles.get(&sample.mid) {
                                    tile.push_frame(sample.data);
                                }
                            }
                        }
                    }
                }
            }
        });

            let tx_spk = tx_for_media.clone();
            let spk_task = rt_for_media.spawn(async move {
                loop {
                    match bridge.speakers_rx.recv().await {
                        Ok(speakers) => {
                            let ids: Vec<String> =
                                speakers.into_iter().map(|(sid, _)| sid).collect();
                            if tx_spk
                                .send(UiMsg::SessionScoped {
                                    session_gen: rx_session_gen,
                                    msg: Box::new(UiMsg::WebRtcSpeakers(ids)),
                                })
                                .await
                                .is_err()
                            {
                                break;
                            }
                        }
                        Err(tokio::sync::broadcast::error::RecvError::Lagged(skipped)) => {
                            tracing::warn!(skipped, "WebRTC speakers receiver lagged");
                        }
                        Err(tokio::sync::broadcast::error::RecvError::Closed) => break,
                    }
                }
            });

            {
                let mut m = media.borrow_mut();
                m.webrtc_outbound_tx = Some(bridge.outbound_tx);
                m.webrtc_cmd_tx = Some(bridge.cmd_tx);
                m.webrtc_keyframe_flag = Some(bridge.keyframe_requested);
                m.webrtc_screen_keyframe_flag = Some(bridge.screen_keyframe_requested);
                m.webrtc_quality = Some(bridge.quality);
                m.webrtc_sfu_subscribed_mask = Some(bridge.sfu_subscribed_simulcast_mask);
                let e2ee_active = bridge.e2ee.as_ref().is_some_and(|c| c.is_enabled());
                m.webrtc_e2ee = bridge.e2ee;
                e2ee_badge_for_loop.set_visible(
                    e2ee_active && stack.visible_child_name().as_deref() == Some("meeting"),
                );
                m.webrtc_screen_audio_mode = bridge.screen_audio_mode;
                m.webrtc_video_codec = initial_codec;
                m.webrtc_simulcast_rids = initial_sim_rids;
                m.webrtc_speaker_dev_tx = Some(spk_dev_tx);
                if let Some(old) = m.webrtc_rx_task.replace(rx_task) {
                    old.abort();
                }
                if let Some(old) = m.webrtc_speakers_task.replace(spk_task) {
                    old.abort();
                }
            }
            if cam_wanted {
                cam_btn_for_media.emit_clicked();
            }
        }
        UiMsg::WebRtcMediaFailed { start_gen } => {
            let cur_gen = webrtc_start_gen_for_loop.load(std::sync::atomic::Ordering::SeqCst);
            if start_gen != cur_gen {
                return;
            }
            let cur_page = stack.visible_child_name();
            if cur_page.as_deref() != Some("meeting") {
                let mut m = media.borrow_mut();
                m.webrtc_media_started = false;
                if cur_page.as_deref() == Some("lobby") {
                    m.webrtc_media_pending = true;
                }
                return;
            }
            {
                let mut m = media.borrow_mut();
                m.webrtc_media_started = false;
                m.webrtc_media_pending = false;
                m.connected_since = None;
            }
            set_header_status(
                &status_pill,
                &status_dot,
                &status_badge,
                StatusKind::Off,
                "Media error",
                "Audio/video media connection failed — try rejoining the meeting",
            );
            reaction_toast_for_loop
                .set_text("⚠ Audio/video media connection failed — try rejoining");
            reaction_toast_for_loop.set_visible(true);
            let seq = reaction_gen_for_loop.get().wrapping_add(1);
            reaction_gen_for_loop.set(seq);
            let tl = reaction_toast_for_loop.clone();
            let tg = Rc::clone(&reaction_gen_for_loop);
            glib::timeout_add_seconds_local_once(6, move || {
                if tg.get() == seq {
                    tl.set_visible(false);
                }
            });
        }
        UiMsg::WebRtcSimulcastChanged(next_rids) => {
            let mut m = media.borrow_mut();
            if m.webrtc_simulcast_rids != next_rids {
                m.webrtc_simulcast_rids = next_rids;
                if m.webrtc_video_tx.is_some()
                    && !hot_switch_camera_device(
                        &mut m,
                        &local_preview_pic_for_loop,
                        &local_preview_for_loop,
                    )
                {
                    set_dock_btn_state(
                        &cam_btn_for_media,
                        "camera-disabled-symbolic",
                        "Camera",
                        DockStyle::Danger,
                    );
                    if let Some(ref pw) = m.presenter_window {
                        pw.sync_control_states(&m);
                    }
                }
            }
        }
        UiMsg::WebRtcVideoCodecChanged(next_codec) => {
            let mut m = media.borrow_mut();
            let prev = m.webrtc_video_codec;
            m.webrtc_video_codec = next_codec;
            if prev != next_codec {
                info!(
                    prev = prev.as_str(),
                    next = next_codec.as_str(),
                    "Negotiated WebRTC video codec updated; syncing active encoders"
                );
                if m.webrtc_video_tx
                    .as_ref()
                    .is_some_and(|v| v.codec() != next_codec)
                    && !hot_switch_camera_device(
                        &mut m,
                        &local_preview_pic_for_loop,
                        &local_preview_for_loop,
                    )
                {
                    set_dock_btn_state(
                        &cam_btn_for_media,
                        "camera-disabled-symbolic",
                        "Camera",
                        DockStyle::Danger,
                    );
                    if let Some(ref pw) = m.presenter_window {
                        pw.sync_control_states(&m);
                    }
                }
                if m.webrtc_screen_tx
                    .as_ref()
                    .is_some_and(|s| s.codec() != next_codec)
                    && let Some(outbound_tx) = m.webrtc_outbound_tx.clone()
                {
                    let restart_src = if m.fake_screen_sharing {
                        Some((VideoSource::TestPattern, 1280, 720))
                    } else {
                        m.screencast.as_ref().map(|sc| {
                            (
                                VideoSource::PipeWireNode {
                                    fd: sc.raw_fd(),
                                    node_id: sc.node_id,
                                },
                                (sc.width as i32).clamp(320, 1280),
                                (sc.height as i32).clamp(240, 720),
                            )
                        })
                    };
                    if let Some((src, sw, sh)) = restart_src {
                        m.webrtc_screen_tx = None;
                        if let Ok(stx) = WebRtcVideoSender::start_with_codec(
                            src,
                            outbound_tx,
                            conflux_media::webrtc::WebRtcMediaKind::ScreenVideo,
                            next_codec,
                            None,
                            None,
                            sw,
                            sh,
                            15,
                        ) {
                            if let Some(kf) = m
                                .webrtc_screen_keyframe_flag
                                .as_ref()
                                .or(m.webrtc_keyframe_flag.as_ref())
                            {
                                stx.set_keyframe_flag(Arc::clone(kf));
                            }
                            if let Some(ref q) = m.webrtc_quality {
                                stx.set_quality_controller(Arc::clone(q));
                            }
                            m.webrtc_screen_tx = Some(stx);
                        }
                    }
                }
            }
        }
        UiMsg::WebRtcSpeakers(ids) => {
            let changed = {
                let mut m = media.borrow_mut();
                let next_speaker = ids.iter().find_map(|sid| {
                    m.roster_participants
                        .iter()
                        .find(|(id, name)| id == sid || name.eq_ignore_ascii_case(sid))
                        .map(|(_, name)| name.clone())
                        .or_else(|| {
                            m.remote_tiles
                                .iter()
                                .find(|t| t.label.eq_ignore_ascii_case(sid))
                                .map(|t| t.label.clone())
                        })
                });
                if m.active_speaker_name != next_speaker {
                    m.active_speaker_name = next_speaker;
                    true
                } else {
                    false
                }
            };
            if changed {
                rebuild_stage(
                    &stage_container,
                    &video_picture,
                    &local_preview_for_loop,
                    &media,
                    &layout_btn_for_loop,
                );
            }
        }
        UiMsg::RdpScreenFrameReady { slot, pending } => {
            pending.store(false, std::sync::atomic::Ordering::Release);
            let Some(frame) = slot.lock().ok().and_then(|mut g| g.take()) else {
                return;
            };
            if stack.visible_child_name().as_deref() != Some("meeting") {
                return;
            }
            let Some(stride_u32) = frame.width.checked_mul(4) else {
                return;
            };
            let stride = stride_u32 as usize;
            let Some(expected_bytes) = stride.checked_mul(frame.height as usize) else {
                return;
            };
            if frame.width == 0 || frame.height == 0 || frame.rgba.len() < expected_bytes {
                return;
            }
            let bytes = glib::Bytes::from_owned(frame.rgba);
            let tex = gdk::MemoryTexture::new(
                frame.width as i32,
                frame.height as i32,
                gdk::MemoryFormat::R8g8b8a8,
                &bytes,
                stride,
            );
            video_picture.set_paintable(Some(&tex));
            let (became_active, popped_out) = {
                let mut m = media.borrow_mut();
                m.rdp_resolution = Some((frame.width, frame.height));
                if !m.rdp_active {
                    m.rdp_active = true;
                    m.stage_is_whiteboard = false;
                    if !m.screen_popped_out {
                        m.layout_mode = LayoutMode::SideBySide;
                    }
                    (true, m.screen_popped_out)
                } else {
                    (false, m.screen_popped_out)
                }
            };
            if became_active {
                if !popped_out {
                    prog_layout_for_loop.set(true);
                    side_by_side_for_loop.set_active(true);
                    prog_layout_for_loop.set(false);
                }
                status_pill.set_tooltip_text(Some("Viewing remote screen share"));
                sync_popout_window(
                    &stage_container,
                    &video_picture,
                    &local_preview_for_loop,
                    &media,
                    &layout_btn_for_loop,
                    &popout_check_for_loop,
                );
            }
        }
        UiMsg::RdpScreenStopped => {
            if stack.visible_child_name().as_deref() != Some("meeting") {
                return;
            }
            let (popout_to_close, pw_to_hide) = {
                let mut m = media.borrow_mut();
                m.rdp_active = false;
                m.rdp_resolution = None;
                m.screen_zoom = 1.0;
                m.screen_popped_out = false;
                m.fake_screen_sharing = false;
                m.stop_screen_audio();
                m.screen_capture = None;
                m.screencast = None;
                if let Some(h) = m.rdp_task.take() {
                    h.abort();
                }
                if m.layout_mode == LayoutMode::SideBySide {
                    m.layout_mode = LayoutMode::Gallery;
                }
                (m.popout_window.take(), m.presenter_window.clone())
            };
            if let Some(pw) = pw_to_hide {
                pw.hide();
            }
            presenter_dock_for_loop.set_visible(false);
            popout_check_for_loop.set_active(false);
            if let Some(w) = popout_to_close {
                w.set_child(None::<&gtk4::Widget>);
                w.destroy();
            }
            set_dock_btn_state(
                &share_btn_for_loop,
                "screen-shared-symbolic",
                "Share",
                DockStyle::Normal,
            );
            let offer_slot = Arc::clone(&as_offer_for_media);
            rt_for_media.spawn(async move {
                *offer_slot.lock().await = None;
            });
            video_picture.set_paintable(None::<&gdk::Paintable>);
            if media.borrow().layout_mode == LayoutMode::Gallery {
                prog_layout_for_loop.set(true);
                gallery_btn_for_loop.set_active(true);
                prog_layout_for_loop.set(false);
            }
            rebuild_stage(
                &stage_container,
                &video_picture,
                &local_preview_for_loop,
                &media,
                &layout_btn_for_loop,
            );
            status_pill.set_tooltip_text(Some("Connected to meeting"));
        }
        UiMsg::SrtpAudioReady {
            local_rx_port,
            remote_tx_port,
            remote_key,
            local_ssrc,
        } => {
            if stack.visible_child_name().as_deref() != Some("meeting") {
                return;
            }
            let mut m = media.borrow_mut();
            m.audio_endpoint = Some((local_rx_port, remote_tx_port, remote_key));
            m.local_audio_ssrc = Some(local_ssrc);
            let join_muted = m.prejoin_join_muted;
            let cfg = SrtpEndpointConfig {
                local_bind_port: local_rx_port,
                remote_host: "127.0.0.1".into(),
                remote_port: remote_tx_port,
                local_key: m.local_srtp_key.raw,
                remote_key,
            };
            match SrtpAudioTransport::new_with_devices_dsp_and_ssrc(
                &cfg,
                false,
                m.selected_mic.as_deref(),
                m.selected_speaker.as_deref(),
                Arc::clone(&m.audio_dsp),
                Some(local_ssrc),
            ) {
                Ok(mut transport) => {
                    transport.set_muted(join_muted);
                    if let Err(e) = transport.start() {
                        error!(error = %e, "Failed to start SRTP audio");
                    } else {
                        m.srtp_audio = Some(transport);
                        set_dock_btn_state(
                            &mic_btn_for_media,
                            if join_muted {
                                "microphone-disabled-symbolic"
                            } else {
                                "audio-input-microphone-symbolic"
                            },
                            if join_muted { "Muted" } else { "Mic" },
                            if join_muted {
                                DockStyle::Danger
                            } else {
                                DockStyle::Normal
                            },
                        );
                        status_pill.set_tooltip_text(Some("Connected (Live ICE/SRTP Audio)"));
                    }
                }
                Err(e) => error!(error = %e, "SRTP audio init failed"),
            }
        }
        UiMsg::SrtpVideoReady {
            local_rx_port,
            remote_tx_port,
            remote_key,
            payload_type,
            local_ssrc,
            video_quality,
        } => {
            if stack.visible_child_name().as_deref() != Some("meeting") {
                return;
            }
            let want_cam = {
                let mut m = media.borrow_mut();
                m.video_tx_port = Some(remote_tx_port);
                m.video_payload_type = u32::from(payload_type);
                m.local_video_ssrc = Some(local_ssrc);
                m.srtp_video_quality = video_quality;
                let cfg = SrtpEndpointConfig {
                    local_bind_port: local_rx_port,
                    remote_host: "127.0.0.1".into(),
                    remote_port: remote_tx_port,
                    local_key: m.local_video_srtp_key.raw,
                    remote_key,
                };
                match MultiStreamVideoReceiver::new(&cfg, i32::from(payload_type), false) {
                    Ok((rx, mut stream_rx)) => {
                        if let Err(e) = rx.start() {
                            error!(error = %e, "Failed to start multi-stream SRTP video receiver");
                        } else {
                            m.srtp_video_rx = Some(rx);
                            let tx = tx_for_media.clone();
                            rt_for_media.spawn(async move {
                                while let Some(stream) = stream_rx.recv().await {
                                    if tx.send(UiMsg::GalleryStreamAdded(stream)).await.is_err() {
                                        break;
                                    }
                                }
                            });
                            status_pill
                                .set_tooltip_text(Some("Connected (Live ICE/SRTP Gallery Video)"));
                        }
                    }
                    Err(e) => {
                        error!(error = %e, "Multi-stream SRTP video receiver init failed");
                    }
                }
                m.prejoin_cam_wanted && m.srtp_video_tx.is_none()
            };
            if want_cam {
                cam_btn_for_media.emit_clicked();
            }
        }
        UiMsg::ScreenCastReady(Ok(sc)) => {
            if stack.visible_child_name().as_deref() != Some("meeting") {
                drop(sc);
                return;
            }
            let node_id = sc.node_id;
            let fd = sc.raw_fd();
            let (share_w, share_h) = (sc.width, sc.height);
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
                    (share_w as i32).clamp(320, 1280),
                    (share_h as i32).clamp(240, 720),
                    15,
                ) {
                    Ok(vtx) => {
                        let mut m = media.borrow_mut();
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
                        m.screencast = Some(sc);
                        let has_audio = m.start_screen_audio();
                        if let Some(ref cmd_tx) = m.webrtc_cmd_tx {
                            let _ = cmd_tx.try_send(
                                conflux_core::WebRtcMediaCommand::SetScreenShareActive {
                                    active: true,
                                    width: share_w as u32,
                                    height: share_h as u32,
                                    has_audio,
                                },
                            );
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
                        crate::presenter_window::show_presenter_window_deferred(&media, false);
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
                reaction_toast_for_loop
                    .set_text("Screen sharing unavailable — media is not connected");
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
            match ScreenCaptureSource::new_pipewire(fd, node_id, share_w, share_h) {
                Ok((cap, frame_rx)) => {
                    {
                        let mut m = media.borrow_mut();
                        if let Some(h) = m.rdp_task.take() {
                            h.abort();
                        }
                        m.rdp_active = false;
                        m.screen_capture = Some(cap);
                        m.screencast = Some(sc);
                        m.start_screen_audio();
                    }
                    presenter_dock_for_loop.set_visible(true);
                    set_dock_btn_state(
                        &share_btn_for_loop,
                        "screen-shared-symbolic",
                        "Stop Share",
                        DockStyle::Active,
                    );
                    status_pill
                        .set_tooltip_text(Some(&format!("Sharing screen ({share_w}x{share_h})")));
                    crate::presenter_window::show_presenter_window_deferred(&media, false);
                    let Some(c) = ctx.active_sfb_client() else {
                        return;
                    };
                    let offer_slot = Arc::clone(&as_offer_for_media);
                    let rx_slot = Arc::clone(&sharer_rx_for_media);
                    let tx = tx_for_media.clone();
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
                                    .send(UiMsg::MediaStatus("Sharing Screen (RDP)".into()))
                                    .await;
                            }
                            Err(e) => {
                                error!(error = %e, "Failed to start RDP screen sharing");
                                let _ = tx
                                    .send(UiMsg::MediaStatus(format!("Screen Share Failed: {e}")))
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
        UiMsg::ScreenCastReady(Err(err)) => {
            error!(error = %err, "Wayland ScreenCast failed");
            if stack.visible_child_name().as_deref() != Some("meeting") {
                return;
            }
            let toast_gen = reaction_gen_for_loop.get().wrapping_add(1);
            reaction_gen_for_loop.set(toast_gen);
            reaction_toast_for_loop.set_text(&format!("Screen share failed: {err}"));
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
        _ => {}
    }
}
