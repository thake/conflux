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

pub(crate) fn handle_sfb_event(ctx: &Rc<AppContext>, ev: MeetingEvent) {
    let active_slide_for_loop = Rc::clone(&ctx.active_slide_for_draw);
    let app_for_quit = ctx.app.clone();
    let as_init_for_media = Arc::clone(&ctx.as_init_task);
    let as_offer_for_media = Arc::clone(&ctx.app_sharing_offer);
    let av_neg_for_media = Arc::clone(&ctx.av_neg_task);
    let chat_list = ctx.meeting.chat_list.clone();
    let chat_recipient_dd_for_loop = ctx.meeting.chat_recipient_dropdown.clone();
    let chat_recipients_for_loop = Rc::clone(&ctx.chat_recipients);
    let chat_scroll_for_loop = ctx.meeting.chat_scroll.clone();
    let client_for_media = Arc::clone(&ctx.client);
    let join_btn_for_loop = ctx.prejoin.join_btn.clone();
    let join_in_flight_for_loop = Rc::clone(&ctx.join_in_flight);
    let join_status = ctx.prejoin.join_status.clone();
    let latest_presentation = Rc::clone(&ctx.latest_presentation);
    let layout_btn_for_loop = ctx.header.layout_btn.clone();
    let lobby_label = ctx.lobby.lobby_label.clone();
    let local_preview_for_loop = ctx.meeting.local_preview_frame.clone();
    let media = Rc::clone(&ctx.media);
    let mic_bar_for_loop = ctx.settings.mic_level_bar.clone();
    let msis_for_media = Arc::clone(&ctx.active_video_msis);
    let name_entry_for_media = ctx.prejoin.name_entry.clone();
    let nice_for_media = Arc::clone(&ctx.nice_ice);
    let participants_list = ctx.meeting.participants_list.clone();
    let people_dock_for_loop = ctx.meeting.people_dock_btn.clone();
    let popout_check_for_loop = ctx.header.popout_screen_check.clone();
    let prejoin_mic_bar_for_loop = ctx.prejoin.prejoin_mic_bar.clone();
    let prejoin_mic_test_for_loop = ctx.prejoin.prejoin_mic_test_btn.clone();
    let presenter_dock_for_loop = ctx.meeting.presenter_dock_btn.clone();
    let protocol_badge_for_loop = ctx.header.protocol_badge.clone();
    let raise_hand_for_loop = ctx.meeting.raise_hand_btn.clone();
    let raised_state_for_loop = Rc::clone(&ctx.raised_state);
    let rt_for_media = Arc::clone(&ctx.rt);
    let session_gen_for_loop = Arc::clone(&ctx.session_gen);
    let share_btn_for_loop = ctx.meeting.share_btn.clone();
    let sharer_rx_for_media = Arc::clone(&ctx.sharer_frame_rx);
    let show_sidebar_for_loop = ctx.header.show_sidebar_check.clone();
    let sidebar_dock_for_loop = ctx.meeting.sidebar_dock_btn.clone();
    let sidebar_for_loop = ctx.meeting.sidebar.clone();
    let sidebar_stack_for_loop = ctx.meeting.sidebar_stack.clone();
    let sidebar_title_for_loop = ctx.meeting.sidebar_title.clone();
    let slot_labels_for_media = Arc::clone(&ctx.slot_labels);
    let stack = ctx.stack.clone();
    let stage_container = ctx.meeting.stage_container.clone();
    let status_badge = ctx.header.status_badge.clone();
    let status_dot = ctx.header.status_dot.clone();
    let status_pill = ctx.header.status_pill.clone();
    let test_mic_for_loop = ctx.settings.test_mic_btn.clone();
    let tx_for_media = ctx.ui_tx.clone();
    let typing_label_for_loop = ctx.meeting.typing_label.clone();
    let video_picture = ctx.meeting.video_picture.clone();
    let vsr_task_for_media = Arc::clone(&ctx.vsr_task);
    let wb_draw_bar_for_loop = ctx.meeting.whiteboard_draw_bar.clone();
    let wb_draw_toggle_for_loop = ctx.meeting.wb_draw_toggle_btn.clone();
    let window_for_loop = ctx.window.clone();

    match ev {
        MeetingEvent::StateChanged(st) => match st {
            MeetingState::Resolving => {
                if join_in_flight_for_loop.get()
                    || stack.visible_child_name().as_deref() != Some("join")
                {
                    set_header_status(
                        &status_pill,
                        &status_dot,
                        &status_badge,
                        StatusKind::Waiting,
                        "Resolving...",
                        "Resolving meeting URL",
                    );
                }
            }
            MeetingState::Joining => {
                if join_in_flight_for_loop.get()
                    || stack.visible_child_name().as_deref() != Some("join")
                {
                    set_header_status(
                        &status_pill,
                        &status_dot,
                        &status_badge,
                        StatusKind::Waiting,
                        "Joining...",
                        "Authenticating with meeting server",
                    );
                }
            }
            MeetingState::InLobby { message } => {
                join_in_flight_for_loop.set(false);
                join_btn_for_loop.set_sensitive(true);
                join_btn_for_loop.set_label(&tr("prejoin.join_now"));
                let (preserve_muted, preserve_cam, had_live_media) = {
                    let m = media.borrow();
                    let muted = m
                        .srtp_audio
                        .as_ref()
                        .map_or(m.prejoin_join_muted, |s| s.is_muted());
                    let cam = m.srtp_video_tx.is_some() || m.prejoin_cam_wanted;
                    let live = m.srtp_audio.is_some()
                        || m.srtp_video_tx.is_some()
                        || m.av_started
                        || m.app_sharing_started
                        || m.inhibit_active;
                    (muted, cam, live)
                };
                if had_live_media {
                    if let Ok(mut g) = av_neg_for_media.lock()
                        && let Some(h) = g.take()
                    {
                        h.abort();
                    }
                    if let Ok(mut g) = as_init_for_media.lock()
                        && let Some(h) = g.take()
                    {
                        h.abort();
                    }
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
                }
                lobby_label.set_text(&message);
                set_header_status(
                    &status_pill,
                    &status_dot,
                    &status_badge,
                    StatusKind::Waiting,
                    "In Lobby",
                    &message,
                );
                stack.set_visible_child_name("lobby");
            }
            MeetingState::Connected => {
                join_in_flight_for_loop.set(false);
                join_btn_for_loop.set_sensitive(true);
                join_btn_for_loop.set_label(&tr("prejoin.join_now"));
                let (was_lobby, elapsed_badge) = {
                    let mut m = media.borrow_mut();
                    m.acquire_call_inhibit(&app_for_quit, &window_for_loop);
                    let was_in_lobby = stack.visible_child_name().as_deref() == Some("lobby");
                    m.prejoin_video = None;
                    m.mic_monitor = None;
                    m.is_reconnecting = false;
                    m.last_disconnect_error = None;
                    m.last_media_detail = "Connected to meeting".into();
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
                    (was_in_lobby, badge)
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
                stack.set_visible_child_name("meeting");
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
                    // Gather libnice OC2007R2 + MRAS Edge relay candidates (Audio + Video) & send addAudioVideo offer
                    let c = Arc::clone(&client_for_media);
                    let nice_slot = Arc::clone(&nice_for_media);
                    let tx = tx_for_media.clone();
                    let (local_key_b64, local_vkey_b64) = {
                        let m = media.borrow();
                        (
                            m.local_srtp_key.to_sdp_inline_base64(),
                            m.local_video_srtp_key.to_sdp_inline_base64(),
                        )
                    };
                    let av_neg_slot = Arc::clone(&av_neg_for_media);
                    let handle = rt_for_media.spawn(async move {
                        tokio::time::sleep(std::time::Duration::from_millis(150)).await;
                        let mras = c.lock().await.fetch_media_relay_token().await.ok();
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
                        match start_av_negotiation(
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
                // Also subscribe to inbound RDP applicationSharing if available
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
                    let c = Arc::clone(&client_for_media);
                    let offer_slot = Arc::clone(&as_offer_for_media);
                    let handle = rt_for_media.spawn(async move {
                    tokio::time::sleep(std::time::Duration::from_millis(600)).await;
                    match c.lock().await.start_application_sharing().await {
                        Ok(o) => {
                            info!("GTK4 sent addApplicationSharing viewer offer");
                            *offer_slot.lock().await = Some(o);
                        }
                        Err(e) => {
                            info!(error = %e, "addApplicationSharing not started on initial connect (will retry on ScreenShareStarted)");
                        }
                    }
                });
                    if let Ok(mut g) = as_init_for_media.lock()
                        && let Some(prev) = g.replace(handle)
                    {
                        prev.abort();
                    }
                }
            }
            MeetingState::Denied { reason } => {
                ctx.teardown_media();
                let was_in_meeting = stack.visible_child_name().as_deref() == Some("meeting");
                ctx.cleanup_session_on_exit(true, true);
                *latest_presentation.borrow_mut() = None;
                set_header_status(
                    &status_pill,
                    &status_dot,
                    &status_badge,
                    StatusKind::Off,
                    if was_in_meeting { "Ended" } else { "Denied" },
                    &reason,
                );
                join_status.set_text(&if was_in_meeting {
                    format!("Disconnected from meeting: {reason}")
                } else {
                    format!("Lobby denied: {reason}")
                });
                join_status.set_visible(true);
                stack.set_visible_child_name("join");
            }
            MeetingState::Left => {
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
                    set_header_status(
                        &status_pill,
                        &status_dot,
                        &status_badge,
                        StatusKind::Off,
                        "Ready",
                        "Not connected to a meeting",
                    );
                    stack.set_visible_child_name("join");
                } else if was_in_flight
                    || matches!(status_badge.text().as_str(), "Resolving..." | "Joining...")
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
            MeetingState::Disconnected => {
                ctx.teardown_media();
                ctx.cleanup_session_on_exit(true, true);
                *latest_presentation.borrow_mut() = None;
                set_header_status(
                    &status_pill,
                    &status_dot,
                    &status_badge,
                    StatusKind::Off,
                    "Disconnected",
                    "Connection lost",
                );
                join_status.set_text("Connection lost — click Join Now to reconnect.");
                join_status.set_visible(true);
                stack.set_visible_child_name("join");
            }
        },
        MeetingEvent::ParticipantJoined(p) => {
            if let Some(msi) = p.video_msi {
                let msis = Arc::clone(&msis_for_media);
                let name = p.display_name.clone();
                rt_for_media.spawn(async move {
                    msis.lock().await.insert(msi, name);
                });
            }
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
            let added_roster = if !p.display_name.eq_ignore_ascii_case(&local_name) {
                let mut m = media.borrow_mut();
                if !m.roster_participants.iter().any(|(id, _)| id == &p.id) {
                    m.roster_participants
                        .push((p.id.clone(), p.display_name.clone()));
                    true
                } else {
                    false
                }
            } else {
                false
            };
            let mut has_row = false;
            let mut child_chk = participants_list.first_child();
            while let Some(w) = child_chk {
                if w.widget_name() == p.id {
                    has_row = true;
                    break;
                }
                child_chk = w.next_sibling();
            }
            if !has_row {
                let row_inner = make_participant_row(&p.display_name, &format!("{:?}", p.role));
                let list_row = gtk4::ListBoxRow::builder()
                    .name(&p.id)
                    .child(&row_inner)
                    .build();
                participants_list.append(&list_row);
            }
            if added_roster {
                let now_hhmm = chrono::Local::now().format("%H:%M").to_string();
                append_chat_row_capped(
                    &chat_list,
                    &make_system_divider(&format!("{} joined", p.display_name), &now_hhmm),
                    MAX_CHAT_ROWS,
                );
                let (count, unread) = {
                    let m = media.borrow();
                    (m.roster_participants.len(), m.unread_chat_count)
                };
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
        MeetingEvent::ParticipantUpdated(p) => {
            let status_lbl = if p.audio_muted {
                format!("{:?} · Muted", p.role)
            } else {
                format!("{:?}", p.role)
            };
            let mut child = participants_list.first_child();
            while let Some(w) = child {
                let next = w.next_sibling();
                if w.widget_name() == p.id.as_str() {
                    if let Ok(lbr) = w.clone().downcast::<gtk4::ListBoxRow>() {
                        lbr.set_child(Some(&make_participant_row(&p.display_name, &status_lbl)));
                    }
                    break;
                }
                child = next;
            }
            if p.audio_muted {
                let cleared = {
                    let mut m = media.borrow_mut();
                    if m.active_speaker_name.as_deref() == Some(p.display_name.as_str()) {
                        m.active_speaker_name = None;
                        true
                    } else {
                        false
                    }
                };
                if cleared {
                    rebuild_stage(
                        &stage_container,
                        &video_picture,
                        &local_preview_for_loop,
                        &media,
                        &layout_btn_for_loop,
                    );
                }
            }
        }
        MeetingEvent::ParticipantLeft { participant_id } => {
            let mut child = participants_list.first_child();
            while let Some(w) = child {
                let next = w.next_sibling();
                if w.widget_name() == participant_id {
                    participants_list.remove(&w);
                    break;
                }
                child = next;
            }
            let left_name = {
                let mut m = media.borrow_mut();
                let name = m
                    .roster_participants
                    .iter()
                    .find(|(id, _)| id == &participant_id)
                    .map(|(_, n)| n.clone());
                m.roster_participants
                    .retain(|(id, _)| id != &participant_id);
                if let Some(ref n) = name {
                    if m.active_speaker_name
                        .as_deref()
                        .is_some_and(|s| s.eq_ignore_ascii_case(n))
                    {
                        m.active_speaker_name = None;
                    }
                    let removed_ssrcs: Vec<u32> = m
                        .remote_tiles
                        .iter()
                        .filter(|t| t.label == *n)
                        .map(|t| t.ssrc)
                        .collect();
                    m.remote_tiles.retain(|t| t.label != *n);
                    for ssrc in removed_ssrcs {
                        m.pinned_ssrcs.retain(|&s| s != ssrc);
                    }
                }
                name
            };
            if let Some(name) = left_name {
                let now_hhmm = chrono::Local::now().format("%H:%M").to_string();
                append_chat_row_capped(
                    &chat_list,
                    &make_system_divider(&format!("{name} left"), &now_hhmm),
                    MAX_CHAT_ROWS,
                );
                let (count, unread) = {
                    let m = media.borrow();
                    (m.roster_participants.len(), m.unread_chat_count)
                };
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
        MeetingEvent::ParticipantVideoChanged {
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
                // Skip our own local video MSI so we don't subscribe to ourselves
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
                    rebuild_stage(
                        &stage_container,
                        &video_picture,
                        &local_preview_for_loop,
                        &media,
                        &layout_btn_for_loop,
                    );
                }
                let msis = Arc::clone(&msis_for_media);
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
        MeetingEvent::TypingStatus {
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
            if !participant_name.eq_ignore_ascii_case(&local_name) {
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
        MeetingEvent::ChatReceived(chat) => {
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
            let is_self = chat.is_self || chat.sender_name.eq_ignore_ascii_case(&local_name);
            if !is_self {
                let mut m = media.borrow_mut();
                if m.typing_users.remove(&chat.sender_name).is_some() {
                    update_typing_label(&typing_label_for_loop, &m.typing_users);
                }
            }
            let time_str = chat.timestamp.format("%H:%M").to_string();
            let row = make_chat_bubble(&chat.sender_name, &chat.text, &time_str, is_self);
            append_chat_row_capped(&chat_list, &row, MAX_CHAT_ROWS);
            let sc = chat_scroll_for_loop.clone();
            glib::idle_add_local_once(move || {
                let vadj = sc.vadjustment();
                vadj.set_value((vadj.upper() - vadj.page_size()).max(0.0));
            });
            if !is_self {
                let sidebar_open = sidebar_for_loop.is_visible();
                let on_chat_tab =
                    sidebar_stack_for_loop.visible_child_name().as_deref() == Some("chat");
                if !sidebar_open || !on_chat_tab {
                    let (count, unread) = {
                        let mut m = media.borrow_mut();
                        m.unread_chat_count += 1;
                        if let Some(ref pw) = m.presenter_window {
                            pw.sync_control_states(&m);
                        }
                        (m.roster_participants.len(), m.unread_chat_count)
                    };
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
        MeetingEvent::AudioVideoNegotiated { sdp_answer } => {
            if media.borrow().srtp_audio.is_some() {
                info!("Ignoring mid-call renegotiation SDP answer (active SRTP bridges preserved)");
                return;
            }
            let nice_slot = Arc::clone(&nice_for_media);
            let tx = tx_for_media.clone();
            let fallback_port = media.borrow().local_audio_port;
            let local_vkey_raw = media.borrow().local_video_srtp_key.raw;
            let msis_for_av = Arc::clone(&msis_for_media);
            let slot_labels_for_av = Arc::clone(&slot_labels_for_media);
            let vsr_slot = Arc::clone(&vsr_task_for_media);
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
        MeetingEvent::ScreenShareStarted { presenter_name, .. } => {
            let now_hhmm = chrono::Local::now().format("%H:%M").to_string();
            append_chat_row_capped(
                &chat_list,
                &make_system_divider(&format!("{presenter_name} started sharing"), &now_hhmm),
                MAX_CHAT_ROWS,
            );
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
            } else {
                info!(%presenter_name, "Remote screen share started — ensuring applicationSharing viewer session");
            }
            let c = Arc::clone(&client_for_media);
            let offer_slot = Arc::clone(&as_offer_for_media);
            rt_for_media.spawn(async move {
                if remote_takeover {
                    *offer_slot.lock().await = None;
                }
                if offer_slot.lock().await.is_none()
                    && let Ok(o) = c.lock().await.start_application_sharing().await
                {
                    info!("GTK4 sent addApplicationSharing viewer offer on ScreenShareStarted");
                    *offer_slot.lock().await = Some(o);
                }
            });
        }
        MeetingEvent::ScreenShareStopped { .. } => {
            let now_hhmm = chrono::Local::now().format("%H:%M").to_string();
            chat_list.append(&make_system_divider("Screen sharing stopped", &now_hhmm));
            let _ = tx_for_media.try_send(UiMsg::RdpScreenStopped);
        }
        MeetingEvent::ApplicationSharingNegotiated { sdp_answer } => {
            if media.borrow().rdp_task.is_some() {
                info!("Ignoring duplicate/renegotiation ApplicationSharing SDP answer");
                return;
            }
            let offer_slot = Arc::clone(&as_offer_for_media);
            let rx_slot = Arc::clone(&sharer_rx_for_media);
            let c = Arc::clone(&client_for_media);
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
                // Latest-only coalescing slot so stale 8.3 MB RDP frames are dropped
                // immediately instead of queuing unboundedly in `ui_tx`.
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
                    run_appsharing_session(c, offer, &sdp_answer, sharer_src, Some(viewer_tx)).await
                {
                    error!(error = %e, "ApplicationSharing session failed");
                }
                fwd.abort();
                let _ = tx.send(UiMsg::RdpScreenStopped).await;
            });
            media.borrow_mut().rdp_task = Some(handle);
        }
        MeetingEvent::Error(err) => {
            error!(%err, "Meeting protocol error");
            if stack.visible_child_name().as_deref() != Some("join") {
                media.borrow_mut().is_reconnecting = true;
                set_header_status(
                    &status_pill,
                    &status_dot,
                    &status_badge,
                    StatusKind::Waiting,
                    "Reconnecting…",
                    &err,
                );
            }
        }
        _ => {}
    }
}
