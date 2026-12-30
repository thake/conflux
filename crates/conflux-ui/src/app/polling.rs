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
use crate::i18n::{tr, tr_fmt};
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

pub(crate) fn spawn_polling_timers(ctx: &Rc<AppContext>, is_snapshot: bool) {
    let active_backend = Arc::clone(&ctx.active_backend);
    let breakout_active_label = ctx.meeting.breakout_active_label.clone();
    let chat_buffer = ctx.meeting.chat_buffer.clone();
    let chat_recipient_dropdown = ctx.meeting.chat_recipient_dropdown.clone();
    let diagnostics_hud = ctx.meeting.diagnostics_hud.clone();
    let diagnostics_hud_body = ctx.meeting.diagnostics_hud_body.clone();
    let e2ee_badge = ctx.header.e2ee_badge.clone();
    let local_preview_frame = ctx.meeting.local_preview_frame.clone();
    let media = Rc::clone(&ctx.media);
    let mic_btn = ctx.meeting.mic_btn.clone();
    let mic_level_bar = ctx.settings.mic_level_bar.clone();
    let prejoin_mic_bar = ctx.prejoin.prejoin_mic_bar.clone();
    let reaction_toast_gen = Rc::clone(&ctx.reaction_toast_gen);
    let reaction_toast_label = ctx.meeting.reaction_toast_label.clone();
    let rt = Arc::clone(&ctx.rt);
    let stack = ctx.stack.clone();
    let stage_container = ctx.meeting.stage_container.clone();
    let stats_audio_lbl = ctx.header.stats_audio_lbl.clone();
    let stats_conn_lbl = ctx.header.stats_conn_lbl.clone();
    let stats_e2ee_lbl = ctx.header.stats_e2ee_lbl.clone();
    let stats_screen_lbl = ctx.header.stats_screen_lbl.clone();
    let stats_video_lbl = ctx.header.stats_video_lbl.clone();
    let status_badge = ctx.header.status_badge.clone();
    let typing_label = ctx.meeting.typing_label.clone();
    let window = ctx.window.clone();

    // Track live mouse/touch press state on the long-lived stage container so neither the
    // 160ms strip settle timer nor the 1s polling tick ever destroys a GtkPaned mid-drag.
    {
        let ctrl = gtk4::EventControllerLegacy::new();
        ctrl.set_propagation_phase(gtk4::PropagationPhase::Capture);
        let media_ptr = Rc::clone(&media);
        ctrl.connect_event(move |_, ev| {
            match ev.event_type() {
                gtk4::gdk::EventType::ButtonPress | gtk4::gdk::EventType::TouchBegin => {
                    media_ptr.borrow_mut().stage_pointer_pressed = true;
                }
                gtk4::gdk::EventType::ButtonRelease
                | gtk4::gdk::EventType::TouchEnd
                | gtk4::gdk::EventType::TouchCancel
                | gtk4::gdk::EventType::GrabBroken => {
                    media_ptr.borrow_mut().stage_pointer_pressed = false;
                }
                _ => {}
            }
            glib::Propagation::Proceed
        });
        stage_container.add_controller(ctrl);
    }

    // Poll outbound microphone voice activity & level meter (200ms) + sync stage viewport on resize (1s)
    {
        let win_weak = window.downgrade();
        let media_sp = Rc::clone(&media);
        let stage_vp = stage_container.clone();
        let screen_pic_vp = ctx.meeting.video_picture.clone();
        let layout_btn_vp = ctx.header.layout_btn.clone();
        let stack_vp = stack.clone();
        let pip_frame_sp = local_preview_frame.clone();
        let self_rx_badge_sp = ctx.meeting.local_preview_reaction_badge.clone();
        let self_mute_badge_sp = ctx.meeting.local_preview_mute_badge.clone();
        let participants_list_sp = ctx.meeting.participants_list.clone();
        let name_entry_sp = ctx.prejoin.name_entry.clone();
        let mic_btn_sp = mic_btn.clone();
        let mic_bar_sp = mic_level_bar.clone();
        let mic_clip_hint_sp = ctx.settings.mic_clip_hint.clone();
        let prejoin_mic_bar_sp = prejoin_mic_bar.clone();
        let is_snapshot_sp = is_snapshot;
        let was_speaking = Rc::new(RefCell::new(false));
        let mut vp_tick: u32 = 0;
        glib::timeout_add_local(std::time::Duration::from_millis(200), move || {
            if win_weak.upgrade().is_none() {
                return glib::ControlFlow::Break;
            }
            vp_tick = vp_tick.wrapping_add(1);
            if vp_tick.is_multiple_of(5) {
                let expired_reactions = media_sp
                    .borrow_mut()
                    .prune_expired_reactions(std::time::Instant::now());
                if expired_reactions {
                    let local_name = name_entry_sp.text().trim().to_string();
                    let self_rx = {
                        let m = media_sp.borrow();
                        let ln = if local_name.is_empty() {
                            m.local_display_name.as_str()
                        } else {
                            local_name.as_str()
                        };
                        m.self_reaction_emoji(ln)
                    };
                    if let Some(em) = self_rx {
                        self_rx_badge_sp.set_text(&em);
                        self_rx_badge_sp.set_visible(true);
                    } else {
                        self_rx_badge_sp.set_visible(false);
                    }
                    // Clear expired reactions from People list row subtitles as well.
                    {
                        let m = media_sp.borrow();
                        let ids: Vec<(String, String)> = m
                            .participant_meta
                            .iter()
                            .map(|(id, (n, _, _))| (id.clone(), n.clone()))
                            .collect();
                        for (id, name) in ids {
                            super::conference_events::collaboration::refresh_participant_row_reaction(
                                &participants_list_sp,
                                &m,
                                &id,
                                &name,
                            );
                        }
                    }
                    if stack_vp.visible_child_name().as_deref() == Some("meeting") {
                        rebuild_stage(
                            &stage_vp,
                            &screen_pic_vp,
                            &pip_frame_sp,
                            &media_sp,
                            &layout_btn_vp,
                        );
                    }
                }
            }
            if vp_tick.is_multiple_of(5) && !media_sp.borrow().remote_tiles.is_empty() {
                let needs_strip_resize = if stack_vp.visible_child_name().as_deref()
                    == Some("meeting")
                {
                    let m = media_sp.borrow();
                    let drag_active = m.stage_pointer_pressed
                        || m.strip_drag_pending
                        || crate::stage::is_pointer_button_held(&stage_vp);
                    let is_strip_mode = matches!(
                        m.layout_mode,
                        LayoutMode::Speaker
                            | LayoutMode::TopStrip
                            | LayoutMode::StripLeft
                            | LayoutMode::SideBySide
                    );
                    if !drag_active {
                        let sw = stage_vp.width().max(0) as u32;
                        let sh = stage_vp.height().max(0) as u32;
                        let rdp_inline = m.is_rdp_inline();
                        let cap_changed = if is_strip_mode {
                            let dock_self = m
                                .docked_self_tile
                                .as_ref()
                                .and_then(|w| w.upgrade())
                                .is_some();
                            let spotlight_slots = m.effective_strip_spotlight_slots(rdp_inline);
                            let new_cap =
                                crate::stage::page_size_for_mode_and_strip_with_self_and_spotlight(
                                    m.layout_mode,
                                    rdp_inline,
                                    dock_self,
                                    spotlight_slots,
                                    sw,
                                    sh,
                                    m.settings.max_videos_per_page as usize,
                                    m.horizontal_strip_height,
                                    m.right_strip_width,
                                );
                            sw > 0 && sh > 0 && new_cap != m.last_stage_page_capacity
                        } else {
                            false
                        };
                        let grid_changed = if sw > 0
                            && sh > 0
                            && m.last_stage_grid_cols > 0
                            && m.last_stage_grid_item_count >= 2
                        {
                            let (aw, ah) = crate::stage::spotlight_available_size(
                                m.layout_mode,
                                sw as i32,
                                sh as i32,
                                m.last_stage_has_strip,
                                m.horizontal_strip_height,
                                m.right_strip_width,
                            );
                            crate::stage::optimal_grid_columns(m.last_stage_grid_item_count, aw, ah)
                                != m.last_stage_grid_cols
                        } else {
                            false
                        };
                        cap_changed || grid_changed
                    } else {
                        false
                    }
                } else {
                    false
                };
                if needs_strip_resize {
                    rebuild_stage(
                        &stage_vp,
                        &screen_pic_vp,
                        &pip_frame_sp,
                        &media_sp,
                        &layout_btn_vp,
                    );
                } else {
                    crate::stage::sync_remote_video_viewports(&stage_vp, &media_sp);
                }
            }
            let (speaking, is_muted, ptt_active, level, is_clipping) = {
                let m = media_sp.borrow();
                let (s, mu, call_lv, call_clip) = if let Some(a) = m.srtp_audio.as_ref() {
                    (
                        a.is_local_speaking(),
                        a.is_muted(),
                        a.local_mic_level(),
                        !a.is_muted() && a.dsp_stats().is_clipping_recently(3_000),
                    )
                } else if let Some(w) = m.webrtc_mic.as_ref() {
                    (
                        w.is_local_speaking(),
                        w.is_muted(),
                        w.local_mic_level(),
                        !w.is_muted() && w.dsp_stats().is_clipping_recently(3_000),
                    )
                } else {
                    (false, true, 0.0, false)
                };
                // Prefer active MicLevelMonitor when user explicitly clicks "Test Microphone"
                // while muted in a call so the test meter responds instead of staying flat at 0%.
                let (lv, clip) = if let Some(mon) = m.mic_monitor.as_ref() {
                    if mu || call_lv <= 0.0 {
                        (mon.level(), mon.is_clipping_recently(3_000))
                    } else {
                        (call_lv, call_clip)
                    }
                } else {
                    (call_lv, call_clip)
                };
                (s, mu, m.ptt_active, lv, clip)
            };
            if mic_bar_sp.is_mapped() {
                mic_bar_sp.set_fraction(level);
                if is_clipping {
                    mic_bar_sp.add_css_class("mic-clipping");
                } else {
                    mic_bar_sp.remove_css_class("mic-clipping");
                }
                mic_clip_hint_sp.set_visible(is_clipping);
            }
            if prejoin_mic_bar_sp.is_mapped() && !is_snapshot_sp {
                prejoin_mic_bar_sp.set_fraction(level);
                if is_clipping {
                    prejoin_mic_bar_sp.add_css_class("mic-clipping");
                } else {
                    prejoin_mic_bar_sp.remove_css_class("mic-clipping");
                }
            }
            if self_mute_badge_sp.get_visible() != is_muted {
                self_mute_badge_sp.set_visible(is_muted);
            }
            let mut prev = was_speaking.borrow_mut();
            if *prev != speaking {
                *prev = speaking;
                let self_speaking = speaking && !is_muted;
                set_self_pip_speaking(&pip_frame_sp, self_speaking);
                crate::meeting_view::set_docked_self_speaking(&media_sp, self_speaking);
                if !ptt_active {
                    if self_speaking {
                        mic_btn_sp.add_css_class("dock-btn-speaking");
                    } else {
                        mic_btn_sp.remove_css_class("dock-btn-speaking");
                    }
                }
            } else if is_muted && !ptt_active && mic_btn_sp.has_css_class("dock-btn-speaking") {
                mic_btn_sp.remove_css_class("dock-btn-speaking");
                set_self_pip_speaking(&pip_frame_sp, false);
                crate::meeting_view::set_docked_self_speaking(&media_sp, false);
            }
            glib::ControlFlow::Continue
        });
    }

    // Outbound typing indicator (throttled to once every 3s while typing in chat;
    // routes through active unified MeetingBackend when supported)
    {
        let backend_t = Arc::clone(&active_backend);
        let rt_t = Arc::clone(&rt);
        let media_t = Rc::clone(&media);
        let stack_t = stack.downgrade();
        let chat_dd_t = chat_recipient_dropdown.clone();
        chat_buffer.connect_changed(move |buf| {
            let Some(stack_t) = stack_t.upgrade() else {
                return;
            };
            // Privacy guard: never broadcast public typing indicators while composing a private DM.
            if buf.char_count() == 0
                || stack_t.visible_child_name().as_deref() != Some("meeting")
                || chat_dd_t.selected() != 0
            {
                return;
            }
            let should_send = {
                let mut m = media_t.borrow_mut();
                let ok = m
                    .last_typing_sent
                    .map(|t| t.elapsed().as_secs() >= 3)
                    .unwrap_or(true);
                if ok {
                    m.last_typing_sent = Some(std::time::Instant::now());
                }
                ok
            };
            if should_send {
                let b_slot = Arc::clone(&backend_t);
                rt_t.spawn(async move {
                    if let Some(b) = b_slot.lock().await.as_ref()
                        && b.capabilities().typing_indicator
                    {
                        let _ = b.send_typing().await;
                    }
                });
            }
        });
    }

    // Live 1-second call duration timer + Connection & Call Stats popover refresh + typing expiry
    {
        let win_weak = window.downgrade();
        let media_t = Rc::clone(&media);
        let status_badge_t = status_badge.clone();
        let stats_conn_t = stats_conn_lbl.clone();
        let stats_audio_t = stats_audio_lbl.clone();
        let stats_video_t = stats_video_lbl.clone();
        let stats_screen_t = stats_screen_lbl.clone();
        let stats_e2ee_t = stats_e2ee_lbl.clone();
        let diagnostics_hud_t = diagnostics_hud.clone();
        let diagnostics_hud_body_t = diagnostics_hud_body.clone();
        let is_snapshot_mode = is_snapshot;
        let typing_lbl_t = typing_label.clone();
        let br_active_lbl_t = breakout_active_label.clone();
        let e2ee_badge_t = e2ee_badge.clone();
        let stack_t = stack.clone();
        let toast_lbl_t = reaction_toast_label.clone();
        let toast_gen_t = Rc::clone(&reaction_toast_gen);
        glib::timeout_add_seconds_local(1, move || {
            if win_weak.upgrade().is_none() {
                return glib::ControlFlow::Break;
            }
            let mut m = media_t.borrow_mut();
            let now = std::time::Instant::now();
            for entry in &m.breakout_timers {
                if !entry.meta_label.is_mapped() {
                    continue;
                }
                let rem_secs = entry
                    .deadline
                    .map(|d| d.saturating_duration_since(now).as_secs());
                entry
                    .meta_label
                    .set_text(&super::breakout_templates::format_breakout_room_meta(
                        entry.participant_count,
                        rem_secs,
                        entry.duration_secs,
                    ));
            }
            if let Some(ref name) = m.breakout_active_name {
                if let Some(deadline) = m.breakout_active_deadline {
                    let rem = deadline.saturating_duration_since(now).as_secs();
                    if rem == 0 {
                        br_active_lbl_t.set_text(&format!("{name} · {}", tr("breakouts.closing")));
                    } else {
                        let left = tr_fmt(
                            "breakouts.time_left",
                            &[("time", &format_breakout_countdown(rem))],
                        );
                        br_active_lbl_t.set_text(&format!("{name} · {left}"));
                    }
                } else {
                    br_active_lbl_t.set_text(name);
                }
            }
            let before_typing = m.typing_users.len();
            m.typing_users.retain(|_, ts| ts.elapsed().as_secs() < 5);
            if m.typing_users.len() != before_typing {
                update_typing_label(&typing_lbl_t, &m.typing_users);
            }
            if let Some(started) = m.connected_since
                && !m.is_reconnecting
            {
                let secs = started.elapsed().as_secs();
                let mins = secs / 60;
                let rem = secs % 60;
                if mins >= 60 {
                    status_badge_t.set_text(&format!(
                        "{:02}:{:02}:{:02}",
                        mins / 60,
                        mins % 60,
                        rem
                    ));
                } else {
                    status_badge_t.set_text(&format!("{:02}:{:02}", mins, rem));
                }
            }
            // Warn visibly if E2EE decrypt failures spike (wrong room passphrase), only on Meeting page
            if stack_t.visible_child_name().as_deref() == Some("meeting")
                && let Some(cryptor) = m.webrtc_e2ee.as_ref().filter(|c| c.is_enabled())
            {
                let st = cryptor.stats();
                if st.decrypt_failures >= 10 && st.decrypted_frames == 0 && !m.e2ee_mismatch_warned
                {
                    m.e2ee_mismatch_warned = true;
                    e2ee_badge_t.set_text("⚠ E2EE Key Mismatch");
                    e2ee_badge_t.set_tooltip_text(Some(
                        "Cannot decrypt remote media — verify the E2EE room passphrase and rejoin.",
                    ));
                    e2ee_badge_t.set_visible(true);
                    toast_lbl_t.set_text("⚠ E2EE decryption failed — check the room passphrase");
                    toast_lbl_t.set_visible(true);
                    let seq = toast_gen_t.get().wrapping_add(1);
                    toast_gen_t.set(seq);
                    let tl = toast_lbl_t.clone();
                    let tg = Rc::clone(&toast_gen_t);
                    glib::timeout_add_seconds_local_once(6, move || {
                        if tg.get() == seq {
                            tl.set_visible(false);
                        }
                    });
                }
            }
            if stats_conn_t.is_mapped() {
                stats_conn_t.set_text(&format!("Status: {}", m.last_media_detail));
                if let Some(a) = m.srtp_audio.as_ref() {
                    let clip_note = if a.dsp_stats().is_clipping_recently(3_000) {
                        " · ⚠ Clipping (soft-limited)"
                    } else {
                        ""
                    };
                    stats_audio_t.set_text(&format!(
                        "Audio: G.722 · {} frames rx · AEC/NS: {}{clip_note}",
                        a.rx_decoded_frames(),
                        if a.aec_enabled() { "On" } else { "Off" }
                    ));
                } else if let Some(w) = m.webrtc_mic.as_ref() {
                    let clip_note = if !w.is_muted() && w.dsp_stats().is_clipping_recently(3_000) {
                        " · ⚠ Clipping (soft-limited)"
                    } else {
                        ""
                    };
                    stats_audio_t.set_text(&format!(
                        "Audio: WebRTC Opus · {} pkts tx{}{clip_note}",
                        w.sent_packet_count(),
                        if w.is_muted() { " (muted)" } else { "" }
                    ));
                } else {
                    stats_audio_t.set_text("Audio: Idle");
                }
                let ssrcs: Vec<String> =
                    m.remote_tiles.iter().map(|t| t.ssrc.to_string()).collect();
                let tx_codec_str = m
                    .webrtc_video_tx
                    .as_ref()
                    .map(|v| format!(" · Enc: {}", v.encoder_label()))
                    .or_else(|| {
                        m.srtp_video_tx.as_ref().map(|s| {
                            format!(
                                " · Enc: H.264 ({}, {})",
                                s.encoder_name(),
                                if s.is_hardware_encoder() {
                                    "GPU"
                                } else {
                                    "CPU"
                                }
                            )
                        })
                    })
                    .unwrap_or_else(|| {
                        if m.webrtc_outbound_tx.is_some() {
                            format!(" · Codec: {} (cam off)", m.webrtc_video_codec.as_str())
                        } else {
                            String::new()
                        }
                    });
                let tx_quality_str = m
                    .webrtc_quality
                    .as_ref()
                    .or(m.srtp_video_quality.as_ref())
                    .map(|q| format!(" · Tx: {}", q.summary()))
                    .unwrap_or_default();
                if ssrcs.is_empty() {
                    stats_video_t.set_text(&format!(
                        "Video: 0 remote streams{tx_codec_str}{tx_quality_str}"
                    ));
                } else {
                    stats_video_t.set_text(&format!(
                        "Video: {} remote stream(s) [SSRC {}]{tx_codec_str}{tx_quality_str}",
                        ssrcs.len(),
                        ssrcs.join(", ")
                    ));
                }
                let remote_ss_tiles: Vec<&crate::state::RemoteTileData> = m
                    .remote_tiles
                    .iter()
                    .filter(|t| crate::state::is_screen_share_tile(t.ssrc, &t.label))
                    .collect();
                if m.webrtc_screen_tx.is_some() || m.fake_screen_sharing {
                    let enc = m
                        .webrtc_screen_tx
                        .as_ref()
                        .map(|v| format!(" ({})", v.encoder_label()))
                        .unwrap_or_else(|| " (WebRTC)".into());
                    if remote_ss_tiles.is_empty() {
                        stats_screen_t.set_text(&format!("Screen Share: Sharing your screen{enc}"));
                    } else {
                        stats_screen_t.set_text(&format!(
                            "Screen Share: Sharing your screen{enc} + {} remote",
                            remote_ss_tiles.len()
                        ));
                    }
                } else if !remote_ss_tiles.is_empty() {
                    if remote_ss_tiles.len() == 1 {
                        stats_screen_t.set_text(&format!(
                            "Screen Share: Viewing {} (WebRTC)",
                            remote_ss_tiles[0].label
                        ));
                    } else {
                        let names: Vec<&str> = remote_ss_tiles
                            .iter()
                            .take(2)
                            .map(|t| t.label.as_str())
                            .collect();
                        stats_screen_t.set_text(&format!(
                            "Screen Share: Viewing {} screen shares ({}) (WebRTC)",
                            remote_ss_tiles.len(),
                            names.join(", ")
                        ));
                    }
                } else if m.rdp_active && !m.stage_is_whiteboard {
                    let res = m
                        .rdp_resolution
                        .map(|(w, h)| format!("{w}x{h}"))
                        .unwrap_or_else(|| "active".into());
                    stats_screen_t.set_text(&format!(
                        "Screen Share: {res} ({}% zoom)",
                        (m.screen_zoom * 100.0).round() as i32
                    ));
                } else if m.screen_capture.is_some() {
                    stats_screen_t.set_text("Screen Share: Sharing your screen (16bpp RLE)");
                } else {
                    stats_screen_t.set_text("Screen Share: Inactive");
                }
                if let Some(cryptor) = m.webrtc_e2ee.as_ref().filter(|c| c.is_enabled()) {
                    let st = cryptor.stats();
                    stats_e2ee_t.set_text(&format!(
                        "Encryption: {} · key #{} (tx {}, rx {}, err {})",
                        st.cipher,
                        st.key_index,
                        st.encrypted_frames,
                        st.decrypted_frames,
                        st.decrypt_failures
                    ));
                } else {
                    stats_e2ee_t.set_text(&format!("Encryption: {}", tr("hud.e2ee_off")));
                }
            }
            if diagnostics_hud_t.is_visible() && !is_snapshot_mode {
                diagnostics_hud_body_t.set_text(&format_diagnostics_hud_text(&m));
            }
            glib::ControlFlow::Continue
        });
    }
}

pub(crate) fn format_diagnostics_hud_text(m: &crate::state::MediaState) -> String {
    let codec_line = m
        .webrtc_video_tx
        .as_ref()
        .map(|v| format!("{} ({}p)", v.encoder_label(), v.current_encoded_height()))
        .or_else(|| {
            m.srtp_video_tx.as_ref().map(|s| {
                format!(
                    "H.264 ({}, {})",
                    s.encoder_name(),
                    if s.is_hardware_encoder() {
                        "GPU"
                    } else {
                        "CPU"
                    }
                )
            })
        })
        .unwrap_or_else(|| format!("{} (camera off)", m.webrtc_video_codec.as_str()));
    let quality_line = m
        .webrtc_quality
        .as_ref()
        .or(m.srtp_video_quality.as_ref())
        .map(|q| {
            format!(
                "{} · {} kbps · loss {:.1}% · {} adapts",
                q.tier().label(),
                q.target_bps() / 1000,
                q.last_loss_percent(),
                q.adaptation_count()
            )
        })
        .unwrap_or_else(|| "Idle".to_string());
    let sim_line = if let Some(v) = m.webrtc_video_tx.as_ref()
        && v.is_simulcast()
    {
        let active = v.active_simulcast_rids();
        if active.is_empty() {
            format!("{} (paused)", m.webrtc_simulcast_rids.join("/"))
        } else {
            format!(
                "{} (active: {})",
                m.webrtc_simulcast_rids.join("/"),
                active.join(",")
            )
        }
    } else if !m.webrtc_simulcast_rids.is_empty() {
        format!("{} (standby)", m.webrtc_simulcast_rids.join("/"))
    } else {
        "Single-stream".to_string()
    };
    let audio_tx = m
        .webrtc_mic
        .as_ref()
        .map(|w| w.sent_packet_count())
        .unwrap_or(0);
    let audio_rx = m
        .srtp_audio
        .as_ref()
        .map(|s| s.rx_decoded_frames())
        .unwrap_or_else(|| {
            m.webrtc_audio_rx_packets
                .load(std::sync::atomic::Ordering::Relaxed)
        });
    let remote_ss_count = m
        .remote_tiles
        .iter()
        .filter(|t| crate::state::is_screen_share_tile(t.ssrc, &t.label))
        .count()
        + usize::from(m.rdp_active && !m.stage_is_whiteboard);
    let local_sharing = m.webrtc_screen_tx.is_some()
        || m.vbss_video_tx.is_some()
        || m.screen_capture.is_some()
        || m.fake_screen_sharing;
    let screen_line = match (local_sharing, remote_ss_count) {
        (true, 0) => "Sharing local screen".to_string(),
        (true, n) => format!("Sharing local screen (+ {n} remote)"),
        (false, 0) => "Idle".to_string(),
        (false, 1) => "Viewing 1 remote screen".to_string(),
        (false, n) => format!("Viewing {n} remote screens"),
    };
    let e2ee_line = if let Some(c) = m.webrtc_e2ee.as_ref().filter(|c| c.is_enabled()) {
        let st = c.stats();
        format!(
            "{} · key #{} · tx {} / rx {} ({} err)",
            st.cipher, st.key_index, st.encrypted_frames, st.decrypted_frames, st.decrypt_failures
        )
    } else {
        tr("hud.e2ee_off")
    };
    format!(
        "Codec:     {codec_line}\nQuality:   {quality_line}\nSimulcast: {sim_line}\nMedia:     {} remote video · audio tx {audio_tx} / rx {audio_rx}\nScreen:    {screen_line}\nSecurity:  {e2ee_line}",
        m.remote_tiles.len()
    )
}
