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
    NoiseSuppressionMode, NotificationSound, RdpFrame, RemoteVideoStream, ScreenCaptureSource,
    SrtpAudioTransport, SrtpEndpointConfig, SrtpVideoSender, VideoPipeline, VideoSource,
    WebRtcAudioPlayer, WebRtcMicSender, WebRtcVideoDecoderTile, WebRtcVideoSender, play_sound_cue,
    play_test_chime, request_wayland_screencast,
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

pub(crate) fn wire_settings(ctx: &Rc<AppContext>) {
    let aec_check = ctx.settings.aec_check.clone();
    let agc_check = ctx.settings.agc_check.clone();
    let bg_browse_btn = ctx.settings.bg_browse_btn.clone();
    let bg_custom_radio = ctx.settings.bg_custom_radio.clone();
    let bg_grad_radio = ctx.settings.bg_grad_radio.clone();
    let bg_off_radio = ctx.settings.bg_off_radio.clone();
    let bg_office_radio = ctx.settings.bg_office_radio.clone();
    let bg_soft_radio = ctx.settings.bg_soft_radio.clone();
    let bg_strong_radio = ctx.settings.bg_strong_radio.clone();
    let bg_studio_radio = ctx.settings.bg_studio_radio.clone();
    let breakout_room_count_spin = ctx.meeting.breakout_room_count_spin.clone();
    let breakouts_dock_btn = ctx.meeting.breakouts_dock_btn.clone();
    let cam_btn = ctx.meeting.cam_btn.clone();
    let cam_res_dropdown = ctx.settings.cam_res_dropdown.clone();
    let camera_dropdown = ctx.settings.camera_dropdown.clone();
    let camera_targets = ctx.settings.camera_targets.clone();
    let capturing_shortcut = Rc::clone(&ctx.capturing_shortcut);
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
    let prejoin_bg_dropdown = ctx.prejoin.prejoin_bg_dropdown.clone();
    let prejoin_cam_btn = ctx.prejoin.prejoin_cam_btn.clone();
    let prejoin_mic_bar = ctx.prejoin.prejoin_mic_bar.clone();
    let prejoin_mic_test_btn = ctx.prejoin.prejoin_mic_test_btn.clone();
    let prejoin_picture = ctx.prejoin.prejoin_picture.clone();
    let prejoin_placeholder = ctx.prejoin.prejoin_placeholder.clone();
    let presenter_companion_check = ctx.settings.presenter_companion_check.clone();
    let presenter_dock_btn = ctx.meeting.presenter_dock_btn.clone();
    let settings_br_duration_spin = ctx.settings.settings_br_duration_spin.clone();
    let settings_br_rooms_spin = ctx.settings.settings_br_rooms_spin.clone();
    let settings_stack = ctx.settings.stack.clone();
    let settings_window = ctx.settings.window.clone();
    let share_btn = ctx.meeting.share_btn.clone();
    let share_screen_audio_check = ctx.settings.share_screen_audio_check.clone();
    let shortcut_buttons = ctx.settings.shortcut_buttons.clone();
    let shortcuts_reset_btn = ctx.settings.shortcuts_reset_btn.clone();
    let show_sidebar_check = ctx.header.show_sidebar_check.clone();
    let sidebar = ctx.meeting.sidebar.clone();
    let sidebar_dock_btn = ctx.meeting.sidebar_dock_btn.clone();
    let sidebar_stack = ctx.meeting.sidebar_stack.clone();
    let sidebar_title = ctx.meeting.sidebar_title.clone();
    let simulcast_check = ctx.settings.simulcast_check.clone();
    let speaker_dropdown = ctx.settings.speaker_dropdown.clone();
    let speaker_targets = ctx.settings.speaker_targets.clone();
    let stats_keys_lbl = ctx.header.stats_keys_lbl.clone();
    let test_mic_btn = ctx.settings.test_mic_btn.clone();
    let test_speaker_btn = ctx.settings.test_speaker_btn.clone();
    let test_video_btn = ctx.settings.test_video_btn.clone();
    let test_video_preview = ctx.settings.test_video_preview.clone();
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
        let media_pw_chat = Rc::downgrade(&media);
        let pw = crate::presenter_window::PresenterWindow::new(
            Rc::clone(&media),
            window.clone(),
            mic_btn.clone(),
            cam_btn.clone(),
            share_btn.clone(),
            move || {
                let Some(media_pw_chat) = media_pw_chat.upgrade() else {
                    return;
                };
                // Switch tab BEFORE opening sidebar so `show_sidebar_pw` does not momentarily
                // activate `"polls"` and erase `has_unread_poll`.
                sidebar_stack_pw.set_visible_child_name("chat");
                show_sidebar_pw.set_active(true);
                let (count, has_unread_poll) = {
                    let mut m = media_pw_chat.borrow_mut();
                    m.unread_chat_count = 0;
                    if let Some(ref pw_inner) = m.presenter_window {
                        pw_inner.sync_control_states(&m);
                    }
                    (m.roster_participants.len(), m.has_unread_poll)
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
                set_dock_btn_state(
                    &breakouts_dock_pw,
                    "view-grid-symbolic",
                    &tr("dock.rooms"),
                    DockStyle::Normal,
                );
                let polls_lbl = if has_unread_poll {
                    "Polls •".to_string()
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
        media.borrow_mut().presenter_window = Some(pw);
    }
    {
        let media_pc = Rc::clone(&media);
        presenter_companion_check.connect_toggled(move |b| {
            let mut m = media_pc.borrow_mut();
            m.settings.presenter_window_on_share = b.is_active();
            if m.persist_settings {
                m.settings.save();
            }
        });
    }
    {
        let media_sa = Rc::clone(&media);
        share_screen_audio_check.connect_toggled(move |b| {
            let mut m = media_sa.borrow_mut();
            let active = b.is_active();
            m.settings.share_screen_audio = active;
            if m.persist_settings {
                m.settings.save();
            }
            let is_sharing = m.webrtc_screen_tx.is_some()
                || m.screen_capture.is_some()
                || m.screencast.is_some()
                || m.fake_screen_sharing;
            if is_sharing {
                let effective_audio = if active {
                    m.start_screen_audio()
                } else {
                    m.stop_screen_audio();
                    false
                };
                if let Some(ref cmd_tx) = m.webrtc_cmd_tx {
                    let (sw, sh) = m.rdp_resolution.unwrap_or((1280, 720));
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
                    "Camera",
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
                    "Camera",
                    DockStyle::Danger,
                );
                if let Some(ref pw) = m.presenter_window {
                    pw.sync_control_states(&m);
                }
            }
        });
    }
    {
        let media_ns = Rc::clone(&media);
        ns_dropdown.connect_selected_notify(move |dd| {
            let idx = dd.selected() as usize;
            let Some(&mode) = ns_modes.get(idx) else {
                return;
            };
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
            if prev_mode == NoiseSuppressionMode::Standard || mode == NoiseSuppressionMode::Standard
            {
                let _ = hot_switch_audio_devices_selective(&mut m, true, false);
            }
        });
    }
    {
        let media_aec = Rc::clone(&media);
        aec_check.connect_toggled(move |b| {
            let mut m = media_aec.borrow_mut();
            let enabled = b.is_active();
            if let Ok(mut cfg) = m.audio_dsp.write() {
                cfg.echo_cancellation = enabled;
            }
            m.settings.echo_cancellation = enabled;
            if m.persist_settings {
                m.settings.save();
            }
            let _ = hot_switch_audio_devices_selective(&mut m, true, false);
        });
    }
    {
        let media_agc = Rc::clone(&media);
        agc_check.connect_toggled(move |b| {
            let mut m = media_agc.borrow_mut();
            let enabled = b.is_active();
            if let Ok(mut cfg) = m.audio_dsp.write() {
                cfg.auto_gain_control = enabled;
            }
            m.settings.auto_gain_control = enabled;
            if m.persist_settings {
                m.settings.save();
            }
            let _ = hot_switch_audio_devices_selective(&mut m, true, false);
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
            hw_hint_lbl.set_text(&format!("GPU: {}", conflux_media::active_summary_label()));
            let mut m = media_hw.borrow_mut();
            m.settings.hardware_acceleration = enabled;
            if m.persist_settings {
                m.settings.save();
            }
            if !hot_switch_camera_device(&mut m, &lp_pic_hw, &lp_frame_hw) {
                set_dock_btn_state(
                    &cam_btn_hw,
                    "camera-disabled-symbolic",
                    "Camera",
                    DockStyle::Danger,
                );
                if let Some(ref pw) = m.presenter_window {
                    pw.sync_control_states(&m);
                }
            }
        });
    }
    // Wire Settings -> Shortcuts live key capture, conflict resolution & Reset to Defaults
    // (using WeakRefs to buttons & settings_window so destroying settings_window breaks all cycles)
    {
        let shortcut_btns_weak: Rc<Vec<(ShortcutAction, glib::WeakRef<Button>)>> = Rc::new(
            shortcut_buttons
                .iter()
                .map(|(act, btn)| (*act, btn.downgrade()))
                .collect(),
        );
        let refresh_shortcut_labels = {
            let btns = Rc::clone(&shortcut_btns_weak);
            let cap = Rc::clone(&capturing_shortcut);
            let media_r = Rc::downgrade(&media);
            let stats_keys_r = stats_keys_lbl.downgrade();
            Rc::new(move || {
                let Some(media_rc) = media_r.upgrade() else {
                    return;
                };
                let active_cap = *cap.borrow();
                let cfg = media_rc.borrow().settings.shortcuts.clone();
                if let Some(lbl) = stats_keys_r.upgrade() {
                    lbl.set_text(&format_shortcut_hint(&cfg));
                }
                for (act, btn_weak) in btns.iter() {
                    let Some(btn) = btn_weak.upgrade() else {
                        continue;
                    };
                    if active_cap == Some(*act) {
                        btn.set_label(&tr("shortcuts.press_keys"));
                    } else {
                        let cur = act.get(&cfg);
                        if cur.is_empty() {
                            btn.set_label(&tr("shortcuts.disabled"));
                        } else {
                            btn.set_label(cur);
                        }
                    }
                }
            })
        };
        for (act, btn) in &shortcut_buttons {
            let cap_c = Rc::clone(&capturing_shortcut);
            let refresh_c = Rc::clone(&refresh_shortcut_labels);
            let action = *act;
            btn.connect_clicked(move |_| {
                let mut cur = cap_c.borrow_mut();
                if *cur == Some(action) {
                    *cur = None;
                } else {
                    *cur = Some(action);
                }
                drop(cur);
                refresh_c();
            });
        }
        {
            let media_rst = Rc::downgrade(&media);
            let cap_rst = Rc::clone(&capturing_shortcut);
            let refresh_rst = Rc::clone(&refresh_shortcut_labels);
            shortcuts_reset_btn.connect_clicked(move |_| {
                *cap_rst.borrow_mut() = None;
                if let Some(media_rc) = media_rst.upgrade() {
                    let mut m = media_rc.borrow_mut();
                    m.settings.shortcuts = ShortcutSettings::default();
                    if m.persist_settings {
                        m.settings.save();
                    }
                }
                refresh_rst();
            });
        }
        {
            let sw_key = settings_window.downgrade();
            let cap_key = Rc::clone(&capturing_shortcut);
            let media_key_s = Rc::downgrade(&media);
            let refresh_key = Rc::clone(&refresh_shortcut_labels);
            let sw_ctrl = EventControllerKey::new();
            // Capture phase ensures Space, Enter, and Tab are captured during shortcut rebinding
            // before the focused shortcut Button consumes them.
            sw_ctrl.set_propagation_phase(gtk4::PropagationPhase::Capture);
            sw_ctrl.connect_key_pressed(move |_, key, _, mods| {
                let maybe_action = *cap_key.borrow();
                if let Some(action) = maybe_action {
                    if key == gdk::Key::Escape {
                        *cap_key.borrow_mut() = None;
                        refresh_key();
                        return glib::Propagation::Stop;
                    }
                    if (key == gdk::Key::BackSpace || key == gdk::Key::Delete)
                        && crate::shortcuts::normalize_mods(mods).is_empty()
                    {
                        *cap_key.borrow_mut() = None;
                        if let Some(media_rc) = media_key_s.upgrade() {
                            let mut m = media_rc.borrow_mut();
                            action.set(&mut m.settings.shortcuts, String::new());
                            if m.persist_settings {
                                m.settings.save();
                            }
                        }
                        refresh_key();
                        return glib::Propagation::Stop;
                    }
                    if let Some(formatted) = format_binding(key, mods) {
                        *cap_key.borrow_mut() = None;
                        if let Some(media_rc) = media_key_s.upgrade() {
                            let mut m = media_rc.borrow_mut();
                            assign_binding_resolving_conflicts(
                                &mut m.settings.shortcuts,
                                action,
                                formatted,
                            );
                            if m.persist_settings {
                                m.settings.save();
                            }
                        }
                        refresh_key();
                        return glib::Propagation::Stop;
                    }
                    return glib::Propagation::Stop;
                }
                glib::Propagation::Proceed
            });
            settings_window.add_controller(sw_ctrl);

            // Bubble-phase Escape closes Settings only if no open DropDown popover consumed it.
            let sw_esc_ctrl = EventControllerKey::new();
            let sw_esc_win = sw_key;
            sw_esc_ctrl.connect_key_pressed(move |_, key, _, _| {
                if key == gdk::Key::Escape {
                    if let Some(sw) = sw_esc_win.upgrade() {
                        sw.close();
                    }
                    return glib::Propagation::Stop;
                }
                glib::Propagation::Proceed
            });
            settings_window.add_controller(sw_esc_ctrl);
        }
        // UX Fix #7: Cancel active shortcut capture if user switches Settings tabs or closes Settings
        {
            let cap_tab = Rc::clone(&capturing_shortcut);
            let refresh_tab = Rc::clone(&refresh_shortcut_labels);
            settings_stack.connect_visible_child_name_notify(move |_| {
                if cap_tab.borrow_mut().take().is_some() {
                    refresh_tab();
                }
            });
            let cap_close = Rc::clone(&capturing_shortcut);
            let refresh_close = Rc::clone(&refresh_shortcut_labels);
            let media_close = Rc::clone(&media);
            let test_mic_close = test_mic_btn.clone();
            let prejoin_test_close = prejoin_mic_test_btn.clone();
            let mic_bar_close = mic_level_bar.clone();
            let prejoin_bar_close = prejoin_mic_bar.clone();
            let test_vid_btn_close = test_video_btn.clone();
            let test_vid_prev_close = test_video_preview.clone();
            settings_window.connect_close_request(move |_| {
                if cap_close.borrow_mut().take().is_some() {
                    refresh_close();
                }
                // Stop active MicLevelMonitor & Test Local Video preview when Settings dialog closes
                let mut m = media_close.borrow_mut();
                if m.mic_monitor.take().is_some() {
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
                glib::Propagation::Proceed
            });
        }
    }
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
        presenter_dock_btn.connect_clicked(move |_| {
            let pw = media_pd.borrow().presenter_window.clone();
            if let Some(pw) = pw {
                if pw.is_visible() {
                    pw.hide();
                } else {
                    pw.show(&media_pd);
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
        settings_br_rooms_spin.connect_value_changed(move |s| {
            let val = s.value_as_int().clamp(1, 24) as u32;
            spin_sync.set_value(f64::from(val));
            let mut m = media_br.borrow_mut();
            m.settings.breakout_default_rooms = val;
            if m.persist_settings {
                m.settings.save();
            }
        });
    }
    {
        let media_br = Rc::clone(&media);
        settings_br_duration_spin.connect_value_changed(move |s| {
            let val = s.value_as_int().clamp(1, 180) as u32;
            let mut m = media_br.borrow_mut();
            m.settings.breakout_default_minutes = val;
            if m.persist_settings {
                m.settings.save();
            }
        });
    }

    // Devices popover: Test Mic level monitor & Test Speaker chime (synced with Green Room!)
    {
        let media_tm = Rc::clone(&media);
        let test_mic_c = test_mic_btn.clone();
        let prejoin_test_c = prejoin_mic_test_btn.clone();
        let mic_bar_c = mic_level_bar.clone();
        let prejoin_bar_c = prejoin_mic_bar.clone();
        test_mic_btn.connect_clicked(move |_| {
            let mut m = media_tm.borrow_mut();
            if m.mic_monitor.is_some() {
                m.mic_monitor = None;
                mic_bar_c.set_fraction(0.0);
                prejoin_bar_c.set_fraction(0.0);
                test_mic_c.set_label(&tr("settings.test_mic"));
                prejoin_test_c.set_label(&tr("prejoin.mic_test"));
                return;
            }
            match MicLevelMonitor::new_with_dsp(m.selected_mic.as_deref(), Arc::clone(&m.audio_dsp))
            {
                Ok(mon) => {
                    m.mic_monitor = Some(mon);
                    test_mic_c.set_label(&tr("prejoin.mic_test_stop"));
                    prejoin_test_c.set_label(&tr("prejoin.mic_test_stop"));
                }
                Err(e) => error!(error = %e, "Failed to start MicLevelMonitor"),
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

    // Wire device dropdown selections into MediaState + live mid-call hot-switching
    {
        let media = Rc::clone(&media);
        let test_mic_dd = test_mic_btn.clone();
        let prejoin_mic_test_dd = prejoin_mic_test_btn.clone();
        let mic_bar_dd = mic_level_bar.clone();
        let prejoin_bar_dd = prejoin_mic_bar.clone();
        mic_dropdown.connect_selected_notify(move |dd| {
            let idx = dd.selected() as usize;
            let mut m = media.borrow_mut();
            m.selected_mic = mic_targets.get(idx).cloned().flatten();
            m.settings.selected_mic = m.selected_mic.clone();
            if m.persist_settings {
                m.settings.save();
            }
            if m.mic_monitor.is_some() {
                m.mic_monitor = None;
                match MicLevelMonitor::new_with_dsp(
                    m.selected_mic.as_deref(),
                    Arc::clone(&m.audio_dsp),
                ) {
                    Ok(mon) => {
                        m.mic_monitor = Some(mon);
                    }
                    Err(e) => {
                        error!(error = %e, "Failed to hot-switch mic level monitor");
                        mic_bar_dd.set_fraction(0.0);
                        prejoin_bar_dd.set_fraction(0.0);
                        test_mic_dd.set_label(&tr("settings.test_mic"));
                        prejoin_mic_test_dd.set_label(&tr("prejoin.mic_test"));
                    }
                }
            }
            let _ = hot_switch_audio_devices_selective(&mut m, true, false);
        });
    }
    {
        let media = Rc::clone(&media);
        speaker_dropdown.connect_selected_notify(move |dd| {
            let idx = dd.selected() as usize;
            let mut m = media.borrow_mut();
            m.selected_speaker = speaker_targets.get(idx).cloned().flatten();
            m.settings.selected_speaker = m.selected_speaker.clone();
            if m.persist_settings {
                m.settings.save();
            }
            let _ = hot_switch_audio_devices_selective(&mut m, false, true);
        });
    }
    {
        let media = Rc::clone(&media);
        let local_preview_pic_c = local_preview_picture.clone();
        let local_preview_frm_c = local_preview_frame.clone();
        let prejoin_pic_c = prejoin_picture.clone();
        let prejoin_ph_c = prejoin_placeholder.clone();
        let prejoin_cam_dd = prejoin_cam_btn.clone();
        let cam_btn_dd = cam_btn.clone();
        camera_dropdown.connect_selected_notify(move |dd| {
            let idx = dd.selected() as usize;
            let mut m = media.borrow_mut();
            m.selected_camera = camera_targets.get(idx).cloned().flatten();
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
                        let paintable = v.sink_element().property::<gdk::Paintable>("paintable");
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
                    "Camera",
                    DockStyle::Danger,
                );
                if let Some(ref pw) = m.presenter_window {
                    pw.sync_control_states(&m);
                }
            }
        });
    }
    {
        let prejoin_bg_sync = prejoin_bg_dropdown.clone();
        let wire_bg = |btn: &CheckButton, eff: BackgroundEffect, dd_idx: u32| {
            let media = Rc::clone(&media);
            let dd = prejoin_bg_sync.clone();
            btn.connect_toggled(move |b| {
                if !b.is_active() {
                    return;
                }
                let mut m = media.borrow_mut();
                if let Ok(mut guard) = m.background_effect.write() {
                    *guard = eff.clone();
                }
                m.settings.background_effect = eff.as_key();
                if m.persist_settings {
                    m.settings.save();
                }
                drop(m);
                if dd.selected() != dd_idx {
                    dd.set_selected(dd_idx);
                }
            });
        };
        wire_bg(&bg_off_radio, BackgroundEffect::Off, 0);
        wire_bg(&bg_soft_radio, BackgroundEffect::SoftBlur, 1);
        wire_bg(&bg_strong_radio, BackgroundEffect::StrongBlur, 2);
        wire_bg(
            &bg_office_radio,
            BackgroundEffect::Preset(BackgroundPreset::ModernOffice),
            3,
        );
        wire_bg(
            &bg_studio_radio,
            BackgroundEffect::Preset(BackgroundPreset::WarmStudio),
            4,
        );
        wire_bg(
            &bg_grad_radio,
            BackgroundEffect::Preset(BackgroundPreset::MinimalGradient),
            5,
        );
    }
    {
        let media = Rc::clone(&media);
        let bg_browse_c = bg_browse_btn.clone();
        bg_custom_radio.connect_toggled(move |b| {
            if !b.is_active() {
                return;
            }
            let existing = BackgroundEffect::from_key(&media.borrow().settings.background_effect);
            if matches!(existing, BackgroundEffect::Image(_)) {
                let m = media.borrow();
                if let Ok(mut guard) = m.background_effect.write() {
                    *guard = existing;
                }
            } else {
                bg_browse_c.emit_clicked();
            }
        });
    }
    {
        let media = Rc::clone(&media);
        let win_c = settings_window.clone();
        let main_win_c = window.clone();
        let bg_custom_c = bg_custom_radio.clone();
        let prejoin_bg_dd_c = prejoin_bg_dropdown.clone();
        let bg_radios_revert = [
            bg_off_radio.clone(),
            bg_soft_radio.clone(),
            bg_strong_radio.clone(),
            bg_office_radio.clone(),
            bg_studio_radio.clone(),
            bg_grad_radio.clone(),
            bg_custom_radio.clone(),
        ];
        bg_browse_btn.connect_clicked(move |_| {
            let filter = gtk4::FileFilter::new();
            filter.set_name(Some("Images (PNG, JPEG, WebP)"));
            filter.add_mime_type("image/png");
            filter.add_mime_type("image/jpeg");
            filter.add_mime_type("image/webp");
            let filters = gio::ListStore::new::<gtk4::FileFilter>();
            filters.append(&filter);
            let dialog = gtk4::FileDialog::builder()
                .title("Choose Virtual Background Image")
                .filters(&filters)
                .build();
            let media_c = Rc::clone(&media);
            let custom_c = bg_custom_c.clone();
            let dd_c = prejoin_bg_dd_c.clone();
            let radios_c = bg_radios_revert.clone();
            let parent_win: gtk4::Window = if win_c.is_visible() {
                win_c.clone()
            } else {
                main_win_c.clone().upcast()
            };
            dialog.open(Some(&parent_win), gio::Cancellable::NONE, move |res| {
                if let Ok(file) = res
                    && let Some(path) = file.path()
                {
                    let eff = BackgroundEffect::Image(path);
                    let mut m = media_c.borrow_mut();
                    if let Ok(mut guard) = m.background_effect.write() {
                        *guard = eff.clone();
                    }
                    m.settings.background_effect = eff.as_key();
                    if m.persist_settings {
                        m.settings.save();
                    }
                    drop(m);
                    custom_c.set_active(true);
                    if dd_c.selected() != 6 {
                        dd_c.set_selected(6);
                    }
                } else {
                    // Cancelled: revert radio + dropdown back to the active BackgroundEffect
                    let cur_idx = match BackgroundEffect::from_key(
                        &media_c.borrow().settings.background_effect,
                    ) {
                        BackgroundEffect::Off => 0,
                        BackgroundEffect::SoftBlur => 1,
                        BackgroundEffect::StrongBlur => 2,
                        BackgroundEffect::Preset(BackgroundPreset::ModernOffice) => 3,
                        BackgroundEffect::Preset(BackgroundPreset::WarmStudio) => 4,
                        BackgroundEffect::Preset(BackgroundPreset::MinimalGradient) => 5,
                        BackgroundEffect::Image(_) => 6,
                    };
                    if let Some(r) = radios_c.get(cur_idx)
                        && !r.is_active()
                    {
                        r.set_active(true);
                    }
                    if dd_c.selected() != cur_idx as u32 {
                        dd_c.set_selected(cur_idx as u32);
                    }
                }
            });
        });
    }
}
