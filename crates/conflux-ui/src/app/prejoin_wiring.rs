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
    AppearanceMode, DockStyle, StatusKind, apply_appearance, set_dock_btn_state, set_header_status,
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

/// Extracts the URL-decoded `fullName` query parameter from a signed BigBlueButton `/api/join`
/// URL (only when `checksum=` is also present, since unsigned links allow custom names).
pub(crate) fn extract_signed_bbb_full_name(raw_url: &str) -> Option<String> {
    let query = raw_url.trim().split_once('?')?.1.split('#').next()?;
    let mut full_name: Option<String> = None;
    let mut has_checksum = false;
    for pair in query.split('&') {
        let Some((k, v)) = pair.split_once('=') else {
            continue;
        };
        if k.eq_ignore_ascii_case("fullName") && !v.is_empty() {
            full_name = Some(percent_decode_query_value(v));
        } else if k.eq_ignore_ascii_case("checksum") && !v.is_empty() {
            has_checksum = true;
        }
    }
    if has_checksum {
        full_name.filter(|s| !s.trim().is_empty())
    } else {
        None
    }
}

fn percent_decode_query_value(raw: &str) -> String {
    let bytes = raw.as_bytes();
    let mut out = Vec::with_capacity(bytes.len());
    let mut i = 0;
    while i < bytes.len() {
        if bytes[i] == b'+' {
            out.push(b' ');
            i += 1;
        } else if bytes[i] == b'%'
            && i + 2 < bytes.len()
            && let Ok(hex) = std::str::from_utf8(&bytes[i + 1..i + 3])
            && let Ok(b) = u8::from_str_radix(hex, 16)
        {
            out.push(b);
            i += 3;
        } else {
            out.push(bytes[i]);
            i += 1;
        }
    }
    String::from_utf8_lossy(&out).trim().to_string()
}

pub(crate) fn wire_prejoin(ctx: &Rc<AppContext>) {
    let active_appearance = Rc::clone(&ctx.active_appearance);
    let active_passphrase_mode = Rc::clone(&ctx.active_passphrase_mode);
    let appearance_dropdown = ctx.settings.appearance_dropdown.clone();
    let appearance_modes = ctx.settings.appearance_modes;
    let bg_custom_radio = ctx.settings.bg_custom_radio.clone();
    let bg_grad_radio = ctx.settings.bg_grad_radio.clone();
    let bg_off_radio = ctx.settings.bg_off_radio.clone();
    let bg_office_radio = ctx.settings.bg_office_radio.clone();
    let bg_soft_radio = ctx.settings.bg_soft_radio.clone();
    let bg_strong_radio = ctx.settings.bg_strong_radio.clone();
    let bg_studio_radio = ctx.settings.bg_studio_radio.clone();
    let diagnostics_hud = ctx.meeting.diagnostics_hud.clone();
    let diagnostics_hud_check = ctx.header.diagnostics_hud_check.clone();
    let diagnostics_hud_close_btn = ctx.meeting.diagnostics_hud_close_btn.clone();
    let e2ee_active_hint = ctx.prejoin.e2ee_active_hint.clone();
    let e2ee_entry = ctx.prejoin.e2ee_entry.clone();
    let editing_room_id = Rc::clone(&ctx.editing_room_id);
    let host_name_hint = ctx.prejoin.host_name_hint.clone();
    let join_btn = ctx.prejoin.join_btn.clone();
    let join_status = ctx.prejoin.join_status.clone();
    let layout_popover = ctx.header.layout_popover.clone();
    let link_help_btn = ctx.prejoin.link_help_btn.clone();
    let media = Rc::clone(&ctx.media);
    let mic_level_bar = ctx.settings.mic_level_bar.clone();
    let name_entry = ctx.prejoin.name_entry.clone();
    let passphrase_box = ctx.prejoin.passphrase_box.clone();
    let passphrase_label = ctx.prejoin.passphrase_label.clone();
    let prejoin_bg_dropdown = ctx.prejoin.prejoin_bg_dropdown.clone();
    let prejoin_cam_btn = ctx.prejoin.prejoin_cam_btn.clone();
    let prejoin_devices_btn = ctx.prejoin.prejoin_devices_btn.clone();
    let prejoin_mic_bar = ctx.prejoin.prejoin_mic_bar.clone();
    let prejoin_mic_btn = ctx.prejoin.prejoin_mic_btn.clone();
    let prejoin_mic_test_btn = ctx.prejoin.prejoin_mic_test_btn.clone();
    let prejoin_picture = ctx.prejoin.prejoin_picture.clone();
    let prejoin_placeholder = ctx.prejoin.prejoin_placeholder.clone();
    let rooms_list = ctx.prejoin.rooms_list.clone();
    let rooms_search_entry = ctx.prejoin.rooms_search_entry.clone();
    let save_room_btn = ctx.prejoin.save_room_btn.clone();
    let save_room_dialog = &ctx.save_room;
    let settings_stack = ctx.settings.stack.clone();
    let settings_window = ctx.settings.window.clone();
    let stack = ctx.stack.clone();
    let test_mic_btn = ctx.settings.test_mic_btn.clone();
    let url_entry = ctx.prejoin.url_entry.clone();
    let window = ctx.window.clone();

    // Live Diagnostics HUD toggle (View menu checkbox + HUD close button)
    {
        let hud_vis = diagnostics_hud.clone();
        let hud_body = ctx.meeting.diagnostics_hud_body.clone();
        let media_hud = Rc::clone(&ctx.media);
        let layout_pop_hud = layout_popover.clone();
        diagnostics_hud_check.connect_toggled(move |chk| {
            let active = chk.is_active();
            if active {
                hud_body.set_text(&super::polling::format_diagnostics_hud_text(
                    &media_hud.borrow(),
                ));
            }
            hud_vis.set_visible(active);
            layout_pop_hud.popdown();
        });
        let hud_chk_close = diagnostics_hud_check.clone();
        diagnostics_hud_close_btn.connect_clicked(move |_| {
            hud_chk_close.set_active(false);
        });
    }

    // Pre-join "Green Room" quick controls: Device Settings button opens Audio page; Link Help opens Help page
    {
        let sw_prejoin = settings_window.clone();
        let st_prejoin = settings_stack.clone();
        prejoin_devices_btn.connect_clicked(move |_| {
            st_prejoin.set_visible_child_name("audio");
            sw_prejoin.present();
        });
    }
    {
        let sw_help = settings_window.clone();
        let st_help = settings_stack.clone();
        link_help_btn.connect_clicked(move |_| {
            st_help.set_visible_child_name("help");
            sw_help.present();
        });
    }
    {
        let media_pm = Rc::clone(&media);
        let prejoin_test_c = prejoin_mic_test_btn.clone();
        let settings_test_c = test_mic_btn.clone();
        let prejoin_bar_c = prejoin_mic_bar.clone();
        let settings_bar_c = mic_level_bar.clone();
        prejoin_mic_test_btn.connect_clicked(move |_| {
            let mut m = media_pm.borrow_mut();
            if m.mic_monitor.is_some() {
                m.mic_monitor = None;
                prejoin_bar_c.set_fraction(0.0);
                settings_bar_c.set_fraction(0.0);
                prejoin_test_c.set_label(&tr("prejoin.mic_test"));
                settings_test_c.set_label(&tr("settings.test_mic"));
                return;
            }
            match MicLevelMonitor::new_with_dsp(m.selected_mic.as_deref(), Arc::clone(&m.audio_dsp))
            {
                Ok(mon) => {
                    m.mic_monitor = Some(mon);
                    prejoin_test_c.set_label(&tr("prejoin.mic_test_stop"));
                    settings_test_c.set_label(&tr("prejoin.mic_test_stop"));
                }
                Err(e) => error!(error = %e, "Failed to start Green Room MicLevelMonitor"),
            }
        });
    }
    {
        let media_bg = Rc::clone(&media);
        let bg_radios = [
            bg_off_radio.clone(),
            bg_soft_radio.clone(),
            bg_strong_radio.clone(),
            bg_office_radio.clone(),
            bg_studio_radio.clone(),
            bg_grad_radio.clone(),
            bg_custom_radio.clone(),
            ctx.settings.bg_adv.bg_aurora_radio.clone(),
            ctx.settings.bg_adv.bg_studio_motion_radio.clone(),
            ctx.settings.bg_adv.bg_video_radio.clone(),
        ];
        let prejoin_browse_sync = ctx.prejoin.prejoin_bg_browse_btn.clone();
        let prog_bg_sync = Rc::clone(&ctx.programmatic_bg_sync);
        prejoin_bg_dropdown.connect_selected_notify(move |dd| {
            if prog_bg_sync.get() {
                return;
            }
            let idx = dd.selected() as usize;
            if idx == 6 || idx == 9 {
                let existing =
                    BackgroundEffect::from_key(&media_bg.borrow().settings.background_effect);
                let matches_kind = (idx == 6 && matches!(existing, BackgroundEffect::Image(_)))
                    || (idx == 9 && matches!(existing, BackgroundEffect::Video(_)));
                if matches_kind {
                    let m = media_bg.borrow();
                    if let Ok(mut guard) = m.background_effect.write() {
                        *guard = existing;
                    }
                    drop(m);
                    prejoin_browse_sync.set_visible(true);
                    if !bg_radios[idx].is_active() {
                        bg_radios[idx].set_active(true);
                    }
                } else if !bg_radios[idx].is_active() {
                    bg_radios[idx].set_active(true);
                }
                return;
            }
            prejoin_browse_sync.set_visible(false);
            let eff = match idx {
                1 => BackgroundEffect::SoftBlur,
                2 => BackgroundEffect::StrongBlur,
                3 => BackgroundEffect::Preset(BackgroundPreset::ModernOffice),
                4 => BackgroundEffect::Preset(BackgroundPreset::WarmStudio),
                5 => BackgroundEffect::Preset(BackgroundPreset::MinimalGradient),
                7 => BackgroundEffect::Preset(BackgroundPreset::AnimatedAurora),
                8 => BackgroundEffect::Preset(BackgroundPreset::AnimatedStudio),
                _ => BackgroundEffect::Off,
            };
            {
                let mut m = media_bg.borrow_mut();
                if let Ok(mut guard) = m.background_effect.write() {
                    *guard = eff.clone();
                }
                m.settings.background_effect = eff.as_key();
                if m.persist_settings {
                    m.settings.save();
                }
            }
            if let Some(radio) = bg_radios.get(idx)
                && !radio.is_active()
            {
                radio.set_active(true);
            }
        });
    }
    let secret_from_inline = Rc::new(std::cell::Cell::new(false));
    let prog_pp_set = Rc::new(std::cell::Cell::new(false));
    {
        let hint_c = e2ee_active_hint.clone();
        let mode_c = Rc::clone(&active_passphrase_mode);
        let from_inline_c = Rc::clone(&secret_from_inline);
        let prog_pp_c = Rc::clone(&prog_pp_set);
        e2ee_entry.connect_changed(move |entry| {
            if !prog_pp_c.get() {
                from_inline_c.set(false);
            }
            let txt = entry.text();
            let active = !txt.trim().is_empty();
            if mode_c.get() == PassphraseMode::Passcode {
                conflux_media::set_global_e2ee_passphrase(None);
                hint_c.set_visible(false);
            } else {
                conflux_media::set_global_e2ee_passphrase(if active {
                    Some(txt.to_string())
                } else {
                    None
                });
                if active {
                    hint_c.set_text(&format!("🔒 {}", tr("prejoin.e2ee_active_hint")));
                    hint_c.set_visible(true);
                } else if mode_c.get() == PassphraseMode::E2ee {
                    hint_c.set_text(&format!("🔒 {}", tr("prejoin.e2ee_detected_hint")));
                    hint_c.set_visible(true);
                } else {
                    hint_c.set_visible(false);
                }
            }
        });
        let join_act_pp = join_btn.clone();
        e2ee_entry.connect_activate(move |_| join_act_pp.emit_clicked());
    }

    // Appearance selector live switching (System + Dark Calls | Always Dark | Always Light)
    {
        let media_app = Rc::clone(&media);
        let app_mode = Rc::clone(&active_appearance);
        let stack_app = stack.clone();
        let main_w: gtk4::Window = window.clone().upcast();
        let sw_app = settings_window.clone();
        let dlg_app = save_room_dialog.window.clone();
        appearance_dropdown.connect_selected_notify(move |dd| {
            let idx = dd.selected() as usize;
            let mode = appearance_modes
                .get(idx)
                .copied()
                .unwrap_or(AppearanceMode::Auto);
            *app_mode.borrow_mut() = mode;
            {
                let mut m = media_app.borrow_mut();
                m.settings.appearance = mode.as_key().to_string();
                if m.persist_settings {
                    m.settings.save();
                }
            }
            let in_meeting = stack_app.visible_child_name().as_deref() == Some("meeting");
            let mut extra: Vec<gtk4::Window> = Vec::new();
            {
                let m = media_app.borrow();
                if let Some(ref w) = m.popout_window {
                    extra.push(w.clone());
                }
                if let Some(ref pw) = m.presenter_window {
                    extra.push(pw.window().clone());
                }
            }
            let mut wins: Vec<&gtk4::Window> = vec![&main_w, &sw_app, &dlg_app];
            wins.extend(extra.iter());
            apply_appearance(mode, in_meeting, &wins);
        });
    }

    // Per-host display name auto-population whenever URL changes (typed, pasted, or clicked from Rooms)
    let user_edited_name = Rc::new(std::cell::Cell::new(false));
    let programmatic_name_set = Rc::new(std::cell::Cell::new(false));
    {
        let media_host = Rc::clone(&media);
        let name_entry_h = name_entry.clone();
        let host_hint_h = host_name_hint.clone();
        let user_edited_h = Rc::clone(&user_edited_name);
        let prog_set_h = Rc::clone(&programmatic_name_set);
        let last_host: Rc<RefCell<Option<String>>> = Rc::new(RefCell::new(None));
        let was_signed_locked = Rc::new(std::cell::Cell::new(false));
        let apply_host_name = move |raw_url: &str| {
            // If the link is a signed BBB `/api/join` URL carrying an explicit `fullName` +
            // `checksum`, the server cryptographically enforces that name — mirror it into
            // Display Name and lock the field so the user cannot enter an ignored name.
            if let Some(sn) = extract_signed_bbb_full_name(raw_url) {
                was_signed_locked.set(true);
                *last_host.borrow_mut() = extract_host_key(raw_url);
                prog_set_h.set(true);
                name_entry_h.set_text(&sn);
                prog_set_h.set(false);
                name_entry_h.set_sensitive(false);
                let locked_msg = tr("prejoin.name_locked_signed_link");
                name_entry_h.set_tooltip_text(Some(&locked_msg));
                host_hint_h.set_text(&locked_msg);
                host_hint_h.set_visible(true);
                return;
            }
            let unlocked_from_signed = was_signed_locked.replace(false);
            if unlocked_from_signed {
                name_entry_h.set_sensitive(true);
                name_entry_h.set_tooltip_text(None);
                *last_host.borrow_mut() = None;
            }
            let cur_host = extract_host_key(raw_url);
            let mut prev = last_host.borrow_mut();
            if cur_host == *prev && !unlocked_from_signed {
                return;
            }
            *prev = cur_host.clone();
            if let Some(host) = cur_host {
                let saved_name = media_host
                    .borrow()
                    .settings
                    .host_display_names
                    .get(&host)
                    .cloned();
                if let Some(dn) = saved_name {
                    // Preserve a custom name the user explicitly typed while URL was empty
                    // (before pasting a link), while recalling saved per-host names when
                    // switching between distinct installations.
                    if !user_edited_h.get() || unlocked_from_signed {
                        prog_set_h.set(true);
                        name_entry_h.set_text(&dn);
                        prog_set_h.set(false);
                        host_hint_h
                            .set_text(&tr("rooms.host_name_recalled").replace("{host}", &host));
                        host_hint_h.set_visible(true);
                    }
                    user_edited_h.set(false);
                } else {
                    if unlocked_from_signed {
                        let fallback = media_host.borrow().settings.display_name.clone();
                        prog_set_h.set(true);
                        name_entry_h.set_text(&fallback);
                        prog_set_h.set(false);
                    }
                    host_hint_h.set_visible(false);
                }
            } else {
                if unlocked_from_signed {
                    let fallback = media_host.borrow().settings.display_name.clone();
                    prog_set_h.set(true);
                    name_entry_h.set_text(&fallback);
                    prog_set_h.set(false);
                }
                host_hint_h.set_visible(false);
            }
        };
        // Auto-detect whether the entered URL needs an E2EE passphrase; hide the passphrase box
        // cleanly when switching to a normal link that does not require one.
        let pp_box_u = passphrase_box.clone();
        let pp_lbl_u = passphrase_label.clone();
        let pp_entry_u = e2ee_entry.clone();
        let pp_hint_u = e2ee_active_hint.clone();
        let pp_mode_u = Rc::clone(&active_passphrase_mode);
        let from_inline_u = Rc::clone(&secret_from_inline);
        let prog_pp_u = Rc::clone(&prog_pp_set);
        let last_e2ee_room: Rc<RefCell<Option<String>>> = Rc::new(RefCell::new(None));
        let last_passcode_room: Rc<RefCell<Option<String>>> = Rc::new(RefCell::new(None));
        let join_status_u = join_status.clone();
        let probe_gen_u = Arc::clone(&ctx.probe_gen);
        let apply_url_passphrase_detection = move |raw_url: &str| {
            let normalized = normalize_meeting_url(raw_url);
            let room_key = normalized
                .trim()
                .split(['?', '#'])
                .next()
                .unwrap_or("")
                .trim_end_matches('/')
                .to_ascii_lowercase();
            let detected = detect_url_passphrase_mode(&normalized);
            match detected {
                PassphraseMode::E2ee => {
                    let prev_mode = pp_mode_u.get();
                    *last_passcode_room.borrow_mut() = None;
                    pp_mode_u.set(PassphraseMode::E2ee);
                    pp_lbl_u.set_text(&tr("prejoin.e2ee_passphrase"));
                    pp_entry_u.set_placeholder_text(Some(&tr("prejoin.e2ee_placeholder")));
                    if let Some(inline_secret) = extract_url_e2ee_secret(&normalized) {
                        prog_pp_u.set(true);
                        pp_entry_u.set_text(&inline_secret);
                        prog_pp_u.set(false);
                        from_inline_u.set(true);
                        pp_hint_u.set_text(&format!("🔒 {}", tr("prejoin.e2ee_active_hint")));
                    } else {
                        let room_changed =
                            last_e2ee_room.borrow().as_deref() != Some(room_key.as_str());
                        if prev_mode == PassphraseMode::Passcode
                            || from_inline_u.get()
                            || room_changed
                        {
                            prog_pp_u.set(true);
                            pp_entry_u.set_text("");
                            prog_pp_u.set(false);
                            from_inline_u.set(false);
                            conflux_media::set_global_e2ee_passphrase(None);
                            pp_hint_u.set_text(&format!("🔒 {}", tr("prejoin.e2ee_detected_hint")));
                        } else if pp_entry_u.text().trim().is_empty() {
                            pp_hint_u.set_text(&format!("🔒 {}", tr("prejoin.e2ee_detected_hint")));
                        } else {
                            pp_hint_u.set_text(&format!("🔒 {}", tr("prejoin.e2ee_active_hint")));
                        }
                    }
                    *last_e2ee_room.borrow_mut() = Some(room_key);
                    pp_hint_u.set_visible(true);
                    pp_box_u.set_visible(true);
                }
                PassphraseMode::None => {
                    // Keep an active server-requested Passcode field visible while editing
                    // whitespace/scheme on the same room URL.
                    if pp_mode_u.get() == PassphraseMode::Passcode {
                        let prev_pc = last_passcode_room.borrow().clone();
                        match prev_pc {
                            None if !room_key.is_empty() => {
                                *last_passcode_room.borrow_mut() = Some(room_key);
                                return;
                            }
                            Some(ref prev) if prev == &room_key && !room_key.is_empty() => {
                                return;
                            }
                            _ => {
                                *last_passcode_room.borrow_mut() = None;
                            }
                        }
                    }
                    pp_mode_u.set(PassphraseMode::None);
                    *last_e2ee_room.borrow_mut() = None;
                    from_inline_u.set(false);
                    prog_pp_u.set(true);
                    pp_entry_u.set_text("");
                    prog_pp_u.set(false);
                    conflux_media::set_global_e2ee_passphrase(None);
                    pp_hint_u.set_visible(false);
                    pp_box_u.set_visible(false);
                }
                PassphraseMode::Passcode => {}
            }
        };
        // Check initial URL on startup too
        apply_host_name(&url_entry.text());
        apply_url_passphrase_detection(&url_entry.text());
        {
            let init_url = url_entry.text().to_string();
            let _ = crate::app::background_rules::apply_for_context(
                ctx,
                Some(init_url.as_str()),
                None,
                false,
            );
        }
        let ctx_bg_url = Rc::clone(ctx);
        url_entry.connect_changed(move |e| {
            probe_gen_u.fetch_add(1, std::sync::atomic::Ordering::SeqCst);
            let txt = e.text();
            if join_status_u.is_visible() {
                crate::prejoin_view::clear_join_status(&join_status_u);
            }
            apply_host_name(&txt);
            apply_url_passphrase_detection(&txt);
            if ctx_bg_url.stack.visible_child_name().as_deref() != Some("meeting") {
                let _ = crate::app::background_rules::apply_for_context(
                    &ctx_bg_url,
                    Some(txt.as_str()),
                    None,
                    false,
                );
            }
        });
    }
    // UX Fix #6: Track manual display-name edits & hide the recalled-host badge when edited away
    {
        let media_nh = Rc::clone(&media);
        let url_nh = url_entry.clone();
        let hint_nh = host_name_hint.clone();
        let user_edited_nh = Rc::clone(&user_edited_name);
        let prog_set_nh = Rc::clone(&programmatic_name_set);
        name_entry.connect_changed(move |e| {
            if prog_set_nh.get() {
                return;
            }
            user_edited_nh.set(extract_host_key(&url_nh.text()).is_none());
            if !hint_nh.is_visible() {
                return;
            }
            let current = e.text();
            let recalled = media_nh
                .borrow()
                .settings
                .display_name_for_url(&url_nh.text())
                .map(str::to_string);
            if recalled.as_deref() != Some(current.as_str()) {
                hint_nh.set_visible(false);
            }
        });
    }
    // UX Fix #3: Pressing Enter in Meeting Link or Display Name joins immediately
    {
        let join_act1 = join_btn.clone();
        url_entry.connect_activate(move |_| join_act1.emit_clicked());
        let join_act2 = join_btn.clone();
        name_entry.connect_activate(move |_| join_act2.emit_clicked());
    }

    // Startup Conference Rooms list (Saved Rooms w/ Tags + Recent Rooms + Quick Search + Save/Edit Dialog)
    let rebuild_rooms: Rc<dyn Fn()> = {
        let rooms_list_r = rooms_list.clone();
        let search_r = rooms_search_entry.clone();
        let media_r = Rc::clone(&media);
        let url_entry_r = url_entry.clone();
        let dlg_win_r = save_room_dialog.window.clone();
        let dlg_name_r = save_room_dialog.name_entry.clone();
        let dlg_url_r = save_room_dialog.url_entry.clone();
        let dlg_tags_r = save_room_dialog.tags_entry.clone();
        let editing_id_r = Rc::clone(&editing_room_id);

        type WeakRebuildFn = std::rc::Weak<dyn Fn()>;
        let rebuild_slot: Rc<RefCell<Option<WeakRebuildFn>>> = Rc::new(RefCell::new(None));
        let rebuild_slot_c = Rc::clone(&rebuild_slot);
        let f: Rc<dyn Fn()> = Rc::new(move || {
            let (saved, recent) = {
                let m = media_r.borrow();
                (
                    m.settings.saved_rooms.clone(),
                    m.settings.recent_meetings.clone(),
                )
            };
            let query = search_r.text().to_string();
            let url_sel = url_entry_r.clone();
            let search_sel = search_r.clone();
            let dlg_win = dlg_win_r.clone();
            let dlg_name = dlg_name_r.clone();
            let dlg_url = dlg_url_r.clone();
            let dlg_tags = dlg_tags_r.clone();
            let editing_id = Rc::clone(&editing_id_r);
            let media_del = Rc::clone(&media_r);
            let slot_del = Rc::clone(&rebuild_slot_c);
            let on_action: Rc<dyn Fn(RoomListAction)> = Rc::new(move |act| match act {
                RoomListAction::SelectUrl(u) => {
                    url_sel.set_text(&u);
                }
                RoomListAction::FilterTag(tag) => {
                    search_sel.set_text(&format!("#{tag}"));
                }
                RoomListAction::SaveRecent {
                    url,
                    suggested_name,
                } => {
                    *editing_id.borrow_mut() = None;
                    dlg_win.set_title(Some(&tr("rooms.dialog_title")));
                    dlg_name.set_text(&suggested_name);
                    dlg_url.set_text(&url);
                    dlg_tags.set_text("");
                    dlg_win.present();
                }
                RoomListAction::EditSaved(room) => {
                    *editing_id.borrow_mut() = Some(room.id);
                    dlg_win.set_title(Some(&tr("rooms.dialog_edit_title")));
                    dlg_name.set_text(&room.name);
                    dlg_url.set_text(&room.url);
                    dlg_tags.set_text(&room.tags.join(", "));
                    dlg_win.present();
                }
                RoomListAction::DeleteSaved(id) => {
                    {
                        let mut m = media_del.borrow_mut();
                        if m.settings.delete_saved_room(&id) && m.persist_settings {
                            m.settings.save();
                        }
                    }
                    if let Some(cb) = slot_del.borrow().as_ref().and_then(|w| w.upgrade()) {
                        cb();
                    }
                }
            });
            refresh_rooms_list(&rooms_list_r, &saved, &recent, &query, on_action);
        });
        *rebuild_slot.borrow_mut() = Some(Rc::downgrade(&f));
        f
    };
    *ctx.rebuild_rooms_fn.borrow_mut() = Some(Rc::clone(&rebuild_rooms));
    rebuild_rooms();
    {
        let rb = Rc::clone(&rebuild_rooms);
        rooms_search_entry.connect_changed(move |_| {
            rb();
        });
    }
    {
        let dlg_win = save_room_dialog.window.clone();
        let dlg_name = save_room_dialog.name_entry.clone();
        let dlg_url = save_room_dialog.url_entry.clone();
        let dlg_tags = save_room_dialog.tags_entry.clone();
        let editing_id = Rc::clone(&editing_room_id);
        let url_src = url_entry.clone();
        let media_s = Rc::clone(&media);
        save_room_btn.connect_clicked(move |_| {
            let cur_url = normalize_meeting_url(&url_src.text());
            let clean = redact_url_secrets(&cur_url);
            let existing = media_s
                .borrow()
                .settings
                .saved_rooms
                .iter()
                .find(|r| !clean.is_empty() && r.url.eq_ignore_ascii_case(&clean))
                .cloned();
            if let Some(room) = existing {
                *editing_id.borrow_mut() = Some(room.id);
                dlg_win.set_title(Some(&tr("rooms.dialog_edit_title")));
                dlg_name.set_text(&room.name);
                dlg_url.set_text(&room.url);
                dlg_tags.set_text(&room.tags.join(", "));
            } else {
                *editing_id.borrow_mut() = None;
                dlg_win.set_title(Some(&tr("rooms.dialog_title")));
                let suggested = if clean.is_empty() {
                    String::new()
                } else {
                    suggest_room_name(&clean)
                };
                dlg_name.set_text(&suggested);
                dlg_url.set_text(&cur_url);
                dlg_tags.set_text("");
            }
            dlg_win.present();
        });
    }
    {
        let dlg_win = save_room_dialog.window.clone();
        save_room_dialog.cancel_btn.connect_clicked(move |_| {
            dlg_win.close();
        });
    }
    {
        let dlg_win = save_room_dialog.window.clone();
        let dlg_name = save_room_dialog.name_entry.clone();
        let dlg_url = save_room_dialog.url_entry.clone();
        let dlg_tags = save_room_dialog.tags_entry.clone();
        let editing_id = Rc::clone(&editing_room_id);
        let media_s = Rc::clone(&media);
        let rb = Rc::clone(&rebuild_rooms);
        save_room_dialog.save_btn.connect_clicked(move |_| {
            let normalized = normalize_meeting_url(&dlg_url.text());
            let clean = redact_url_secrets(&normalized);
            // Validate host & non-empty cleaned URL BEFORE consuming `editing_id`
            if clean.is_empty() || extract_host_key(&clean).is_none() {
                dlg_url.grab_focus();
                return;
            }
            let name = dlg_name.text().to_string();
            let tags = parse_tags(&dlg_tags.text());
            let eid = editing_id.borrow().clone();
            let saved = {
                let mut m = media_s.borrow_mut();
                let res = m.settings.save_room(eid.as_deref(), &name, &clean, tags);
                if res.is_some() && m.persist_settings {
                    m.settings.save();
                }
                res.is_some()
            };
            if saved {
                *editing_id.borrow_mut() = None;
                rb();
                dlg_win.close();
            }
        });
    }

    // Pre-join "Green Room" mic mute preference toggle
    {
        let media_m = Rc::clone(&media);
        let prejoin_mic_c = prejoin_mic_btn.clone();
        prejoin_mic_btn.connect_clicked(move |_| {
            let next_muted = {
                let mut m = media_m.borrow_mut();
                m.prejoin_join_muted = !m.prejoin_join_muted;
                m.settings.join_muted = m.prejoin_join_muted;
                if m.persist_settings {
                    m.settings.save();
                }
                m.prejoin_join_muted
            };
            let prejoin_mic_lbl = if next_muted {
                tr("prejoin.join_muted")
            } else {
                tr("prejoin.mic_ready")
            };
            set_dock_btn_state(
                &prejoin_mic_c,
                if next_muted {
                    "microphone-disabled-symbolic"
                } else {
                    "audio-input-microphone-symbolic"
                },
                &prejoin_mic_lbl,
                if next_muted {
                    DockStyle::Danger
                } else {
                    DockStyle::Normal
                },
            );
        });
    }

    // Pre-join "Green Room" camera preview toggle
    {
        let media_p = Rc::clone(&media);
        let prejoin_pic = prejoin_picture.clone();
        let prejoin_ph = prejoin_placeholder.clone();
        let prejoin_cam_c = prejoin_cam_btn.clone();
        let join_status_cam = join_status.clone();
        prejoin_cam_btn.connect_clicked(move |_| {
            let mut m = media_p.borrow_mut();
            if m.prejoin_video.is_some() {
                m.prejoin_video = None;
                m.prejoin_cam_wanted = false;
                prejoin_pic.set_paintable(None::<&gdk::Paintable>);
                prejoin_ph.set_visible(true);
                set_dock_btn_state(
                    &prejoin_cam_c,
                    "camera-disabled-symbolic",
                    &tr("prejoin.camera_off"),
                    DockStyle::Danger,
                );
                return;
            }
            match VideoPipeline::new_with_device_and_effect(
                VideoSource::Webcam,
                m.selected_camera.as_deref(),
                Some(Arc::clone(&m.background_effect)),
            ) {
                Ok(v) => {
                    let paintable = crate::video_paintable::coalesce_video_paintable(
                        v.sink_element().property::<gdk::Paintable>("paintable"),
                    );
                    prejoin_pic.set_paintable(Some(&paintable));
                    match v.start() {
                        Ok(()) => {
                            prejoin_ph.set_visible(false);
                            m.prejoin_video = Some(v);
                            m.prejoin_cam_wanted = true;
                            set_dock_btn_state(
                                &prejoin_cam_c,
                                "camera-web-symbolic",
                                &tr("prejoin.camera_on"),
                                DockStyle::Normal,
                            );
                        }
                        Err(e) => {
                            error!(error = %e, "Failed to start pre-join webcam preview");
                            prejoin_pic.set_paintable(None::<&gdk::Paintable>);
                            prejoin_ph.set_visible(true);
                            crate::prejoin_view::set_join_status_error(
                                &join_status_cam,
                                &tr_fmt("media.camera_failed", &[("err", &e.to_string())]),
                            );
                        }
                    }
                }
                Err(e) => {
                    error!(error = %e, "Pre-join webcam preview failed");
                    crate::prejoin_view::set_join_status_error(
                        &join_status_cam,
                        &tr_fmt("media.camera_failed", &[("err", &e.to_string())]),
                    );
                }
            }
        });
    }
}
