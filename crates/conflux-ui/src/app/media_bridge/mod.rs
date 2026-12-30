#![allow(unused_imports)]
use super::context::{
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

pub(crate) mod screencast;
mod slot_book;
mod webrtc_ready;

pub(crate) fn handle_media_msg(ctx: &Rc<AppContext>, msg: UiMsg) {
    let cam_btn_for_media = ctx.meeting.cam_btn.clone();
    let layout_btn_for_loop = ctx.header.layout_btn.clone();
    let local_preview_for_loop = ctx.meeting.local_preview_frame.clone();
    let local_preview_pic_for_loop = ctx.meeting.local_preview_picture.clone();
    let media = Rc::clone(&ctx.media);
    let mic_btn_for_media = ctx.meeting.mic_btn.clone();
    let msis_for_media = Arc::clone(&ctx.active_video_msis);
    let popout_check_for_loop = ctx.header.popout_screen_check.clone();
    let reaction_gen_for_loop = Rc::clone(&ctx.reaction_toast_gen);
    let reaction_toast_for_loop = ctx.meeting.reaction_toast_label.clone();
    let rt_for_media = Arc::clone(&ctx.rt);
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
            let (added, switched_to_speaker) = {
                let mut m = media.borrow_mut();
                if m.remote_tiles.iter().any(|t| t.ssrc == stream.ssrc) {
                    (false, None)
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
                    let paintable = crate::video_paintable::coalesce_video_paintable(
                        stream.sink.property::<gdk::Paintable>("paintable"),
                    );
                    let is_share = crate::state::is_screen_share_tile(stream.ssrc, &label);
                    m.remote_tiles.push(RemoteTileData {
                        ssrc: stream.ssrc,
                        mid: None,
                        label: label.clone(),
                        paintable,
                    });
                    info!(ssrc = stream.ssrc, %label, tiles = m.remote_tiles.len(), "Added remote video tile to Gallery View");
                    let switched = if is_share {
                        m.auto_pin_screenshare_tile(stream.ssrc)
                    } else {
                        None
                    };
                    (true, switched)
                }
            };
            if let Some(target_layout) = switched_to_speaker {
                ctx.sync_layout_radio(target_layout);
            }
            if added {
                let has_popout = {
                    let m = media.borrow();
                    m.popout_window.is_some() || m.screen_popped_out
                };
                if has_popout {
                    sync_popout_window(
                        &stage_container,
                        &video_picture,
                        &local_preview_for_loop,
                        &media,
                        &layout_btn_for_loop,
                        &popout_check_for_loop,
                    );
                } else {
                    rebuild_stage(
                        &stage_container,
                        &video_picture,
                        &local_preview_for_loop,
                        &media,
                        &layout_btn_for_loop,
                    );
                }
                ctx.sync_whiteboard_toolbar_visibility();
            }
        }
        UiMsg::GalleryStreamAnnounced { ssrc, mid, label } => {
            if stack.visible_child_name().as_deref() != Some("meeting") {
                return;
            }
            let (added, switched_to_speaker) = {
                let mut m = media.borrow_mut();
                if let Some(existing) = m
                    .remote_tiles
                    .iter_mut()
                    .find(|t| t.ssrc == ssrc || t.mid.as_deref() == Some(mid.as_str()))
                {
                    let was_share =
                        crate::state::is_screen_share_tile(existing.ssrc, &existing.label);
                    let target_ssrc = existing.ssrc;
                    let is_now_share = crate::state::is_screen_share_tile(target_ssrc, &label);
                    let changed = if existing.label != label {
                        existing.label = label;
                        true
                    } else {
                        false
                    };
                    let switched = if !was_share && is_now_share {
                        m.auto_pin_screenshare_tile(target_ssrc)
                    } else {
                        None
                    };
                    (changed, switched)
                } else {
                    let placeholder = shared_standby_placeholder_paintable();
                    let is_share = crate::state::is_screen_share_tile(ssrc, &label);
                    m.remote_tiles.push(RemoteTileData {
                        ssrc,
                        mid: Some(mid),
                        label: label.clone(),
                        paintable: placeholder,
                    });
                    info!(ssrc, %label, tiles = m.remote_tiles.len(), "Registered standby remote WebRTC video tile");
                    let switched = if is_share {
                        m.auto_pin_screenshare_tile(ssrc)
                    } else {
                        None
                    };
                    (true, switched)
                }
            };
            if let Some(target_layout) = switched_to_speaker {
                ctx.sync_layout_radio(target_layout);
            }
            if added {
                let has_popout = {
                    let m = media.borrow();
                    m.popout_window.is_some() || m.screen_popped_out
                };
                if has_popout {
                    sync_popout_window(
                        &stage_container,
                        &video_picture,
                        &local_preview_for_loop,
                        &media,
                        &layout_btn_for_loop,
                        &popout_check_for_loop,
                    );
                } else {
                    rebuild_stage(
                        &stage_container,
                        &video_picture,
                        &local_preview_for_loop,
                        &media,
                        &layout_btn_for_loop,
                    );
                }
                ctx.sync_whiteboard_toolbar_visibility();
            }
        }
        UiMsg::GalleryStreamLabeledAdded { stream, mid, label } => {
            if stack.visible_child_name().as_deref() != Some("meeting") {
                return;
            }
            let (changed, switched_to_speaker) = {
                let mut m = media.borrow_mut();
                let paintable = crate::video_paintable::coalesce_video_paintable(
                    stream.sink.property::<gdk::Paintable>("paintable"),
                );
                if let Some(existing) = m.remote_tiles.iter_mut().find(|t| {
                    t.ssrc == stream.ssrc || (mid.is_some() && t.mid.as_deref() == mid.as_deref())
                }) {
                    let was_share =
                        crate::state::is_screen_share_tile(existing.ssrc, &existing.label);
                    let target_ssrc = existing.ssrc;
                    let is_now_share = crate::state::is_screen_share_tile(target_ssrc, &label);
                    existing.paintable = paintable;
                    existing.label = label;
                    if existing.mid.is_none() {
                        existing.mid = mid;
                    }
                    let switched = if !was_share && is_now_share {
                        m.auto_pin_screenshare_tile(target_ssrc)
                    } else {
                        None
                    };
                    (true, switched)
                } else {
                    let is_share = crate::state::is_screen_share_tile(stream.ssrc, &label);
                    m.remote_tiles.push(RemoteTileData {
                        ssrc: stream.ssrc,
                        mid,
                        label: label.clone(),
                        paintable,
                    });
                    info!(ssrc = stream.ssrc, %label, tiles = m.remote_tiles.len(), "Added labeled remote WebRTC video tile");
                    let switched = if is_share {
                        m.auto_pin_screenshare_tile(stream.ssrc)
                    } else {
                        None
                    };
                    (true, switched)
                }
            };
            if let Some(target_layout) = switched_to_speaker {
                ctx.sync_layout_radio(target_layout);
            }
            if changed {
                let has_popout = {
                    let m = media.borrow();
                    m.popout_window.is_some() || m.screen_popped_out
                };
                if has_popout {
                    sync_popout_window(
                        &stage_container,
                        &video_picture,
                        &local_preview_for_loop,
                        &media,
                        &layout_btn_for_loop,
                        &popout_check_for_loop,
                    );
                } else {
                    rebuild_stage(
                        &stage_container,
                        &video_picture,
                        &local_preview_for_loop,
                        &media,
                        &layout_btn_for_loop,
                    );
                }
                ctx.sync_whiteboard_toolbar_visibility();
            }
        }
        UiMsg::GalleryStreamRemoved(ssrc) => {
            let (removed, restored_layout) = {
                let mut m = media.borrow_mut();
                let before = m.remote_tiles.len();
                m.remote_tiles.retain(|t| t.ssrc != ssrc);
                m.pinned_ssrcs.retain(|&s| s != ssrc);
                let removed = m.remote_tiles.len() != before;
                let restored = if removed {
                    m.maybe_restore_layout_after_screenshare()
                } else {
                    None
                };
                (removed, restored)
            };
            if let Some(prev) = restored_layout {
                ctx.sync_layout_radio(prev);
            }
            if removed {
                info!(ssrc, "Removed ended remote WebRTC video tile");
                let has_popout = {
                    let m = media.borrow();
                    m.popout_window.is_some() || m.screen_popped_out
                };
                if has_popout {
                    sync_popout_window(
                        &stage_container,
                        &video_picture,
                        &local_preview_for_loop,
                        &media,
                        &layout_btn_for_loop,
                        &popout_check_for_loop,
                    );
                } else {
                    rebuild_stage(
                        &stage_container,
                        &video_picture,
                        &local_preview_for_loop,
                        &media,
                        &layout_btn_for_loop,
                    );
                }
                ctx.sync_whiteboard_toolbar_visibility();
            }
        }
        UiMsg::WebRtcMediaReady { start_gen, bridge } => {
            webrtc_ready::handle_webrtc_media_ready(ctx, start_gen, bridge);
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
                        &tr("dock.camera"),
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
            }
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
                    &tr("dock.camera"),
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
                    Some((VideoSource::TestPattern, 1280, 720, None))
                } else {
                    m.screencast.as_ref().map(|sc| {
                        let (raw_w, raw_h) = match sc.portal_size {
                            Some((pw, ph)) if pw > 0 && ph > 0 => (pw as u32, ph as u32),
                            _ => (u32::from(sc.width), u32::from(sc.height)),
                        };
                        let (enc_w, enc_h) = screencast::scale_screenshare_dimensions(raw_w, raw_h);
                        let src = if sc.is_x11 {
                            VideoSource::X11Screen {
                                crop: sc.x11_crop_bounds(),
                            }
                        } else {
                            VideoSource::PipeWireNode {
                                fd: sc.raw_fd(),
                                node_id: sc.node_id,
                            }
                        };
                        (src, enc_w, enc_h, Some(sc.owned_fd()))
                    })
                };
                if let Some((src, sw, sh, owned_fd)) = restart_src {
                    // Bump screencast_gen and serialize old PipeWire teardown BEFORE starting
                    // the replacement sender on a blocking worker thread so the two
                    // `pipewiresrc` pipelines never contend on the same PipeWire node or
                    // block the GTK4 main loop.
                    let next_sc_gen = ctx
                        .screencast_gen
                        .fetch_add(1, std::sync::atomic::Ordering::SeqCst)
                        + 1;
                    let old_tx = m.webrtc_screen_tx.take();
                    let screen_fps = m.webrtc_screenshare_fps.clamp(5, 30) as i32;
                    let kf_opt = m
                        .webrtc_screen_keyframe_flag
                        .as_ref()
                        .or(m.webrtc_keyframe_flag.as_ref())
                        .cloned();
                    let sq = Arc::clone(m.webrtc_screen_quality.get_or_insert_with(|| {
                        Arc::new(conflux_media::AdaptiveVideoQuality::new(
                            conflux_media::AdaptiveBitrateConfig::webrtc_screenshare(),
                        ))
                    }));
                    let end_tx = tx_for_media.clone();
                    let end_gen = ctx.session_gen.load(std::sync::atomic::Ordering::SeqCst);
                    let is_pw = matches!(src, VideoSource::PipeWireNode { .. });
                    ctx.rt.spawn_blocking(move || {
                        drop(old_tx);
                        let res = WebRtcVideoSender::start_with_codec(
                            src,
                            outbound_tx,
                            conflux_media::webrtc::WebRtcMediaKind::ScreenVideo,
                            next_codec,
                            None,
                            None,
                            sw,
                            sh,
                            screen_fps,
                        )
                        .inspect(|stx| {
                            if let Some(fd_owner) = owned_fd {
                                stx.set_portal_fd_owner(fd_owner);
                            }
                            if is_pw {
                                let end_tx_cb = end_tx.clone();
                                stx.set_on_stream_ended(move || {
                                    let _ = end_tx_cb.try_send(UiMsg::SessionScoped {
                                        session_gen: end_gen,
                                        msg: Box::new(UiMsg::ScreenCastEndedExternally(
                                            next_sc_gen,
                                        )),
                                    });
                                });
                            }
                            if let Some(kf) = kf_opt {
                                stx.set_keyframe_flag(kf);
                            }
                            stx.set_quality_controller(sq);
                        })
                        .map_err(|e| e.to_string());
                        let _ = end_tx.send_blocking(UiMsg::SessionScoped {
                            session_gen: end_gen,
                            msg: Box::new(UiMsg::ScreenShareCodecRestarted {
                                screencast_gen: next_sc_gen,
                                result: res,
                            }),
                        });
                    });
                }
            }
        }
        UiMsg::ScreenShareCodecRestarted {
            screencast_gen,
            result,
        } => {
            let cur_sc_gen = ctx.screencast_gen.load(std::sync::atomic::Ordering::SeqCst);
            let (still_sharing, latest_codec) = {
                let m = media.borrow();
                (
                    m.screencast.is_some() || m.fake_screen_sharing,
                    m.webrtc_video_codec,
                )
            };
            if screencast_gen != cur_sc_gen
                || !still_sharing
                || stack.visible_child_name().as_deref() != Some("meeting")
            {
                if let Ok(stale_tx) = result {
                    ctx.rt.spawn_blocking(move || drop(stale_tx));
                }
                return;
            }
            match result {
                Ok(stx) => {
                    if stx.codec() != latest_codec {
                        // A second codec switch arrived while this restart was in flight:
                        // install temporarily and immediately re-dispatch `WebRtcVideoCodecChanged`
                        // so the sender converges to `latest_codec`.
                        media.borrow_mut().webrtc_screen_tx = Some(stx);
                        let _ = tx_for_media.try_send(UiMsg::MediaScoped {
                            session_gen: ctx.session_gen.load(std::sync::atomic::Ordering::SeqCst),
                            webrtc_gen: ctx
                                .webrtc_start_gen
                                .load(std::sync::atomic::Ordering::SeqCst),
                            msg: Box::new(UiMsg::WebRtcVideoCodecChanged(latest_codec)),
                        });
                    } else {
                        media.borrow_mut().webrtc_screen_tx = Some(stx);
                    }
                }
                Err(err_msg) => {
                    error!(
                        error = %err_msg,
                        "WebRTC screen-share restart after codec switch failed"
                    );
                    ctx.stop_local_screen_share();
                    ctx.show_toast(&format!("Screen share stopped: {err_msg}"), 5);
                }
            }
        }
        UiMsg::WebRtcSpeakers(ids) => {
            let (changed, recorded_recent) = {
                let mut m = media.borrow_mut();
                let mut resolved_names = Vec::new();
                for sid in &ids {
                    if let Some(name) = m
                        .roster_participants
                        .iter()
                        .find(|(id, name)| id == sid || name.eq_ignore_ascii_case(sid))
                        .map(|(_, name)| name.clone())
                        .or_else(|| {
                            m.remote_tiles
                                .iter()
                                .find(|t| t.label.eq_ignore_ascii_case(sid))
                                .map(|t| t.label.clone())
                        })
                    {
                        resolved_names.push(name);
                    }
                }
                let next_speaker = resolved_names.first().cloned();
                let recorded = m.record_recent_speakers(&resolved_names);
                if m.active_speaker_name != next_speaker {
                    m.active_speaker_name = next_speaker;
                    (true, recorded)
                } else {
                    (false, recorded)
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
            } else if recorded_recent {
                crate::presenter_window::refresh_presenter_window(&media);
                crate::stage::sync_remote_video_viewports(&stage_container, &media);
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
            let (became_active, switched_layout) = {
                let mut m = media.borrow_mut();
                m.rdp_resolution = Some((frame.width, frame.height));
                if !m.rdp_active || m.stage_is_whiteboard {
                    m.rdp_active = true;
                    m.stage_is_whiteboard = false;
                    let switched = if !m.screen_popped_out && m.layout_mode == LayoutMode::Gallery {
                        let target = m.settings.pinned_layout_mode();
                        m.layout_before_auto_screenshare
                            .get_or_insert(LayoutMode::Gallery);
                        m.layout_mode = target;
                        Some(target)
                    } else {
                        None
                    };
                    (true, switched)
                } else {
                    (false, None)
                }
            };
            if became_active {
                if let Some(target_layout) = switched_layout {
                    ctx.sync_layout_radio(target_layout);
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
                ctx.sync_whiteboard_toolbar_visibility();
            }
        }
        UiMsg::VbssMediaReady {
            vbss_gen,
            role,
            local_rx_port,
            remote_tx_port,
            local_key,
            remote_key,
            payload_type,
            local_ssrc,
            vsr_task,
            video_quality,
        } => super::vbss::handle_vbss_media_ready(
            ctx,
            vbss_gen,
            role,
            local_rx_port,
            remote_tx_port,
            local_key,
            remote_key,
            payload_type,
            local_ssrc,
            vsr_task.map(crate::state::AbortOnDropTask::into_handle),
            video_quality,
        ),
        UiMsg::RdpScreenStopped => super::vbss::handle_rdp_screen_stopped(ctx),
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
            let join_muted = m.prejoin_join_muted || !ctx.can_audio.get();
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
                        let mic_lbl = tr(if join_muted { "dock.muted" } else { "dock.mic" });
                        set_dock_btn_state(
                            &mic_btn_for_media,
                            if join_muted {
                                "microphone-disabled-symbolic"
                            } else {
                                "audio-input-microphone-symbolic"
                            },
                            &mic_lbl,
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
                            let srtp_gen =
                                ctx.session_gen.load(std::sync::atomic::Ordering::SeqCst);
                            rt_for_media.spawn(async move {
                                while let Some(stream) = stream_rx.recv().await {
                                    if tx
                                        .send(UiMsg::SessionScoped {
                                            session_gen: srtp_gen,
                                            msg: Box::new(UiMsg::GalleryStreamAdded(stream)),
                                        })
                                        .await
                                        .is_err()
                                    {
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
                m.prejoin_cam_wanted && ctx.can_video.get() && m.srtp_video_tx.is_none()
            };
            if want_cam {
                cam_btn_for_media.emit_clicked();
            }
        }
        UiMsg::ScreenCastReady(Ok(sc)) => {
            screencast::handle_screencast_ready(ctx, sc);
        }
        UiMsg::ScreenCastReady(Err(err)) => {
            ctx.screencast_request_in_flight.set(None);
            let lower = err.to_ascii_lowercase();
            if lower.contains("cancel") {
                info!(error = %err, "Wayland ScreenCast cancelled by user");
                return;
            }
            error!(error = %err, "Wayland ScreenCast failed");
            if stack.visible_child_name().as_deref() != Some("meeting") {
                return;
            }
            ctx.show_toast(&format!("Screen share failed: {err}"), 5);
        }
        _ => {}
    }
}

/// Reuses a single 2×2 dark placeholder texture across all announced standby remote video tiles
/// so paging 20+ cameras allocates zero extra GDK textures before live decoders start.
fn shared_standby_placeholder_paintable() -> gdk::Paintable {
    thread_local! {
        static STANDBY_TEXTURE: gdk::MemoryTexture = gdk::MemoryTexture::new(
            2,
            2,
            gdk::MemoryFormat::R8g8b8a8,
            &glib::Bytes::from_static(&[
                0x14, 0x16, 0x1e, 0xff, 0x14, 0x16, 0x1e, 0xff, 0x14, 0x16, 0x1e, 0xff, 0x14,
                0x16, 0x1e, 0xff,
            ]),
            8,
        );
    }
    STANDBY_TEXTURE.with(|tex| tex.clone().upcast())
}
