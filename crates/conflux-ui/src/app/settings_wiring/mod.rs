#![allow(unused_imports)]
use super::context::{
    AppContext, can_commit_breakout_transition, cleanup_failed_join_forwarder, format_shortcut_hint,
};
use crate::chat::{
    MAX_CHAT_ROWS, append_chat_row_capped, make_chat_bubble, make_system_divider, sync_drawer_ui,
    update_typing_label,
};
use crate::config::{
    NotificationSettings, ShortcutSettings, UserSettings, extract_host_key, parse_tags,
    redact_url_secrets, suggest_room_name,
};
use crate::i18n::tr;
use crate::prejoin_view::{
    PassphraseMode, RoomListAction, append_passcode_to_url, detect_url_passphrase_mode,
    error_requests_passcode, extract_url_e2ee_secret, normalize_meeting_url,
    refresh_recent_meetings_popover, refresh_rooms_list,
};
use crate::presentation::{clear_slide_pixbuf_cache, render_presentation_slide_texture};
use crate::registry::default_registry;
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
use conflux_core::{ConferenceEvent, ConferenceState, CreateBreakoutRoomsRequest};
use conflux_media::{
    AudioPipeline, BackgroundEffect, BackgroundPreset, MicLevelMonitor, NoiseSuppressionMode,
    NotificationSound, VideoPipeline, VideoSource, WebRtcAudioPlayer, WebRtcMicSender,
    WebRtcVideoDecoderTile, WebRtcVideoSender, play_sound_cue, play_test_chime,
    request_wayland_screencast,
};
use conflux_sfb::{AppSharingRole, MeetingEvent, MeetingState, NiceIceSession, SrtpKeyMaterial};
use conflux_sfb::{
    SharerFrameSource, activate_av_bridges, renegotiate_av_video, run_appsharing_session,
    start_av_negotiation,
};
use conflux_sfb_media::{
    MultiStreamVideoReceiver, RdpFrame, RemoteVideoStream, ScreenCaptureSource, SrtpAudioTransport,
    SrtpEndpointConfig, SrtpVideoSender,
};
use gtk4::gdk;
use gtk4::gio;
use gtk4::glib;
use gtk4::prelude::*;
use gtk4::{Box as GtkBox, Button, CheckButton, EventControllerKey, Label, Orientation};
use std::cell::RefCell;
use std::rc::Rc;
use std::sync::Arc;
use tracing::{error, info};

pub(crate) mod background;
pub(crate) mod background_rules_ui;
pub(crate) mod segmentation_ui;
pub(crate) mod shortcuts;

pub(crate) fn wire_settings(ctx: &Rc<AppContext>) {
    let aec_check = ctx.settings.aec_check.clone();
    let agc_check = ctx.settings.agc_check.clone();
    let breakout_room_count_spin = ctx.meeting.breakout_room_count_spin.clone();
    let breakouts_dock_btn = ctx.meeting.breakouts_dock_btn.clone();
    let cam_btn = ctx.meeting.cam_btn.clone();
    let cam_res_dropdown = ctx.settings.cam_res_dropdown.clone();
    let video_codec_dropdown = ctx.settings.video_codec_dropdown.clone();
    let camera_dropdown = ctx.settings.camera_dropdown.clone();
    let camera_targets = ctx.settings.camera_targets.clone();
    let hw_accel_check = ctx.settings.hw_accel_check.clone();
    let hw_accel_hint = ctx.settings.hw_accel_hint.clone();
    let lang_codes = ctx.settings.lang_codes.clone();
    let lang_dropdown = ctx.settings.lang_dropdown.clone();
    let lang_restart_hint = ctx.settings.lang_restart_hint.clone();
    let local_preview_frame = ctx.meeting.local_preview_frame.clone();
    let local_preview_picture = ctx.meeting.local_preview_picture.clone();
    let media = Rc::clone(&ctx.media);
    let mic_btn = ctx.meeting.mic_btn.clone();
    let mic_dropdown = ctx.settings.mic_dropdown.clone();
    let mic_level_bar = ctx.settings.mic_level_bar.clone();
    let mic_targets = ctx.settings.mic_targets.clone();
    let notif_chat_check = ctx.settings.notif_chat_check.clone();
    let notif_conn_check = ctx.settings.notif_conn_check.clone();
    let notif_desktop_check = ctx.settings.notif_desktop_check.clone();
    let notif_hand_check = ctx.settings.notif_hand_check.clone();
    let notif_join_check = ctx.settings.notif_join_check.clone();
    let notif_lobby_check = ctx.settings.notif_lobby_check.clone();
    let notif_sound_check = ctx.settings.notif_sound_check.clone();
    let notif_test_btn = ctx.settings.notif_test_btn.clone();
    let notif_unfocused_check = ctx.settings.notif_unfocused_check.clone();
    let ns_dropdown = ctx.settings.ns_dropdown.clone();
    let ns_modes = ctx.settings.ns_modes;
    let people_dock_btn = ctx.meeting.people_dock_btn.clone();
    let polls_dock_btn = ctx.meeting.polls_dock_btn.clone();
    let prejoin_cam_btn = ctx.prejoin.prejoin_cam_btn.clone();
    let prejoin_mic_bar = ctx.prejoin.prejoin_mic_bar.clone();
    let prejoin_mic_test_btn = ctx.prejoin.prejoin_mic_test_btn.clone();
    let prejoin_picture = ctx.prejoin.prejoin_picture.clone();
    let prejoin_placeholder = ctx.prejoin.prejoin_placeholder.clone();
    let share_start_mode_dropdown = ctx.settings.share_start_mode_dropdown.clone();
    let pinned_layout_dropdown = ctx.settings.pinned_layout_dropdown.clone();
    let presenter_dock_btn = ctx.meeting.presenter_dock_btn.clone();
    let settings_br_duration_spin = ctx.settings.settings_br_duration_spin.clone();
    let settings_br_rooms_spin = ctx.settings.settings_br_rooms_spin.clone();
    let share_btn = ctx.meeting.share_btn.clone();
    let share_screen_audio_check = ctx.settings.share_screen_audio_check.clone();
    let show_sidebar_check = ctx.header.show_sidebar_check.clone();
    let sidebar = ctx.meeting.sidebar.clone();
    let sidebar_dock_btn = ctx.meeting.sidebar_dock_btn.clone();
    let sidebar_stack = ctx.meeting.sidebar_stack.clone();
    let sidebar_title = ctx.meeting.sidebar_title.clone();
    let simulcast_check = ctx.settings.simulcast_check.clone();
    let speaker_dropdown = ctx.settings.speaker_dropdown.clone();
    let speaker_targets = ctx.settings.speaker_targets.clone();
    let test_mic_btn = ctx.settings.test_mic_btn.clone();
    let test_speaker_btn = ctx.settings.test_speaker_btn.clone();
    let app = ctx.app.clone();
    let window = ctx.window.clone();

    {
        let sidebar_pw = sidebar.clone();
        let sidebar_stack_pw = sidebar_stack.clone();
        let sidebar_title_pw = sidebar_title.clone();
        let sidebar_dock_pw = sidebar_dock_btn.clone();
        let people_dock_pw = people_dock_btn.clone();
        let breakouts_dock_pw = breakouts_dock_btn.clone();
        let polls_dock_pw = polls_dock_btn.clone();
        let show_sidebar_pw = show_sidebar_check.clone();
        let chat_scroll_pw = ctx.meeting.chat_scroll.clone();
        let chat_list_pw = ctx.meeting.chat_list.clone();
        let media_pw_chat = Rc::downgrade(&media);
        let pw = crate::presenter_window::PresenterWindow::new(
            Rc::clone(&media),
            window.clone(),
            &ctx.meeting.stage_container,
            mic_btn.clone(),
            cam_btn.clone(),
            share_btn.clone(),
            move || {
                let Some(media_pw_chat) = media_pw_chat.upgrade() else {
                    return;
                };
                // Switch tab BEFORE opening sidebar so `show_sidebar_pw` does not momentarily
                // activate `"polls"` and erase `has_unread_poll`.
                let was_open = show_sidebar_pw.is_active();
                let already_on_chat =
                    was_open && sidebar_stack_pw.visible_child_name().as_deref() == Some("chat");
                sidebar_stack_pw.set_visible_child_name("chat");
                if !was_open {
                    show_sidebar_pw.set_active(true);
                    return;
                }
                let (count, has_unread_poll, first_unread_row, had_unread) = {
                    let mut m = media_pw_chat.borrow_mut();
                    let had = m.unread_chat_count > 0;
                    m.unread_chat_count = 0;
                    if let Some(ref pw_inner) = m.presenter_window {
                        pw_inner.sync_control_states(&m);
                    }
                    (
                        m.participant_meta.len(),
                        m.has_unread_poll,
                        m.first_unread_chat_row.take(),
                        had,
                    )
                };
                sync_drawer_ui(
                    &sidebar_pw,
                    &sidebar_stack_pw,
                    &sidebar_title_pw,
                    &sidebar_dock_pw,
                    &people_dock_pw,
                    true,
                    "chat",
                    count,
                    0,
                );
                // If Chat was already the active tab when `restore_and_present_main_window`
                // showed `main_window`, `window.connect_visible_notify` already consumed
                // `first_unread_chat_row` and queued the exact unread scroll — don't overwrite it!
                if !already_on_chat || had_unread {
                    crate::chat::scroll_chat_on_open(
                        &chat_scroll_pw,
                        &chat_list_pw,
                        first_unread_row,
                        had_unread,
                    );
                }
                set_dock_btn_state(
                    &breakouts_dock_pw,
                    "view-grid-symbolic",
                    &tr("dock.rooms"),
                    DockStyle::Normal,
                );
                let polls_lbl = if has_unread_poll {
                    format!("{} •", tr("dock.polls"))
                } else {
                    tr("dock.polls")
                };
                set_dock_btn_state(
                    &polls_dock_pw,
                    "view-list-symbolic",
                    &polls_lbl,
                    if has_unread_poll {
                        DockStyle::Unread
                    } else {
                        DockStyle::Normal
                    },
                );
            },
        );
        crate::theme::apply_window_appearance(pw.window(), window.has_css_class("conflux-dark"));
        media.borrow_mut().presenter_window = Some(pw);
    }
    {
        let media_pl = Rc::clone(&media);
        pinned_layout_dropdown.connect_selected_notify(move |dd| {
            let key = match dd.selected() {
                1 => "top_strip",
                2 => "strip_left",
                3 => "side_by_side",
                4 => "focus",
                _ => "speaker",
            };
            let mut m = media_pl.borrow_mut();
            m.settings.pinned_layout = key.to_string();
            if m.persist_settings {
                m.settings.save();
            }
        });
    }
    {
        let media_pc = Rc::clone(&media);
        share_start_mode_dropdown.connect_selected_notify(move |dd| {
            let key = match dd.selected() {
                1 => "full_window",
                2 => "minimal",
                _ => "auto",
            };
            let mut m = media_pc.borrow_mut();
            m.settings.share_start_mode = key.to_string();
            m.settings.presenter_window_on_share = key != "full_window";
            if m.persist_settings {
                m.settings.save();
            }
        });
    }
    {
        let media_sa = Rc::clone(&media);
        let rt_sa = Arc::clone(&ctx.rt);
        share_screen_audio_check.connect_toggled(move |b| {
            let mut m = media_sa.borrow_mut();
            let active = b.is_active();
            m.settings.share_screen_audio = active;
            if m.persist_settings {
                m.settings.save();
            }
            if m.is_local_screen_sharing() {
                let effective_audio = if active {
                    m.start_screen_audio()
                } else {
                    m.stop_screen_audio_async(&rt_sa);
                    false
                };
                if let Some(ref cmd_tx) = m.webrtc_cmd_tx {
                    let (sw, sh) = m.active_screencast_dimensions();
                    let _ =
                        cmd_tx.try_send(conflux_core::WebRtcMediaCommand::SetScreenShareActive {
                            active: true,
                            width: sw,
                            height: sh,
                            has_audio: effective_audio,
                        });
                }
                if let Some(ref pw) = m.presenter_window {
                    pw.sync_control_states(&m);
                }
            }
        });
    }
    {
        let media_sim = Rc::clone(&media);
        let preview_pic_sim = local_preview_picture.clone();
        let preview_frame_sim = local_preview_frame.clone();
        let cam_btn_sim = cam_btn.clone();
        simulcast_check.connect_toggled(move |b| {
            let mut m = media_sim.borrow_mut();
            let active = b.is_active();
            if m.settings.simulcast_enabled == active {
                return;
            }
            m.settings.simulcast_enabled = active;
            if m.persist_settings {
                m.settings.save();
            }
            if m.webrtc_video_tx.is_some()
                && m.webrtc_simulcast_rids.len() >= 2
                && !hot_switch_camera_device(&mut m, &preview_pic_sim, &preview_frame_sim)
            {
                set_dock_btn_state(
                    &cam_btn_sim,
                    "camera-disabled-symbolic",
                    &tr("dock.camera"),
                    DockStyle::Danger,
                );
                if let Some(ref pw) = m.presenter_window {
                    pw.sync_control_states(&m);
                }
            }
        });
    }
    {
        let media_res = Rc::clone(&media);
        let preview_pic_res = local_preview_picture.clone();
        let preview_frame_res = local_preview_frame.clone();
        let cam_btn_res = cam_btn.clone();
        cam_res_dropdown.connect_selected_notify(move |dd| {
            let idx = dd.selected() as usize;
            let Some(&preset) = conflux_media::CameraResolutionPreset::ALL.get(idx) else {
                return;
            };
            conflux_media::set_camera_resolution_preset(preset);
            let mut m = media_res.borrow_mut();
            if m.settings.camera_resolution == preset.as_key() {
                return;
            }
            m.settings.camera_resolution = preset.as_key().to_string();
            if m.persist_settings {
                m.settings.save();
            }
            if (m.webrtc_video_tx.is_some() || m.srtp_video_tx.is_some())
                && !hot_switch_camera_device(&mut m, &preview_pic_res, &preview_frame_res)
            {
                set_dock_btn_state(
                    &cam_btn_res,
                    "camera-disabled-symbolic",
                    &tr("dock.camera"),
                    DockStyle::Danger,
                );
                if let Some(ref pw) = m.presenter_window {
                    pw.sync_control_states(&m);
                }
            }
        });
    }
    {
        let media_codec = Rc::clone(&media);
        let stack_codec = ctx.stack.clone();
        let ui_tx_codec = ctx.ui_tx.clone();
        video_codec_dropdown.connect_selected_notify(move |dd| {
            let idx = dd.selected() as usize;
            let Some(&policy) =
                conflux_media::WebRtcVideoCodecPolicy::ALL_SETTING_POLICIES.get(idx)
            else {
                return;
            };
            conflux_media::set_user_video_codec_policy(policy);
            let mut m = media_codec.borrow_mut();
            let key = policy.as_setting_key();
            if m.settings.video_codec_preference == key {
                return;
            }
            m.settings.video_codec_preference = key.to_string();
            if m.persist_settings {
                m.settings.save();
            }
            if stack_codec.visible_child_name().as_deref() == Some("meeting") {
                let _ = ui_tx_codec.try_send(UiMsg::ActionErrorToast(tr(
                    "settings.video_codec_next_call_hint",
                )));
            }
        });
    }
    {
        let media_ns = Rc::clone(&media);
        let ctx_ns = Rc::downgrade(ctx);
        ns_dropdown.connect_selected_notify(move |dd| {
            let idx = dd.selected() as usize;
            let Some(&mode) = ns_modes.get(idx) else {
                return;
            };
            let mic_lost = {
                let mut m = media_ns.borrow_mut();
                let prev_mode = m
                    .audio_dsp
                    .read()
                    .map(|c| c.noise_suppression)
                    .unwrap_or(NoiseSuppressionMode::AiStudio);
                if prev_mode == mode {
                    return;
                }
                if let Ok(mut cfg) = m.audio_dsp.write() {
                    cfg.noise_suppression = mode;
                }
                m.settings.noise_suppression = mode.as_key().to_string();
                if m.persist_settings {
                    m.settings.save();
                }
                // Switching to/from WebRTC Standard NS requires rebuilding webrtcdsp;
                // switching between AI Studio (DeepFilterNet3), AI Fast (RNNoise), and Off is instant in-place!
                m.can_audio
                    && (prev_mode == NoiseSuppressionMode::Standard
                        || mode == NoiseSuppressionMode::Standard)
                    && !hot_switch_audio_devices_selective(&mut m, true, false)
                    && m.webrtc_mic.is_none()
                    && m.srtp_audio.is_none()
            };
            if mic_lost && let Some(c) = ctx_ns.upgrade() {
                notify_mic_switch_failed(&c);
            }
        });
    }
    {
        let media_aec = Rc::clone(&media);
        let ctx_aec = Rc::downgrade(ctx);
        aec_check.connect_toggled(move |b| {
            let mic_lost = {
                let mut m = media_aec.borrow_mut();
                let enabled = b.is_active();
                if let Ok(mut cfg) = m.audio_dsp.write() {
                    cfg.echo_cancellation = enabled;
                }
                m.settings.echo_cancellation = enabled;
                if m.persist_settings {
                    m.settings.save();
                }
                m.can_audio
                    && !hot_switch_audio_devices_selective(&mut m, true, false)
                    && m.webrtc_mic.is_none()
                    && m.srtp_audio.is_none()
            };
            if mic_lost && let Some(c) = ctx_aec.upgrade() {
                notify_mic_switch_failed(&c);
            }
        });
    }
    {
        let media_agc = Rc::clone(&media);
        let ctx_agc = Rc::downgrade(ctx);
        agc_check.connect_toggled(move |b| {
            let mic_lost = {
                let mut m = media_agc.borrow_mut();
                let enabled = b.is_active();
                if let Ok(mut cfg) = m.audio_dsp.write() {
                    cfg.auto_gain_control = enabled;
                }
                m.settings.auto_gain_control = enabled;
                if m.persist_settings {
                    m.settings.save();
                }
                m.can_audio
                    && !hot_switch_audio_devices_selective(&mut m, true, false)
                    && m.webrtc_mic.is_none()
                    && m.srtp_audio.is_none()
            };
            if mic_lost && let Some(c) = ctx_agc.upgrade() {
                notify_mic_switch_failed(&c);
            }
        });
    }
    {
        let media_hw = Rc::clone(&media);
        let lp_pic_hw = local_preview_picture.clone();
        let lp_frame_hw = local_preview_frame.clone();
        let cam_btn_hw = cam_btn.clone();
        let hw_hint_lbl = hw_accel_hint.clone();
        hw_accel_check.connect_toggled(move |b| {
            let enabled = b.is_active();
            conflux_media::set_hw_accel_enabled(enabled);
            let hint = conflux_media::try_cached_active_summary_label()
                .unwrap_or_else(|| "Detecting GPU…".to_string());
            hw_hint_lbl.set_text(&format!("GPU: {hint}"));
            let mut m = media_hw.borrow_mut();
            m.settings.hardware_acceleration = enabled;
            if m.persist_settings {
                m.settings.save();
            }
            if !hot_switch_camera_device(&mut m, &lp_pic_hw, &lp_frame_hw) {
                set_dock_btn_state(
                    &cam_btn_hw,
                    "camera-disabled-symbolic",
                    &tr("dock.camera"),
                    DockStyle::Danger,
                );
                if let Some(ref pw) = m.presenter_window {
                    pw.sync_control_states(&m);
                }
            }
        });
    }
    shortcuts::wire_shortcuts(ctx);
    // Wire Settings -> Notifications toggles & Test Sound button
    {
        let wire_notif_check = |chk: &CheckButton, updater: fn(&mut NotificationSettings, bool)| {
            let media_n = Rc::clone(&media);
            chk.connect_toggled(move |b| {
                let mut m = media_n.borrow_mut();
                updater(&mut m.settings.notifications, b.is_active());
                if m.persist_settings {
                    m.settings.save();
                }
            });
        };
        wire_notif_check(&notif_sound_check, |n, v| n.sound_enabled = v);
        wire_notif_check(&notif_desktop_check, |n, v| n.desktop_enabled = v);
        wire_notif_check(&notif_unfocused_check, |n, v| n.only_when_unfocused = v);
        wire_notif_check(&notif_chat_check, |n, v| n.on_chat = v);
        wire_notif_check(&notif_join_check, |n, v| n.on_participant_join_leave = v);
        wire_notif_check(&notif_hand_check, |n, v| n.on_hand_raised = v);
        wire_notif_check(&notif_lobby_check, |n, v| n.on_lobby_event = v);
        wire_notif_check(&notif_conn_check, |n, v| n.on_connection_change = v);
        let media_ntest = Rc::clone(&media);
        notif_test_btn.connect_clicked(move |_| {
            let spk = media_ntest.borrow().selected_speaker.clone();
            play_sound_cue(spk.as_deref(), NotificationSound::Chat);
        });
    }
    {
        let media_lang = Rc::clone(&media);
        let restart_hint = lang_restart_hint.clone();
        let startup_lang = crate::i18n::current_language();
        lang_dropdown.connect_selected_notify(move |dd| {
            let idx = dd.selected() as usize;
            if let Some(&code) = lang_codes.get(idx) {
                // Do NOT mutate live ACTIVE_LANG mid-session (prevents mixed-language Franken-UI);
                // persist the preference and show the restart hint only when it differs from startup.
                let resolved = crate::i18n::resolve_from_setting(code);
                let mut m = media_lang.borrow_mut();
                m.settings.language = code.to_string();
                if m.persist_settings {
                    m.settings.save();
                }
                if resolved != startup_lang {
                    restart_hint.set_text(&crate::i18n::tr_for(
                        resolved,
                        "settings.language_restart_hint",
                    ));
                    restart_hint.set_visible(true);
                } else {
                    restart_hint.set_visible(false);
                }
            }
        });
    }
    {
        let media_pd = Rc::clone(&media);
        let win_pd = window.clone();
        let app_pd = app.clone();
        presenter_dock_btn.connect_clicked(move |_| {
            let pw_visible = media_pd
                .borrow()
                .presenter_window
                .as_ref()
                .map(|pw| (Rc::clone(pw), pw.is_visible()));
            if let Some((pw, is_vis)) = pw_visible {
                if is_vis {
                    crate::presenter_window::restore_main_window_if_hidden(&media_pd, &win_pd);
                    pw.hide();
                } else {
                    crate::presenter_window::enter_minimal_presenter_mode(
                        &media_pd, &app_pd, &win_pd, false,
                    );
                }
            }
        });
    }
    breakout_room_count_spin.set_value(f64::from(
        media.borrow().settings.breakout_default_rooms.clamp(1, 24),
    ));
    {
        let media_br = Rc::clone(&media);
        let spin_sync = breakout_room_count_spin.clone();
        let tpl_dd = ctx.meeting.breakout_template_dropdown.clone();
        settings_br_rooms_spin.connect_value_changed(move |s| {
            let val = s.value_as_int().clamp(1, 24) as u32;
            // Don't silently overwrite an actively selected saved breakout template.
            if tpl_dd.selected() == 0 {
                spin_sync.set_value(f64::from(val));
            }
            let mut m = media_br.borrow_mut();
            m.settings.breakout_default_rooms = val;
            if m.persist_settings {
                m.settings.save();
            }
        });
    }
    {
        let media_mv = Rc::clone(&media);
        let stage_mv = ctx.meeting.stage_container.clone();
        let screen_mv = ctx.meeting.video_picture.clone();
        let pip_mv = ctx.meeting.local_preview_frame.clone();
        let layout_mv = ctx.header.layout_btn.clone();
        ctx.settings
            .max_videos_per_page_spin
            .connect_value_changed(move |s| {
                let val = s.value_as_int().clamp(1, 25) as u32;
                {
                    let mut m = media_mv.borrow_mut();
                    if m.settings.max_videos_per_page == val {
                        return;
                    }
                    m.settings.max_videos_per_page = val;
                    m.stage_page = 0;
                    if m.persist_settings {
                        m.settings.save();
                    }
                }
                rebuild_stage(&stage_mv, &screen_mv, &pip_mv, &media_mv, &layout_mv);
                crate::presenter_window::refresh_presenter_window(&media_mv);
            });
    }
    {
        let media_br = Rc::clone(&media);
        let dur_sync = ctx.meeting.breakout_duration_spin.clone();
        settings_br_duration_spin.connect_value_changed(move |s| {
            let val = s.value_as_int().clamp(0, 1440) as u32;
            dur_sync.set_value(f64::from(val));
            let mut m = media_br.borrow_mut();
            m.settings.breakout_default_minutes = val;
            if m.persist_settings {
                m.settings.save();
            }
        });
    }

    // Devices popover: Test Mic level monitor & Test Speaker chime (synced with Green Room!)
    {
        let ctx_tm = Rc::downgrade(ctx);
        let test_mic_c = test_mic_btn.clone();
        let prejoin_test_c = prejoin_mic_test_btn.clone();
        let mic_bar_c = mic_level_bar.clone();
        let prejoin_bar_c = prejoin_mic_bar.clone();
        test_mic_btn.connect_clicked(move |_| {
            let Some(c) = ctx_tm.upgrade() else {
                return;
            };
            let was_explicit_test = {
                let m = c.media.borrow();
                m.mic_monitor.is_some() && !m.mic_monitor_is_auto_prejoin
            };
            if was_explicit_test {
                {
                    let mut m = c.media.borrow_mut();
                    m.mic_monitor = None;
                    m.mic_monitor_is_auto_prejoin = false;
                }
                mic_bar_c.set_fraction(0.0);
                prejoin_bar_c.set_fraction(0.0);
                test_mic_c.set_label(&tr("settings.test_mic"));
                prejoin_test_c.set_label(&tr("prejoin.mic_test"));
                if c.stack.visible_child_name().as_deref() == Some("join") {
                    c.ensure_prejoin_mic_monitor();
                }
                return;
            }
            let res = {
                let mut m = c.media.borrow_mut();
                m.mic_monitor = None;
                m.mic_monitor_is_auto_prejoin = false;
                MicLevelMonitor::new_with_dsp(m.selected_mic.as_deref(), Arc::clone(&m.audio_dsp))
            };
            match res {
                Ok(mon) => {
                    c.media.borrow_mut().mic_monitor = Some(mon);
                    test_mic_c.set_label(&tr("prejoin.mic_test_stop"));
                    prejoin_test_c.set_label(&tr("prejoin.mic_test_stop"));
                }
                Err(e) => {
                    error!(error = %e, "Failed to start MicLevelMonitor");
                    let msg = format!("{}: {e}", tr("media.mic_switch_failed"));
                    if c.stack.visible_child_name().as_deref() == Some("meeting") {
                        c.show_toast(&msg, 4);
                    } else {
                        crate::prejoin_view::set_join_status_error(&c.prejoin.join_status, &msg);
                    }
                }
            }
        });
    }
    {
        let media_ts = Rc::clone(&media);
        test_speaker_btn.connect_clicked(move |_| {
            let target = media_ts.borrow().selected_speaker.clone();
            play_test_chime(target.as_deref());
        });
    }

    // Settings dialog media-test lifecycle (owned alongside Test Mic / Test Video controls):
    // - Switching away from Settings -> Video stops `settings_test_video`.
    // - Closing Settings stops `settings_test_video` and stops `mic_monitor` unless the user is
    //   on the Join screen (where the always-on Pre-Join mic meter remains live).
    {
        let media_tab = Rc::clone(&media);
        let test_vid_btn_tab = ctx.settings.test_video_btn.clone();
        let test_vid_prev_tab = ctx.settings.test_video_preview.clone();
        ctx.settings
            .stack
            .connect_visible_child_name_notify(move |st| {
                if st.visible_child_name().as_deref() != Some("video")
                    && media_tab.borrow_mut().settings_test_video.take().is_some()
                {
                    test_vid_prev_tab.set_paintable(None::<&gdk::Paintable>);
                    test_vid_prev_tab.set_visible(false);
                    test_vid_btn_tab.set_label(&tr("settings.test_video"));
                }
            });

        let ctx_close = Rc::downgrade(ctx);
        let test_mic_close = test_mic_btn.clone();
        let prejoin_test_close = prejoin_mic_test_btn.clone();
        let mic_bar_close = mic_level_bar.clone();
        let prejoin_bar_close = prejoin_mic_bar.clone();
        let test_vid_btn_close = ctx.settings.test_video_btn.clone();
        let test_vid_prev_close = ctx.settings.test_video_preview.clone();
        let br_dur_close = settings_br_duration_spin.clone();
        let br_rooms_close = settings_br_rooms_spin.clone();
        let max_vids_close = ctx.settings.max_videos_per_page_spin.clone();
        ctx.settings.window.connect_close_request(move |_| {
            // Commit any typed-but-unblurred SpinButton edits before closing Settings.
            br_dur_close.update();
            br_rooms_close.update();
            max_vids_close.update();
            let Some(c) = ctx_close.upgrade() else {
                return glib::Propagation::Proceed;
            };
            let on_join = c.stack.visible_child_name().as_deref() == Some("join");
            let restore_prejoin = {
                let mut m = c.media.borrow_mut();
                let stop_mic =
                    (!on_join || !m.mic_monitor_is_auto_prejoin) && m.mic_monitor.take().is_some();
                if stop_mic {
                    m.mic_monitor_is_auto_prejoin = false;
                    mic_bar_close.set_fraction(0.0);
                    prejoin_bar_close.set_fraction(0.0);
                    test_mic_close.set_label(&tr("settings.test_mic"));
                    prejoin_test_close.set_label(&tr("prejoin.mic_test"));
                }
                if m.settings_test_video.take().is_some() {
                    test_vid_prev_close.set_paintable(None::<&gdk::Paintable>);
                    test_vid_prev_close.set_visible(false);
                    test_vid_btn_close.set_label(&tr("settings.test_video"));
                }
                on_join && stop_mic
            };
            if restore_prejoin {
                c.ensure_prejoin_mic_monitor();
            }
            glib::Propagation::Proceed
        });
    }

    // Wire device dropdown selections into MediaState + live mid-call hot-switching
    let suppress_device_sync = Rc::clone(&ctx.settings.suppress_device_sync);
    {
        let ctx_mic_dd = Rc::downgrade(ctx);
        let suppress = Rc::clone(&suppress_device_sync);
        let test_mic_dd = test_mic_btn.clone();
        let prejoin_mic_test_dd = prejoin_mic_test_btn.clone();
        let mic_bar_dd = mic_level_bar.clone();
        let prejoin_bar_dd = prejoin_mic_bar.clone();
        mic_dropdown.connect_selected_notify(move |dd| {
            if suppress.get() {
                return;
            }
            let Some(c) = ctx_mic_dd.upgrade() else {
                return;
            };
            let idx = dd.selected() as usize;
            let mic_lost = {
                let mut m = c.media.borrow_mut();
                m.selected_mic = mic_targets.borrow().get(idx).cloned().flatten();
                m.settings.selected_mic = m.selected_mic.clone();
                if m.persist_settings {
                    m.settings.save();
                }
                if m.mic_monitor.is_some() {
                    let was_auto = m.mic_monitor_is_auto_prejoin;
                    m.mic_monitor = None;
                    let mon_res = if was_auto {
                        MicLevelMonitor::new_raw(m.selected_mic.as_deref())
                    } else {
                        MicLevelMonitor::new_with_dsp(
                            m.selected_mic.as_deref(),
                            Arc::clone(&m.audio_dsp),
                        )
                    };
                    match mon_res {
                        Ok(mon) => {
                            m.mic_monitor = Some(mon);
                            m.mic_monitor_is_auto_prejoin = was_auto;
                        }
                        Err(e) => {
                            error!(error = %e, "Failed to hot-switch mic level monitor");
                            m.mic_monitor_is_auto_prejoin = false;
                            mic_bar_dd.set_fraction(0.0);
                            prejoin_bar_dd.set_fraction(0.0);
                            test_mic_dd.set_label(&tr("settings.test_mic"));
                            prejoin_mic_test_dd.set_label(&tr("prejoin.mic_test"));
                        }
                    }
                }
                m.can_audio
                    && !hot_switch_audio_devices_selective(&mut m, true, false)
                    && m.webrtc_mic.is_none()
                    && m.srtp_audio.is_none()
            };
            if mic_lost {
                notify_mic_switch_failed(&c);
            }
        });
    }
    {
        let media = Rc::clone(&media);
        let suppress = Rc::clone(&suppress_device_sync);
        let c = Rc::clone(ctx);
        speaker_dropdown.connect_selected_notify(move |dd| {
            if suppress.get() {
                return;
            }
            let idx = dd.selected() as usize;
            let mic_lost = {
                let mut m = media.borrow_mut();
                m.selected_speaker = speaker_targets.borrow().get(idx).cloned().flatten();
                m.settings.selected_speaker = m.selected_speaker.clone();
                if m.persist_settings {
                    m.settings.save();
                }
                let switched = hot_switch_audio_devices_selective(&mut m, false, true);
                m.can_audio && !switched && m.webrtc_mic.is_none() && m.srtp_audio.is_none()
            };
            if mic_lost {
                notify_mic_switch_failed(&c);
            }
        });
    }
    {
        let media = Rc::clone(&media);
        let suppress = Rc::clone(&suppress_device_sync);
        let local_preview_pic_c = local_preview_picture.clone();
        let local_preview_frm_c = local_preview_frame.clone();
        let prejoin_pic_c = prejoin_picture.clone();
        let prejoin_ph_c = prejoin_placeholder.clone();
        let prejoin_cam_dd = prejoin_cam_btn.clone();
        let cam_btn_dd = cam_btn.clone();
        camera_dropdown.connect_selected_notify(move |dd| {
            if suppress.get() {
                return;
            }
            let idx = dd.selected() as usize;
            let mut m = media.borrow_mut();
            m.selected_camera = camera_targets.borrow().get(idx).cloned().flatten();
            m.settings.selected_camera = m.selected_camera.clone();
            if m.persist_settings {
                m.settings.save();
            }
            if m.prejoin_video.is_some() {
                m.prejoin_video = None;
                match VideoPipeline::new_with_device_and_effect(
                    VideoSource::Webcam,
                    m.selected_camera.as_deref(),
                    Some(Arc::clone(&m.background_effect)),
                ) {
                    Ok(v) => {
                        let paintable = crate::video_paintable::coalesce_video_paintable(
                            v.sink_element().property::<gdk::Paintable>("paintable"),
                        );
                        prejoin_pic_c.set_paintable(Some(&paintable));
                        if v.start().is_ok() {
                            prejoin_ph_c.set_visible(false);
                            m.prejoin_video = Some(v);
                        } else {
                            m.prejoin_cam_wanted = false;
                            prejoin_pic_c.set_paintable(None::<&gdk::Paintable>);
                            prejoin_ph_c.set_visible(true);
                            set_dock_btn_state(
                                &prejoin_cam_dd,
                                "camera-disabled-symbolic",
                                &tr("prejoin.camera_off"),
                                DockStyle::Danger,
                            );
                        }
                    }
                    Err(e) => {
                        error!(error = %e, "Failed to hot-switch pre-join camera");
                        m.prejoin_cam_wanted = false;
                        prejoin_pic_c.set_paintable(None::<&gdk::Paintable>);
                        prejoin_ph_c.set_visible(true);
                        set_dock_btn_state(
                            &prejoin_cam_dd,
                            "camera-disabled-symbolic",
                            &tr("prejoin.camera_off"),
                            DockStyle::Danger,
                        );
                    }
                }
            }
            if !hot_switch_camera_device(&mut m, &local_preview_pic_c, &local_preview_frm_c) {
                set_dock_btn_state(
                    &cam_btn_dd,
                    "camera-disabled-symbolic",
                    &tr("dock.camera"),
                    DockStyle::Danger,
                );
                if let Some(ref pw) = m.presenter_window {
                    pw.sync_control_states(&m);
                }
            }
        });
    }
    background::wire_background_settings(ctx);
    segmentation_ui::wire_segmentation_settings(ctx);
    background_rules_ui::wire_bg_rules_ui(ctx);
}

fn notify_mic_switch_failed(ctx: &AppContext) {
    {
        let mut m = ctx.media.borrow_mut();
        m.ptt_active = false;
        m.sync_webrtc_server_mic_mute();
        m.stop_screen_audio_async(&ctx.rt);
        if let Some(ref pw) = m.presenter_window {
            pw.sync_control_states(&m);
        }
    }
    set_dock_btn_state(
        &ctx.meeting.mic_btn,
        "microphone-disabled-symbolic",
        &tr("dock.muted"),
        DockStyle::Danger,
    );
    if ctx.stack.visible_child_name().as_deref() == Some("meeting") {
        ctx.show_toast(&tr("media.mic_switch_failed"), 5);
    } else {
        crate::prejoin_view::set_join_status_error(
            &ctx.prejoin.join_status,
            &tr("media.mic_switch_failed"),
        );
    }
}
