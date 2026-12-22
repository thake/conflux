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

pub(crate) fn handle_conference_event(ctx: &Rc<AppContext>, ev: ConferenceEvent) {
    let active_backend_for_loop = Arc::clone(&ctx.active_backend);
    let active_breakouts_for_loop = Arc::clone(&ctx.active_breakouts);
    let active_polls_for_loop = Arc::clone(&ctx.active_polls);
    let active_slide_for_loop = Rc::clone(&ctx.active_slide_for_draw);
    let app_for_quit = ctx.app.clone();
    let breakout_banner_for_loop = ctx.meeting.breakout_active_banner.clone();
    let breakout_label_for_loop = ctx.meeting.breakout_active_label.clone();
    let breakouts_list_for_loop = ctx.meeting.breakouts_list.clone();
    let can_assign_pres_for_loop = Rc::clone(&ctx.can_assign_presenter);
    let can_moderate_for_loop = Rc::clone(&ctx.can_moderate);
    let can_wb_draw_for_loop = Rc::clone(&ctx.can_whiteboard_draw);
    let chat_list = ctx.meeting.chat_list.clone();
    let chat_recipient_dd_for_loop = ctx.meeting.chat_recipient_dropdown.clone();
    let chat_recipients_for_loop = Rc::clone(&ctx.chat_recipients);
    let chat_scroll_for_loop = ctx.meeting.chat_scroll.clone();
    let current_poll_id_for_loop = Rc::clone(&ctx.current_poll_id);
    let e2ee_entry_for_loop = ctx.prejoin.e2ee_entry.clone();
    let join_btn_for_loop = ctx.prejoin.join_btn.clone();
    let join_in_flight_for_loop = Rc::clone(&ctx.join_in_flight);
    let join_status = ctx.prejoin.join_status.clone();
    let latest_presentation = Rc::clone(&ctx.latest_presentation);
    let layout_btn_for_loop = ctx.header.layout_btn.clone();
    let lobby_label = ctx.lobby.lobby_label.clone();
    let local_preview_for_loop = ctx.meeting.local_preview_frame.clone();
    let media = Rc::clone(&ctx.media);
    let mic_bar_for_loop = ctx.settings.mic_level_bar.clone();
    let mic_btn_for_media = ctx.meeting.mic_btn.clone();
    let name_entry_for_media = ctx.prejoin.name_entry.clone();
    let participants_list = ctx.meeting.participants_list.clone();
    let people_dock_for_loop = ctx.meeting.people_dock_btn.clone();
    let poll_cancel_for_loop = ctx.meeting.poll_cancel_btn.clone();
    let poll_options_for_loop = ctx.meeting.poll_options_box.clone();
    let poll_publish_for_loop = ctx.meeting.poll_publish_btn.clone();
    let poll_question_for_loop = ctx.meeting.poll_question_label.clone();
    let poll_status_for_loop = ctx.meeting.poll_status_label.clone();
    let polls_dock_for_loop = ctx.meeting.polls_dock_btn.clone();
    let popout_check_for_loop = ctx.header.popout_screen_check.clone();
    let pp_box_for_loop = ctx.prejoin.passphrase_box.clone();
    let pp_hint_for_loop = ctx.prejoin.e2ee_active_hint.clone();
    let pp_lbl_for_loop = ctx.prejoin.passphrase_label.clone();
    let pp_mode_for_loop = Rc::clone(&ctx.active_passphrase_mode);
    let prejoin_mic_bar_for_loop = ctx.prejoin.prejoin_mic_bar.clone();
    let prejoin_mic_test_for_loop = ctx.prejoin.prejoin_mic_test_btn.clone();
    let presentation_render_pending = Rc::clone(&ctx.presentation_render_pending);
    let presenter_dock_for_loop = ctx.meeting.presenter_dock_btn.clone();
    let protocol_badge_for_loop = ctx.header.protocol_badge.clone();
    let raise_hand_for_loop = ctx.meeting.raise_hand_btn.clone();
    let raised_state_for_loop = Rc::clone(&ctx.raised_state);
    let reaction_gen_for_loop = Rc::clone(&ctx.reaction_toast_gen);
    let reaction_toast_for_loop = ctx.meeting.reaction_toast_label.clone();
    let rt_for_media = Arc::clone(&ctx.rt);
    let session_gen_for_loop = Arc::clone(&ctx.session_gen);
    let share_btn_for_loop = ctx.meeting.share_btn.clone();
    let show_sidebar_for_loop = ctx.header.show_sidebar_check.clone();
    let sidebar_dock_for_loop = ctx.meeting.sidebar_dock_btn.clone();
    let sidebar_for_loop = ctx.meeting.sidebar.clone();
    let sidebar_stack_for_loop = ctx.meeting.sidebar_stack.clone();
    let sidebar_title_for_loop = ctx.meeting.sidebar_title.clone();
    let stack = ctx.stack.clone();
    let stack_for_loop = ctx.stack.clone();
    let stage_container = ctx.meeting.stage_container.clone();
    let status_badge = ctx.header.status_badge.clone();
    let status_dot = ctx.header.status_dot.clone();
    let status_pill = ctx.header.status_pill.clone();
    let test_mic_for_loop = ctx.settings.test_mic_btn.clone();
    let tx_for_media = ctx.ui_tx.clone();
    let typing_label_for_loop = ctx.meeting.typing_label.clone();
    let video_picture = ctx.meeting.video_picture.clone();
    let wb_draw_bar_for_loop = ctx.meeting.whiteboard_draw_bar.clone();
    let wb_draw_toggle_for_loop = ctx.meeting.wb_draw_toggle_btn.clone();
    let webrtc_start_gen_for_loop = Arc::clone(&ctx.webrtc_start_gen);
    let webrtc_start_task_for_loop = Arc::clone(&ctx.webrtc_start_task);
    let window_for_loop = ctx.window.clone();

    match ev {
        ConferenceEvent::StateChanged(st) => {
            let cur_gen = ctx.session_gen.load(std::sync::atomic::Ordering::SeqCst);
            let _ = match &st {
                ConferenceState::Connecting => {
                    ctx.drive_session(crate::session_machine::SessionInput::ServerConnecting {
                        session_gen: cur_gen,
                    })
                }
                ConferenceState::InLobby => {
                    ctx.drive_session(crate::session_machine::SessionInput::ServerInLobby {
                        session_gen: cur_gen,
                    })
                }
                ConferenceState::Connected => {
                    ctx.drive_session(crate::session_machine::SessionInput::ServerConnected {
                        session_gen: cur_gen,
                    })
                }
                ConferenceState::Denied { .. } => {
                    ctx.drive_session(crate::session_machine::SessionInput::ServerDenied {
                        session_gen: cur_gen,
                    })
                }
                ConferenceState::Left | ConferenceState::Idle => {
                    ctx.drive_session(crate::session_machine::SessionInput::ServerLeft {
                        session_gen: cur_gen,
                    })
                }
                ConferenceState::Failed(_) => {
                    ctx.drive_session(crate::session_machine::SessionInput::ServerFailed {
                        session_gen: cur_gen,
                    })
                }
            };
            match st {
                ConferenceState::Connecting => {
                    // Ignore late `Connecting` events arriving on the Join screen after
                    // a fast `JoinError` or `leave()` cleared `join_in_flight`.
                    if join_in_flight_for_loop.get()
                        || stack.visible_child_name().as_deref() != Some("join")
                    {
                        set_header_status(
                            &status_pill,
                            &status_dot,
                            &status_badge,
                            StatusKind::Waiting,
                            "Connecting…",
                            "Connecting to meeting",
                        );
                    }
                }
                ConferenceState::InLobby => {
                    join_in_flight_for_loop.set(false);
                    join_btn_for_loop.set_sensitive(true);
                    join_btn_for_loop.set_label(&tr("prejoin.join_now"));
                    let (preserve_muted, preserve_cam, had_webrtc, had_live_media) = {
                        let m = media.borrow();
                        let muted = m
                            .webrtc_mic
                            .as_ref()
                            .map_or(m.prejoin_join_muted, |w| w.is_muted());
                        let cam = m.webrtc_video_tx.is_some() || m.prejoin_cam_wanted;
                        let had_w = m.webrtc_media_started || m.webrtc_media_pending;
                        let live = m.webrtc_mic.is_some()
                            || m.webrtc_cmd_tx.is_some()
                            || m.webrtc_video_tx.is_some()
                            || m.webrtc_screen_tx.is_some()
                            || m.webrtc_media_started
                            || m.inhibit_active;
                        (muted, cam, had_w, live)
                    };
                    if had_live_media {
                        ctx.teardown_media();
                        while let Some(child) = participants_list.first_child() {
                            participants_list.remove(&child);
                        }
                        popout_check_for_loop.set_active(false);
                        *raised_state_for_loop.borrow_mut() = false;
                        set_dock_btn_state(
                            &raise_hand_for_loop,
                            "conflux-hand-symbolic",
                            "Raise Hand",
                            DockStyle::Normal,
                        );
                        sync_chat_recipient_dropdown(
                            &chat_recipient_dd_for_loop,
                            &chat_recipients_for_loop,
                            &[],
                            false,
                        );
                        *active_slide_for_loop.borrow_mut() = None;
                        *latest_presentation.borrow_mut() = None;
                        wb_draw_toggle_for_loop.set_active(false);
                        wb_draw_bar_for_loop.set_visible(false);
                        let lobby_tab = sidebar_stack_for_loop
                            .visible_child_name()
                            .map(|s| s.to_string())
                            .unwrap_or_else(|| "chat".into());
                        let unread = media.borrow().unread_chat_count;
                        sync_drawer_ui(
                            &sidebar_for_loop,
                            &sidebar_stack_for_loop,
                            &sidebar_title_for_loop,
                            &sidebar_dock_for_loop,
                            &people_dock_for_loop,
                            show_sidebar_for_loop.is_active(),
                            &lobby_tab,
                            0,
                            unread,
                        );
                    }
                    {
                        let mut m = media.borrow_mut();
                        m.connected_since = None;
                        m.is_reconnecting = false;
                        m.prejoin_join_muted = preserve_muted;
                        m.prejoin_cam_wanted = preserve_cam;
                        if had_webrtc {
                            m.webrtc_media_pending = true;
                        }
                    }
                    stack.set_visible_child_name("lobby");
                    layout_btn_for_loop.set_visible(false);
                    lobby_label.set_text("Waiting for moderator admission…");
                    set_header_status(
                        &status_pill,
                        &status_dot,
                        &status_badge,
                        StatusKind::Waiting,
                        "In Lobby",
                        "Waiting for moderator admission",
                    );
                }
                ConferenceState::Connected => {
                    join_in_flight_for_loop.set(false);
                    join_btn_for_loop.set_sensitive(true);
                    join_btn_for_loop.set_label(&tr("prejoin.join_now"));
                    let was_lobby = stack.visible_child_name().as_deref() == Some("lobby");
                    stack.set_visible_child_name("meeting");
                    layout_btn_for_loop.set_visible(true);
                    let (elapsed_badge, start_deferred_webrtc) = {
                        let mut m = media.borrow_mut();
                        m.acquire_call_inhibit(&app_for_quit, &window_for_loop);
                        m.prejoin_video = None;
                        m.mic_monitor = None;
                        m.is_reconnecting = false;
                        m.last_disconnect_error = None;
                        let start_deferred = if m.webrtc_media_pending && !m.webrtc_media_started {
                            m.webrtc_media_pending = false;
                            m.webrtc_media_started = true;
                            true
                        } else {
                            false
                        };
                        let started = *m
                            .connected_since
                            .get_or_insert_with(std::time::Instant::now);
                        let secs = started.elapsed().as_secs();
                        let mins = secs / 60;
                        let badge = if mins >= 60 {
                            format!("{:02}:{:02}:{:02}", mins / 60, mins % 60, secs % 60)
                        } else {
                            format!("{:02}:{:02}", mins, secs % 60)
                        };
                        (badge, start_deferred)
                    };
                    prejoin_mic_test_for_loop.set_label(&tr("prejoin.mic_test"));
                    prejoin_mic_bar_for_loop.set_fraction(0.0);
                    test_mic_for_loop.set_label(&tr("settings.test_mic"));
                    mic_bar_for_loop.set_fraction(0.0);
                    set_header_status(
                        &status_pill,
                        &status_dot,
                        &status_badge,
                        StatusKind::Live,
                        &elapsed_badge,
                        "Connected to meeting",
                    );
                    if start_deferred_webrtc {
                        let backend_slot = Arc::clone(&active_backend_for_loop);
                        let gen_check = Arc::clone(&session_gen_for_loop);
                        let start_gen = gen_check.load(std::sync::atomic::Ordering::SeqCst);
                        let ws_gen_ref = Arc::clone(&webrtc_start_gen_for_loop);
                        let my_ws_gen =
                            ws_gen_ref.fetch_add(1, std::sync::atomic::Ordering::SeqCst) + 1;
                        let tx = tx_for_media.clone();
                        let handle = rt_for_media.spawn(async move {
                    let mut started = false;
                    for _ in 0..80 {
                        if gen_check.load(std::sync::atomic::Ordering::SeqCst)
                            != start_gen
                            || ws_gen_ref
                                .load(std::sync::atomic::Ordering::SeqCst)
                                != my_ws_gen
                        {
                            return;
                        }
                        let guard = backend_slot.lock().await;
                        if let Some(backend) = guard.as_ref() {
                            match backend.start_webrtc_media().await {
                                Ok(Some(bridge)) => {
                                    if gen_check.load(
                                        std::sync::atomic::Ordering::SeqCst,
                                    ) == start_gen
                                        && ws_gen_ref.load(
                                            std::sync::atomic::Ordering::SeqCst,
                                        ) == my_ws_gen
                                    {
                                        let _ = tx
                                            .send(UiMsg::WebRtcMediaReady {
                                                start_gen: my_ws_gen,
                                                bridge,
                                            })
                                            .await;
                                    } else {
                                        let _ = bridge.cmd_tx.try_send(
                                            conflux_core::WebRtcMediaCommand::Close,
                                        );
                                    }
                                    started = true;
                                }
                                Ok(None) => {}
                                Err(e) => {
                                    error!(error = %e, "Failed to start deferred WebRTC/LiveKit media bridge");
                                }
                            }
                            break;
                        }
                        drop(guard);
                        tokio::time::sleep(std::time::Duration::from_millis(
                            50,
                        ))
                        .await;
                    }
                    if !started
                        && gen_check.load(std::sync::atomic::Ordering::SeqCst)
                            == start_gen
                        && ws_gen_ref.load(std::sync::atomic::Ordering::SeqCst)
                            == my_ws_gen
                    {
                        let _ = tx
                            .send(UiMsg::WebRtcMediaFailed { start_gen: my_ws_gen })
                            .await;
                    }
                });
                        if let Ok(mut g) = webrtc_start_task_for_loop.lock()
                            && let Some(prev) = g.replace(handle)
                        {
                            prev.abort();
                        }
                    }
                    if was_lobby {
                        dispatch_notification(
                            &app_for_quit,
                            &window_for_loop,
                            &media,
                            NotificationSound::LobbyAdmitted,
                            "conflux-admitted",
                            "Admitted to Meeting",
                            "You have been admitted from the lobby.",
                        );
                    }
                    // When connected via SfB 2019 (`SfbBackend`), start UCWA ICE/SRTP A/V
                    // negotiation and viewer application-sharing subscription.
                    if let Some(sfb_c) = ctx.active_sfb_client() {
                        let should_start_av = {
                            let mut m = media.borrow_mut();
                            if m.av_started {
                                false
                            } else {
                                m.av_started = true;
                                true
                            }
                        };
                        if should_start_av {
                            let c = Arc::clone(&sfb_c);
                            let nice_slot = Arc::clone(&ctx.nice_ice);
                            let tx = tx_for_media.clone();
                            let (local_key_b64, local_vkey_b64) = {
                                let m = media.borrow();
                                (
                                    m.local_srtp_key.to_sdp_inline_base64(),
                                    m.local_video_srtp_key.to_sdp_inline_base64(),
                                )
                            };
                            let av_neg_slot = Arc::clone(&ctx.av_neg_task);
                            let handle = rt_for_media.spawn(async move {
                                tokio::time::sleep(std::time::Duration::from_millis(150)).await;
                                let mras = c.read().await.fetch_media_relay_token().await.ok();
                                if let Some(ref tok) = mras {
                                    let relay_summary = tok
                                        .relays
                                        .first()
                                        .map(|r| r.host_name.clone())
                                        .unwrap_or_else(|| "direct".into());
                                    info!(relay = %relay_summary, "GTK4 session acquired MRAS TURN token");
                                    let _ = tx
                                        .send(UiMsg::MediaStatus(format!(
                                            "Connected (ICE / {relay_summary})"
                                        )))
                                        .await;
                                }
                                match start_av_negotiation_rw(
                                    &c,
                                    mras.as_ref(),
                                    &local_key_b64,
                                    Some(&local_vkey_b64),
                                    true,
                                    false,
                                    false,
                                )
                                .await
                                {
                                    Ok(nice) => {
                                        *nice_slot.lock().await = Some(nice);
                                    }
                                    Err(e) => error!(error = %e, "GTK4 A/V negotiation failed"),
                                }
                            });
                            if let Ok(mut guard) = av_neg_slot.lock()
                                && let Some(prev) = guard.replace(handle)
                            {
                                prev.abort();
                            }
                        }
                        let should_start_as = {
                            let mut m = media.borrow_mut();
                            if !m.app_sharing_started {
                                m.app_sharing_started = true;
                                true
                            } else {
                                false
                            }
                        };
                        if should_start_as {
                            let c = Arc::clone(&sfb_c);
                            let offer_slot = Arc::clone(&ctx.app_sharing_offer);
                            let handle = rt_for_media.spawn(async move {
                                tokio::time::sleep(std::time::Duration::from_millis(600)).await;
                                match c.read().await.start_application_sharing().await {
                                    Ok(o) => {
                                        info!("GTK4 sent addApplicationSharing viewer offer");
                                        *offer_slot.lock().await = Some(o);
                                    }
                                    Err(e) => {
                                        info!(error = %e, "addApplicationSharing not started on initial connect (will retry on ScreenShareStarted)");
                                    }
                                }
                            });
                            if let Ok(mut g) = ctx.as_init_task.lock()
                                && let Some(prev) = g.replace(handle)
                            {
                                prev.abort();
                            }
                        }
                    }
                }
                ConferenceState::Denied { reason } => {
                    ctx.teardown_media();
                    ctx.cleanup_session_on_exit(true, true);
                    *latest_presentation.borrow_mut() = None;
                    stack.set_visible_child_name("join");
                    layout_btn_for_loop.set_visible(false);
                    protocol_badge_for_loop.set_visible(false);
                    breakout_banner_for_loop.set_visible(false);
                    join_status.set_text(&format!("Entry denied: {reason}"));
                    join_status.set_visible(true);
                    if error_requests_passcode(&reason) {
                        pp_mode_for_loop.set(PassphraseMode::Passcode);
                        pp_lbl_for_loop.set_text(&tr("prejoin.passcode_required"));
                        e2ee_entry_for_loop
                            .set_placeholder_text(Some(&tr("prejoin.passcode_placeholder")));
                        pp_hint_for_loop.set_text(&tr("prejoin.passcode_detected_hint"));
                        pp_hint_for_loop.set_visible(true);
                        pp_box_for_loop.set_visible(true);
                        e2ee_entry_for_loop.grab_focus();
                    }
                    set_header_status(
                        &status_pill,
                        &status_dot,
                        &status_badge,
                        StatusKind::Off,
                        "Denied",
                        &reason,
                    );
                }
                ConferenceState::Left | ConferenceState::Idle => {
                    let was_in_flight = join_in_flight_for_loop.get();
                    join_in_flight_for_loop.set(false);
                    join_btn_for_loop.set_sensitive(true);
                    join_btn_for_loop.set_label(&tr("prejoin.join_now"));
                    if stack.visible_child_name().as_deref() != Some("join") {
                        let disconnect_reason = media.borrow_mut().last_disconnect_error.take();
                        ctx.teardown_media();
                        ctx.cleanup_session_on_exit(true, true);
                        *latest_presentation.borrow_mut() = None;
                        if let Some(reason) = disconnect_reason {
                            join_status.set_text(&reason);
                            join_status.set_visible(true);
                        } else {
                            join_status.set_visible(false);
                            join_status.set_text("");
                        }
                        stack.set_visible_child_name("join");
                        layout_btn_for_loop.set_visible(false);
                        protocol_badge_for_loop.set_visible(false);
                        breakout_banner_for_loop.set_visible(false);
                        set_header_status(
                            &status_pill,
                            &status_dot,
                            &status_badge,
                            StatusKind::Off,
                            "Ready",
                            "Left meeting",
                        );
                    } else if was_in_flight
                        || matches!(
                            status_badge.text().as_str(),
                            "Connecting…" | "Joining..." | "Resolving..."
                        )
                    {
                        protocol_badge_for_loop.set_visible(false);
                        set_header_status(
                            &status_pill,
                            &status_dot,
                            &status_badge,
                            StatusKind::Off,
                            "Ready",
                            "Disconnected",
                        );
                    }
                }
                ConferenceState::Failed(err) => {
                    ctx.teardown_media();
                    ctx.cleanup_session_on_exit(true, true);
                    *latest_presentation.borrow_mut() = None;
                    stack.set_visible_child_name("join");
                    layout_btn_for_loop.set_visible(false);
                    protocol_badge_for_loop.set_visible(false);
                    breakout_banner_for_loop.set_visible(false);
                    join_status.set_text(&format!("Connection failed: {err}"));
                    join_status.set_visible(true);
                    if error_requests_passcode(&err) {
                        pp_mode_for_loop.set(PassphraseMode::Passcode);
                        pp_lbl_for_loop.set_text(&tr("prejoin.passcode_required"));
                        e2ee_entry_for_loop
                            .set_placeholder_text(Some(&tr("prejoin.passcode_placeholder")));
                        pp_hint_for_loop.set_text(&tr("prejoin.passcode_detected_hint"));
                        pp_hint_for_loop.set_visible(true);
                        pp_box_for_loop.set_visible(true);
                        e2ee_entry_for_loop.grab_focus();
                    }
                    set_header_status(
                        &status_pill,
                        &status_dot,
                        &status_badge,
                        StatusKind::Off,
                        "Error",
                        &err,
                    );
                }
            }
        }
        ConferenceEvent::ParticipantJoined(p) => {
            let status_lbl = format_participant_status_label(&p);
            let local_name = {
                let raw = name_entry_for_media.text().trim().to_string();
                if !raw.is_empty() {
                    raw
                } else {
                    let m = media.borrow();
                    let n = m.local_display_name.trim();
                    if n.is_empty() {
                        UserSettings::default().display_name
                    } else {
                        n.to_string()
                    }
                }
            };
            let is_self = p.display_name.trim().eq_ignore_ascii_case(&local_name);
            let (added, count, unread) = {
                let mut m = media.borrow_mut();
                let already = m.participant_meta.contains_key(&p.id);
                m.participant_meta.insert(
                    p.id.clone(),
                    (p.display_name.clone(), status_lbl.clone(), p.in_lobby),
                );
                if is_self {
                    m.self_participant_id = Some(p.id.clone());
                }
                if !already && !is_self {
                    m.roster_participants
                        .push((p.id.clone(), p.display_name.clone()));
                }
                (!already, m.roster_participants.len(), m.unread_chat_count)
            };
            if added {
                let settled = media
                    .borrow()
                    .connected_since
                    .is_some_and(|t| t.elapsed().as_secs() >= 3);
                if settled && !is_self {
                    dispatch_notification(
                        &app_for_quit,
                        &window_for_loop,
                        &media,
                        NotificationSound::ParticipantJoined,
                        "conflux-participant",
                        &format!("{} joined", p.display_name),
                        "",
                    );
                }
                let row_widget = make_participant_row(&p.display_name, &status_lbl);
                if can_moderate_for_loop.get() && !is_self {
                    attach_moderator_menu(
                        &row_widget,
                        &p.id,
                        p.in_lobby,
                        can_assign_pres_for_loop.get(),
                        &active_backend_for_loop,
                        &rt_for_media,
                        &tx_for_media,
                    );
                }
                let row = gtk4::ListBoxRow::builder()
                    .name(&p.id)
                    .selectable(false)
                    .activatable(false)
                    .child(&row_widget)
                    .build();
                participants_list.append(&row);
                sync_chat_recipient_dropdown(
                    &chat_recipient_dd_for_loop,
                    &chat_recipients_for_loop,
                    &media.borrow().roster_participants,
                    true,
                );
                let tab = sidebar_stack_for_loop
                    .visible_child_name()
                    .map(|s| s.to_string())
                    .unwrap_or_else(|| "chat".into());
                sync_drawer_ui(
                    &sidebar_for_loop,
                    &sidebar_stack_for_loop,
                    &sidebar_title_for_loop,
                    &sidebar_dock_for_loop,
                    &people_dock_for_loop,
                    show_sidebar_for_loop.is_active(),
                    &tab,
                    count,
                    unread,
                );
                rebuild_stage(
                    &stage_container,
                    &video_picture,
                    &local_preview_for_loop,
                    &media,
                    &layout_btn_for_loop,
                );
            }
        }
        ConferenceEvent::ParticipantUpdated(p) => {
            let status_lbl = format_participant_status_label(&p);
            let local_name = {
                let raw = name_entry_for_media.text().trim().to_string();
                if !raw.is_empty() {
                    raw
                } else {
                    let m = media.borrow();
                    let n = m.local_display_name.trim();
                    if n.is_empty() {
                        UserSettings::default().display_name
                    } else {
                        n.to_string()
                    }
                }
            };
            let is_self = p.display_name.trim().eq_ignore_ascii_case(&local_name);
            let mut speaker_cleared = false;
            {
                let mut m = media.borrow_mut();
                m.participant_meta.insert(
                    p.id.clone(),
                    (p.display_name.clone(), status_lbl.clone(), p.in_lobby),
                );
                if is_self {
                    m.self_participant_id = Some(p.id.clone());
                }
                if p.audio_muted
                    && m.active_speaker_name
                        .as_deref()
                        .is_some_and(|s| s.eq_ignore_ascii_case(&p.display_name))
                {
                    m.active_speaker_name = None;
                    speaker_cleared = true;
                }
            }
            let build_updated_row = || {
                let rw = make_participant_row(&p.display_name, &status_lbl);
                if can_moderate_for_loop.get() && !is_self {
                    attach_moderator_menu(
                        &rw,
                        &p.id,
                        p.in_lobby,
                        can_assign_pres_for_loop.get(),
                        &active_backend_for_loop,
                        &rt_for_media,
                        &tx_for_media,
                    );
                }
                rw
            };
            let mut child = participants_list.first_child();
            let mut found = false;
            while let Some(w) = child {
                let next = w.next_sibling();
                let matches_id = w.widget_name() == p.id.as_str()
                    || w.first_child()
                        .is_some_and(|c| c.widget_name() == p.id.as_str());
                if matches_id {
                    let row_widget = build_updated_row();
                    if let Ok(lbr) = w.clone().downcast::<gtk4::ListBoxRow>() {
                        lbr.set_child(Some(&row_widget));
                    } else {
                        participants_list.remove(&w);
                        let row = gtk4::ListBoxRow::builder()
                            .name(&p.id)
                            .selectable(false)
                            .activatable(false)
                            .child(&row_widget)
                            .build();
                        participants_list.append(&row);
                    }
                    found = true;
                    break;
                }
                child = next;
            }
            let mut roster_changed = false;
            if !found {
                let mut m = media.borrow_mut();
                if !is_self && !m.roster_participants.iter().any(|(id, _)| id == &p.id) {
                    m.roster_participants
                        .push((p.id.clone(), p.display_name.clone()));
                    roster_changed = true;
                }
                let row = gtk4::ListBoxRow::builder()
                    .name(&p.id)
                    .selectable(false)
                    .activatable(false)
                    .child(&build_updated_row())
                    .build();
                participants_list.append(&row);
            } else {
                let mut m = media.borrow_mut();
                if let Some(entry) = m.roster_participants.iter_mut().find(|(id, _)| id == &p.id)
                    && entry.1 != p.display_name
                {
                    entry.1 = p.display_name.clone();
                    roster_changed = true;
                }
            }
            if roster_changed {
                let (count, unread) = {
                    let m = media.borrow();
                    (m.roster_participants.len(), m.unread_chat_count)
                };
                sync_chat_recipient_dropdown(
                    &chat_recipient_dd_for_loop,
                    &chat_recipients_for_loop,
                    &media.borrow().roster_participants,
                    true,
                );
                let tab = sidebar_stack_for_loop
                    .visible_child_name()
                    .map(|s| s.to_string())
                    .unwrap_or_else(|| "chat".into());
                sync_drawer_ui(
                    &sidebar_for_loop,
                    &sidebar_stack_for_loop,
                    &sidebar_title_for_loop,
                    &sidebar_dock_for_loop,
                    &people_dock_for_loop,
                    show_sidebar_for_loop.is_active(),
                    &tab,
                    count,
                    unread,
                );
            }
            if roster_changed || speaker_cleared {
                rebuild_stage(
                    &stage_container,
                    &video_picture,
                    &local_preview_for_loop,
                    &media,
                    &layout_btn_for_loop,
                );
            }
            let newly_raised_hand = {
                let mut m = media.borrow_mut();
                if p.hand_raised {
                    m.raised_hands.insert(p.id.clone())
                } else {
                    m.raised_hands.remove(&p.id);
                    false
                }
            };
            if newly_raised_hand && !p.display_name.eq_ignore_ascii_case(&local_name) {
                dispatch_notification(
                    &app_for_quit,
                    &window_for_loop,
                    &media,
                    NotificationSound::HandRaised,
                    "conflux-hand",
                    &format!("{} raised their hand", p.display_name),
                    "",
                );
            }
        }
        ConferenceEvent::ParticipantLeft { id } => {
            let (left_name, count, unread) = {
                let mut m = media.borrow_mut();
                let name = m
                    .roster_participants
                    .iter()
                    .find(|(pid, _)| pid == &id)
                    .map(|(_, n)| n.clone());
                m.roster_participants.retain(|(pid, _)| pid != &id);
                m.participant_meta.remove(&id);
                m.raised_hands.remove(&id);
                if let Some(ref departing) = name
                    && m.active_speaker_name
                        .as_deref()
                        .is_some_and(|s| s.eq_ignore_ascii_case(departing))
                {
                    m.active_speaker_name = None;
                }
                (name, m.roster_participants.len(), m.unread_chat_count)
            };
            if let Some(name) = left_name {
                dispatch_notification(
                    &app_for_quit,
                    &window_for_loop,
                    &media,
                    NotificationSound::ParticipantLeft,
                    "conflux-participant",
                    &format!("{name} left"),
                    "",
                );
            }
            let mut child = participants_list.first_child();
            while let Some(w) = child {
                let next = w.next_sibling();
                let matches_id = w.widget_name() == id.as_str()
                    || w.first_child()
                        .is_some_and(|c| c.widget_name() == id.as_str());
                if matches_id {
                    participants_list.remove(&w);
                    break;
                }
                child = next;
            }
            sync_chat_recipient_dropdown(
                &chat_recipient_dd_for_loop,
                &chat_recipients_for_loop,
                &media.borrow().roster_participants,
                true,
            );
            let tab = sidebar_stack_for_loop
                .visible_child_name()
                .map(|s| s.to_string())
                .unwrap_or_else(|| "chat".into());
            sync_drawer_ui(
                &sidebar_for_loop,
                &sidebar_stack_for_loop,
                &sidebar_title_for_loop,
                &sidebar_dock_for_loop,
                &people_dock_for_loop,
                show_sidebar_for_loop.is_active(),
                &tab,
                count,
                unread,
            );
            rebuild_stage(
                &stage_container,
                &video_picture,
                &local_preview_for_loop,
                &media,
                &layout_btn_for_loop,
            );
        }
        ConferenceEvent::ScreenShareStarted { presenter_name, .. } => {
            status_pill
                .set_tooltip_text(Some(&format!("{presenter_name} is sharing their screen")));
            let local_name = {
                let raw = name_entry_for_media.text().trim().to_string();
                if !raw.is_empty() {
                    raw
                } else {
                    let m = media.borrow();
                    let n = m.local_display_name.trim();
                    if n.is_empty() {
                        UserSettings::default().display_name
                    } else {
                        n.to_string()
                    }
                }
            };
            let remote_takeover = {
                let m = media.borrow();
                (m.screencast.is_some() || m.screen_capture.is_some() || m.fake_screen_sharing)
                    && !presenter_name.trim().eq_ignore_ascii_case(&local_name)
                    && presenter_name != "Presenter"
            };
            if remote_takeover {
                info!(%presenter_name, "Another participant took over screen sharing — stopping local share and switching to viewer");
                let pw_to_hide = {
                    let mut m = media.borrow_mut();
                    if let Some(h) = m.rdp_task.take() {
                        h.abort();
                    }
                    m.stop_screen_audio();
                    m.fake_screen_sharing = false;
                    m.screen_capture = None;
                    m.screencast = None;
                    m.rdp_active = false;
                    m.presenter_window.clone()
                };
                if let Some(pw) = pw_to_hide {
                    pw.hide();
                }
                presenter_dock_for_loop.set_visible(false);
                set_dock_btn_state(
                    &share_btn_for_loop,
                    "screen-shared-symbolic",
                    "Share",
                    DockStyle::Normal,
                );
                status_pill.set_tooltip_text(Some(&format!("Viewing {presenter_name}'s screen")));
            }
            if let Some(sfb_c) = ctx.active_sfb_client() {
                let now_hhmm = chrono::Local::now().format("%H:%M").to_string();
                append_chat_row_capped(
                    &chat_list,
                    &make_system_divider(&format!("{presenter_name} started sharing"), &now_hhmm),
                    MAX_CHAT_ROWS,
                );
                let offer_slot = Arc::clone(&ctx.app_sharing_offer);
                rt_for_media.spawn(async move {
                    if remote_takeover {
                        *offer_slot.lock().await = None;
                    }
                    if offer_slot.lock().await.is_none()
                        && let Ok(o) = sfb_c.read().await.start_application_sharing().await
                    {
                        info!("GTK4 sent addApplicationSharing viewer offer on ScreenShareStarted");
                        *offer_slot.lock().await = Some(o);
                    }
                });
            }
        }
        ConferenceEvent::ScreenShareStopped { presenter_id } => {
            if ctx.active_sfb_client().is_some() {
                let now_hhmm = chrono::Local::now().format("%H:%M").to_string();
                append_chat_row_capped(
                    &chat_list,
                    &make_system_divider("Screen sharing stopped", &now_hhmm),
                    MAX_CHAT_ROWS,
                );
                let _ = tx_for_media.try_send(UiMsg::RdpScreenStopped);
            }
            let stopped_local = {
                let mut m = media.borrow_mut();
                let is_local_presenter = presenter_id.is_empty()
                    || m.self_participant_id.as_deref() == Some(presenter_id.as_str());
                if !is_local_presenter || presenter_id.is_empty() {
                    m.remote_tiles.retain(|t| {
                        t.label != "Screen Share"
                            && t.ssrc != 0x5353_0001
                            && !t.label.ends_with("(Screen Share)")
                    });
                    let active_ssrcs: std::collections::HashSet<u32> =
                        m.remote_tiles.iter().map(|t| t.ssrc).collect();
                    m.pinned_ssrcs.retain(|s| active_ssrcs.contains(s));
                }
                if is_local_presenter {
                    let was_rdp_sharing = m.screen_capture.take().is_some();
                    if was_rdp_sharing && let Some(h) = m.rdp_task.take() {
                        h.abort();
                    }
                    let had_sc = m.screencast.take().is_some();
                    let had_tx = m.webrtc_screen_tx.take().is_some();
                    let had_fake = std::mem::replace(&mut m.fake_screen_sharing, false);
                    m.stop_screen_audio();
                    was_rdp_sharing || had_sc || had_tx || had_fake
                } else {
                    false
                }
            };
            if stopped_local {
                if let Some(pw) = media.borrow().presenter_window.clone() {
                    pw.hide();
                }
                presenter_dock_for_loop.set_visible(false);
                set_dock_btn_state(
                    &share_btn_for_loop,
                    "screen-shared-symbolic",
                    "Share",
                    DockStyle::Normal,
                );
            }
            rebuild_stage(
                &stage_container,
                &video_picture,
                &local_preview_for_loop,
                &media,
                &layout_btn_for_loop,
            );
        }
        ConferenceEvent::ChatReceived(chat) => {
            let time = chat.timestamp.format("%H:%M").to_string();
            let display_sender = match &chat.recipient_name {
                Some(rec) if chat.is_self => {
                    format!("{} (Private → {})", chat.sender_name, rec)
                }
                Some(_) => format!("{} (Private)", chat.sender_name),
                None => chat.sender_name.clone(),
            };
            append_chat_row_capped(
                &chat_list,
                &make_chat_bubble(&display_sender, &chat.text, &time, chat.is_self),
                MAX_CHAT_ROWS,
            );
            let scroll_c = chat_scroll_for_loop.clone();
            glib::idle_add_local_once(move || {
                let adj = scroll_c.vadjustment();
                adj.set_value(adj.upper() - adj.page_size());
            });
            let chat_visible = sidebar_for_loop.is_visible()
                && sidebar_stack_for_loop.visible_child_name().as_deref() == Some("chat");
            let (count, unread) = {
                let mut m = media.borrow_mut();
                m.typing_users.remove(&chat.sender_name);
                update_typing_label(&typing_label_for_loop, &m.typing_users);
                if !chat.is_self && !chat_visible {
                    m.unread_chat_count += 1;
                    if let Some(ref pw) = m.presenter_window {
                        pw.sync_control_states(&m);
                    }
                }
                (m.roster_participants.len(), m.unread_chat_count)
            };
            if !chat.is_self && !chat_visible {
                let tab = sidebar_stack_for_loop
                    .visible_child_name()
                    .map(|s| s.to_string())
                    .unwrap_or_else(|| "chat".into());
                sync_drawer_ui(
                    &sidebar_for_loop,
                    &sidebar_stack_for_loop,
                    &sidebar_title_for_loop,
                    &sidebar_dock_for_loop,
                    &people_dock_for_loop,
                    show_sidebar_for_loop.is_active(),
                    &tab,
                    count,
                    unread,
                );
            }
            if !chat.is_self {
                dispatch_notification(
                    &app_for_quit,
                    &window_for_loop,
                    &media,
                    NotificationSound::Chat,
                    "conflux-chat",
                    &format!("Chat from {}", chat.sender_name),
                    &chat.text,
                );
            }
        }
        ConferenceEvent::ReactionReceived {
            participant_name,
            emoji,
            ..
        } => {
            let toast_gen = reaction_gen_for_loop.get().wrapping_add(1);
            reaction_gen_for_loop.set(toast_gen);
            reaction_toast_for_loop.set_text(&format!("{participant_name}  {emoji}"));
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
        }
        ConferenceEvent::TypingStatus {
            participant_name,
            is_typing,
        } => {
            let local_name = {
                let raw = name_entry_for_media.text().trim().to_string();
                if !raw.is_empty() {
                    raw
                } else {
                    let m = media.borrow();
                    let n = m.local_display_name.trim();
                    if n.is_empty() {
                        UserSettings::default().display_name
                    } else {
                        n.to_string()
                    }
                }
            };
            if !participant_name.trim().eq_ignore_ascii_case(&local_name) {
                let mut m = media.borrow_mut();
                if is_typing {
                    m.typing_users
                        .insert(participant_name, std::time::Instant::now());
                } else {
                    m.typing_users.remove(&participant_name);
                }
                update_typing_label(&typing_label_for_loop, &m.typing_users);
            }
        }
        ConferenceEvent::PresentationUpdated(slide) => {
            if stack.visible_child_name().as_deref() != Some("meeting") {
                return;
            }
            *active_slide_for_loop.borrow_mut() = Some(slide.clone());
            let (wb_hidden, popped) = {
                let m = media.borrow();
                (m.hide_whiteboard, m.screen_popped_out)
            };
            wb_draw_bar_for_loop.set_visible(can_wb_draw_for_loop.get() && !wb_hidden && !popped);
            // Latest-only coalescing so rapid whiteboard drag strokes never pile up
            // redundant 3.68 MB Cairo rasterizations on the GTK main thread.
            *latest_presentation.borrow_mut() = Some(slide);
            if !presentation_render_pending.replace(true) {
                let slot = Rc::clone(&latest_presentation);
                let pending = Rc::clone(&presentation_render_pending);
                let active_slide_chk = Rc::clone(&active_slide_for_loop);
                let stack_chk = stack_for_loop.clone();
                let video_pic_p = video_picture.clone();
                let stage_p = stage_container.clone();
                let local_prev_p = local_preview_for_loop.clone();
                let media_p = Rc::clone(&media);
                let layout_btn_p = layout_btn_for_loop.clone();
                let popout_chk_p = popout_check_for_loop.clone();
                glib::idle_add_local_once(move || {
                    pending.set(false);
                    let Some(slide) = slot.borrow_mut().take() else {
                        return;
                    };
                    // Guard against stale slide render firing after Leave/Clear/Lobby
                    if active_slide_chk.borrow().is_none()
                        || stack_chk.visible_child_name().as_deref() != Some("meeting")
                    {
                        return;
                    }
                    if let Some(tex) = render_presentation_slide_texture(&slide) {
                        video_pic_p.set_paintable(Some(&tex));
                        let needs_rebuild = {
                            let mut m = media_p.borrow_mut();
                            let was_wb = m.rdp_active && m.stage_is_whiteboard;
                            let new_res = Some((slide.width as u32, slide.height as u32));
                            let res_changed = m.rdp_resolution != new_res;
                            m.rdp_active = true;
                            m.stage_is_whiteboard = true;
                            m.rdp_resolution = new_res;
                            !was_wb || (res_changed && m.screen_zoom > 1.05)
                        };
                        if needs_rebuild {
                            sync_popout_window(
                                &stage_p,
                                &video_pic_p,
                                &local_prev_p,
                                &media_p,
                                &layout_btn_p,
                                &popout_chk_p,
                            );
                            rebuild_stage(
                                &stage_p,
                                &video_pic_p,
                                &local_prev_p,
                                &media_p,
                                &layout_btn_p,
                            );
                        }
                    }
                });
            }
        }
        ConferenceEvent::PresentationCleared => {
            *active_slide_for_loop.borrow_mut() = None;
            wb_draw_toggle_for_loop.set_active(false);
            wb_draw_bar_for_loop.set_visible(false);
            *latest_presentation.borrow_mut() = None;
            clear_slide_pixbuf_cache();
            video_picture.set_paintable(None::<&gdk::Paintable>);
            {
                let mut m = media.borrow_mut();
                m.rdp_active = false;
                m.stage_is_whiteboard = false;
                m.screen_popped_out = false;
                m.rdp_resolution = None;
                m.screen_zoom = 1.0;
            }
            popout_check_for_loop.set_active(false);
            sync_popout_window(
                &stage_container,
                &video_picture,
                &local_preview_for_loop,
                &media,
                &layout_btn_for_loop,
                &popout_check_for_loop,
            );
            rebuild_stage(
                &stage_container,
                &video_picture,
                &local_preview_for_loop,
                &media,
                &layout_btn_for_loop,
            );
        }
        ConferenceEvent::BreakoutRoomsUpdated(rooms) => {
            while let Some(child) = breakouts_list_for_loop.first_child() {
                breakouts_list_for_loop.remove(&child);
            }
            let now = std::time::Instant::now();
            let mut timer_entries = Vec::new();
            let mut first_deadline: Option<std::time::Instant> = None;
            if rooms.is_empty() {
                {
                    let mut m = media.borrow_mut();
                    m.breakout_timers.clear();
                    m.breakout_active_deadline = None;
                }
                breakouts_list_for_loop.append(
                    &Label::builder()
                        .label("No active breakout rooms")
                        .css_classes(["dim-label"])
                        .margin_top(12)
                        .build(),
                );
            } else {
                for room in rooms {
                    let row = GtkBox::builder()
                        .orientation(Orientation::Horizontal)
                        .spacing(8)
                        .margin_top(4)
                        .margin_bottom(4)
                        .margin_start(4)
                        .margin_end(4)
                        .build();
                    let info_col = GtkBox::new(Orientation::Vertical, 2);
                    info_col.set_hexpand(true);
                    let title = Label::builder()
                        .label(&room.name)
                        .xalign(0.0)
                        .css_classes(["heading"])
                        .build();
                    let rem_secs = room
                        .remaining_secs
                        .or_else(|| (room.duration_secs > 0).then_some(room.duration_secs));
                    let deadline =
                        rem_secs.map(|s| now + std::time::Duration::from_secs(u64::from(s)));
                    if first_deadline.is_none()
                        || media.borrow().breakout_active_name.as_deref()
                            == Some(room.name.as_str())
                    {
                        first_deadline = deadline;
                    }
                    let rem = rem_secs
                        .map(|s| format!("{} left", format_breakout_countdown(u64::from(s))))
                        .unwrap_or_else(|| format!("{}m", room.duration_secs / 60));
                    let meta = Label::builder()
                        .label(format!("{} participants · {rem}", room.participants.len()))
                        .xalign(0.0)
                        .css_classes(["dim-label", "chat-time"])
                        .build();
                    timer_entries.push(BreakoutTimerEntry {
                        participant_count: room.participants.len(),
                        deadline,
                        duration_secs: room.duration_secs,
                        meta_label: meta.clone(),
                    });
                    info_col.append(&title);
                    info_col.append(&meta);

                    let join_br_btn = Button::with_label("Join");
                    let rid = room.id.clone();
                    let br_slot = Arc::clone(&active_breakouts_for_loop);
                    let br_gen_click = Arc::clone(&session_gen_for_loop);
                    let rt_br = Arc::clone(&rt_for_media);
                    let tx_br = tx_for_media.clone();
                    join_br_btn.connect_clicked(move |btn| {
                        btn.set_sensitive(false);
                        let btn_weak = btn.downgrade();
                        let rid = rid.clone();
                        let br_slot = Arc::clone(&br_slot);
                        let gen_ref = Arc::clone(&br_gen_click);
                        let expected_gen = gen_ref.load(std::sync::atomic::Ordering::SeqCst);
                        let tx_br = tx_br.clone();
                        let (done_tx, done_rx) = tokio::sync::oneshot::channel::<bool>();
                        rt_br.spawn(async move {
                            let mut ok = false;
                            if let Some(ctrl) = br_slot.lock().await.clone() {
                                match ctrl.join_room(&rid).await {
                                    Ok(target) => {
                                        if gen_ref.load(std::sync::atomic::Ordering::SeqCst)
                                            == expected_gen
                                        {
                                            let _ = tx_br
                                                .send(UiMsg::SessionScoped {
                                                    session_gen: expected_gen,
                                                    msg: Box::new(UiMsg::SwitchToBreakoutRoom {
                                                        room_name: target.room_name,
                                                        join_url: target.join_url,
                                                    }),
                                                })
                                                .await;
                                            ok = true;
                                        }
                                    }
                                    Err(e) => {
                                        error!(error = %e, "Failed to join breakout room");
                                        if gen_ref.load(std::sync::atomic::Ordering::SeqCst)
                                            == expected_gen
                                        {
                                            let _ = tx_br
                                                .send(UiMsg::SessionScoped {
                                                    session_gen: expected_gen,
                                                    msg: Box::new(UiMsg::ActionErrorToast(
                                                        format!(
                                                            "Failed to join breakout room: {e}"
                                                        ),
                                                    )),
                                                })
                                                .await;
                                        }
                                    }
                                }
                            }
                            let _ = done_tx.send(ok);
                        });
                        glib::spawn_future_local(async move {
                            if !done_rx.await.unwrap_or(false)
                                && let Some(b) = btn_weak.upgrade()
                            {
                                b.set_sensitive(true);
                            }
                        });
                    });
                    row.append(&info_col);
                    row.append(&join_br_btn);
                    breakouts_list_for_loop.append(&row);
                }
                let mut m = media.borrow_mut();
                m.breakout_timers = timer_entries;
                if first_deadline.is_some() {
                    m.breakout_active_deadline = first_deadline;
                }
            }
        }
        ConferenceEvent::BreakoutRoomJoined { room_name, .. } => {
            {
                let mut m = media.borrow_mut();
                m.breakout_active_name = Some(room_name.clone());
                if m.breakout_active_deadline.is_none() {
                    m.breakout_active_deadline = m.breakout_timers.first().and_then(|t| t.deadline);
                }
            }
            breakout_label_for_loop.set_text(&room_name);
            breakout_banner_for_loop.set_visible(true);
        }
        ConferenceEvent::BreakoutRoomLeft => {
            media.borrow_mut().breakout_active_name = None;
            breakout_banner_for_loop.set_visible(false);
        }
        ConferenceEvent::PollUpdated(poll_opt) => {
            while let Some(child) = poll_options_for_loop.first_child() {
                poll_options_for_loop.remove(&child);
            }
            if let Some(poll) = poll_opt {
                *current_poll_id_for_loop.borrow_mut() = Some(poll.id.clone());
                poll_publish_for_loop.set_sensitive(!poll.published);
                poll_cancel_for_loop.set_sensitive(!poll.ended);
                let q = if poll.question.trim().is_empty() {
                    "Active Poll"
                } else {
                    poll.question.as_str()
                };
                poll_question_for_loop.set_text(q);
                let total_votes: u32 = poll.options.iter().map(|o| o.vote_count).sum();
                let state_lbl = if poll.published {
                    "Results published"
                } else if poll.ended {
                    "Ended"
                } else {
                    "Live"
                };
                poll_status_for_loop.set_text(&format!("{state_lbl} · {total_votes} vote(s)"));
                for opt in poll.options {
                    let pct = (opt.vote_count * 100).checked_div(total_votes).unwrap_or(0);
                    let btn_lbl = if total_votes > 0 {
                        format!("{}  ({} · {pct}%)", opt.key, opt.vote_count)
                    } else {
                        opt.key.clone()
                    };
                    let vote_btn = Button::builder()
                        .label(&btn_lbl)
                        .sensitive(!poll.ended)
                        .hexpand(true)
                        .build();
                    let pid = poll.id.clone();
                    let oid = opt.id;
                    let polls_slot = Arc::clone(&active_polls_for_loop);
                    let rt_p = Arc::clone(&rt_for_media);
                    let tx_p = tx_for_media.clone();
                    vote_btn.connect_clicked(move |_| {
                        let pid = pid.clone();
                        let polls_slot = Arc::clone(&polls_slot);
                        let tx_p = tx_p.clone();
                        rt_p.spawn(async move {
                            if let Some(ctrl) = polls_slot.lock().await.clone()
                                && let Err(e) = ctrl.vote(&pid, vec![oid]).await
                            {
                                error!(error = %e, "Failed to submit poll vote");
                                let _ = tx_p
                                    .send(UiMsg::ActionErrorToast(format!("Poll vote failed: {e}")))
                                    .await;
                            }
                        });
                    });
                    poll_options_for_loop.append(&vote_btn);
                }
                let on_polls = show_sidebar_for_loop.is_active()
                    && sidebar_stack_for_loop.visible_child_name().as_deref() == Some("polls");
                if !poll.ended && !on_polls {
                    media.borrow_mut().has_unread_poll = true;
                    set_dock_btn_state(
                        &polls_dock_for_loop,
                        "view-list-symbolic",
                        "Polls •",
                        DockStyle::Unread,
                    );
                } else if poll.ended {
                    media.borrow_mut().has_unread_poll = false;
                    if !on_polls {
                        set_dock_btn_state(
                            &polls_dock_for_loop,
                            "view-list-symbolic",
                            "Polls",
                            DockStyle::Normal,
                        );
                    }
                }
            } else {
                *current_poll_id_for_loop.borrow_mut() = None;
                media.borrow_mut().has_unread_poll = false;
                poll_publish_for_loop.set_sensitive(false);
                poll_cancel_for_loop.set_sensitive(false);
                poll_question_for_loop.set_text("No active poll");
                poll_status_for_loop.set_text("Start a poll or wait for the presenter.");
                let on_polls = show_sidebar_for_loop.is_active()
                    && sidebar_stack_for_loop.visible_child_name().as_deref() == Some("polls");
                set_dock_btn_state(
                    &polls_dock_for_loop,
                    "view-list-symbolic",
                    "Polls",
                    if on_polls {
                        DockStyle::Active
                    } else {
                        DockStyle::Normal
                    },
                );
            }
        }
        ConferenceEvent::CapabilitiesChanged(caps) => {
            ctx.apply_capabilities(&caps, false);
        }
        ConferenceEvent::LocalAudioMuted(muted) => {
            if muted {
                {
                    let mut m = media.borrow_mut();
                    m.ptt_active = false;
                    m.prejoin_join_muted = true;
                    m.webrtc_mic_wanted_muted = true;
                    if let Some(ref mic) = m.webrtc_mic {
                        mic.set_muted(true);
                    }
                    // When a moderator force-mutes us on a single-audio-track
                    // `MixIntoMainAudio` backend (CMS), stop mixed screen audio
                    // rather than fighting the moderator with `SetMicMuted(false)`.
                    if m.webrtc_screen_audio_mode == conflux_core::ScreenAudioMode::MixIntoMainAudio
                        && m.screen_audio_active
                    {
                        m.stop_screen_audio();
                    }
                    m.sync_webrtc_server_mic_mute();
                    if let Some(ref pw) = m.presenter_window {
                        pw.sync_control_states(&m);
                    }
                }
                set_dock_btn_state(
                    &mic_btn_for_media,
                    "microphone-disabled-symbolic",
                    "Muted",
                    DockStyle::Danger,
                );
                status_pill.set_tooltip_text(Some("Microphone muted by moderator"));
                let toast_gen = reaction_gen_for_loop.get().wrapping_add(1);
                reaction_gen_for_loop.set(toast_gen);
                reaction_toast_for_loop.set_text("Microphone muted by host");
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
            }
        }
        ConferenceEvent::ServerInfo {
            detail,
            media_ready,
        } => {
            info!(%detail, media_ready, "Conference server metadata updated");
            let badge = format_compact_protocol_badge(&detail);
            if !badge.is_empty() {
                protocol_badge_for_loop.set_text(&badge);
                if stack.visible_child_name().as_deref() == Some("meeting") {
                    protocol_badge_for_loop.set_visible(true);
                }
            }
            let start_webrtc = {
                let mut m = media.borrow_mut();
                m.last_media_detail = detail.clone();
                if media_ready && !m.webrtc_media_started {
                    if stack.visible_child_name().as_deref() == Some("meeting") {
                        m.webrtc_media_pending = false;
                        m.webrtc_media_started = true;
                        true
                    } else {
                        // Defer media start until admitted to the active Meeting
                        // stage so Lobby guests never start live mic/camera early
                        // or trigger media timeouts while waiting for admission.
                        m.webrtc_media_pending = true;
                        false
                    }
                } else {
                    false
                }
            };
            status_pill.set_tooltip_text(Some(&detail));
            if start_webrtc {
                let backend_slot = Arc::clone(&active_backend_for_loop);
                let gen_check = Arc::clone(&session_gen_for_loop);
                let start_gen = gen_check.load(std::sync::atomic::Ordering::SeqCst);
                let ws_gen_ref = Arc::clone(&webrtc_start_gen_for_loop);
                let my_ws_gen = ws_gen_ref.fetch_add(1, std::sync::atomic::Ordering::SeqCst) + 1;
                let tx = tx_for_media.clone();
                let handle = rt_for_media.spawn(async move {
                // Wait briefly if join() is still storing the newly-connected backend into active_slot
                let mut started = false;
                for _ in 0..80 {
                    if gen_check.load(std::sync::atomic::Ordering::SeqCst)
                        != start_gen
                        || ws_gen_ref
                            .load(std::sync::atomic::Ordering::SeqCst)
                            != my_ws_gen
                    {
                        return;
                    }
                    let guard = backend_slot.lock().await;
                    if let Some(backend) = guard.as_ref() {
                        match backend.start_webrtc_media().await {
                            Ok(Some(bridge)) => {
                                if gen_check
                                    .load(std::sync::atomic::Ordering::SeqCst)
                                    == start_gen
                                    && ws_gen_ref.load(
                                        std::sync::atomic::Ordering::SeqCst,
                                    ) == my_ws_gen
                                {
                                    let _ = tx
                                        .send(UiMsg::WebRtcMediaReady {
                                            start_gen: my_ws_gen,
                                            bridge,
                                        })
                                        .await;
                                } else {
                                    let _ = bridge.cmd_tx.try_send(
                                        conflux_core::WebRtcMediaCommand::Close,
                                    );
                                }
                                started = true;
                            }
                            Ok(None) => {}
                            Err(e) => {
                                error!(error = %e, "Failed to start WebRTC/LiveKit media bridge");
                            }
                        }
                        break;
                    }
                    drop(guard);
                    tokio::time::sleep(std::time::Duration::from_millis(50)).await;
                }
                if !started
                    && gen_check.load(std::sync::atomic::Ordering::SeqCst)
                        == start_gen
                    && ws_gen_ref.load(std::sync::atomic::Ordering::SeqCst)
                        == my_ws_gen
                {
                    let _ = tx
                        .send(UiMsg::WebRtcMediaFailed { start_gen: my_ws_gen })
                        .await;
                }
            });
                if let Ok(mut g) = webrtc_start_task_for_loop.lock()
                    && let Some(prev) = g.replace(handle)
                {
                    prev.abort();
                }
            }
        }
        ConferenceEvent::ParticipantVideoChanged {
            participant_id,
            display_name,
            video_msi,
            active,
        } => {
            let local_name = {
                let raw = name_entry_for_media.text().trim().to_string();
                if !raw.is_empty() {
                    raw
                } else {
                    let m = media.borrow();
                    let n = m.local_display_name.trim();
                    if n.is_empty() {
                        UserSettings::default().display_name
                    } else {
                        n.to_string()
                    }
                }
            };
            info!(%participant_id, ?display_name, ?video_msi, active, "UCWA ParticipantVideoChanged");
            if let Some(msi) = video_msi {
                let name = display_name.unwrap_or_else(|| format!("Participant {msi}"));
                if name.eq_ignore_ascii_case(&local_name) {
                    return;
                }
                let tiles_changed = {
                    let mut m = media.borrow_mut();
                    if !active {
                        let before = m.remote_tiles.len();
                        m.remote_tiles.retain(|t| t.ssrc != msi);
                        m.pinned_ssrcs.retain(|&s| s != msi);
                        m.remote_tiles.len() != before
                    } else if let Some(tile) = m.remote_tiles.iter_mut().find(|t| t.ssrc == msi) {
                        if tile.label != name {
                            tile.label = name.clone();
                            true
                        } else {
                            false
                        }
                    } else {
                        false
                    }
                };
                if tiles_changed {
                    ctx.rebuild_stage();
                }
                let msis = Arc::clone(&ctx.active_video_msis);
                rt_for_media.spawn(async move {
                    let mut guard = msis.lock().await;
                    if active {
                        guard.insert(msi, name);
                    } else {
                        guard.remove(&msi);
                    }
                });
            }
        }
        ConferenceEvent::AudioVideoNegotiated { sdp_answer } => {
            if media.borrow().srtp_audio.is_some() {
                info!("Ignoring mid-call renegotiation SDP answer (active SRTP bridges preserved)");
                return;
            }
            let nice_slot = Arc::clone(&ctx.nice_ice);
            let tx = tx_for_media.clone();
            let fallback_port = media.borrow().local_audio_port;
            let local_vkey_raw = media.borrow().local_video_srtp_key.raw;
            let msis_for_av = Arc::clone(&ctx.active_video_msis);
            let slot_labels_for_av = Arc::clone(&ctx.slot_labels);
            let vsr_slot = Arc::clone(&ctx.vsr_task);
            let srtp_gen = session_gen_for_loop.load(std::sync::atomic::Ordering::SeqCst);
            rt_for_media.spawn(async move {
                let mut guard = nice_slot.lock().await;
                if let Some(nice) = guard.as_mut()
                    && let Some(res) = activate_av_bridges(
                        nice,
                        &sdp_answer,
                        local_vkey_raw,
                        fallback_port,
                        msis_for_av,
                        slot_labels_for_av,
                    )
                    .await
                {
                    if let Some(prev) = std::mem::replace(&mut *vsr_slot.lock().await, res.vsr_task)
                    {
                        prev.abort();
                    }
                    if let Some(a) = res.audio {
                        let _ = tx
                            .send(UiMsg::SessionScoped {
                                session_gen: srtp_gen,
                                msg: Box::new(UiMsg::SrtpAudioReady {
                                    local_rx_port: a.local_rx_port,
                                    remote_tx_port: a.remote_tx_port,
                                    remote_key: a.remote_key,
                                }),
                            })
                            .await;
                    }
                    if let Some(v) = res.video {
                        let _ = tx
                            .send(UiMsg::SessionScoped {
                                session_gen: srtp_gen,
                                msg: Box::new(UiMsg::SrtpVideoReady {
                                    local_rx_port: v.local_rx_port,
                                    remote_tx_port: v.remote_tx_port,
                                    remote_key: v.remote_key,
                                    payload_type: v.payload_type,
                                    video_quality: res.video_quality,
                                }),
                            })
                            .await;
                    }
                }
            });
        }
        ConferenceEvent::ApplicationSharingNegotiated { sdp_answer } => {
            if media.borrow().rdp_task.is_some() {
                info!("Ignoring duplicate/renegotiation ApplicationSharing SDP answer");
                return;
            }
            let Some(sfb_c) = ctx.active_sfb_client() else {
                return;
            };
            let offer_slot = Arc::clone(&ctx.app_sharing_offer);
            let rx_slot = Arc::clone(&ctx.sharer_frame_rx);
            let tx = tx_for_media.clone();
            let handle = rt_for_media.spawn(async move {
                let Some(offer) = offer_slot.lock().await.clone() else {
                    error!("ApplicationSharingNegotiated without local offer");
                    return;
                };
                let sharer_src = if offer.role == AppSharingRole::Sharer {
                    rx_slot
                        .lock()
                        .await
                        .take()
                        .map(|(frame_rx, width, height)| SharerFrameSource {
                            frame_rx,
                            width,
                            height,
                        })
                } else {
                    None
                };
                let (viewer_tx, mut viewer_rx) = tokio::sync::mpsc::channel::<RdpFrame>(8);
                let tx_fwd = tx.clone();
                let latest_slot: Arc<std::sync::Mutex<Option<RdpFrame>>> =
                    Arc::new(std::sync::Mutex::new(None));
                let pending_flag = Arc::new(std::sync::atomic::AtomicBool::new(false));
                let fwd = tokio::spawn(async move {
                    while let Some(frame) = viewer_rx.recv().await {
                        if let Ok(mut g) = latest_slot.lock() {
                            *g = Some(frame);
                        }
                        if !pending_flag.swap(true, std::sync::atomic::Ordering::AcqRel)
                            && tx_fwd
                                .send(UiMsg::RdpScreenFrameReady {
                                    slot: Arc::clone(&latest_slot),
                                    pending: Arc::clone(&pending_flag),
                                })
                                .await
                                .is_err()
                        {
                            break;
                        }
                    }
                });
                if let Err(e) =
                    run_appsharing_session(sfb_c, offer, &sdp_answer, sharer_src, Some(viewer_tx))
                        .await
                {
                    error!(error = %e, "ApplicationSharing session failed");
                }
                fwd.abort();
                let _ = tx.send(UiMsg::RdpScreenStopped).await;
            });
            media.borrow_mut().rdp_task = Some(handle);
        }
        ConferenceEvent::Error(err) => {
            error!(%err, "Conference backend error");
            if stack.visible_child_name().as_deref() == Some("join") {
                return;
            }
            let lower = err.to_ascii_lowercase();
            if err.starts_with("Reconnecting") || lower.contains("reconnecting") {
                let was_reconnecting = {
                    let mut m = media.borrow_mut();
                    let prev = m.is_reconnecting;
                    m.is_reconnecting = true;
                    prev
                };
                set_header_status(
                    &status_pill,
                    &status_dot,
                    &status_badge,
                    StatusKind::Waiting,
                    "Reconnecting…",
                    &err,
                );
                // Debounce ConnectionAlert sound/desktop notification to once per outage
                if !was_reconnecting {
                    dispatch_notification(
                        &app_for_quit,
                        &window_for_loop,
                        &media,
                        NotificationSound::ConnectionAlert,
                        "conflux-connection",
                        "Connection Interrupted",
                        &err,
                    );
                }
            } else {
                if lower.contains("disconnect")
                    || lower.contains("removed")
                    || lower.contains("kicked")
                {
                    media.borrow_mut().last_disconnect_error = Some(err.clone());
                }
                let is_terminal_media_loss = lower.contains("media disconnected")
                    || (media.borrow().is_reconnecting && lower.contains("disconnected"));
                if is_terminal_media_loss {
                    {
                        let mut m = media.borrow_mut();
                        m.is_reconnecting = false;
                        m.connected_since = None;
                    }
                    set_header_status(
                        &status_pill,
                        &status_dot,
                        &status_badge,
                        StatusKind::Off,
                        "Media lost",
                        &err,
                    );
                } else {
                    status_pill.set_tooltip_text(Some(&err));
                }
                // Surface non-reconnecting errors visibly via the stage toast banner
                reaction_toast_for_loop.set_text(&format!("⚠ {err}"));
                reaction_toast_for_loop.set_visible(true);
                let seq = reaction_gen_for_loop.get().wrapping_add(1);
                reaction_gen_for_loop.set(seq);
                let tl = reaction_toast_for_loop.clone();
                let tg = Rc::clone(&reaction_gen_for_loop);
                glib::timeout_add_seconds_local_once(5, move || {
                    if tg.get() == seq {
                        tl.set_visible(false);
                    }
                });
            }
        }
    }
}
