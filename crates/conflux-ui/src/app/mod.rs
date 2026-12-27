mod breakouts;
mod conference_events;
mod context;
mod layout_shortcuts;
mod media_bridge;
mod meeting_controls;
mod polling;
mod prejoin_wiring;
mod session_actions;
mod settings_wiring;
mod vbss;

use crate::chat::{MAX_CHAT_ROWS, append_chat_row_capped, make_system_divider};
use crate::config::UserSettings;
use crate::i18n::tr;
use crate::meeting_view::MeetingView;
use crate::prejoin_view::{
    LobbyView, PassphraseMode, PreJoinView, SaveRoomDialog, detect_url_passphrase_mode,
    error_requests_passcode,
};
use crate::session_machine::{SessionInput, SessionMachine};
use crate::settings_dialog::SettingsDialog;
use crate::snapshots::spawn_snapshot_capture;
use crate::state::{LayoutMode, MediaState, UiMsg};
use crate::theme::{
    AppearanceMode, DockStyle, StatusKind, apply_appearance, load_app_css, set_dock_btn_state,
    set_header_status,
};
use conflux_media::{new_shared_audio_processing, new_shared_background_effect};
use conflux_sfb::SrtpKeyMaterial;
use context::{AppContext, HeaderWidgets};
use gtk4::glib;
use gtk4::prelude::*;
use gtk4::{Application, ApplicationWindow, HeaderBar, Stack, StackTransitionType};
use std::cell::{Cell, RefCell};
use std::collections::HashMap;
use std::rc::Rc;
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use tokio::sync::Mutex;

#[allow(clippy::too_many_arguments)]
pub fn build_ui(
    app: &Application,
    rt: Arc<tokio::runtime::Runtime>,
    initial_url: Option<String>,
    self_test: bool,
    media_e2e_test: bool,
    bbb_e2e_test: bool,
    ux_regression_test: bool,
    snapshot_dir: Option<std::path::PathBuf>,
) {
    load_app_css();
    let persist_settings = !self_test
        && !media_e2e_test
        && !bbb_e2e_test
        && !ux_regression_test
        && snapshot_dir.is_none();
    let loaded_settings = if persist_settings {
        UserSettings::load()
    } else {
        UserSettings::default()
    };
    crate::i18n::init_from_setting(&loaded_settings.language);
    conflux_media::set_hw_accel_enabled(loaded_settings.hardware_acceleration);
    conflux_media::set_camera_resolution_preset(conflux_media::CameraResolutionPreset::from_key(
        &loaded_settings.camera_resolution,
    ));

    let window = ApplicationWindow::builder()
        .application(app)
        .title(tr("app.title"))
        .default_width(1180)
        .default_height(740)
        .build();

    let header_bar = HeaderBar::new();
    header_bar.add_css_class("compact-header");

    // GNOME Settings-style Preferences Dialog (sidebar navigation with 7 categorized pages)
    let settings = SettingsDialog::new(&window, &loaded_settings);
    let initial_appearance = AppearanceMode::from_key(&loaded_settings.appearance);
    let header = HeaderWidgets::new(&header_bar, &loaded_settings, &settings.window);
    window.set_titlebar(Some(&header_bar));

    let stack = Stack::builder()
        .transition_type(StackTransitionType::Crossfade)
        .hhomogeneous(false)
        .vhomogeneous(false)
        .build();
    window.set_child(Some(&stack));

    // Only show View layout switcher & protocol badge when in an active meeting, and clear default button focus ring
    {
        let layout_btn_vis = header.layout_btn.clone();
        let protocol_badge_vis = header.protocol_badge.clone();
        let e2ee_badge_vis = header.e2ee_badge.clone();
        let window_focus = window.downgrade();
        stack.connect_visible_child_name_notify(move |s| {
            let in_meeting = s.visible_child_name().as_deref() == Some("meeting");
            layout_btn_vis.set_visible(in_meeting);
            if !in_meeting {
                protocol_badge_vis.set_visible(false);
                e2ee_badge_vis.set_visible(false);
            } else if !protocol_badge_vis.text().is_empty() {
                protocol_badge_vis.set_visible(true);
            }
            if in_meeting && let Some(win) = window_focus.upgrade() {
                GtkWindowExt::set_focus(&win, None::<&gtk4::Widget>);
            }
        });
    }

    // --- 1. Join Screen ("Green Room" two-column layout inside ScrolledWindow for narrow/laptop viewports) ---
    let prejoin = PreJoinView::new(&loaded_settings, initial_url);
    let prejoin_scroll = gtk4::ScrolledWindow::builder()
        .hscrollbar_policy(gtk4::PolicyType::Automatic)
        .vscrollbar_policy(gtk4::PolicyType::Automatic)
        .hexpand(true)
        .vexpand(true)
        .child(&prejoin.root)
        .build();
    stack.add_named(&prejoin_scroll, Some("join"));
    let active_passphrase_mode = Rc::new(Cell::new(detect_url_passphrase_mode(
        &prejoin.url_entry.text(),
    )));
    let save_room = SaveRoomDialog::new(&window);

    // Apply initial Appearance mode (default Auto: OS theme on Pre-Join/Settings + Dark call shell in Meeting)
    let active_appearance = Rc::new(RefCell::new(initial_appearance));
    {
        let main_w: gtk4::Window = window.clone().upcast();
        apply_appearance(
            initial_appearance,
            false,
            &[&main_w, &settings.window, &save_room.window],
        );
    }

    // --- 2. Lobby Screen ---
    let lobby = LobbyView::new();
    stack.add_named(&lobby.root, Some("lobby"));

    // --- 3. Active Meeting Screen ---
    let meeting = MeetingView::new(&header.hide_self_check, &header.fullscreen_check, &stack);
    stack.add_named(&meeting.root, Some("meeting"));
    stack.set_visible_child_name("join");
    header_bar.pack_end(&meeting.breakout_active_label);

    let initial_layout = LayoutMode::from_key(&loaded_settings.default_layout);
    match initial_layout {
        LayoutMode::Gallery => header.gallery_mode_btn.set_active(true),
        LayoutMode::Speaker => header.speaker_mode_btn.set_active(true),
        LayoutMode::TopStrip => header.top_strip_btn.set_active(true),
        LayoutMode::SideBySide => header.side_by_side_btn.set_active(true),
        LayoutMode::Focus => header.focus_mode_btn.set_active(true),
    }
    header
        .hide_self_check
        .set_active(loaded_settings.hide_self_view);
    header
        .hide_non_video_check
        .set_active(loaded_settings.hide_non_video);
    header
        .hide_whiteboard_check
        .set_active(loaded_settings.hide_whiteboard);

    let initial_selected_mic = settings.initial_selected_mic.clone();
    let initial_selected_speaker = settings.initial_selected_speaker.clone();
    let initial_selected_camera = settings.initial_selected_camera.clone();
    let initial_bg_effect = settings.initial_bg_effect.clone();
    let initial_audio_dsp = settings.initial_audio_dsp.clone();

    let media = Rc::new(RefCell::new(MediaState {
        audio: None,
        srtp_audio: None,
        srtp_video_rx: None,
        remote_tiles: Vec::new(),
        roster_participants: Vec::new(),
        participant_meta: HashMap::new(),
        self_participant_id: None,
        local_display_name: loaded_settings.display_name.clone(),
        has_unread_poll: false,
        webrtc_mic_wanted_muted: loaded_settings.join_muted,
        layout_mode: initial_layout,
        pinned_ssrcs: Vec::new(),
        hide_self_view: loaded_settings.hide_self_view,
        hide_non_video: loaded_settings.hide_non_video,
        hide_whiteboard: loaded_settings.hide_whiteboard,
        screen_popped_out: false,
        popout_window: None,
        presenter_window: None,
        srtp_video_tx: None,
        srtp_video_quality: None,
        video_tx_port: None,
        video_payload_type: 96,
        local_audio_ssrc: None,
        local_video_ssrc: None,
        sdp_version: 0,
        av_started: false,
        app_sharing_started: false,
        rdp_active: false,
        rdp_task: None,
        vbss_video_tx: None,
        vbss_video_rx: None,
        vbss_vsr_task: None,
        vbss_slot: Arc::new(Mutex::new(None)),
        local_audio_port: 54300,
        local_srtp_key: SrtpKeyMaterial::generate(),
        local_video_srtp_key: SrtpKeyMaterial::generate(),
        video: None,
        screencast: None,
        screen_capture: None,
        fake_screen_sharing: false,
        selected_mic: initial_selected_mic,
        selected_speaker: initial_selected_speaker,
        selected_camera: initial_selected_camera,
        audio_endpoint: None,
        prejoin_join_muted: loaded_settings.join_muted,
        prejoin_cam_wanted: false,
        unread_chat_count: 0,
        active_speaker_name: None,
        recent_speakers: std::collections::VecDeque::new(),
        main_window_hidden_for_share: false,
        main_window_hold_guard: None,
        connected_since: None,
        prejoin_video: None,
        mic_monitor: None,
        screen_zoom: 1.0,
        rdp_resolution: None,
        ptt_active: false,
        typing_users: HashMap::new(),
        raised_hands: std::collections::HashSet::new(),
        last_typing_sent: None,
        last_media_detail: "Not connected".into(),
        background_effect: new_shared_background_effect(initial_bg_effect),
        audio_dsp: new_shared_audio_processing(initial_audio_dsp),
        webrtc_echo_probe: None,
        settings: loaded_settings,
        persist_settings,
        webrtc_outbound_tx: None,
        webrtc_cmd_tx: None,
        webrtc_keyframe_flag: None,
        webrtc_screen_keyframe_flag: None,
        webrtc_quality: None,
        webrtc_screen_quality: None,
        webrtc_sfu_subscribed_mask: None,
        webrtc_e2ee: None,
        notification_test_log: Vec::new(),
        webrtc_mic: None,
        webrtc_video_tx: None,
        webrtc_screen_tx: None,
        webrtc_screen_audio_mode: conflux_core::ScreenAudioMode::DedicatedTrack,
        webrtc_screen_audio_tx: None,
        screen_audio_capture: None,
        screen_audio_active: false,
        webrtc_video_codec: conflux_media::VideoCodec::Vp8,
        webrtc_simulcast_rids: Vec::new(),
        last_viewport_reports: HashMap::new(),
        webrtc_audio_rx_packets: Arc::new(AtomicU64::new(0)),
        webrtc_speaker_muted: Arc::new(AtomicBool::new(false)),
        webrtc_speaker_dev_tx: None,
        webrtc_rx_task: None,
        settings_test_video: None,
        is_reconnecting: false,
        last_disconnect_error: None,
        e2ee_mismatch_warned: false,
        webrtc_speakers_task: None,
        webrtc_media_started: false,
        webrtc_media_pending: false,
        stage_is_whiteboard: false,
        breakout_timers: Vec::new(),
        breakout_active_name: None,
        breakout_active_deadline: None,
        inhibit_cookie: None,
        inhibit_active: false,
    }));

    {
        let main_w: gtk4::Window = window.clone().upcast();
        let sw_t = settings.window.clone();
        let dlg_t = save_room.window.clone();
        let app_mode = Rc::clone(&active_appearance);
        let media_app_vis = Rc::downgrade(&media);
        stack.connect_visible_child_name_notify(move |s| {
            let in_meeting = s.visible_child_name().as_deref() == Some("meeting");
            let mut extra: Vec<gtk4::Window> = Vec::new();
            if let Some(m_rc) = media_app_vis.upgrade() {
                let m = m_rc.borrow();
                if let Some(ref w) = m.popout_window {
                    extra.push(w.clone());
                }
                if let Some(ref pw) = m.presenter_window {
                    extra.push(pw.window().clone());
                }
            }
            let mut wins: Vec<&gtk4::Window> = vec![&main_w, &sw_t, &dlg_t];
            wins.extend(extra.iter());
            apply_appearance(*app_mode.borrow(), in_meeting, &wins);
        });
    }

    {
        let e2ee_badge_vis = header.e2ee_badge.clone();
        let controls_wrap_vis = meeting.controls_wrap.clone();
        let breakout_lbl_vis = meeting.breakout_active_label.clone();
        let media_e2ee_vis = Rc::downgrade(&media);
        stack.connect_visible_child_name_notify(move |s| {
            let in_meeting = s.visible_child_name().as_deref() == Some("meeting");
            if in_meeting {
                controls_wrap_vis.set_visible(true);
            } else {
                breakout_lbl_vis.set_visible(false);
            }
            let e2ee_active = in_meeting
                && media_e2ee_vis.upgrade().is_some_and(|m| {
                    m.borrow()
                        .webrtc_e2ee
                        .as_ref()
                        .is_some_and(|c| c.is_enabled())
                });
            e2ee_badge_vis.set_visible(e2ee_active);
        });
    }

    let (ui_tx, ui_rx) = async_channel::bounded::<UiMsg>(512);

    let ctx = Rc::new(AppContext {
        app: app.clone(),
        window: window.clone(),
        stack,
        rt,
        ui_tx,
        media,
        header,
        settings,
        prejoin,
        save_room,
        lobby,
        meeting,
        active_appearance,
        active_passphrase_mode,
        join_in_flight: Rc::new(Cell::new(false)),
        editing_room_id: Rc::new(RefCell::new(None)),
        capturing_shortcut: Rc::new(RefCell::new(None)),
        rebuild_rooms_fn: RefCell::new(None),
        sfb_client: Arc::new(std::sync::Mutex::new(None)),
        active_backend: Arc::new(Mutex::new(None)),
        parked_main_backend: Arc::new(Mutex::new(None)),
        in_breakout_mode: Arc::new(AtomicBool::new(false)),
        main_event_task: Arc::new(Mutex::new(None)),
        breakout_event_task: Arc::new(Mutex::new(None)),
        raised_state: Rc::new(RefCell::new(false)),
        programmatic_layout: Rc::new(Cell::new(false)),
        active_breakouts: Arc::new(Mutex::new(None)),
        active_polls: Arc::new(Mutex::new(None)),
        current_poll_id: Rc::new(RefCell::new(None)),
        chat_recipients: Rc::new(RefCell::new(vec![(None, tr("chat.everyone"))])),
        can_moderate: Rc::new(Cell::new(false)),
        can_assign_presenter: Rc::new(Cell::new(false)),
        can_whiteboard_draw: Rc::new(Cell::new(false)),
        active_slide_for_draw: Rc::new(RefCell::new(None)),
        wb_color_idx: Rc::new(Cell::new(0)),
        reaction_toast_gen: Rc::new(Cell::new(0)),
        probe_gen: Arc::new(AtomicU64::new(0)),
        nice_ice: Arc::new(Mutex::new(None)),
        app_sharing_offer: Arc::new(Mutex::new(None)),
        sharer_frame_rx: Arc::new(Mutex::new(None)),
        active_video_msis: Arc::new(Mutex::new(HashMap::new())),
        slot_labels: Arc::new(Mutex::new(HashMap::new())),
        vsr_task: Arc::new(Mutex::new(None)),
        av_neg_task: Arc::new(std::sync::Mutex::new(None)),
        as_init_task: Arc::new(std::sync::Mutex::new(None)),
        pending_leave_task: Arc::new(std::sync::Mutex::new(None)),
        webrtc_start_task: Arc::new(std::sync::Mutex::new(None)),
        webrtc_start_gen: Arc::new(AtomicU64::new(0)),
        session_gen: Arc::new(AtomicU64::new(0)),
        breakout_gen: Arc::new(AtomicU64::new(0)),
        session_sm: RefCell::new(SessionMachine::new()),
        latest_presentation: Rc::new(RefCell::new(None)),
        presentation_render_pending: Rc::new(Cell::new(false)),
        auto_prejoin_mic: snapshot_dir.is_none(),
    });

    // Wire all UI sub-modules
    settings_wiring::wire_settings(&ctx);
    polling::spawn_polling_timers(&ctx, snapshot_dir.is_some());
    prejoin_wiring::wire_prejoin(&ctx);
    layout_shortcuts::wire_layout_and_shortcuts(&ctx);
    meeting_controls::wire_meeting_controls(&ctx);
    session_actions::wire_session_actions(&ctx);

    // Keep the Pre-Join microphone level bar always live on the Join screen (skipped during
    // deterministic headless snapshot captures).
    if snapshot_dir.is_none() {
        ctx.ensure_prejoin_mic_monitor();
        let ctx_mic = Rc::downgrade(&ctx);
        ctx.stack.connect_visible_child_name_notify(move |s| {
            if s.visible_child_name().as_deref() == Some("join")
                && let Some(c) = ctx_mic.upgrade()
            {
                c.ensure_prejoin_mic_monitor();
            }
        });
    }

    // Main GTK event loop dispatcher
    {
        let ctx = Rc::clone(&ctx);
        glib::spawn_future_local(async move {
            while let Ok(raw_msg) = ui_rx.recv().await {
                let msg = match raw_msg {
                    UiMsg::SessionScoped { session_gen, msg } => {
                        if session_gen != ctx.session_gen.load(Ordering::SeqCst) {
                            continue;
                        }
                        *msg
                    }
                    other => other,
                };
                match msg {
                    UiMsg::SessionScoped { .. } => {}
                    UiMsg::Quit => {
                        ctx.teardown_media();
                        if let Some(pw) = ctx.media.borrow_mut().presenter_window.take() {
                            pw.destroy();
                        }
                        ctx.settings.window.set_hide_on_close(false);
                        ctx.settings.window.destroy();
                        ctx.save_room.window.set_hide_on_close(false);
                        ctx.save_room.window.destroy();
                        ctx.window.close();
                        ctx.app.quit();
                        break;
                    }
                    UiMsg::CapabilitiesUpdated(caps) => {
                        ctx.apply_capabilities(&caps, true);
                    }
                    UiMsg::ProtocolBadge(text) => {
                        ctx.header.protocol_badge.set_text(&text);
                        if ctx.stack.visible_child_name().as_deref() == Some("meeting") {
                            ctx.header.protocol_badge.set_visible(!text.is_empty());
                        }
                    }
                    UiMsg::Conference(ev) => {
                        conference_events::handle_conference_event(&ctx, ev);
                    }
                    UiMsg::ProbeResult { probe_gen, result } => {
                        if probe_gen == ctx.probe_gen.load(Ordering::SeqCst)
                            && !ctx.join_in_flight.get()
                            && ctx.stack.visible_child_name().as_deref() == Some("join")
                        {
                            match result {
                                Ok(summary) => {
                                    crate::prejoin_view::set_join_status_info(
                                        &ctx.prejoin.join_status,
                                        &summary,
                                    );
                                }
                                Err(err) => {
                                    crate::prejoin_view::set_join_status_error(
                                        &ctx.prejoin.join_status,
                                        &format!("Probe failed: {err}"),
                                    );
                                }
                            }
                        }
                    }
                    UiMsg::JoinError(err) => {
                        let cur_gen = ctx.session_gen.load(Ordering::SeqCst);
                        let _ = ctx.drive_session(SessionInput::JoinFailed {
                            session_gen: cur_gen,
                        });
                        let already_tried_passcode = ctx.active_passphrase_mode.get()
                            == PassphraseMode::Passcode
                            && !ctx.prejoin.e2ee_entry.text().trim().is_empty();
                        ctx.teardown_media();
                        ctx.cleanup_session_on_exit(true, false);
                        *ctx.latest_presentation.borrow_mut() = None;
                        ctx.stack.set_visible_child_name("join");
                        ctx.ensure_prejoin_mic_monitor();
                        ctx.header.layout_btn.set_visible(false);
                        ctx.header.protocol_badge.set_visible(false);
                        ctx.header.protocol_badge.set_text("");
                        set_header_status(
                            &ctx.header.status_pill,
                            &ctx.header.status_dot,
                            &ctx.header.status_badge,
                            StatusKind::Off,
                            "Error",
                            &err,
                        );
                        if error_requests_passcode(&err) {
                            ctx.active_passphrase_mode.set(PassphraseMode::Passcode);
                            ctx.prejoin
                                .passphrase_label
                                .set_text(&tr("prejoin.passcode_required"));
                            ctx.prejoin
                                .e2ee_entry
                                .set_placeholder_text(Some(&tr("prejoin.passcode_placeholder")));
                            ctx.prejoin.e2ee_active_hint.set_visible(false);
                            ctx.prejoin.passphrase_box.set_visible(true);
                            if already_tried_passcode {
                                ctx.prejoin.e2ee_entry.set_text("");
                                crate::prejoin_view::set_join_status_error(
                                    &ctx.prejoin.join_status,
                                    "Incorrect passcode — please try again.",
                                );
                            } else {
                                crate::prejoin_view::set_join_status_info(
                                    &ctx.prejoin.join_status,
                                    &tr("prejoin.passcode_detected_hint"),
                                );
                            }
                            ctx.prejoin.e2ee_entry.grab_focus();
                        } else {
                            crate::prejoin_view::set_join_status_error(
                                &ctx.prejoin.join_status,
                                &format!("Join failed: {err}"),
                            );
                        }
                    }
                    UiMsg::MediaStatus(text) => {
                        if ctx.stack.visible_child_name().as_deref() != Some("meeting") {
                            continue;
                        }
                        ctx.media.borrow_mut().last_media_detail = text.clone();
                        ctx.header.status_pill.set_tooltip_text(Some(&text));
                    }
                    UiMsg::SwitchToBreakoutRoom {
                        room_name,
                        join_url,
                    } => {
                        breakouts::handle_switch_to_breakout_room(&ctx, room_name, join_url);
                    }
                    UiMsg::ReturnToMainRoom => {
                        breakouts::handle_return_to_main_room(&ctx);
                    }
                    UiMsg::ScreenCastEndedExternally => {
                        if ctx.stack.visible_child_name().as_deref() == Some("meeting") {
                            let _ = ctx.stop_local_screen_share();
                        }
                    }
                    m @ (UiMsg::GalleryStreamAdded(_)
                    | UiMsg::GalleryStreamLabeledAdded { .. }
                    | UiMsg::GalleryStreamRemoved(_)
                    | UiMsg::WebRtcMediaReady { .. }
                    | UiMsg::WebRtcMediaFailed { .. }
                    | UiMsg::WebRtcSimulcastChanged(_)
                    | UiMsg::WebRtcVideoCodecChanged(_)
                    | UiMsg::WebRtcSpeakers(_)
                    | UiMsg::RdpScreenFrameReady { .. }
                    | UiMsg::VbssMediaReady { .. }
                    | UiMsg::RdpScreenStopped
                    | UiMsg::SrtpAudioReady { .. }
                    | UiMsg::SrtpVideoReady { .. }
                    | UiMsg::ScreenCastReady(_)) => {
                        media_bridge::handle_media_msg(&ctx, m);
                    }
                    UiMsg::ChatSendFailed { text, error } => {
                        if ctx.stack.visible_child_name().as_deref() != Some("meeting") {
                            continue;
                        }
                        let current = ctx
                            .meeting
                            .chat_buffer
                            .text(
                                &ctx.meeting.chat_buffer.start_iter(),
                                &ctx.meeting.chat_buffer.end_iter(),
                                false,
                            )
                            .to_string();
                        if current.trim().is_empty() {
                            ctx.meeting.chat_buffer.set_text(&text);
                        }
                        let now_hhmm = chrono::Local::now().format("%H:%M").to_string();
                        append_chat_row_capped(
                            &ctx.meeting.chat_list,
                            &make_system_divider(
                                &format!("Message failed to send: {error}"),
                                &now_hhmm,
                            ),
                            MAX_CHAT_ROWS,
                        );
                        let scroll_c = ctx.meeting.chat_scroll.clone();
                        glib::idle_add_local_once(move || {
                            let adj = scroll_c.vadjustment();
                            adj.set_value(adj.upper() - adj.page_size());
                        });
                    }
                    UiMsg::RaiseHandFailed { reverted_to, error } => {
                        if ctx.stack.visible_child_name().as_deref() != Some("meeting") {
                            continue;
                        }
                        *ctx.raised_state.borrow_mut() = reverted_to;
                        ctx.meeting
                            .local_preview_hand_badge
                            .set_visible(reverted_to);
                        if reverted_to {
                            set_dock_btn_state(
                                &ctx.meeting.raise_hand_btn,
                                "conflux-hand-symbolic",
                                &tr("dock.lower_hand"),
                                DockStyle::Active,
                            );
                        } else {
                            set_dock_btn_state(
                                &ctx.meeting.raise_hand_btn,
                                "conflux-hand-symbolic",
                                &tr("dock.raise_hand"),
                                DockStyle::Normal,
                            );
                        }
                        ctx.show_toast(&format!("Raise hand failed: {error}"), 4);
                    }
                    UiMsg::ActionErrorToast(msg) => {
                        if ctx.stack.visible_child_name().as_deref() != Some("meeting") {
                            continue;
                        }
                        ctx.show_toast(&msg, 4);
                    }
                    UiMsg::BreakoutBroadcastFailed { text, error } => {
                        if ctx.stack.visible_child_name().as_deref() != Some("meeting") {
                            continue;
                        }
                        if ctx
                            .meeting
                            .breakout_broadcast_entry
                            .text()
                            .trim()
                            .is_empty()
                        {
                            ctx.meeting.breakout_broadcast_entry.set_text(&text);
                        }
                        ctx.show_toast(&format!("Broadcast failed: {error}"), 4);
                    }
                    UiMsg::PollCreateFailed { question, error } => {
                        if ctx.stack.visible_child_name().as_deref() != Some("meeting") {
                            continue;
                        }
                        if ctx.meeting.poll_question_entry.text().trim().is_empty() {
                            ctx.meeting.poll_question_entry.set_text(&question);
                        }
                        ctx.show_toast(&format!("Failed to start poll: {error}"), 4);
                    }
                }
            }
        });
    }

    window.present();

    if self_test || media_e2e_test || bbb_e2e_test || ux_regression_test {
        let harness_handles = ctx.to_test_harness_handles();
        if self_test {
            crate::test_harness::spawn_self_test(harness_handles.clone());
        }
        if media_e2e_test {
            crate::test_harness::spawn_media_e2e_test(harness_handles.clone());
        }
        if bbb_e2e_test {
            crate::test_harness::spawn_bbb_e2e_test(harness_handles.clone());
        }
        if ux_regression_test {
            crate::test_harness::spawn_ux_regression_test(harness_handles);
        }
    }

    if let Some(dir) = snapshot_dir {
        spawn_snapshot_capture(ctx.to_snapshot_widgets(), dir);
    }
}
