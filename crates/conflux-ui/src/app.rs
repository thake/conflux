use crate::chat::{
    MAX_CHAT_ROWS, append_chat_row_capped, make_chat_bubble, make_participant_row,
    make_system_divider, sync_drawer_ui, update_typing_label,
};
use crate::config::{
    NotificationSettings, ShortcutSettings, UserSettings, extract_host_key, parse_tags,
    redact_url_secrets, suggest_room_name,
};
use crate::i18n::{Language, tr};
use crate::meeting_view::MeetingView;
use crate::prejoin_view::{
    LobbyView, PassphraseMode, PreJoinView, RoomListAction, SaveRoomDialog, append_passcode_to_url,
    detect_url_passphrase_mode, error_requests_passcode, extract_url_e2ee_secret,
    normalize_meeting_url, refresh_recent_meetings_popover, refresh_rooms_list,
};
use crate::presentation::{clear_slide_pixbuf_cache, render_presentation_slide_texture};
use crate::settings_dialog::SettingsDialog;
use crate::shortcuts::{
    ShortcutAction, assign_binding_resolving_conflicts, format_binding, matches_binding,
    matches_key_only,
};
use crate::snapshot_demo::capture_window_snapshot;
use crate::snapshots::{SnapshotWidgets, spawn_snapshot_capture};
use crate::stage::{rebuild_stage, sync_popout_window};
use crate::state::{
    BreakoutTimerEntry, LayoutMode, MediaState, RemoteTileData, UiMsg, format_breakout_countdown,
    hot_switch_audio_devices, hot_switch_audio_devices_selective, hot_switch_camera_device,
};
use crate::theme::{
    AppearanceMode, DockStyle, StatusKind, apply_appearance, load_app_css, set_dock_btn_state,
    set_header_status, set_self_pip_speaking,
};
use crate::ui_helpers::{
    ChatRecipientList, DEPARTED_RECIPIENT_SENTINEL, attach_moderator_menu, dispatch_notification,
    format_compact_protocol_badge, format_participant_status_label, sync_chat_recipient_dropdown,
};
use conflux_core::{
    BreakoutController, ConferenceEvent, ConferenceState, CreateBreakoutRoomsRequest,
    MeetingBackend, PollController, SharerFrameSource, activate_av_bridges, default_registry,
    renegotiate_av_video, run_appsharing_session, start_av_negotiation,
};
use conflux_media::{
    AudioPipeline, BackgroundEffect, BackgroundPreset, MicLevelMonitor, MultiStreamVideoReceiver,
    NoiseSuppressionMode, NotificationSound, RdpFrame, RemoteVideoStream, ScreenCaptureSource,
    SrtpAudioTransport, SrtpEndpointConfig, SrtpVideoSender, VideoPipeline, VideoQualityTier,
    VideoSource, WebRtcAudioPlayer, WebRtcMicSender, WebRtcVideoDecoderTile, WebRtcVideoSender,
    new_shared_audio_processing, new_shared_background_effect, play_sound_cue, play_test_chime,
    request_wayland_screencast,
};
use conflux_sfb::{
    AppSharingOffer, AppSharingRole, MeetingClient, MeetingEvent, MeetingState, NiceIceSession,
    SrtpKeyMaterial,
};
use gtk4::gdk;
use gtk4::gio;
use gtk4::glib;
use gtk4::prelude::*;
use gtk4::{
    Application, ApplicationWindow, Box as GtkBox, Button, CheckButton, Entry, EventControllerKey,
    HeaderBar, Label, MenuButton, Orientation, Popover, Separator, Stack, StackTransitionType,
    TextView,
};
use std::cell::RefCell;
use std::collections::HashMap;
use std::rc::Rc;
use std::sync::Arc;
use tokio::sync::Mutex;
use tracing::{error, info};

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

    let header = HeaderBar::new();
    header.add_css_class("compact-header");

    // GNOME Settings-style Preferences Dialog (sidebar navigation with 6 categorized pages)
    let settings_dlg = SettingsDialog::new(&window, &loaded_settings);
    let initial_appearance = AppearanceMode::from_key(&loaded_settings.appearance);
    let SettingsDialog {
        window: settings_window,
        stack: settings_stack,
        sidebar_list: _settings_sidebar_list,
        mic_dropdown,
        mic_targets,
        speaker_dropdown,
        speaker_targets,
        camera_dropdown,
        camera_targets,
        initial_selected_mic,
        initial_selected_speaker,
        initial_selected_camera,
        lang_dropdown,
        lang_codes,
        lang_restart_hint,
        appearance_dropdown,
        appearance_modes,
        initial_bg_effect,
        bg_off_radio,
        bg_soft_radio,
        bg_strong_radio,
        bg_office_radio,
        bg_studio_radio,
        bg_grad_radio,
        bg_custom_radio,
        bg_browse_btn,
        mic_level_bar,
        test_mic_btn,
        test_speaker_btn,
        test_video_btn,
        test_video_preview,
        presenter_companion_check,
        share_screen_audio_check,
        simulcast_check,
        cam_res_dropdown,
        ns_dropdown,
        ns_modes,
        initial_audio_dsp,
        aec_check,
        agc_check,
        hw_accel_check,
        hw_accel_hint,
        settings_br_rooms_spin,
        settings_br_duration_spin,
        shortcut_buttons,
        shortcuts_reset_btn,
        notif_sound_check,
        notif_desktop_check,
        notif_unfocused_check,
        notif_chat_check,
        notif_join_check,
        notif_hand_check,
        notif_lobby_check,
        notif_conn_check,
        notif_test_btn,
    } = settings_dlg;
    let capturing_shortcut: Rc<RefCell<Option<ShortcutAction>>> = Rc::new(RefCell::new(None));

    let devices_btn = Button::builder()
        .icon_name("preferences-system-symbolic")
        .tooltip_text(tr("settings.tooltip"))
        .build();
    devices_btn.update_property(&[gtk4::accessible::Property::Label(&tr("settings.title"))]);
    {
        let sw = settings_window.clone();
        devices_btn.connect_clicked(move |_| {
            sw.present();
        });
    }
    header.pack_start(&devices_btn);

    // Layout Switcher Popover (hidden on Join/Lobby, visible only in Meeting)
    let layout_popover = Popover::new();
    let layout_box = GtkBox::builder()
        .orientation(Orientation::Vertical)
        .spacing(6)
        .margin_top(10)
        .margin_bottom(10)
        .margin_start(12)
        .margin_end(12)
        .width_request(250)
        .build();
    let layout_heading = Label::builder()
        .label("Layout")
        .css_classes(["heading"])
        .xalign(0.0)
        .build();
    let gallery_mode_btn = CheckButton::with_label(&tr("view.opt_gallery"));
    gallery_mode_btn.set_active(true);
    let speaker_mode_btn = CheckButton::builder()
        .label(tr("view.opt_speaker"))
        .group(&gallery_mode_btn)
        .build();
    let top_strip_btn = CheckButton::builder()
        .label(tr("view.opt_top_strip"))
        .group(&gallery_mode_btn)
        .build();
    let side_by_side_btn = CheckButton::builder()
        .label(tr("view.opt_side_by_side"))
        .group(&gallery_mode_btn)
        .build();
    let focus_mode_btn = CheckButton::builder()
        .label(tr("view.opt_focus"))
        .group(&gallery_mode_btn)
        .build();
    let hide_self_check = CheckButton::with_label(&tr("view.hide_self"));
    let hide_non_video_check = CheckButton::with_label(&tr("view.hide_non_video"));
    let hide_whiteboard_check = CheckButton::with_label(&tr("view.hide_whiteboard"));
    let show_sidebar_check = CheckButton::builder()
        .label(tr("view.show_sidebar"))
        .active(true)
        .build();
    let popout_screen_check = CheckButton::with_label(&tr("view.popout_screen"));
    let fullscreen_check = CheckButton::with_label(&tr("view.fullscreen"));
    let diagnostics_hud_check = CheckButton::with_label(&tr("view.diagnostics_hud"));
    let unpin_btn = Button::with_label("Clear Pins");
    layout_box.append(&layout_heading);
    layout_box.append(&gallery_mode_btn);
    layout_box.append(&speaker_mode_btn);
    layout_box.append(&top_strip_btn);
    layout_box.append(&side_by_side_btn);
    layout_box.append(&focus_mode_btn);
    layout_box.append(&Separator::new(Orientation::Horizontal));
    layout_box.append(&hide_self_check);
    layout_box.append(&hide_non_video_check);
    layout_box.append(&hide_whiteboard_check);
    layout_box.append(&show_sidebar_check);
    layout_box.append(&popout_screen_check);
    layout_box.append(&fullscreen_check);
    layout_box.append(&diagnostics_hud_check);
    layout_box.append(&Separator::new(Orientation::Horizontal));
    layout_box.append(&unpin_btn);
    layout_popover.set_child(Some(&layout_box));

    let layout_btn = MenuButton::builder()
        .label(LayoutMode::Gallery.label())
        .popover(&layout_popover)
        .visible(false)
        .build();
    header.pack_start(&layout_btn);

    // Header status pill button: colored connection dot + live call timer + clickable Call Stats popover
    let stats_popover = Popover::new();
    let stats_box = GtkBox::builder()
        .orientation(Orientation::Vertical)
        .spacing(6)
        .margin_top(10)
        .margin_bottom(10)
        .margin_start(12)
        .margin_end(12)
        .width_request(280)
        .build();
    let stats_heading = Label::builder()
        .label("Connection & Call Stats")
        .css_classes(["heading"])
        .xalign(0.0)
        .build();
    let stats_conn_lbl = Label::builder()
        .label("Status: Ready")
        .xalign(0.0)
        .wrap(true)
        .build();
    let stats_audio_lbl = Label::builder().label("Audio: Idle").xalign(0.0).build();
    let stats_video_lbl = Label::builder()
        .label("Video: 0 remote streams")
        .xalign(0.0)
        .build();
    let stats_screen_lbl = Label::builder()
        .label("Screen Share: Inactive")
        .xalign(0.0)
        .build();
    let stats_e2ee_lbl = Label::builder()
        .label(format!("Encryption: {}", tr("hud.e2ee_off")))
        .xalign(0.0)
        .build();
    let format_shortcut_hint = |sc: &ShortcutSettings| -> String {
        format!(
            "Shortcuts: {} Mic · {} Cam · {} Push-to-Talk · {} Fullscreen",
            if sc.toggle_mic.is_empty() {
                "—"
            } else {
                &sc.toggle_mic
            },
            if sc.toggle_camera.is_empty() {
                "—"
            } else {
                &sc.toggle_camera
            },
            if sc.push_to_talk.is_empty() {
                "—"
            } else {
                &sc.push_to_talk
            },
            if sc.toggle_fullscreen.is_empty() {
                "—"
            } else {
                &sc.toggle_fullscreen
            },
        )
    };
    let stats_keys_lbl = Label::builder()
        .label(format_shortcut_hint(&loaded_settings.shortcuts))
        .css_classes(["dim-label", "chat-time"])
        .xalign(0.0)
        .wrap(true)
        .build();
    stats_box.append(&stats_heading);
    stats_box.append(&stats_conn_lbl);
    stats_box.append(&stats_audio_lbl);
    stats_box.append(&stats_video_lbl);
    stats_box.append(&stats_screen_lbl);
    stats_box.append(&stats_e2ee_lbl);
    stats_box.append(&Separator::new(Orientation::Horizontal));
    stats_box.append(&stats_keys_lbl);
    stats_popover.set_child(Some(&stats_box));

    let status_pill = GtkBox::builder()
        .orientation(Orientation::Horizontal)
        .spacing(7)
        .valign(gtk4::Align::Center)
        .build();
    let status_dot = GtkBox::builder()
        .valign(gtk4::Align::Center)
        .css_classes(["status-dot", "status-dot-off"])
        .build();
    let status_badge = Label::builder()
        .label("Ready")
        .css_classes(["status-label"])
        .build();
    status_pill.append(&status_dot);
    status_pill.append(&status_badge);
    let status_menu_btn = MenuButton::builder()
        .child(&status_pill)
        .popover(&stats_popover)
        .css_classes(["status-pill", "flat"])
        .tooltip_text("Click for connection & call stats")
        .build();
    let protocol_badge = Label::builder()
        .label("")
        .valign(gtk4::Align::Center)
        .visible(false)
        .css_classes(["protocol-badge"])
        .build();
    let e2ee_badge = Label::builder()
        .label(format!("🔒 {}", tr("hud.e2ee_on")))
        .valign(gtk4::Align::Center)
        .visible(false)
        .css_classes(["e2ee-badge"])
        .tooltip_text(tr("prejoin.e2ee_active_hint"))
        .build();
    header.pack_end(&status_menu_btn);
    header.pack_end(&protocol_badge);
    header.pack_end(&e2ee_badge);
    window.set_titlebar(Some(&header));

    let stack = Stack::builder()
        .transition_type(StackTransitionType::Crossfade)
        .hhomogeneous(false)
        .vhomogeneous(false)
        .build();
    window.set_child(Some(&stack));

    // Only show View layout switcher & protocol badge when in an active meeting, and clear default button focus ring
    {
        let layout_btn_vis = layout_btn.clone();
        let protocol_badge_vis = protocol_badge.clone();
        let e2ee_badge_vis = e2ee_badge.clone();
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
    let PreJoinView {
        prejoin_picture,
        prejoin_placeholder,
        prejoin_cam_btn,
        prejoin_mic_btn,
        prejoin_mic_bar,
        prejoin_mic_test_btn,
        prejoin_bg_dropdown,
        prejoin_devices_btn,
        url_entry,
        save_room_btn,
        link_help_btn,
        recent_box,
        recent_btn,
        recent_popover,
        name_entry,
        host_name_hint,
        passphrase_box,
        passphrase_label,
        e2ee_entry,
        e2ee_active_hint,
        probe_btn,
        join_btn,
        join_status,
        rooms_search_entry,
        rooms_list,
        ..
    } = prejoin;
    let active_passphrase_mode: Rc<std::cell::Cell<PassphraseMode>> = Rc::new(
        std::cell::Cell::new(detect_url_passphrase_mode(&url_entry.text())),
    );
    let join_in_flight: Rc<std::cell::Cell<bool>> = Rc::new(std::cell::Cell::new(false));
    let save_room_dialog = SaveRoomDialog::new(&window);
    let editing_room_id: Rc<RefCell<Option<String>>> = Rc::new(RefCell::new(None));

    // Apply initial Appearance mode (default Auto: OS theme on Pre-Join/Settings + Dark call shell in Meeting)
    let active_appearance = Rc::new(RefCell::new(initial_appearance));
    {
        let main_w: gtk4::Window = window.clone().upcast();
        apply_appearance(
            initial_appearance,
            false,
            &[&main_w, &settings_window, &save_room_dialog.window],
        );
    }
    {
        let main_w: gtk4::Window = window.clone().upcast();
        let sw_t = settings_window.clone();
        let dlg_t = save_room_dialog.window.clone();
        let app_mode = Rc::clone(&active_appearance);
        stack.connect_visible_child_name_notify(move |s| {
            let in_meeting = s.visible_child_name().as_deref() == Some("meeting");
            apply_appearance(*app_mode.borrow(), in_meeting, &[&main_w, &sw_t, &dlg_t]);
        });
    }

    // --- 2. Lobby Screen ---
    let lobby = LobbyView::new();
    stack.add_named(&lobby.root, Some("lobby"));
    let LobbyView {
        lobby_label,
        lobby_cancel_btn,
        ..
    } = lobby;

    // --- 3. Active Meeting Screen ---
    let meeting = MeetingView::new(&hide_self_check, &fullscreen_check, &stack);
    stack.add_named(&meeting.root, Some("meeting"));
    stack.set_visible_child_name("join");
    let MeetingView {
        stage_container,
        video_picture,
        local_preview_picture,
        local_preview_frame,
        fullscreen_overlay_btn,
        diagnostics_hud,
        diagnostics_hud_body,
        diagnostics_hud_close_btn,
        sidebar,
        sidebar_stack,
        sidebar_title,
        sidebar_close_btn,
        chat_list,
        chat_scroll,
        chat_recipient_row,
        chat_recipient_dropdown,
        chat_view,
        chat_buffer,
        chat_send_btn,
        typing_label,
        mod_controls_bar,
        mod_mute_all_btn,
        participants_list,
        reaction_toast_label,
        reactions_btn,
        reaction_buttons,
        whiteboard_draw_bar,
        wb_draw_toggle_btn,
        wb_color_btn,
        wb_clear_btn,
        breakouts_list,
        breakout_controls_box,
        breakout_active_banner,
        breakout_active_label,
        breakout_leave_btn,
        breakout_room_count_spin,
        breakout_create_btn,
        breakout_close_all_btn,
        breakout_broadcast_entry,
        breakout_broadcast_btn,
        poll_controls_box,
        poll_question_entry,
        poll_start_yn_btn,
        poll_publish_btn,
        poll_cancel_btn,
        poll_question_label,
        poll_status_label,
        poll_options_box,
        controls_wrap,
        mic_btn,
        speaker_btn,
        cam_btn,
        share_btn,
        raise_hand_btn,
        people_dock_btn,
        breakouts_dock_btn,
        polls_dock_btn,
        presenter_dock_btn,
        sidebar_dock_btn,
        leave_btn,
        ..
    } = meeting;
    header.pack_end(&breakout_active_label);

    // --- Shared State & Async Bridge ---
    let client = Arc::new(Mutex::new(
        MeetingClient::new().expect("failed to initialize HTTP client"),
    ));
    let active_backend: Arc<Mutex<Option<Box<dyn MeetingBackend>>>> = Arc::new(Mutex::new(None));
    let parked_main_backend: Arc<Mutex<Option<Box<dyn MeetingBackend>>>> =
        Arc::new(Mutex::new(None));
    let in_breakout_mode = Arc::new(std::sync::atomic::AtomicBool::new(false));
    let main_event_task: Arc<Mutex<Option<tokio::task::JoinHandle<()>>>> =
        Arc::new(Mutex::new(None));
    let breakout_event_task: Arc<Mutex<Option<tokio::task::JoinHandle<()>>>> =
        Arc::new(Mutex::new(None));
    let raised_state = Rc::new(RefCell::new(false));
    let programmatic_layout = Rc::new(std::cell::Cell::new(false));
    let active_breakouts: Arc<Mutex<Option<Arc<dyn BreakoutController>>>> =
        Arc::new(Mutex::new(None));
    let active_polls: Arc<Mutex<Option<Arc<dyn PollController>>>> = Arc::new(Mutex::new(None));
    let current_poll_id: Rc<RefCell<Option<String>>> = Rc::new(RefCell::new(None));
    let chat_recipients: ChatRecipientList =
        Rc::new(RefCell::new(vec![(None, "Everyone (Public)".into())]));
    let can_moderate: Rc<std::cell::Cell<bool>> = Rc::new(std::cell::Cell::new(false));
    let can_assign_presenter: Rc<std::cell::Cell<bool>> = Rc::new(std::cell::Cell::new(false));
    let can_whiteboard_draw: Rc<std::cell::Cell<bool>> = Rc::new(std::cell::Cell::new(false));
    let active_slide_for_draw: Rc<RefCell<Option<conflux_core::PresentationSlide>>> =
        Rc::new(RefCell::new(None));
    let wb_color_idx: Rc<std::cell::Cell<usize>> = Rc::new(std::cell::Cell::new(0));
    let reaction_toast_gen: Rc<std::cell::Cell<u64>> = Rc::new(std::cell::Cell::new(0));
    let nice_ice: Arc<Mutex<Option<NiceIceSession>>> = Arc::new(Mutex::new(None));
    let app_sharing_offer: Arc<Mutex<Option<AppSharingOffer>>> = Arc::new(Mutex::new(None));
    type SharerFrameSlot = Arc<Mutex<Option<(tokio::sync::mpsc::Receiver<RdpFrame>, u16, u16)>>>;
    let sharer_frame_rx: SharerFrameSlot = Arc::new(Mutex::new(None));
    let active_video_msis: Arc<Mutex<HashMap<u32, String>>> = Arc::new(Mutex::new(HashMap::new()));
    let slot_labels: Arc<Mutex<HashMap<u32, String>>> = Arc::new(Mutex::new(HashMap::new()));
    let vsr_task: Arc<Mutex<Option<tokio::task::JoinHandle<()>>>> = Arc::new(Mutex::new(None));
    let av_neg_task: Arc<std::sync::Mutex<Option<tokio::task::JoinHandle<()>>>> =
        Arc::new(std::sync::Mutex::new(None));
    let as_init_task: Arc<std::sync::Mutex<Option<tokio::task::JoinHandle<()>>>> =
        Arc::new(std::sync::Mutex::new(None));
    let pending_leave_task: Arc<std::sync::Mutex<Option<tokio::task::JoinHandle<()>>>> =
        Arc::new(std::sync::Mutex::new(None));
    let webrtc_start_task: Arc<std::sync::Mutex<Option<tokio::task::JoinHandle<()>>>> =
        Arc::new(std::sync::Mutex::new(None));
    let webrtc_start_gen: Arc<std::sync::atomic::AtomicU64> =
        Arc::new(std::sync::atomic::AtomicU64::new(0));
    let session_gen: Arc<std::sync::atomic::AtomicU64> =
        Arc::new(std::sync::atomic::AtomicU64::new(0));
    let sfb_active_gen: Arc<std::sync::atomic::AtomicU64> =
        Arc::new(std::sync::atomic::AtomicU64::new(0));
    let breakout_gen: Arc<std::sync::atomic::AtomicU64> =
        Arc::new(std::sync::atomic::AtomicU64::new(0));
    let initial_layout = LayoutMode::from_key(&loaded_settings.default_layout);
    match initial_layout {
        LayoutMode::Gallery => gallery_mode_btn.set_active(true),
        LayoutMode::Speaker => speaker_mode_btn.set_active(true),
        LayoutMode::TopStrip => top_strip_btn.set_active(true),
        LayoutMode::SideBySide => side_by_side_btn.set_active(true),
        LayoutMode::Focus => focus_mode_btn.set_active(true),
    }
    hide_self_check.set_active(loaded_settings.hide_self_view);
    hide_non_video_check.set_active(loaded_settings.hide_non_video);
    hide_whiteboard_check.set_active(loaded_settings.hide_whiteboard);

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
        sdp_version: 1,
        av_started: false,
        app_sharing_started: false,
        rdp_active: false,
        rdp_task: None,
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
        webrtc_audio_rx_packets: Arc::new(std::sync::atomic::AtomicU64::new(0)),
        webrtc_speaker_muted: Arc::new(std::sync::atomic::AtomicBool::new(false)),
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
        let e2ee_badge_vis = e2ee_badge.clone();
        let controls_wrap_vis = controls_wrap.clone();
        let media_e2ee_vis = Rc::downgrade(&media);
        stack.connect_visible_child_name_notify(move |s| {
            let in_meeting = s.visible_child_name().as_deref() == Some("meeting");
            if in_meeting {
                controls_wrap_vis.set_visible(true);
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

    // Poll outbound microphone voice activity & level meter (200ms) + sync stage viewport on resize (1s)
    {
        let win_weak = window.downgrade();
        let media_sp = Rc::clone(&media);
        let stage_vp = stage_container.clone();
        let pip_frame_sp = local_preview_frame.clone();
        let mic_btn_sp = mic_btn.clone();
        let mic_bar_sp = mic_level_bar.clone();
        let prejoin_mic_bar_sp = prejoin_mic_bar.clone();
        let is_snapshot_sp = snapshot_dir.is_some();
        let was_speaking = Rc::new(RefCell::new(false));
        let mut vp_tick: u32 = 0;
        glib::timeout_add_local(std::time::Duration::from_millis(200), move || {
            if win_weak.upgrade().is_none() {
                return glib::ControlFlow::Break;
            }
            vp_tick = vp_tick.wrapping_add(1);
            if vp_tick.is_multiple_of(5) && !media_sp.borrow().remote_tiles.is_empty() {
                crate::stage::sync_remote_video_viewports(&stage_vp, &media_sp);
            }
            let (speaking, is_muted, ptt_active, level) = {
                let m = media_sp.borrow();
                let (s, mu, call_lv) = if let Some(a) = m.srtp_audio.as_ref() {
                    (a.is_local_speaking(), a.is_muted(), a.local_mic_level())
                } else if let Some(w) = m.webrtc_mic.as_ref() {
                    (w.is_local_speaking(), w.is_muted(), w.local_mic_level())
                } else {
                    (false, true, 0.0)
                };
                // Prefer active MicLevelMonitor when user explicitly clicks "Test Microphone"
                // while muted in a call so the test meter responds instead of staying flat at 0%.
                let lv = if let Some(mon) = m.mic_monitor.as_ref() {
                    if mu || call_lv <= 0.0 {
                        mon.level()
                    } else {
                        call_lv
                    }
                } else {
                    call_lv
                };
                (s, mu, m.ptt_active, lv)
            };
            if mic_bar_sp.is_mapped() {
                mic_bar_sp.set_fraction(level);
            }
            if prejoin_mic_bar_sp.is_mapped() && !is_snapshot_sp {
                prejoin_mic_bar_sp.set_fraction(level);
            }
            let mut prev = was_speaking.borrow_mut();
            if *prev != speaking {
                *prev = speaking;
                set_self_pip_speaking(&pip_frame_sp, speaking && !is_muted);
                if !ptt_active {
                    if speaking && !is_muted {
                        mic_btn_sp.add_css_class("dock-btn-speaking");
                    } else {
                        mic_btn_sp.remove_css_class("dock-btn-speaking");
                    }
                }
            } else if is_muted && !ptt_active && mic_btn_sp.has_css_class("dock-btn-speaking") {
                mic_btn_sp.remove_css_class("dock-btn-speaking");
            }
            glib::ControlFlow::Continue
        });
    }

    // Outbound typing indicator (throttled to once every 3s while typing in chat;
    // routes through active unified backend when supported, falling back to SfB UCWA)
    {
        let client_t = Arc::clone(&client);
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
                let c = Arc::clone(&client_t);
                rt_t.spawn(async move {
                    if let Some(b) = b_slot.lock().await.as_ref() {
                        if b.capabilities().typing_indicator {
                            let _ = b.send_typing().await;
                        }
                    } else {
                        let _ = c.lock().await.send_typing_indicator().await;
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
        let is_snapshot_mode = snapshot_dir.is_some();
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
                let rem_text = if let Some(deadline) = entry.deadline {
                    let rem = deadline.saturating_duration_since(now).as_secs();
                    if rem == 0 {
                        "Closing…".to_string()
                    } else {
                        format!("{} left", format_breakout_countdown(rem))
                    }
                } else if entry.duration_secs > 0 {
                    format!("{}m", entry.duration_secs / 60)
                } else {
                    String::new()
                };
                if rem_text.is_empty() {
                    entry
                        .meta_label
                        .set_text(&format!("{} participants", entry.participant_count));
                } else {
                    entry.meta_label.set_text(&format!(
                        "{} participants · {rem_text}",
                        entry.participant_count
                    ));
                }
            }
            if let Some(ref name) = m.breakout_active_name {
                if let Some(deadline) = m.breakout_active_deadline {
                    let rem = deadline.saturating_duration_since(now).as_secs();
                    if rem == 0 {
                        br_active_lbl_t.set_text(&format!("{name} · Closing…"));
                    } else {
                        br_active_lbl_t
                            .set_text(&format!("{name} · {} left", format_breakout_countdown(rem)));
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
                    stats_audio_t.set_text(&format!(
                        "Audio: G.722 · {} frames rx · AEC/NS: {}",
                        a.rx_decoded_frames(),
                        if a.aec_enabled() { "On" } else { "Off" }
                    ));
                } else if let Some(w) = m.webrtc_mic.as_ref() {
                    stats_audio_t.set_text(&format!(
                        "Audio: WebRTC Opus · {} pkts tx{}",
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
                    .unwrap_or_default();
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
                if m.webrtc_screen_tx.is_some() || m.fake_screen_sharing {
                    let enc = m
                        .webrtc_screen_tx
                        .as_ref()
                        .map(|v| format!(" ({})", v.encoder_label()))
                        .unwrap_or_else(|| " (WebRTC)".into());
                    stats_screen_t.set_text(&format!("Screen Share: Sharing your screen{enc}"));
                } else if let Some(tile) = m.remote_tiles.iter().find(|t| {
                    t.ssrc == 0x5353_0001
                        || t.label == "Screen Share"
                        || t.label.ends_with("(Screen Share)")
                }) {
                    stats_screen_t
                        .set_text(&format!("Screen Share: Viewing {} (WebRTC)", tile.label));
                } else if m.rdp_active {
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
                    .webrtc_audio_rx_packets
                    .load(std::sync::atomic::Ordering::Relaxed);
                let e2ee_line = if let Some(c) = m.webrtc_e2ee.as_ref().filter(|c| c.is_enabled()) {
                    let st = c.stats();
                    format!(
                        "{} · key #{} · tx {} / rx {} ({} err)",
                        st.cipher,
                        st.key_index,
                        st.encrypted_frames,
                        st.decrypted_frames,
                        st.decrypt_failures
                    )
                } else {
                    tr("hud.e2ee_off")
                };
                diagnostics_hud_body_t.set_text(&format!(
                    "Codec:     {codec_line}\nQuality:   {quality_line}\nSimulcast: {sim_line}\nMedia:     {} remote video · audio tx {audio_tx} / rx {audio_rx}\nSecurity:  {e2ee_line}",
                    m.remote_tiles.len()
                ));
            }
            glib::ControlFlow::Continue
        });
    }

    // Live Diagnostics HUD toggle (View menu checkbox + HUD close button)
    {
        let hud_vis = diagnostics_hud.clone();
        let layout_pop_hud = layout_popover.clone();
        diagnostics_hud_check.connect_toggled(move |chk| {
            hud_vis.set_visible(chk.is_active());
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
        ];
        prejoin_bg_dropdown.connect_selected_notify(move |dd| {
            let idx = dd.selected() as usize;
            if idx == 6 {
                let existing =
                    BackgroundEffect::from_key(&media_bg.borrow().settings.background_effect);
                if matches!(existing, BackgroundEffect::Image(_)) {
                    let m = media_bg.borrow();
                    if let Ok(mut guard) = m.background_effect.write() {
                        *guard = existing;
                    }
                    drop(m);
                    if !bg_radios[6].is_active() {
                        bg_radios[6].set_active(true);
                    }
                } else if !bg_radios[6].is_active() {
                    bg_radios[6].set_active(true);
                }
                return;
            }
            let eff = match idx {
                1 => BackgroundEffect::SoftBlur,
                2 => BackgroundEffect::StrongBlur,
                3 => BackgroundEffect::Preset(BackgroundPreset::ModernOffice),
                4 => BackgroundEffect::Preset(BackgroundPreset::WarmStudio),
                5 => BackgroundEffect::Preset(BackgroundPreset::MinimalGradient),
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
    {
        let hint_c = e2ee_active_hint.clone();
        let mode_c = Rc::clone(&active_passphrase_mode);
        e2ee_entry.connect_changed(move |entry| {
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
            apply_appearance(mode, in_meeting, &[&main_w, &sw_app, &dlg_app]);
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
        let apply_host_name = move |raw_url: &str| {
            let cur_host = extract_host_key(raw_url);
            let mut prev = last_host.borrow_mut();
            if cur_host == *prev {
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
                    if !user_edited_h.get() {
                        prog_set_h.set(true);
                        name_entry_h.set_text(&dn);
                        prog_set_h.set(false);
                        host_hint_h
                            .set_text(&tr("rooms.host_name_recalled").replace("{host}", &host));
                        host_hint_h.set_visible(true);
                    }
                    user_edited_h.set(false);
                } else {
                    host_hint_h.set_visible(false);
                }
            } else {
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
        let join_status_u = join_status.clone();
        let apply_url_passphrase_detection = move |raw_url: &str| {
            let detected = detect_url_passphrase_mode(raw_url);
            match detected {
                PassphraseMode::E2ee => {
                    pp_mode_u.set(PassphraseMode::E2ee);
                    pp_lbl_u.set_text(&tr("prejoin.e2ee_passphrase"));
                    pp_entry_u.set_placeholder_text(Some(&tr("prejoin.e2ee_placeholder")));
                    if let Some(inline_secret) = extract_url_e2ee_secret(raw_url) {
                        pp_entry_u.set_text(&inline_secret);
                        pp_hint_u.set_text(&format!("🔒 {}", tr("prejoin.e2ee_active_hint")));
                    } else if pp_entry_u.text().trim().is_empty() {
                        pp_hint_u.set_text(&format!("🔒 {}", tr("prejoin.e2ee_detected_hint")));
                    } else {
                        pp_hint_u.set_text(&format!("🔒 {}", tr("prejoin.e2ee_active_hint")));
                    }
                    pp_hint_u.set_visible(true);
                    pp_box_u.set_visible(true);
                }
                PassphraseMode::None => {
                    pp_mode_u.set(PassphraseMode::None);
                    pp_entry_u.set_text("");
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
        url_entry.connect_changed(move |e| {
            let txt = e.text();
            if join_status_u.is_visible() {
                join_status_u.set_visible(false);
                join_status_u.set_text("");
            }
            apply_host_name(&txt);
            apply_url_passphrase_detection(&txt);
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
            user_edited_nh.set(url_nh.text().trim().is_empty());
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
                    let paintable = v.sink_element().property::<gdk::Paintable>("paintable");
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
                        }
                    }
                }
                Err(e) => error!(error = %e, "Pre-join webcam preview failed"),
            }
        });
    }

    // Initial stage render + Layout Switcher handlers
    rebuild_stage(
        &stage_container,
        &video_picture,
        &local_preview_frame,
        &media,
        &layout_btn,
    );
    {
        let prog_layout_ref = Rc::clone(&programmatic_layout);
        let wire_layout = |btn: &CheckButton, mode: LayoutMode| {
            let media = Rc::clone(&media);
            let stage_container = stage_container.clone();
            let video_picture = video_picture.clone();
            let local_preview_frame = local_preview_frame.clone();
            let layout_btn = layout_btn.clone();
            let layout_popover = layout_popover.clone();
            let prog_flag = Rc::clone(&prog_layout_ref);
            btn.connect_toggled(move |b| {
                if b.is_active() {
                    let is_programmatic = prog_flag.get();
                    {
                        let mut m = media.borrow_mut();
                        m.layout_mode = mode;
                        if !is_programmatic {
                            m.settings.default_layout = mode.as_key().to_string();
                            if m.persist_settings {
                                m.settings.save();
                            }
                        }
                    }
                    rebuild_stage(
                        &stage_container,
                        &video_picture,
                        &local_preview_frame,
                        &media,
                        &layout_btn,
                    );
                    if !is_programmatic {
                        layout_popover.popdown();
                    }
                }
            });
        };
        wire_layout(&gallery_mode_btn, LayoutMode::Gallery);
        wire_layout(&speaker_mode_btn, LayoutMode::Speaker);
        wire_layout(&top_strip_btn, LayoutMode::TopStrip);
        wire_layout(&side_by_side_btn, LayoutMode::SideBySide);
        wire_layout(&focus_mode_btn, LayoutMode::Focus);

        // Keep layout radio buttons in sync when stage.rs switches to Speaker on click-to-pin
        let media_sync = Rc::clone(&media);
        let prog_sync = Rc::clone(&programmatic_layout);
        let g_btn = gallery_mode_btn.clone();
        let s_btn = speaker_mode_btn.clone();
        let t_btn = top_strip_btn.clone();
        let sb_btn = side_by_side_btn.clone();
        let f_btn = focus_mode_btn.clone();
        layout_popover.connect_show(move |_| {
            let mode = media_sync.borrow().layout_mode;
            prog_sync.set(true);
            match mode {
                LayoutMode::Gallery => g_btn.set_active(true),
                LayoutMode::Speaker => s_btn.set_active(true),
                LayoutMode::TopStrip => t_btn.set_active(true),
                LayoutMode::SideBySide => sb_btn.set_active(true),
                LayoutMode::Focus => f_btn.set_active(true),
            }
            prog_sync.set(false);
        });
    }
    {
        let media = Rc::clone(&media);
        let local_preview_frame = local_preview_frame.clone();
        hide_self_check.connect_toggled(move |b| {
            let hide = b.is_active();
            let has_cam = {
                let mut m = media.borrow_mut();
                m.hide_self_view = hide;
                m.settings.hide_self_view = hide;
                if m.persist_settings {
                    m.settings.save();
                }
                m.srtp_video_tx.is_some() || m.webrtc_video_tx.is_some() || m.video.is_some()
            };
            local_preview_frame.set_visible(!hide && has_cam);
        });
    }
    {
        let media = Rc::clone(&media);
        let stage_container = stage_container.clone();
        let video_picture = video_picture.clone();
        let local_preview_frame = local_preview_frame.clone();
        let layout_btn = layout_btn.clone();
        hide_non_video_check.connect_toggled(move |b| {
            {
                let mut m = media.borrow_mut();
                m.hide_non_video = b.is_active();
                m.settings.hide_non_video = b.is_active();
                if m.persist_settings {
                    m.settings.save();
                }
            }
            rebuild_stage(
                &stage_container,
                &video_picture,
                &local_preview_frame,
                &media,
                &layout_btn,
            );
        });
    }
    {
        let media = Rc::clone(&media);
        let stage_container = stage_container.clone();
        let video_picture = video_picture.clone();
        let local_preview_frame = local_preview_frame.clone();
        let layout_btn = layout_btn.clone();
        let wb_draw_bar_hb = whiteboard_draw_bar.clone();
        let wb_draw_toggle_hb = wb_draw_toggle_btn.clone();
        let can_wb_draw_hb = Rc::clone(&can_whiteboard_draw);
        let active_slide_hb = Rc::clone(&active_slide_for_draw);
        let popout_check_hb = popout_screen_check.clone();
        hide_whiteboard_check.connect_toggled(move |b| {
            let hide = b.is_active();
            {
                let mut m = media.borrow_mut();
                m.hide_whiteboard = hide;
                m.settings.hide_whiteboard = hide;
                if m.persist_settings {
                    m.settings.save();
                }
            }
            if hide {
                wb_draw_toggle_hb.set_active(false);
                wb_draw_bar_hb.set_visible(false);
            } else {
                let popped = media.borrow().screen_popped_out;
                wb_draw_bar_hb.set_visible(
                    can_wb_draw_hb.get() && !popped && active_slide_hb.borrow().is_some(),
                );
            }
            sync_popout_window(
                &stage_container,
                &video_picture,
                &local_preview_frame,
                &media,
                &layout_btn,
                &popout_check_hb,
            );
            rebuild_stage(
                &stage_container,
                &video_picture,
                &local_preview_frame,
                &media,
                &layout_btn,
            );
        });
    }
    {
        let sidebar = sidebar.clone();
        let sidebar_stack_c = sidebar_stack.clone();
        let sidebar_title_c = sidebar_title.clone();
        let chat_dock_c = sidebar_dock_btn.clone();
        let people_dock_c = people_dock_btn.clone();
        let breakouts_dock_c = breakouts_dock_btn.clone();
        let polls_dock_c = polls_dock_btn.clone();
        let media_c = Rc::clone(&media);
        show_sidebar_check.connect_toggled(move |b| {
            let open = b.is_active();
            let tab = sidebar_stack_c
                .visible_child_name()
                .map(|s| s.to_string())
                .unwrap_or_else(|| "chat".to_string());
            let (count, unread) = {
                let mut m = media_c.borrow_mut();
                if open && tab == "chat" {
                    m.unread_chat_count = 0;
                    if let Some(ref pw) = m.presenter_window {
                        pw.sync_control_states(&m);
                    }
                }
                (m.roster_participants.len(), m.unread_chat_count)
            };
            sync_drawer_ui(
                &sidebar,
                &sidebar_stack_c,
                &sidebar_title_c,
                &chat_dock_c,
                &people_dock_c,
                open,
                &tab,
                count,
                unread,
            );
            // UX Fix #5: Keep Breakouts & Polls dock buttons cleanly synced with active sidebar tab
            set_dock_btn_state(
                &breakouts_dock_c,
                "view-grid-symbolic",
                &tr("dock.rooms"),
                if open && tab == "breakouts" {
                    DockStyle::Active
                } else {
                    DockStyle::Normal
                },
            );
            let has_unread_poll = {
                let mut m = media_c.borrow_mut();
                if open && tab == "polls" {
                    m.has_unread_poll = false;
                }
                m.has_unread_poll
            };
            let polls_lbl = if open && tab == "polls" {
                tr("dock.polls")
            } else if has_unread_poll {
                "Polls •".to_string()
            } else {
                tr("dock.polls")
            };
            set_dock_btn_state(
                &polls_dock_c,
                "view-list-symbolic",
                &polls_lbl,
                if open && tab == "polls" {
                    DockStyle::Active
                } else if has_unread_poll {
                    DockStyle::Unread
                } else {
                    DockStyle::Normal
                },
            );
            if open && tab == "breakouts" {
                sidebar_title_c.set_text(&tr("sidebar.breakouts_title"));
            } else if open && tab == "polls" {
                sidebar_title_c.set_text(&tr("sidebar.polls_title"));
            }
        });
    }
    {
        let sidebar = sidebar.clone();
        let sidebar_stack_c = sidebar_stack.clone();
        let sidebar_title_c = sidebar_title.clone();
        let chat_dock_c = sidebar_dock_btn.clone();
        let people_dock_c = people_dock_btn.clone();
        let breakouts_dock_c = breakouts_dock_btn.clone();
        let polls_dock_c = polls_dock_btn.clone();
        let show_sidebar_c = show_sidebar_check.clone();
        let media_c = Rc::clone(&media);
        sidebar_dock_btn.connect_clicked(move |_| {
            let open = show_sidebar_c.is_active();
            let on_chat = sidebar_stack_c.visible_child_name().as_deref() == Some("chat");
            if open && on_chat {
                show_sidebar_c.set_active(false);
            } else {
                sidebar_stack_c.set_visible_child_name("chat");
                let count = {
                    let mut m = media_c.borrow_mut();
                    m.unread_chat_count = 0;
                    if let Some(ref pw) = m.presenter_window {
                        pw.sync_control_states(&m);
                    }
                    m.roster_participants.len()
                };
                if !open {
                    show_sidebar_c.set_active(true);
                } else {
                    sync_drawer_ui(
                        &sidebar,
                        &sidebar_stack_c,
                        &sidebar_title_c,
                        &chat_dock_c,
                        &people_dock_c,
                        true,
                        "chat",
                        count,
                        0,
                    );
                    set_dock_btn_state(
                        &breakouts_dock_c,
                        "view-grid-symbolic",
                        &tr("dock.rooms"),
                        DockStyle::Normal,
                    );
                    let has_unread_poll = media_c.borrow().has_unread_poll;
                    let polls_lbl = if has_unread_poll {
                        "Polls •".to_string()
                    } else {
                        tr("dock.polls")
                    };
                    set_dock_btn_state(
                        &polls_dock_c,
                        "view-list-symbolic",
                        &polls_lbl,
                        if has_unread_poll {
                            DockStyle::Unread
                        } else {
                            DockStyle::Normal
                        },
                    );
                }
            }
        });
    }
    {
        let sidebar = sidebar.clone();
        let sidebar_stack_c = sidebar_stack.clone();
        let sidebar_title_c = sidebar_title.clone();
        let chat_dock_c = sidebar_dock_btn.clone();
        let people_dock_c = people_dock_btn.clone();
        let breakouts_dock_c = breakouts_dock_btn.clone();
        let polls_dock_c = polls_dock_btn.clone();
        let show_sidebar_c = show_sidebar_check.clone();
        let media_c = Rc::clone(&media);
        people_dock_btn.connect_clicked(move |_| {
            let open = show_sidebar_c.is_active();
            let on_people = sidebar_stack_c.visible_child_name().as_deref() == Some("people");
            if open && on_people {
                show_sidebar_c.set_active(false);
            } else {
                sidebar_stack_c.set_visible_child_name("people");
                let (count, unread, has_unread_poll) = {
                    let m = media_c.borrow();
                    (
                        m.roster_participants.len(),
                        m.unread_chat_count,
                        m.has_unread_poll,
                    )
                };
                if !open {
                    show_sidebar_c.set_active(true);
                } else {
                    sync_drawer_ui(
                        &sidebar,
                        &sidebar_stack_c,
                        &sidebar_title_c,
                        &chat_dock_c,
                        &people_dock_c,
                        true,
                        "people",
                        count,
                        unread,
                    );
                    set_dock_btn_state(
                        &breakouts_dock_c,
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
                        &polls_dock_c,
                        "view-list-symbolic",
                        &polls_lbl,
                        if has_unread_poll {
                            DockStyle::Unread
                        } else {
                            DockStyle::Normal
                        },
                    );
                }
            }
        });
    }
    {
        let show_sidebar_c = show_sidebar_check.clone();
        sidebar_close_btn.connect_clicked(move |_| {
            show_sidebar_c.set_active(false);
        });
    }
    {
        let media = Rc::clone(&media);
        let stage_container = stage_container.clone();
        let video_picture = video_picture.clone();
        let local_preview_frame = local_preview_frame.clone();
        let layout_btn = layout_btn.clone();
        let popout_check_ref = popout_screen_check.clone();
        let layout_popover = layout_popover.clone();
        let wb_draw_bar_po = whiteboard_draw_bar.clone();
        let wb_draw_toggle_po = wb_draw_toggle_btn.clone();
        let can_wb_draw_po = Rc::clone(&can_whiteboard_draw);
        let active_slide_po = Rc::clone(&active_slide_for_draw);
        popout_screen_check.connect_toggled(move |b| {
            let popped = b.is_active();
            media.borrow_mut().screen_popped_out = popped;
            if popped {
                wb_draw_toggle_po.set_active(false);
                wb_draw_bar_po.set_visible(false);
            } else {
                let wb_hidden = media.borrow().hide_whiteboard;
                wb_draw_bar_po.set_visible(
                    can_wb_draw_po.get() && !wb_hidden && active_slide_po.borrow().is_some(),
                );
            }
            sync_popout_window(
                &stage_container,
                &video_picture,
                &local_preview_frame,
                &media,
                &layout_btn,
                &popout_check_ref,
            );
            layout_popover.popdown();
        });
    }
    {
        let window_fs = window.downgrade();
        let controls_fs = controls_wrap.clone();
        let sidebar_fs = sidebar.clone();
        let show_sidebar_fs = show_sidebar_check.clone();
        let fs_overlay_btn = fullscreen_overlay_btn.clone();
        let layout_popover_fs = layout_popover.clone();
        fullscreen_check.connect_toggled(move |b| {
            let fs = b.is_active();
            if fs {
                if let Some(w) = window_fs.upgrade() {
                    w.fullscreen();
                }
                controls_fs.set_visible(false);
                if show_sidebar_fs.is_active() {
                    show_sidebar_fs.set_active(false);
                }
                sidebar_fs.set_visible(false);
                set_dock_btn_state(
                    &fs_overlay_btn,
                    "view-restore-symbolic",
                    "Exit Fullscreen",
                    DockStyle::Active,
                );
                fs_overlay_btn.set_tooltip_text(Some("Exit fullscreen (F11)"));
            } else {
                if let Some(w) = window_fs.upgrade() {
                    w.unfullscreen();
                }
                controls_fs.set_visible(true);
                sidebar_fs.set_visible(show_sidebar_fs.is_active());
                set_dock_btn_state(
                    &fs_overlay_btn,
                    "view-fullscreen-symbolic",
                    "Fullscreen",
                    DockStyle::Normal,
                );
                fs_overlay_btn.set_tooltip_text(Some("Toggle fullscreen (F11)"));
            }
            layout_popover_fs.popdown();
        });
    }
    {
        let fullscreen_check_sync = fullscreen_check.clone();
        window.connect_fullscreened_notify(move |w| {
            let is_fs = w.is_fullscreen();
            if fullscreen_check_sync.is_active() != is_fs {
                fullscreen_check_sync.set_active(is_fs);
            }
        });
    }
    {
        let fullscreen_check_toggle = fullscreen_check.clone();
        fullscreen_overlay_btn.connect_clicked(move |_| {
            fullscreen_check_toggle.set_active(!fullscreen_check_toggle.is_active());
        });
    }
    // Global keyboard shortcuts (F11/Esc Fullscreen, Ctrl+M/D Mic, Ctrl+E Cam,
    // Configurable industry-standard keyboard shortcuts + Push-to-Talk
    {
        let key_ctrl = EventControllerKey::new();
        // Capture phase ensures Push-to-Talk (Space) and global shortcuts intercept keys
        // before a focused call-control button (such as Leave Meeting) can accidentally activate.
        key_ctrl.set_propagation_phase(gtk4::PropagationPhase::Capture);
        let fullscreen_check_key = fullscreen_check.clone();
        let stack_key = stack.clone();
        let window_key = window.downgrade();
        let mic_btn_key = mic_btn.clone();
        let cam_btn_key = cam_btn.clone();
        let share_btn_key = share_btn.clone();
        let raise_hand_key = raise_hand_btn.clone();
        let chat_btn_key = sidebar_dock_btn.clone();
        let people_btn_key = people_dock_btn.clone();
        let leave_btn_key = leave_btn.clone();
        let diag_hud_chk_key = diagnostics_hud_check.clone();
        let media_key = Rc::clone(&media);
        let stage_key = stage_container.clone();
        let video_pic_key = video_picture.clone();
        let pip_key = local_preview_frame.clone();
        let layout_btn_key = layout_btn.clone();
        key_ctrl.connect_key_pressed(move |_, key, _, mods| {
            let shortcuts = media_key.borrow().settings.shortcuts.clone();
            let typing = window_key
                .upgrade()
                .and_then(|w| GtkWindowExt::focus(&w))
                .map(|w| w.is::<Entry>() || w.is::<gtk4::Text>() || w.is::<TextView>())
                .unwrap_or(false);
            let has_mod = mods.intersects(
                gdk::ModifierType::CONTROL_MASK
                    | gdk::ModifierType::ALT_MASK
                    | gdk::ModifierType::SUPER_MASK,
            );
            let is_fn_key = matches!(
                key,
                gdk::Key::F1
                    | gdk::Key::F2
                    | gdk::Key::F3
                    | gdk::Key::F4
                    | gdk::Key::F5
                    | gdk::Key::F6
                    | gdk::Key::F7
                    | gdk::Key::F8
                    | gdk::Key::F9
                    | gdk::Key::F10
                    | gdk::Key::F11
                    | gdk::Key::F12
            );
            if (!typing || has_mod || is_fn_key)
                && matches_binding(&shortcuts.toggle_fullscreen, key, mods)
            {
                if stack_key.visible_child_name().as_deref() == Some("meeting")
                    || fullscreen_check_key.is_active()
                {
                    fullscreen_check_key.set_active(!fullscreen_check_key.is_active());
                    return glib::Propagation::Stop;
                }
                return glib::Propagation::Proceed;
            }
            if key == gdk::Key::Escape && fullscreen_check_key.is_active() {
                fullscreen_check_key.set_active(false);
                return glib::Propagation::Stop;
            }
            if stack_key.visible_child_name().as_deref() != Some("meeting") {
                return glib::Propagation::Proceed;
            }
            // Skip unmodified shortcuts while typing inside a chat or text entry
            if !typing || has_mod {
                if matches_binding(&shortcuts.toggle_mic, key, mods) {
                    mic_btn_key.emit_clicked();
                    return glib::Propagation::Stop;
                }
                if matches_binding(&shortcuts.toggle_camera, key, mods) {
                    cam_btn_key.emit_clicked();
                    return glib::Propagation::Stop;
                }
                if matches_binding(&shortcuts.toggle_screen_share, key, mods) {
                    if share_btn_key.property::<bool>("visible") {
                        share_btn_key.emit_clicked();
                    }
                    return glib::Propagation::Stop;
                }
                if matches_binding(&shortcuts.toggle_raise_hand, key, mods)
                    && raise_hand_key.property::<bool>("visible")
                {
                    raise_hand_key.emit_clicked();
                    return glib::Propagation::Stop;
                }
                if matches_binding(&shortcuts.toggle_chat, key, mods) {
                    if chat_btn_key.property::<bool>("visible") {
                        chat_btn_key.emit_clicked();
                    }
                    return glib::Propagation::Stop;
                }
                if matches_binding(&shortcuts.toggle_people, key, mods) {
                    people_btn_key.emit_clicked();
                    return glib::Propagation::Stop;
                }
                if matches_binding(&shortcuts.leave_meeting, key, mods) {
                    leave_btn_key.emit_clicked();
                    return glib::Propagation::Stop;
                }
                if matches_binding("Ctrl+Shift+I", key, mods) {
                    diag_hud_chk_key.set_active(!diag_hud_chk_key.is_active());
                    return glib::Propagation::Stop;
                }
            }
            let ctrl = mods.contains(gdk::ModifierType::CONTROL_MASK);
            if ctrl {
                let zoom_delta: Option<Option<f64>> = match key {
                    gdk::Key::plus | gdk::Key::equal | gdk::Key::KP_Add => Some(Some(0.25)),
                    gdk::Key::minus | gdk::Key::KP_Subtract => Some(Some(-0.25)),
                    gdk::Key::_0 | gdk::Key::KP_0 => Some(None),
                    _ => None,
                };
                if let Some(delta) = zoom_delta {
                    let changed = {
                        let mut m = media_key.borrow_mut();
                        let rdp_inline = m.rdp_active
                            && m.popout_window.is_none()
                            && !(m.stage_is_whiteboard && m.hide_whiteboard);
                        if rdp_inline {
                            let next = match delta {
                                Some(d) => (m.screen_zoom + d).clamp(1.0, 3.0),
                                None => 1.0,
                            };
                            let diff = (next - m.screen_zoom).abs() > 0.01;
                            m.screen_zoom = next;
                            diff
                        } else {
                            false
                        }
                    };
                    if changed {
                        rebuild_stage(
                            &stage_key,
                            &video_pic_key,
                            &pip_key,
                            &media_key,
                            &layout_btn_key,
                        );
                        return glib::Propagation::Stop;
                    }
                    return glib::Propagation::Proceed;
                }
            }
            // Push-to-Talk: hold configured PTT key while muted (and not typing) to unmute temporarily
            if !typing && matches_binding(&shortcuts.push_to_talk, key, mods) {
                let mut m = media_key.borrow_mut();
                if m.ptt_active {
                    // Consume OS key auto-repeat while PTT is held so Spacebar never activates a focused button!
                    return glib::Propagation::Stop;
                }
                if let Some(wmic) = m.webrtc_mic.as_ref()
                    && wmic.is_muted()
                {
                    wmic.set_muted(false);
                    m.sync_webrtc_server_mic_mute();
                    m.ptt_active = true;
                    if let Some(ref pw) = m.presenter_window {
                        pw.sync_control_states(&m);
                    }
                    set_dock_btn_state(
                        &mic_btn_key,
                        "audio-input-microphone-symbolic",
                        "Mic (PTT)",
                        DockStyle::Speaking,
                    );
                    return glib::Propagation::Stop;
                }
                if let Some(srtp) = m.srtp_audio.as_mut()
                    && srtp.is_muted()
                {
                    srtp.set_muted(false);
                    m.ptt_active = true;
                    if let Some(ref pw) = m.presenter_window {
                        pw.sync_control_states(&m);
                    }
                    set_dock_btn_state(
                        &mic_btn_key,
                        "audio-input-microphone-symbolic",
                        "Mic (PTT)",
                        DockStyle::Speaking,
                    );
                    return glib::Propagation::Stop;
                }
            }
            glib::Propagation::Proceed
        });

        let media_rel = Rc::clone(&media);
        let mic_btn_rel = mic_btn.clone();
        key_ctrl.connect_key_released(move |_, key, _, _| {
            let ptt_binding = media_rel.borrow().settings.shortcuts.push_to_talk.clone();
            if matches_key_only(&ptt_binding, key) {
                let mut m = media_rel.borrow_mut();
                if m.ptt_active {
                    m.ptt_active = false;
                    if let Some(wmic) = m.webrtc_mic.as_ref() {
                        wmic.set_muted(true);
                        m.sync_webrtc_server_mic_mute();
                    }
                    if let Some(srtp) = m.srtp_audio.as_mut() {
                        srtp.set_muted(true);
                    }
                    if let Some(ref pw) = m.presenter_window {
                        pw.sync_control_states(&m);
                    }
                    set_dock_btn_state(
                        &mic_btn_rel,
                        "microphone-disabled-symbolic",
                        "Muted",
                        DockStyle::Danger,
                    );
                }
            }
        });
        window.add_controller(key_ctrl);

        // Release Push-to-Talk automatically if the window loses focus while Spacebar is held
        let media_blur = Rc::clone(&media);
        let mic_btn_blur = mic_btn.clone();
        window.connect_is_active_notify(move |w| {
            if !w.is_active() {
                let mut m = media_blur.borrow_mut();
                if m.ptt_active {
                    m.ptt_active = false;
                    if let Some(wmic) = m.webrtc_mic.as_ref() {
                        wmic.set_muted(true);
                        m.sync_webrtc_server_mic_mute();
                    }
                    if let Some(srtp) = m.srtp_audio.as_mut() {
                        srtp.set_muted(true);
                    }
                    if let Some(ref pw) = m.presenter_window {
                        pw.sync_control_states(&m);
                    }
                    set_dock_btn_state(
                        &mic_btn_blur,
                        "microphone-disabled-symbolic",
                        "Muted",
                        DockStyle::Danger,
                    );
                }
            }
        });
    }
    {
        let media = Rc::clone(&media);
        let stage_container = stage_container.clone();
        let video_picture = video_picture.clone();
        let local_preview_frame = local_preview_frame.clone();
        let layout_btn = layout_btn.clone();
        let layout_popover = layout_popover.clone();
        unpin_btn.connect_clicked(move |_| {
            media.borrow_mut().pinned_ssrcs.clear();
            rebuild_stage(
                &stage_container,
                &video_picture,
                &local_preview_frame,
                &media,
                &layout_btn,
            );
            layout_popover.popdown();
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
    let (ui_tx, ui_rx) = async_channel::bounded::<UiMsg>(512);

    // Forward MeetingClient broadcast events into GTK main loop
    {
        let client_guard = rt.block_on(client.lock());
        let mut rx = client_guard.subscribe();
        let tx = ui_tx.clone();
        let sfb_gen_fwd = Arc::clone(&sfb_active_gen);
        let session_gen_fwd = Arc::clone(&session_gen);
        rt.spawn(async move {
            loop {
                match rx.recv().await {
                    Ok(ev) => {
                        if !should_forward_sfb_event(&sfb_gen_fwd, &session_gen_fwd) {
                            continue;
                        }
                        let active_gen = sfb_gen_fwd.load(std::sync::atomic::Ordering::SeqCst);
                        if tx
                            .send(UiMsg::SessionScoped {
                                session_gen: active_gen,
                                msg: Box::new(UiMsg::Meeting(ev)),
                            })
                            .await
                            .is_err()
                        {
                            break;
                        }
                    }
                    Err(tokio::sync::broadcast::error::RecvError::Lagged(skipped)) => {
                        tracing::warn!(skipped, "SfB UI event forwarder lagged");
                    }
                    Err(tokio::sync::broadcast::error::RecvError::Closed) => break,
                }
            }
        });
    }

    // Main GTK event loop handler
    {
        let stack = stack.clone();
        let window_for_loop = window.clone();
        let status_pill = status_pill.clone();
        let status_dot = status_dot.clone();
        let status_badge = status_badge.clone();
        let join_status = join_status.clone();
        let join_btn_for_loop = join_btn.clone();
        let join_in_flight_for_loop = Rc::clone(&join_in_flight);
        let wb_draw_toggle_for_loop = wb_draw_toggle_btn.clone();
        let prejoin_pic_for_loop = prejoin_picture.clone();
        let prejoin_ph_for_loop = prejoin_placeholder.clone();
        let prejoin_cam_for_loop = prejoin_cam_btn.clone();
        let prejoin_mic_test_for_loop = prejoin_mic_test_btn.clone();
        let prejoin_mic_bar_for_loop = prejoin_mic_bar.clone();
        let test_mic_for_loop = test_mic_btn.clone();
        let mic_bar_for_loop = mic_level_bar.clone();
        let test_vid_btn_for_loop = test_video_btn.clone();
        let test_vid_prev_for_loop = test_video_preview.clone();
        let speaker_mode_for_loop = speaker_mode_btn.clone();
        let top_strip_mode_for_loop = top_strip_btn.clone();
        let focus_mode_for_loop = focus_mode_btn.clone();
        let passphrase_box_for_loop = passphrase_box.clone();
        let passphrase_label_for_loop = passphrase_label.clone();
        let e2ee_entry_for_loop = e2ee_entry.clone();
        let e2ee_hint_for_loop = e2ee_active_hint.clone();
        let passphrase_mode_for_loop = Rc::clone(&active_passphrase_mode);
        let lobby_label = lobby_label.clone();
        let participants_list = participants_list.clone();
        let chat_list = chat_list.clone();
        let chat_scroll_for_loop = chat_scroll.clone();
        let typing_label_for_loop = typing_label.clone();
        let video_picture = video_picture.clone();
        let local_preview_for_loop = local_preview_frame.clone();
        let stage_container = stage_container.clone();
        let layout_btn_for_loop = layout_btn.clone();
        let side_by_side_for_loop = side_by_side_btn.clone();
        let gallery_btn_for_loop = gallery_mode_btn.clone();
        let popout_check_for_loop = popout_screen_check.clone();
        let share_btn_for_loop = share_btn.clone();
        let presenter_dock_for_loop = presenter_dock_btn.clone();
        let media = Rc::clone(&media);
        let client_for_media = Arc::clone(&client);
        let nice_for_media = Arc::clone(&nice_ice);
        let as_offer_for_media = Arc::clone(&app_sharing_offer);
        let sharer_rx_for_media = Arc::clone(&sharer_frame_rx);
        let msis_for_media = Arc::clone(&active_video_msis);
        let slot_labels_for_media = Arc::clone(&slot_labels);
        let vsr_task_for_media = Arc::clone(&vsr_task);
        let av_neg_for_media = Arc::clone(&av_neg_task);
        let as_init_for_media = Arc::clone(&as_init_task);
        let session_gen_for_loop = Arc::clone(&session_gen);
        let rt_for_media = Arc::clone(&rt);
        let tx_for_media = ui_tx.clone();
        let mic_btn_for_media = mic_btn.clone();
        let cam_btn_for_media = cam_btn.clone();
        let sidebar_for_loop = sidebar.clone();
        let sidebar_title_for_loop = sidebar_title.clone();
        let sidebar_dock_for_loop = sidebar_dock_btn.clone();
        let people_dock_for_loop = people_dock_btn.clone();
        let raise_hand_for_loop = raise_hand_btn.clone();
        let chat_recipient_row_for_loop = chat_recipient_row.clone();
        let chat_recipient_dd_for_loop = chat_recipient_dropdown.clone();
        let chat_recipients_for_loop = Rc::clone(&chat_recipients);
        let mod_controls_bar_for_loop = mod_controls_bar.clone();
        let can_moderate_for_loop = Rc::clone(&can_moderate);
        let can_assign_pres_for_loop = Rc::clone(&can_assign_presenter);
        let can_wb_draw_for_loop = Rc::clone(&can_whiteboard_draw);
        let wb_draw_bar_for_loop = whiteboard_draw_bar.clone();
        let active_slide_for_loop = Rc::clone(&active_slide_for_draw);
        let reactions_btn_for_loop = reactions_btn.clone();
        let reaction_toast_for_loop = reaction_toast_label.clone();
        let reaction_gen_for_loop = Rc::clone(&reaction_toast_gen);
        let breakouts_dock_for_loop = breakouts_dock_btn.clone();
        let breakouts_list_for_loop = breakouts_list.clone();
        let breakout_controls_for_loop = breakout_controls_box.clone();
        let breakout_banner_for_loop = breakout_active_banner.clone();
        let breakout_label_for_loop = breakout_active_label.clone();
        let polls_dock_for_loop = polls_dock_btn.clone();
        let poll_controls_for_loop = poll_controls_box.clone();
        let poll_publish_for_loop = poll_publish_btn.clone();
        let poll_cancel_for_loop = poll_cancel_btn.clone();
        let poll_question_for_loop = poll_question_label.clone();
        let poll_question_entry_for_loop = poll_question_entry.clone();
        let br_broadcast_entry_for_loop = breakout_broadcast_entry.clone();
        let chat_buf_for_loop = chat_buffer.clone();
        let stack_for_loop = stack.clone();
        let pp_box_for_loop = passphrase_box.clone();
        let pp_lbl_for_loop = passphrase_label.clone();
        let pp_hint_for_loop = e2ee_active_hint.clone();
        let pp_mode_for_loop = Rc::clone(&active_passphrase_mode);
        let poll_status_for_loop = poll_status_label.clone();
        let poll_options_for_loop = poll_options_box.clone();
        let protocol_badge_for_loop = protocol_badge.clone();
        let e2ee_badge_for_loop = e2ee_badge.clone();
        let diag_hud_chk_for_loop = diagnostics_hud_check.clone();
        let active_backend_for_loop = Arc::clone(&active_backend);
        let parked_main_for_loop = Arc::clone(&parked_main_backend);
        let in_breakout_for_loop = Arc::clone(&in_breakout_mode);
        let main_task_for_loop = Arc::clone(&main_event_task);
        let breakout_task_for_loop = Arc::clone(&breakout_event_task);
        let raised_state_for_loop = Rc::clone(&raised_state);
        let prog_layout_for_loop = Rc::clone(&programmatic_layout);
        let fullscreen_check_for_loop = fullscreen_check.clone();
        let speaker_btn_for_loop = speaker_btn.clone();
        let local_preview_pic_for_loop = local_preview_picture.clone();
        let active_breakouts_for_loop = Arc::clone(&active_breakouts);
        let active_polls_for_loop = Arc::clone(&active_polls);
        let current_poll_id_for_loop = Rc::clone(&current_poll_id);
        let sidebar_stack_for_loop = sidebar_stack.clone();
        let show_sidebar_for_loop = show_sidebar_check.clone();
        let sfb_gen_for_loop = Arc::clone(&sfb_active_gen);
        let breakout_gen_for_loop = Arc::clone(&breakout_gen);
        let webrtc_start_task_for_loop = Arc::clone(&webrtc_start_task);
        let webrtc_start_gen_for_loop = Arc::clone(&webrtc_start_gen);
        let hide_wb_check_for_loop = hide_whiteboard_check.clone();
        let name_entry_for_media = name_entry.clone();
        let app_for_quit = app.clone();

        glib::spawn_future_local(async move {
            let teardown_media = |media: &Rc<RefCell<MediaState>>,
                                  mic_b: &Button,
                                  cam_b: &Button,
                                  share_b: &Button,
                                  video_pic: &gtk4::Picture,
                                  stage_box: &GtkBox,
                                  local_prev: &gtk4::Overlay,
                                  layout_b: &MenuButton| {
                let (popout_to_close, pw_to_hide) = {
                    webrtc_start_gen_for_loop.fetch_add(1, std::sync::atomic::Ordering::SeqCst);
                    if let Ok(mut g) = webrtc_start_task_for_loop.lock()
                        && let Some(h) = g.take()
                    {
                        h.abort();
                    }
                    let mut m = media.borrow_mut();
                    m.release_call_inhibit(&app_for_quit);
                    m.audio = None;
                    m.srtp_audio = None;
                    m.srtp_video_tx = None;
                    m.srtp_video_rx = None;
                    m.video_tx_port = None;
                    m.audio_endpoint = None;
                    m.sdp_version = 1;
                    m.local_srtp_key = SrtpKeyMaterial::generate();
                    m.local_video_srtp_key = SrtpKeyMaterial::generate();
                    m.remote_tiles.clear();
                    m.roster_participants.clear();
                    m.participant_meta.clear();
                    m.self_participant_id = None;
                    m.pinned_ssrcs.clear();
                    m.last_viewport_reports.clear();
                    m.raised_hands.clear();
                    m.video = None;
                    m.prejoin_video = None;
                    m.mic_monitor = None;
                    m.screencast = None;
                    m.screen_capture = None;
                    m.rdp_active = false;
                    m.stage_is_whiteboard = false;
                    m.rdp_resolution = None;
                    m.screen_zoom = 1.0;
                    m.screen_popped_out = false;
                    m.fake_screen_sharing = false;
                    m.av_started = false;
                    m.app_sharing_started = false;
                    m.connected_since = None;
                    m.breakout_timers.clear();
                    m.typing_users.clear();
                    m.unread_chat_count = 0;
                    m.active_speaker_name = None;
                    m.ptt_active = false;
                    m.prejoin_cam_wanted = false;
                    if let Some(cmd_tx) = m.webrtc_cmd_tx.take() {
                        let _ = cmd_tx.try_send(conflux_core::WebRtcMediaCommand::Close);
                    }
                    m.webrtc_outbound_tx = None;
                    m.webrtc_keyframe_flag = None;
                    m.webrtc_screen_keyframe_flag = None;
                    m.webrtc_quality = None;
                    m.webrtc_sfu_subscribed_mask = None;
                    m.webrtc_e2ee = None;
                    m.srtp_video_quality = None;
                    m.webrtc_mic = None;
                    m.webrtc_video_tx = None;
                    m.webrtc_screen_tx = None;
                    m.webrtc_simulcast_rids.clear();
                    m.webrtc_video_codec = conflux_media::VideoCodec::Vp8;
                    m.webrtc_echo_probe = None;
                    m.webrtc_screen_audio_mode = conflux_core::ScreenAudioMode::DedicatedTrack;
                    m.stop_screen_audio();
                    m.webrtc_speaker_dev_tx = None;
                    m.webrtc_speaker_muted
                        .store(false, std::sync::atomic::Ordering::Relaxed);
                    m.webrtc_media_started = false;
                    m.webrtc_media_pending = false;
                    if let Some(h) = m.webrtc_rx_task.take() {
                        h.abort();
                    }
                    if let Some(h) = m.webrtc_speakers_task.take() {
                        h.abort();
                    }
                    if let Some(h) = m.rdp_task.take() {
                        h.abort();
                    }
                    (m.popout_window.take(), m.presenter_window.clone())
                };
                if let Some(pw) = pw_to_hide {
                    pw.hide();
                }
                presenter_dock_for_loop.set_visible(false);
                if let Some(w) = popout_to_close {
                    w.set_child(None::<&gtk4::Widget>);
                    w.destroy();
                }
                video_pic.set_paintable(None::<&gdk::Paintable>);
                clear_slide_pixbuf_cache();
                local_preview_pic_for_loop.set_paintable(None::<&gdk::Paintable>);
                local_prev.set_visible(false);
                typing_label_for_loop.set_visible(false);
                typing_label_for_loop.set_text("");
                set_dock_btn_state(
                    mic_b,
                    "microphone-disabled-symbolic",
                    "Muted",
                    DockStyle::Danger,
                );
                set_dock_btn_state(
                    &speaker_btn_for_loop,
                    "audio-volume-high-symbolic",
                    "Audio",
                    DockStyle::Normal,
                );
                set_dock_btn_state(
                    cam_b,
                    "camera-disabled-symbolic",
                    "Camera",
                    DockStyle::Danger,
                );
                set_dock_btn_state(
                    share_b,
                    "screen-shared-symbolic",
                    "Share",
                    DockStyle::Normal,
                );
                rebuild_stage(stage_box, video_pic, local_prev, media, layout_b);
            };
            let cleanup_session_on_exit = |disconnect_backends: bool, clear_passphrase: bool| {
                join_in_flight_for_loop.set(false);
                join_btn_for_loop.set_sensitive(true);
                join_btn_for_loop.set_label(&tr("prejoin.join_now"));
                *raised_state_for_loop.borrow_mut() = false;
                set_dock_btn_state(
                    &raise_hand_for_loop,
                    "conflux-hand-symbolic",
                    "Raise Hand",
                    DockStyle::Normal,
                );
                protocol_badge_for_loop.set_visible(false);
                protocol_badge_for_loop.set_text("");
                e2ee_badge_for_loop.set_visible(false);
                e2ee_badge_for_loop.set_text(&format!("🔒 {}", tr("hud.e2ee_on")));
                e2ee_badge_for_loop.set_tooltip_text(Some(&tr("prejoin.e2ee_active_hint")));
                prejoin_pic_for_loop.set_paintable(None::<&gdk::Paintable>);
                prejoin_ph_for_loop.set_visible(true);
                set_dock_btn_state(
                    &prejoin_cam_for_loop,
                    "camera-disabled-symbolic",
                    &tr("prejoin.camera_off"),
                    DockStyle::Danger,
                );
                prejoin_mic_test_for_loop.set_label(&tr("prejoin.mic_test"));
                prejoin_mic_bar_for_loop.set_fraction(0.0);
                test_mic_for_loop.set_label(&tr("settings.test_mic"));
                mic_bar_for_loop.set_fraction(0.0);
                diag_hud_chk_for_loop.set_active(false);
                fullscreen_check_for_loop.set_active(false);
                popout_check_for_loop.set_active(false);
                *current_poll_id_for_loop.borrow_mut() = None;
                poll_publish_for_loop.set_sensitive(false);
                poll_publish_for_loop.set_visible(true);
                poll_cancel_for_loop.set_sensitive(false);
                poll_cancel_for_loop.set_visible(true);
                share_btn_for_loop.set_visible(true);
                chat_buf_for_loop.set_text("");
                poll_question_for_loop.set_text(&tr("polls.no_active"));
                poll_status_for_loop.set_text(&tr("polls.waiting_hint"));
                while let Some(child) = poll_options_for_loop.first_child() {
                    poll_options_for_loop.remove(&child);
                }
                set_dock_btn_state(
                    &polls_dock_for_loop,
                    "view-list-symbolic",
                    &tr("dock.polls"),
                    DockStyle::Normal,
                );
                breakouts_dock_for_loop.remove_css_class("active");
                polls_dock_for_loop.remove_css_class("active");
                show_sidebar_for_loop.set_active(false);
                wb_draw_toggle_for_loop.set_active(false);
                wb_draw_bar_for_loop.set_visible(false);
                *active_slide_for_loop.borrow_mut() = None;
                can_moderate_for_loop.set(false);
                can_assign_pres_for_loop.set(false);
                can_wb_draw_for_loop.set(false);
                sync_chat_recipient_dropdown(
                    &chat_recipient_dd_for_loop,
                    &chat_recipients_for_loop,
                    &[],
                    false,
                );
                if clear_passphrase {
                    conflux_media::set_global_e2ee_passphrase(None);
                    e2ee_entry_for_loop.set_text("");
                }
                sfb_gen_for_loop.store(0, std::sync::atomic::Ordering::SeqCst);
                breakout_gen_for_loop.fetch_add(1, std::sync::atomic::Ordering::SeqCst);
                let restored_layout = {
                    let mut m = media.borrow_mut();
                    m.is_reconnecting = false;
                    m.e2ee_mismatch_warned = false;
                    m.settings_test_video = None;
                    m.prejoin_join_muted = m.settings.join_muted;
                    m.layout_mode = LayoutMode::from_key(&m.settings.default_layout);
                    m.breakout_active_name = None;
                    m.breakout_active_deadline = None;
                    m.raised_hands.clear();
                    m.participant_meta.clear();
                    m.self_participant_id = None;
                    m.has_unread_poll = false;
                    m.layout_mode
                };
                test_vid_prev_for_loop.set_paintable(None::<&gdk::Paintable>);
                test_vid_prev_for_loop.set_visible(false);
                test_vid_btn_for_loop.set_label(&tr("settings.test_video"));
                prog_layout_for_loop.set(true);
                match restored_layout {
                    LayoutMode::Gallery => gallery_btn_for_loop.set_active(true),
                    LayoutMode::Speaker => speaker_mode_for_loop.set_active(true),
                    LayoutMode::TopStrip => top_strip_mode_for_loop.set_active(true),
                    LayoutMode::SideBySide => side_by_side_for_loop.set_active(true),
                    LayoutMode::Focus => focus_mode_for_loop.set_active(true),
                }
                prog_layout_for_loop.set(false);
                layout_btn_for_loop.set_label(&restored_layout.label());
                sync_drawer_ui(
                    &sidebar_for_loop,
                    &sidebar_stack_for_loop,
                    &sidebar_title_for_loop,
                    &sidebar_dock_for_loop,
                    &people_dock_for_loop,
                    false,
                    "chat",
                    0,
                    0,
                );
                while let Some(child) = participants_list.first_child() {
                    participants_list.remove(&child);
                }
                while let Some(child) = chat_list.first_child() {
                    chat_list.remove(&child);
                }
                while let Some(child) = breakouts_list_for_loop.first_child() {
                    breakouts_list_for_loop.remove(&child);
                }
                let expected_gen =
                    session_gen_for_loop.fetch_add(1, std::sync::atomic::Ordering::SeqCst) + 1;
                if !disconnect_backends {
                    return;
                }
                let gen_ref = Arc::clone(&session_gen_for_loop);
                let active_slot = Arc::clone(&active_backend_for_loop);
                let parked_slot = Arc::clone(&parked_main_for_loop);
                let br_slot = Arc::clone(&active_breakouts_for_loop);
                let polls_slot = Arc::clone(&active_polls_for_loop);
                let br_task_slot = Arc::clone(&breakout_task_for_loop);
                let main_task_slot = Arc::clone(&main_task_for_loop);
                in_breakout_for_loop.store(false, std::sync::atomic::Ordering::SeqCst);
                let in_br_slot = Arc::clone(&in_breakout_for_loop);
                let nice_slot = Arc::clone(&nice_for_media);
                let offer_slot = Arc::clone(&as_offer_for_media);
                let vsr_slot = Arc::clone(&vsr_task_for_media);
                let av_neg_slot = Arc::clone(&av_neg_for_media);
                let as_init_slot = Arc::clone(&as_init_for_media);
                let msis_slot = Arc::clone(&msis_for_media);
                let labels_slot = Arc::clone(&slot_labels_for_media);
                let client_slot = Arc::clone(&client_for_media);
                rt_for_media.spawn(async move {
                    if !abort_and_clear_session_slots(
                        &gen_ref,
                        expected_gen,
                        &in_br_slot,
                        &av_neg_slot,
                        &as_init_slot,
                        &br_task_slot,
                        &main_task_slot,
                        &vsr_slot,
                        &nice_slot,
                        &offer_slot,
                        &msis_slot,
                        &labels_slot,
                        &br_slot,
                        &polls_slot,
                    )
                    .await
                    {
                        return;
                    }
                    let act_to_leave = {
                        let mut guard = active_slot.lock().await;
                        if gen_ref.load(std::sync::atomic::Ordering::SeqCst) == expected_gen {
                            guard.take()
                        } else {
                            None
                        }
                    };
                    if let Some(mut act) = act_to_leave {
                        let _ = act.leave().await;
                    }
                    let main_to_leave = {
                        let mut guard = parked_slot.lock().await;
                        if gen_ref.load(std::sync::atomic::Ordering::SeqCst) == expected_gen {
                            guard.take()
                        } else {
                            None
                        }
                    };
                    if let Some(mut main_b) = main_to_leave {
                        let _ = main_b.leave().await;
                    }
                    let mut client_guard = client_slot.lock().await;
                    if gen_ref.load(std::sync::atomic::Ordering::SeqCst) == expected_gen {
                        let _ = client_guard.leave().await;
                    }
                });
            };
            let latest_presentation: Rc<RefCell<Option<conflux_core::PresentationSlide>>> =
                Rc::new(RefCell::new(None));
            let presentation_render_pending = Rc::new(std::cell::Cell::new(false));
            while let Ok(raw_msg) = ui_rx.recv().await {
                let msg = match raw_msg {
                    UiMsg::SessionScoped { session_gen, msg } => {
                        if session_gen
                            != session_gen_for_loop.load(std::sync::atomic::Ordering::SeqCst)
                        {
                            continue;
                        }
                        *msg
                    }
                    other => other,
                };
                match msg {
                    UiMsg::SessionScoped { .. } => {}
                    UiMsg::Quit => {
                        teardown_media(
                            &media,
                            &mic_btn_for_media,
                            &cam_btn_for_media,
                            &share_btn_for_loop,
                            &video_picture,
                            &stage_container,
                            &local_preview_for_loop,
                            &layout_btn_for_loop,
                        );
                        app_for_quit.quit();
                        break;
                    }
                    UiMsg::CapabilitiesUpdated(caps) => {
                        sidebar_dock_for_loop.set_visible(caps.chat);
                        if !caps.chat
                            && sidebar_stack_for_loop.visible_child_name().as_deref()
                                == Some("chat")
                        {
                            sidebar_stack_for_loop.set_visible_child_name("people");
                            sidebar_title_for_loop.set_text(&format!(
                                "Participants ({})",
                                media.borrow().roster_participants.len()
                            ));
                        }
                        chat_recipient_row_for_loop.set_visible(caps.private_chat);
                        mod_controls_bar_for_loop.set_visible(caps.moderator_controls);
                        let mod_changed = can_moderate_for_loop.replace(caps.moderator_controls)
                            != caps.moderator_controls
                            || can_assign_pres_for_loop.replace(caps.assign_presenter)
                                != caps.assign_presenter;
                        can_wb_draw_for_loop.set(caps.whiteboard_draw);
                        if !caps.whiteboard_draw {
                            wb_draw_toggle_for_loop.set_active(false);
                        }
                        let (wb_hidden, popped) = {
                            let m = media.borrow();
                            (m.hide_whiteboard, m.screen_popped_out)
                        };
                        wb_draw_bar_for_loop.set_visible(
                            caps.whiteboard_draw
                                && !wb_hidden
                                && !popped
                                && active_slide_for_loop.borrow().is_some(),
                        );
                        share_btn_for_loop.set_visible(caps.screenshare);
                        reactions_btn_for_loop.set_visible(caps.reactions);
                        hide_wb_check_for_loop.set_visible(caps.presentation_view);
                        breakouts_dock_for_loop.set_visible(caps.breakout_rooms);
                        breakout_controls_for_loop.set_visible(caps.breakout_control);
                        polls_dock_for_loop.set_visible(caps.polls);
                        poll_controls_for_loop.set_visible(caps.polls && caps.poll_control);
                        poll_publish_for_loop.set_visible(caps.poll_publish);
                        poll_cancel_for_loop.set_visible(caps.poll_cancel);
                        raise_hand_for_loop.set_visible(caps.raise_hand);
                        if !caps.breakout_rooms {
                            breakout_banner_for_loop.set_visible(false);
                        }
                        if mod_changed {
                            let local_name = {
                                let m = media.borrow();
                                let n = m.local_display_name.trim();
                                if n.is_empty() {
                                    name_entry_for_media.text().trim().to_string()
                                } else {
                                    n.to_string()
                                }
                            };
                            let meta_snap = media.borrow().participant_meta.clone();
                            let mut child = participants_list.first_child();
                            while let Some(w) = child {
                                let next = w.next_sibling();
                                let pid = w.widget_name().to_string();
                                if let Some((dname, status_lbl, in_lobby)) = meta_snap.get(&pid)
                                    && let Ok(lbr) = w.clone().downcast::<gtk4::ListBoxRow>()
                                {
                                    let rw = make_participant_row(dname, status_lbl);
                                    if caps.moderator_controls
                                        && !dname.trim().eq_ignore_ascii_case(&local_name)
                                    {
                                        attach_moderator_menu(
                                            &rw,
                                            &pid,
                                            *in_lobby,
                                            caps.assign_presenter,
                                            &active_backend_for_loop,
                                            &rt_for_media,
                                            &tx_for_media,
                                        );
                                    }
                                    lbr.set_child(Some(&rw));
                                }
                                child = next;
                            }
                        }
                    }
                    UiMsg::ProtocolBadge(text) => {
                        protocol_badge_for_loop.set_text(&text);
                        if stack.visible_child_name().as_deref() == Some("meeting") {
                            protocol_badge_for_loop.set_visible(!text.is_empty());
                        }
                    }
                    UiMsg::Conference(ev) => match ev {
                        ConferenceEvent::StateChanged(st) => match st {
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
                                    teardown_media(
                                        &media,
                                        &mic_btn_for_media,
                                        &cam_btn_for_media,
                                        &share_btn_for_loop,
                                        &video_picture,
                                        &stage_container,
                                        &local_preview_for_loop,
                                        &layout_btn_for_loop,
                                    );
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
                                let was_lobby =
                                    stack.visible_child_name().as_deref() == Some("lobby");
                                stack.set_visible_child_name("meeting");
                                layout_btn_for_loop.set_visible(true);
                                let (elapsed_badge, start_deferred_webrtc) = {
                                    let mut m = media.borrow_mut();
                                    m.acquire_call_inhibit(&app_for_quit, &window_for_loop);
                                    m.prejoin_video = None;
                                    m.mic_monitor = None;
                                    m.is_reconnecting = false;
                                    m.last_disconnect_error = None;
                                    let start_deferred =
                                        if m.webrtc_media_pending && !m.webrtc_media_started {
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
                                        format!(
                                            "{:02}:{:02}:{:02}",
                                            mins / 60,
                                            mins % 60,
                                            secs % 60
                                        )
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
                                    let start_gen =
                                        gen_check.load(std::sync::atomic::Ordering::SeqCst);
                                    let ws_gen_ref = Arc::clone(&webrtc_start_gen_for_loop);
                                    let my_ws_gen = ws_gen_ref
                                        .fetch_add(1, std::sync::atomic::Ordering::SeqCst)
                                        + 1;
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
                            }
                            ConferenceState::Denied { reason } => {
                                teardown_media(
                                    &media,
                                    &mic_btn_for_media,
                                    &cam_btn_for_media,
                                    &share_btn_for_loop,
                                    &video_picture,
                                    &stage_container,
                                    &local_preview_for_loop,
                                    &layout_btn_for_loop,
                                );
                                cleanup_session_on_exit(true, true);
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
                                    e2ee_entry_for_loop.set_placeholder_text(Some(&tr(
                                        "prejoin.passcode_placeholder",
                                    )));
                                    pp_hint_for_loop
                                        .set_text(&tr("prejoin.passcode_detected_hint"));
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
                                    let disconnect_reason =
                                        media.borrow_mut().last_disconnect_error.take();
                                    teardown_media(
                                        &media,
                                        &mic_btn_for_media,
                                        &cam_btn_for_media,
                                        &share_btn_for_loop,
                                        &video_picture,
                                        &stage_container,
                                        &local_preview_for_loop,
                                        &layout_btn_for_loop,
                                    );
                                    cleanup_session_on_exit(true, true);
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
                                    || status_badge.text().as_str() == "Connecting…"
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
                                teardown_media(
                                    &media,
                                    &mic_btn_for_media,
                                    &cam_btn_for_media,
                                    &share_btn_for_loop,
                                    &video_picture,
                                    &stage_container,
                                    &local_preview_for_loop,
                                    &layout_btn_for_loop,
                                );
                                cleanup_session_on_exit(true, true);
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
                                    e2ee_entry_for_loop.set_placeholder_text(Some(&tr(
                                        "prejoin.passcode_placeholder",
                                    )));
                                    pp_hint_for_loop
                                        .set_text(&tr("prejoin.passcode_detected_hint"));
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
                        },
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
                                if !is_self
                                    && !m.roster_participants.iter().any(|(id, _)| id == &p.id)
                                {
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
                                if let Some(entry) =
                                    m.roster_participants.iter_mut().find(|(id, _)| id == &p.id)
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
                            if newly_raised_hand
                                && !p.display_name.eq_ignore_ascii_case(&local_name)
                            {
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
                            status_pill.set_tooltip_text(Some(&format!(
                                "{presenter_name} is sharing their screen"
                            )));
                        }
                        ConferenceEvent::ScreenShareStopped { presenter_id } => {
                            let stopped_local = {
                                let mut m = media.borrow_mut();
                                let is_local_presenter = presenter_id.is_empty()
                                    || m.self_participant_id.as_deref()
                                        == Some(presenter_id.as_str());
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
                                    let had_fake =
                                        std::mem::replace(&mut m.fake_screen_sharing, false);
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
                                && sidebar_stack_for_loop.visible_child_name().as_deref()
                                    == Some("chat");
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
                            reaction_toast_for_loop
                                .set_text(&format!("{participant_name}  {emoji}"));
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
                                continue;
                            }
                            *active_slide_for_loop.borrow_mut() = Some(slide.clone());
                            let (wb_hidden, popped) = {
                                let m = media.borrow();
                                (m.hide_whiteboard, m.screen_popped_out)
                            };
                            wb_draw_bar_for_loop
                                .set_visible(can_wb_draw_for_loop.get() && !wb_hidden && !popped);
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
                                        || stack_chk.visible_child_name().as_deref()
                                            != Some("meeting")
                                    {
                                        return;
                                    }
                                    if let Some(tex) = render_presentation_slide_texture(&slide) {
                                        video_pic_p.set_paintable(Some(&tex));
                                        let needs_rebuild = {
                                            let mut m = media_p.borrow_mut();
                                            let was_wb = m.rdp_active && m.stage_is_whiteboard;
                                            let new_res =
                                                Some((slide.width as u32, slide.height as u32));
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
                                    let rem_secs = room.remaining_secs.or_else(|| {
                                        (room.duration_secs > 0).then_some(room.duration_secs)
                                    });
                                    let deadline = rem_secs.map(|s| {
                                        now + std::time::Duration::from_secs(u64::from(s))
                                    });
                                    if first_deadline.is_none()
                                        || media.borrow().breakout_active_name.as_deref()
                                            == Some(room.name.as_str())
                                    {
                                        first_deadline = deadline;
                                    }
                                    let rem = rem_secs
                                        .map(|s| {
                                            format!(
                                                "{} left",
                                                format_breakout_countdown(u64::from(s))
                                            )
                                        })
                                        .unwrap_or_else(|| format!("{}m", room.duration_secs / 60));
                                    let meta = Label::builder()
                                        .label(format!(
                                            "{} participants · {rem}",
                                            room.participants.len()
                                        ))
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
                                        let expected_gen =
                                            gen_ref.load(std::sync::atomic::Ordering::SeqCst);
                                        let tx_br = tx_br.clone();
                                        let (done_tx, done_rx) =
                                            tokio::sync::oneshot::channel::<bool>();
                                        rt_br.spawn(async move {
                                            let mut ok = false;
                                            if let Some(ctrl) = br_slot.lock().await.clone() {
                                                match ctrl.join_room(&rid).await {
                                                    Ok(target) => {
                                                        if gen_ref
                                                            .load(std::sync::atomic::Ordering::SeqCst)
                                                            == expected_gen
                                                        {
                                                            let _ = tx_br
                                                                .send(UiMsg::SessionScoped {
                                                                    session_gen: expected_gen,
                                                                    msg: Box::new(
                                                                        UiMsg::SwitchToBreakoutRoom {
                                                                            room_name: target
                                                                                .room_name,
                                                                            join_url: target
                                                                                .join_url,
                                                                        },
                                                                    ),
                                                                })
                                                                .await;
                                                            ok = true;
                                                        }
                                                    }
                                                    Err(e) => {
                                                        error!(error = %e, "Failed to join breakout room");
                                                        if gen_ref
                                                            .load(std::sync::atomic::Ordering::SeqCst)
                                                            == expected_gen
                                                        {
                                                            let _ = tx_br
                                                                .send(UiMsg::SessionScoped {
                                                                    session_gen: expected_gen,
                                                                    msg: Box::new(
                                                                        UiMsg::ActionErrorToast(
                                                                            format!(
                                                                                "Failed to join breakout room: {e}"
                                                                            ),
                                                                        ),
                                                                    ),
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
                                    m.breakout_active_deadline =
                                        m.breakout_timers.first().and_then(|t| t.deadline);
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
                                let total_votes: u32 =
                                    poll.options.iter().map(|o| o.vote_count).sum();
                                let state_lbl = if poll.published {
                                    "Results published"
                                } else if poll.ended {
                                    "Ended"
                                } else {
                                    "Live"
                                };
                                poll_status_for_loop
                                    .set_text(&format!("{state_lbl} · {total_votes} vote(s)"));
                                for opt in poll.options {
                                    let pct = (opt.vote_count * 100)
                                        .checked_div(total_votes)
                                        .unwrap_or(0);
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
                                                    .send(UiMsg::ActionErrorToast(format!(
                                                        "Poll vote failed: {e}"
                                                    )))
                                                    .await;
                                            }
                                        });
                                    });
                                    poll_options_for_loop.append(&vote_btn);
                                }
                                let on_polls = show_sidebar_for_loop.is_active()
                                    && sidebar_stack_for_loop.visible_child_name().as_deref()
                                        == Some("polls");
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
                                poll_status_for_loop
                                    .set_text("Start a poll or wait for the presenter.");
                                let on_polls = show_sidebar_for_loop.is_active()
                                    && sidebar_stack_for_loop.visible_child_name().as_deref()
                                        == Some("polls");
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
                            sidebar_dock_for_loop.set_visible(caps.chat);
                            if !caps.chat
                                && sidebar_stack_for_loop.visible_child_name().as_deref()
                                    == Some("chat")
                            {
                                sidebar_stack_for_loop.set_visible_child_name("people");
                                sidebar_title_for_loop.set_text(&format!(
                                    "Participants ({})",
                                    media.borrow().roster_participants.len()
                                ));
                            }
                            chat_recipient_row_for_loop.set_visible(caps.private_chat);
                            mod_controls_bar_for_loop.set_visible(caps.moderator_controls);
                            let mod_changed = can_moderate_for_loop
                                .replace(caps.moderator_controls)
                                != caps.moderator_controls
                                || can_assign_pres_for_loop.replace(caps.assign_presenter)
                                    != caps.assign_presenter;
                            can_wb_draw_for_loop.set(caps.whiteboard_draw);
                            if !caps.whiteboard_draw {
                                wb_draw_toggle_for_loop.set_active(false);
                            }
                            let (wb_hidden, popped) = {
                                let m = media.borrow();
                                (m.hide_whiteboard, m.screen_popped_out)
                            };
                            wb_draw_bar_for_loop.set_visible(
                                caps.whiteboard_draw
                                    && !wb_hidden
                                    && !popped
                                    && active_slide_for_loop.borrow().is_some(),
                            );
                            if !caps.screenshare {
                                let (stopped_local, cmd_tx_opt, pw_to_hide) = {
                                    let mut m = media.borrow_mut();
                                    let was_sc = m.screencast.take().is_some();
                                    let was_vtx = m.webrtc_screen_tx.take().is_some();
                                    let was_cap = m.screen_capture.take().is_some();
                                    let was_fake =
                                        std::mem::replace(&mut m.fake_screen_sharing, false);
                                    let was_sharing = was_sc || was_vtx || was_cap || was_fake;
                                    if was_sharing {
                                        m.stop_screen_audio();
                                        if was_cap && let Some(h) = m.rdp_task.take() {
                                            h.abort();
                                        }
                                    }
                                    (
                                        was_sharing,
                                        m.webrtc_cmd_tx.clone(),
                                        m.presenter_window.clone(),
                                    )
                                };
                                if stopped_local {
                                    if let Some(cmd_tx) = cmd_tx_opt {
                                        let _ = cmd_tx.try_send(
                                            conflux_core::WebRtcMediaCommand::SetScreenShareActive {
                                                active: false,
                                                width: 0,
                                                height: 0,
                                                has_audio: false,
                                            },
                                        );
                                    }
                                    if let Some(pw) = pw_to_hide {
                                        pw.hide();
                                    }
                                    presenter_dock_for_loop.set_visible(false);
                                    set_dock_btn_state(
                                        &share_btn_for_loop,
                                        "video-display-symbolic",
                                        "Share Screen",
                                        DockStyle::Normal,
                                    );
                                }
                            }
                            share_btn_for_loop.set_visible(caps.screenshare);
                            reactions_btn_for_loop.set_visible(caps.reactions);
                            hide_wb_check_for_loop.set_visible(caps.presentation_view);
                            breakouts_dock_for_loop.set_visible(caps.breakout_rooms);
                            breakout_controls_for_loop.set_visible(caps.breakout_control);
                            polls_dock_for_loop.set_visible(caps.polls);
                            poll_controls_for_loop.set_visible(caps.polls && caps.poll_control);
                            poll_publish_for_loop.set_visible(caps.poll_publish);
                            poll_cancel_for_loop.set_visible(caps.poll_cancel);
                            raise_hand_for_loop.set_visible(caps.raise_hand);
                            if mod_changed {
                                let local_name = {
                                    let m = media.borrow();
                                    let n = m.local_display_name.trim();
                                    if n.is_empty() {
                                        name_entry_for_media.text().trim().to_string()
                                    } else {
                                        n.to_string()
                                    }
                                };
                                let meta_snap = media.borrow().participant_meta.clone();
                                let mut child = participants_list.first_child();
                                while let Some(w) = child {
                                    let next = w.next_sibling();
                                    let pid = w.widget_name().to_string();
                                    if let Some((dname, status_lbl, in_lobby)) = meta_snap.get(&pid)
                                        && let Ok(lbr) = w.clone().downcast::<gtk4::ListBoxRow>()
                                    {
                                        let rw = make_participant_row(dname, status_lbl);
                                        if caps.moderator_controls
                                            && !dname.trim().eq_ignore_ascii_case(&local_name)
                                        {
                                            attach_moderator_menu(
                                                &rw,
                                                &pid,
                                                *in_lobby,
                                                caps.assign_presenter,
                                                &active_backend_for_loop,
                                                &rt_for_media,
                                                &tx_for_media,
                                            );
                                        }
                                        lbr.set_child(Some(&rw));
                                    }
                                    child = next;
                                }
                            }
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
                                    if m.webrtc_screen_audio_mode
                                        == conflux_core::ScreenAudioMode::MixIntoMainAudio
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
                                let my_ws_gen = ws_gen_ref
                                    .fetch_add(1, std::sync::atomic::Ordering::SeqCst)
                                    + 1;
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
                        ConferenceEvent::Error(err) => {
                            error!(%err, "Conference backend error");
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
                                    || (media.borrow().is_reconnecting
                                        && lower.contains("disconnected"));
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
                    },
                    UiMsg::ProbeResult(Ok(summary)) => {
                        join_status.set_text(&summary);
                        join_status.set_visible(true);
                    }
                    UiMsg::ProbeResult(Err(err)) => {
                        join_status.set_text(&format!("Probe failed: {err}"));
                        join_status.set_visible(true);
                    }
                    UiMsg::JoinError(err) => {
                        let already_tried_passcode = passphrase_mode_for_loop.get()
                            == PassphraseMode::Passcode
                            && !e2ee_entry_for_loop.text().trim().is_empty();
                        teardown_media(
                            &media,
                            &mic_btn_for_media,
                            &cam_btn_for_media,
                            &share_btn_for_loop,
                            &video_picture,
                            &stage_container,
                            &local_preview_for_loop,
                            &layout_btn_for_loop,
                        );
                        // Preserve typed E2EE passphrase on transient network/typo errors
                        cleanup_session_on_exit(true, false);
                        *latest_presentation.borrow_mut() = None;
                        stack.set_visible_child_name("join");
                        layout_btn_for_loop.set_visible(false);
                        protocol_badge_for_loop.set_visible(false);
                        protocol_badge_for_loop.set_text("");
                        set_header_status(
                            &status_pill,
                            &status_dot,
                            &status_badge,
                            StatusKind::Off,
                            "Error",
                            &err,
                        );
                        if error_requests_passcode(&err) {
                            passphrase_mode_for_loop.set(PassphraseMode::Passcode);
                            passphrase_label_for_loop.set_text(&tr("prejoin.passcode_required"));
                            e2ee_entry_for_loop
                                .set_placeholder_text(Some(&tr("prejoin.passcode_placeholder")));
                            e2ee_hint_for_loop.set_visible(false);
                            passphrase_box_for_loop.set_visible(true);
                            if already_tried_passcode {
                                e2ee_entry_for_loop.set_text("");
                                join_status.set_text("Incorrect passcode — please try again.");
                            } else {
                                join_status.set_text(&tr("prejoin.passcode_detected_hint"));
                            }
                            e2ee_entry_for_loop.grab_focus();
                        } else {
                            join_status.set_text(&format!("Join failed: {err}"));
                        }
                        join_status.set_visible(true);
                    }
                    UiMsg::MediaStatus(text) => {
                        media.borrow_mut().last_media_detail = text.clone();
                        status_pill.set_tooltip_text(Some(&text));
                    }
                    UiMsg::GalleryStreamAdded(stream) => {
                        if stack.visible_child_name().as_deref() != Some("meeting") {
                            continue;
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
                            continue;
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
                    UiMsg::SwitchToBreakoutRoom {
                        room_name,
                        join_url,
                    } => {
                        if stack.visible_child_name().as_deref() != Some("meeting") {
                            continue;
                        }
                        let safe_url = redact_url_secrets(&join_url);
                        info!(%room_name, join_url = %safe_url, "Switching in-place to breakout room");
                        {
                            let mut m = media.borrow_mut();
                            m.breakout_active_name = Some(room_name.clone());
                            if m.breakout_active_deadline.is_none() {
                                m.breakout_active_deadline =
                                    m.breakout_timers.first().and_then(|t| t.deadline);
                            }
                        }
                        // Snapshot live mute, camera, call timer, and breakout countdown timers
                        // BEFORE `teardown_media` so switching to a breakout room never silently
                        // unmutes, loses an active webcam, resets the call timer, or freezes
                        // breakout countdowns!
                        let (preserve_muted, preserve_cam, preserve_since, preserve_timers) = {
                            let mut m = media.borrow_mut();
                            let muted = m
                                .webrtc_mic
                                .as_ref()
                                .map_or(m.prejoin_join_muted, |w| w.is_muted());
                            let cam = m.webrtc_video_tx.is_some() || m.prejoin_cam_wanted;
                            let since = m.connected_since;
                            let timers = std::mem::take(&mut m.breakout_timers);
                            (muted, cam, since, timers)
                        };
                        breakout_label_for_loop.set_text(&room_name);
                        breakout_banner_for_loop.set_visible(true);
                        teardown_media(
                            &media,
                            &mic_btn_for_media,
                            &cam_btn_for_media,
                            &share_btn_for_loop,
                            &video_picture,
                            &stage_container,
                            &local_preview_for_loop,
                            &layout_btn_for_loop,
                        );
                        {
                            let mut m = media.borrow_mut();
                            m.acquire_call_inhibit(&app_for_quit, &window_for_loop);
                            m.prejoin_join_muted = preserve_muted;
                            m.prejoin_cam_wanted = preserve_cam;
                            m.connected_since = preserve_since;
                            m.breakout_timers = preserve_timers;
                        }
                        prejoin_mic_test_for_loop.set_label(&tr("prejoin.mic_test"));
                        prejoin_mic_bar_for_loop.set_fraction(0.0);
                        test_mic_for_loop.set_label(&tr("settings.test_mic"));
                        mic_bar_for_loop.set_fraction(0.0);
                        *active_slide_for_loop.borrow_mut() = None;
                        wb_draw_toggle_for_loop.set_active(false);
                        wb_draw_bar_for_loop.set_visible(false);
                        popout_check_for_loop.set_active(false);
                        *current_poll_id_for_loop.borrow_mut() = None;
                        media.borrow_mut().has_unread_poll = false;
                        poll_publish_for_loop.set_sensitive(false);
                        poll_cancel_for_loop.set_sensitive(false);
                        poll_question_for_loop.set_text(&tr("polls.no_active"));
                        poll_status_for_loop.set_text(&tr("polls.waiting_hint"));
                        while let Some(child) = poll_options_for_loop.first_child() {
                            poll_options_for_loop.remove(&child);
                        }
                        let on_polls = show_sidebar_for_loop.is_active()
                            && sidebar_stack_for_loop.visible_child_name().as_deref()
                                == Some("polls");
                        set_dock_btn_state(
                            &polls_dock_for_loop,
                            "view-list-symbolic",
                            &tr("dock.polls"),
                            if on_polls {
                                DockStyle::Active
                            } else {
                                DockStyle::Normal
                            },
                        );
                        fn enable_br_buttons(w: &gtk4::Widget) {
                            if let Ok(b) = w.clone().downcast::<gtk4::Button>() {
                                b.set_sensitive(true);
                            }
                            let mut c = w.first_child();
                            while let Some(child) = c {
                                enable_br_buttons(&child);
                                c = child.next_sibling();
                            }
                        }
                        enable_br_buttons(breakouts_list_for_loop.upcast_ref());
                        sync_chat_recipient_dropdown(
                            &chat_recipient_dd_for_loop,
                            &chat_recipients_for_loop,
                            &[],
                            false,
                        );
                        *raised_state_for_loop.borrow_mut() = false;
                        set_dock_btn_state(
                            &raise_hand_for_loop,
                            "conflux-hand-symbolic",
                            "Raise Hand",
                            DockStyle::Normal,
                        );
                        while let Some(child) = participants_list.first_child() {
                            participants_list.remove(&child);
                        }
                        while let Some(child) = chat_list.first_child() {
                            chat_list.remove(&child);
                        }
                        let cur_tab = sidebar_stack_for_loop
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
                            &cur_tab,
                            0,
                            0,
                        );
                        in_breakout_for_loop.store(true, std::sync::atomic::Ordering::SeqCst);
                        let active_slot = Arc::clone(&active_backend_for_loop);
                        let parked_slot = Arc::clone(&parked_main_for_loop);
                        let br_task_slot = Arc::clone(&breakout_task_for_loop);
                        let br_polls_slot = Arc::clone(&active_polls_for_loop);
                        let in_br_flag = Arc::clone(&in_breakout_for_loop);
                        let expected_br_gen =
                            session_gen_for_loop.load(std::sync::atomic::Ordering::SeqCst);
                        let br_gen_ref = Arc::clone(&session_gen_for_loop);
                        let my_br_op_gen = breakout_gen_for_loop
                            .fetch_add(1, std::sync::atomic::Ordering::SeqCst)
                            + 1;
                        let br_op_gen_ref = Arc::clone(&breakout_gen_for_loop);
                        let tx_br = tx_for_media.clone();
                        let display_name = {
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
                        rt_for_media.spawn(async move {
                            if !can_commit_breakout_transition(
                                &br_gen_ref,
                                expected_br_gen,
                                &br_op_gen_ref,
                                my_br_op_gen,
                            ) {
                                return;
                            }
                            // Abort any previous breakout event forwarder
                            if let Some(prev_task) = br_task_slot.lock().await.take() {
                                prev_task.abort();
                            }
                            // Park the main room backend (or leave a previous breakout if hopping rooms)
                            {
                                let mut parked = parked_slot.lock().await;
                                let current = active_slot.lock().await.take();
                                if parked.is_none() {
                                    *parked = current;
                                } else if let Some(mut prev_br) = current {
                                    let _ = prev_br.leave().await;
                                }
                            }
                            if !can_commit_breakout_transition(
                                &br_gen_ref,
                                expected_br_gen,
                                &br_op_gen_ref,
                                my_br_op_gen,
                            ) {
                                return;
                            }
                            let registry = default_registry();
                            match registry.create_backend_for_url(&join_url) {
                                Ok(mut br_backend) => {
                                    let mut rx = br_backend.subscribe();
                                    let tx_ev = tx_br.clone();
                                    let flag = Arc::clone(&in_br_flag);
                                    let fwd_sess_gen = Arc::clone(&br_gen_ref);
                                    let fwd_op_gen = Arc::clone(&br_op_gen_ref);
                                    let fwd = tokio::spawn(async move {
                                        let mut saw_connected = false;
                                        loop {
                                            let ev = match rx.recv().await {
                                                Ok(ev) => ev,
                                                Err(tokio::sync::broadcast::error::RecvError::Lagged(skipped)) => {
                                                    tracing::warn!(skipped, "Breakout room event forwarder lagged");
                                                    continue;
                                                }
                                                Err(tokio::sync::broadcast::error::RecvError::Closed) => break,
                                            };
                                            if !flag.load(std::sync::atomic::Ordering::SeqCst)
                                                || !can_commit_breakout_transition(
                                                    &fwd_sess_gen,
                                                    expected_br_gen,
                                                    &fwd_op_gen,
                                                    my_br_op_gen,
                                                )
                                            {
                                                break;
                                            }
                                            match ev {
                                                ConferenceEvent::StateChanged(ConferenceState::Connected) => {
                                                    saw_connected = true;
                                                    if tx_ev
                                                        .send(UiMsg::SessionScoped {
                                                            session_gen: expected_br_gen,
                                                            msg: Box::new(UiMsg::Conference(
                                                                ConferenceEvent::StateChanged(
                                                                    ConferenceState::Connected,
                                                                ),
                                                            )),
                                                        })
                                                        .await
                                                        .is_err()
                                                    {
                                                        break;
                                                    }
                                                }
                                                ConferenceEvent::StateChanged(ConferenceState::Left)
                                                    if saw_connected =>
                                                {
                                                    let _ = tx_ev
                                                        .send(UiMsg::SessionScoped {
                                                            session_gen: expected_br_gen,
                                                            msg: Box::new(UiMsg::ReturnToMainRoom),
                                                        })
                                                        .await;
                                                    break;
                                                }
                                                ConferenceEvent::StateChanged(
                                                    ConferenceState::Failed(reason)
                                                    | ConferenceState::Denied { reason },
                                                ) => {
                                                    let _ = tx_ev
                                                        .send(UiMsg::SessionScoped {
                                                            session_gen: expected_br_gen,
                                                            msg: Box::new(UiMsg::ActionErrorToast(
                                                                format!(
                                                                    "Breakout room ended: {reason}"
                                                                ),
                                                            )),
                                                        })
                                                        .await;
                                                    let _ = tx_ev
                                                        .send(UiMsg::SessionScoped {
                                                            session_gen: expected_br_gen,
                                                            msg: Box::new(UiMsg::ReturnToMainRoom),
                                                        })
                                                        .await;
                                                    break;
                                                }
                                                ConferenceEvent::StateChanged(
                                                    ConferenceState::Connecting
                                                    | ConferenceState::InLobby
                                                    | ConferenceState::Idle
                                                    | ConferenceState::Left,
                                                ) => {}
                                                // Keep main-room breakout controls & banner authoritative
                                                ConferenceEvent::BreakoutRoomsUpdated(_)
                                                | ConferenceEvent::CapabilitiesChanged(_) => {}
                                                other => {
                                                    if tx_ev
                                                        .send(UiMsg::SessionScoped {
                                                            session_gen: expected_br_gen,
                                                            msg: Box::new(UiMsg::Conference(other)),
                                                        })
                                                        .await
                                                        .is_err()
                                                    {
                                                        break;
                                                    }
                                                }
                                            }
                                        }
                                    });
                                    let fwd_abort = fwd.abort_handle();
                                    if let Some(prev) = br_task_slot.lock().await.replace(fwd) {
                                        prev.abort();
                                    }
                                    if let Err(e) = br_backend.join(&join_url, &display_name).await {
                                        fwd_abort.abort();
                                        if can_commit_breakout_transition(
                                            &br_gen_ref,
                                            expected_br_gen,
                                            &br_op_gen_ref,
                                            my_br_op_gen,
                                        ) {
                                            error!(error = %e, "Failed to connect to breakout room; returning to main room");
                                            let _ = tx_br
                                                .send(UiMsg::SessionScoped {
                                                    session_gen: expected_br_gen,
                                                    msg: Box::new(UiMsg::ActionErrorToast(format!(
                                                        "Failed to join breakout room: {e}"
                                                    ))),
                                                })
                                                .await;
                                            let _ = tx_br
                                                .send(UiMsg::SessionScoped {
                                                    session_gen: expected_br_gen,
                                                    msg: Box::new(UiMsg::ReturnToMainRoom),
                                                })
                                                .await;
                                        }
                                        return;
                                    }
                                    if !can_commit_breakout_transition(
                                        &br_gen_ref,
                                        expected_br_gen,
                                        &br_op_gen_ref,
                                        my_br_op_gen,
                                    ) {
                                        fwd_abort.abort();
                                        let _ = br_backend.leave().await;
                                        return;
                                    }
                                    *br_polls_slot.lock().await = br_backend.polls();
                                    *active_slot.lock().await = Some(br_backend);
                                }
                                Err(e) => {
                                    error!(error = %e, "Unsupported breakout room URL; returning to main room");
                                    if can_commit_breakout_transition(
                                        &br_gen_ref,
                                        expected_br_gen,
                                        &br_op_gen_ref,
                                        my_br_op_gen,
                                    ) {
                                        let _ = tx_br
                                            .send(UiMsg::SessionScoped {
                                                session_gen: expected_br_gen,
                                                msg: Box::new(UiMsg::ActionErrorToast(format!(
                                                    "Failed to join breakout room: {e}"
                                                ))),
                                            })
                                            .await;
                                        let _ = tx_br
                                            .send(UiMsg::SessionScoped {
                                                session_gen: expected_br_gen,
                                                msg: Box::new(UiMsg::ReturnToMainRoom),
                                            })
                                            .await;
                                    }
                                }
                            }
                        });
                    }
                    UiMsg::ReturnToMainRoom => {
                        breakout_banner_for_loop.set_visible(false);
                        media.borrow_mut().breakout_active_name = None;
                        if stack.visible_child_name().as_deref() != Some("meeting") {
                            in_breakout_for_loop.store(false, std::sync::atomic::Ordering::SeqCst);
                            continue;
                        }
                        if !in_breakout_for_loop.swap(false, std::sync::atomic::Ordering::SeqCst) {
                            continue;
                        }
                        info!("Returning from breakout room to main room");
                        let (preserve_muted, preserve_cam, preserve_since, preserve_timers) = {
                            let mut m = media.borrow_mut();
                            let muted = m
                                .webrtc_mic
                                .as_ref()
                                .map_or(m.prejoin_join_muted, |w| w.is_muted());
                            let cam = m.webrtc_video_tx.is_some() || m.prejoin_cam_wanted;
                            let since = m.connected_since;
                            let timers = std::mem::take(&mut m.breakout_timers);
                            (muted, cam, since, timers)
                        };
                        teardown_media(
                            &media,
                            &mic_btn_for_media,
                            &cam_btn_for_media,
                            &share_btn_for_loop,
                            &video_picture,
                            &stage_container,
                            &local_preview_for_loop,
                            &layout_btn_for_loop,
                        );
                        // Keep `webrtc_media_started = true`, restore live mute + camera state (`C2`),
                        // preserve `connected_since` and `breakout_timers` so the call timer and
                        // sidebar breakout countdowns keep running, and re-acquire screen-sleep
                        // inhibition since we are still in the call.
                        {
                            let mut m = media.borrow_mut();
                            m.acquire_call_inhibit(&app_for_quit, &window_for_loop);
                            m.webrtc_media_started = true;
                            m.prejoin_join_muted = preserve_muted;
                            m.prejoin_cam_wanted = preserve_cam;
                            m.connected_since =
                                Some(preserve_since.unwrap_or_else(std::time::Instant::now));
                            m.breakout_timers = preserve_timers;
                            m.breakout_active_deadline = None;
                        }
                        prejoin_mic_test_for_loop.set_label(&tr("prejoin.mic_test"));
                        prejoin_mic_bar_for_loop.set_fraction(0.0);
                        test_mic_for_loop.set_label(&tr("settings.test_mic"));
                        mic_bar_for_loop.set_fraction(0.0);
                        *active_slide_for_loop.borrow_mut() = None;
                        wb_draw_toggle_for_loop.set_active(false);
                        wb_draw_bar_for_loop.set_visible(false);
                        popout_check_for_loop.set_active(false);
                        *current_poll_id_for_loop.borrow_mut() = None;
                        media.borrow_mut().has_unread_poll = false;
                        poll_publish_for_loop.set_sensitive(false);
                        poll_cancel_for_loop.set_sensitive(false);
                        poll_question_for_loop.set_text(&tr("polls.no_active"));
                        poll_status_for_loop.set_text(&tr("polls.waiting_hint"));
                        while let Some(child) = poll_options_for_loop.first_child() {
                            poll_options_for_loop.remove(&child);
                        }
                        let on_polls = show_sidebar_for_loop.is_active()
                            && sidebar_stack_for_loop.visible_child_name().as_deref()
                                == Some("polls");
                        set_dock_btn_state(
                            &polls_dock_for_loop,
                            "view-list-symbolic",
                            &tr("dock.polls"),
                            if on_polls {
                                DockStyle::Active
                            } else {
                                DockStyle::Normal
                            },
                        );
                        fn enable_br_buttons(w: &gtk4::Widget) {
                            if let Ok(b) = w.clone().downcast::<gtk4::Button>() {
                                b.set_sensitive(true);
                            }
                            let mut c = w.first_child();
                            while let Some(child) = c {
                                enable_br_buttons(&child);
                                c = child.next_sibling();
                            }
                        }
                        enable_br_buttons(breakouts_list_for_loop.upcast_ref());
                        sync_chat_recipient_dropdown(
                            &chat_recipient_dd_for_loop,
                            &chat_recipients_for_loop,
                            &[],
                            false,
                        );
                        *raised_state_for_loop.borrow_mut() = false;
                        set_dock_btn_state(
                            &raise_hand_for_loop,
                            "conflux-hand-symbolic",
                            "Raise Hand",
                            DockStyle::Normal,
                        );
                        while let Some(child) = participants_list.first_child() {
                            participants_list.remove(&child);
                        }
                        while let Some(child) = chat_list.first_child() {
                            chat_list.remove(&child);
                        }
                        let ret_tab = sidebar_stack_for_loop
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
                            &ret_tab,
                            0,
                            0,
                        );
                        // Re-enable any breakout room "Join" buttons that were disabled on click
                        fn enable_all_buttons(w: &gtk4::Widget) {
                            if let Ok(b) = w.clone().downcast::<gtk4::Button>() {
                                b.set_sensitive(true);
                            }
                            let mut c = w.first_child();
                            while let Some(child) = c {
                                enable_all_buttons(&child);
                                c = child.next_sibling();
                            }
                        }
                        enable_all_buttons(breakouts_list_for_loop.upcast_ref());
                        let active_slot = Arc::clone(&active_backend_for_loop);
                        let parked_slot = Arc::clone(&parked_main_for_loop);
                        let br_task_slot = Arc::clone(&breakout_task_for_loop);
                        let br_ctrl_slot = Arc::clone(&active_breakouts_for_loop);
                        let ret_polls_slot = Arc::clone(&active_polls_for_loop);
                        let expected_ret_gen =
                            session_gen_for_loop.load(std::sync::atomic::Ordering::SeqCst);
                        let ret_gen_ref = Arc::clone(&session_gen_for_loop);
                        let my_ret_op_gen = breakout_gen_for_loop
                            .fetch_add(1, std::sync::atomic::Ordering::SeqCst)
                            + 1;
                        let ret_op_gen_ref = Arc::clone(&breakout_gen_for_loop);
                        let ret_ws_gen_ref = Arc::clone(&webrtc_start_gen_for_loop);
                        let my_ret_ws_gen =
                            ret_ws_gen_ref.fetch_add(1, std::sync::atomic::Ordering::SeqCst) + 1;
                        let tx_ret = tx_for_media.clone();
                        rt_for_media.spawn(async move {
                            if !can_commit_breakout_transition(
                                &ret_gen_ref,
                                expected_ret_gen,
                                &ret_op_gen_ref,
                                my_ret_op_gen,
                            ) {
                                return;
                            }
                            if let Some(h) = br_task_slot.lock().await.take() {
                                h.abort();
                            }
                            if let Some(mut br_backend) = active_slot.lock().await.take() {
                                let _ = br_backend.leave().await;
                            }
                            if let Some(mut main_backend) = parked_slot.lock().await.take() {
                                if !can_commit_breakout_transition(
                                    &ret_gen_ref,
                                    expected_ret_gen,
                                    &ret_op_gen_ref,
                                    my_ret_op_gen,
                                ) {
                                    if ret_gen_ref.load(std::sync::atomic::Ordering::SeqCst)
                                        == expected_ret_gen
                                    {
                                        *parked_slot.lock().await = Some(main_backend);
                                    } else {
                                        let _ = main_backend.leave().await;
                                    }
                                    return;
                                }
                                for p in main_backend.participants().await {
                                    if !can_commit_breakout_transition(
                                        &ret_gen_ref,
                                        expected_ret_gen,
                                        &ret_op_gen_ref,
                                        my_ret_op_gen,
                                    ) {
                                        if ret_gen_ref.load(std::sync::atomic::Ordering::SeqCst)
                                            == expected_ret_gen
                                        {
                                            *parked_slot.lock().await = Some(main_backend);
                                        } else {
                                            let _ = main_backend.leave().await;
                                        }
                                        return;
                                    }
                                    let _ = tx_ret
                                        .send(UiMsg::SessionScoped {
                                            session_gen: expected_ret_gen,
                                            msg: Box::new(UiMsg::Conference(
                                                ConferenceEvent::ParticipantJoined(p),
                                            )),
                                        })
                                        .await;
                                }
                                if let Some(pres) = main_backend.presentation()
                                    && let Ok(Some(slide)) = pres.current_slide().await
                                {
                                    if !can_commit_breakout_transition(
                                        &ret_gen_ref,
                                        expected_ret_gen,
                                        &ret_op_gen_ref,
                                        my_ret_op_gen,
                                    ) {
                                        if ret_gen_ref.load(std::sync::atomic::Ordering::SeqCst)
                                            == expected_ret_gen
                                        {
                                            *parked_slot.lock().await = Some(main_backend);
                                        } else {
                                            let _ = main_backend.leave().await;
                                        }
                                        return;
                                    }
                                    let _ = tx_ret
                                        .send(UiMsg::SessionScoped {
                                            session_gen: expected_ret_gen,
                                            msg: Box::new(UiMsg::Conference(
                                                ConferenceEvent::PresentationUpdated(slide),
                                            )),
                                        })
                                        .await;
                                }
                                let mut media_res = main_backend.start_webrtc_media().await;
                                if media_res.is_err()
                                    && can_commit_breakout_transition(
                                        &ret_gen_ref,
                                        expected_ret_gen,
                                        &ret_op_gen_ref,
                                        my_ret_op_gen,
                                    )
                                {
                                    tokio::time::sleep(std::time::Duration::from_millis(400)).await;
                                    if can_commit_breakout_transition(
                                        &ret_gen_ref,
                                        expected_ret_gen,
                                        &ret_op_gen_ref,
                                        my_ret_op_gen,
                                    ) {
                                        media_res = main_backend.start_webrtc_media().await;
                                    }
                                }
                                if !can_commit_breakout_transition(
                                    &ret_gen_ref,
                                    expected_ret_gen,
                                    &ret_op_gen_ref,
                                    my_ret_op_gen,
                                ) {
                                    if let Ok(Some(bridge)) = media_res {
                                        let _ = bridge
                                            .cmd_tx
                                            .try_send(conflux_core::WebRtcMediaCommand::Close);
                                    }
                                    if ret_gen_ref.load(std::sync::atomic::Ordering::SeqCst)
                                        == expected_ret_gen
                                    {
                                        *parked_slot.lock().await = Some(main_backend);
                                    } else {
                                        let _ = main_backend.leave().await;
                                    }
                                    return;
                                }
                                match media_res {
                                    Ok(Some(bridge)) => {
                                        let _ = tx_ret
                                            .send(UiMsg::WebRtcMediaReady {
                                                start_gen: my_ret_ws_gen,
                                                bridge,
                                            })
                                            .await;
                                    }
                                    Ok(None) => {
                                        let _ = tx_ret
                                            .send(UiMsg::WebRtcMediaFailed { start_gen: my_ret_ws_gen })
                                            .await;
                                    }
                                    Err(e) => {
                                        tracing::warn!(error = %e, "Failed to restart main-room media after returning from breakout");
                                        let _ = tx_ret
                                            .send(UiMsg::WebRtcMediaFailed { start_gen: my_ret_ws_gen })
                                            .await;
                                    }
                                }
                                *ret_polls_slot.lock().await = main_backend.polls();
                                *active_slot.lock().await = Some(main_backend);
                            }
                            if can_commit_breakout_transition(
                                &ret_gen_ref,
                                expected_ret_gen,
                                &ret_op_gen_ref,
                                my_ret_op_gen,
                            ) && let Some(ctrl) = br_ctrl_slot.lock().await.clone()
                            {
                                let _ = ctrl.leave_room().await;
                            }
                        });
                    }
                    UiMsg::WebRtcMediaReady {
                        start_gen,
                        mut bridge,
                    } => {
                        let cur_gen =
                            webrtc_start_gen_for_loop.load(std::sync::atomic::Ordering::SeqCst);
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
                            continue;
                        }
                        let (
                            join_muted,
                            cam_wanted,
                            mic_dev,
                            spk_dev,
                            audio_dsp_handle,
                            echo_probe,
                        ) = {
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
                                reaction_toast_for_loop
                                    .set_text(&format!("Microphone unavailable: {e}"));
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
                        let _ =
                            bridge
                                .cmd_tx
                                .try_send(conflux_core::WebRtcMediaCommand::SetMicMuted(
                                    effective_mic_muted,
                                ));

                        let initial_codec = *bridge.negotiated_video_codec.borrow();
                        let initial_sim_rids = bridge.negotiated_simulcast_rids.borrow().clone();
                        let mut codec_rx = bridge.negotiated_video_codec.clone();
                        let mut sim_rids_rx = bridge.negotiated_simulcast_rids.clone();
                        let mut cur_spk_dev = spk_dev;
                        let rx_session_gen =
                            session_gen_for_loop.load(std::sync::atomic::Ordering::SeqCst);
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
                                    Err(tokio::sync::broadcast::error::RecvError::Lagged(
                                        skipped,
                                    )) => {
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
                            m.webrtc_sfu_subscribed_mask =
                                Some(bridge.sfu_subscribed_simulcast_mask);
                            let e2ee_active = bridge.e2ee.as_ref().is_some_and(|c| c.is_enabled());
                            m.webrtc_e2ee = bridge.e2ee;
                            e2ee_badge_for_loop.set_visible(
                                e2ee_active
                                    && stack.visible_child_name().as_deref() == Some("meeting"),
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
                        let cur_gen =
                            webrtc_start_gen_for_loop.load(std::sync::atomic::Ordering::SeqCst);
                        if start_gen != cur_gen {
                            continue;
                        }
                        let cur_page = stack.visible_child_name();
                        if cur_page.as_deref() != Some("meeting") {
                            let mut m = media.borrow_mut();
                            m.webrtc_media_started = false;
                            if cur_page.as_deref() == Some("lobby") {
                                m.webrtc_media_pending = true;
                            }
                            continue;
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
                            continue;
                        };
                        if stack.visible_child_name().as_deref() != Some("meeting") {
                            continue;
                        }
                        let Some(stride_u32) = frame.width.checked_mul(4) else {
                            continue;
                        };
                        let stride = stride_u32 as usize;
                        let Some(expected_bytes) = stride.checked_mul(frame.height as usize) else {
                            continue;
                        };
                        if frame.width == 0
                            || frame.height == 0
                            || frame.rgba.len() < expected_bytes
                        {
                            continue;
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
                            continue;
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
                    } => {
                        if stack.visible_child_name().as_deref() != Some("meeting") {
                            continue;
                        }
                        let mut m = media.borrow_mut();
                        m.audio_endpoint = Some((local_rx_port, remote_tx_port, remote_key));
                        let join_muted = m.prejoin_join_muted;
                        let cfg = SrtpEndpointConfig {
                            local_bind_port: local_rx_port,
                            remote_host: "127.0.0.1".into(),
                            remote_port: remote_tx_port,
                            local_key: m.local_srtp_key.raw,
                            remote_key,
                        };
                        match SrtpAudioTransport::new_with_devices_and_dsp(
                            &cfg,
                            false,
                            m.selected_mic.as_deref(),
                            m.selected_speaker.as_deref(),
                            Arc::clone(&m.audio_dsp),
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
                                    status_pill
                                        .set_tooltip_text(Some("Connected (Live ICE/SRTP Audio)"));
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
                        video_quality,
                    } => {
                        if stack.visible_child_name().as_deref() != Some("meeting") {
                            continue;
                        }
                        let want_cam = {
                            let mut m = media.borrow_mut();
                            m.video_tx_port = Some(remote_tx_port);
                            m.video_payload_type = u32::from(payload_type);
                            m.srtp_video_quality = video_quality;
                            let cfg = SrtpEndpointConfig {
                                local_bind_port: local_rx_port,
                                remote_host: "127.0.0.1".into(),
                                remote_port: remote_tx_port,
                                local_key: m.local_video_srtp_key.raw,
                                remote_key,
                            };
                            match MultiStreamVideoReceiver::new(
                                &cfg,
                                i32::from(payload_type),
                                false,
                            ) {
                                Ok((rx, mut stream_rx)) => {
                                    if let Err(e) = rx.start() {
                                        error!(error = %e, "Failed to start multi-stream SRTP video receiver");
                                    } else {
                                        m.srtp_video_rx = Some(rx);
                                        let tx = tx_for_media.clone();
                                        rt_for_media.spawn(async move {
                                            while let Some(stream) = stream_rx.recv().await {
                                                if tx
                                                    .send(UiMsg::GalleryStreamAdded(stream))
                                                    .await
                                                    .is_err()
                                                {
                                                    break;
                                                }
                                            }
                                        });
                                        status_pill.set_tooltip_text(Some(
                                            "Connected (Live ICE/SRTP Gallery Video)",
                                        ));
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
                            continue;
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
                                    crate::presenter_window::show_presenter_window_deferred(
                                        &media, false,
                                    );
                                }
                                Err(e) => {
                                    error!(error = %e, "WebRTC PipeWire screen share start failed");
                                    let toast_gen = reaction_gen_for_loop.get().wrapping_add(1);
                                    reaction_gen_for_loop.set(toast_gen);
                                    reaction_toast_for_loop
                                        .set_text(&format!("Screen capture failed: {e}"));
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
                            continue;
                        }
                        if active_backend_for_loop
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
                            continue;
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
                                status_pill.set_tooltip_text(Some(&format!(
                                    "Sharing screen ({share_w}x{share_h})"
                                )));
                                crate::presenter_window::show_presenter_window_deferred(
                                    &media, false,
                                );
                                let c = Arc::clone(&client_for_media);
                                let offer_slot = Arc::clone(&as_offer_for_media);
                                let rx_slot = Arc::clone(&sharer_rx_for_media);
                                let tx = tx_for_media.clone();
                                rt_for_media.spawn(async move {
                                    let _ = c.lock().await.stop_application_sharing().await;
                                    tokio::time::sleep(std::time::Duration::from_millis(300)).await;
                                    *rx_slot.lock().await = Some((frame_rx, share_w, share_h));
                                    match c
                                        .lock()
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
                                                .send(UiMsg::MediaStatus(format!(
                                                    "Screen Share Failed: {e}"
                                                )))
                                                .await;
                                        }
                                    }
                                });
                            }
                            Err(e) => {
                                error!(error = %e, "PipeWire RGBA screen capture init failed");
                                let toast_gen = reaction_gen_for_loop.get().wrapping_add(1);
                                reaction_gen_for_loop.set(toast_gen);
                                reaction_toast_for_loop
                                    .set_text(&format!("Screen capture failed: {e}"));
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
                            continue;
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
                    UiMsg::ChatSendFailed { text, error } => {
                        if stack.visible_child_name().as_deref() != Some("meeting") {
                            continue;
                        }
                        let current = chat_buf_for_loop
                            .text(
                                &chat_buf_for_loop.start_iter(),
                                &chat_buf_for_loop.end_iter(),
                                false,
                            )
                            .to_string();
                        if current.trim().is_empty() {
                            chat_buf_for_loop.set_text(&text);
                        }
                        let now_hhmm = chrono::Local::now().format("%H:%M").to_string();
                        append_chat_row_capped(
                            &chat_list,
                            &make_system_divider(
                                &format!("Message failed to send: {error}"),
                                &now_hhmm,
                            ),
                            MAX_CHAT_ROWS,
                        );
                        let scroll_c = chat_scroll_for_loop.clone();
                        glib::idle_add_local_once(move || {
                            let adj = scroll_c.vadjustment();
                            adj.set_value(adj.upper() - adj.page_size());
                        });
                    }
                    UiMsg::RaiseHandFailed { reverted_to, error } => {
                        if stack.visible_child_name().as_deref() != Some("meeting") {
                            continue;
                        }
                        *raised_state_for_loop.borrow_mut() = reverted_to;
                        if reverted_to {
                            set_dock_btn_state(
                                &raise_hand_for_loop,
                                "conflux-hand-symbolic",
                                "Lower Hand",
                                DockStyle::Active,
                            );
                        } else {
                            set_dock_btn_state(
                                &raise_hand_for_loop,
                                "conflux-hand-symbolic",
                                "Raise Hand",
                                DockStyle::Normal,
                            );
                        }
                        let toast_gen = reaction_gen_for_loop.get().wrapping_add(1);
                        reaction_gen_for_loop.set(toast_gen);
                        reaction_toast_for_loop.set_text(&format!("Raise hand failed: {error}"));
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
                    UiMsg::ActionErrorToast(msg) => {
                        let toast_gen = reaction_gen_for_loop.get().wrapping_add(1);
                        reaction_gen_for_loop.set(toast_gen);
                        reaction_toast_for_loop.set_text(&msg);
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
                    UiMsg::BreakoutBroadcastFailed { text, error } => {
                        if stack.visible_child_name().as_deref() != Some("meeting") {
                            continue;
                        }
                        if br_broadcast_entry_for_loop.text().trim().is_empty() {
                            br_broadcast_entry_for_loop.set_text(&text);
                        }
                        let toast_gen = reaction_gen_for_loop.get().wrapping_add(1);
                        reaction_gen_for_loop.set(toast_gen);
                        reaction_toast_for_loop.set_text(&format!("Broadcast failed: {error}"));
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
                    UiMsg::PollCreateFailed { question, error } => {
                        if stack.visible_child_name().as_deref() != Some("meeting") {
                            continue;
                        }
                        if poll_question_entry_for_loop.text().trim().is_empty() {
                            poll_question_entry_for_loop.set_text(&question);
                        }
                        let toast_gen = reaction_gen_for_loop.get().wrapping_add(1);
                        reaction_gen_for_loop.set(toast_gen);
                        reaction_toast_for_loop.set_text(&format!("Failed to start poll: {error}"));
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
                    UiMsg::Meeting(ev) => match ev {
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
                                    teardown_media(
                                        &media,
                                        &mic_btn_for_media,
                                        &cam_btn_for_media,
                                        &share_btn_for_loop,
                                        &video_picture,
                                        &stage_container,
                                        &local_preview_for_loop,
                                        &layout_btn_for_loop,
                                    );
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
                                    let was_in_lobby =
                                        stack.visible_child_name().as_deref() == Some("lobby");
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
                                        format!(
                                            "{:02}:{:02}:{:02}",
                                            mins / 60,
                                            mins % 60,
                                            secs % 60
                                        )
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
                                teardown_media(
                                    &media,
                                    &mic_btn_for_media,
                                    &cam_btn_for_media,
                                    &share_btn_for_loop,
                                    &video_picture,
                                    &stage_container,
                                    &local_preview_for_loop,
                                    &layout_btn_for_loop,
                                );
                                let was_in_meeting =
                                    stack.visible_child_name().as_deref() == Some("meeting");
                                cleanup_session_on_exit(true, true);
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
                                    let disconnect_reason =
                                        media.borrow_mut().last_disconnect_error.take();
                                    teardown_media(
                                        &media,
                                        &mic_btn_for_media,
                                        &cam_btn_for_media,
                                        &share_btn_for_loop,
                                        &video_picture,
                                        &stage_container,
                                        &local_preview_for_loop,
                                        &layout_btn_for_loop,
                                    );
                                    cleanup_session_on_exit(true, true);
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
                                    || matches!(
                                        status_badge.text().as_str(),
                                        "Resolving..." | "Joining..."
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
                            MeetingState::Disconnected => {
                                teardown_media(
                                    &media,
                                    &mic_btn_for_media,
                                    &cam_btn_for_media,
                                    &share_btn_for_loop,
                                    &video_picture,
                                    &stage_container,
                                    &local_preview_for_loop,
                                    &layout_btn_for_loop,
                                );
                                cleanup_session_on_exit(true, true);
                                *latest_presentation.borrow_mut() = None;
                                set_header_status(
                                    &status_pill,
                                    &status_dot,
                                    &status_badge,
                                    StatusKind::Off,
                                    "Disconnected",
                                    "Connection lost",
                                );
                                join_status
                                    .set_text("Connection lost — click Join Now to reconnect.");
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
                            let added_roster = if !p.display_name.eq_ignore_ascii_case(&local_name)
                            {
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
                                let row_inner =
                                    make_participant_row(&p.display_name, &format!("{:?}", p.role));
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
                                    &make_system_divider(
                                        &format!("{} joined", p.display_name),
                                        &now_hhmm,
                                    ),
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
                                        lbr.set_child(Some(&make_participant_row(
                                            &p.display_name,
                                            &status_lbl,
                                        )));
                                    }
                                    break;
                                }
                                child = next;
                            }
                            if p.audio_muted {
                                let cleared = {
                                    let mut m = media.borrow_mut();
                                    if m.active_speaker_name.as_deref()
                                        == Some(p.display_name.as_str())
                                    {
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
                                let name =
                                    display_name.unwrap_or_else(|| format!("Participant {msi}"));
                                // Skip our own local video MSI so we don't subscribe to ourselves
                                if name.eq_ignore_ascii_case(&local_name) {
                                    continue;
                                }
                                let tiles_changed = {
                                    let mut m = media.borrow_mut();
                                    if !active {
                                        let before = m.remote_tiles.len();
                                        m.remote_tiles.retain(|t| t.ssrc != msi);
                                        m.pinned_ssrcs.retain(|&s| s != msi);
                                        m.remote_tiles.len() != before
                                    } else if let Some(tile) =
                                        m.remote_tiles.iter_mut().find(|t| t.ssrc == msi)
                                    {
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
                            let is_self =
                                chat.is_self || chat.sender_name.eq_ignore_ascii_case(&local_name);
                            if !is_self {
                                let mut m = media.borrow_mut();
                                if m.typing_users.remove(&chat.sender_name).is_some() {
                                    update_typing_label(&typing_label_for_loop, &m.typing_users);
                                }
                            }
                            let time_str = chat.timestamp.format("%H:%M").to_string();
                            let row =
                                make_chat_bubble(&chat.sender_name, &chat.text, &time_str, is_self);
                            append_chat_row_capped(&chat_list, &row, MAX_CHAT_ROWS);
                            let sc = chat_scroll_for_loop.clone();
                            glib::idle_add_local_once(move || {
                                let vadj = sc.vadjustment();
                                vadj.set_value((vadj.upper() - vadj.page_size()).max(0.0));
                            });
                            if !is_self {
                                let sidebar_open = sidebar_for_loop.is_visible();
                                let on_chat_tab =
                                    sidebar_stack_for_loop.visible_child_name().as_deref()
                                        == Some("chat");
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
                                info!(
                                    "Ignoring mid-call renegotiation SDP answer (active SRTP bridges preserved)"
                                );
                                continue;
                            }
                            let nice_slot = Arc::clone(&nice_for_media);
                            let tx = tx_for_media.clone();
                            let fallback_port = media.borrow().local_audio_port;
                            let local_vkey_raw = media.borrow().local_video_srtp_key.raw;
                            let msis_for_av = Arc::clone(&msis_for_media);
                            let slot_labels_for_av = Arc::clone(&slot_labels_for_media);
                            let vsr_slot = Arc::clone(&vsr_task_for_media);
                            let srtp_gen =
                                session_gen_for_loop.load(std::sync::atomic::Ordering::SeqCst);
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
                                    if let Some(prev) =
                                        std::mem::replace(&mut *vsr_slot.lock().await, res.vsr_task)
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
                                &make_system_divider(
                                    &format!("{presenter_name} started sharing"),
                                    &now_hhmm,
                                ),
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
                                (m.screencast.is_some()
                                    || m.screen_capture.is_some()
                                    || m.fake_screen_sharing)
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
                                status_pill.set_tooltip_text(Some(&format!(
                                    "Viewing {presenter_name}'s screen"
                                )));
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
                                    && let Ok(o) = c.lock().await.start_application_sharing().await {
                                        info!("GTK4 sent addApplicationSharing viewer offer on ScreenShareStarted");
                                        *offer_slot.lock().await = Some(o);
                                    }
                            });
                        }
                        MeetingEvent::ScreenShareStopped { .. } => {
                            let now_hhmm = chrono::Local::now().format("%H:%M").to_string();
                            chat_list
                                .append(&make_system_divider("Screen sharing stopped", &now_hhmm));
                            let _ = tx_for_media.try_send(UiMsg::RdpScreenStopped);
                        }
                        MeetingEvent::ApplicationSharingNegotiated { sdp_answer } => {
                            if media.borrow().rdp_task.is_some() {
                                info!(
                                    "Ignoring duplicate/renegotiation ApplicationSharing SDP answer"
                                );
                                continue;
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
                                let sharer_src =
                                    if offer.role == AppSharingRole::Sharer {
                                        rx_slot.lock().await.take().map(
                                            |(frame_rx, width, height)| SharerFrameSource {
                                                frame_rx,
                                                width,
                                                height,
                                            },
                                        )
                                    } else {
                                        None
                                    };
                                let (viewer_tx, mut viewer_rx) =
                                    tokio::sync::mpsc::channel::<RdpFrame>(8);
                                let tx_fwd = tx.clone();
                                // Latest-only coalescing slot so stale 8.3 MB RDP frames are dropped
                                // immediately instead of queuing unboundedly in `ui_tx`.
                                let latest_slot: Arc<std::sync::Mutex<Option<RdpFrame>>> =
                                    Arc::new(std::sync::Mutex::new(None));
                                let pending_flag =
                                    Arc::new(std::sync::atomic::AtomicBool::new(false));
                                let fwd = tokio::spawn(async move {
                                    while let Some(frame) = viewer_rx.recv().await {
                                        if let Ok(mut g) = latest_slot.lock() {
                                            *g = Some(frame);
                                        }
                                        if !pending_flag
                                            .swap(true, std::sync::atomic::Ordering::AcqRel)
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
                                if let Err(e) = run_appsharing_session(
                                    c,
                                    offer,
                                    &sdp_answer,
                                    sharer_src,
                                    Some(viewer_tx),
                                )
                                .await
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
                    },
                }
            }
        });
    }

    // --- Button Handlers ---
    // Wire Raise Hand dock button (capability-driven via MeetingBackend::set_raise_hand)
    {
        let backend_slot = Arc::clone(&active_backend);
        let rt_c = Arc::clone(&rt);
        let tx_rh = ui_tx.clone();
        let raised_state = Rc::clone(&raised_state);
        let btn_c = raise_hand_btn.clone();
        raise_hand_btn.connect_clicked(move |_| {
            let next = {
                let mut r = raised_state.borrow_mut();
                *r = !*r;
                *r
            };
            if next {
                set_dock_btn_state(
                    &btn_c,
                    "conflux-hand-symbolic",
                    "Lower Hand",
                    DockStyle::Active,
                );
            } else {
                set_dock_btn_state(
                    &btn_c,
                    "conflux-hand-symbolic",
                    "Raise Hand",
                    DockStyle::Normal,
                );
            }
            let backend_slot = Arc::clone(&backend_slot);
            let tx_rh = tx_rh.clone();
            rt_c.spawn(async move {
                if let Some(backend) = backend_slot.lock().await.as_ref()
                    && let Err(e) = backend.set_raise_hand(next).await
                {
                    error!(error = %e, "Failed to toggle raise hand");
                    let _ = tx_rh
                        .send(UiMsg::RaiseHandFailed {
                            reverted_to: !next,
                            error: e.to_string(),
                        })
                        .await;
                }
            });
        });
    }

    // Wire Breakouts dock button & moderator breakout controls (protocol-agnostic via BreakoutController)
    {
        let sidebar = sidebar.clone();
        let sidebar_stack = sidebar_stack.clone();
        let sidebar_title = sidebar_title.clone();
        let show_sidebar_check = show_sidebar_check.clone();
        let chat_dock_c = sidebar_dock_btn.clone();
        let people_dock_c = people_dock_btn.clone();
        let breakouts_btn_c = breakouts_dock_btn.clone();
        let polls_btn_c = polls_dock_btn.clone();
        let media_c = Rc::clone(&media);
        breakouts_dock_btn.connect_clicked(move |_| {
            let currently_open = show_sidebar_check.is_active()
                && sidebar_stack.visible_child_name().as_deref() == Some("breakouts");
            if currently_open {
                show_sidebar_check.set_active(false);
            } else {
                sidebar_stack.set_visible_child_name("breakouts");
                if !show_sidebar_check.is_active() {
                    show_sidebar_check.set_active(true);
                } else {
                    let (count, unread) = {
                        let m = media_c.borrow();
                        (m.roster_participants.len(), m.unread_chat_count)
                    };
                    sync_drawer_ui(
                        &sidebar,
                        &sidebar_stack,
                        &sidebar_title,
                        &chat_dock_c,
                        &people_dock_c,
                        true,
                        "breakouts",
                        count,
                        unread,
                    );
                    sidebar_title.set_text(&tr("sidebar.breakouts_title"));
                    set_dock_btn_state(
                        &breakouts_btn_c,
                        "view-grid-symbolic",
                        &tr("dock.rooms"),
                        DockStyle::Active,
                    );
                    let has_unread_poll = media_c.borrow().has_unread_poll;
                    let polls_lbl = if has_unread_poll {
                        "Polls •".to_string()
                    } else {
                        tr("dock.polls")
                    };
                    set_dock_btn_state(
                        &polls_btn_c,
                        "view-list-symbolic",
                        &polls_lbl,
                        if has_unread_poll {
                            DockStyle::Unread
                        } else {
                            DockStyle::Normal
                        },
                    );
                }
            }
        });
    }
    {
        let br_slot = Arc::clone(&active_breakouts);
        let count_spin = breakout_room_count_spin.clone();
        let media_br = Rc::clone(&media);
        let rt_c = Arc::clone(&rt);
        let tx_err = ui_tx.clone();
        breakout_create_btn.connect_clicked(move |_| {
            let room_count = count_spin.value_as_int().clamp(1, 24) as u32;
            let duration_minutes = media_br
                .borrow()
                .settings
                .breakout_default_minutes
                .clamp(1, 180);
            let br_slot = Arc::clone(&br_slot);
            let tx_err = tx_err.clone();
            rt_c.spawn(async move {
                if let Some(ctrl) = br_slot.lock().await.clone()
                    && let Err(e) = ctrl
                        .create_rooms(CreateBreakoutRoomsRequest {
                            room_count,
                            duration_minutes,
                            free_join: true,
                            record: false,
                            room_names: Vec::new(),
                            assignments: vec![],
                        })
                        .await
                {
                    error!(error = %e, "Failed to create breakout rooms");
                    let _ = tx_err
                        .send(UiMsg::ActionErrorToast(format!(
                            "Failed to create breakout rooms: {e}"
                        )))
                        .await;
                }
            });
        });
    }
    {
        let br_slot = Arc::clone(&active_breakouts);
        let rt_c = Arc::clone(&rt);
        let tx_err = ui_tx.clone();
        breakout_close_all_btn.connect_clicked(move |_| {
            let br_slot = Arc::clone(&br_slot);
            let tx_err = tx_err.clone();
            rt_c.spawn(async move {
                if let Some(ctrl) = br_slot.lock().await.clone()
                    && let Err(e) = ctrl.close_all_rooms().await
                {
                    error!(error = %e, "Failed to close breakout rooms");
                    let _ = tx_err
                        .send(UiMsg::ActionErrorToast(format!(
                            "Failed to close breakout rooms: {e}"
                        )))
                        .await;
                }
            });
        });
    }
    {
        let br_slot = Arc::clone(&active_breakouts);
        let in_br = Arc::clone(&in_breakout_mode);
        let tx_ret = ui_tx.clone();
        let rt_c = Arc::clone(&rt);
        breakout_leave_btn.connect_clicked(move |_| {
            let br_slot = Arc::clone(&br_slot);
            let in_br = Arc::clone(&in_br);
            let tx_ret = tx_ret.clone();
            rt_c.spawn(async move {
                if in_br.load(std::sync::atomic::Ordering::SeqCst) {
                    let _ = tx_ret.send(UiMsg::ReturnToMainRoom).await;
                } else if let Some(ctrl) = br_slot.lock().await.clone()
                    && let Err(e) = ctrl.leave_room().await
                {
                    error!(error = %e, "Failed to leave breakout room");
                    let _ = tx_ret
                        .send(UiMsg::ActionErrorToast(format!(
                            "Failed to leave breakout room: {e}"
                        )))
                        .await;
                }
            });
        });
    }
    {
        let br_slot = Arc::clone(&active_breakouts);
        let entry = breakout_broadcast_entry.clone();
        let tx_bc = ui_tx.clone();
        let rt_c = Arc::clone(&rt);
        breakout_broadcast_btn.connect_clicked(move |_| {
            let msg = entry.text().to_string();
            if msg.trim().is_empty() {
                return;
            }
            entry.set_text("");
            let br_slot = Arc::clone(&br_slot);
            let tx_bc = tx_bc.clone();
            rt_c.spawn(async move {
                if let Some(ctrl) = br_slot.lock().await.clone()
                    && let Err(e) = ctrl.send_broadcast_message(&msg).await
                {
                    error!(error = %e, "Failed to broadcast to breakouts");
                    let _ = tx_bc
                        .send(UiMsg::BreakoutBroadcastFailed {
                            text: msg,
                            error: e.to_string(),
                        })
                        .await;
                }
            });
        });
        let bc_btn_enter = breakout_broadcast_btn.clone();
        breakout_broadcast_entry.connect_activate(move |_| {
            bc_btn_enter.emit_clicked();
        });
    }

    // Wire Polls dock button & moderator quick-poll controls (protocol-agnostic via PollController)
    {
        let sidebar = sidebar.clone();
        let sidebar_stack = sidebar_stack.clone();
        let sidebar_title = sidebar_title.clone();
        let show_sidebar_check = show_sidebar_check.clone();
        let chat_dock_c = sidebar_dock_btn.clone();
        let people_dock_c = people_dock_btn.clone();
        let breakouts_btn_c = breakouts_dock_btn.clone();
        let polls_btn_c = polls_dock_btn.clone();
        let media_c = Rc::clone(&media);
        polls_dock_btn.connect_clicked(move |_| {
            let currently_open = show_sidebar_check.is_active()
                && sidebar_stack.visible_child_name().as_deref() == Some("polls");
            if currently_open {
                show_sidebar_check.set_active(false);
            } else {
                sidebar_stack.set_visible_child_name("polls");
                media_c.borrow_mut().has_unread_poll = false;
                if !show_sidebar_check.is_active() {
                    show_sidebar_check.set_active(true);
                } else {
                    let (count, unread) = {
                        let m = media_c.borrow();
                        (m.roster_participants.len(), m.unread_chat_count)
                    };
                    sync_drawer_ui(
                        &sidebar,
                        &sidebar_stack,
                        &sidebar_title,
                        &chat_dock_c,
                        &people_dock_c,
                        true,
                        "polls",
                        count,
                        unread,
                    );
                    sidebar_title.set_text(&tr("sidebar.polls_title"));
                    set_dock_btn_state(
                        &breakouts_btn_c,
                        "view-grid-symbolic",
                        &tr("dock.rooms"),
                        DockStyle::Normal,
                    );
                    set_dock_btn_state(
                        &polls_btn_c,
                        "view-list-symbolic",
                        &tr("dock.polls"),
                        DockStyle::Active,
                    );
                }
            }
        });
    }
    {
        let polls_slot = Arc::clone(&active_polls);
        let entry = poll_question_entry.clone();
        let tx_pc = ui_tx.clone();
        let rt_c = Arc::clone(&rt);
        poll_start_yn_btn.connect_clicked(move |_| {
            let q = entry.text().trim().to_string();
            let question = if q.is_empty() {
                "Ready to proceed?".to_string()
            } else {
                entry.set_text("");
                q
            };
            let polls_slot = Arc::clone(&polls_slot);
            let tx_pc = tx_pc.clone();
            rt_c.spawn(async move {
                if let Some(ctrl) = polls_slot.lock().await.clone()
                    && let Err(e) = ctrl
                        .create_poll(&question, vec!["Yes".into(), "No".into()])
                        .await
                {
                    error!(error = %e, "Failed to start poll");
                    let _ = tx_pc
                        .send(UiMsg::PollCreateFailed {
                            question,
                            error: e.to_string(),
                        })
                        .await;
                }
            });
        });
        let poll_start_enter = poll_start_yn_btn.clone();
        poll_question_entry.connect_activate(move |_| {
            poll_start_enter.emit_clicked();
        });
    }
    {
        let polls_slot = Arc::clone(&active_polls);
        let poll_id_ref = Rc::clone(&current_poll_id);
        let tx_pp = ui_tx.clone();
        let rt_c = Arc::clone(&rt);
        poll_publish_btn.connect_clicked(move |_| {
            let Some(pid) = poll_id_ref.borrow().clone() else {
                return;
            };
            let polls_slot = Arc::clone(&polls_slot);
            let tx_pp = tx_pp.clone();
            rt_c.spawn(async move {
                if let Some(ctrl) = polls_slot.lock().await.clone()
                    && let Err(e) = ctrl.publish_results(&pid).await
                {
                    error!(error = %e, "Failed to publish poll results");
                    let _ = tx_pp
                        .send(UiMsg::ActionErrorToast(format!("Publish poll failed: {e}")))
                        .await;
                }
            });
        });
    }
    {
        let polls_slot = Arc::clone(&active_polls);
        let tx_px = ui_tx.clone();
        let rt_c = Arc::clone(&rt);
        poll_cancel_btn.connect_clicked(move |_| {
            let polls_slot = Arc::clone(&polls_slot);
            let tx_px = tx_px.clone();
            rt_c.spawn(async move {
                if let Some(ctrl) = polls_slot.lock().await.clone()
                    && let Err(e) = ctrl.cancel_poll().await
                {
                    error!(error = %e, "Failed to end poll");
                    let _ = tx_px
                        .send(UiMsg::ActionErrorToast(format!("End poll failed: {e}")))
                        .await;
                }
            });
        });
    }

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
        let rebuild_rooms_j = Rc::clone(&rebuild_rooms);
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
            rebuild_rooms_j();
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
        let client = Arc::clone(&client);
        let backend_slot = Arc::clone(&active_backend);
        let rt_chat = Arc::clone(&rt);
        let chat_buf_for_send = chat_buffer.clone();
        let chat_dd_for_send = chat_recipient_dropdown.clone();
        let chat_recips_for_send = Rc::clone(&chat_recipients);
        let chat_list_for_send = chat_list.clone();
        let tx_for_chat = ui_tx.clone();
        let send_action = move || {
            let text = chat_buf_for_send
                .text(
                    &chat_buf_for_send.start_iter(),
                    &chat_buf_for_send.end_iter(),
                    false,
                )
                .to_string();
            if text.trim().is_empty() {
                return;
            }
            let selected_recipient_id = {
                let idx = chat_dd_for_send.selected() as usize;
                chat_recips_for_send
                    .borrow()
                    .get(idx)
                    .and_then(|(id, _)| id.clone())
            };
            // Privacy guard: block sending if the previously selected DM recipient has left
            if selected_recipient_id.as_deref() == Some(DEPARTED_RECIPIENT_SENTINEL) {
                let now_hhmm = chrono::Local::now().format("%H:%M").to_string();
                append_chat_row_capped(
                    &chat_list_for_send,
                    &make_system_divider(
                        "Private recipient has left — select a new recipient before sending",
                        &now_hhmm,
                    ),
                    MAX_CHAT_ROWS,
                );
                return;
            }
            chat_buf_for_send.set_text("");
            let client = Arc::clone(&client);
            let backend_slot = Arc::clone(&backend_slot);
            let tx_chat = tx_for_chat.clone();
            rt_chat.spawn(async move {
                if let Some(backend) = backend_slot.lock().await.as_ref() {
                    let res = if let Some(ref rec_id) = selected_recipient_id {
                        backend.send_private_chat(rec_id, &text).await
                    } else {
                        backend.send_chat(&text).await
                    };
                    if let Err(e) = res {
                        error!(error = %e, "Failed to send chat via backend");
                        let _ = tx_chat
                            .send(UiMsg::ChatSendFailed {
                                text,
                                error: e.to_string(),
                            })
                            .await;
                    }
                    return;
                }
                let guard = client.lock().await;
                if let Err(e) = guard.send_chat(&text).await {
                    error!(error = %e, "Failed to send chat");
                    let _ = tx_chat
                        .send(UiMsg::ChatSendFailed {
                            text,
                            error: e.to_string(),
                        })
                        .await;
                }
            });
        };
        let send_click = send_action.clone();
        chat_send_btn.connect_clicked(move |_| send_click());

        // Wire quick emoji reaction popover buttons (auto-dismiss popover after selection)
        for (emoji, btn) in reaction_buttons {
            let backend_r = Arc::clone(&active_backend);
            let tx_r = ui_tx.clone();
            let rt_r = Arc::clone(&rt);
            let reactions_pop_btn = reactions_btn.clone();
            btn.connect_clicked(move |_| {
                reactions_pop_btn.popdown();
                let b = Arc::clone(&backend_r);
                let tx_r = tx_r.clone();
                let em = emoji.clone();
                rt_r.spawn(async move {
                    if let Some(backend) = b.lock().await.as_ref()
                        && let Err(e) = backend.send_reaction(&em).await
                    {
                        error!(error = %e, "Failed to send reaction");
                        let _ = tx_r
                            .send(UiMsg::ActionErrorToast(format!(
                                "Failed to send reaction: {e}"
                            )))
                            .await;
                    }
                });
            });
        }

        // Wire Moderator "Mute All" button
        {
            let backend_m = Arc::clone(&active_backend);
            let tx_m = ui_tx.clone();
            let rt_m = Arc::clone(&rt);
            mod_mute_all_btn.connect_clicked(move |_| {
                let b = Arc::clone(&backend_m);
                let tx_m = tx_m.clone();
                rt_m.spawn(async move {
                    if let Some(backend) = b.lock().await.as_ref()
                        && let Some(mod_ctl) = backend.moderation()
                        && let Err(e) = mod_ctl.mute_all(true).await
                    {
                        error!(error = %e, "Moderator mute_all failed");
                        let _ = tx_m
                            .send(UiMsg::ActionErrorToast(format!("Mute All failed: {e}")))
                            .await;
                    }
                });
            });
        }

        // Wire Presenter Interactive Whiteboard Drawing toolbar & drag gesture
        {
            let wb_colors = [
                ("● Red", conflux_core::WhiteboardColor::RED),
                ("● Blue", conflux_core::WhiteboardColor::BLUE),
                ("● Black", conflux_core::WhiteboardColor::BLACK),
            ];
            let color_idx_btn = Rc::clone(&wb_color_idx);
            wb_color_btn.connect_clicked(move |btn| {
                let next = (color_idx_btn.get() + 1) % wb_colors.len();
                color_idx_btn.set(next);
                btn.set_label(wb_colors[next].0);
            });

            let slide_for_clear = Rc::clone(&active_slide_for_draw);
            let backend_clear = Arc::clone(&active_backend);
            let tx_clear = ui_tx.clone();
            let rt_clear = Arc::clone(&rt);
            wb_clear_btn.connect_clicked(move |_| {
                let info = slide_for_clear.borrow().as_ref().map(|sl| {
                    let ids: Vec<String> = sl.annotations.iter().map(|a| a.id.clone()).collect();
                    (sl.page_id.clone(), ids)
                });
                if let Some((page_id, ids)) = info
                    && !ids.is_empty()
                {
                    let b = Arc::clone(&backend_clear);
                    let tx_clear = tx_clear.clone();
                    rt_clear.spawn(async move {
                        if let Some(backend) = b.lock().await.as_ref()
                            && let Some(wb) = backend.whiteboard()
                            && let Err(e) = wb.delete_annotations(&page_id, ids).await
                        {
                            error!(error = %e, "Failed to clear whiteboard annotations");
                            let _ = tx_clear
                                .send(UiMsg::ActionErrorToast(format!(
                                    "Clear whiteboard failed: {e}"
                                )))
                                .await;
                        }
                    });
                }
            });

            let drag = gtk4::GestureDrag::new();
            let stroke_pts: Rc<RefCell<Vec<(f64, f64)>>> = Rc::new(RefCell::new(Vec::new()));
            let stroke_origin: Rc<RefCell<(f64, f64)>> = Rc::new(RefCell::new((0.0, 0.0)));
            let draw_toggle_b = wb_draw_toggle_btn.clone();
            let can_draw_b = Rc::clone(&can_whiteboard_draw);
            let media_draw_b = Rc::clone(&media);
            let vid_pic_b = video_picture.clone();
            let pts_begin = Rc::clone(&stroke_pts);
            let orig_begin = Rc::clone(&stroke_origin);
            drag.connect_drag_begin(move |_, sx, sy| {
                pts_begin.borrow_mut().clear();
                if !draw_toggle_b.is_active()
                    || !can_draw_b.get()
                    || media_draw_b.borrow().hide_whiteboard
                {
                    return;
                }
                let w = vid_pic_b.width().max(1) as f64;
                let h = vid_pic_b.height().max(1) as f64;
                *orig_begin.borrow_mut() = (sx, sy);
                pts_begin
                    .borrow_mut()
                    .push(crate::presentation::map_widget_point_to_whiteboard(
                        sx, sy, w, h,
                    ));
            });
            let draw_toggle_u = wb_draw_toggle_btn.clone();
            let can_draw_u = Rc::clone(&can_whiteboard_draw);
            let media_draw_u = Rc::clone(&media);
            let vid_pic_u = video_picture.clone();
            let pts_upd = Rc::clone(&stroke_pts);
            let orig_upd = Rc::clone(&stroke_origin);
            drag.connect_drag_update(move |_, ox, oy| {
                if !draw_toggle_u.is_active()
                    || !can_draw_u.get()
                    || media_draw_u.borrow().hide_whiteboard
                {
                    return;
                }
                let (sx, sy) = *orig_upd.borrow();
                let w = vid_pic_u.width().max(1) as f64;
                let h = vid_pic_u.height().max(1) as f64;
                let mut pts = pts_upd.borrow_mut();
                if pts.len() < 512 {
                    pts.push(crate::presentation::map_widget_point_to_whiteboard(
                        sx + ox,
                        sy + oy,
                        w,
                        h,
                    ));
                }
            });
            let draw_toggle_e = wb_draw_toggle_btn.clone();
            let can_draw_e = Rc::clone(&can_whiteboard_draw);
            let media_draw_e = Rc::clone(&media);
            let slide_end = Rc::clone(&active_slide_for_draw);
            let pts_end = Rc::clone(&stroke_pts);
            let color_idx_end = Rc::clone(&wb_color_idx);
            let backend_draw = Arc::clone(&active_backend);
            let tx_draw = ui_tx.clone();
            let rt_draw = Arc::clone(&rt);
            drag.connect_drag_end(move |_, _, _| {
                if !draw_toggle_e.is_active()
                    || !can_draw_e.get()
                    || media_draw_e.borrow().hide_whiteboard
                {
                    return;
                }
                let points = std::mem::take(&mut *pts_end.borrow_mut());
                if points.len() < 2 {
                    return;
                }
                let Some(page_id) = slide_end.borrow().as_ref().map(|s| s.page_id.clone()) else {
                    return;
                };
                let color = match color_idx_end.get() % 3 {
                    1 => conflux_core::WhiteboardColor::BLUE,
                    2 => conflux_core::WhiteboardColor::BLACK,
                    _ => conflux_core::WhiteboardColor::RED,
                };
                static WB_STROKE_SEQ: std::sync::atomic::AtomicU64 =
                    std::sync::atomic::AtomicU64::new(1);
                let stroke_seq = WB_STROKE_SEQ.fetch_add(1, std::sync::atomic::Ordering::Relaxed);
                let shape = conflux_core::WhiteboardShape {
                    id: format!(
                        "shape:conflux-{}-{stroke_seq}",
                        chrono::Utc::now().timestamp_millis()
                    ),
                    color,
                    stroke_width: 3.5,
                    kind: conflux_core::WhiteboardShapeKind::Polyline { points },
                };
                let b = Arc::clone(&backend_draw);
                let tx_draw = tx_draw.clone();
                rt_draw.spawn(async move {
                    if let Some(backend) = b.lock().await.as_ref()
                        && let Some(wb) = backend.whiteboard()
                        && let Err(e) = wb.submit_annotation(&page_id, shape).await
                    {
                        error!(error = %e, "Failed to submit whiteboard drawing stroke");
                        let _ = tx_draw
                            .send(UiMsg::ActionErrorToast(format!(
                                "Whiteboard stroke failed: {e}"
                            )))
                            .await;
                    }
                });
            });
            video_picture.add_controller(drag);
        }

        // Enter sends immediately; Shift+Enter inserts a newline in the multi-line composer.
        let chat_key = EventControllerKey::new();
        chat_key.connect_key_pressed(move |_, key, _, mods| {
            if (key == gdk::Key::Return || key == gdk::Key::KP_Enter)
                && !mods.contains(gdk::ModifierType::SHIFT_MASK)
            {
                send_action();
                return glib::Propagation::Stop;
            }
            glib::Propagation::Proceed
        });
        chat_view.add_controller(chat_key);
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

    let wire_leave = |btn: &Button| {
        let client = Arc::clone(&client);
        let active_backend = Arc::clone(&active_backend);
        let parked_main = Arc::clone(&parked_main_backend);
        let in_br = Arc::clone(&in_breakout_mode);
        let main_task = Arc::clone(&main_event_task);
        let br_task = Arc::clone(&breakout_event_task);
        let raised_state = Rc::clone(&raised_state);
        let raise_hand_btn = raise_hand_btn.clone();
        let prog_layout_leave = Rc::clone(&programmatic_layout);
        let fullscreen_check = fullscreen_check.clone();
        let popout_screen_check = popout_screen_check.clone();
        let typing_label = typing_label.clone();
        let breakouts_list = breakouts_list.clone();
        let chat_buffer = chat_buffer.clone();
        let prejoin_picture = prejoin_picture.clone();
        let prejoin_placeholder = prejoin_placeholder.clone();
        let prejoin_cam_btn = prejoin_cam_btn.clone();
        let test_mic_btn = test_mic_btn.clone();
        let mic_level_bar_leave = mic_level_bar.clone();
        let active_breakouts = Arc::clone(&active_breakouts);
        let active_polls = Arc::clone(&active_polls);
        let current_poll_id = Rc::clone(&current_poll_id);
        let protocol_badge = protocol_badge.clone();
        let e2ee_badge_leave = e2ee_badge.clone();
        let diag_hud_chk_leave = diagnostics_hud_check.clone();
        let prejoin_mic_test_leave = prejoin_mic_test_btn.clone();
        let prejoin_mic_bar_leave = prejoin_mic_bar.clone();
        let poll_question_label = poll_question_label.clone();
        let poll_status_label = poll_status_label.clone();
        let poll_options_box = poll_options_box.clone();
        let poll_publish_leave = poll_publish_btn.clone();
        let poll_cancel_leave = poll_cancel_btn.clone();
        let polls_dock_btn = polls_dock_btn.clone();
        let breakouts_dock_btn = breakouts_dock_btn.clone();
        let sidebar_leave = sidebar.clone();
        let sidebar_stack_leave = sidebar_stack.clone();
        let sidebar_title_leave = sidebar_title.clone();
        let sidebar_dock_leave = sidebar_dock_btn.clone();
        let people_dock_leave = people_dock_btn.clone();
        let show_sidebar_leave = show_sidebar_check.clone();
        let wb_draw_bar_leave = whiteboard_draw_bar.clone();
        let wb_draw_toggle_leave = wb_draw_toggle_btn.clone();
        let app_leave = app.clone();
        let rt = Arc::clone(&rt);
        let media = Rc::clone(&media);
        let stack = stack.clone();
        let status_pill = status_pill.clone();
        let status_dot = status_dot.clone();
        let status_badge = status_badge.clone();
        let video_picture = video_picture.clone();
        let stage_container = stage_container.clone();
        let layout_btn = layout_btn.clone();
        let gallery_mode_btn = gallery_mode_btn.clone();
        let active_video_msis = Arc::clone(&active_video_msis);
        let nice_ice = Arc::clone(&nice_ice);
        let app_sharing_offer = Arc::clone(&app_sharing_offer);
        let slot_labels = Arc::clone(&slot_labels);
        let vsr_task = Arc::clone(&vsr_task);
        let av_neg_leave = Arc::clone(&av_neg_task);
        let as_init_leave = Arc::clone(&as_init_task);
        let pending_leave_slot = Arc::clone(&pending_leave_task);
        let rebuild_rooms_leave = Rc::clone(&rebuild_rooms);
        let local_preview_picture = local_preview_picture.clone();
        let local_preview_frame = local_preview_frame.clone();
        let participants_list = participants_list.clone();
        let chat_list = chat_list.clone();
        let mic_btn = mic_btn.clone();
        let speaker_btn = speaker_btn.clone();
        let cam_btn = cam_btn.clone();
        let share_btn = share_btn.clone();
        let presenter_dock_leave = presenter_dock_btn.clone();
        let breakout_banner_leave = breakout_active_banner.clone();
        let session_gen_leave = Arc::clone(&session_gen);
        let sfb_gen_leave = Arc::clone(&sfb_active_gen);
        let breakout_gen_leave = Arc::clone(&breakout_gen);
        let webrtc_start_task_leave = Arc::clone(&webrtc_start_task);
        let webrtc_start_gen_leave = Arc::clone(&webrtc_start_gen);
        let e2ee_entry_leave = e2ee_entry.clone();
        let active_slide_leave = Rc::clone(&active_slide_for_draw);
        let chat_recipients_leave = Rc::clone(&chat_recipients);
        let chat_recipient_dd_leave = chat_recipient_dropdown.clone();
        let can_moderate_leave = Rc::clone(&can_moderate);
        let can_assign_pres_leave = Rc::clone(&can_assign_presenter);
        let can_wb_draw_leave = Rc::clone(&can_whiteboard_draw);
        let join_status_leave = join_status.clone();
        let join_btn_leave = join_btn.clone();
        let join_in_flight_leave = Rc::clone(&join_in_flight);
        let test_vid_btn_leave = test_video_btn.clone();
        let test_vid_prev_leave = test_video_preview.clone();
        let speaker_mode_leave = speaker_mode_btn.clone();
        let top_strip_mode_leave = top_strip_btn.clone();
        let side_by_side_mode_leave = side_by_side_btn.clone();
        let focus_mode_leave = focus_mode_btn.clone();
        btn.connect_clicked(move |_| {
            join_in_flight_leave.set(false);
            join_btn_leave.set_sensitive(true);
            join_btn_leave.set_label(&tr("prejoin.join_now"));
            join_status_leave.set_visible(false);
            join_status_leave.set_text("");
            session_gen_leave.fetch_add(1, std::sync::atomic::Ordering::SeqCst);
            sfb_gen_leave.store(0, std::sync::atomic::Ordering::SeqCst);
            breakout_gen_leave.fetch_add(1, std::sync::atomic::Ordering::SeqCst);
            webrtc_start_gen_leave.fetch_add(1, std::sync::atomic::Ordering::SeqCst);
            if let Ok(mut g) = webrtc_start_task_leave.lock()
                && let Some(h) = g.take()
            {
                h.abort();
            }
            conflux_media::set_global_e2ee_passphrase(None);
            e2ee_entry_leave.set_text("");
            *active_slide_leave.borrow_mut() = None;
            can_moderate_leave.set(false);
            can_assign_pres_leave.set(false);
            can_wb_draw_leave.set(false);
            sync_chat_recipient_dropdown(
                &chat_recipient_dd_leave,
                &chat_recipients_leave,
                &[],
                false,
            );
            stack.set_visible_child_name("join");
            layout_btn.set_visible(false);
            protocol_badge.set_visible(false);
            protocol_badge.set_text("");
            e2ee_badge_leave.set_visible(false);
            e2ee_badge_leave.set_text(&format!("🔒 {}", tr("hud.e2ee_on")));
            e2ee_badge_leave.set_tooltip_text(Some(&tr("prejoin.e2ee_active_hint")));
            test_vid_prev_leave.set_paintable(None::<&gdk::Paintable>);
            test_vid_prev_leave.set_visible(false);
            test_vid_btn_leave.set_label(&tr("settings.test_video"));
            diag_hud_chk_leave.set_active(false);
            prejoin_mic_test_leave.set_label(&tr("prejoin.mic_test"));
            prejoin_mic_bar_leave.set_fraction(0.0);
            breakout_banner_leave.set_visible(false);
            *raised_state.borrow_mut() = false;
            set_dock_btn_state(
                &raise_hand_btn,
                "conflux-hand-symbolic",
                "Raise Hand",
                DockStyle::Normal,
            );
            fullscreen_check.set_active(false);
            popout_screen_check.set_active(false);
            typing_label.set_visible(false);
            typing_label.set_text("");
            chat_buffer.set_text("");
            prejoin_picture.set_paintable(None::<&gdk::Paintable>);
            prejoin_placeholder.set_visible(true);
            set_dock_btn_state(
                &prejoin_cam_btn,
                "camera-disabled-symbolic",
                &tr("prejoin.camera_off"),
                DockStyle::Danger,
            );
            test_mic_btn.set_label(&tr("settings.test_mic"));
            mic_level_bar_leave.set_fraction(0.0);
            rebuild_rooms_leave();
            *current_poll_id.borrow_mut() = None;
            poll_publish_leave.set_sensitive(false);
            poll_publish_leave.set_visible(true);
            poll_cancel_leave.set_sensitive(false);
            poll_cancel_leave.set_visible(true);
            share_btn.set_visible(true);
            poll_question_label.set_text("No active poll");
            poll_status_label.set_text("Start a poll or wait for the presenter.");
            while let Some(child) = poll_options_box.first_child() {
                poll_options_box.remove(&child);
            }
            set_dock_btn_state(
                &polls_dock_btn,
                "view-list-symbolic",
                "Polls",
                DockStyle::Normal,
            );
            breakouts_dock_btn.remove_css_class("active");
            polls_dock_btn.remove_css_class("active");
            show_sidebar_leave.set_active(false);
            wb_draw_toggle_leave.set_active(false);
            wb_draw_bar_leave.set_visible(false);
            sync_drawer_ui(
                &sidebar_leave,
                &sidebar_stack_leave,
                &sidebar_title_leave,
                &sidebar_dock_leave,
                &people_dock_leave,
                false,
                "chat",
                0,
                0,
            );
            set_header_status(
                &status_pill,
                &status_dot,
                &status_badge,
                StatusKind::Off,
                "Ready",
                "Left meeting",
            );
            let (popout_to_close, pw_to_hide) = {
                let mut m = media.borrow_mut();
                m.release_call_inhibit(&app_leave);
                m.audio = None;
                m.srtp_audio = None;
                m.srtp_video_tx = None;
                m.srtp_video_rx = None;
                m.remote_tiles.clear();
                m.last_viewport_reports.clear();
                m.roster_participants.clear();
                m.participant_meta.clear();
                m.self_participant_id = None;
                m.has_unread_poll = false;
                m.pinned_ssrcs.clear();
                m.raised_hands.clear();
                let restored_layout = LayoutMode::from_key(&m.settings.default_layout);
                m.layout_mode = restored_layout;
                m.prejoin_join_muted = m.settings.join_muted;
                m.video_tx_port = None;
                m.video = None;
                m.screencast = None;
                m.screen_capture = None;
                m.fake_screen_sharing = false;
                m.app_sharing_started = false;
                m.av_started = false;
                m.sdp_version = 1;
                m.local_srtp_key = SrtpKeyMaterial::generate();
                m.local_video_srtp_key = SrtpKeyMaterial::generate();
                m.rdp_active = false;
                m.stage_is_whiteboard = false;
                if let Some(cmd_tx) = m.webrtc_cmd_tx.take() {
                    let _ = cmd_tx.try_send(conflux_core::WebRtcMediaCommand::Close);
                }
                m.webrtc_outbound_tx = None;
                m.webrtc_keyframe_flag = None;
                m.webrtc_screen_keyframe_flag = None;
                m.webrtc_quality = None;
                m.webrtc_sfu_subscribed_mask = None;
                m.webrtc_e2ee = None;
                m.srtp_video_quality = None;
                m.webrtc_mic = None;
                m.webrtc_video_tx = None;
                m.webrtc_screen_tx = None;
                m.webrtc_simulcast_rids.clear();
                m.webrtc_video_codec = conflux_media::VideoCodec::Vp8;
                m.webrtc_echo_probe = None;
                m.webrtc_screen_audio_mode = conflux_core::ScreenAudioMode::DedicatedTrack;
                m.stop_screen_audio();
                m.webrtc_speaker_dev_tx = None;
                m.webrtc_speaker_muted
                    .store(false, std::sync::atomic::Ordering::Relaxed);
                m.webrtc_media_started = false;
                m.webrtc_media_pending = false;
                m.prejoin_cam_wanted = false;
                m.screen_popped_out = false;
                m.breakout_timers.clear();
                m.breakout_active_name = None;
                m.breakout_active_deadline = None;
                m.is_reconnecting = false;
                m.last_disconnect_error = None;
                m.e2ee_mismatch_warned = false;
                m.settings_test_video = None;
                if let Some(h) = m.webrtc_rx_task.take() {
                    h.abort();
                }
                if let Some(h) = m.webrtc_speakers_task.take() {
                    h.abort();
                }
                m.audio_endpoint = None;
                m.unread_chat_count = 0;
                m.active_speaker_name = None;
                m.connected_since = None;
                m.prejoin_video = None;
                m.mic_monitor = None;
                m.screen_zoom = 1.0;
                m.rdp_resolution = None;
                m.ptt_active = false;
                m.typing_users.clear();
                m.last_typing_sent = None;
                m.last_media_detail = "Not connected".into();
                if let Some(h) = m.rdp_task.take() {
                    h.abort();
                }
                (m.popout_window.take(), m.presenter_window.clone())
            };
            if let Some(pw) = pw_to_hide {
                pw.hide();
            }
            presenter_dock_leave.set_visible(false);
            if let Some(w) = popout_to_close {
                w.set_child(None::<&gtk4::Widget>);
                w.destroy();
            }
            video_picture.set_paintable(None::<&gdk::Paintable>);
            clear_slide_pixbuf_cache();
            let restored_layout = media.borrow().layout_mode;
            prog_layout_leave.set(true);
            match restored_layout {
                LayoutMode::Gallery => gallery_mode_btn.set_active(true),
                LayoutMode::Speaker => speaker_mode_leave.set_active(true),
                LayoutMode::TopStrip => top_strip_mode_leave.set_active(true),
                LayoutMode::SideBySide => side_by_side_mode_leave.set_active(true),
                LayoutMode::Focus => focus_mode_leave.set_active(true),
            }
            prog_layout_leave.set(false);
            rebuild_stage(
                &stage_container,
                &video_picture,
                &local_preview_frame,
                &media,
                &layout_btn,
            );
            local_preview_picture.set_paintable(None::<&gdk::Paintable>);
            local_preview_frame.set_visible(false);
            set_dock_btn_state(
                &mic_btn,
                "microphone-disabled-symbolic",
                "Muted",
                DockStyle::Danger,
            );
            set_dock_btn_state(
                &speaker_btn,
                "audio-volume-high-symbolic",
                "Audio",
                DockStyle::Normal,
            );
            set_dock_btn_state(
                &cam_btn,
                "camera-disabled-symbolic",
                "Camera",
                DockStyle::Danger,
            );
            set_dock_btn_state(
                &share_btn,
                "screen-shared-symbolic",
                "Share",
                DockStyle::Normal,
            );
            while let Some(child) = participants_list.first_child() {
                participants_list.remove(&child);
            }
            while let Some(child) = chat_list.first_child() {
                chat_list.remove(&child);
            }
            while let Some(child) = breakouts_list.first_child() {
                breakouts_list.remove(&child);
            }
            let client = Arc::clone(&client);
            let backend_slot = Arc::clone(&active_backend);
            let parked_slot = Arc::clone(&parked_main);
            in_br.store(false, std::sync::atomic::Ordering::SeqCst);
            let in_br_slot = Arc::clone(&in_br);
            let main_task_slot = Arc::clone(&main_task);
            let br_task_slot = Arc::clone(&br_task);
            let breakouts_slot = Arc::clone(&active_breakouts);
            let polls_slot = Arc::clone(&active_polls);
            let msis = Arc::clone(&active_video_msis);
            let nice_slot = Arc::clone(&nice_ice);
            let offer_slot = Arc::clone(&app_sharing_offer);
            let labels_slot = Arc::clone(&slot_labels);
            let vsr_slot = Arc::clone(&vsr_task);
            let av_neg_slot = Arc::clone(&av_neg_leave);
            let as_init_slot = Arc::clone(&as_init_leave);
            let pending_slot = Arc::clone(&pending_leave_slot);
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
            let leave_handle = rt.spawn(async move {
                in_br_slot.store(false, std::sync::atomic::Ordering::SeqCst);
                if let Ok(mut g) = av_neg_slot.lock()
                    && let Some(h) = g.take()
                {
                    h.abort();
                }
                if let Some(h) = br_task_slot.lock().await.take() {
                    h.abort();
                }
                if let Some(h) = main_task_slot.lock().await.take() {
                    h.abort();
                }
                if let Some(h) = vsr_slot.lock().await.take() {
                    h.abort();
                }
                *nice_slot.lock().await = None;
                *offer_slot.lock().await = None;
                labels_slot.lock().await.clear();
                msis.lock().await.clear();
                *breakouts_slot.lock().await = None;
                *polls_slot.lock().await = None;
                if let Some(mut b) = backend_slot.lock().await.take() {
                    let _ = b.leave().await;
                }
                if let Some(mut main_b) = parked_slot.lock().await.take() {
                    let _ = main_b.leave().await;
                }
                let mut guard = client.lock().await;
                let _ = guard.leave().await;
            });
            if let Ok(mut g) = pending_slot.lock() {
                *g = Some(leave_handle);
            }
        });
    };
    wire_leave(&leave_btn);
    wire_leave(&lobby_cancel_btn);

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

    window.present();

    if self_test {
        let devices_btn_t = devices_btn.clone();
        let settings_window_t = settings_window.clone();
        let settings_stack_t = settings_stack.clone();
        let bg_off_t = bg_off_radio.clone();
        let bg_soft_t = bg_soft_radio.clone();
        let bg_strong_t = bg_strong_radio.clone();
        let bg_office_t = bg_office_radio.clone();
        let appearance_dd_t = appearance_dropdown.clone();
        let prejoin_bg_dd_t = prejoin_bg_dropdown.clone();
        let passphrase_box_t = passphrase_box.clone();
        let e2ee_entry_t = e2ee_entry.clone();
        let e2ee_hint_t = e2ee_active_hint.clone();
        let diag_hud_chk_t = diagnostics_hud_check.clone();
        let diag_hud_t = diagnostics_hud.clone();
        let diag_hud_close_t = diagnostics_hud_close_btn.clone();
        let url_entry_t = url_entry.clone();
        let link_help_btn_t = link_help_btn.clone();
        let name_entry_t = name_entry.clone();
        let host_hint_t = host_name_hint.clone();
        let save_room_btn_t = save_room_btn.clone();
        let save_dlg_win_t = save_room_dialog.window.clone();
        let save_dlg_name_t = save_room_dialog.name_entry.clone();
        let save_dlg_url_t = save_room_dialog.url_entry.clone();
        let save_dlg_tags_t = save_room_dialog.tags_entry.clone();
        let save_dlg_save_t = save_room_dialog.save_btn.clone();
        let save_dlg_cancel_t = save_room_dialog.cancel_btn.clone();
        let rooms_search_t = rooms_search_entry.clone();
        let rooms_list_t = rooms_list.clone();
        let rebuild_rooms_t = Rc::clone(&rebuild_rooms);
        let sidebar_close_t = sidebar_close_btn.clone();
        let first_shortcut_btn_t = shortcut_buttons.first().map(|(_, b)| b.clone());
        let cap_shortcut_t = Rc::clone(&capturing_shortcut);
        let probe_btn = probe_btn.clone();
        let join_btn = join_btn.clone();
        let gallery_btn_t = gallery_mode_btn.clone();
        let speaker_btn_t = speaker_mode_btn.clone();
        let top_strip_btn_t = top_strip_btn.clone();
        let side_by_side_btn_t = side_by_side_btn.clone();
        let focus_btn_t = focus_mode_btn.clone();
        let show_sidebar_t = show_sidebar_check.clone();
        let sidebar_t = sidebar.clone();
        let sidebar_stack_t = sidebar_stack.clone();
        let sidebar_dock_t = sidebar_dock_btn.clone();
        let people_dock_t = people_dock_btn.clone();
        let chat_buffer_test = chat_buffer.clone();
        let chat_send_btn = chat_send_btn.clone();
        let leave_btn = leave_btn.clone();
        let stack = stack.clone();
        let status_badge = status_badge.clone();
        let join_status = join_status.clone();
        let chat_list = chat_list.clone();
        let typing_label_t = typing_label.clone();
        let raise_hand_t = raise_hand_btn.clone();
        let breakouts_dock_t = breakouts_dock_btn.clone();
        let polls_dock_t = polls_dock_btn.clone();
        let hide_wb_t = hide_whiteboard_check.clone();
        let shortcuts_reset_t = shortcuts_reset_btn.clone();
        let stats_keys_t = stats_keys_lbl.clone();
        let notif_unfocused_t = notif_unfocused_check.clone();
        let notif_chat_t = notif_chat_check.clone();
        let notif_hand_t = notif_hand_check.clone();
        let window_t = window.clone();
        let media_t = Rc::clone(&media);
        let app_handle = app.clone();

        glib::spawn_future_local(async move {
            let fail = |msg: &str| -> ! {
                error!("[self-test] FAILED: {msg}");
                std::process::exit(1);
            };
            let tick = || glib::timeout_future(std::time::Duration::from_millis(120));

            if let Ok(expected_code) = std::env::var("CONFLUX_ASSERT_LANG") {
                let expected_lang = Language::from_code(&expected_code).unwrap_or(Language::En);
                let actual_join = join_btn.label().map(|s| s.to_string()).unwrap_or_default();
                let expected_join = crate::i18n::tr_for(expected_lang, "prejoin.join_now");
                let actual_settings_title = settings_window_t
                    .title()
                    .map(|s| s.to_string())
                    .unwrap_or_default();
                let expected_settings_title = format!(
                    "{} — Conflux",
                    crate::i18n::tr_for(expected_lang, "settings.title")
                );
                if actual_join != expected_join || actual_settings_title != expected_settings_title
                {
                    fail(&format!(
                        "i18n mismatch for '{expected_code}': join_btn='{actual_join}' (expected '{expected_join}'), settings='{actual_settings_title}' (expected '{expected_settings_title}')"
                    ));
                }
                info!(
                    lang = %expected_code,
                    join_label = %actual_join,
                    settings_title = %actual_settings_title,
                    "[self-test] Localized GTK4 UI labels verified!"
                );
                app_handle.quit();
                return;
            }

            info!(
                "[self-test] Step 1: Opening Settings dialog & testing Appearance, Background sync, Shortcuts, Notifications..."
            );
            if !window_t.has_css_class("conflux-dark")
                || !settings_window_t.has_css_class("conflux-dark")
                || !save_dlg_win_t.has_css_class("conflux-dark")
            {
                fail("Expected unified Dark theme (.conflux-dark) across all windows on startup");
            }
            devices_btn_t.emit_clicked();
            tick().await;
            if !settings_window_t.is_visible() {
                fail("Settings dialog did not become visible after clicking gear button");
            }
            if settings_stack_t.visible_child_name().as_deref() != Some("general") {
                fail("Settings dialog did not default to General page in GNOME sidebar");
            }
            // Verify GNOME sidebar switches cleanly across Audio & Video pages too
            settings_stack_t.set_visible_child_name("audio");
            tick().await;
            if settings_stack_t.visible_child_name().as_deref() != Some("audio") {
                fail("Settings dialog failed to switch to Audio page");
            }
            settings_stack_t.set_visible_child_name("video");
            tick().await;
            if settings_stack_t.visible_child_name().as_deref() != Some("video") {
                fail("Settings dialog failed to switch to Video & Sharing page");
            }
            settings_stack_t.set_visible_child_name("general");
            tick().await;
            // Verify Link Help button opens the per-product Meeting Links help page
            link_help_btn_t.emit_clicked();
            tick().await;
            if settings_stack_t.visible_child_name().as_deref() != Some("help") {
                fail(
                    "Link Help button did not navigate Settings dialog to Meeting Links help page",
                );
            }
            settings_stack_t.set_visible_child_name("general");
            tick().await;
            // Verify Presenter Companion Minimal <-> 2nd Monitor expanded mode toggle
            if let Some(pw) = media_t.borrow().presenter_window.clone() {
                {
                    let m = media_t.borrow();
                    pw.set_expanded(true, &m);
                }
                if !pw.is_expanded() {
                    fail("Presenter Companion failed to enter 2nd-Monitor expanded mode");
                }
                {
                    let m = media_t.borrow();
                    pw.set_expanded(false, &m);
                }
                if pw.is_expanded() {
                    fail("Presenter Companion failed to return to Minimal mode");
                }
            }
            // Live Appearance switching: Dark -> Light -> Dark across all windows
            appearance_dd_t.set_selected(1); // Light
            tick().await;
            if !window_t.has_css_class("conflux-light")
                || !settings_window_t.has_css_class("conflux-light")
                || !save_dlg_win_t.has_css_class("conflux-light")
            {
                fail("Switching Appearance to Light did not apply .conflux-light to all windows");
            }
            appearance_dd_t.set_selected(0); // Back to Dark (Recommended)
            tick().await;
            if !window_t.has_css_class("conflux-dark") {
                fail("Switching Appearance back to Dark did not restore .conflux-dark");
            }

            settings_stack_t.set_visible_child_name("background");
            tick().await;
            if settings_stack_t.visible_child_name().as_deref() != Some("background") {
                fail("Settings dialog failed to switch to Background tab");
            }
            bg_soft_t.set_active(true);
            tick().await;
            if *media_t.borrow().background_effect.read().unwrap() != BackgroundEffect::SoftBlur
                || prejoin_bg_dd_t.selected() != 1
            {
                fail(
                    "Selecting Soft Blur in Settings did not sync BackgroundEffect & Green Room dropdown",
                );
            }
            bg_office_t.set_active(true);
            tick().await;
            if *media_t.borrow().background_effect.read().unwrap()
                != BackgroundEffect::Preset(BackgroundPreset::ModernOffice)
                || prejoin_bg_dd_t.selected() != 3
            {
                fail("Selecting Modern Office did not sync BackgroundEffect & Green Room dropdown");
            }
            bg_off_t.set_active(true);
            tick().await;
            if *media_t.borrow().background_effect.read().unwrap() != BackgroundEffect::Off
                || prejoin_bg_dd_t.selected() != 0
            {
                fail("Selecting Off did not reset shared BackgroundEffect & Green Room dropdown");
            }
            // Verify reverse sync: Green Room dropdown -> Settings radio button!
            prejoin_bg_dd_t.set_selected(2);
            tick().await;
            if *media_t.borrow().background_effect.read().unwrap() != BackgroundEffect::StrongBlur
                || !bg_strong_t.is_active()
            {
                fail("Green Room background dropdown did not sync Settings radio button");
            }
            prejoin_bg_dd_t.set_selected(0);
            tick().await;
            // Verify passphrase box is hidden by default and auto-detected when E2EE URL is entered
            if passphrase_box_t.is_visible() {
                fail(
                    "Passphrase field should be hidden by default when URL does not require E2EE or passcode",
                );
            }
            let saved_pre_url = url_entry_t.text().to_string();
            url_entry_t.set_text("https://meet.jit.si/conflux-secret#e2ee");
            tick().await;
            if !passphrase_box_t.is_visible() {
                fail("Passphrase field did not auto-reveal when #e2ee URL was entered");
            }
            e2ee_entry_t.set_text("e2e-sframe-secret");
            tick().await;
            if !e2ee_hint_t.is_visible()
                || conflux_media::global_e2ee_passphrase().as_deref() != Some("e2e-sframe-secret")
            {
                fail("Green Room E2EE passphrase entry did not activate E2EE state & hint");
            }
            url_entry_t.set_text(&saved_pre_url);
            tick().await;
            if passphrase_box_t.is_visible() || conflux_media::global_e2ee_passphrase().is_some() {
                fail("Switching back to non-E2EE URL did not hide & clear passphrase field");
            }
            diag_hud_chk_t.set_active(true);
            tick().await;
            if !diag_hud_t.is_visible() {
                fail("Diagnostics HUD did not become visible when toggled on");
            }
            // Click HUD × close button -> must hide HUD AND uncheck View menu toggle!
            diag_hud_close_t.emit_clicked();
            tick().await;
            if diag_hud_t.is_visible() || diag_hud_chk_t.is_active() {
                fail("Diagnostics HUD close button did not hide HUD & uncheck View toggle");
            }

            // Exhaustive Customer Journey: Empty URL guards, Save/Edit/Tag-Click/Promote/Delete Rooms & Per-Host Display Names
            {
                let original_url = url_entry_t.text().to_string();
                let original_name = name_entry_t.text().to_string();

                // Empty URL guards (Check Link, Join Now, Save Room)
                url_entry_t.set_text("");
                tick().await;
                probe_btn.emit_clicked();
                tick().await;
                if !join_status.text().contains("enter a meeting link") {
                    fail("Probe with empty URL did not show friendly inline hint");
                }
                join_btn.emit_clicked();
                tick().await;
                if stack.visible_child_name().as_deref() != Some("join") {
                    fail("Join with empty URL should remain on join screen");
                }
                save_room_btn_t.emit_clicked();
                tick().await;
                if !save_dlg_win_t.is_visible() || save_dlg_save_t.is_sensitive() {
                    fail("Save Room button must be disabled when URL is empty");
                }
                save_dlg_cancel_t.emit_clicked();
                tick().await;
                if save_dlg_win_t.is_visible() {
                    fail("Cancel button did not close Save Room dialog");
                }

                {
                    let mut m = media_t.borrow_mut();
                    m.settings.record_host_display_name(
                        "https://bbb.journey.example/b/standup",
                        "Dr. Felix (BBB)",
                    );
                    m.settings.record_host_display_name(
                        "https://meet.jitsi.example/coffee",
                        "Felix (Jitsi)",
                    );
                    m.settings
                        .record_recent_meeting("https://meet.jitsi.example/coffee");
                }
                rebuild_rooms_t();
                tick().await;

                // Per-host display name recall + manual override hides hint
                url_entry_t.set_text("https://bbb.journey.example/b/standup");
                tick().await;
                if name_entry_t.text().as_str() != "Dr. Felix (BBB)" || !host_hint_t.is_visible() {
                    fail(&format!(
                        "Per-host display name auto-population failed for bbb.journey.example (got '{}', hint_vis={})",
                        name_entry_t.text(),
                        host_hint_t.is_visible()
                    ));
                }
                name_entry_t.set_text("Felix Manual Override");
                tick().await;
                if host_hint_t.is_visible() {
                    fail("Per-host recall badge did not hide after manual display name edit");
                }

                // Save room with custom name + tags
                save_room_btn_t.emit_clicked();
                tick().await;
                if !save_dlg_win_t.is_visible() || !save_dlg_save_t.is_sensitive() {
                    fail(
                        "Save Room dialog did not open with enabled Save button for non-empty URL",
                    );
                }
                save_dlg_name_t.set_text("Weekly Platform Sync");
                save_dlg_url_t.set_text("https://bbb.journey.example/b/standup");
                save_dlg_tags_t.set_text("engineering, weekly, #bbb");
                save_dlg_save_t.emit_clicked();
                tick().await;
                if save_dlg_win_t.is_visible() {
                    fail("Save Room dialog did not close after saving");
                }
                if media_t.borrow().settings.saved_rooms.len() != 1
                    || media_t.borrow().settings.saved_rooms[0].name != "Weekly Platform Sync"
                {
                    fail("Saved room was not persisted into settings.saved_rooms");
                }

                // Helper to find a descendant Button matching a predicate inside `rooms_list_t`
                fn find_button<F: Fn(&Button) -> bool>(
                    root: &gtk4::Widget,
                    pred: &F,
                ) -> Option<Button> {
                    if let Ok(btn) = root.clone().downcast::<Button>()
                        && pred(&btn)
                    {
                        return Some(btn);
                    }
                    let mut child = root.first_child();
                    while let Some(c) = child {
                        if let Some(found) = find_button(&c, pred) {
                            return Some(found);
                        }
                        child = c.next_sibling();
                    }
                    None
                }

                // Click the rendered `#weekly` tag chip directly -> filters search box!
                let weekly_chip = find_button(rooms_list_t.upcast_ref(), &|b| {
                    b.label().as_deref() == Some("#weekly")
                })
                .unwrap_or_else(|| fail("Could not find rendered #weekly tag chip in rooms list"));
                weekly_chip.emit_clicked();
                tick().await;
                if rooms_search_t.text().as_str() != "#weekly" {
                    fail("Clicking #weekly tag chip did not populate quick search box");
                }
                let mut matching_rows = 0usize;
                let mut child = rooms_list_t.first_child();
                while let Some(w) = child {
                    if w.has_css_class("room-row") {
                        matching_rows += 1;
                    }
                    child = w.next_sibling();
                }
                if matching_rows != 1 {
                    fail(&format!(
                        "Expected 1 matching saved room row for '#weekly', got {matching_rows}"
                    ));
                }

                // Click Edit button on saved room -> rename in place (no duplicate!)
                let edit_btn = find_button(rooms_list_t.upcast_ref(), &|b| {
                    b.icon_name().as_deref() == Some("document-edit-symbolic")
                })
                .unwrap_or_else(|| fail("Could not find Edit button on saved room row"));
                edit_btn.emit_clicked();
                tick().await;
                if !save_dlg_win_t.is_visible() {
                    fail("Clicking Edit button did not open Save Room dialog");
                }
                save_dlg_name_t.set_text("Platform Sync v2");
                save_dlg_save_t.emit_clicked();
                tick().await;
                if media_t.borrow().settings.saved_rooms.len() != 1
                    || media_t.borrow().settings.saved_rooms[0].name != "Platform Sync v2"
                {
                    fail("Editing saved room did not update name in place");
                }

                // Unmatched search -> 0 rows; Clear search -> Saved + Recent both visible
                rooms_search_t.set_text("no-such-room-xyz");
                tick().await;
                let mut zero_rows = 0usize;
                let mut child2 = rooms_list_t.first_child();
                while let Some(w) = child2 {
                    if w.has_css_class("room-row") {
                        zero_rows += 1;
                    }
                    child2 = w.next_sibling();
                }
                if zero_rows != 0 {
                    fail(&format!(
                        "Expected 0 room rows for unmatched query, got {zero_rows}"
                    ));
                }
                rooms_search_t.set_text("");
                tick().await;

                // Promote Recent Room to Saved Room by clicking its bookmark icon!
                let promote_btn = find_button(rooms_list_t.upcast_ref(), &|b| {
                    b.icon_name().as_deref() == Some("bookmark-new-symbolic")
                })
                .unwrap_or_else(|| fail("Could not find bookmark button on recent room row"));
                promote_btn.emit_clicked();
                tick().await;
                if !save_dlg_win_t.is_visible() {
                    fail("Clicking Recent Room bookmark button did not open Save Room dialog");
                }
                save_dlg_name_t.set_text("Friday Jitsi Coffee");
                save_dlg_tags_t.set_text("social, jitsi");
                save_dlg_save_t.emit_clicked();
                tick().await;
                if media_t.borrow().settings.saved_rooms.len() != 2 {
                    fail("Promoting recent room did not save 2nd room");
                }

                // Switch host -> per-host display name updates automatically!
                url_entry_t.set_text("https://meet.jitsi.example/other-room");
                tick().await;
                if name_entry_t.text().as_str() != "Felix (Jitsi)" || !host_hint_t.is_visible() {
                    fail(&format!(
                        "Per-host display name did not switch to 'Felix (Jitsi)', got '{}'",
                        name_entry_t.text()
                    ));
                }

                // Delete saved rooms via Trash button click
                for _ in 0..2 {
                    if let Some(del_btn) = find_button(rooms_list_t.upcast_ref(), &|b| {
                        b.icon_name().as_deref() == Some("user-trash-symbolic")
                    }) {
                        del_btn.emit_clicked();
                        tick().await;
                    }
                }
                if !media_t.borrow().settings.saved_rooms.is_empty() {
                    fail("Deleting saved rooms via trash buttons did not empty saved_rooms");
                }

                // Restore original test URL & name for the SfB mock join step
                url_entry_t.set_text(&original_url);
                name_entry_t.set_text(&original_name);
                tick().await;
            }
            settings_stack_t.set_visible_child_name("shortcuts");
            tick().await;
            if settings_stack_t.visible_child_name().as_deref() != Some("shortcuts") {
                fail("Settings dialog failed to switch to Shortcuts tab");
            }
            // UX Fix #7: Start shortcut capture then switch tab -> capture must cancel cleanly!
            if let Some(ref sb) = first_shortcut_btn_t {
                sb.emit_clicked();
                tick().await;
                if cap_shortcut_t.borrow().is_none() {
                    fail("Clicking shortcut button did not enter capture mode");
                }
                settings_stack_t.set_visible_child_name("notifications");
                tick().await;
                if cap_shortcut_t.borrow().is_some() {
                    fail("Switching Settings tab did not cancel active shortcut capture");
                }
                settings_stack_t.set_visible_child_name("shortcuts");
                tick().await;
            }
            // Verify shortcut conflict resolution + Reset to Defaults updates Call Stats hint
            {
                let mut m = media_t.borrow_mut();
                assign_binding_resolving_conflicts(
                    &mut m.settings.shortcuts,
                    ShortcutAction::ToggleCamera,
                    "Ctrl+D".to_string(),
                );
                if !m.settings.shortcuts.toggle_mic.is_empty()
                    || m.settings.shortcuts.toggle_camera != "Ctrl+D"
                {
                    fail("Shortcut conflict resolution did not reassign conflicting key");
                }
            }
            shortcuts_reset_t.emit_clicked();
            tick().await;
            if media_t.borrow().settings.shortcuts != ShortcutSettings::default()
                || !stats_keys_t.text().contains("Ctrl+D")
            {
                fail("Reset to Defaults did not restore default shortcuts & Call Stats hint");
            }

            settings_stack_t.set_visible_child_name("notifications");
            tick().await;
            if settings_stack_t.visible_child_name().as_deref() != Some("notifications") {
                fail("Settings dialog failed to switch to Notifications tab");
            }
            // Verify NotificationSettings per-event filtering & focus guard via notification_test_log
            notif_unfocused_t.set_active(false);
            notif_chat_t.set_active(true);
            notif_hand_t.set_active(true);
            tick().await;
            media_t.borrow_mut().notification_test_log.clear();
            dispatch_notification(
                &app_handle,
                &window_t,
                &media_t,
                NotificationSound::Chat,
                "e2e-chat-1",
                "Chat",
                "Enabled chat alert",
            );
            notif_chat_t.set_active(false);
            tick().await;
            dispatch_notification(
                &app_handle,
                &window_t,
                &media_t,
                NotificationSound::Chat,
                "e2e-chat-blocked",
                "Chat",
                "Must be filtered out",
            );
            dispatch_notification(
                &app_handle,
                &window_t,
                &media_t,
                NotificationSound::HandRaised,
                "e2e-hand-1",
                "Hand Raised",
                "Enabled hand alert",
            );
            {
                let log = &media_t.borrow().notification_test_log;
                if log.len() != 2
                    || !log[0].starts_with("e2e-chat-1:")
                    || !log[1].starts_with("e2e-hand-1:")
                {
                    fail(&format!(
                        "NotificationSettings filtering failed (expected 2 entries, got {log:?})"
                    ));
                }
            }
            notif_chat_t.set_active(true);
            notif_unfocused_t.set_active(true);
            tick().await;

            settings_stack_t.set_visible_child_name("general");
            settings_window_t.close();
            tick().await;
            if settings_window_t.is_visible() {
                fail("Settings dialog did not hide after close()");
            }

            info!("[self-test] Step 2: Probing meeting link...");
            probe_btn.emit_clicked();
            glib::timeout_future(std::time::Duration::from_millis(400)).await;
            info!("[self-test] Probe status: {}", join_status.text());

            info!("[self-test] Step 3: Joining meeting...");
            join_btn.emit_clicked();

            // Wait up to 6s to transition from Lobby -> Meeting (observing Lobby page first)
            let mut saw_lobby = false;
            for _ in 0..60 {
                glib::timeout_future(std::time::Duration::from_millis(100)).await;
                match stack.visible_child_name().as_deref() {
                    Some("lobby") => saw_lobby = true,
                    Some("meeting") => break,
                    _ => {}
                }
            }
            if !saw_lobby {
                fail("Expected SfB Waiting Room / Lobby page before transitioning to meeting");
            }
            if stack.visible_child_name().as_deref() != Some("meeting") {
                fail(&format!(
                    "Expected stack page 'meeting', got {:?} (badge: {})",
                    stack.visible_child_name(),
                    status_badge.text()
                ));
            }
            // Verify SfB capability-driven UI hides BBB-only controls while keeping Chat visible
            if raise_hand_t.get_visible()
                || breakouts_dock_t.get_visible()
                || polls_dock_t.get_visible()
                || hide_wb_t.get_visible()
                || !sidebar_dock_t.get_visible()
            {
                fail(
                    "SfB capability-driven visibility check failed (expected Chat shown; Raise Hand / Breakouts / Polls / Hide Whiteboard hidden)",
                );
            }
            info!(
                "[self-test] Active stack page: {:?}, badge: {}",
                stack.visible_child_name(),
                status_badge.text()
            );

            info!("[self-test] Step 4: Testing all 5 meeting layouts...");
            for (btn, expected) in [
                (&speaker_btn_t, LayoutMode::Speaker),
                (&top_strip_btn_t, LayoutMode::TopStrip),
                (&side_by_side_btn_t, LayoutMode::SideBySide),
                (&focus_btn_t, LayoutMode::Focus),
                (&gallery_btn_t, LayoutMode::Gallery),
            ] {
                btn.set_active(true);
                tick().await;
                let actual = media_t.borrow().layout_mode;
                if actual != expected {
                    fail(&format!(
                        "Layout switch failed: expected {expected:?}, got {actual:?}"
                    ));
                }
            }

            info!(
                "[self-test] Step 5: Testing sidebar drawer hide/show, exclusive tab highlights & × close button..."
            );
            show_sidebar_t.set_active(false);
            tick().await;
            if sidebar_t.is_visible() {
                fail("Sidebar remained visible after unchecking Show People & Chat");
            }
            people_dock_t.emit_clicked();
            tick().await;
            if !sidebar_t.is_visible()
                || sidebar_stack_t.visible_child_name().as_deref() != Some("people")
                || !people_dock_t.has_css_class("dock-btn-active")
                || sidebar_dock_t.has_css_class("dock-btn-active")
            {
                fail("People dock button did not open People drawer with exclusive highlight");
            }
            // Test Breakouts & Polls exclusive highlight + sidebar × close clears ALL highlights
            breakouts_dock_t.emit_clicked();
            tick().await;
            if sidebar_stack_t.visible_child_name().as_deref() != Some("breakouts")
                || !breakouts_dock_t.has_css_class("dock-btn-active")
                || people_dock_t.has_css_class("dock-btn-active")
                || sidebar_dock_t.has_css_class("dock-btn-active")
            {
                fail("Breakouts dock button did not exclusively highlight Breakouts");
            }
            polls_dock_t.emit_clicked();
            tick().await;
            if sidebar_stack_t.visible_child_name().as_deref() != Some("polls")
                || !polls_dock_t.has_css_class("dock-btn-active")
                || breakouts_dock_t.has_css_class("dock-btn-active")
            {
                fail("Polls dock button did not exclusively highlight Polls");
            }
            sidebar_close_t.emit_clicked();
            tick().await;
            if sidebar_t.is_visible()
                || polls_dock_t.has_css_class("dock-btn-active")
                || breakouts_dock_t.has_css_class("dock-btn-active")
                || people_dock_t.has_css_class("dock-btn-active")
                || sidebar_dock_t.has_css_class("dock-btn-active")
            {
                fail("Sidebar × close button did not hide drawer & clear all dock highlights");
            }
            sidebar_dock_t.emit_clicked();
            tick().await;
            if !sidebar_t.is_visible()
                || sidebar_stack_t.visible_child_name().as_deref() != Some("chat")
                || !sidebar_dock_t.has_css_class("dock-btn-active")
            {
                fail("Chat dock button did not switch drawer to Chat");
            }

            info!(
                "[self-test] Step 6: Sending chat message (with HTML/Pango chars + link + emoji) & verifying bot typing indicator..."
            );
            chat_buffer_test.set_text("Hello <script>&\" https://example.com 🚀 from GTK4 E2E!");
            chat_send_btn.emit_clicked();
            let mut saw_typing_or_reply = false;
            for _ in 0..20 {
                glib::timeout_future(std::time::Duration::from_millis(100)).await;
                if typing_label_t.is_visible() && !typing_label_t.text().is_empty() {
                    saw_typing_or_reply = true;
                }
                let mut rows = 0;
                let mut ch = chat_list.first_child();
                while let Some(w) = ch {
                    rows += 1;
                    ch = w.next_sibling();
                }
                if rows >= 2 {
                    saw_typing_or_reply = true;
                    break;
                }
            }

            let mut chat_count = 0;
            let mut child = chat_list.first_child();
            while let Some(w) = child {
                chat_count += 1;
                child = w.next_sibling();
            }
            info!(
                "[self-test] Chat rows rendered in GTK4 ListBox: {chat_count}, typing_or_reply={saw_typing_or_reply}"
            );
            if chat_count == 0 || !saw_typing_or_reply {
                fail("Sent chat message / remote typing indicator did not render in SfB GTK4 UI");
            }

            info!("[self-test] Step 7: Leaving meeting cleanly (while sidebar is open)...");
            if !media_t.borrow().inhibit_active {
                fail("Screen-sleep/suspend inhibition was not active during meeting #1");
            }
            // Leave with sidebar open to verify Leave resets drawer & all 4 dock button states
            sidebar_dock_t.emit_clicked();
            glib::timeout_future(std::time::Duration::from_millis(80)).await;
            leave_btn.emit_clicked();
            for _ in 0..20 {
                glib::timeout_future(std::time::Duration::from_millis(100)).await;
                if stack.visible_child_name().as_deref() == Some("join") {
                    break;
                }
            }
            if stack.visible_child_name().as_deref() != Some("join") {
                fail(&format!(
                    "Expected stack page 'join' after leave, got {:?}",
                    stack.visible_child_name()
                ));
            }
            if media_t.borrow().inhibit_active {
                fail("Screen-sleep/suspend inhibition was not released after leaving meeting #1");
            }
            if sidebar_t.is_visible()
                || show_sidebar_t.is_active()
                || sidebar_dock_t.has_css_class("active")
                || people_dock_t.has_css_class("active")
                || breakouts_dock_t.has_css_class("active")
                || polls_dock_t.has_css_class("active")
            {
                fail(
                    "Leave did not cleanly close sidebar drawer & reset all 4 sidebar dock button highlights",
                );
            }
            info!(
                "[self-test] Step 8: Verifying 2nd consecutive join (via Enter key in URL field) & clean leave in same app session..."
            );
            url_entry_t.emit_activate();
            for _ in 0..60 {
                glib::timeout_future(std::time::Duration::from_millis(100)).await;
                if stack.visible_child_name().as_deref() == Some("meeting") {
                    break;
                }
            }
            if stack.visible_child_name().as_deref() != Some("meeting") {
                fail("2nd consecutive join in same session did not reach active meeting");
            }
            if !media_t.borrow().inhibit_active {
                fail("Screen-sleep/suspend inhibition was not re-acquired during meeting #2");
            }
            leave_btn.emit_clicked();
            for _ in 0..20 {
                glib::timeout_future(std::time::Duration::from_millis(100)).await;
                if stack.visible_child_name().as_deref() == Some("join") {
                    break;
                }
            }
            if stack.visible_child_name().as_deref() != Some("join") {
                fail("2nd leave did not return cleanly to join screen");
            }
            if media_t.borrow().inhibit_active {
                fail("Screen-sleep/suspend inhibition was not released after leaving meeting #2");
            }
            info!(
                "[self-test] All exhaustive UX click-path E2E assertions passed! Post-leave badge: {}",
                status_badge.text()
            );

            app_handle.quit();
        });
    }

    if media_e2e_test {
        let bg_off_m = bg_off_radio.clone();
        let bg_soft_m = bg_soft_radio.clone();
        let prejoin_cam_m = prejoin_cam_btn.clone();
        let prejoin_pic_m = prejoin_picture.clone();
        let join_btn_m = join_btn.clone();
        let mic_btn_m = mic_btn.clone();
        let speaker_btn_m = speaker_btn.clone();
        let cam_btn_m = cam_btn.clone();
        let hw_accel_m = hw_accel_check.clone();
        let share_btn_m = share_btn.clone();
        let leave_btn_m = leave_btn.clone();
        let side_by_side_m = side_by_side_btn.clone();
        let focus_m = focus_mode_btn.clone();
        let stack_m = stack.clone();
        let local_preview_pic_m = local_preview_picture.clone();
        let local_preview_frame_m = local_preview_frame.clone();
        let video_picture_m = video_picture.clone();
        let media_m = Rc::clone(&media);
        let app_handle = app.clone();

        glib::spawn_future_local(async move {
            let fail = |msg: &str| -> ! {
                error!("[media-e2e] FAILED: {msg}");
                std::process::exit(1);
            };
            let expected_streams: usize = std::env::var("CONFLUX_EXPECT_REMOTE_STREAMS")
                .ok()
                .and_then(|v| v.parse().ok())
                .unwrap_or(2);
            let expect_screenshare =
                std::env::var("CONFLUX_EXPECT_SCREENSHARE").ok().as_deref() == Some("1");

            info!("[media-e2e] Step 1: Enabling Soft Blur & starting simulated Pre-Join camera...");
            bg_soft_m.set_active(true);
            prejoin_cam_m.emit_clicked();
            for _ in 0..40 {
                glib::timeout_future(std::time::Duration::from_millis(100)).await;
                if prejoin_pic_m.paintable().is_some() && media_m.borrow().prejoin_video.is_some() {
                    break;
                }
            }
            if prejoin_pic_m.paintable().is_none() || media_m.borrow().prejoin_video.is_none() {
                fail("Simulated Pre-Join camera + AI blur did not attach a live paintable");
            }
            info!("[media-e2e] Pre-Join simulated camera + Soft Blur active");
            // Reset effect to Off before joining so debug-mode ONNX loading doesn't delay
            // the first outbound H.264 keyframe during the short E2E call window.
            bg_off_m.set_active(true);

            info!("[media-e2e] Step 2: Joining meeting & negotiating ICE + SRTP...");
            join_btn_m.emit_clicked();
            for _ in 0..80 {
                glib::timeout_future(std::time::Duration::from_millis(100)).await;
                if stack_m.visible_child_name().as_deref() == Some("meeting") {
                    break;
                }
            }
            if stack_m.visible_child_name().as_deref() != Some("meeting") {
                fail("Did not transition to 'meeting' view");
            }

            info!(
                expected_streams,
                expect_screenshare,
                "[media-e2e] Step 3: Waiting for bidirectional G.722 audio + multi-SSRC H.264 video..."
            );
            let mut audio_rx_ok = false;
            let mut local_vad_ok = false;
            let mut local_video_tx_ok = false;
            let mut multi_remote_tiles_ok = false;
            let mut screenshare_ok = !expect_screenshare;
            for _ in 0..300 {
                glib::timeout_future(std::time::Duration::from_millis(100)).await;
                let m = media_m.borrow();
                if let Some(a) = m.srtp_audio.as_ref() {
                    if a.rx_decoded_frames() > 0 {
                        audio_rx_ok = true;
                    }
                    if a.is_local_speaking() {
                        local_vad_ok = true;
                    }
                }
                if m.srtp_video_tx.is_some() && local_preview_pic_m.paintable().is_some() {
                    local_video_tx_ok = true;
                }
                if m.remote_tiles.len() >= expected_streams {
                    multi_remote_tiles_ok = true;
                }
                if expect_screenshare
                    && m.rdp_active
                    && m.rdp_resolution.is_some()
                    && video_picture_m.paintable().is_some()
                {
                    screenshare_ok = true;
                }
                if audio_rx_ok
                    && local_vad_ok
                    && local_video_tx_ok
                    && multi_remote_tiles_ok
                    && screenshare_ok
                {
                    break;
                }
            }

            let (rx_frames, tile_count, rdp_res) = {
                let m = media_m.borrow();
                let rx = m
                    .srtp_audio
                    .as_ref()
                    .map(|a| a.rx_decoded_frames())
                    .unwrap_or(0);
                (rx, m.remote_tiles.len(), m.rdp_resolution)
            };
            info!(
                audio_rx_ok,
                rx_frames,
                local_vad_ok,
                local_video_tx_ok,
                multi_remote_tiles_ok,
                tile_count,
                screenshare_ok,
                ?rdp_res,
                "[media-e2e] Stream telemetry"
            );

            if !audio_rx_ok {
                fail("No inbound G.722 SRTP audio frames were received & decrypted");
            }
            if !local_vad_ok {
                fail("Simulated 440Hz mic did not trigger local VAD speaking indicator");
            }
            if !local_video_tx_ok {
                fail("Outbound SRTP H.264 simulated webcam + local preview did not start");
            }
            if !multi_remote_tiles_ok {
                fail(&format!(
                    "Expected >= {expected_streams} concurrent remote gallery video tiles, got {tile_count}"
                ));
            }
            if !screenshare_ok {
                fail(&format!(
                    "Expected live encrypted RDP screen share frame, got rdp_resolution={rdp_res:?}"
                ));
            }

            if expect_screenshare {
                info!(
                    "[media-e2e] Step 3b: Testing Side-by-Side & Focus layouts with live screen share..."
                );
                side_by_side_m.set_active(true);
                glib::timeout_future(std::time::Duration::from_millis(120)).await;
                if media_m.borrow().layout_mode != LayoutMode::SideBySide {
                    fail("Failed to switch to SideBySide layout with active screen share");
                }
                focus_m.set_active(true);
                glib::timeout_future(std::time::Duration::from_millis(120)).await;
                if media_m.borrow().layout_mode != LayoutMode::Focus {
                    fail("Failed to switch to Focus layout with active screen share");
                }

                info!(
                    "[media-e2e] Step 3c: Testing simultaneous SfB webcam + outbound screen share + Presenter Companion..."
                );
                share_btn_m.emit_clicked();
                let mut presenter_ok = false;
                for _ in 0..30 {
                    glib::timeout_future(std::time::Duration::from_millis(100)).await;
                    let m = media_m.borrow();
                    if m.fake_screen_sharing
                        && m.screen_capture.is_some()
                        && m.screen_audio_active
                        && m.screen_audio_tx_packets() >= 3
                        && m.srtp_video_tx.is_some()
                        && local_preview_pic_m.paintable().is_some()
                        && m.presenter_window
                            .as_ref()
                            .is_some_and(|pw| pw.is_visible() && pw.tile_count() >= 4)
                    {
                        presenter_ok = true;
                        break;
                    }
                }
                if !presenter_ok {
                    fail(
                        "SfB simultaneous webcam + screen share + screen audio + Presenter Companion (with >=4 live tiles) did not activate",
                    );
                }
                // Verify live Presenter Companion screen-audio toggle (OFF -> ON) on SfB
                {
                    let off = media_m.borrow_mut().toggle_screen_audio();
                    if off {
                        fail("SfB toggle_screen_audio() did not mute screen audio");
                    }
                    let on = media_m.borrow_mut().toggle_screen_audio();
                    if !on {
                        fail("SfB toggle_screen_audio() did not unmute screen audio");
                    }
                    // Verify SfB Screen Share Audio keeps capturing & mixing even when mic is muted!
                    mic_btn_m.emit_clicked();
                    glib::timeout_future(std::time::Duration::from_millis(120)).await;
                    let sa_before_mute = media_m.borrow().screen_audio_tx_packets();
                    glib::timeout_future(std::time::Duration::from_millis(320)).await;
                    {
                        let m = media_m.borrow();
                        let mic_muted = m.srtp_audio.as_ref().is_some_and(|a| a.is_muted());
                        if !mic_muted || m.screen_audio_tx_packets() <= sa_before_mute {
                            fail("SfB Screen Share Audio did not keep flowing while mic was muted");
                        }
                    }
                    mic_btn_m.emit_clicked();
                    glib::timeout_future(std::time::Duration::from_millis(120)).await;
                }
                // Verify Strip <-> Speaker-only mode toggle on Presenter Companion
                {
                    let pw = media_m.borrow().presenter_window.clone().unwrap();
                    {
                        let m = media_m.borrow();
                        pw.set_speaker_only(true, &m);
                    }
                    if pw.tile_count() != 1 {
                        fail(&format!(
                            "Presenter Companion Speaker-only mode expected 1 tile, got {}",
                            pw.tile_count()
                        ));
                    }
                    {
                        let m = media_m.borrow();
                        pw.set_speaker_only(false, &m);
                    }
                    if pw.tile_count() < 4 {
                        fail(&format!(
                            "Presenter Companion Strip mode expected >= 4 tiles, got {}",
                            pw.tile_count()
                        ));
                    }
                }
                // Stop sharing -> Presenter Companion hides while SfB webcam stays active!
                share_btn_m.emit_clicked();
                glib::timeout_future(std::time::Duration::from_millis(150)).await;
                {
                    let m = media_m.borrow();
                    if m.fake_screen_sharing || m.screen_capture.is_some() || m.screen_audio_active
                    {
                        fail(
                            "Stopping SfB screen share did not clear screen capture & screen audio",
                        );
                    }
                    if m.presenter_window
                        .as_ref()
                        .is_some_and(|pw| pw.is_visible())
                    {
                        fail("Presenter Companion did not hide after stopping SfB screen share");
                    }
                    if m.srtp_video_tx.is_none() || local_preview_pic_m.paintable().is_none() {
                        fail("SfB webcam did not stay active after stopping screen share");
                    }
                }

                info!(
                    "[media-e2e] Step 3d: Verifying live SfB adaptive H.264 full round (degrade on RTCP loss -> recover to High on clean RRs)..."
                );
                let mut sfb_adapted = false;
                for _ in 0..45 {
                    glib::timeout_future(std::time::Duration::from_millis(100)).await;
                    let m = media_m.borrow();
                    if m.srtp_video_quality
                        .as_ref()
                        .is_some_and(|q| q.adaptation_count() >= 1 && q.target_bps() < 250_000)
                        && m.srtp_video_tx
                            .as_ref()
                            .is_some_and(|tx| tx.current_bitrate_bps() < 250_000)
                    {
                        sfb_adapted = true;
                        break;
                    }
                }
                if !sfb_adapted {
                    let diag = {
                        let m = media_m.borrow();
                        format!(
                            "quality={:?}, tx_bps={:?}",
                            m.srtp_video_quality
                                .as_ref()
                                .map(|q| (q.target_bps(), q.adaptation_count())),
                            m.srtp_video_tx.as_ref().map(|t| t.current_bitrate_bps())
                        )
                    };
                    fail(&format!(
                        "SfB live x264enc bitrate did not adapt down from encrypted RTCP loss reports ({diag})"
                    ));
                }
                // Let the adapted low-bitrate H.264 stream flow to the remote receiver, then signal recovery phase!
                glib::timeout_future(std::time::Duration::from_millis(700)).await;
                if let Ok(phase_file) = std::env::var("CONFLUX_RTCP_PHASE_FILE") {
                    let _ = std::fs::write(&phase_file, b"recover");
                    let mut sfb_recovered = false;
                    for _ in 0..60 {
                        glib::timeout_future(std::time::Duration::from_millis(100)).await;
                        let m = media_m.borrow();
                        if m.srtp_video_quality.as_ref().is_some_and(|q| {
                            q.target_bps() >= 260_000 && q.tier() == VideoQualityTier::High
                        }) && m
                            .srtp_video_tx
                            .as_ref()
                            .is_some_and(|tx| tx.current_bitrate_bps() >= 260_000)
                        {
                            sfb_recovered = true;
                            break;
                        }
                    }
                    if !sfb_recovered {
                        let diag = {
                            let m = media_m.borrow();
                            format!(
                                "quality={:?}, tx_bps={:?}",
                                m.srtp_video_quality.as_ref().map(|q| (
                                    q.target_bps(),
                                    q.tier(),
                                    q.adaptation_count()
                                )),
                                m.srtp_video_tx.as_ref().map(|t| t.current_bitrate_bps())
                            )
                        };
                        fail(&format!(
                            "SfB live x264enc bitrate did not recover back to High quality on clean RTCP RRs ({diag})"
                        ));
                    }
                    // Let the recovered High-quality H.264 stream flow to the remote receiver
                    glib::timeout_future(std::time::Duration::from_millis(700)).await;
                }
            }

            info!(
                "[media-e2e] Step 3e: Verifying protocol-independent Audio DSP (AI Studio DeepFilterNet3 default + live AI Fast RNNoise hot-switch)..."
            );
            {
                let dsp_stats = {
                    let m = media_m.borrow();
                    if m.audio_dsp
                        .read()
                        .map(|c| c.noise_suppression)
                        .unwrap_or(NoiseSuppressionMode::Off)
                        != NoiseSuppressionMode::AiStudio
                    {
                        fail("Audio DSP did not default to AI Studio (DeepFilterNet3)");
                    }
                    m.srtp_audio.as_ref().map(|a| a.dsp_stats())
                };
                if let Some(stats) = dsp_stats {
                    if stats.df3_frame_count() < 5 {
                        fail(&format!(
                            "SfB SRTP audio did not process live DeepFilterNet3 frames by default (df3_frames={})",
                            stats.df3_frame_count()
                        ));
                    }
                    // Live hot-switch mid-call to AI Fast (RNNoise)
                    media_m
                        .borrow()
                        .audio_dsp
                        .write()
                        .unwrap()
                        .noise_suppression = NoiseSuppressionMode::AiFast;
                    let mut rnn_ok = false;
                    for _ in 0..25 {
                        glib::timeout_future(std::time::Duration::from_millis(80)).await;
                        if stats.rnnoise_frame_count() >= 5 {
                            rnn_ok = true;
                            break;
                        }
                    }
                    media_m
                        .borrow()
                        .audio_dsp
                        .write()
                        .unwrap()
                        .noise_suppression = NoiseSuppressionMode::AiStudio;
                    if !rnn_ok {
                        fail(&format!(
                            "SfB SRTP audio did not hot-switch to RNNoise mid-call (rnnoise_frames={})",
                            stats.rnnoise_frame_count()
                        ));
                    }
                } else {
                    fail("srtp_audio missing during Audio DSP verification");
                }
            }

            info!(
                "[media-e2e] Step 4: Testing Mute/Unmute, Speaker Mute, Device Hot-Switch, HW-Accel CPU fallback, Virtual BG & Cam OFF->ON on live SRTP..."
            );
            mic_btn_m.emit_clicked();
            glib::timeout_future(std::time::Duration::from_millis(200)).await;
            {
                let m = media_m.borrow();
                let Some(a) = m.srtp_audio.as_ref() else {
                    fail("srtp_audio disappeared after clicking Mute");
                };
                if !a.is_muted() || a.is_local_speaking() {
                    fail("Clicking Mute did not mute SRTP audio & clear speaking state");
                }
            }
            mic_btn_m.emit_clicked();
            glib::timeout_future(std::time::Duration::from_millis(300)).await;
            {
                let m = media_m.borrow();
                let Some(a) = m.srtp_audio.as_ref() else {
                    fail("srtp_audio disappeared after unmuting");
                };
                if a.is_muted() {
                    fail("Clicking Mic again did not unmute SRTP audio");
                }
            }
            speaker_btn_m.emit_clicked();
            glib::timeout_future(std::time::Duration::from_millis(100)).await;
            if !media_m
                .borrow()
                .srtp_audio
                .as_ref()
                .is_some_and(|a| a.is_speaker_muted())
            {
                fail("SfB Speaker button did not mute SRTP speaker");
            }
            speaker_btn_m.emit_clicked();
            glib::timeout_future(std::time::Duration::from_millis(100)).await;
            if media_m
                .borrow()
                .srtp_audio
                .as_ref()
                .is_some_and(|a| a.is_speaker_muted())
            {
                fail("SfB Speaker button did not unmute SRTP speaker");
            }
            // Mid-call Virtual Background + Device Hot-Switch + HW-Accel toggle + Camera OFF -> ON
            {
                *media_m.borrow().background_effect.write().unwrap() =
                    BackgroundEffect::Preset(BackgroundPreset::ModernOffice);
                glib::timeout_future(std::time::Duration::from_millis(200)).await;
                *media_m.borrow().background_effect.write().unwrap() = BackgroundEffect::Off;
                let mut m = media_m.borrow_mut();
                hot_switch_audio_devices(&mut m);
                hot_switch_camera_device(&mut m, &local_preview_pic_m, &local_preview_frame_m);
                if m.srtp_audio.is_none() || m.srtp_video_tx.is_none() {
                    fail("SfB SRTP mid-call device hot-switch lost audio or video pipeline");
                }
            }
            hw_accel_m.set_active(false);
            glib::timeout_future(std::time::Duration::from_millis(150)).await;
            if conflux_media::is_hw_accel_enabled() || media_m.borrow().srtp_video_tx.is_none() {
                fail("SfB HW-Accel disable did not switch to CPU encoder cleanly");
            }
            hw_accel_m.set_active(true);
            glib::timeout_future(std::time::Duration::from_millis(150)).await;
            cam_btn_m.emit_clicked();
            glib::timeout_future(std::time::Duration::from_millis(150)).await;
            if media_m.borrow().srtp_video_tx.is_some() {
                fail("SfB Camera button OFF did not stop SRTP video sender");
            }
            cam_btn_m.emit_clicked();
            glib::timeout_future(std::time::Duration::from_millis(200)).await;
            if media_m.borrow().srtp_video_tx.is_none() || local_preview_pic_m.paintable().is_none()
            {
                fail("SfB Camera button ON did not restart SRTP video sender & local PiP");
            }

            info!("[media-e2e] Step 5: Leaving meeting cleanly...");
            leave_btn_m.emit_clicked();
            glib::timeout_future(std::time::Duration::from_millis(300)).await;
            if stack_m.visible_child_name().as_deref() != Some("join") {
                fail("Did not return to Pre-Join view after Leave");
            }

            info!("[media-e2e] ALL bidirectional audio + multi-stream video assertions PASSED!");
            app_handle.quit();
        });
    }

    if bbb_e2e_test {
        let window_b = window.clone();
        let probe_btn_b = probe_btn.clone();
        let join_btn_b = join_btn.clone();
        let join_status_b = join_status.clone();
        let stack_b = stack.clone();
        let video_picture_b = video_picture.clone();
        let chat_buf_b = chat_buffer.clone();
        let chat_send_b = chat_send_btn.clone();
        let chat_list_b = chat_list.clone();
        let breakouts_dock_b = breakouts_dock_btn.clone();
        let breakouts_list_b = breakouts_list.clone();
        let breakout_create_b = breakout_create_btn.clone();
        let breakout_close_b = breakout_close_all_btn.clone();
        let breakout_leave_b = breakout_leave_btn.clone();
        let breakout_banner_b = breakout_active_banner.clone();
        let breakout_bc_entry_b = breakout_broadcast_entry.clone();
        let breakout_bc_btn_b = breakout_broadcast_btn.clone();
        let breakout_count_spin_b = breakout_room_count_spin.clone();
        let settings_br_rooms_b = settings_br_rooms_spin.clone();
        let settings_br_dur_b = settings_br_duration_spin.clone();
        let fs_overlay_btn_b = fullscreen_overlay_btn.clone();
        let fs_check_b = fullscreen_check.clone();
        let hide_wb_check_b = hide_whiteboard_check.clone();
        let stage_container_b = stage_container.clone();
        let layout_btn_b = layout_btn.clone();
        let lobby_label_b = lobby_label.clone();
        let leave_btn_b = leave_btn.clone();
        let sidebar_dock_b = sidebar_dock_btn.clone();
        let raise_hand_b = raise_hand_btn.clone();
        let polls_dock_b = polls_dock_btn.clone();
        let poll_q_entry_b = poll_question_entry.clone();
        let poll_start_b = poll_start_yn_btn.clone();
        let poll_publish_b = poll_publish_btn.clone();
        let poll_cancel_b = poll_cancel_btn.clone();
        let poll_options_b = poll_options_box.clone();
        let poll_status_b = poll_status_label.clone();
        let protocol_badge_b = protocol_badge.clone();
        let mic_btn_b = mic_btn.clone();
        let speaker_btn_b = speaker_btn.clone();
        let cam_btn_b = cam_btn.clone();
        let share_btn_b = share_btn.clone();
        let hw_accel_b = hw_accel_check.clone();
        let simulcast_b = simulcast_check.clone();
        let ns_dropdown_b = ns_dropdown.clone();
        let aec_check_b = aec_check.clone();
        let agc_check_b = agc_check.clone();
        let local_pip_b = local_preview_picture.clone();
        let local_pip_frame_b = local_preview_frame.clone();
        let media_b = Rc::clone(&media);
        let app_handle = app.clone();

        glib::spawn_future_local(async move {
            let fail = |msg: &str| -> ! {
                error!("[bbb-e2e] FAILED: {msg}");
                std::process::exit(1);
            };
            let tick = || glib::timeout_future(std::time::Duration::from_millis(120));

            let viewer_only = std::env::var("CONFLUX_BBB_VIEWER_ONLY").is_ok();
            let test_lk_media = std::env::var("CONFLUX_BBB_TEST_LIVEKIT_MEDIA").is_ok();
            let standalone_livekit = std::env::var("CONFLUX_LIVEKIT_UI_E2E").is_ok();
            let jitsi_ui_e2e = std::env::var("CONFLUX_JITSI_UI_E2E").is_ok();
            let matrix_ui_e2e = std::env::var("CONFLUX_MATRIX_UI_E2E").is_ok();
            let cms_ui_e2e = std::env::var("CONFLUX_CMS_UI_E2E").is_ok();
            let expect_fail = std::env::var("CONFLUX_UI_EXPECT_FAIL").ok();

            if let Some(expected_mode) = expect_fail {
                info!(mode = %expected_mode, "[ui-fault-e2e] Verifying real GTK4 UI fault recovery...");
                join_btn_b.emit_clicked();
                let mut handled = false;
                for _ in 0..80 {
                    tick().await;
                    let js = join_status_b.text().to_ascii_lowercase();
                    let ll = lobby_label_b.text().to_ascii_lowercase();
                    let cur = stack_b.visible_child_name().unwrap_or_default();
                    if cur == "meeting" {
                        fail(&format!(
                            "UI unexpectedly entered 'meeting' during expected fault '{expected_mode}'"
                        ));
                    }
                    let matched = match expected_mode.as_str() {
                        "lobby_denied" => {
                            js.contains("denied")
                                || js.contains("reject")
                                || js.contains("declined")
                                || js.contains("not admitted")
                                || ll.contains("denied")
                                || ll.contains("reject")
                        }
                        "unreachable" => {
                            js.contains("fail")
                                || js.contains("error")
                                || js.contains("connect")
                                || js.contains("refused")
                                || js.contains("legacy")
                                || js.contains("2.")
                                || js.contains("unauthorized")
                                || js.contains("passcode")
                                || js.contains("401")
                        }
                        "auth_error" => {
                            js.contains("401")
                                || js.contains("unauthorized")
                                || js.contains("passcode")
                                || js.contains("auth")
                                || js.contains("denied")
                                || js.contains("fail")
                        }
                        "legacy_2x" => {
                            js.contains("2.")
                                || js.contains("legacy")
                                || js.contains("unsupported")
                                || js.contains("3.0")
                                || js.contains("fail")
                        }
                        _ => !js.is_empty(),
                    };
                    if matched {
                        info!(
                            mode = %expected_mode,
                            stack = %cur,
                            join_status = %join_status_b.text(),
                            lobby = %lobby_label_b.text(),
                            "[ui-fault-e2e] Clean GTK4 UI fault recovery verified!"
                        );
                        handled = true;
                        break;
                    }
                }
                if !handled {
                    fail(&format!(
                        "GTK4 UI did not surface fault '{expected_mode}' (stack={:?}, join_status='{}', lobby='{}')",
                        stack_b.visible_child_name(),
                        join_status_b.text(),
                        lobby_label_b.text()
                    ));
                }
                app_handle.quit();
                return;
            }

            if matrix_ui_e2e {
                info!("[matrix-ui-e2e] Step 1: Probing MatrixRTC / Element Call URL...");
                probe_btn_b.emit_clicked();
                for _ in 0..50 {
                    tick().await;
                    if join_status_b.text().contains("MatrixRTC") {
                        break;
                    }
                }
                if !join_status_b.text().contains("MatrixRTC") {
                    fail(&format!(
                        "Expected MatrixRTC probe summary, got '{}'",
                        join_status_b.text()
                    ));
                }
                info!("[matrix-ui-e2e] Step 2: Joining MatrixRTC room...");
                join_btn_b.emit_clicked();
                for _ in 0..90 {
                    tick().await;
                    if stack_b.visible_child_name().as_deref() == Some("meeting") {
                        break;
                    }
                }
                if stack_b.visible_child_name().as_deref() != Some("meeting") {
                    fail(&format!(
                        "Did not enter 'meeting' view on MatrixRTC join (status='{}')",
                        join_status_b.text()
                    ));
                }
                for _ in 0..60 {
                    tick().await;
                    if media_b.borrow().webrtc_mic.is_some()
                        && media_b.borrow().webrtc_outbound_tx.is_some()
                    {
                        break;
                    }
                }
                if media_b.borrow().webrtc_mic.is_none() {
                    fail("MatrixRTC WebRTC mic did not initialize in GTK4 UI");
                }
                if !sidebar_dock_b.get_visible() {
                    fail("Chat dock button must be visible for MatrixRTC");
                }
                if hide_wb_check_b.get_visible() {
                    fail("Hide Whiteboard option must be hidden for MatrixRTC");
                }
                if breakouts_dock_b.property::<bool>("visible") {
                    fail("Breakouts dock button must be hidden for MatrixRTC");
                }
                if !polls_dock_b.property::<bool>("visible") {
                    fail("Polls dock button must be visible for MatrixRTC");
                }
                if !raise_hand_b.is_visible() {
                    fail("Raise Hand button must be visible for MatrixRTC");
                }
                if media_b
                    .borrow()
                    .webrtc_mic
                    .as_ref()
                    .is_some_and(|w| w.is_muted())
                {
                    mic_btn_b.emit_clicked();
                }
                cam_btn_b.emit_clicked();
                let mut av_ok = false;
                for _ in 0..50 {
                    tick().await;
                    let m = media_b.borrow();
                    if m.webrtc_mic
                        .as_ref()
                        .is_some_and(|w| w.sent_packet_count() >= 5)
                        && m.webrtc_video_tx
                            .as_ref()
                            .is_some_and(|v| v.sent_frame_count() >= 3)
                        && local_pip_b.paintable().is_some()
                    {
                        av_ok = true;
                        break;
                    }
                }
                if !av_ok {
                    fail("MatrixRTC mic/webcam did not emit live Opus/VP8 frames in GTK4 UI");
                }
                let mut rx_ok = false;
                for _ in 0..90 {
                    tick().await;
                    let m = media_b.borrow();
                    let audio_rx = m
                        .webrtc_audio_rx_packets
                        .load(std::sync::atomic::Ordering::Relaxed);
                    let has_tile = m
                        .remote_tiles
                        .iter()
                        .any(|t| t.paintable.intrinsic_width() >= 160);
                    if audio_rx >= 15 && has_tile {
                        rx_ok = true;
                        break;
                    }
                }
                if !rx_ok {
                    let m = media_b.borrow();
                    fail(&format!(
                        "Live MatrixRTC GTK4 UI did not decode inbound Opus/VP8 via LiveKit SFU (audio_rx={}, remote_tiles={})",
                        m.webrtc_audio_rx_packets
                            .load(std::sync::atomic::Ordering::Relaxed),
                        m.remote_tiles.len()
                    ));
                }
                chat_buf_b.set_text("Hello from GTK4 MatrixRTC UI!");
                chat_send_b.emit_clicked();
                for _ in 0..10 {
                    tick().await;
                }
                leave_btn_b.emit_clicked();
                tick().await;
                if stack_b.visible_child_name().as_deref() != Some("join") {
                    fail("Did not return to Pre-Join view after leaving MatrixRTC");
                }
                info!("[matrix-ui-e2e] ALL MatrixRTC / Element Call GTK4 UI assertions PASSED!");
                app_handle.quit();
                return;
            }

            if jitsi_ui_e2e {
                info!("[jitsi-ui-e2e] Step 1: Probing Jitsi Meet URL...");
                probe_btn_b.emit_clicked();
                for _ in 0..50 {
                    tick().await;
                    if join_status_b.text().contains("Jitsi Meet") {
                        break;
                    }
                }
                if !join_status_b.text().contains("Jitsi Meet") {
                    fail(&format!(
                        "Expected Jitsi Meet probe summary, got '{}'",
                        join_status_b.text()
                    ));
                }
                info!("[jitsi-ui-e2e] Step 2: Joining Jitsi Meet room...");
                join_btn_b.emit_clicked();
                for _ in 0..80 {
                    tick().await;
                    if stack_b.visible_child_name().as_deref() == Some("meeting") {
                        break;
                    }
                }
                if stack_b.visible_child_name().as_deref() != Some("meeting") {
                    fail(&format!(
                        "Did not enter 'meeting' view on Jitsi Meet join (status='{}')",
                        join_status_b.text()
                    ));
                }
                for _ in 0..60 {
                    tick().await;
                    if media_b.borrow().webrtc_mic.is_some()
                        && media_b.borrow().webrtc_outbound_tx.is_some()
                    {
                        break;
                    }
                }
                if media_b.borrow().webrtc_mic.is_none() {
                    fail("Jitsi Meet WebRTC mic did not initialize in GTK4 UI");
                }
                if !sidebar_dock_b.get_visible() {
                    fail("Chat dock button must be visible for Jitsi Meet");
                }
                if !raise_hand_b.is_visible() {
                    fail("Raise Hand button must be visible for Jitsi Meet");
                }
                if hide_wb_check_b.get_visible() {
                    fail("Hide Whiteboard option must be hidden for Jitsi Meet");
                }
                if !breakouts_dock_b.property::<bool>("visible") {
                    fail("Breakouts dock button must be visible for Jitsi Meet");
                }
                if !polls_dock_b.property::<bool>("visible") {
                    fail("Polls dock button must be visible for Jitsi Meet");
                }
                if media_b
                    .borrow()
                    .webrtc_mic
                    .as_ref()
                    .is_some_and(|w| w.is_muted())
                {
                    mic_btn_b.emit_clicked();
                }
                cam_btn_b.emit_clicked();
                let mut av_ok = false;
                for _ in 0..50 {
                    tick().await;
                    let m = media_b.borrow();
                    if m.webrtc_mic
                        .as_ref()
                        .is_some_and(|w| w.sent_packet_count() >= 5)
                        && m.webrtc_video_tx
                            .as_ref()
                            .is_some_and(|v| v.sent_frame_count() >= 3)
                        && local_pip_b.paintable().is_some()
                    {
                        av_ok = true;
                        break;
                    }
                }
                if !av_ok {
                    fail("Jitsi Meet mic/webcam did not emit live Opus/VP8 frames in GTK4 UI");
                }
                // Wait for real remote JVB audio + decoded video tile from the live peer
                let mut rx_ok = false;
                for _ in 0..90 {
                    tick().await;
                    let m = media_b.borrow();
                    let audio_rx = m
                        .webrtc_audio_rx_packets
                        .load(std::sync::atomic::Ordering::Relaxed);
                    let has_tile = m
                        .remote_tiles
                        .iter()
                        .any(|t| t.paintable.intrinsic_width() >= 160);
                    if audio_rx >= 15 && has_tile {
                        rx_ok = true;
                        break;
                    }
                }
                if !rx_ok {
                    let m = media_b.borrow();
                    fail(&format!(
                        "Live Jitsi Meet GTK4 UI did not decode inbound Opus/VP8 via JVB (audio_rx={}, remote_tiles={})",
                        m.webrtc_audio_rx_packets
                            .load(std::sync::atomic::Ordering::Relaxed),
                        m.remote_tiles.len()
                    ));
                }
                // Verify Raise Hand + Chat send over live Prosody MUC
                raise_hand_b.emit_clicked();
                tick().await;
                chat_buf_b.set_text("Hello from GTK4 Jitsi UI!");
                chat_send_b.emit_clicked();
                for _ in 0..8 {
                    tick().await;
                }
                leave_btn_b.emit_clicked();
                tick().await;
                if stack_b.visible_child_name().as_deref() != Some("join") {
                    fail("Did not return to Pre-Join view after leaving Jitsi Meet");
                }
                info!("[jitsi-ui-e2e] ALL Jitsi Meet GTK4 UI assertions PASSED!");
                app_handle.quit();
                return;
            }

            if standalone_livekit {
                info!("[livekit-ui-e2e] Step 1: Probing standalone LiveKit URL...");
                probe_btn_b.emit_clicked();
                for _ in 0..50 {
                    tick().await;
                    if join_status_b.text().contains("LiveKit") {
                        break;
                    }
                }
                if !join_status_b.text().contains("LiveKit") {
                    fail(&format!(
                        "Expected LiveKit probe summary, got '{}'",
                        join_status_b.text()
                    ));
                }
                info!("[livekit-ui-e2e] Step 2: Joining standalone LiveKit room...");
                join_btn_b.emit_clicked();
                for _ in 0..80 {
                    tick().await;
                    if stack_b.visible_child_name().as_deref() == Some("meeting") {
                        break;
                    }
                }
                if stack_b.visible_child_name().as_deref() != Some("meeting") {
                    fail(&format!(
                        "Did not enter 'meeting' view on LiveKit join (status='{}')",
                        join_status_b.text()
                    ));
                }
                // Wait for WebRTC media bridge
                for _ in 0..60 {
                    tick().await;
                    if media_b.borrow().webrtc_mic.is_some()
                        && media_b.borrow().webrtc_outbound_tx.is_some()
                    {
                        break;
                    }
                }
                if media_b.borrow().webrtc_mic.is_none() {
                    fail("Standalone LiveKit WebRTC mic did not initialize in GTK4 UI");
                }
                // Capability-driven UI assertions: Standalone LiveKit supports DataChannel Chat,
                // while Whiteboard, Breakouts, Polls, and Raise Hand stay hidden.
                if !sidebar_dock_b.get_visible() {
                    fail(
                        "Chat dock button must be visible for Standalone LiveKit DataChannel chat",
                    );
                }
                if hide_wb_check_b.get_visible() {
                    fail("Hide Whiteboard option must be hidden for Standalone LiveKit");
                }
                if breakouts_dock_b.property::<bool>("visible") {
                    fail("Breakouts dock button must be hidden for Standalone LiveKit");
                }
                if polls_dock_b.property::<bool>("visible") {
                    fail("Polls dock button must be hidden for Standalone LiveKit");
                }
                if raise_hand_b.is_visible() {
                    fail("Raise Hand button must be hidden for Standalone LiveKit");
                }
                // Unmute mic + Camera ON -> OFF -> ON + Screen Share ON -> OFF + Speaker mute
                if media_b
                    .borrow()
                    .webrtc_mic
                    .as_ref()
                    .is_some_and(|w| w.is_muted())
                {
                    mic_btn_b.emit_clicked();
                }
                cam_btn_b.emit_clicked();
                let mut av_ok = false;
                for _ in 0..45 {
                    tick().await;
                    let m = media_b.borrow();
                    if m.webrtc_mic
                        .as_ref()
                        .is_some_and(|w| w.sent_packet_count() >= 5)
                        && m.webrtc_video_tx
                            .as_ref()
                            .is_some_and(|v| v.sent_frame_count() >= 3)
                        && local_pip_b.paintable().is_some()
                    {
                        av_ok = true;
                        break;
                    }
                }
                if !av_ok {
                    fail(
                        "Standalone LiveKit mic/webcam did not emit live Opus/VP8 frames in GTK4 UI",
                    );
                }
                if std::env::var("CONFLUX_EXPECT_REMOTE_LIVEKIT_AV").is_ok() {
                    let mut rx_ok = false;
                    for _ in 0..80 {
                        tick().await;
                        let m = media_b.borrow();
                        let audio_rx = m
                            .webrtc_audio_rx_packets
                            .load(std::sync::atomic::Ordering::Relaxed);
                        let has_tile = m
                            .remote_tiles
                            .iter()
                            .any(|t| t.paintable.intrinsic_width() >= 160);
                        if audio_rx >= 20 && has_tile {
                            rx_ok = true;
                            break;
                        }
                    }
                    if !rx_ok {
                        let m = media_b.borrow();
                        fail(&format!(
                            "Live Standalone LiveKit GTK4 UI did not decode inbound Opus/VP8 from remote peer (audio_rx={}, remote_tiles={})",
                            m.webrtc_audio_rx_packets
                                .load(std::sync::atomic::Ordering::Relaxed),
                            m.remote_tiles.len()
                        ));
                    }
                    // Verify GTK4 stage viewport tracking reported the remote LiveKit video mid
                    // and updates priority/dimensions cleanly across layout switches (Gallery -> Speaker -> Gallery)
                    {
                        let remote_mid = {
                            let m = media_b.borrow();
                            let Some(mid) = m.remote_tiles.iter().find_map(|t| t.mid.clone())
                            else {
                                fail("Live Standalone LiveKit remote tile is missing WebRTC mid");
                            };
                            if !m.last_viewport_reports.contains_key(&mid) {
                                fail(&format!(
                                    "GTK4 stage did not emit receive-side viewport report for remote mid '{mid}'"
                                ));
                            }
                            mid
                        };
                        media_b.borrow_mut().layout_mode = LayoutMode::Speaker;
                        rebuild_stage(
                            &stage_container_b,
                            &video_picture_b,
                            &local_pip_frame_b,
                            &media_b,
                            &layout_btn_b,
                        );
                        tick().await;
                        let speaker_vp = media_b
                            .borrow()
                            .last_viewport_reports
                            .get(&remote_mid)
                            .copied();
                        if !speaker_vp.is_some_and(|(w, h, vis, prio)| {
                            vis && w >= 320 && h >= 240 && prio == 1
                        }) {
                            fail(&format!(
                                "Speaker spotlight viewport did not promote remote mid '{remote_mid}' to priority=1: {speaker_vp:?}"
                            ));
                        }
                        media_b.borrow_mut().layout_mode = LayoutMode::Gallery;
                        rebuild_stage(
                            &stage_container_b,
                            &video_picture_b,
                            &local_pip_frame_b,
                            &media_b,
                            &layout_btn_b,
                        );
                        tick().await;
                    }
                }
                // Verify protocol-independent Audio DSP (AI Studio DeepFilterNet3 default + live RNNoise hot-switch)
                // and upgraded video background effects (Guided Filter blur & virtual BG) on Standalone LiveKit!
                {
                    let stats = media_b
                        .borrow()
                        .webrtc_mic
                        .as_ref()
                        .map(|m| m.dsp_stats())
                        .expect("Standalone LiveKit webrtc_mic missing");
                    if stats.df3_frame_count() < 5 {
                        fail(&format!(
                            "Standalone LiveKit mic did not run DeepFilterNet3 AI Studio by default (df3_frames={})",
                            stats.df3_frame_count()
                        ));
                    }
                    media_b
                        .borrow()
                        .audio_dsp
                        .write()
                        .unwrap()
                        .noise_suppression = NoiseSuppressionMode::AiFast;
                    let mut rnn_ok = false;
                    for _ in 0..25 {
                        tick().await;
                        if stats.rnnoise_frame_count() >= 5 {
                            rnn_ok = true;
                            break;
                        }
                    }
                    media_b
                        .borrow()
                        .audio_dsp
                        .write()
                        .unwrap()
                        .noise_suppression = NoiseSuppressionMode::AiStudio;
                    if !rnn_ok {
                        fail(
                            "Standalone LiveKit mic did not hot-switch to RNNoise AI Fast mid-call",
                        );
                    }
                    *media_b.borrow().background_effect.write().unwrap() =
                        BackgroundEffect::StrongBlur;
                    tick().await;
                    tick().await;
                    *media_b.borrow().background_effect.write().unwrap() =
                        BackgroundEffect::Preset(BackgroundPreset::ModernOffice);
                    tick().await;
                    tick().await;
                    *media_b.borrow().background_effect.write().unwrap() = BackgroundEffect::Off;
                }
                // Simultaneous Webcam + Screen Share + Presenter Companion on Standalone LiveKit!
                let cam_frames_before = media_b
                    .borrow()
                    .webrtc_video_tx
                    .as_ref()
                    .map(|v| v.sent_frame_count())
                    .unwrap_or(0);
                share_btn_b.emit_clicked();
                let mut ss_ok = false;
                for _ in 0..40 {
                    tick().await;
                    let m = media_b.borrow();
                    let cam_still_flowing = m
                        .webrtc_video_tx
                        .as_ref()
                        .is_some_and(|v| v.sent_frame_count() > cam_frames_before + 2);
                    let ss_flowing = m
                        .webrtc_screen_tx
                        .as_ref()
                        .is_some_and(|v| v.sent_frame_count() >= 2);
                    let pw_open = m
                        .presenter_window
                        .as_ref()
                        .is_some_and(|pw| pw.is_visible());
                    if m.fake_screen_sharing
                        && ss_flowing
                        && m.screen_audio_active
                        && m.screen_audio_tx_packets() >= 3
                        && cam_still_flowing
                        && local_pip_b.paintable().is_some()
                        && pw_open
                    {
                        ss_ok = true;
                        break;
                    }
                }
                if !ss_ok {
                    let m = media_b.borrow();
                    fail(&format!(
                        "Standalone LiveKit simultaneous webcam + screen share + screen audio + Presenter Companion failed in GTK4 UI: fake_ss={} ss_frames={:?} sa_active={} sa_pkts={} cam_before={} cam_now={:?} pip={} pw_open={}",
                        m.fake_screen_sharing,
                        m.webrtc_screen_tx.as_ref().map(|v| v.sent_frame_count()),
                        m.screen_audio_active,
                        m.screen_audio_tx_packets(),
                        cam_frames_before,
                        m.webrtc_video_tx.as_ref().map(|v| v.sent_frame_count()),
                        local_pip_b.paintable().is_some(),
                        m.presenter_window
                            .as_ref()
                            .is_some_and(|pw| pw.is_visible()),
                    ));
                }
                {
                    let m = media_b.borrow();
                    let Some(ref v) = m.webrtc_video_tx else {
                        fail("Standalone LiveKit webrtc_video_tx missing");
                    };
                    if !v.is_simulcast()
                        || v.active_simulcast_rids() != vec!["q", "h", "f"]
                        || v.layer_sent_frames().iter().any(|(_, c)| *c == 0)
                    {
                        fail(&format!(
                            "Standalone LiveKit multi-layer simulcast (q/h/f) did not encode all 3 layers: active={:?} counts={:?}",
                            v.active_simulcast_rids(),
                            v.layer_sent_frames()
                        ));
                    }
                }
                {
                    if media_b.borrow_mut().toggle_screen_audio() {
                        fail("Standalone LiveKit toggle_screen_audio() did not mute");
                    }
                    if !media_b.borrow_mut().toggle_screen_audio() {
                        fail("Standalone LiveKit toggle_screen_audio() did not unmute");
                    }
                }
                // Verify live adaptive VP8 bitrate downscale & full-round recovery to High on Standalone LiveKit
                {
                    let q = media_b
                        .borrow()
                        .webrtc_quality
                        .clone()
                        .expect("Standalone LiveKit webrtc_quality missing");
                    q.on_bwe_estimate(190_000);
                }
                let mut lk_adapted_down = false;
                for _ in 0..25 {
                    tick().await;
                    let m = media_b.borrow();
                    if m.webrtc_video_tx
                        .as_ref()
                        .is_some_and(|v| v.current_bitrate_bps() <= 160_000)
                    {
                        lk_adapted_down = true;
                        break;
                    }
                }
                if !lk_adapted_down {
                    fail("Standalone LiveKit live vp8enc bitrate did not adapt down under low BWE");
                }
                if media_b
                    .borrow()
                    .webrtc_video_tx
                    .as_ref()
                    .map(|v| v.active_simulcast_rids())
                    .unwrap_or_default()
                    != vec!["q".to_string()]
                {
                    fail("Standalone LiveKit simulcast did not suspend h & f layers under low BWE");
                }
                let lk_frames_degraded_start = media_b
                    .borrow()
                    .webrtc_video_tx
                    .as_ref()
                    .map(|v| v.sent_frame_count())
                    .unwrap_or(0);
                for _ in 0..4 {
                    tick().await;
                }
                let lk_frames_degraded_end = media_b
                    .borrow()
                    .webrtc_video_tx
                    .as_ref()
                    .map(|v| v.sent_frame_count())
                    .unwrap_or(0);
                if lk_frames_degraded_end < lk_frames_degraded_start + 3 {
                    fail(
                        "Standalone LiveKit webcam stopped producing VP8 frames at adapted bitrate",
                    );
                }
                {
                    let q = media_b.borrow().webrtc_quality.clone().unwrap();
                    for _ in 0..10 {
                        q.on_bwe_estimate(1_800_000);
                    }
                }
                let mut lk_recovered = false;
                for _ in 0..25 {
                    tick().await;
                    let m = media_b.borrow();
                    if m.webrtc_quality
                        .as_ref()
                        .is_some_and(|q| q.tier() == VideoQualityTier::High)
                        && m.webrtc_video_tx
                            .as_ref()
                            .is_some_and(|v| v.current_bitrate_bps() >= 470_000)
                    {
                        lk_recovered = true;
                        break;
                    }
                }
                if !lk_recovered {
                    fail(
                        "Standalone LiveKit live vp8enc bitrate did not recover back to High quality after BWE restored",
                    );
                }
                let lk_frames_rec_start = media_b
                    .borrow()
                    .webrtc_video_tx
                    .as_ref()
                    .map(|v| v.sent_frame_count())
                    .unwrap_or(0);
                for _ in 0..4 {
                    tick().await;
                }
                if media_b
                    .borrow()
                    .webrtc_video_tx
                    .as_ref()
                    .map(|v| v.sent_frame_count())
                    .unwrap_or(0)
                    < lk_frames_rec_start + 3
                {
                    fail(
                        "Standalone LiveKit webcam stopped producing VP8 frames after High recovery",
                    );
                }
                if media_b
                    .borrow()
                    .webrtc_video_tx
                    .as_ref()
                    .map(|v| v.active_simulcast_rids())
                    .unwrap_or_default()
                    != vec!["q".to_string(), "h".to_string(), "f".to_string()]
                {
                    fail(
                        "Standalone LiveKit simulcast did not resume all 3 layers (q/h/f) after High recovery",
                    );
                }
                // Verify Settings -> Simulcast toggle (false -> single-layer, true -> 3-layer) + HW-Accel CPU fallback + Standard NS / AEC / AGC
                simulcast_b.set_active(false);
                tick().await;
                if media_b
                    .borrow()
                    .webrtc_video_tx
                    .as_ref()
                    .is_some_and(|v| v.is_simulcast())
                {
                    fail("Disabling Simulcast setting did not rebuild single-layer webcam encoder");
                }
                simulcast_b.set_active(true);
                tick().await;
                if !media_b
                    .borrow()
                    .webrtc_video_tx
                    .as_ref()
                    .is_some_and(|v| v.is_simulcast())
                {
                    fail("Re-enabling Simulcast setting did not restore 3-layer simulcast encoder");
                }
                hw_accel_b.set_active(false);
                tick().await;
                if conflux_media::is_hw_accel_enabled() {
                    fail("Disabling HW-Accel did not switch to CPU fallback on Standalone LiveKit");
                }
                hw_accel_b.set_active(true);
                tick().await;
                ns_dropdown_b.set_selected(2);
                aec_check_b.set_active(false);
                agc_check_b.set_active(false);
                tick().await;
                ns_dropdown_b.set_selected(0);
                aec_check_b.set_active(true);
                agc_check_b.set_active(true);
                tick().await;
                share_btn_b.emit_clicked();
                tick().await;
                {
                    let m = media_b.borrow();
                    if m.webrtc_screen_tx.is_some()
                        || m.screen_audio_active
                        || m.presenter_window
                            .as_ref()
                            .is_some_and(|pw| pw.is_visible())
                    {
                        fail(
                            "Standalone LiveKit screen share stop did not clean up screen sender, screen audio & Presenter Companion",
                        );
                    }
                    if m.webrtc_video_tx.is_none() || local_pip_b.paintable().is_none() {
                        fail(
                            "Standalone LiveKit webcam did not remain active after stopping screen share",
                        );
                    }
                }
                cam_btn_b.emit_clicked();
                tick().await;
                speaker_btn_b.emit_clicked();
                tick().await;
                if !media_b
                    .borrow()
                    .webrtc_speaker_muted
                    .load(std::sync::atomic::Ordering::Relaxed)
                {
                    fail("Speaker mute did not toggle on Standalone LiveKit");
                }
                speaker_btn_b.emit_clicked();
                tick().await;
                leave_btn_b.emit_clicked();
                tick().await;
                if stack_b.visible_child_name().as_deref() != Some("join") {
                    fail("Did not return to Pre-Join view after leaving Standalone LiveKit");
                }
                info!("[livekit-ui-e2e] ALL Standalone LiveKit GTK4 UI assertions PASSED!");
                app_handle.quit();
                return;
            }

            if cms_ui_e2e {
                info!("[cms-ui-e2e] Step 1: Probing Cisco Meeting Server URL...");
                probe_btn_b.emit_clicked();
                for _ in 0..50 {
                    tick().await;
                    if join_status_b.text().contains("Cisco Meeting Server") {
                        break;
                    }
                }
                if !join_status_b.text().contains("Cisco Meeting Server") {
                    fail(&format!(
                        "Expected Cisco Meeting Server probe summary, got '{}'",
                        join_status_b.text()
                    ));
                }

                info!("[cms-ui-e2e] Step 2: Joining Cisco Meeting Server room...");
                let expect_cms_bidir = std::env::var("CONFLUX_EXPECT_CMS_BIDIR").is_ok();
                join_btn_b.emit_clicked();
                let mut saw_cms_lobby = false;
                for _ in 0..80 {
                    tick().await;
                    match stack_b.visible_child_name().as_deref() {
                        Some("lobby") => saw_cms_lobby = true,
                        Some("meeting") if !expect_cms_bidir || saw_cms_lobby => break,
                        _ => {}
                    }
                }
                if expect_cms_bidir && !saw_cms_lobby {
                    fail("Expected CMS Waiting Room / Lobby page before meeting admission");
                }
                if stack_b.visible_child_name().as_deref() != Some("meeting") {
                    fail(&format!(
                        "Did not enter 'meeting' view on CMS join (status='{}')",
                        join_status_b.text()
                    ));
                }
                for _ in 0..60 {
                    tick().await;
                    if media_b.borrow().webrtc_mic.is_some()
                        && media_b.borrow().webrtc_outbound_tx.is_some()
                    {
                        break;
                    }
                }
                if media_b.borrow().webrtc_mic.is_none() {
                    fail("CMS WebRTC mic did not initialize in GTK4 UI");
                }

                // Capability-driven UI assertions: CMS exposes Raise Hand + Chat, NOT Breakouts, Polls, or BBB Whiteboard
                if breakouts_dock_b.property::<bool>("visible") {
                    fail("Breakouts dock button must be hidden for Cisco Meeting Server");
                }
                if polls_dock_b.property::<bool>("visible") {
                    fail("Polls dock button must be hidden for Cisco Meeting Server");
                }
                if hide_wb_check_b.get_visible() {
                    fail("Hide Whiteboard option must be hidden for Cisco Meeting Server");
                }
                if !raise_hand_b.get_visible() {
                    fail("Raise Hand button must be visible for Cisco Meeting Server");
                }
                // Exercise Raise Hand toggle
                raise_hand_b.emit_clicked();
                tick().await;
                raise_hand_b.emit_clicked();
                tick().await;

                // Exercise Chat send & rendered row
                chat_buf_b.set_text("Hello CMS from GTK4 UI!");
                chat_send_b.emit_clicked();
                let mut chat_rendered = false;
                for _ in 0..35 {
                    tick().await;
                    let mut child = chat_list_b.first_child();
                    while let Some(w) = child {
                        if w.first_child().is_some() {
                            chat_rendered = true;
                            break;
                        }
                        child = w.next_sibling();
                    }
                    if chat_rendered {
                        break;
                    }
                }
                if !chat_rendered {
                    fail("CMS chat message did not render in GTK4 chat list");
                }

                // Unmute mic + Camera ON
                if media_b
                    .borrow()
                    .webrtc_mic
                    .as_ref()
                    .is_some_and(|w| w.is_muted())
                {
                    mic_btn_b.emit_clicked();
                }
                cam_btn_b.emit_clicked();
                let mut av_ok = false;
                for _ in 0..45 {
                    tick().await;
                    let m = media_b.borrow();
                    if m.webrtc_mic
                        .as_ref()
                        .is_some_and(|w| w.sent_packet_count() >= 5)
                        && m.webrtc_video_tx
                            .as_ref()
                            .is_some_and(|v| v.sent_frame_count() >= 3)
                        && local_pip_b.paintable().is_some()
                    {
                        av_ok = true;
                        break;
                    }
                }
                if !av_ok {
                    fail("CMS mic/webcam did not emit live Opus/VP8 frames in GTK4 UI");
                }
                if expect_cms_bidir {
                    let mut cms_rx_ok = false;
                    for _ in 0..60 {
                        tick().await;
                        let m = media_b.borrow();
                        let rx_a = m
                            .webrtc_audio_rx_packets
                            .load(std::sync::atomic::Ordering::Relaxed);
                        let has_tile = m
                            .remote_tiles
                            .iter()
                            .any(|t| t.paintable.intrinsic_width() >= 320);
                        if rx_a >= 10 && has_tile {
                            cms_rx_ok = true;
                            break;
                        }
                    }
                    if !cms_rx_ok {
                        let m = media_b.borrow();
                        fail(&format!(
                            "CMS GTK4 UI did not decode inbound DTLS-SRTP Opus/VP8 from remote peer (rx_audio={}, tiles={})",
                            m.webrtc_audio_rx_packets
                                .load(std::sync::atomic::Ordering::Relaxed),
                            m.remote_tiles.len()
                        ));
                    }
                }

                // Verify protocol-independent Audio DSP (DeepFilterNet3 AI Studio default + RNNoise hot-switch)
                // and Guided-Filter video background effects on CMS!
                {
                    let stats = media_b
                        .borrow()
                        .webrtc_mic
                        .as_ref()
                        .map(|m| m.dsp_stats())
                        .expect("CMS webrtc_mic missing");
                    if stats.df3_frame_count() < 5 {
                        fail(&format!(
                            "CMS mic did not run DeepFilterNet3 AI Studio by default (df3_frames={})",
                            stats.df3_frame_count()
                        ));
                    }
                    media_b
                        .borrow()
                        .audio_dsp
                        .write()
                        .unwrap()
                        .noise_suppression = NoiseSuppressionMode::AiFast;
                    let mut rnn_ok = false;
                    for _ in 0..25 {
                        tick().await;
                        if stats.rnnoise_frame_count() >= 5 {
                            rnn_ok = true;
                            break;
                        }
                    }
                    media_b
                        .borrow()
                        .audio_dsp
                        .write()
                        .unwrap()
                        .noise_suppression = NoiseSuppressionMode::AiStudio;
                    if !rnn_ok {
                        fail("CMS mic did not hot-switch to RNNoise AI Fast mid-call");
                    }
                    *media_b.borrow().background_effect.write().unwrap() =
                        BackgroundEffect::StrongBlur;
                    tick().await;
                    tick().await;
                    *media_b.borrow().background_effect.write().unwrap() =
                        BackgroundEffect::Preset(BackgroundPreset::ModernOffice);
                    tick().await;
                    tick().await;
                    *media_b.borrow().background_effect.write().unwrap() = BackgroundEffect::Off;
                }

                // Simultaneous Webcam + Screen Share + Presenter Companion on CMS!
                let cam_frames_before = media_b
                    .borrow()
                    .webrtc_video_tx
                    .as_ref()
                    .map(|v| v.sent_frame_count())
                    .unwrap_or(0);
                share_btn_b.emit_clicked();
                let mut ss_ok = false;
                for _ in 0..40 {
                    tick().await;
                    let m = media_b.borrow();
                    let cam_still_flowing = m
                        .webrtc_video_tx
                        .as_ref()
                        .is_some_and(|v| v.sent_frame_count() > cam_frames_before + 2);
                    let ss_flowing = m
                        .webrtc_screen_tx
                        .as_ref()
                        .is_some_and(|v| v.sent_frame_count() >= 2);
                    let pw_open = m
                        .presenter_window
                        .as_ref()
                        .is_some_and(|pw| pw.is_visible());
                    if m.fake_screen_sharing
                        && ss_flowing
                        && m.screen_audio_active
                        && m.screen_audio_tx_packets() >= 3
                        && cam_still_flowing
                        && local_pip_b.paintable().is_some()
                        && pw_open
                    {
                        ss_ok = true;
                        break;
                    }
                }
                if !ss_ok {
                    fail(
                        "CMS simultaneous webcam + screen share + screen audio + Presenter Companion failed in GTK4 UI",
                    );
                }
                {
                    if media_b.borrow_mut().toggle_screen_audio() {
                        fail("CMS toggle_screen_audio() did not mute");
                    }
                    if !media_b.borrow_mut().toggle_screen_audio() {
                        fail("CMS toggle_screen_audio() did not unmute");
                    }
                    // Verify CMS MixIntoMainAudio Screen Share Audio keeps streaming while mic is muted!
                    mic_btn_b.emit_clicked();
                    tick().await;
                    let sa_before = media_b.borrow().screen_audio_tx_packets();
                    glib::timeout_future(std::time::Duration::from_millis(320)).await;
                    {
                        let m = media_b.borrow();
                        let mic_muted = m.webrtc_mic.as_ref().is_some_and(|w| w.is_muted());
                        if !mic_muted || m.screen_audio_tx_packets() <= sa_before {
                            fail("CMS Screen Share Audio did not keep flowing while mic was muted");
                        }
                    }
                    mic_btn_b.emit_clicked();
                    tick().await;
                }

                // Adaptive VP8 bitrate full round (Degraded -> Recovered to High) on CMS!
                {
                    let q = media_b
                        .borrow()
                        .webrtc_quality
                        .clone()
                        .expect("CMS webrtc_quality missing");
                    q.on_bwe_estimate(190_000);
                }
                let mut cms_adapted_down = false;
                for _ in 0..25 {
                    tick().await;
                    let m = media_b.borrow();
                    if m.webrtc_video_tx
                        .as_ref()
                        .is_some_and(|v| v.current_bitrate_bps() <= 160_000)
                    {
                        cms_adapted_down = true;
                        break;
                    }
                }
                if !cms_adapted_down {
                    fail("CMS live vp8enc bitrate did not adapt down under low BWE");
                }
                {
                    let q = media_b.borrow().webrtc_quality.clone().unwrap();
                    for _ in 0..10 {
                        q.on_bwe_estimate(1_800_000);
                    }
                }
                let mut cms_recovered = false;
                for _ in 0..25 {
                    tick().await;
                    let m = media_b.borrow();
                    if m.webrtc_quality
                        .as_ref()
                        .is_some_and(|q| q.tier() == VideoQualityTier::High)
                        && m.webrtc_video_tx
                            .as_ref()
                            .is_some_and(|v| v.current_bitrate_bps() >= 470_000)
                    {
                        cms_recovered = true;
                        break;
                    }
                }
                if !cms_recovered {
                    fail("CMS live vp8enc bitrate did not recover back to High quality");
                }

                // Stop Screen Share -> verify webcam stays active & Presenter Companion closes
                share_btn_b.emit_clicked();
                tick().await;
                {
                    let m = media_b.borrow();
                    if m.webrtc_screen_tx.is_some()
                        || m.screen_audio_active
                        || m.presenter_window
                            .as_ref()
                            .is_some_and(|pw| pw.is_visible())
                    {
                        fail(
                            "CMS screen share stop did not clean up screen sender, screen audio & Presenter Companion",
                        );
                    }
                    if m.webrtc_video_tx.is_none() || local_pip_b.paintable().is_none() {
                        fail("CMS webcam did not remain active after stopping screen share");
                    }
                }

                cam_btn_b.emit_clicked();
                tick().await;
                if media_b.borrow().webrtc_video_tx.is_some() {
                    fail("CMS Camera OFF did not stop WebRTC webcam sender");
                }
                cam_btn_b.emit_clicked();
                tick().await;
                if media_b.borrow().webrtc_video_tx.is_none() {
                    fail("CMS Camera ON did not restart WebRTC webcam sender");
                }
                // Speaker mute, mid-call device hot-switch, and HW-Accel CPU fallback on CMS
                speaker_btn_b.emit_clicked();
                tick().await;
                if !media_b
                    .borrow()
                    .webrtc_speaker_muted
                    .load(std::sync::atomic::Ordering::Relaxed)
                {
                    fail("CMS Speaker mute button did not mute WebRTC audio player");
                }
                speaker_btn_b.emit_clicked();
                tick().await;
                {
                    let mut m = media_b.borrow_mut();
                    hot_switch_audio_devices(&mut m);
                    hot_switch_camera_device(&mut m, &local_pip_b, &local_pip_frame_b);
                    if m.webrtc_mic.is_none() || m.webrtc_video_tx.is_none() {
                        fail("CMS mid-call device hot-switch lost mic or camera pipeline");
                    }
                }
                hw_accel_b.set_active(false);
                tick().await;
                hw_accel_b.set_active(true);
                tick().await;
                cam_btn_b.emit_clicked();
                tick().await;
                leave_btn_b.emit_clicked();
                tick().await;
                if stack_b.visible_child_name().as_deref() != Some("join") {
                    fail("Did not return to Pre-Join view after leaving Cisco Meeting Server");
                }
                info!("[cms-ui-e2e] ALL Cisco Meeting Server GTK4 UI assertions PASSED!");
                app_handle.quit();
                return;
            }

            let is_interop = std::env::var("CONFLUX_BBB_UI_INTEROP_DIR").is_ok();
            info!("[bbb-e2e] Step 1: Probing meeting URL...");
            probe_btn_b.emit_clicked();
            for _ in 0..50 {
                tick().await;
                let t = join_status_b.text();
                if t.contains("BigBlueButton") || (is_interop && t.contains("Cisco Meeting Server"))
                {
                    break;
                }
            }
            let probe_txt = join_status_b.text();
            if !(probe_txt.contains("BigBlueButton")
                || (is_interop && probe_txt.contains("Cisco Meeting Server")))
            {
                fail(&format!(
                    "Expected BigBlueButton or Cisco Meeting Server probe summary, got '{probe_txt}'"
                ));
            }

            info!("[bbb-e2e] Step 2: Joining BBB meeting...");
            join_btn_b.emit_clicked();
            for _ in 0..80 {
                tick().await;
                if stack_b.visible_child_name().as_deref() == Some("meeting") {
                    break;
                }
            }
            if stack_b.visible_child_name().as_deref() != Some("meeting") {
                fail(&format!(
                    "Did not transition to 'meeting' view on BBB join (stack={:?}, status='{}')",
                    stack_b.visible_child_name(),
                    join_status_b.text()
                ));
            }

            // Live interop mode (`CONFLUX_BBB_UI_INTEROP_DIR`): drive the REAL GTK4 UI via
            // command files so external browser-interop harnesses (Playwright + BBB 3.0/4.0)
            // can exercise every real button handler, inspect live GTK4 remote video paintables,
            // and capture authentic GTK4 window PNG snapshots.
            if let Ok(interop_dir) = std::env::var("CONFLUX_BBB_UI_INTEROP_DIR") {
                let dir = std::path::PathBuf::from(interop_dir);
                let _ = std::fs::create_dir_all(&dir);
                for _ in 0..80 {
                    tick().await;
                    if media_b.borrow().webrtc_outbound_tx.is_some()
                        && media_b.borrow().webrtc_mic.is_some()
                    {
                        break;
                    }
                }
                if media_b.borrow().webrtc_outbound_tx.is_none() {
                    fail("WebRTC media bridge did not initialize in live UI interop mode");
                }
                let write_metrics = |path: &std::path::Path| {
                    let m = media_b.borrow();
                    let mut chat_count = 0usize;
                    let mut c = chat_list_b.first_child();
                    while let Some(w) = c {
                        chat_count += 1;
                        c = w.next_sibling();
                    }
                    let tiles: Vec<serde_json::Value> = m
                        .remote_tiles
                        .iter()
                        .map(|t| {
                            serde_json::json!({
                                "ssrc": t.ssrc,
                                "label": t.label,
                                "width": t.paintable.intrinsic_width(),
                                "height": t.paintable.intrinsic_height(),
                            })
                        })
                        .collect();
                    let payload = serde_json::json!({
                        "protocolBadge": protocol_badge_b.text().to_string(),
                        "micMuted": m.webrtc_mic.as_ref().map(|w| w.is_muted()).unwrap_or(true),
                        "micSentPackets": m.webrtc_mic.as_ref().map(|w| w.sent_packet_count()).unwrap_or(0),
                        "audioRxPackets": m.webrtc_audio_rx_packets.load(std::sync::atomic::Ordering::Relaxed),
                        "videoTxFrames": m.webrtc_video_tx.as_ref().map(|v| v.sent_frame_count()).unwrap_or(0),
                        "simulcastEnabled": m.webrtc_video_tx.as_ref().is_some_and(|v| v.is_simulcast()),
                        "simulcastActiveRids": m.webrtc_video_tx.as_ref().map(|v| v.active_simulcast_rids()).unwrap_or_default(),
                        "simulcastLayerFrames": m.webrtc_video_tx.as_ref().map(|v| {
                            v.layer_sent_frames().into_iter().collect::<std::collections::BTreeMap<_, _>>()
                        }).unwrap_or_default(),
                        "screenTxFrames": m.webrtc_screen_tx.as_ref().map(|v| v.sent_frame_count()).unwrap_or(0),
                        "screenAudioActive": m.screen_audio_active,
                        "screenAudioTxPackets": m.screen_audio_tx_packets(),
                        "camActive": m.webrtc_video_tx.is_some(),
                        "screenSharing": m.webrtc_screen_tx.is_some() || m.fake_screen_sharing || m.screencast.is_some(),
                        "presenterWindowVisible": m.presenter_window.as_ref().is_some_and(|pw| pw.is_visible()),
                        "stageIsWhiteboard": m.stage_is_whiteboard,
                        "stageWidth": video_picture_b.paintable().map(|p| p.intrinsic_width()).unwrap_or(0),
                        "stageHeight": video_picture_b.paintable().map(|p| p.intrinsic_height()).unwrap_or(0),
                        "speakerMuted": m.webrtc_speaker_muted.load(std::sync::atomic::Ordering::Relaxed),
                        "hwAccelEnabled": conflux_media::is_hw_accel_enabled(),
                        "localPipVisible": local_pip_frame_b.is_visible(),
                        "localPipWidth": local_pip_b.paintable().map(|p| p.intrinsic_width()).unwrap_or(0),
                        "localPipHeight": local_pip_b.paintable().map(|p| p.intrinsic_height()).unwrap_or(0),
                        "chatCount": chat_count,
                        "remoteTiles": tiles,
                    });
                    let _ = std::fs::write(
                        path,
                        serde_json::to_string_pretty(&payload).unwrap_or_default(),
                    );
                };
                let cmd_file = dir.join("cmd.txt");
                let ack_file = dir.join("ack.txt");
                let metrics_file = dir.join("metrics.json");
                let status_file = dir.join("status.txt");
                write_metrics(&metrics_file);
                let _ = std::fs::write(&status_file, "joined");
                let mut last_seq = String::new();
                for _ in 0..1500 {
                    tick().await;
                    write_metrics(&metrics_file);
                    let Ok(raw) = std::fs::read_to_string(&cmd_file) else {
                        continue;
                    };
                    let trimmed = raw.trim().to_string();
                    if trimmed.is_empty() || trimmed == last_seq {
                        continue;
                    }
                    last_seq = trimmed.clone();
                    let (seq, cmd) = trimmed.split_once(':').unwrap_or(("0", trimmed.as_str()));
                    info!(seq, cmd, "[bbb-e2e][ui-interop] Executing UI command");
                    match cmd {
                        "mic_on" => {
                            if media_b
                                .borrow()
                                .webrtc_mic
                                .as_ref()
                                .is_some_and(|w| w.is_muted())
                            {
                                mic_btn_b.emit_clicked();
                            }
                        }
                        "mic_off" => {
                            if media_b
                                .borrow()
                                .webrtc_mic
                                .as_ref()
                                .is_some_and(|w| !w.is_muted())
                            {
                                mic_btn_b.emit_clicked();
                            }
                        }
                        "cam_on" => {
                            let is_cam = media_b.borrow().webrtc_video_tx.is_some();
                            if !is_cam {
                                cam_btn_b.emit_clicked();
                            }
                        }
                        "cam_off" => {
                            let is_cam = media_b.borrow().webrtc_video_tx.is_some();
                            if is_cam {
                                cam_btn_b.emit_clicked();
                            }
                        }
                        "ss_on" => {
                            let is_ss = {
                                let m = media_b.borrow();
                                m.webrtc_screen_tx.is_some()
                                    || m.fake_screen_sharing
                                    || m.screencast.is_some()
                            };
                            if !is_ss {
                                share_btn_b.emit_clicked();
                            }
                        }
                        "ss_off" => {
                            let is_ss = {
                                let m = media_b.borrow();
                                m.webrtc_screen_tx.is_some()
                                    || m.fake_screen_sharing
                                    || m.screencast.is_some()
                            };
                            if is_ss {
                                share_btn_b.emit_clicked();
                            }
                        }
                        "sa_toggle" => {
                            media_b.borrow_mut().toggle_screen_audio();
                        }
                        "speaker_toggle" => {
                            speaker_btn_b.emit_clicked();
                        }
                        "hw_accel_off" => {
                            conflux_media::set_hw_accel_enabled(false);
                        }
                        "hw_accel_on" => {
                            conflux_media::set_hw_accel_enabled(true);
                        }
                        "hand_toggle" => {
                            if raise_hand_b.is_visible() {
                                raise_hand_b.emit_clicked();
                            }
                        }
                        "sidebar" => {
                            sidebar_dock_b.emit_clicked();
                        }
                        "leave" => {
                            write_metrics(&metrics_file);
                            leave_btn_b.emit_clicked();
                            for _ in 0..25 {
                                tick().await;
                                if stack_b.visible_child_name().as_deref() == Some("join") {
                                    break;
                                }
                            }
                            let _ = std::fs::write(&ack_file, format!("{seq}:ok"));
                            let _ = std::fs::write(&status_file, "left");
                            app_handle.quit();
                            return;
                        }
                        other => {
                            if let Some(msg) = other.strip_prefix("chat:") {
                                chat_buf_b.set_text(msg);
                                chat_send_b.emit_clicked();
                            } else if let Some(fname) = other.strip_prefix("snap:") {
                                let p = dir.join(fname);
                                let mut last_err = None;
                                for _ in 0..5 {
                                    match capture_window_snapshot(&window_b, &p) {
                                        Ok(()) => {
                                            last_err = None;
                                            break;
                                        }
                                        Err(e) => {
                                            last_err = Some(e);
                                            tick().await;
                                        }
                                    }
                                }
                                if let Some(e) = last_err {
                                    error!(error = %e, "UI interop snapshot failed");
                                }
                            }
                        }
                    }
                    tick().await;
                    write_metrics(&metrics_file);
                    let _ = std::fs::write(&ack_file, format!("{seq}:ok"));
                }
                fail("Timed out waiting for 'leave' command in CONFLUX_BBB_UI_INTEROP_DIR mode");
            }

            info!("[bbb-e2e] Step 3: Verifying Breakouts capability & Read-Only Whiteboard...");
            for _ in 0..60 {
                tick().await;
                if breakouts_dock_b.property::<bool>("visible")
                    && media_b.borrow().rdp_active
                    && video_picture_b.paintable().is_some()
                {
                    break;
                }
            }
            if !breakouts_dock_b.property::<bool>("visible") {
                fail("Breakouts dock button did not become visible for BBB backend");
            }
            if !polls_dock_b.property::<bool>("visible") {
                fail("Polls dock button did not become visible for BBB backend");
            }
            if !protocol_badge_b.is_visible() || protocol_badge_b.text().is_empty() {
                fail(&format!(
                    "Protocol badge not visible in meeting header (visible={}, text='{}')",
                    protocol_badge_b.is_visible(),
                    protocol_badge_b.text()
                ));
            }
            if !media_b.borrow().rdp_active || video_picture_b.paintable().is_none() {
                fail("Read-only BBB whiteboard slide did not render onto stage");
            }
            // Verify presentation zoom 150% -> 100% never blanks the stage AND hide_whiteboard toggles cleanly
            {
                media_b.borrow_mut().screen_zoom = 1.5;
                rebuild_stage(
                    &stage_container_b,
                    &video_picture_b,
                    &local_pip_frame_b,
                    &media_b,
                    &layout_btn_b,
                );
                tick().await;
                media_b.borrow_mut().screen_zoom = 1.0;
                rebuild_stage(
                    &stage_container_b,
                    &video_picture_b,
                    &local_pip_frame_b,
                    &media_b,
                    &layout_btn_b,
                );
                tick().await;
                if video_picture_b.paintable().is_none() {
                    fail(
                        "Whiteboard/presentation paintable became None after zooming 150% -> 100%",
                    );
                }
                hide_wb_check_b.set_active(true);
                tick().await;
                if !media_b.borrow().hide_whiteboard {
                    fail("Hide Whiteboard toggle did not set media.hide_whiteboard");
                }
                hide_wb_check_b.set_active(false);
                tick().await;
                if media_b.borrow().hide_whiteboard || video_picture_b.paintable().is_none() {
                    fail("Unchecking Hide Whiteboard did not restore presentation paintable");
                }
            }

            if test_lk_media {
                info!("[bbb-e2e] Verifying LiveKit WebRTC Opus mic + VP8 webcam inside GTK4 UI...");
                for _ in 0..50 {
                    tick().await;
                    if media_b.borrow().webrtc_mic.is_some() {
                        break;
                    }
                }
                if media_b.borrow().webrtc_mic.is_none() {
                    fail("LiveKit WebRTC mic sender did not initialize in GTK4 UI");
                }
                // Unmute mic if muted, verify real Opus packets produced
                if media_b
                    .borrow()
                    .webrtc_mic
                    .as_ref()
                    .is_some_and(|w| w.is_muted())
                {
                    mic_btn_b.emit_clicked();
                }
                // Enable webcam -> verify VP8 frames + live PiP paintable
                cam_btn_b.emit_clicked();
                let mut media_flowing = false;
                for _ in 0..40 {
                    tick().await;
                    let m = media_b.borrow();
                    let audio_ok = m
                        .webrtc_mic
                        .as_ref()
                        .is_some_and(|w| w.sent_packet_count() >= 5);
                    let video_ok = m
                        .webrtc_video_tx
                        .as_ref()
                        .is_some_and(|v| v.sent_frame_count() >= 3);
                    if audio_ok && video_ok && local_pip_b.paintable().is_some() {
                        media_flowing = true;
                        break;
                    }
                }
                if !media_flowing {
                    fail("LiveKit WebRTC mic/webcam did not emit live Opus/VP8 frames in GTK4 UI");
                }
                // Verify WebRTC speaker mute toggle + mid-call device hot-switching
                speaker_btn_b.emit_clicked();
                tick().await;
                if !media_b
                    .borrow()
                    .webrtc_speaker_muted
                    .load(std::sync::atomic::Ordering::Relaxed)
                {
                    fail("Speaker mute button did not mute WebRTC audio player");
                }
                speaker_btn_b.emit_clicked();
                tick().await;
                if media_b
                    .borrow()
                    .webrtc_speaker_muted
                    .load(std::sync::atomic::Ordering::Relaxed)
                {
                    fail("Speaker mute button did not unmute WebRTC audio player");
                }
                {
                    let mut m = media_b.borrow_mut();
                    hot_switch_audio_devices(&mut m);
                    hot_switch_camera_device(&mut m, &local_pip_b, &local_pip_frame_b);
                    if m.webrtc_mic.is_none() || m.webrtc_video_tx.is_none() {
                        fail("WebRTC mid-call device hot-switch lost mic or camera pipeline");
                    }
                }
                // Verify AI Studio (DeepFilterNet3) default + live RNNoise hot-switch + Guided Filter BG effects on BBB 4.0 LiveKit!
                {
                    let stats = media_b
                        .borrow()
                        .webrtc_mic
                        .as_ref()
                        .map(|m| m.dsp_stats())
                        .expect("BBB 4.0 LiveKit webrtc_mic missing");
                    let mut df_ok = false;
                    for _ in 0..25 {
                        tick().await;
                        if stats.df3_frame_count() >= 5 {
                            df_ok = true;
                            break;
                        }
                    }
                    if !df_ok {
                        fail("BBB 4.0 LiveKit mic did not run DeepFilterNet3 AI Studio by default");
                    }
                    media_b
                        .borrow()
                        .audio_dsp
                        .write()
                        .unwrap()
                        .noise_suppression = NoiseSuppressionMode::AiFast;
                    let mut rnn_ok = false;
                    for _ in 0..25 {
                        tick().await;
                        if stats.rnnoise_frame_count() >= 5 {
                            rnn_ok = true;
                            break;
                        }
                    }
                    media_b
                        .borrow()
                        .audio_dsp
                        .write()
                        .unwrap()
                        .noise_suppression = NoiseSuppressionMode::AiStudio;
                    if !rnn_ok {
                        fail("BBB 4.0 LiveKit mic did not hot-switch to RNNoise AI Fast mid-call");
                    }
                    *media_b.borrow().background_effect.write().unwrap() =
                        BackgroundEffect::StrongBlur;
                    tick().await;
                    tick().await;
                    *media_b.borrow().background_effect.write().unwrap() = BackgroundEffect::Off;
                }
                // Verify BBB 4.0 LiveKit simultaneous Webcam + Screen Share + Presenter Companion!
                let lk_cam_before = media_b
                    .borrow()
                    .webrtc_video_tx
                    .as_ref()
                    .map(|v| v.sent_frame_count())
                    .unwrap_or(0);
                share_btn_b.emit_clicked();
                let mut lk_dual_ok = false;
                for _ in 0..40 {
                    tick().await;
                    let m = media_b.borrow();
                    let cam_ok = m
                        .webrtc_video_tx
                        .as_ref()
                        .is_some_and(|v| v.sent_frame_count() > lk_cam_before + 2);
                    let ss_ok = m
                        .webrtc_screen_tx
                        .as_ref()
                        .is_some_and(|v| v.sent_frame_count() >= 2);
                    let pw_open = m
                        .presenter_window
                        .as_ref()
                        .is_some_and(|pw| pw.is_visible());
                    if cam_ok
                        && ss_ok
                        && m.screen_audio_active
                        && m.screen_audio_tx_packets() >= 3
                        && pw_open
                        && local_pip_b.paintable().is_some()
                    {
                        lk_dual_ok = true;
                        break;
                    }
                }
                if !lk_dual_ok {
                    fail(
                        "BBB 4.0 LiveKit simultaneous webcam + screen share + screen audio + Presenter Companion failed in GTK4 UI",
                    );
                }
                {
                    let m = media_b.borrow();
                    let Some(ref v) = m.webrtc_video_tx else {
                        fail("BBB 4.0 LiveKit webrtc_video_tx missing");
                    };
                    if !v.is_simulcast()
                        || v.active_simulcast_rids() != vec!["q", "h", "f"]
                        || v.layer_sent_frames().iter().any(|(_, c)| *c == 0)
                    {
                        fail(&format!(
                            "BBB 4.0 LiveKit multi-layer simulcast (q/h/f) did not encode all 3 layers: active={:?} counts={:?}",
                            v.active_simulcast_rids(),
                            v.layer_sent_frames()
                        ));
                    }
                }
                {
                    if media_b.borrow_mut().toggle_screen_audio() {
                        fail("BBB 4.0 LiveKit toggle_screen_audio() did not mute");
                    }
                    if !media_b.borrow_mut().toggle_screen_audio() {
                        fail("BBB 4.0 LiveKit toggle_screen_audio() did not unmute");
                    }
                }
                // Verify live adaptive VP8 bitrate downscale & full-round recovery to High on BBB 4.0 LiveKit
                {
                    let q = media_b
                        .borrow()
                        .webrtc_quality
                        .clone()
                        .expect("BBB 4.0 LiveKit webrtc_quality missing");
                    q.on_bwe_estimate(190_000);
                }
                let mut bbb4_adapted_down = false;
                for _ in 0..25 {
                    tick().await;
                    let m = media_b.borrow();
                    if m.webrtc_video_tx
                        .as_ref()
                        .is_some_and(|v| v.current_bitrate_bps() <= 160_000)
                    {
                        bbb4_adapted_down = true;
                        break;
                    }
                }
                if !bbb4_adapted_down {
                    fail("BBB 4.0 LiveKit live vp8enc bitrate did not adapt down under low BWE");
                }
                let bbb4_frames_deg_start = media_b
                    .borrow()
                    .webrtc_video_tx
                    .as_ref()
                    .map(|v| v.sent_frame_count())
                    .unwrap_or(0);
                for _ in 0..4 {
                    tick().await;
                }
                if media_b
                    .borrow()
                    .webrtc_video_tx
                    .as_ref()
                    .map(|v| v.sent_frame_count())
                    .unwrap_or(0)
                    < bbb4_frames_deg_start + 3
                {
                    fail("BBB 4.0 LiveKit webcam stopped producing VP8 frames at adapted bitrate");
                }
                {
                    let q = media_b.borrow().webrtc_quality.clone().unwrap();
                    for _ in 0..10 {
                        q.on_bwe_estimate(1_800_000);
                    }
                }
                let mut bbb4_recovered = false;
                for _ in 0..25 {
                    tick().await;
                    let m = media_b.borrow();
                    if m.webrtc_quality
                        .as_ref()
                        .is_some_and(|q| q.tier() == VideoQualityTier::High)
                        && m.webrtc_video_tx
                            .as_ref()
                            .is_some_and(|v| v.current_bitrate_bps() >= 470_000)
                    {
                        bbb4_recovered = true;
                        break;
                    }
                }
                if !bbb4_recovered {
                    fail(
                        "BBB 4.0 LiveKit live vp8enc bitrate did not recover back to High quality after BWE restored",
                    );
                }
                let bbb4_frames_rec_start = media_b
                    .borrow()
                    .webrtc_video_tx
                    .as_ref()
                    .map(|v| v.sent_frame_count())
                    .unwrap_or(0);
                for _ in 0..4 {
                    tick().await;
                }
                if media_b
                    .borrow()
                    .webrtc_video_tx
                    .as_ref()
                    .map(|v| v.sent_frame_count())
                    .unwrap_or(0)
                    < bbb4_frames_rec_start + 3
                {
                    fail("BBB 4.0 LiveKit webcam stopped producing VP8 frames after High recovery");
                }
                share_btn_b.emit_clicked();
                tick().await;
                {
                    let m = media_b.borrow();
                    if m.webrtc_screen_tx.is_some()
                        || m.screen_audio_active
                        || m.presenter_window
                            .as_ref()
                            .is_some_and(|pw| pw.is_visible())
                    {
                        fail(
                            "BBB 4.0 LiveKit screen share stop did not close Presenter Companion & screen audio",
                        );
                    }
                    if m.webrtc_video_tx.is_none() {
                        fail(
                            "BBB 4.0 LiveKit webcam did not stay live after stopping screen share",
                        );
                    }
                }
            }

            info!("[bbb-e2e] Step 4: Sending public chat message...");
            if viewer_only {
                // Open the Chat/Roster sidebar so live chat + roster are visible in the snapshot
                sidebar_dock_b.emit_clicked();
                tick().await;
            }
            chat_buf_b.set_text("Hello BBB from Conflux GTK4!");
            chat_send_b.emit_clicked();
            let mut chat_ok = false;
            for _ in 0..35 {
                tick().await;
                if chat_list_b.first_child().is_some() {
                    chat_ok = true;
                    break;
                }
            }
            if !chat_ok {
                fail("Sent BBB chat message did not render in chat_list");
            }

            if viewer_only {
                info!(
                    "[bbb-e2e] Step 5 (viewer-only live mode): Toggling Raise Hand & capturing snapshot..."
                );
                if raise_hand_b.is_visible() {
                    raise_hand_b.emit_clicked();
                }
                glib::timeout_future(std::time::Duration::from_millis(600)).await;
                if let Ok(snap_path) = std::env::var("CONFLUX_BBB_SNAPSHOT") {
                    let p = std::path::PathBuf::from(snap_path);
                    if let Some(parent) = p.parent() {
                        let _ = std::fs::create_dir_all(parent);
                    }
                    if let Err(e) = capture_window_snapshot(&window_b, &p) {
                        error!(error = %e, "BBB live UI snapshot failed");
                    }
                }
                if raise_hand_b.is_visible() {
                    raise_hand_b.emit_clicked();
                    tick().await;
                }
            } else {
                info!(
                    "[bbb-e2e] Step 5: Verifying Settings breakout defaults, Fullscreen overlay, Raise Hand dock icon & Breakouts countdown..."
                );
                // Verify Settings Breakouts defaults sync with room count spin & duration
                settings_br_rooms_b.set_value(12.0);
                settings_br_dur_b.set_value(20.0);
                tick().await;
                if breakout_count_spin_b.value_as_int() != 12
                    || media_b.borrow().settings.breakout_default_minutes != 20
                {
                    fail("Settings breakout defaults did not update room count spin / settings");
                }
                settings_br_rooms_b.set_value(15.0);
                settings_br_dur_b.set_value(15.0);
                tick().await;

                // Verify Raise Hand is enabled on primary dock & toggles cleanly (use get_visible
                // so the 4s stage dock auto-hide in headless mode doesn't cause a false negative)
                if !raise_hand_b.get_visible() {
                    fail("Raise Hand button must be visible on primary stage dock for BBB");
                }
                raise_hand_b.emit_clicked();
                tick().await;
                raise_hand_b.emit_clicked();
                tick().await;

                // Verify top-right Fullscreen stage overlay toggles fullscreen state on/off
                if !fs_overlay_btn_b.is_visible() {
                    fail("Fullscreen overlay button must be visible on stage top-right");
                }
                fs_overlay_btn_b.emit_clicked();
                tick().await;
                if !fs_check_b.is_active() {
                    fail("Top-right fullscreen overlay button did not activate fullscreen");
                }
                fs_overlay_btn_b.emit_clicked();
                tick().await;
                if fs_check_b.is_active() {
                    fail("Top-right fullscreen overlay button did not exit fullscreen");
                }

                breakouts_dock_b.emit_clicked();
                tick().await;
                breakout_create_b.emit_clicked();

                let count_rows = |lb: &gtk4::ListBox| {
                    let mut n = 0usize;
                    let mut c = lb.first_child();
                    while let Some(w) = c {
                        n += 1;
                        c = w.next_sibling();
                    }
                    n
                };
                for _ in 0..30 {
                    tick().await;
                    if count_rows(&breakouts_list_b) == 15 {
                        break;
                    }
                }
                if count_rows(&breakouts_list_b) != 15 {
                    fail(&format!(
                        "Expected 15 breakout rooms in Breakouts ListBox, got {}",
                        count_rows(&breakouts_list_b)
                    ));
                }

                // Verify breakout room countdown actually ticks down after >1 second
                let initial_timer_txt = media_b
                    .borrow()
                    .breakout_timers
                    .first()
                    .map(|t| t.meta_label.text().to_string())
                    .unwrap_or_default();
                glib::timeout_future(std::time::Duration::from_millis(1350)).await;
                let ticked_timer_txt = media_b
                    .borrow()
                    .breakout_timers
                    .first()
                    .map(|t| t.meta_label.text().to_string())
                    .unwrap_or_default();
                if initial_timer_txt.is_empty()
                    || ticked_timer_txt.is_empty()
                    || initial_timer_txt == ticked_timer_txt
                {
                    fail(&format!(
                        "Breakout room timer did not count down (before='{initial_timer_txt}', after='{ticked_timer_txt}')"
                    ));
                }

                // Click "Join" button inside the first breakout room row -> verify top-left Return to Lobby overlay
                if let Some(first_row) = breakouts_list_b.first_child()
                    && let Some(row_box) = first_row.first_child()
                    && let Some(join_br) = row_box.last_child()
                    && let Ok(btn) = join_br.downcast::<Button>()
                {
                    btn.emit_clicked();
                }
                for _ in 0..25 {
                    tick().await;
                    if breakout_banner_b.property::<bool>("visible") {
                        break;
                    }
                }
                if !breakout_banner_b.property::<bool>("visible") {
                    fail(
                        "Joining breakout room did not show Return to Lobby button in bottom dock",
                    );
                }

                // Send broadcast message
                breakout_bc_entry_b.set_text("Wrapping up in 5 minutes!");
                breakout_bc_btn_b.emit_clicked();
                glib::timeout_future(std::time::Duration::from_millis(350)).await;

                // Optional visual snapshot of the live BBB 3.0 Read-Only Whiteboard + Breakouts Drawer
                if let Ok(snap_path) = std::env::var("CONFLUX_BBB_SNAPSHOT") {
                    let p = std::path::PathBuf::from(snap_path);
                    if let Some(parent) = p.parent() {
                        let _ = std::fs::create_dir_all(parent);
                    }
                    if let Err(e) = capture_window_snapshot(&window_b, &p) {
                        error!(error = %e, "BBB UI snapshot failed");
                    }
                }

                // Return to Lobby (main room) & verify activating camera SUCCEEDS after return!
                breakout_leave_b.emit_clicked();
                for _ in 0..35 {
                    tick().await;
                    if !breakout_banner_b.property::<bool>("visible")
                        && media_b.borrow().webrtc_outbound_tx.is_some()
                    {
                        break;
                    }
                }
                if breakout_banner_b.property::<bool>("visible") {
                    fail("Return to Lobby button did not hide after returning to main room");
                }
                if media_b.borrow().webrtc_outbound_tx.is_none() {
                    fail(
                        "Main-room WebRTC media bridge did not restart after returning from breakout room",
                    );
                }
                // If camera was active before breakout (BBB 4.0 test), breakout return preserves &
                // automatically restores it; otherwise (BBB 3.0 test) click Camera ON after return!
                if media_b.borrow().webrtc_video_tx.is_none() {
                    cam_btn_b.emit_clicked();
                }
                let mut post_return_cam_ok = false;
                for _ in 0..35 {
                    tick().await;
                    let m = media_b.borrow();
                    if m.webrtc_video_tx
                        .as_ref()
                        .is_some_and(|v| v.sent_frame_count() >= 2)
                    {
                        post_return_cam_ok = true;
                        break;
                    }
                }
                if !post_return_cam_ok {
                    fail("Activating camera after returning from breakout room to lobby failed");
                }
                // Verify AI Studio (DeepFilterNet3) default + live RNNoise hot-switch + Guided Filter BG effects on BBB 3.0 SFU!
                {
                    let stats = media_b
                        .borrow()
                        .webrtc_mic
                        .as_ref()
                        .map(|m| m.dsp_stats())
                        .expect("BBB 3.0 SFU webrtc_mic missing");
                    let mut df_ok = false;
                    for _ in 0..25 {
                        tick().await;
                        if stats.df3_frame_count() >= 5 {
                            df_ok = true;
                            break;
                        }
                    }
                    if !df_ok {
                        fail("BBB 3.0 SFU mic did not run DeepFilterNet3 AI Studio by default");
                    }
                    media_b
                        .borrow()
                        .audio_dsp
                        .write()
                        .unwrap()
                        .noise_suppression = NoiseSuppressionMode::AiFast;
                    let mut rnn_ok = false;
                    for _ in 0..25 {
                        tick().await;
                        if stats.rnnoise_frame_count() >= 5 {
                            rnn_ok = true;
                            break;
                        }
                    }
                    media_b
                        .borrow()
                        .audio_dsp
                        .write()
                        .unwrap()
                        .noise_suppression = NoiseSuppressionMode::AiStudio;
                    if !rnn_ok {
                        fail("BBB 3.0 SFU mic did not hot-switch to RNNoise AI Fast mid-call");
                    }
                    *media_b.borrow().background_effect.write().unwrap() =
                        BackgroundEffect::StrongBlur;
                    tick().await;
                    tick().await;
                    *media_b.borrow().background_effect.write().unwrap() = BackgroundEffect::Off;
                }
                // Verify BBB 3.0 SFU simultaneous Webcam + Screen Share + Presenter Companion!
                let bbb3_cam_before = media_b
                    .borrow()
                    .webrtc_video_tx
                    .as_ref()
                    .map(|v| v.sent_frame_count())
                    .unwrap_or(0);
                share_btn_b.emit_clicked();
                let mut bbb3_dual_ok = false;
                for _ in 0..40 {
                    tick().await;
                    let m = media_b.borrow();
                    let cam_ok = m
                        .webrtc_video_tx
                        .as_ref()
                        .is_some_and(|v| v.sent_frame_count() > bbb3_cam_before + 2);
                    let ss_ok = m
                        .webrtc_screen_tx
                        .as_ref()
                        .is_some_and(|v| v.sent_frame_count() >= 2);
                    let pw_open = m
                        .presenter_window
                        .as_ref()
                        .is_some_and(|pw| pw.is_visible());
                    if cam_ok
                        && ss_ok
                        && m.screen_audio_active
                        && m.screen_audio_tx_packets() >= 3
                        && pw_open
                    {
                        bbb3_dual_ok = true;
                        break;
                    }
                }
                if !bbb3_dual_ok {
                    fail(
                        "BBB 3.0 SFU simultaneous webcam + screen share + screen audio + Presenter Companion failed in GTK4 UI",
                    );
                }
                {
                    if media_b.borrow_mut().toggle_screen_audio() {
                        fail("BBB 3.0 SFU toggle_screen_audio() did not mute");
                    }
                    if !media_b.borrow_mut().toggle_screen_audio() {
                        fail("BBB 3.0 SFU toggle_screen_audio() did not unmute");
                    }
                }
                // Verify live adaptive VP8 bitrate downscale & full-round recovery to High on BBB 3.0 SFU
                {
                    let q = media_b
                        .borrow()
                        .webrtc_quality
                        .clone()
                        .expect("BBB 3.0 SFU webrtc_quality missing");
                    q.on_bwe_estimate(190_000);
                }
                let mut bbb3_adapted_down = false;
                for _ in 0..25 {
                    tick().await;
                    let m = media_b.borrow();
                    if m.webrtc_video_tx
                        .as_ref()
                        .is_some_and(|v| v.current_bitrate_bps() <= 160_000)
                    {
                        bbb3_adapted_down = true;
                        break;
                    }
                }
                if !bbb3_adapted_down {
                    fail("BBB 3.0 SFU live vp8enc bitrate did not adapt down under low BWE");
                }
                let bbb3_frames_deg_start = media_b
                    .borrow()
                    .webrtc_video_tx
                    .as_ref()
                    .map(|v| v.sent_frame_count())
                    .unwrap_or(0);
                for _ in 0..4 {
                    tick().await;
                }
                if media_b
                    .borrow()
                    .webrtc_video_tx
                    .as_ref()
                    .map(|v| v.sent_frame_count())
                    .unwrap_or(0)
                    < bbb3_frames_deg_start + 3
                {
                    fail("BBB 3.0 SFU webcam stopped producing VP8 frames at adapted bitrate");
                }
                {
                    let q = media_b.borrow().webrtc_quality.clone().unwrap();
                    for _ in 0..10 {
                        q.on_bwe_estimate(1_800_000);
                    }
                }
                let mut bbb3_recovered = false;
                for _ in 0..25 {
                    tick().await;
                    let m = media_b.borrow();
                    if m.webrtc_quality
                        .as_ref()
                        .is_some_and(|q| q.tier() == VideoQualityTier::High)
                        && m.webrtc_video_tx
                            .as_ref()
                            .is_some_and(|v| v.current_bitrate_bps() >= 470_000)
                    {
                        bbb3_recovered = true;
                        break;
                    }
                }
                if !bbb3_recovered {
                    fail(
                        "BBB 3.0 SFU live vp8enc bitrate did not recover back to High quality after BWE restored",
                    );
                }
                let bbb3_frames_rec_start = media_b
                    .borrow()
                    .webrtc_video_tx
                    .as_ref()
                    .map(|v| v.sent_frame_count())
                    .unwrap_or(0);
                for _ in 0..4 {
                    tick().await;
                }
                if media_b
                    .borrow()
                    .webrtc_video_tx
                    .as_ref()
                    .map(|v| v.sent_frame_count())
                    .unwrap_or(0)
                    < bbb3_frames_rec_start + 3
                {
                    fail("BBB 3.0 SFU webcam stopped producing VP8 frames after High recovery");
                }
                share_btn_b.emit_clicked();
                tick().await;
                {
                    let m = media_b.borrow();
                    if m.webrtc_screen_tx.is_some()
                        || m.screen_audio_active
                        || m.presenter_window
                            .as_ref()
                            .is_some_and(|pw| pw.is_visible())
                    {
                        fail(
                            "BBB 3.0 SFU screen share stop did not close Presenter Companion & screen audio",
                        );
                    }
                    if m.webrtc_video_tx.is_none() {
                        fail(
                            "BBB 3.0 SFU webcam did not remain active after stopping screen share",
                        );
                    }
                }
                cam_btn_b.emit_clicked();
                tick().await;

                breakout_close_b.emit_clicked();
                glib::timeout_future(std::time::Duration::from_millis(300)).await;

                // Test Live Polls drawer: create Yes/No poll -> vote -> publish -> cancel
                info!(
                    "[bbb-e2e] Step 5b: Testing Live Polls drawer (create -> vote -> publish -> end)..."
                );
                polls_dock_b.emit_clicked();
                tick().await;
                poll_q_entry_b.set_text("Ship Conflux v1.0?");
                poll_start_b.emit_clicked();
                let mut poll_rendered = false;
                for _ in 0..30 {
                    tick().await;
                    if poll_options_b.first_child().is_some() {
                        poll_rendered = true;
                        break;
                    }
                }
                if !poll_rendered {
                    fail("Created BBB poll options did not render in Polls drawer");
                }
                if let Some(first_opt) = poll_options_b.first_child()
                    && let Ok(btn) = first_opt.downcast::<Button>()
                {
                    btn.emit_clicked();
                }
                let mut vote_counted = false;
                for _ in 0..30 {
                    tick().await;
                    if poll_status_b.text().contains("1 vote") {
                        vote_counted = true;
                        break;
                    }
                }
                if !vote_counted {
                    fail(&format!(
                        "Poll vote did not update poll status label (got '{}')",
                        poll_status_b.text()
                    ));
                }
                poll_publish_b.emit_clicked();
                for _ in 0..25 {
                    tick().await;
                    if poll_status_b.text().contains("published") {
                        break;
                    }
                }
                if !poll_status_b.text().contains("published") {
                    fail(&format!(
                        "Poll publish did not update status (got '{}')",
                        poll_status_b.text()
                    ));
                }
                poll_cancel_b.emit_clicked();
                tick().await;
            }

            info!("[bbb-e2e] Step 6: Leaving BBB 3.0 meeting cleanly...");
            leave_btn_b.emit_clicked();
            tick().await;
            if stack_b.visible_child_name().as_deref() != Some("join") {
                fail("Did not return to Pre-Join view after leaving BBB 3.0 meeting");
            }
            info!("[bbb-e2e] ALL BigBlueButton 3.0 UI assertions PASSED!");
            app_handle.quit();
        });
    }

    if let Some(dir) = snapshot_dir {
        spawn_snapshot_capture(
            SnapshotWidgets {
                window: window.clone(),
                settings_window: settings_window.clone(),
                settings_stack: settings_stack.clone(),
                bg_office_radio: bg_office_radio.clone(),
                stack: stack.clone(),
                status_pill: status_pill.clone(),
                status_dot: status_dot.clone(),
                status_badge: status_badge.clone(),
                url_entry: url_entry.clone(),
                name_entry: name_entry.clone(),
                prejoin_picture: prejoin_picture.clone(),
                prejoin_placeholder: prejoin_placeholder.clone(),
                prejoin_cam_btn: prejoin_cam_btn.clone(),
                prejoin_mic_bar: prejoin_mic_bar.clone(),
                prejoin_bg_dropdown: prejoin_bg_dropdown.clone(),
                host_name_hint: host_name_hint.clone(),
                save_dlg_win: save_room_dialog.window.clone(),
                save_dlg_name: save_room_dialog.name_entry.clone(),
                save_dlg_url: save_room_dialog.url_entry.clone(),
                save_dlg_tags: save_room_dialog.tags_entry.clone(),
                rebuild_rooms: Rc::clone(&rebuild_rooms),
                participants_list: participants_list.clone(),
                mod_controls_bar: mod_controls_bar.clone(),
                chat_list: chat_list.clone(),
                chat_recipient_row: chat_recipient_row.clone(),
                typing_label: typing_label.clone(),
                stage_container: stage_container.clone(),
                video_picture: video_picture.clone(),
                local_preview_picture: local_preview_picture.clone(),
                local_preview_frame: local_preview_frame.clone(),
                layout_btn: layout_btn.clone(),
                gallery_mode_btn: gallery_mode_btn.clone(),
                speaker_mode_btn: speaker_mode_btn.clone(),
                top_strip_btn: top_strip_btn.clone(),
                side_by_side_btn: side_by_side_btn.clone(),
                focus_mode_btn: focus_mode_btn.clone(),
                show_sidebar_check: show_sidebar_check.clone(),
                sidebar: sidebar.clone(),
                sidebar_title: sidebar_title.clone(),
                sidebar_stack: sidebar_stack.clone(),
                chat_dock_btn: sidebar_dock_btn.clone(),
                people_dock_btn: people_dock_btn.clone(),
                mic_btn: mic_btn.clone(),
                cam_btn: cam_btn.clone(),
                raise_hand_btn: raise_hand_btn.clone(),
                reactions_btn: reactions_btn.clone(),
                whiteboard_draw_bar: whiteboard_draw_bar.clone(),
                protocol_badge: protocol_badge.clone(),
                e2ee_badge: e2ee_badge.clone(),
                diagnostics_hud_check: diagnostics_hud_check.clone(),
                diagnostics_hud_body: diagnostics_hud_body.clone(),
                breakouts_dock_btn: breakouts_dock_btn.clone(),
                breakouts_list: breakouts_list.clone(),
                breakout_active_banner: breakout_active_banner.clone(),
                breakout_active_label: breakout_active_label.clone(),
                polls_dock_btn: polls_dock_btn.clone(),
                poll_controls_box: poll_controls_box.clone(),
                poll_question_label: poll_question_label.clone(),
                poll_status_label: poll_status_label.clone(),
                poll_options_box: poll_options_box.clone(),
                media: Rc::clone(&media),
                app: app.clone(),
            },
            dir,
        );
    }

    if ux_regression_test {
        let app_u = app.clone();
        let ui_tx_u = ui_tx.clone();
        let media_u = Rc::clone(&media);
        let stack_u = stack.clone();
        let leave_btn_u = leave_btn.clone();
        let join_btn_u = join_btn.clone();
        let join_in_flight_u = Rc::clone(&join_in_flight);
        let url_entry_u = url_entry.clone();
        let e2ee_entry_u = e2ee_entry.clone();
        let e2ee_hint_u = e2ee_active_hint.clone();
        let e2ee_badge_u = e2ee_badge.clone();
        let prejoin_cam_u = prejoin_cam_btn.clone();
        let prejoin_pic_u = prejoin_picture.clone();
        let prejoin_ph_u = prejoin_placeholder.clone();
        let save_dlg_win_u = save_room_dialog.window.clone();
        let save_dlg_name_u = save_room_dialog.name_entry.clone();
        let save_dlg_url_u = save_room_dialog.url_entry.clone();
        let save_dlg_save_u = save_room_dialog.save_btn.clone();
        let editing_id_u = Rc::clone(&editing_room_id);
        let test_vid_btn_u = test_video_btn.clone();
        let test_vid_prev_u = test_video_preview.clone();
        let lang_dd_u = lang_dropdown.clone();
        let lang_hint_u = lang_restart_hint.clone();
        let prejoin_bg_dd_u = prejoin_bg_dropdown.clone();
        // Round 2 widget handles
        let participants_list_u = participants_list.clone();
        let hide_wb_chk_u = hide_whiteboard_check.clone();
        let wb_draw_bar_u = whiteboard_draw_bar.clone();
        let wb_draw_toggle_u = wb_draw_toggle_btn.clone();
        let active_slide_u = Rc::clone(&active_slide_for_draw);
        let chat_recips_u = Rc::clone(&chat_recipients);
        let poll_pub_btn_u = poll_publish_btn.clone();
        let poll_cancel_btn_u = poll_cancel_btn.clone();
        let poll_controls_u = poll_controls_box.clone();
        let polls_dock_u = polls_dock_btn.clone();
        let show_sidebar_u = show_sidebar_check.clone();
        let toast_u = reaction_toast_label.clone();
        let share_btn_u = share_btn.clone();
        let stage_u = stage_container.clone();
        let video_pic_u = video_picture.clone();
        let local_prev_u = local_preview_frame.clone();
        let layout_btn_u = layout_btn.clone();
        let in_br_u = Arc::clone(&in_breakout_mode);
        let active_backend_u = Arc::clone(&active_backend);
        let chat_buf_u = chat_buffer.clone();
        let chat_list_u = chat_list.clone();
        let chat_send_btn_u = chat_send_btn.clone();
        let raise_hand_u = raise_hand_btn.clone();
        let raised_state_u = Rc::clone(&raised_state);
        let rt_u = Arc::clone(&rt);
        // Round 3 widget handles
        let name_entry_u = name_entry.clone();
        let prejoin_mic_u = prejoin_mic_btn.clone();
        let diag_hud_u = diagnostics_hud.clone();
        let popout_chk_u = popout_screen_check.clone();
        let fullscreen_chk_u = fullscreen_check.clone();
        let sidebar_u = sidebar.clone();
        let sidebar_dock_u = sidebar_dock_btn.clone();
        let people_dock_u = people_dock_btn.clone();
        let chat_dd_u = chat_recipient_dropdown.clone();
        let passphrase_box_u = passphrase_box.clone();
        let passphrase_lbl_u = passphrase_label.clone();
        let breakouts_list_u = breakouts_list.clone();
        let share_audio_chk_u = share_screen_audio_check.clone();
        let mic_btn_u = mic_btn.clone();
        let controls_wrap_u = controls_wrap.clone();
        let webrtc_start_gen_u = Arc::clone(&webrtc_start_gen);
        let session_gen_u = Arc::clone(&session_gen);
        let hide_self_chk_u = hide_self_check.clone();
        let presenter_dock_u = presenter_dock_btn.clone();
        let status_pill_u = status_pill.clone();
        let cam_btn_u = cam_btn.clone();
        let join_status_u = join_status.clone();
        let stats_popover_u = stats_popover.clone();
        let stats_screen_u = stats_screen_lbl.clone();
        let sidebar_stack_u = sidebar_stack.clone();
        let active_breakouts_u = Arc::clone(&active_breakouts);
        let breakout_create_btn_u = breakout_create_btn.clone();
        let breakout_close_all_btn_u = breakout_close_all_btn.clone();
        let breakout_leave_btn_u = breakout_leave_btn.clone();
        let reactions_btn_u = reactions_btn.clone();
        let test_mic_btn_u = test_mic_btn.clone();
        let mic_level_bar_u = mic_level_bar.clone();
        let prejoin_mic_test_u = prejoin_mic_test_btn.clone();
        let prejoin_mic_bar_u = prejoin_mic_bar.clone();
        let parked_main_u = Arc::clone(&parked_main_backend);
        let status_badge_u = status_badge.clone();
        let breakout_banner_u = breakout_active_banner.clone();
        let breakout_lbl_u = breakout_active_label.clone();
        glib::spawn_future_local(async move {
            let tick = || async {
                glib::timeout_future(std::time::Duration::from_millis(60)).await;
            };
            let mut failures: Vec<String> = Vec::new();

            // R1.1: Background effect restart persistence (SoftBlur, StrongBlur, Custom Image)
            {
                for (eff, expected_idx, label) in [
                    (BackgroundEffect::SoftBlur, 1u32, "SoftBlur"),
                    (BackgroundEffect::StrongBlur, 2u32, "StrongBlur"),
                    (
                        BackgroundEffect::Image(std::path::PathBuf::from("/tmp/bg.png")),
                        6u32,
                        "CustomImage",
                    ),
                ] {
                    let s = UserSettings {
                        background_effect: eff.as_key(),
                        ..Default::default()
                    };
                    let pv = PreJoinView::new(&s, None);
                    if pv.prejoin_bg_dropdown.selected() != expected_idx {
                        failures.push(format!(
                            "R1.1({label}): expected prejoin_bg_dropdown idx {expected_idx} for key {:?}, got {}",
                            s.background_effect,
                            pv.prejoin_bg_dropdown.selected()
                        ));
                    }
                }
            }

            // R1.2: Breakout transition must NOT leave prejoin_join_muted out of sync after Leave
            {
                {
                    let mut m = media_u.borrow_mut();
                    m.settings.join_muted = true;
                    m.prejoin_join_muted = false;
                }
                leave_btn_u.emit_clicked();
                tick().await;
                let m = media_u.borrow();
                if m.prejoin_join_muted != m.settings.join_muted {
                    failures.push(format!(
                        "R1.2: expected prejoin_join_muted={} after Leave, got {}",
                        m.settings.join_muted, m.prejoin_join_muted
                    ));
                }
            }

            // R1.3: wire_leave must reset e2ee_badge text and tooltip after a key mismatch
            {
                e2ee_badge_u.set_text("⚠ E2EE Key Mismatch");
                e2ee_badge_u.set_tooltip_text(Some("Cannot decrypt"));
                e2ee_badge_u.set_visible(true);
                leave_btn_u.emit_clicked();
                tick().await;
                let expected_txt = format!("🔒 {}", tr("hud.e2ee_on"));
                if e2ee_badge_u.text().as_str() != expected_txt {
                    failures.push(format!(
                        "R1.3: expected e2ee_badge text {:?} after Leave, got {:?}",
                        expected_txt,
                        e2ee_badge_u.text()
                    ));
                }
                if e2ee_badge_u.tooltip_text().as_deref()
                    != Some(tr("prejoin.e2ee_active_hint").as_str())
                {
                    failures.push(format!(
                        "R1.3: expected e2ee_badge tooltip reset after Leave, got {:?}",
                        e2ee_badge_u.tooltip_text()
                    ));
                }
            }

            // R1.4: prejoin_cam_btn / preview must reset cleanly after UiMsg::JoinError
            {
                prejoin_cam_u.emit_clicked();
                tick().await;
                let _ = ui_tx_u
                    .send(UiMsg::JoinError("simulated failure".into()))
                    .await;
                tick().await;
                tick().await;
                if !prejoin_ph_u.is_visible()
                    || prejoin_pic_u.paintable().is_some()
                    || !prejoin_cam_u.has_css_class("dock-btn-danger")
                {
                    failures.push(format!(
                        "R1.4: stale PreJoin camera UI after JoinError (ph_vis={}, has_paintable={}, danger={})",
                        prejoin_ph_u.is_visible(),
                        prejoin_pic_u.paintable().is_some(),
                        prejoin_cam_u.has_css_class("dock-btn-danger"),
                    ));
                }
            }

            // R1.5: Early ConferenceState::Left while on "join" must un-wedge join_btn
            {
                stack_u.set_visible_child_name("join");
                join_in_flight_u.set(true);
                join_btn_u.set_sensitive(false);
                join_btn_u.set_label(&tr("app.status.joining"));
                let _ = ui_tx_u
                    .send(UiMsg::Conference(ConferenceEvent::StateChanged(
                        ConferenceState::Left,
                    )))
                    .await;
                tick().await;
                tick().await;
                if !join_btn_u.is_sensitive() || join_in_flight_u.get() {
                    failures.push(format!(
                        "R1.5: join_btn remained wedged after early Left (sensitive={}, in_flight={})",
                        join_btn_u.is_sensitive(),
                        join_in_flight_u.get()
                    ));
                }
                // Reset cleanly for following checks
                join_in_flight_u.set(false);
                join_btn_u.set_sensitive(true);
            }

            // R1.6: SaveRoomDialog normalizes scheme-less URLs & preserves editing_id on invalid save
            {
                *editing_id_u.borrow_mut() = None;
                save_dlg_name_u.set_text("Standup");
                save_dlg_url_u.set_text("meet.jit.si/standup");
                save_dlg_win_u.set_visible(true);
                save_dlg_save_u.emit_clicked();
                tick().await;
                let saved_url = media_u
                    .borrow()
                    .settings
                    .saved_rooms
                    .first()
                    .map(|r| r.url.clone())
                    .unwrap_or_default();
                if saved_url != "https://meet.jit.si/standup" {
                    failures.push(format!(
                        "R1.6a: SaveRoomDialog did not normalize scheme-less URL, saved {:?}",
                        saved_url
                    ));
                }
                let room_id = media_u
                    .borrow()
                    .settings
                    .saved_rooms
                    .first()
                    .map(|r| r.id.clone())
                    .unwrap_or_else(|| "room-1".into());
                *editing_id_u.borrow_mut() = Some(room_id.clone());
                save_dlg_url_u.set_text("?token=abc");
                save_dlg_win_u.set_visible(true);
                save_dlg_save_u.emit_clicked();
                tick().await;
                if editing_id_u.borrow().as_deref() != Some(room_id.as_str()) {
                    failures.push(format!(
                        "R1.6b: SaveRoomDialog wiped editing_room_id on invalid URL (got {:?})",
                        *editing_id_u.borrow()
                    ));
                }
                save_dlg_win_u.set_visible(false);
            }

            // R1.7: Switching #e2ee=secretA -> #e2ee=secretB updates e2ee_entry & hint text updates
            {
                url_entry_u.set_text("https://meet.jit.si/roomA#e2ee=secretA");
                tick().await;
                url_entry_u.set_text("https://meet.jit.si/roomB#e2ee=secretB");
                tick().await;
                if e2ee_entry_u.text().as_str() != "secretB" {
                    failures.push(format!(
                        "R1.7a: switching #e2ee URLs kept stale secret {:?}",
                        e2ee_entry_u.text()
                    ));
                }
                let expected_hint = format!("🔒 {}", tr("prejoin.e2ee_active_hint"));
                if e2ee_hint_u.text().as_str() != expected_hint {
                    failures.push(format!(
                        "R1.7b: e2ee_active_hint did not update after passphrase present (got {:?}, expected {:?})",
                        e2ee_hint_u.text(),
                        expected_hint
                    ));
                }
            }

            // R1.8: wire_leave resets test_video_btn/preview & preserves saved default_layout
            {
                media_u.borrow_mut().settings.default_layout = "speaker".to_string();
                test_vid_btn_u.emit_clicked();
                tick().await;
                leave_btn_u.emit_clicked();
                tick().await;
                if test_vid_prev_u.is_visible()
                    || test_vid_btn_u.label().as_deref() != Some(tr("settings.test_video").as_str())
                {
                    failures.push(format!(
                        "R1.8a: wire_leave left test_video UI stale (preview_vis={}, label={:?})",
                        test_vid_prev_u.is_visible(),
                        test_vid_btn_u.label()
                    ));
                }
                if media_u.borrow().layout_mode != LayoutMode::Speaker {
                    failures.push(format!(
                        "R1.8b: wire_leave discarded saved default_layout=speaker (got {:?})",
                        media_u.borrow().layout_mode
                    ));
                }
            }

            // R1.9: Language dropdown must NOT mutate live ACTIVE_LANG mid-session & hides hint on revert
            {
                let initial_lang = crate::i18n::current_language();
                let initial_idx = lang_dd_u.selected();
                let alt_idx = if initial_idx == 2 { 3 } else { 2 };
                lang_dd_u.set_selected(alt_idx);
                tick().await;
                let after_change = crate::i18n::current_language();
                if after_change != initial_lang {
                    failures.push(format!(
                        "R1.9a: lang_dropdown mutated live ACTIVE_LANG mid-session ({:?} -> {:?})",
                        initial_lang, after_change
                    ));
                }
                lang_dd_u.set_selected(initial_idx);
                tick().await;
                if lang_hint_u.is_visible() {
                    failures.push(
                        "R1.9b: lang_restart_hint remained visible after reverting to initial language"
                            .into(),
                    );
                }
            }

            // R1.10: prejoin_bg_dropdown includes Custom Image & switching to Off clears BackgroundEffect
            {
                let item_count = prejoin_bg_dd_u.model().map(|m| m.n_items()).unwrap_or(0);
                if item_count < 7 {
                    failures.push(format!(
                        "R1.10: prejoin_bg_dropdown missing Custom Image entry (n_items={item_count}, expected >= 7)"
                    ));
                }
            }

            // Helper to check if a GTK widget subtree contains a MenuButton
            fn has_menu_button(w: &gtk4::Widget) -> bool {
                if w.is::<gtk4::MenuButton>() {
                    return true;
                }
                let mut child = w.first_child();
                while let Some(c) = child {
                    if has_menu_button(&c) {
                        return true;
                    }
                    child = c.next_sibling();
                }
                false
            }

            // R2.1: CapabilitiesChanged must add/remove moderator menus on already-rendered rows
            {
                stack_u.set_visible_child_name("meeting");
                let base_caps = conflux_core::Capabilities {
                    audio: true,
                    video: true,
                    screenshare: true,
                    chat: true,
                    moderator_controls: false,
                    ..Default::default()
                };
                let _ = ui_tx_u
                    .send(UiMsg::Conference(ConferenceEvent::CapabilitiesChanged(
                        base_caps,
                    )))
                    .await;
                let _ = ui_tx_u
                    .send(UiMsg::Conference(ConferenceEvent::ParticipantJoined(
                        conflux_core::ConferenceParticipant {
                            id: "alice-r2".into(),
                            display_name: "Alice R2".into(),
                            role: conflux_core::ConferenceRole::Attendee,
                            audio_muted: false,
                            video_active: false,
                            screen_sharing: false,
                            in_lobby: false,
                            hand_raised: false,
                            reaction_emoji: None,
                        },
                    )))
                    .await;
                tick().await;
                tick().await;
                let mut mod_caps = base_caps;
                mod_caps.moderator_controls = true;
                let _ = ui_tx_u
                    .send(UiMsg::Conference(ConferenceEvent::CapabilitiesChanged(
                        mod_caps,
                    )))
                    .await;
                tick().await;
                tick().await;
                let alice_has_menu_after_promote = participants_list_u
                    .first_child()
                    .is_some_and(|r| has_menu_button(&r));
                if !alice_has_menu_after_promote {
                    failures.push(
                        "R2.1a: CapabilitiesChanged(mod=true) did not add moderator menu to existing participant row"
                            .into(),
                    );
                }
                let _ = ui_tx_u
                    .send(UiMsg::Conference(ConferenceEvent::CapabilitiesChanged(
                        base_caps,
                    )))
                    .await;
                tick().await;
                tick().await;
                let alice_has_menu_after_demote = participants_list_u
                    .first_child()
                    .is_some_and(|r| has_menu_button(&r));
                if alice_has_menu_after_demote {
                    failures.push(
                        "R2.1b: CapabilitiesChanged(mod=false) left stale moderator menu on existing participant row"
                            .into(),
                    );
                }
            }

            // R2.2: hide_whiteboard_check ON must hide whiteboard_draw_bar & deactivate wb_draw_toggle_btn,
            // and PresentationUpdated must respect hide_whiteboard
            {
                let wb_caps = conflux_core::Capabilities {
                    audio: true,
                    video: true,
                    screenshare: true,
                    presentation_view: true,
                    whiteboard_draw: true,
                    ..Default::default()
                };
                let _ = ui_tx_u
                    .send(UiMsg::Conference(ConferenceEvent::CapabilitiesChanged(
                        wb_caps,
                    )))
                    .await;
                let slide = conflux_core::PresentationSlide {
                    presentation_id: "pres-r2".into(),
                    page_id: "page-1".into(),
                    page_num: 1,
                    total_pages: 3,
                    presentation_name: "Arch Deck".into(),
                    image_url: None,
                    image_bytes: None,
                    width: 1280.0,
                    height: 720.0,
                    annotations: Vec::new(),
                };
                let _ = ui_tx_u
                    .send(UiMsg::Conference(ConferenceEvent::PresentationUpdated(
                        slide.clone(),
                    )))
                    .await;
                tick().await;
                tick().await;
                wb_draw_toggle_u.set_active(true);
                hide_wb_chk_u.set_active(true);
                tick().await;
                if wb_draw_bar_u.is_visible() || wb_draw_toggle_u.is_active() {
                    failures.push(format!(
                        "R2.2a: hide_whiteboard ON left wb_draw_bar/toggle active (bar_vis={}, toggle={})",
                        wb_draw_bar_u.is_visible(),
                        wb_draw_toggle_u.is_active()
                    ));
                }
                let _ = ui_tx_u
                    .send(UiMsg::Conference(ConferenceEvent::PresentationUpdated(
                        slide,
                    )))
                    .await;
                tick().await;
                tick().await;
                if wb_draw_bar_u.is_visible() {
                    failures.push(
                        "R2.2b: PresentationUpdated re-showed whiteboard_draw_bar while hide_whiteboard is ON"
                            .into(),
                    );
                }
                hide_wb_chk_u.set_active(false);
                tick().await;
                if !wb_draw_bar_u.is_visible() {
                    failures.push(
                        "R2.2c: turning hide_whiteboard OFF did not restore whiteboard_draw_bar"
                            .into(),
                    );
                }
            }

            // R2.3: SwitchToBreakoutRoom must clear wb_draw_bar, wb_draw_toggle, active_slide, and chat_recipients
            {
                // Populate a participant so chat_recipients has > 1 entry before switching
                let _ = ui_tx_u
                    .send(UiMsg::Conference(ConferenceEvent::ParticipantJoined(
                        conflux_core::ConferenceParticipant {
                            id: "br-peer-1".into(),
                            display_name: "Breakout Peer".into(),
                            role: conflux_core::ConferenceRole::Attendee,
                            audio_muted: false,
                            video_active: false,
                            screen_sharing: false,
                            in_lobby: false,
                            hand_raised: false,
                            reaction_emoji: None,
                        },
                    )))
                    .await;
                tick().await;
                wb_draw_toggle_u.set_active(true);
                // Bind a local listener that holds the connection open so breakout join stays in-flight
                // and ReturnToMainRoom does not mask missing cleanup in SwitchToBreakoutRoom.
                let hold_listener = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
                let hold_port = hold_listener.local_addr().unwrap().port();
                let _ = ui_tx_u
                    .send(UiMsg::SwitchToBreakoutRoom {
                        room_name: "Breakout 1".into(),
                        join_url: format!("http://127.0.0.1:{hold_port}/b/br-room-r2"),
                    })
                    .await;
                tick().await;
                if wb_draw_bar_u.is_visible()
                    || wb_draw_toggle_u.is_active()
                    || active_slide_u.borrow().is_some()
                    || chat_recips_u.borrow().len() > 1
                {
                    failures.push(format!(
                        "R2.3: SwitchToBreakoutRoom leaked stale state (bar_vis={}, toggle={}, slide_some={}, recips={})",
                        wb_draw_bar_u.is_visible(),
                        wb_draw_toggle_u.is_active(),
                        active_slide_u.borrow().is_some(),
                        chat_recips_u.borrow().len()
                    ));
                }
                drop(hold_listener);
                let _ = ui_tx_u.send(UiMsg::ReturnToMainRoom).await;
                tick().await;
                in_br_u.store(false, std::sync::atomic::Ordering::SeqCst);
            }

            // R2.4: Poll Publish/End buttons disabled when no active poll / ended poll, & Polls unread dot clears on end
            {
                show_sidebar_u.set_active(false);
                let _ = ui_tx_u
                    .send(UiMsg::Conference(ConferenceEvent::PollUpdated(None)))
                    .await;
                tick().await;
                tick().await;
                if poll_pub_btn_u.is_sensitive() || poll_cancel_btn_u.is_sensitive() {
                    failures.push(format!(
                        "R2.4a: poll Publish/End buttons remained sensitive with no active poll (pub={}, end={})",
                        poll_pub_btn_u.is_sensitive(),
                        poll_cancel_btn_u.is_sensitive()
                    ));
                }
                let live_poll = conflux_core::ConferencePoll {
                    id: "poll-r2".into(),
                    question: "Ship it?".into(),
                    multiple_response: false,
                    ended: false,
                    published: false,
                    options: vec![
                        conflux_core::PollOption {
                            id: 0,
                            key: "Yes".into(),
                            vote_count: 0,
                        },
                        conflux_core::PollOption {
                            id: 1,
                            key: "No".into(),
                            vote_count: 0,
                        },
                    ],
                };
                let _ = ui_tx_u
                    .send(UiMsg::Conference(ConferenceEvent::PollUpdated(Some(
                        live_poll.clone(),
                    ))))
                    .await;
                tick().await;
                tick().await;
                let mut ended_poll = live_poll;
                ended_poll.ended = true;
                let _ = ui_tx_u
                    .send(UiMsg::Conference(ConferenceEvent::PollUpdated(Some(
                        ended_poll,
                    ))))
                    .await;
                tick().await;
                tick().await;
                if poll_cancel_btn_u.is_sensitive() || polls_dock_u.has_css_class("dock-btn-unread")
                {
                    failures.push(format!(
                        "R2.4b: ended poll left End sensitive or Polls unread dot stuck (end_sens={}, unread={})",
                        poll_cancel_btn_u.is_sensitive(),
                        polls_dock_u.has_css_class("dock-btn-unread")
                    ));
                }
            }

            // R2.5: LocalAudioMuted(true) during CMS MixIntoMainAudio must NOT fight moderator with SetMicMuted(false)
            {
                let (cmd_tx, mut cmd_rx) = tokio::sync::mpsc::channel(8);
                {
                    let mut m = media_u.borrow_mut();
                    m.webrtc_cmd_tx = Some(cmd_tx);
                    m.webrtc_screen_audio_mode = conflux_core::ScreenAudioMode::MixIntoMainAudio;
                    m.screen_audio_active = true;
                }
                let _ = ui_tx_u
                    .send(UiMsg::Conference(ConferenceEvent::LocalAudioMuted(true)))
                    .await;
                tick().await;
                tick().await;
                let mut sent_unmute = false;
                while let Ok(cmd) = cmd_rx.try_recv() {
                    if matches!(cmd, conflux_core::WebRtcMediaCommand::SetMicMuted(false)) {
                        sent_unmute = true;
                    }
                }
                if sent_unmute {
                    failures.push(
                        "R2.5: LocalAudioMuted(true) during MixIntoMainAudio fought moderator by sending SetMicMuted(false)"
                            .into(),
                    );
                }
                media_u.borrow_mut().webrtc_cmd_tx = None;
                media_u.borrow_mut().screen_audio_active = false;
            }

            // R2.6: ScreenCastReady(Err) must show a visible toast in reaction_toast_label
            {
                toast_u.set_visible(false);
                toast_u.set_text("");
                media_u.borrow_mut().connected_since = Some(std::time::Instant::now());
                let _ = ui_tx_u
                    .send(UiMsg::ScreenCastReady(Err(
                        "Portal permission denied".into()
                    )))
                    .await;
                tick().await;
                tick().await;
                if !toast_u.is_visible() || !toast_u.text().contains("Portal") {
                    failures.push(format!(
                        "R2.6: ScreenCastReady(Err) did not display visible toast (vis={}, text={:?})",
                        toast_u.is_visible(),
                        toast_u.text()
                    ));
                }
            }

            // R2.7: caps.screenshare=false must hide/disable share_btn
            {
                let no_ss_caps = conflux_core::Capabilities {
                    audio: true,
                    video: true,
                    screenshare: false,
                    ..Default::default()
                };
                let _ = ui_tx_u
                    .send(UiMsg::Conference(ConferenceEvent::CapabilitiesChanged(
                        no_ss_caps,
                    )))
                    .await;
                tick().await;
                tick().await;
                if share_btn_u.is_visible() && share_btn_u.is_sensitive() {
                    failures.push(
                        "R2.7: caps.screenshare=false left share_btn visible and clickable".into(),
                    );
                }
                let ss_caps = conflux_core::Capabilities {
                    audio: true,
                    video: true,
                    screenshare: true,
                    ..Default::default()
                };
                let _ = ui_tx_u
                    .send(UiMsg::Conference(ConferenceEvent::CapabilitiesChanged(
                        ss_caps,
                    )))
                    .await;
                tick().await;
            }

            // R2.8: Stopping local WebRTC screen share must NOT destroy an active BBB whiteboard
            {
                {
                    let mut m = media_u.borrow_mut();
                    m.rdp_active = true;
                    m.stage_is_whiteboard = true;
                    m.fake_screen_sharing = true;
                }
                share_btn_u.emit_clicked();
                tick().await;
                let m = media_u.borrow();
                if !m.rdp_active || !m.stage_is_whiteboard {
                    failures.push(format!(
                        "R2.8: stopping local screen share destroyed active whiteboard (rdp_active={}, is_wb={})",
                        m.rdp_active, m.stage_is_whiteboard
                    ));
                }
            }

            // R2.9: rebuild_stage early return on empty roster must still refresh PresenterWindow to 0 tiles
            {
                let pw_opt = media_u.borrow().presenter_window.clone();
                if let Some(pw) = pw_opt {
                    {
                        let mut m = media_u.borrow_mut();
                        m.roster_participants = vec![("p1".into(), "Bob".into())];
                        m.remote_tiles.clear();
                        m.rdp_active = false;
                        m.stage_is_whiteboard = false;
                    }
                    pw.show(&media_u);
                    tick().await;
                    {
                        let mut m = media_u.borrow_mut();
                        m.roster_participants.clear();
                    }
                    rebuild_stage(
                        &stage_u,
                        &video_pic_u,
                        &local_prev_u,
                        &media_u,
                        &layout_btn_u,
                    );
                    tick().await;
                    if pw.tile_count() != 0 {
                        failures.push(format!(
                            "R2.9: rebuild_stage early return left PresenterWindow frozen with {} stale tiles",
                            pw.tile_count()
                        ));
                    }
                    pw.hide();
                }
            }

            // R2.10: ScreenShareStopped for a departed remote presenter must NOT kill local active screen share
            {
                {
                    let mut m = media_u.borrow_mut();
                    m.fake_screen_sharing = true;
                    m.roster_participants.clear();
                }
                let _ = ui_tx_u
                    .send(UiMsg::Conference(ConferenceEvent::ScreenShareStopped {
                        presenter_id: "departed-remote-user".into(),
                    }))
                    .await;
                tick().await;
                tick().await;
                if !media_u.borrow().fake_screen_sharing {
                    failures.push(
                        "R2.10: ScreenShareStopped for departed remote user killed local active screen share"
                            .into(),
                    );
                }
                media_u.borrow_mut().fake_screen_sharing = false;
            }

            // R2.11: MatrixRTC poll_controls_box must be visible under matrix_capabilities()
            {
                let _ = ui_tx_u
                    .send(UiMsg::CapabilitiesUpdated(
                        conflux_core::matrix_backend::matrix_capabilities(),
                    ))
                    .await;
                tick().await;
                tick().await;
                polls_dock_u.emit_clicked();
                tick().await;
                if !poll_controls_u.is_visible() {
                    failures.push(
                        "R2.11: poll_controls_box hidden on MatrixRTC despite matrix_capabilities().polls == true"
                            .into(),
                    );
                }
                show_sidebar_u.set_active(false);
                tick().await;
            }

            // R2.14: zoom_bar ("zoom-pill") must NOT collide with whiteboard_draw_bar at top-left (Start, Start)
            {
                {
                    let mut m = media_u.borrow_mut();
                    m.rdp_active = true;
                    m.stage_is_whiteboard = true;
                    m.hide_whiteboard = false;
                    m.screen_zoom = 1.5;
                }
                rebuild_stage(
                    &stage_u,
                    &video_pic_u,
                    &local_prev_u,
                    &media_u,
                    &layout_btn_u,
                );
                tick().await;
                fn find_zoom_bar(w: &gtk4::Widget) -> Option<gtk4::Widget> {
                    if w.has_css_class("zoom-pill") {
                        return Some(w.clone());
                    }
                    let mut c = w.first_child();
                    while let Some(child) = c {
                        if let Some(found) = find_zoom_bar(&child) {
                            return Some(found);
                        }
                        c = child.next_sibling();
                    }
                    None
                }
                match find_zoom_bar(stage_u.upcast_ref()) {
                    None => failures
                        .push("R2.14: zoom-pill widget not found on zoomed screen card".into()),
                    Some(zb)
                        if zb.halign() == gtk4::Align::Start
                            && zb.valign() == gtk4::Align::Start =>
                    {
                        failures.push(
                            "R2.14: zoom-pill is anchored at top-left (Start, Start), overlapping whiteboard_draw_bar & diagnostics_hud"
                                .into(),
                        );
                    }
                    Some(_) => {}
                }
            }

            // R2.15 & R2.16: Chat send failure must restore draft + show error, & raise_hand failure must revert button
            {
                let slot = Arc::clone(&active_backend_u);
                rt_u.block_on(async move {
                    let mock_backend = default_registry()
                        .create_backend_for_url("https://meet.jit.si/conflux-r2-disconnected")
                        .expect("create disconnected Jitsi backend");
                    *slot.lock().await = Some(mock_backend);
                });

                // R2.15: chat send failure restores draft and appends error row
                while let Some(c) = chat_list_u.first_child() {
                    chat_list_u.remove(&c);
                }
                chat_buf_u.set_text("Important unsent draft");
                chat_send_btn_u.emit_clicked();
                tick().await;
                tick().await;
                let restored_text = chat_buf_u
                    .text(&chat_buf_u.start_iter(), &chat_buf_u.end_iter(), false)
                    .to_string();
                let has_chat_err = chat_list_u.first_child().is_some();
                if restored_text != "Important unsent draft" || !has_chat_err {
                    failures.push(format!(
                        "R2.15: failed chat send discarded draft or gave no inline error (draft={restored_text:?}, err_row={has_chat_err})"
                    ));
                }

                // R2.16: raise_hand failure reverts raised_state & raise_hand_btn active class
                *raised_state_u.borrow_mut() = false;
                raise_hand_u.emit_clicked();
                tick().await;
                tick().await;
                if *raised_state_u.borrow() || raise_hand_u.has_css_class("dock-btn-active") {
                    failures.push(format!(
                        "R2.16: failed set_raise_hand left raise_hand_btn stuck raised (state={}, active_css={})",
                        *raised_state_u.borrow(),
                        raise_hand_u.has_css_class("dock-btn-active")
                    ));
                }

                let slot2 = Arc::clone(&active_backend_u);
                rt_u.block_on(async move {
                    *slot2.lock().await = None;
                });
            }

            // =========================================================================
            // ROUND 3 UX REGRESSION TESTS (R3.1 - R3.28)
            // =========================================================================

            // R3.4: Manually typed Display Name (before pasting a URL) must NOT be clobbered when URL is pasted
            {
                {
                    let mut m = media_u.borrow_mut();
                    m.settings
                        .host_display_names
                        .insert("host-r3.example.org".into(), "Old Remembered Name".into());
                }
                url_entry_u.set_text("");
                tick().await;
                name_entry_u.set_text("Custom User Name");
                tick().await;
                url_entry_u.set_text("https://host-r3.example.org/room2");
                tick().await;
                if name_entry_u.text().as_str() != "Custom User Name" {
                    failures.push(format!(
                        "R3.4: pasting URL clobbered manually typed Display Name (got {:?})",
                        name_entry_u.text()
                    ));
                }
            }

            // R3.6: SaveRoomDialog must NOT enable Save button for hostless invalid URL ("standup")
            {
                save_dlg_name_u.set_text("Bad Room");
                save_dlg_url_u.set_text("standup");
                tick().await;
                if save_dlg_save_u.is_sensitive() {
                    failures.push(
                        "R3.6: SaveRoomDialog enabled Save button for invalid hostless URL 'standup'"
                            .into(),
                    );
                }
                save_dlg_url_u.set_text("");
                tick().await;
            }

            // R3.9: zoom-pill must NOT collide with fullscreen_overlay_btn at top-right (End, Start, margin_end < 54)
            {
                {
                    let mut m = media_u.borrow_mut();
                    m.rdp_active = true;
                    m.stage_is_whiteboard = true;
                    m.hide_whiteboard = false;
                    m.screen_zoom = 1.5;
                }
                rebuild_stage(
                    &stage_u,
                    &video_pic_u,
                    &local_prev_u,
                    &media_u,
                    &layout_btn_u,
                );
                tick().await;
                fn find_zoom_pill(w: &gtk4::Widget) -> Option<gtk4::Widget> {
                    if w.has_css_class("zoom-pill") {
                        return Some(w.clone());
                    }
                    let mut c = w.first_child();
                    while let Some(child) = c {
                        if let Some(found) = find_zoom_pill(&child) {
                            return Some(found);
                        }
                        c = child.next_sibling();
                    }
                    None
                }
                if let Some(zp) = find_zoom_pill(stage_u.upcast_ref())
                    && zp.halign() == gtk4::Align::End
                    && zp.valign() == gtk4::Align::Start
                    && zp.margin_end() < 54
                {
                    failures.push(format!(
                        "R3.9: zoom-pill collides with top-right fullscreen_overlay_btn (margin_end={})",
                        zp.margin_end()
                    ));
                }
            }

            // R3.10: diagnostics_hud must NOT share exact top-left (Start, Start, margin_top<=48) with whiteboard_draw_bar
            {
                if diag_hud_u.halign() == wb_draw_bar_u.halign()
                    && diag_hud_u.valign() == wb_draw_bar_u.valign()
                    && (diag_hud_u.margin_top() - wb_draw_bar_u.margin_top()).abs() < 40
                {
                    failures.push(format!(
                        "R3.10: diagnostics_hud overlaps whiteboard_draw_bar at top-left (diag_top={}, wb_top={})",
                        diag_hud_u.margin_top(),
                        wb_draw_bar_u.margin_top()
                    ));
                }
            }

            // R3.12: hide_whiteboard closes popout & PresentationCleared resets popout_screen_check
            {
                {
                    let mut m = media_u.borrow_mut();
                    m.rdp_active = true;
                    m.stage_is_whiteboard = true;
                    m.hide_whiteboard = false;
                }
                popout_chk_u.set_active(true);
                tick().await;
                hide_wb_chk_u.set_active(true);
                tick().await;
                if media_u.borrow().popout_window.is_some() {
                    failures.push(
                        "R3.12a: checking hide_whiteboard left popped-out Whiteboard window open"
                            .into(),
                    );
                }
                hide_wb_chk_u.set_active(false);
                tick().await;
                let _ = ui_tx_u
                    .send(UiMsg::Conference(ConferenceEvent::PresentationCleared))
                    .await;
                tick().await;
                tick().await;
                if popout_chk_u.is_active() || media_u.borrow().screen_popped_out {
                    failures.push(format!(
                        "R3.12b: PresentationCleared left popout_screen_check stuck active (chk={}, state={})",
                        popout_chk_u.is_active(),
                        media_u.borrow().screen_popped_out
                    ));
                }
            }

            // R3.13: Entering fullscreen with sidebar open must sync show_sidebar_check=false so 1 click re-opens Chat
            {
                show_sidebar_u.set_active(true);
                tick().await;
                fullscreen_chk_u.set_active(true);
                tick().await;
                if show_sidebar_u.is_active() {
                    failures.push(
                        "R3.13a: entering fullscreen hid sidebar but left show_sidebar_check active"
                            .into(),
                    );
                }
                sidebar_dock_u.emit_clicked();
                tick().await;
                if !sidebar_u.is_visible() {
                    failures.push(
                        "R3.13b: first Chat dock click in fullscreen failed to open sidebar".into(),
                    );
                }
                fullscreen_chk_u.set_active(false);
                show_sidebar_u.set_active(false);
                tick().await;
            }

            // R3.14: 1-on-1 DM recipient leaving must keep DEPARTED_RECIPIENT_SENTINEL, NOT silently switch to Public
            {
                leave_btn_u.emit_clicked();
                tick().await;
                let _ = ui_tx_u
                    .send(UiMsg::Conference(ConferenceEvent::ParticipantJoined(
                        conflux_core::ConferenceParticipant {
                            id: "dm-alice".into(),
                            display_name: "DM Alice".into(),
                            role: conflux_core::ConferenceRole::Attendee,
                            audio_muted: false,
                            video_active: false,
                            screen_sharing: false,
                            in_lobby: false,
                            hand_raised: false,
                            reaction_emoji: None,
                        },
                    )))
                    .await;
                tick().await;
                chat_dd_u.set_selected(1); // Select DM Alice
                tick().await;
                let _ = ui_tx_u
                    .send(UiMsg::Conference(ConferenceEvent::ParticipantLeft {
                        id: "dm-alice".into(),
                    }))
                    .await;
                tick().await;
                let sel_idx = chat_dd_u.selected() as usize;
                let sel_id = chat_recips_u
                    .borrow()
                    .get(sel_idx)
                    .and_then(|(id, _)| id.clone());
                if sel_id.as_deref() != Some(DEPARTED_RECIPIENT_SENTINEL) {
                    failures.push(format!(
                        "R3.14: 1-on-1 ParticipantLeft silently reverted DM recipient to {sel_id:?} instead of DEPARTED sentinel"
                    ));
                }
            }

            // R3.15: Polls unread badge ('Polls •') must survive switching to People tab
            {
                show_sidebar_u.set_active(false);
                tick().await;
                let live_poll = conflux_core::ConferencePoll {
                    id: "poll-r3".into(),
                    question: "Lunch?".into(),
                    multiple_response: false,
                    ended: false,
                    published: false,
                    options: vec![
                        conflux_core::PollOption {
                            id: 0,
                            key: "Yes".into(),
                            vote_count: 0,
                        },
                        conflux_core::PollOption {
                            id: 1,
                            key: "No".into(),
                            vote_count: 0,
                        },
                    ],
                };
                let _ = ui_tx_u
                    .send(UiMsg::Conference(ConferenceEvent::PollUpdated(Some(
                        live_poll,
                    ))))
                    .await;
                tick().await;
                tick().await;
                people_dock_u.emit_clicked();
                tick().await;
                if !polls_dock_u.has_css_class("dock-btn-unread") {
                    failures.push(
                        "R3.15: switching to People tab erased unread Polls badge before user opened Polls"
                            .into(),
                    );
                }
                show_sidebar_u.set_active(false);
                tick().await;
            }

            // R3.17a: cleanup_session_on_exit (ConferenceState::Left) must clear unsent chat_buffer draft
            {
                stack_u.set_visible_child_name("meeting");
                tick().await;
                chat_buf_u.set_text("Secret draft from Meeting 1");
                let _ = ui_tx_u
                    .send(UiMsg::Conference(ConferenceEvent::StateChanged(
                        ConferenceState::Left,
                    )))
                    .await;
                tick().await;
                tick().await;
                let leftover = chat_buf_u
                    .text(&chat_buf_u.start_iter(), &chat_buf_u.end_iter(), false)
                    .to_string();
                if !leftover.is_empty() {
                    failures.push(format!(
                        "R3.17a: ConferenceState::Left leaked unsent chat_buffer draft {leftover:?} into next meeting"
                    ));
                }
            }

            // R3.17b: ReturnToMainRoom must preserve connected_since so call duration timer does not freeze
            {
                media_u.borrow_mut().connected_since = Some(std::time::Instant::now());
                in_br_u.store(true, std::sync::atomic::Ordering::SeqCst);
                let _ = ui_tx_u.send(UiMsg::ReturnToMainRoom).await;
                tick().await;
                tick().await;
                if media_u.borrow().connected_since.is_none() {
                    failures.push(
                        "R3.17b: ReturnToMainRoom cleared connected_since, freezing the header call timer"
                            .into(),
                    );
                }
            }

            // R3.20-UI: ConferenceState::Denied with password/passcode reason must reveal passphrase_box
            {
                passphrase_box_u.set_visible(false);
                let _ = ui_tx_u
                    .send(UiMsg::Conference(ConferenceEvent::StateChanged(
                        ConferenceState::Denied {
                            reason: "Room password required (not-authorized)".into(),
                        },
                    )))
                    .await;
                tick().await;
                tick().await;
                if !passphrase_box_u.is_visible() {
                    failures.push(
                        "R3.20: ConferenceState::Denied for password-protected room left passphrase_box hidden"
                            .into(),
                    );
                }
            }

            // R3.22: MeetingEvent::Error must set is_reconnecting=true so 1s timer won't clobber 'Reconnecting…'
            {
                stack_u.set_visible_child_name("meeting");
                media_u.borrow_mut().is_reconnecting = false;
                let _ = ui_tx_u
                    .send(UiMsg::Meeting(MeetingEvent::Error(
                        "UCWA poll timeout".into(),
                    )))
                    .await;
                tick().await;
                tick().await;
                if !media_u.borrow().is_reconnecting {
                    failures
                        .push("R3.22: MeetingEvent::Error did not set is_reconnecting=true".into());
                }
                media_u.borrow_mut().is_reconnecting = false;
            }

            // R3.23: WebRtcMediaFailed must prevent 1s call timer from overwriting 'Media error'
            {
                stack_u.set_visible_child_name("meeting");
                media_u.borrow_mut().connected_since = Some(std::time::Instant::now());
                let cur_ws_gen = webrtc_start_gen_u.load(std::sync::atomic::Ordering::SeqCst);
                let _ = ui_tx_u
                    .send(UiMsg::WebRtcMediaFailed {
                        start_gen: cur_ws_gen,
                    })
                    .await;
                tick().await;
                tick().await;
                if media_u.borrow().connected_since.is_some() {
                    failures.push(
                        "R3.23: WebRtcMediaFailed left connected_since=Some, allowing 1s timer to erase 'Media error'"
                            .into(),
                    );
                }
            }

            // R3.26: ParticipantLeft & ParticipantUpdated(audio_muted=true) must clear active_speaker_name
            {
                let _ = ui_tx_u
                    .send(UiMsg::Conference(ConferenceEvent::ParticipantJoined(
                        conflux_core::ConferenceParticipant {
                            id: "spk-1".into(),
                            display_name: "Loud Speaker".into(),
                            role: conflux_core::ConferenceRole::Attendee,
                            audio_muted: false,
                            video_active: false,
                            screen_sharing: false,
                            in_lobby: false,
                            hand_raised: false,
                            reaction_emoji: None,
                        },
                    )))
                    .await;
                tick().await;
                media_u.borrow_mut().active_speaker_name = Some("Loud Speaker".into());
                let _ = ui_tx_u
                    .send(UiMsg::Conference(ConferenceEvent::ParticipantUpdated(
                        conflux_core::ConferenceParticipant {
                            id: "spk-1".into(),
                            display_name: "Loud Speaker".into(),
                            role: conflux_core::ConferenceRole::Attendee,
                            audio_muted: true,
                            video_active: false,
                            screen_sharing: false,
                            in_lobby: false,
                            hand_raised: false,
                            reaction_emoji: None,
                        },
                    )))
                    .await;
                tick().await;
                if media_u.borrow().active_speaker_name.is_some() {
                    failures.push(
                        "R3.26a: ParticipantUpdated(audio_muted=true) left active_speaker_name stuck"
                            .into(),
                    );
                }
                media_u.borrow_mut().active_speaker_name = Some("Loud Speaker".into());
                let _ = ui_tx_u
                    .send(UiMsg::Conference(ConferenceEvent::ParticipantLeft {
                        id: "spk-1".into(),
                    }))
                    .await;
                tick().await;
                if media_u.borrow().active_speaker_name.is_some() {
                    failures.push(
                        "R3.26b: ParticipantLeft left departed speaker stuck in active_speaker_name"
                            .into(),
                    );
                }
            }

            // R3.27: Whitespace-padded Display Name must still match self and NOT add self to roster_participants
            {
                leave_btn_u.emit_clicked();
                tick().await;
                name_entry_u.set_text("  Alice Padded  ");
                tick().await;
                let _ = ui_tx_u
                    .send(UiMsg::Conference(ConferenceEvent::ParticipantJoined(
                        conflux_core::ConferenceParticipant {
                            id: "self-alice".into(),
                            display_name: "Alice Padded".into(),
                            role: conflux_core::ConferenceRole::Attendee,
                            audio_muted: false,
                            video_active: false,
                            screen_sharing: false,
                            in_lobby: false,
                            hand_raised: false,
                            reaction_emoji: None,
                        },
                    )))
                    .await;
                tick().await;
                if media_u
                    .borrow()
                    .roster_participants
                    .iter()
                    .any(|(id, _)| id == "self-alice")
                {
                    failures.push(
                        "R3.27: whitespace-padded Display Name caused self to be duplicated into roster_participants"
                            .into(),
                    );
                }
            }

            // R3.28a: Clicking mic_btn / cam_btn after WebRtcMediaFailed while WebRTC backend active must NOT activate local-only fallback
            {
                let slot = Arc::clone(&active_backend_u);
                rt_u.block_on(async move {
                    let b = default_registry()
                        .create_backend_for_url("https://meet.jit.si/conflux-r3-nomedia")
                        .expect("create Jitsi backend");
                    *slot.lock().await = Some(b);
                });
                {
                    let mut m = media_u.borrow_mut();
                    m.webrtc_cmd_tx = None;
                    m.webrtc_mic = None;
                    m.webrtc_outbound_tx = None;
                    m.audio = None;
                    m.video = None;
                    m.srtp_audio = None;
                    m.srtp_video_tx = None;
                }
                mic_btn_u.emit_clicked();
                cam_btn_u.emit_clicked();
                tick().await;
                if media_u.borrow().audio.is_some() || media_u.borrow().video.is_some() {
                    failures.push(
                        "R3.28a: mic_btn/cam_btn fell through to local-only AudioPipeline/VideoPipeline after WebRtcMediaFailed"
                            .into(),
                    );
                }
                let slot2 = Arc::clone(&active_backend_u);
                rt_u.block_on(async move {
                    *slot2.lock().await = None;
                });
                let _ = &prejoin_mic_u;
            }

            // =========================================================================
            // ROUND 4 UX REGRESSION TESTS (R4.1 - R4.19)
            // =========================================================================

            // R4.2: Denied/Failed passcode prompt must NOT display literal untranslated i18n keys
            {
                let _ = ui_tx_u
                    .send(UiMsg::Conference(ConferenceEvent::StateChanged(
                        ConferenceState::Denied {
                            reason: "Room password required (not-authorized)".into(),
                        },
                    )))
                    .await;
                tick().await;
                tick().await;
                if passphrase_lbl_u.text().as_str() == "prejoin.passcode_label"
                    || e2ee_hint_u.text().as_str() == "prejoin.passcode_hint"
                {
                    failures.push(format!(
                        "R4.2: passcode Denied rendered raw i18n keys (lbl={:?}, hint={:?})",
                        passphrase_lbl_u.text(),
                        e2ee_hint_u.text()
                    ));
                }
            }

            // R4.4: Breakout room Join button disabled on click must be re-enabled on ReturnToMainRoom
            {
                stack_u.set_visible_child_name("meeting");
                let _ = ui_tx_u
                    .send(UiMsg::Conference(ConferenceEvent::BreakoutRoomsUpdated(
                        vec![conflux_core::BreakoutRoom {
                            id: "br-r4".into(),
                            name: "Room R4".into(),
                            sequence: 1,
                            duration_secs: 600,
                            remaining_secs: Some(600),
                            is_free_join: true,
                            join_url: Some("https://bbb.example.org/b/br-r4".into()),
                            participants: Vec::new(),
                        }],
                    )))
                    .await;
                tick().await;
                tick().await;
                fn find_join_button(w: &gtk4::Widget) -> Option<gtk4::Button> {
                    if let Ok(b) = w.clone().downcast::<gtk4::Button>()
                        && b.label().as_deref() == Some("Join")
                    {
                        return Some(b);
                    }
                    let mut c = w.first_child();
                    while let Some(child) = c {
                        if let Some(found) = find_join_button(&child) {
                            return Some(found);
                        }
                        c = child.next_sibling();
                    }
                    None
                }
                if let Some(jbtn) = find_join_button(breakouts_list_u.upcast_ref()) {
                    jbtn.set_sensitive(false);
                    in_br_u.store(true, std::sync::atomic::Ordering::SeqCst);
                    let _ = ui_tx_u.send(UiMsg::ReturnToMainRoom).await;
                    tick().await;
                    tick().await;
                    if !jbtn.is_sensitive() {
                        failures.push(
                            "R4.4: breakout room Join button remained permanently disabled after ReturnToMainRoom"
                                .into(),
                        );
                    }
                } else {
                    failures.push("R4.4: breakout room Join button not found".into());
                }
            }

            // R4.5: Clicking share_btn after WebRtcMediaFailed while WebRTC backend active must NOT start SfB share
            {
                let slot = Arc::clone(&active_backend_u);
                rt_u.block_on(async move {
                    let b = default_registry()
                        .create_backend_for_url("https://meet.jit.si/conflux-r4-noshare")
                        .expect("create Jitsi backend");
                    *slot.lock().await = Some(b);
                });
                {
                    let mut m = media_u.borrow_mut();
                    m.webrtc_outbound_tx = None;
                    m.webrtc_cmd_tx = None;
                    m.screen_capture = None;
                    m.screencast = None;
                    m.webrtc_screen_tx = None;
                    m.fake_screen_sharing = false;
                }
                share_btn_u.emit_clicked();
                tick().await;
                let leaked_share = {
                    let m = media_u.borrow();
                    m.fake_screen_sharing || m.screen_capture.is_some()
                };
                if leaked_share {
                    failures.push(
                        "R4.5: share_btn fell through to SfB RDP share after WebRtcMediaFailed"
                            .into(),
                    );
                    let mut m = media_u.borrow_mut();
                    m.screen_capture = None;
                    m.fake_screen_sharing = false;
                }
                let slot2 = Arc::clone(&active_backend_u);
                rt_u.block_on(async move {
                    *slot2.lock().await = None;
                });
            }

            // R4.6: Toggling share_screen_audio_check ON mid-WebRTC-share must send SetScreenShareActive(has_audio=true)
            {
                let (cmd_tx, mut cmd_rx) = tokio::sync::mpsc::channel(8);
                let (out_tx, _out_rx) = tokio::sync::mpsc::channel(8);
                share_audio_chk_u.set_active(false);
                tick().await;
                {
                    let mut m = media_u.borrow_mut();
                    m.webrtc_outbound_tx = Some(out_tx);
                    m.webrtc_cmd_tx = Some(cmd_tx);
                    m.webrtc_screen_audio_mode = conflux_core::ScreenAudioMode::DedicatedTrack;
                    m.fake_screen_sharing = true;
                }
                share_audio_chk_u.set_active(true);
                tick().await;
                let mut sent_audio_true = false;
                while let Ok(cmd) = cmd_rx.try_recv() {
                    if matches!(
                        cmd,
                        conflux_core::WebRtcMediaCommand::SetScreenShareActive {
                            active: true,
                            has_audio: true,
                            ..
                        }
                    ) {
                        sent_audio_true = true;
                    }
                }
                if !sent_audio_true {
                    failures.push(
                        "R4.6: toggling share_screen_audio_check mid-share did not send SetScreenShareActive(has_audio=true)"
                            .into(),
                    );
                }
                {
                    let mut m = media_u.borrow_mut();
                    m.webrtc_outbound_tx = None;
                    m.webrtc_cmd_tx = None;
                    m.fake_screen_sharing = false;
                    m.stop_screen_audio();
                }
            }

            // R4.10: Receiving ParticipantJoined while in Lobby (with show_sidebar_check=true) must NOT set sidebar visible=false
            {
                show_sidebar_u.set_active(true);
                stack_u.set_visible_child_name("lobby");
                tick().await;
                let _ = ui_tx_u
                    .send(UiMsg::Conference(ConferenceEvent::ParticipantJoined(
                        conflux_core::ConferenceParticipant {
                            id: "lobby-peer-r4".into(),
                            display_name: "Lobby Peer".into(),
                            role: conflux_core::ConferenceRole::Attendee,
                            audio_muted: false,
                            video_active: false,
                            screen_sharing: false,
                            in_lobby: false,
                            hand_raised: false,
                            reaction_emoji: None,
                        },
                    )))
                    .await;
                tick().await;
                tick().await;
                if !sidebar_u.property::<bool>("visible") {
                    failures.push(
                        "R4.10: pre-connect ParticipantJoined in Lobby set sidebar visible=false while show_sidebar_check=true"
                            .into(),
                    );
                }
                stack_u.set_visible_child_name("meeting");
                show_sidebar_u.set_active(false);
                tick().await;
            }

            // R4.13: Under jitsi_capabilities(true), poll_publish_btn must be hidden (not a dead no-op)
            {
                let _ = ui_tx_u
                    .send(UiMsg::CapabilitiesUpdated(
                        conflux_core::jitsi_backend::jitsi_capabilities(true),
                    ))
                    .await;
                tick().await;
                tick().await;
                if poll_pub_btn_u.property::<bool>("visible") {
                    failures.push(
                        "R4.13: poll_publish_btn remained visible under jitsi_capabilities(true)"
                            .into(),
                    );
                }
            }

            // R4.18: SfB ScreenShareStarted with self name when name_entry is whitespace-padded must NOT kill local share
            {
                name_entry_u.set_text("  Alice SfB  ");
                {
                    let mut m = media_u.borrow_mut();
                    m.local_display_name = "Alice SfB".into();
                    m.fake_screen_sharing = true;
                }
                let _ = ui_tx_u
                    .send(UiMsg::Meeting(MeetingEvent::ScreenShareStarted {
                        presenter_id: "self-sfb".into(),
                        presenter_name: "Alice SfB".into(),
                    }))
                    .await;
                tick().await;
                tick().await;
                if !media_u.borrow().fake_screen_sharing {
                    failures.push(
                        "R4.18: SfB ScreenShareStarted with whitespace-padded name_entry killed our own local screen share"
                            .into(),
                    );
                }
                media_u.borrow_mut().fake_screen_sharing = false;
            }

            // =========================================================================
            // ROUND 5 UX REGRESSION TESTS (R5.1 - R5.7)
            // =========================================================================

            // R5.1: CapabilitiesChanged(bbb_capabilities(true)) must restore poll_publish_btn visibility
            {
                let _ = ui_tx_u
                    .send(UiMsg::CapabilitiesUpdated(
                        conflux_core::bbb_backend::bbb_capabilities(false),
                    ))
                    .await;
                tick().await;
                let _ = ui_tx_u
                    .send(UiMsg::Conference(ConferenceEvent::CapabilitiesChanged(
                        conflux_core::bbb_backend::bbb_capabilities(true),
                    )))
                    .await;
                tick().await;
                tick().await;
                if !poll_pub_btn_u.property::<bool>("visible") {
                    failures.push(
                        "R5.1: CapabilitiesChanged(bbb_capabilities(true)) left poll_publish_btn hidden"
                            .into(),
                    );
                }
            }

            // R5.3: SfB MeetingEvent::ChatReceived while in Lobby with show_sidebar_check=true must NOT hide sidebar
            {
                show_sidebar_u.set_active(true);
                stack_u.set_visible_child_name("lobby");
                tick().await;
                let _ = ui_tx_u
                    .send(UiMsg::Meeting(MeetingEvent::ChatReceived(
                        conflux_sfb::ChatMessage {
                            id: "msg-r5".into(),
                            sender_id: "sip:bob@contoso.com".into(),
                            sender_name: "Bob SfB".into(),
                            text: "Hello from lobby".into(),
                            timestamp: chrono::Utc::now(),
                            is_self: false,
                        },
                    )))
                    .await;
                tick().await;
                tick().await;
                if !sidebar_u.property::<bool>("visible") {
                    failures.push(
                        "R5.3: SfB MeetingEvent::ChatReceived in Lobby hid sidebar while show_sidebar_check=true"
                            .into(),
                    );
                }
                stack_u.set_visible_child_name("meeting");
                show_sidebar_u.set_active(false);
                tick().await;
            }

            // R5.6: SwitchToBreakoutRoom must clear stale Poll UI & re-enable prior breakout Join buttons
            {
                let live_poll = conflux_core::ConferencePoll {
                    id: "poll-r5".into(),
                    question: "Main room poll".into(),
                    multiple_response: false,
                    ended: false,
                    published: false,
                    options: vec![
                        conflux_core::PollOption {
                            id: 0,
                            key: "Yes".into(),
                            vote_count: 0,
                        },
                        conflux_core::PollOption {
                            id: 1,
                            key: "No".into(),
                            vote_count: 0,
                        },
                    ],
                };
                let _ = ui_tx_u
                    .send(UiMsg::Conference(ConferenceEvent::PollUpdated(Some(
                        live_poll,
                    ))))
                    .await;
                tick().await;
                let _ = ui_tx_u
                    .send(UiMsg::Conference(ConferenceEvent::BreakoutRoomsUpdated(
                        vec![conflux_core::BreakoutRoom {
                            id: "br-r5-1".into(),
                            name: "Room 1".into(),
                            sequence: 1,
                            duration_secs: 600,
                            remaining_secs: Some(600),
                            is_free_join: true,
                            join_url: Some("https://bbb.example.org/b/br-r5-1".into()),
                            participants: Vec::new(),
                        }],
                    )))
                    .await;
                tick().await;
                fn find_first_btn(w: &gtk4::Widget) -> Option<gtk4::Button> {
                    if let Ok(b) = w.clone().downcast::<gtk4::Button>() {
                        return Some(b);
                    }
                    let mut c = w.first_child();
                    while let Some(child) = c {
                        if let Some(found) = find_first_btn(&child) {
                            return Some(found);
                        }
                        c = child.next_sibling();
                    }
                    None
                }
                let br_btn = find_first_btn(breakouts_list_u.upcast_ref());
                if let Some(ref b) = br_btn {
                    b.set_sensitive(false);
                }
                let hold = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
                let port = hold.local_addr().unwrap().port();
                let _ = ui_tx_u
                    .send(UiMsg::SwitchToBreakoutRoom {
                        room_name: "Room 2".into(),
                        join_url: format!("http://127.0.0.1:{port}/b/br-r5-2"),
                    })
                    .await;
                tick().await;
                if poll_pub_btn_u.is_sensitive()
                    || poll_cancel_btn_u.is_sensitive()
                    || media_u.borrow().has_unread_poll
                {
                    failures.push(format!(
                        "R5.6b: SwitchToBreakoutRoom leaked stale Poll UI (pub={}, end={}, unread={})",
                        poll_pub_btn_u.is_sensitive(),
                        poll_cancel_btn_u.is_sensitive(),
                        media_u.borrow().has_unread_poll
                    ));
                }
                if br_btn.as_ref().is_some_and(|b| !b.is_sensitive()) {
                    failures.push(
                        "R5.6a: SwitchToBreakoutRoom left previous breakout room Join button permanently disabled"
                            .into(),
                    );
                }
                drop(hold);
                let _ = ui_tx_u.send(UiMsg::ReturnToMainRoom).await;
                tick().await;
                in_br_u.store(false, std::sync::atomic::Ordering::SeqCst);
            }

            // R5.5: CMS SessionEnded Error("Disconnected by Cisco Meeting Server: removedByHost") + Left must show reason in join_status
            {
                stack_u.set_visible_child_name("meeting");
                tick().await;
                let _ = ui_tx_u
                    .send(UiMsg::Conference(ConferenceEvent::Error(
                        "Disconnected by Cisco Meeting Server: removedByHost".into(),
                    )))
                    .await;
                let _ = ui_tx_u
                    .send(UiMsg::Conference(ConferenceEvent::StateChanged(
                        ConferenceState::Left,
                    )))
                    .await;
                tick().await;
                tick().await;
                if !join_status_u.is_visible() || !join_status_u.text().contains("removedByHost") {
                    failures.push(format!(
                        "R5.5: ConferenceState::Left wiped prior CMS disconnect reason (vis={}, text={:?})",
                        join_status_u.is_visible(),
                        join_status_u.text()
                    ));
                }
            }

            // =========================================================================
            // ROUND 6 UX REGRESSION TESTS (R6.1 - R6.4)
            // =========================================================================

            // R6.1: SwitchToBreakoutRoom & ReturnToMainRoom must preserve connected_since & breakout_timers
            {
                stack_u.set_visible_child_name("meeting");
                tick().await;
                let long_ago = std::time::Instant::now()
                    .checked_sub(std::time::Duration::from_secs(90))
                    .unwrap_or_else(std::time::Instant::now);
                media_u.borrow_mut().connected_since = Some(long_ago);
                let _ = ui_tx_u
                    .send(UiMsg::Conference(ConferenceEvent::BreakoutRoomsUpdated(
                        vec![
                            conflux_core::BreakoutRoom {
                                id: "br-r6-1".into(),
                                name: "Room 1".into(),
                                sequence: 1,
                                duration_secs: 600,
                                remaining_secs: Some(600),
                                is_free_join: true,
                                join_url: Some("https://bbb.example.org/b/br-r6-1".into()),
                                participants: Vec::new(),
                            },
                            conflux_core::BreakoutRoom {
                                id: "br-r6-2".into(),
                                name: "Room 2".into(),
                                sequence: 2,
                                duration_secs: 600,
                                remaining_secs: Some(600),
                                is_free_join: true,
                                join_url: Some("https://bbb.example.org/b/br-r6-2".into()),
                                participants: Vec::new(),
                            },
                        ],
                    )))
                    .await;
                tick().await;
                let hold = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
                let port = hold.local_addr().unwrap().port();
                let _ = ui_tx_u
                    .send(UiMsg::SwitchToBreakoutRoom {
                        room_name: "Room 1".into(),
                        join_url: format!("http://127.0.0.1:{port}/b/br-r6-1"),
                    })
                    .await;
                tick().await;
                {
                    let m = media_u.borrow();
                    if m.connected_since.is_none_or(|t| t.elapsed().as_secs() < 80) {
                        failures.push(format!(
                            "R6.1a: SwitchToBreakoutRoom wiped/reset connected_since ({:?})",
                            m.connected_since.map(|t| t.elapsed().as_secs())
                        ));
                    }
                    if m.breakout_timers.len() != 2 {
                        failures.push(format!(
                            "R6.1b: SwitchToBreakoutRoom cleared breakout_timers (len={})",
                            m.breakout_timers.len()
                        ));
                    }
                }
                let _ = ui_tx_u.send(UiMsg::ReturnToMainRoom).await;
                tick().await;
                {
                    let m = media_u.borrow();
                    if m.connected_since.is_none_or(|t| t.elapsed().as_secs() < 80) {
                        failures.push(format!(
                            "R6.1c: ReturnToMainRoom lost connected_since ({:?})",
                            m.connected_since.map(|t| t.elapsed().as_secs())
                        ));
                    }
                    if m.breakout_timers.len() != 2 {
                        failures.push(format!(
                            "R6.1d: ReturnToMainRoom cleared breakout_timers (len={})",
                            m.breakout_timers.len()
                        ));
                    }
                }
                // Joining Room 2 after returning must still populate breakout_active_deadline
                let _ = ui_tx_u
                    .send(UiMsg::SwitchToBreakoutRoom {
                        room_name: "Room 2".into(),
                        join_url: format!("http://127.0.0.1:{port}/b/br-r6-2"),
                    })
                    .await;
                tick().await;
                if media_u.borrow().breakout_active_deadline.is_none() {
                    failures.push(
                        "R6.1e: Joining second breakout room lost breakout_active_deadline".into(),
                    );
                }
                drop(hold);
                let _ = ui_tx_u.send(UiMsg::ReturnToMainRoom).await;
                tick().await;
                in_br_u.store(false, std::sync::atomic::Ordering::SeqCst);
            }

            // R6.2: Breakout room connection failure must show error toast instead of silent snap-back
            {
                toast_u.set_text("");
                toast_u.set_visible(false);
                let _ = ui_tx_u
                    .send(UiMsg::SwitchToBreakoutRoom {
                        room_name: "Broken Room".into(),
                        join_url: "not-a-valid-protocol://broken.invalid/room".into(),
                    })
                    .await;
                for _ in 0..8 {
                    tick().await;
                }
                if !toast_u.is_visible() || toast_u.text().trim().is_empty() {
                    failures.push(format!(
                        "R6.2: Breakout room failure silently snapped back without toast (vis={}, text={:?})",
                        toast_u.is_visible(),
                        toast_u.text()
                    ));
                }
                in_br_u.store(false, std::sync::atomic::Ordering::SeqCst);
            }

            // R6.3: Connection & Call Stats popover must report active WebRTC screen share
            {
                stack_u.set_visible_child_name("meeting");
                media_u.borrow_mut().rdp_active = false;
                media_u.borrow_mut().screen_capture = None;
                media_u.borrow_mut().fake_screen_sharing = true;
                stats_popover_u.popup();
                glib::timeout_future(std::time::Duration::from_millis(1200)).await;
                let stats_txt = stats_screen_u.text().to_string();
                stats_popover_u.popdown();
                media_u.borrow_mut().fake_screen_sharing = false;
                if !stats_txt.contains("Sharing your screen") {
                    failures.push(format!(
                        "R6.3: Connection & Call Stats reported {:?} while WebRTC screen share was active",
                        stats_txt
                    ));
                }
            }

            // R6.4: PollUpdated(None), SwitchToBreakoutRoom, ReturnToMainRoom must preserve Polls dock active highlight when Polls tab is open
            {
                stack_u.set_visible_child_name("meeting");
                show_sidebar_u.set_active(true);
                sidebar_u.set_visible(true);
                sidebar_stack_u.set_visible_child_name("polls");
                set_dock_btn_state(
                    &polls_dock_u,
                    "view-list-symbolic",
                    &tr("dock.polls"),
                    DockStyle::Active,
                );
                tick().await;
                let _ = ui_tx_u
                    .send(UiMsg::Conference(ConferenceEvent::PollUpdated(None)))
                    .await;
                tick().await;
                if !polls_dock_u.has_css_class("dock-btn-active") {
                    failures.push(
                        "R6.4a: PollUpdated(None) stripped dock-btn-active from Polls dock while Polls tab was open"
                            .into(),
                    );
                }
                set_dock_btn_state(
                    &polls_dock_u,
                    "view-list-symbolic",
                    &tr("dock.polls"),
                    DockStyle::Active,
                );
                let hold = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
                let port = hold.local_addr().unwrap().port();
                let _ = ui_tx_u
                    .send(UiMsg::SwitchToBreakoutRoom {
                        room_name: "Room Polls".into(),
                        join_url: format!("http://127.0.0.1:{port}/b/br-r6-polls"),
                    })
                    .await;
                tick().await;
                if !polls_dock_u.has_css_class("dock-btn-active") {
                    failures.push(
                        "R6.4b: SwitchToBreakoutRoom stripped dock-btn-active from Polls dock while Polls tab was open"
                            .into(),
                    );
                }
                set_dock_btn_state(
                    &polls_dock_u,
                    "view-list-symbolic",
                    &tr("dock.polls"),
                    DockStyle::Active,
                );
                let _ = ui_tx_u.send(UiMsg::ReturnToMainRoom).await;
                tick().await;
                if !polls_dock_u.has_css_class("dock-btn-active") {
                    failures.push(
                        "R6.4c: ReturnToMainRoom stripped dock-btn-active from Polls dock while Polls tab was open"
                            .into(),
                    );
                }
                drop(hold);
                in_br_u.store(false, std::sync::atomic::Ordering::SeqCst);
                show_sidebar_u.set_active(false);
                tick().await;
            }

            // =========================================================================
            // ROUND 7 UX REGRESSION TESTS (R7.1, R7.2, R7.3, R7.5)
            // =========================================================================

            // R7.1: Connection & Call Stats popover must report inbound remote WebRTC screen share
            {
                stack_u.set_visible_child_name("meeting");
                {
                    let mut m = media_u.borrow_mut();
                    m.rdp_active = false;
                    m.screen_capture = None;
                    m.webrtc_screen_tx = None;
                    m.fake_screen_sharing = false;
                    let dummy_tex: gtk4::gdk::Paintable = gtk4::gdk::MemoryTexture::new(
                        2,
                        2,
                        gtk4::gdk::MemoryFormat::R8g8b8a8,
                        &glib::Bytes::from(&[0u8; 16]),
                        8,
                    )
                    .upcast();
                    m.remote_tiles.push(crate::state::RemoteTileData {
                        ssrc: 9007,
                        mid: Some("TR_SC_r71".into()),
                        label: "Alice (Screen Share)".into(),
                        paintable: dummy_tex,
                    });
                }
                stats_popover_u.popup();
                glib::timeout_future(std::time::Duration::from_millis(1200)).await;
                let stats_txt = stats_screen_u.text().to_string();
                stats_popover_u.popdown();
                media_u.borrow_mut().remote_tiles.retain(|t| t.ssrc != 9007);
                if stats_txt == "Screen Share: Inactive"
                    || !stats_txt.contains("Alice (Screen Share)")
                {
                    failures.push(format!(
                        "R7.1: Connection & Call Stats reported {:?} while viewing remote WebRTC screen share",
                        stats_txt
                    ));
                }
            }

            // R7.2: ConferenceEvent::ScreenShareStopped must remove "{name} (Screen Share)" tiles and prune pinned_ssrcs
            {
                {
                    let mut m = media_u.borrow_mut();
                    let dummy_tex: gtk4::gdk::Paintable = gtk4::gdk::MemoryTexture::new(
                        2,
                        2,
                        gtk4::gdk::MemoryFormat::R8g8b8a8,
                        &glib::Bytes::from(&[0u8; 16]),
                        8,
                    )
                    .upcast();
                    m.remote_tiles.push(crate::state::RemoteTileData {
                        ssrc: 9005,
                        mid: Some("TR_SC_r72".into()),
                        label: "Alice (Screen Share)".into(),
                        paintable: dummy_tex,
                    });
                    m.pinned_ssrcs.push(9005);
                }
                let _ = ui_tx_u
                    .send(UiMsg::Conference(ConferenceEvent::ScreenShareStopped {
                        presenter_id: "alice-id".into(),
                    }))
                    .await;
                tick().await;
                tick().await;
                let m = media_u.borrow();
                if m.remote_tiles.iter().any(|t| t.ssrc == 9005) {
                    failures.push(
                        "R7.2a: ScreenShareStopped left remote 'Alice (Screen Share)' tile stuck in remote_tiles"
                            .into(),
                    );
                }
                if m.pinned_ssrcs.contains(&9005) {
                    failures.push(
                        "R7.2b: ScreenShareStopped leaked removed screen-share SSRC 9005 in pinned_ssrcs"
                            .into(),
                    );
                }
                drop(m);
                media_u.borrow_mut().remote_tiles.retain(|t| t.ssrc != 9005);
                media_u.borrow_mut().pinned_ssrcs.retain(|s| *s != 9005);
            }

            // R7.3: show_presenter_window_deferred must NOT pop up orphaned Presenter Companion when sharing already stopped
            {
                let pw_opt = media_u.borrow().presenter_window.clone();
                if let Some(ref pw) = pw_opt {
                    pw.hide();
                }
                {
                    let mut m = media_u.borrow_mut();
                    m.settings.presenter_window_on_share = true;
                    m.webrtc_screen_tx = None;
                    m.screen_capture = None;
                    m.screencast = None;
                    m.fake_screen_sharing = false;
                }
                crate::presenter_window::show_presenter_window_deferred(&media_u, false);
                tick().await;
                tick().await;
                if let Some(ref pw) = pw_opt
                    && pw.is_visible()
                {
                    failures.push(
                        "R7.3: show_presenter_window_deferred popped up orphaned Presenter Companion when no screen share is active"
                            .into(),
                    );
                    pw.hide();
                }
            }

            // R7.5: Breakout moderator buttons (Create Rooms, Close All, Leave Breakout) must show ActionErrorToast on failure
            {
                struct FailingBreakoutCtrl;
                impl conflux_core::BreakoutController for FailingBreakoutCtrl {
                    fn list_rooms<'life0, 'async_trait>(
                        &'life0 self,
                    ) -> std::pin::Pin<
                        Box<
                            dyn std::future::Future<
                                    Output = conflux_core::CoreResult<
                                        Vec<conflux_core::BreakoutRoom>,
                                    >,
                                > + Send
                                + 'async_trait,
                        >,
                    >
                    where
                        'life0: 'async_trait,
                        Self: 'async_trait,
                    {
                        Box::pin(async { Ok(Vec::new()) })
                    }
                    fn create_rooms<'life0, 'async_trait>(
                        &'life0 self,
                        _req: conflux_core::CreateBreakoutRoomsRequest,
                    ) -> std::pin::Pin<
                        Box<
                            dyn std::future::Future<Output = conflux_core::CoreResult<()>>
                                + Send
                                + 'async_trait,
                        >,
                    >
                    where
                        'life0: 'async_trait,
                        Self: 'async_trait,
                    {
                        Box::pin(async {
                            Err(conflux_core::CoreError::Protocol(
                                "moderator permission denied".into(),
                            ))
                        })
                    }
                    fn join_room<'life0, 'life1, 'async_trait>(
                        &'life0 self,
                        _room_id: &'life1 str,
                    ) -> std::pin::Pin<
                        Box<
                            dyn std::future::Future<
                                    Output = conflux_core::CoreResult<
                                        conflux_core::BreakoutJoinTarget,
                                    >,
                                > + Send
                                + 'async_trait,
                        >,
                    >
                    where
                        'life0: 'async_trait,
                        'life1: 'async_trait,
                        Self: 'async_trait,
                    {
                        Box::pin(async {
                            Err(conflux_core::CoreError::Protocol("join denied".into()))
                        })
                    }
                    fn leave_room<'life0, 'async_trait>(
                        &'life0 self,
                    ) -> std::pin::Pin<
                        Box<
                            dyn std::future::Future<Output = conflux_core::CoreResult<()>>
                                + Send
                                + 'async_trait,
                        >,
                    >
                    where
                        'life0: 'async_trait,
                        Self: 'async_trait,
                    {
                        Box::pin(async {
                            Err(conflux_core::CoreError::Protocol(
                                "leave breakout rejected".into(),
                            ))
                        })
                    }
                    fn close_all_rooms<'life0, 'async_trait>(
                        &'life0 self,
                    ) -> std::pin::Pin<
                        Box<
                            dyn std::future::Future<Output = conflux_core::CoreResult<()>>
                                + Send
                                + 'async_trait,
                        >,
                    >
                    where
                        'life0: 'async_trait,
                        Self: 'async_trait,
                    {
                        Box::pin(async {
                            Err(conflux_core::CoreError::Protocol(
                                "close breakout rejected".into(),
                            ))
                        })
                    }
                    fn extend_rooms<'life0, 'async_trait>(
                        &'life0 self,
                        _extra_minutes: u32,
                    ) -> std::pin::Pin<
                        Box<
                            dyn std::future::Future<Output = conflux_core::CoreResult<()>>
                                + Send
                                + 'async_trait,
                        >,
                    >
                    where
                        'life0: 'async_trait,
                        Self: 'async_trait,
                    {
                        Box::pin(async { Ok(()) })
                    }
                    fn send_broadcast_message<'life0, 'life1, 'async_trait>(
                        &'life0 self,
                        _text: &'life1 str,
                    ) -> std::pin::Pin<
                        Box<
                            dyn std::future::Future<Output = conflux_core::CoreResult<()>>
                                + Send
                                + 'async_trait,
                        >,
                    >
                    where
                        'life0: 'async_trait,
                        'life1: 'async_trait,
                        Self: 'async_trait,
                    {
                        Box::pin(async {
                            Err(conflux_core::CoreError::Protocol(
                                "broadcast rejected".into(),
                            ))
                        })
                    }
                }
                *active_breakouts_u.lock().await = Some(Arc::new(FailingBreakoutCtrl));
                in_br_u.store(false, std::sync::atomic::Ordering::SeqCst);

                for (label, btn) in [
                    ("R7.5a create_rooms", &breakout_create_btn_u),
                    ("R7.5b close_all_rooms", &breakout_close_all_btn_u),
                    ("R7.5c leave_room", &breakout_leave_btn_u),
                ] {
                    toast_u.set_text("");
                    toast_u.set_visible(false);
                    btn.emit_clicked();
                    tick().await;
                    tick().await;
                    if !toast_u.is_visible() || toast_u.text().trim().is_empty() {
                        failures.push(format!(
                            "{label}: failed breakout action silently swallowed error without toast (vis={}, text={:?})",
                            toast_u.is_visible(),
                            toast_u.text()
                        ));
                    }
                }
                *active_breakouts_u.lock().await = None;
            }

            // =========================================================================
            // ROUND 8 UX REGRESSION TESTS (R8.2, R8.3)
            // =========================================================================

            // R8.2: Speaker & Focus layouts must spotlight active_speaker_name (and Focus must not pause active speaker's SFU viewport)
            {
                stack_u.set_visible_child_name("meeting");
                let dummy_tex = || -> gtk4::gdk::Paintable {
                    gtk4::gdk::MemoryTexture::new(
                        2,
                        2,
                        gtk4::gdk::MemoryFormat::R8g8b8a8,
                        &glib::Bytes::from(&[0u8; 16]),
                        8,
                    )
                    .upcast()
                };
                {
                    let mut m = media_u.borrow_mut();
                    m.rdp_active = false;
                    m.pinned_ssrcs.clear();
                    m.remote_tiles.clear();
                    m.remote_tiles.push(crate::state::RemoteTileData {
                        ssrc: 9000,
                        mid: Some("mid_alice".into()),
                        label: "Alice".into(),
                        paintable: dummy_tex(),
                    });
                    m.remote_tiles.push(crate::state::RemoteTileData {
                        ssrc: 9001,
                        mid: Some("mid_bob".into()),
                        label: "Bob".into(),
                        paintable: dummy_tex(),
                    });
                    m.layout_mode = LayoutMode::Speaker;
                }
                let _ = ui_tx_u
                    .send(UiMsg::WebRtcSpeakers(vec!["Bob".into()]))
                    .await;
                tick().await;
                tick().await;

                // Inspect first label inside the spotlight (first child of vbox in stage_container)
                fn first_tile_name_label(w: &gtk4::Widget) -> Option<String> {
                    if let Ok(lbl) = w.clone().downcast::<gtk4::Label>()
                        && lbl.has_css_class("name-pill")
                    {
                        return Some(lbl.text().to_string());
                    }
                    let mut c = w.first_child();
                    while let Some(child) = c {
                        if let Some(found) = first_tile_name_label(&child) {
                            return Some(found);
                        }
                        c = child.next_sibling();
                    }
                    None
                }
                let spot_name = stage_u
                    .first_child()
                    .and_then(|vbox| vbox.first_child())
                    .and_then(|spot| first_tile_name_label(&spot));
                if spot_name.as_deref() != Some("Bob") {
                    failures.push(format!(
                        "R8.2a: Speaker layout spotlighted {:?} instead of active speaker \"Bob\"",
                        spot_name
                    ));
                }

                // Switch to Focus mode and capture SetRemoteVideoViewport commands
                let (vp_tx, mut vp_rx) =
                    tokio::sync::mpsc::channel::<conflux_core::WebRtcMediaCommand>(16);
                {
                    let mut m = media_u.borrow_mut();
                    m.layout_mode = LayoutMode::Focus;
                    m.last_viewport_reports.clear();
                    m.webrtc_cmd_tx = Some(vp_tx);
                    if let Some(ref pw) = m.presenter_window {
                        pw.hide();
                    }
                }
                crate::stage::rebuild_stage(
                    &stage_u,
                    &video_pic_u,
                    &local_prev_u,
                    &media_u,
                    &layout_btn_u,
                );
                let mut bob_vp: Option<(bool, u32)> = None;
                let mut alice_vp: Option<(bool, u32)> = None;
                while let Ok(cmd) = vp_rx.try_recv() {
                    if let conflux_core::WebRtcMediaCommand::SetRemoteVideoViewport {
                        mid,
                        visible,
                        priority,
                        ..
                    } = cmd
                    {
                        if mid == "mid_bob" {
                            bob_vp = Some((visible, priority));
                        } else if mid == "mid_alice" {
                            alice_vp = Some((visible, priority));
                        }
                    }
                }
                if bob_vp != Some((true, 1)) || alice_vp != Some((false, 0)) {
                    failures.push(format!(
                        "R8.2b: Focus layout sent wrong SFU viewports for active speaker Bob (bob={bob_vp:?}, alice={alice_vp:?})"
                    ));
                }
                {
                    let mut m = media_u.borrow_mut();
                    m.webrtc_cmd_tx = None;
                    m.remote_tiles.clear();
                    m.active_speaker_name = None;
                    m.layout_mode = LayoutMode::Gallery;
                }
            }

            // R8.3: Failed emoji reaction must show ActionErrorToast instead of silently swallowing error
            {
                let slot = Arc::clone(&active_backend_u);
                rt_u.block_on(async move {
                    let disconnected_jitsi = default_registry()
                        .create_backend_for_url("https://meet.jit.si/r83-reaction-fail")
                        .unwrap();
                    *slot.lock().await = Some(disconnected_jitsi);
                });
                toast_u.set_text("");
                toast_u.set_visible(false);
                fn find_first_btn_r83(w: &gtk4::Widget) -> Option<gtk4::Button> {
                    if let Ok(b) = w.clone().downcast::<gtk4::Button>() {
                        return Some(b);
                    }
                    let mut c = w.first_child();
                    while let Some(child) = c {
                        if let Some(found) = find_first_btn_r83(&child) {
                            return Some(found);
                        }
                        c = child.next_sibling();
                    }
                    None
                }
                if let Some(pop) = reactions_btn_u.popover()
                    && let Some(btn) = find_first_btn_r83(pop.upcast_ref())
                {
                    btn.emit_clicked();
                }
                tick().await;
                tick().await;
                if !toast_u.is_visible() || toast_u.text().trim().is_empty() {
                    failures.push(format!(
                        "R8.3: Failed emoji reaction silently swallowed error without toast (vis={}, text={:?})",
                        toast_u.is_visible(),
                        toast_u.text()
                    ));
                }
                let slot2 = Arc::clone(&active_backend_u);
                rt_u.block_on(async move {
                    *slot2.lock().await = None;
                });
            }

            // =========================================================================
            // ROUND 9 UX REGRESSION TESTS (R9.1, R9.2, R9.3)
            // =========================================================================

            // R9.1: UiMsg::WebRtcSpeakers(["PA_self", "PA_bob"]) must NOT drop active remote speaker when self also speaks
            {
                stack_u.set_visible_child_name("meeting");
                let dummy_tex = || -> gtk4::gdk::Paintable {
                    gtk4::gdk::MemoryTexture::new(
                        2,
                        2,
                        gtk4::gdk::MemoryFormat::R8g8b8a8,
                        &glib::Bytes::from(&[0u8; 16]),
                        8,
                    )
                    .upcast()
                };
                let (vp_tx, mut vp_rx) =
                    tokio::sync::mpsc::channel::<conflux_core::WebRtcMediaCommand>(16);
                {
                    let mut m = media_u.borrow_mut();
                    m.rdp_active = false;
                    m.pinned_ssrcs.clear();
                    m.roster_participants = vec![
                        ("PA_alice".into(), "Alice".into()),
                        ("PA_bob".into(), "Bob".into()),
                    ];
                    m.remote_tiles = vec![
                        crate::state::RemoteTileData {
                            ssrc: 9000,
                            mid: Some("mid_alice".into()),
                            label: "Alice".into(),
                            paintable: dummy_tex(),
                        },
                        crate::state::RemoteTileData {
                            ssrc: 9001,
                            mid: Some("mid_bob".into()),
                            label: "Bob".into(),
                            paintable: dummy_tex(),
                        },
                    ];
                    m.active_speaker_name = None;
                    m.layout_mode = LayoutMode::Focus;
                    m.last_viewport_reports.clear();
                    m.webrtc_cmd_tx = Some(vp_tx);
                    if let Some(ref pw) = m.presenter_window {
                        pw.hide();
                    }
                }
                let _ = ui_tx_u
                    .send(UiMsg::WebRtcSpeakers(vec![
                        "PA_self".into(),
                        "PA_bob".into(),
                    ]))
                    .await;
                tick().await;
                tick().await;
                let active_spk = media_u.borrow().active_speaker_name.clone();
                let mut bob_vp: Option<(bool, u32)> = None;
                while let Ok(cmd) = vp_rx.try_recv() {
                    if let conflux_core::WebRtcMediaCommand::SetRemoteVideoViewport {
                        mid,
                        visible,
                        priority,
                        ..
                    } = cmd
                        && mid == "mid_bob"
                    {
                        bob_vp = Some((visible, priority));
                    }
                }
                if active_spk.as_deref() != Some("Bob") || bob_vp != Some((true, 1)) {
                    failures.push(format!(
                        "R9.1: WebRtcSpeakers([PA_self, PA_bob]) dropped remote active speaker (active={active_spk:?}, bob_vp={bob_vp:?})"
                    ));
                }
                {
                    let mut m = media_u.borrow_mut();
                    m.webrtc_cmd_tx = None;
                    m.remote_tiles.clear();
                    m.roster_participants.clear();
                    m.active_speaker_name = None;
                    m.layout_mode = LayoutMode::Gallery;
                }
            }

            // R9.2: PresenterWindow::refresh must promote active_speaker_name for audio-only attendees & match case-insensitively
            {
                let pw_opt = media_u.borrow().presenter_window.clone();
                if let Some(pw) = pw_opt {
                    let dummy_tex: gtk4::gdk::Paintable = gtk4::gdk::MemoryTexture::new(
                        2,
                        2,
                        gtk4::gdk::MemoryFormat::R8g8b8a8,
                        &glib::Bytes::from(&[0u8; 16]),
                        8,
                    )
                    .upcast();
                    // R9.2a: Audio-only Speaker Only mode must show active speaker "Bob", not silent "Alice"
                    {
                        let mut m = media_u.borrow_mut();
                        m.remote_tiles.clear();
                        m.roster_participants =
                            vec![("p1".into(), "Alice".into()), ("p2".into(), "Bob".into())];
                        m.active_speaker_name = Some("Bob".into());
                    }
                    {
                        let m = media_u.borrow();
                        pw.set_expanded(false, &m);
                        pw.set_speaker_only(true, &m);
                    }
                    fn collect_labels_r92(w: &gtk4::Widget, out: &mut Vec<String>) {
                        if let Ok(lbl) = w.clone().downcast::<gtk4::Label>() {
                            let t = lbl.text().to_string();
                            if !t.is_empty() {
                                out.push(t);
                            }
                        }
                        let mut c = w.first_child();
                        while let Some(child) = c {
                            collect_labels_r92(&child, out);
                            c = child.next_sibling();
                        }
                    }
                    let mut labels = Vec::new();
                    collect_labels_r92(pw.tiles_box().upcast_ref(), &mut labels);
                    if !labels.iter().any(|l| l == "Bob") {
                        failures.push(format!(
                            "R9.2a: PresenterWindow Speaker-Only audio-only view hid active speaker 'Bob' (labels={labels:?})"
                        ));
                    }

                    // R9.2b: Case-insensitive roster/tile matching must not duplicate audio chip & must apply speaking class
                    {
                        let mut m = media_u.borrow_mut();
                        m.roster_participants = vec![("p1".into(), "Alice".into())];
                        m.remote_tiles = vec![crate::state::RemoteTileData {
                            ssrc: 9010,
                            mid: Some("m_alice".into()),
                            label: "alice".into(),
                            paintable: dummy_tex,
                        }];
                        m.active_speaker_name = Some("Alice".into());
                    }
                    {
                        let m = media_u.borrow();
                        pw.set_speaker_only(false, &m);
                    }
                    fn has_speaking_class(w: &gtk4::Widget) -> bool {
                        if w.has_css_class("video-tile-speaking") {
                            return true;
                        }
                        let mut c = w.first_child();
                        while let Some(child) = c {
                            if has_speaking_class(&child) {
                                return true;
                            }
                            c = child.next_sibling();
                        }
                        false
                    }
                    if pw.tile_count() != 1 || !has_speaking_class(pw.tiles_box().upcast_ref()) {
                        failures.push(format!(
                            "R9.2b: PresenterWindow case-sensitive match duplicated tile or missed speaking ring (count={}, speaking={})",
                            pw.tile_count(),
                            has_speaking_class(pw.tiles_box().upcast_ref())
                        ));
                    }
                    pw.hide();
                    let mut m = media_u.borrow_mut();
                    m.remote_tiles.clear();
                    m.roster_participants.clear();
                    m.active_speaker_name = None;
                }
            }

            // R9.3: SfB MeetingState::Connected must reset Test Microphone button labels & level bars after dropping mic_monitor
            {
                stack_u.set_visible_child_name("lobby");
                prejoin_mic_test_u.set_label(&tr("prejoin.mic_test_stop"));
                prejoin_mic_bar_u.set_fraction(0.65);
                test_mic_btn_u.set_label(&tr("settings.stop_test"));
                mic_level_bar_u.set_fraction(0.65);
                media_u.borrow_mut().av_started = true; // avoid spawning SfB ICE gather during synthetic state check
                let _ = ui_tx_u
                    .send(UiMsg::Meeting(MeetingEvent::StateChanged(
                        MeetingState::Connected,
                    )))
                    .await;
                tick().await;
                tick().await;
                if test_mic_btn_u.label().as_deref() != Some(tr("settings.test_mic").as_str())
                    || prejoin_mic_test_u.label().as_deref()
                        != Some(tr("prejoin.mic_test").as_str())
                    || mic_level_bar_u.fraction() > 0.01
                    || prejoin_mic_bar_u.fraction() > 0.01
                {
                    failures.push(format!(
                        "R9.3: SfB MeetingState::Connected left Test Microphone stuck (settings={:?}/{:.2}, prejoin={:?}/{:.2})",
                        test_mic_btn_u.label(),
                        mic_level_bar_u.fraction(),
                        prejoin_mic_test_u.label(),
                        prejoin_mic_bar_u.fraction(),
                    ));
                }
                media_u.borrow_mut().av_started = false;
            }

            // =========================================================================
            // ROUND 10 UX REGRESSION TESTS (R10.2, R10.3)
            // =========================================================================

            // R10.2: Leaving while UiMsg::ReturnToMainRoom is in-flight must not leak parked main_backend or flash Media error on Green Room
            {
                struct SlowFailingMainBackend {
                    left_called: Arc<std::sync::atomic::AtomicBool>,
                    ev_tx: tokio::sync::broadcast::Sender<ConferenceEvent>,
                }
                impl conflux_core::MeetingBackend for SlowFailingMainBackend {
                    fn protocol_id(&self) -> &'static str {
                        "bbb"
                    }
                    fn display_name(&self) -> &'static str {
                        "BigBlueButton (Test)"
                    }
                    fn capabilities(&self) -> conflux_core::Capabilities {
                        conflux_core::Capabilities::default()
                    }
                    fn subscribe(&self) -> tokio::sync::broadcast::Receiver<ConferenceEvent> {
                        self.ev_tx.subscribe()
                    }
                    fn probe<'life0, 'life1, 'async_trait>(
                        &'life0 self,
                        _raw_url: &'life1 str,
                    ) -> std::pin::Pin<
                        Box<
                            dyn std::future::Future<
                                    Output = conflux_core::CoreResult<
                                        conflux_core::BackendProbeReport,
                                    >,
                                > + Send
                                + 'async_trait,
                        >,
                    >
                    where
                        'life0: 'async_trait,
                        'life1: 'async_trait,
                        Self: 'async_trait,
                    {
                        Box::pin(async { Err(conflux_core::CoreError::Protocol("unused".into())) })
                    }
                    fn join<'life0, 'life1, 'life2, 'async_trait>(
                        &'life0 mut self,
                        _raw_url: &'life1 str,
                        _display_name: &'life2 str,
                    ) -> std::pin::Pin<
                        Box<
                            dyn std::future::Future<Output = conflux_core::CoreResult<()>>
                                + Send
                                + 'async_trait,
                        >,
                    >
                    where
                        'life0: 'async_trait,
                        'life1: 'async_trait,
                        'life2: 'async_trait,
                        Self: 'async_trait,
                    {
                        Box::pin(async { Ok(()) })
                    }
                    fn leave<'life0, 'async_trait>(
                        &'life0 mut self,
                    ) -> std::pin::Pin<
                        Box<
                            dyn std::future::Future<Output = conflux_core::CoreResult<()>>
                                + Send
                                + 'async_trait,
                        >,
                    >
                    where
                        'life0: 'async_trait,
                        Self: 'async_trait,
                    {
                        self.left_called
                            .store(true, std::sync::atomic::Ordering::SeqCst);
                        Box::pin(async { Ok(()) })
                    }
                    fn send_chat<'life0, 'life1, 'async_trait>(
                        &'life0 self,
                        _text: &'life1 str,
                    ) -> std::pin::Pin<
                        Box<
                            dyn std::future::Future<Output = conflux_core::CoreResult<()>>
                                + Send
                                + 'async_trait,
                        >,
                    >
                    where
                        'life0: 'async_trait,
                        'life1: 'async_trait,
                        Self: 'async_trait,
                    {
                        Box::pin(async { Ok(()) })
                    }
                    fn send_typing<'life0, 'async_trait>(
                        &'life0 self,
                    ) -> std::pin::Pin<
                        Box<
                            dyn std::future::Future<Output = conflux_core::CoreResult<()>>
                                + Send
                                + 'async_trait,
                        >,
                    >
                    where
                        'life0: 'async_trait,
                        Self: 'async_trait,
                    {
                        Box::pin(async { Ok(()) })
                    }
                    fn participants<'life0, 'async_trait>(
                        &'life0 self,
                    ) -> std::pin::Pin<
                        Box<
                            dyn std::future::Future<
                                    Output = Vec<conflux_core::ConferenceParticipant>,
                                > + Send
                                + 'async_trait,
                        >,
                    >
                    where
                        'life0: 'async_trait,
                        Self: 'async_trait,
                    {
                        Box::pin(async {
                            vec![conflux_core::ConferenceParticipant {
                                id: "ghost-r10".into(),
                                display_name: "Ghost Alice".into(),
                                role: conflux_core::ConferenceRole::Attendee,
                                audio_muted: false,
                                video_active: false,
                                screen_sharing: false,
                                in_lobby: false,
                                hand_raised: false,
                                reaction_emoji: None,
                            }]
                        })
                    }
                    fn start_webrtc_media<'life0, 'async_trait>(
                        &'life0 self,
                    ) -> std::pin::Pin<
                        Box<
                            dyn std::future::Future<
                                    Output = conflux_core::CoreResult<
                                        Option<conflux_core::ConferenceMediaBridge>,
                                    >,
                                > + Send
                                + 'async_trait,
                        >,
                    >
                    where
                        'life0: 'async_trait,
                        Self: 'async_trait,
                    {
                        Box::pin(async {
                            tokio::time::sleep(std::time::Duration::from_millis(160)).await;
                            Err(conflux_core::CoreError::Media(
                                "simulated media failure".into(),
                            ))
                        })
                    }
                }

                let left_called = Arc::new(std::sync::atomic::AtomicBool::new(false));
                let left_chk = Arc::clone(&left_called);
                let parked_slot = Arc::clone(&parked_main_u);
                rt_u.block_on(async move {
                    let (ev_tx, _) = tokio::sync::broadcast::channel(8);
                    *parked_slot.lock().await = Some(Box::new(SlowFailingMainBackend {
                        left_called: left_chk,
                        ev_tx,
                    }));
                });
                stack_u.set_visible_child_name("meeting");
                in_br_u.store(true, std::sync::atomic::Ordering::SeqCst);
                let _ = ui_tx_u.send(UiMsg::ReturnToMainRoom).await;
                tick().await;
                // User clicks Leave while ReturnToMainRoom's start_webrtc_media() is still in flight
                leave_btn_u.emit_clicked();
                glib::timeout_future(std::time::Duration::from_millis(650)).await;
                tick().await;
                tick().await;

                let leaked_backend = {
                    let slot = Arc::clone(&active_backend_u);
                    rt_u.block_on(async move { slot.lock().await.is_some() })
                };
                let left_was_called = left_called.load(std::sync::atomic::Ordering::SeqCst);
                let leaked_roster = !media_u.borrow().roster_participants.is_empty();
                let badge_txt = status_badge_u.text().to_string();
                if leaked_backend || !left_was_called || leaked_roster || badge_txt == "Media error"
                {
                    failures.push(format!(
                        "R10.2: Leave during in-flight ReturnToMainRoom leaked state (active_backend={leaked_backend}, left_called={left_was_called}, roster_nonempty={leaked_roster}, badge={badge_txt:?})"
                    ));
                }
                let slot_clean = Arc::clone(&active_backend_u);
                rt_u.block_on(async move {
                    *slot_clean.lock().await = None;
                });
            }

            // R10.3: Breakout transitions & wire_leave must reset Test Microphone button & mic_level_bar
            {
                // R10.3a: ReturnToMainRoom resets test_mic_btn & mic_level_bar
                stack_u.set_visible_child_name("meeting");
                test_mic_btn_u.set_label(&tr("prejoin.mic_test_stop"));
                mic_level_bar_u.set_fraction(0.65);
                in_br_u.store(true, std::sync::atomic::Ordering::SeqCst);
                let _ = ui_tx_u.send(UiMsg::ReturnToMainRoom).await;
                tick().await;
                tick().await;
                if test_mic_btn_u.label().as_deref() != Some(tr("settings.test_mic").as_str())
                    || mic_level_bar_u.fraction() > 0.01
                {
                    failures.push(format!(
                        "R10.3a: ReturnToMainRoom left Settings Test Microphone stuck (label={:?}, frac={:.2})",
                        test_mic_btn_u.label(),
                        mic_level_bar_u.fraction()
                    ));
                }
                in_br_u.store(false, std::sync::atomic::Ordering::SeqCst);

                // R10.3b: wire_leave resets mic_level_bar to 0.0 even when unmapped
                mic_level_bar_u.set_fraction(0.65);
                leave_btn_u.emit_clicked();
                tick().await;
                if mic_level_bar_u.fraction() > 0.01 {
                    failures.push(format!(
                        "R10.3b: wire_leave left Settings mic_level_bar frozen at {:.2}",
                        mic_level_bar_u.fraction()
                    ));
                }
            }

            // =========================================================================
            // ROUND 11 UX REGRESSION TESTS (R11.1, R11.2)
            // =========================================================================

            // R11.1: Queued UiMsg::SwitchToBreakoutRoom arriving after Leave must NOT show breakout banner on Green Room or leak in_breakout_mode
            {
                leave_btn_u.emit_clicked();
                tick().await;
                let _ = ui_tx_u
                    .send(UiMsg::SwitchToBreakoutRoom {
                        room_name: "Stale Breakout".into(),
                        join_url: "https://bbb.example.org/html5client/?sessionToken=stale".into(),
                    })
                    .await;
                tick().await;
                tick().await;
                let leaked_banner = breakout_banner_u.is_visible() || breakout_lbl_u.is_visible();
                let leaked_name = media_u.borrow().breakout_active_name.is_some();
                let leaked_in_br = in_br_u.load(std::sync::atomic::Ordering::SeqCst);
                if leaked_banner || leaked_name || leaked_in_br {
                    failures.push(format!(
                        "R11.1: Stale SwitchToBreakoutRoom after Leave corrupted Green Room (banner={leaked_banner}, name={leaked_name}, in_br={leaked_in_br})"
                    ));
                }
                breakout_banner_u.set_visible(false);
                media_u.borrow_mut().breakout_active_name = None;
                in_br_u.store(false, std::sync::atomic::Ordering::SeqCst);
            }

            // R11.2: Queued GalleryStreamLabeledAdded & RdpScreenFrameReady arriving after Leave must NOT pollute remote_tiles or video_picture
            {
                leave_btn_u.emit_clicked();
                tick().await;
                let _tile_r112 = conflux_media::WebRtcVideoDecoderTile::start("VP8").ok();
                if let Some(ref tile) = _tile_r112 {
                    let _ = ui_tx_u
                        .send(UiMsg::GalleryStreamLabeledAdded {
                            stream: conflux_media::RemoteVideoStream {
                                ssrc: 9999,
                                sink: tile.sink_element().clone(),
                            },
                            mid: Some("mid_ghost".into()),
                            label: "Ghost Tile".into(),
                        })
                        .await;
                }
                let frame_slot = Arc::new(std::sync::Mutex::new(Some(conflux_media::RdpFrame {
                    width: 4,
                    height: 4,
                    rgba: vec![255u8; 64],
                })));
                let pending_flag = Arc::new(std::sync::atomic::AtomicBool::new(true));
                let _ = ui_tx_u
                    .send(UiMsg::RdpScreenFrameReady {
                        slot: frame_slot,
                        pending: pending_flag,
                    })
                    .await;
                tick().await;
                tick().await;
                let leaked_tile = !media_u.borrow().remote_tiles.is_empty();
                let leaked_rdp = media_u.borrow().rdp_active || video_pic_u.paintable().is_some();
                if leaked_tile || leaked_rdp {
                    failures.push(format!(
                        "R11.2: Queued media frames after Leave leaked into Green Room (tiles={}, rdp={}, pic={})",
                        media_u.borrow().remote_tiles.len(),
                        media_u.borrow().rdp_active,
                        video_pic_u.paintable().is_some()
                    ));
                }
                media_u.borrow_mut().remote_tiles.clear();
                media_u.borrow_mut().rdp_active = false;
                video_pic_u.set_paintable(None::<&gdk::Paintable>);
            }

            // =========================================================================
            // ROUND 12 UX REGRESSION TESTS (R12.1)
            // =========================================================================

            // R12.1: Stale UiMsg::ReturnToMainRoom arriving after Leave must NOT set webrtc_media_started or connected_since on Green Room
            {
                leave_btn_u.emit_clicked();
                tick().await;
                in_br_u.store(true, std::sync::atomic::Ordering::SeqCst);
                let _ = ui_tx_u.send(UiMsg::ReturnToMainRoom).await;
                tick().await;
                tick().await;
                let leaked_started = media_u.borrow().webrtc_media_started;
                let leaked_since = media_u.borrow().connected_since.is_some();
                if leaked_started || leaked_since {
                    failures.push(format!(
                        "R12.1: Stale ReturnToMainRoom after Leave corrupted Green Room (webrtc_media_started={leaked_started}, connected_since={leaked_since})"
                    ));
                }
                media_u.borrow_mut().webrtc_media_started = false;
                media_u.borrow_mut().connected_since = None;
                in_br_u.store(false, std::sync::atomic::Ordering::SeqCst);
            }

            // =========================================================================
            // ROUND 13 UX REGRESSION TESTS (R13.1)
            // =========================================================================

            // R13.1: Host/server LocalAudioMuted(true) before WebRtcMediaReady must NOT be reverted to live unmuted
            {
                stack_u.set_visible_child_name("meeting");
                {
                    let mut m = media_u.borrow_mut();
                    m.webrtc_mic = None;
                    m.prejoin_join_muted = false;
                    m.webrtc_mic_wanted_muted = false;
                }
                let _ = ui_tx_u
                    .send(UiMsg::Conference(ConferenceEvent::LocalAudioMuted(true)))
                    .await;
                tick().await;
                let (outbound_tx, _outbound_rx) = tokio::sync::mpsc::channel(8);
                let (_inbound_tx, inbound_rx) = tokio::sync::broadcast::channel(8);
                let (_speakers_tx, speakers_rx) = tokio::sync::broadcast::channel(8);
                let (cmd_tx, mut cmd_rx) = tokio::sync::mpsc::channel(16);
                let (_codec_tx, negotiated_video_codec) =
                    tokio::sync::watch::channel(conflux_media::VideoCodec::Vp8);
                let (_rids_tx, negotiated_simulcast_rids) =
                    tokio::sync::watch::channel(Vec::<String>::new());
                let bridge = conflux_core::ConferenceMediaBridge {
                    outbound_tx,
                    inbound_rx,
                    speakers_rx,
                    cmd_tx,
                    keyframe_requested: Arc::new(std::sync::atomic::AtomicBool::new(false)),
                    screen_keyframe_requested: Arc::new(std::sync::atomic::AtomicBool::new(false)),
                    quality: Arc::new(conflux_media::AdaptiveVideoQuality::new(
                        conflux_media::AdaptiveBitrateConfig::webrtc_camera(),
                    )),
                    sfu_subscribed_simulcast_mask: Arc::new(std::sync::atomic::AtomicU8::new(
                        conflux_media::SIMULCAST_MASK_ALL,
                    )),
                    negotiated_video_codec,
                    negotiated_simulcast_rids,
                    screen_audio_mode: conflux_core::ScreenAudioMode::DedicatedTrack,
                    e2ee: None,
                };
                let cur_ws_gen = webrtc_start_gen_u.load(std::sync::atomic::Ordering::SeqCst);
                let _ = ui_tx_u
                    .send(UiMsg::WebRtcMediaReady {
                        start_gen: cur_ws_gen,
                        bridge,
                    })
                    .await;
                tick().await;
                tick().await;
                let mut sent_unmute = false;
                while let Ok(cmd) = cmd_rx.try_recv() {
                    if matches!(cmd, conflux_core::WebRtcMediaCommand::SetMicMuted(false)) {
                        sent_unmute = true;
                    }
                }
                let (wanted_muted, mic_live_unmuted) = {
                    let m = media_u.borrow();
                    (
                        m.webrtc_mic_wanted_muted,
                        m.webrtc_mic.as_ref().is_some_and(|w| !w.is_muted()),
                    )
                };
                if !wanted_muted || mic_live_unmuted || sent_unmute {
                    failures.push(format!(
                        "R13.1: WebRtcMediaReady overrode prior host mute LocalAudioMuted(true) (wanted_muted={wanted_muted}, mic_live_unmuted={mic_live_unmuted}, sent_unmute={sent_unmute})"
                    ));
                }
                leave_btn_u.emit_clicked();
                tick().await;
            }

            // =========================================================================
            // ROUND 14 UX REGRESSION TESTS (R14.2)
            // =========================================================================

            // R14.2: ScreenShareStopped must stop BOTH screencast AND webrtc_screen_tx (no `||` short-circuit leak!)
            {
                stack_u.set_visible_child_name("meeting");
                let (out_tx, _out_rx) = tokio::sync::mpsc::channel(8);
                let vtx = conflux_media::WebRtcVideoSender::start_with_kind(
                    conflux_media::VideoSource::TestPattern,
                    out_tx,
                    conflux_media::webrtc::WebRtcMediaKind::ScreenVideo,
                    None,
                    None,
                    320,
                    240,
                    10,
                )
                .ok();
                let sc = conflux_media::ScreenCastSession::synthetic_for_test(1280, 720);
                if let (Some(vtx), Some(sc)) = (vtx, sc) {
                    {
                        let mut m = media_u.borrow_mut();
                        m.screencast = Some(sc);
                        m.webrtc_screen_tx = Some(vtx);
                    }
                    let _ = ui_tx_u
                        .send(UiMsg::Conference(ConferenceEvent::ScreenShareStopped {
                            presenter_id: String::new(),
                        }))
                        .await;
                    tick().await;
                    tick().await;
                    let m = media_u.borrow();
                    if m.screencast.is_some() || m.webrtc_screen_tx.is_some() {
                        failures.push(format!(
                            "R14.2: ScreenShareStopped leaked live screen encoder due to || short-circuit (screencast={}, webrtc_screen_tx={})",
                            m.screencast.is_some(),
                            m.webrtc_screen_tx.is_some()
                        ));
                    }
                    drop(m);
                    let mut m = media_u.borrow_mut();
                    m.screencast = None;
                    m.webrtc_screen_tx = None;
                } else {
                    failures.push(
                        "R14.2: failed to initialize test screencast + WebRtcVideoSender".into(),
                    );
                }
            }

            // =========================================================================
            // ROUND 15 UX REGRESSION TESTS (R15.3)
            // =========================================================================

            // R15.3: E2EE header badge must appear in Meeting, hide on Meeting -> InLobby, and reappear on InLobby -> Connected
            {
                stack_u.set_visible_child_name("meeting");
                tick().await;
                let (outbound_tx, _outbound_rx) = tokio::sync::mpsc::channel(8);
                let (_inbound_tx, inbound_rx) = tokio::sync::broadcast::channel(8);
                let (_speakers_tx, speakers_rx) = tokio::sync::broadcast::channel(8);
                let (cmd_tx, _cmd_rx) = tokio::sync::mpsc::channel(8);
                let (_codec_tx, negotiated_video_codec) =
                    tokio::sync::watch::channel(conflux_media::VideoCodec::Vp8);
                let (_rids_tx, negotiated_simulcast_rids) =
                    tokio::sync::watch::channel(Vec::<String>::new());
                let cryptor = conflux_media::e2ee::FrameCryptor::from_passphrase(
                    "r15-secret",
                    b"conflux-test-salt",
                );
                let bridge = conflux_core::ConferenceMediaBridge {
                    outbound_tx,
                    inbound_rx,
                    speakers_rx,
                    cmd_tx,
                    keyframe_requested: Arc::new(std::sync::atomic::AtomicBool::new(false)),
                    screen_keyframe_requested: Arc::new(std::sync::atomic::AtomicBool::new(false)),
                    quality: Arc::new(conflux_media::AdaptiveVideoQuality::new(
                        conflux_media::AdaptiveBitrateConfig::webrtc_camera(),
                    )),
                    sfu_subscribed_simulcast_mask: Arc::new(std::sync::atomic::AtomicU8::new(
                        conflux_media::SIMULCAST_MASK_ALL,
                    )),
                    negotiated_video_codec,
                    negotiated_simulcast_rids,
                    screen_audio_mode: conflux_core::ScreenAudioMode::DedicatedTrack,
                    e2ee: Some(cryptor),
                };
                let cur_ws_gen = webrtc_start_gen_u.load(std::sync::atomic::Ordering::SeqCst);
                let _ = ui_tx_u
                    .send(UiMsg::WebRtcMediaReady {
                        start_gen: cur_ws_gen,
                        bridge,
                    })
                    .await;
                tick().await;
                if !e2ee_badge_u.is_visible() {
                    failures.push(
                        "R15.3a: WebRtcMediaReady on Meeting screen did not show E2EE badge".into(),
                    );
                }
                let _ = ui_tx_u
                    .send(UiMsg::Conference(ConferenceEvent::StateChanged(
                        ConferenceState::InLobby,
                    )))
                    .await;
                tick().await;
                if e2ee_badge_u.is_visible() {
                    failures.push(
                        "R15.3b: E2EE badge leaked onto Lobby screen after Meeting -> InLobby"
                            .into(),
                    );
                }
                let _ = ui_tx_u
                    .send(UiMsg::Conference(ConferenceEvent::StateChanged(
                        ConferenceState::Connected,
                    )))
                    .await;
                tick().await;
                // Re-deliver fresh E2EE media bridge after Lobby re-admission (R19.1 tears down media in Lobby)
                let (outbound_tx2, _outbound_rx2) = tokio::sync::mpsc::channel(8);
                let (_inbound_tx2, inbound_rx2) = tokio::sync::broadcast::channel(8);
                let (_speakers_tx2, speakers_rx2) = tokio::sync::broadcast::channel(8);
                let (cmd_tx2, _cmd_rx2) = tokio::sync::mpsc::channel(8);
                let (_codec_tx2, negotiated_video_codec2) =
                    tokio::sync::watch::channel(conflux_media::VideoCodec::Vp8);
                let (_rids_tx2, negotiated_simulcast_rids2) =
                    tokio::sync::watch::channel(Vec::<String>::new());
                let bridge2 = conflux_core::ConferenceMediaBridge {
                    outbound_tx: outbound_tx2,
                    inbound_rx: inbound_rx2,
                    speakers_rx: speakers_rx2,
                    cmd_tx: cmd_tx2,
                    keyframe_requested: Arc::new(std::sync::atomic::AtomicBool::new(false)),
                    screen_keyframe_requested: Arc::new(std::sync::atomic::AtomicBool::new(false)),
                    quality: Arc::new(conflux_media::AdaptiveVideoQuality::new(
                        conflux_media::AdaptiveBitrateConfig::webrtc_camera(),
                    )),
                    sfu_subscribed_simulcast_mask: Arc::new(std::sync::atomic::AtomicU8::new(
                        conflux_media::SIMULCAST_MASK_ALL,
                    )),
                    negotiated_video_codec: negotiated_video_codec2,
                    negotiated_simulcast_rids: negotiated_simulcast_rids2,
                    screen_audio_mode: conflux_core::ScreenAudioMode::DedicatedTrack,
                    e2ee: Some(conflux_media::e2ee::FrameCryptor::from_passphrase(
                        "r15-secret",
                        b"conflux-test-salt",
                    )),
                };
                let cur_ws_gen2 = webrtc_start_gen_u.load(std::sync::atomic::Ordering::SeqCst);
                let _ = ui_tx_u
                    .send(UiMsg::WebRtcMediaReady {
                        start_gen: cur_ws_gen2,
                        bridge: bridge2,
                    })
                    .await;
                tick().await;
                if !e2ee_badge_u.is_visible() {
                    failures.push(
                        "R15.3c: E2EE badge permanently disappeared after Meeting -> InLobby -> Connected"
                            .into(),
                    );
                }
                leave_btn_u.emit_clicked();
                tick().await;
            }

            // =========================================================================
            // ROUND 16 UX REGRESSION TESTS (R16.3, R16.4)
            // =========================================================================

            // R16.3: Server-initiated exit (cleanup_session_on_exit) must stop settings_test_video & restore default_layout
            {
                stack_u.set_visible_child_name("meeting");
                {
                    let mut m = media_u.borrow_mut();
                    m.settings.default_layout = "speaker".to_string();
                    m.layout_mode = LayoutMode::Focus;
                }
                test_vid_btn_u.emit_clicked();
                tick().await;
                let _ = ui_tx_u
                    .send(UiMsg::Conference(ConferenceEvent::StateChanged(
                        ConferenceState::Failed("Removed by server".into()),
                    )))
                    .await;
                tick().await;
                tick().await;
                let (test_vid_still_on, layout_now) = {
                    let m = media_u.borrow();
                    (m.settings_test_video.is_some(), m.layout_mode)
                };
                if test_vid_still_on
                    || test_vid_prev_u.is_visible()
                    || test_vid_btn_u.label().as_deref() != Some(tr("settings.test_video").as_str())
                {
                    failures.push(format!(
                        "R16.3a: cleanup_session_on_exit leaked settings_test_video / stale Test Video UI (active={test_vid_still_on}, vis={}, lbl={:?})",
                        test_vid_prev_u.is_visible(),
                        test_vid_btn_u.label()
                    ));
                }
                if layout_now != LayoutMode::Speaker {
                    failures.push(format!(
                        "R16.3b: cleanup_session_on_exit did not restore default_layout=speaker (got {layout_now:?})"
                    ));
                }
                // Clean up in case RED test leaked it
                media_u.borrow_mut().settings_test_video = None;
                test_vid_prev_u.set_visible(false);
                test_vid_btn_u.set_label(&tr("settings.test_video"));
            }

            // R16.4: 1s E2EE key-mismatch timer must NOT leak e2ee_badge onto Lobby or burn toast before entering Meeting
            {
                stack_u.set_visible_child_name("lobby");
                tick().await;
                let cryptor = conflux_media::e2ee::FrameCryptor::from_passphrase(
                    "r16-wrong-passphrase",
                    b"conflux-test-salt",
                );
                for _ in 0..12 {
                    let _ = cryptor.decrypt_frame(
                        conflux_media::e2ee::E2eeMediaCodec::Opus,
                        &[
                            0x01, 0x02, 0x03, 0x04, 0x05, 0x06, 0x07, 0x08, 0x09, 0x0a, 0x0b, 0x0c,
                        ],
                    );
                }
                {
                    let mut m = media_u.borrow_mut();
                    m.webrtc_e2ee = Some(cryptor);
                    m.e2ee_mismatch_warned = false;
                }
                glib::timeout_future(std::time::Duration::from_millis(1200)).await;
                let lobby_badge_vis = e2ee_badge_u.is_visible();
                let lobby_warned = media_u.borrow().e2ee_mismatch_warned;
                if lobby_badge_vis || lobby_warned {
                    failures.push(format!(
                        "R16.4a: 1s E2EE mismatch timer leaked onto Lobby (badge_vis={lobby_badge_vis}, warned={lobby_warned})"
                    ));
                }
                // Now enter Meeting -> mismatch badge & warned flag must fire within next 1s tick
                stack_u.set_visible_child_name("meeting");
                glib::timeout_future(std::time::Duration::from_millis(1200)).await;
                if !e2ee_badge_u.is_visible() || !media_u.borrow().e2ee_mismatch_warned {
                    failures.push(format!(
                        "R16.4b: E2EE mismatch warning failed to fire after entering Meeting (badge_vis={}, warned={})",
                        e2ee_badge_u.is_visible(),
                        media_u.borrow().e2ee_mismatch_warned
                    ));
                }
                leave_btn_u.emit_clicked();
                tick().await;
            }

            // R17.4: Late ConferenceState::Connecting after JoinError must NOT overwrite "Error" pill on Join screen,
            // and ConferenceState::Left on Join screen while stuck on "Connecting…" must reset header pill to "Ready".
            {
                stack_u.set_visible_child_name("join");
                tick().await;
                let _ = ui_tx_u
                    .send(UiMsg::JoinError("Invalid passcode".into()))
                    .await;
                tick().await;
                let _ = ui_tx_u
                    .send(UiMsg::Conference(ConferenceEvent::StateChanged(
                        ConferenceState::Connecting,
                    )))
                    .await;
                tick().await;
                let pill_after_late_connecting = status_badge_u.text().to_string();
                if pill_after_late_connecting == "Connecting…" {
                    failures.push(format!(
                        "R17.4a: stale ConferenceState::Connecting overwrote Error pill on Join screen (pill={pill_after_late_connecting:?})"
                    ));
                }

                // Now simulate pill stuck on Connecting… when ConferenceState::Left arrives on Join screen
                status_badge_u.set_text("Connecting…");
                let _ = ui_tx_u
                    .send(UiMsg::Conference(ConferenceEvent::StateChanged(
                        ConferenceState::Left,
                    )))
                    .await;
                tick().await;
                let pill_after_left = status_badge_u.text().to_string();
                if pill_after_left == "Connecting…" {
                    failures.push(format!(
                        "R17.4b: ConferenceState::Left on Join screen left header pill stuck on Connecting… (pill={pill_after_left:?})"
                    ));
                }
            }

            // R18.1: Push-to-Talk green speaking highlight (`dock-btn-speaking`) must NOT be stripped by the 200ms VAD timer while PTT is held
            {
                stack_u.set_visible_child_name("meeting");
                tick().await;
                media_u.borrow_mut().ptt_active = true;
                set_dock_btn_state(
                    &mic_btn_u,
                    "audio-input-microphone-symbolic",
                    "Mic (PTT)",
                    DockStyle::Speaking,
                );
                glib::timeout_future(std::time::Duration::from_millis(280)).await;
                if !mic_btn_u.has_css_class("dock-btn-speaking") {
                    failures.push(
                        "R18.1: 200ms VAD timer stripped dock-btn-speaking while Push-to-Talk was held"
                            .to_string(),
                    );
                }
                media_u.borrow_mut().ptt_active = false;
                set_dock_btn_state(
                    &mic_btn_u,
                    "microphone-disabled-symbolic",
                    "Muted",
                    DockStyle::Danger,
                );
            }

            // R18.2: SfB MeetingState::Resolving/Joining must NOT clobber Error pill on Join screen,
            // and MeetingState::Left on Join screen must reset "Joining..." pill back to "Ready".
            {
                stack_u.set_visible_child_name("join");
                tick().await;
                let _ = ui_tx_u
                    .send(UiMsg::JoinError("Invalid SfB URL".into()))
                    .await;
                tick().await;
                let _ = ui_tx_u
                    .send(UiMsg::Meeting(MeetingEvent::StateChanged(
                        MeetingState::Resolving,
                    )))
                    .await;
                let _ = ui_tx_u
                    .send(UiMsg::Meeting(MeetingEvent::StateChanged(
                        MeetingState::Joining,
                    )))
                    .await;
                tick().await;
                let sfb_pill = status_badge_u.text().to_string();
                if sfb_pill == "Resolving..." || sfb_pill == "Joining..." {
                    failures.push(format!(
                        "R18.2a: stale SfB MeetingState::Resolving/Joining overwrote Error pill on Join screen (pill={sfb_pill:?})"
                    ));
                }

                status_badge_u.set_text("Joining...");
                let _ = ui_tx_u
                    .send(UiMsg::Meeting(MeetingEvent::StateChanged(
                        MeetingState::Left,
                    )))
                    .await;
                tick().await;
                let sfb_pill_left = status_badge_u.text().to_string();
                if sfb_pill_left == "Joining..." {
                    failures.push(format!(
                        "R18.2b: SfB MeetingState::Left on Join screen left header pill stuck on Joining... (pill={sfb_pill_left:?})"
                    ));
                }
            }

            // R18.4: WebRtcMediaFailed and WebRtcMediaReady arriving while on Lobby must NOT clobber "In Lobby"
            // or start live mic/camera in the waiting room.
            {
                let _ = ui_tx_u
                    .send(UiMsg::Conference(ConferenceEvent::StateChanged(
                        ConferenceState::InLobby,
                    )))
                    .await;
                tick().await;
                let cur_ws_gen = webrtc_start_gen_u.load(std::sync::atomic::Ordering::SeqCst);
                let _ = ui_tx_u
                    .send(UiMsg::WebRtcMediaFailed {
                        start_gen: cur_ws_gen,
                    })
                    .await;
                tick().await;
                let lobby_pill = status_badge_u.text().to_string();
                if lobby_pill != "In Lobby" {
                    failures.push(format!(
                        "R18.4a: WebRtcMediaFailed while in Lobby clobbered In Lobby pill (pill={lobby_pill:?})"
                    ));
                }

                let (outbound_tx, _outbound_rx) = tokio::sync::mpsc::channel(4);
                let (_inbound_tx, inbound_rx) = tokio::sync::broadcast::channel(4);
                let (_speakers_tx, speakers_rx) = tokio::sync::broadcast::channel(4);
                let (cmd_tx, mut cmd_rx) = tokio::sync::mpsc::channel(8);
                let (_codec_tx, negotiated_video_codec) =
                    tokio::sync::watch::channel(conflux_media::VideoCodec::Vp8);
                let (_sim_tx, negotiated_simulcast_rids) =
                    tokio::sync::watch::channel(Vec::<String>::new());
                let bridge = conflux_core::ConferenceMediaBridge {
                    outbound_tx,
                    inbound_rx,
                    speakers_rx,
                    cmd_tx,
                    keyframe_requested: Arc::new(std::sync::atomic::AtomicBool::new(false)),
                    screen_keyframe_requested: Arc::new(std::sync::atomic::AtomicBool::new(false)),
                    quality: Arc::new(conflux_media::AdaptiveVideoQuality::new(
                        conflux_media::AdaptiveBitrateConfig::webrtc_camera(),
                    )),
                    sfu_subscribed_simulcast_mask: Arc::new(std::sync::atomic::AtomicU8::new(
                        conflux_media::SIMULCAST_MASK_ALL,
                    )),
                    negotiated_video_codec,
                    negotiated_simulcast_rids,
                    screen_audio_mode: conflux_core::ScreenAudioMode::DedicatedTrack,
                    e2ee: None,
                };
                let cur_ws_gen = webrtc_start_gen_u.load(std::sync::atomic::Ordering::SeqCst);
                let _ = ui_tx_u
                    .send(UiMsg::WebRtcMediaReady {
                        start_gen: cur_ws_gen,
                        bridge,
                    })
                    .await;
                tick().await;
                tick().await;
                let started_in_lobby = media_u.borrow().webrtc_cmd_tx.is_some();
                let mut sent_close = false;
                while let Ok(cmd) = cmd_rx.try_recv() {
                    if matches!(cmd, conflux_core::WebRtcMediaCommand::Close) {
                        sent_close = true;
                    }
                }
                if started_in_lobby || !sent_close {
                    failures.push(format!(
                        "R18.4b: WebRtcMediaReady while in Lobby started live media instead of closing/deferring (started={started_in_lobby}, closed={sent_close})"
                    ));
                }
                leave_btn_u.emit_clicked();
                tick().await;
            }

            // R19.1: Entering Lobby after live WebRTC media is active (e.g. CMS Connected -> InLobby or
            // host moving participant back to lobby) must tear down live mic/camera/media, release
            // call inhibition, and re-arm webrtc_media_pending so re-admission restarts media cleanly.
            {
                let _ = ui_tx_u
                    .send(UiMsg::Conference(ConferenceEvent::StateChanged(
                        ConferenceState::Connected,
                    )))
                    .await;
                tick().await;
                media_u.borrow_mut().prejoin_join_muted = false;
                let (outbound_tx, _outbound_rx) = tokio::sync::mpsc::channel(4);
                let (_inbound_tx, inbound_rx) = tokio::sync::broadcast::channel(4);
                let (_speakers_tx, speakers_rx) = tokio::sync::broadcast::channel(4);
                let (cmd_tx, mut cmd_rx) = tokio::sync::mpsc::channel(8);
                let (_codec_tx, negotiated_video_codec) =
                    tokio::sync::watch::channel(conflux_media::VideoCodec::Vp8);
                let (_sim_tx, negotiated_simulcast_rids) =
                    tokio::sync::watch::channel(Vec::<String>::new());
                let bridge = conflux_core::ConferenceMediaBridge {
                    outbound_tx,
                    inbound_rx,
                    speakers_rx,
                    cmd_tx,
                    keyframe_requested: Arc::new(std::sync::atomic::AtomicBool::new(false)),
                    screen_keyframe_requested: Arc::new(std::sync::atomic::AtomicBool::new(false)),
                    quality: Arc::new(conflux_media::AdaptiveVideoQuality::new(
                        conflux_media::AdaptiveBitrateConfig::webrtc_camera(),
                    )),
                    sfu_subscribed_simulcast_mask: Arc::new(std::sync::atomic::AtomicU8::new(
                        conflux_media::SIMULCAST_MASK_ALL,
                    )),
                    negotiated_video_codec,
                    negotiated_simulcast_rids,
                    screen_audio_mode: conflux_core::ScreenAudioMode::DedicatedTrack,
                    e2ee: None,
                };
                let cur_ws_gen = webrtc_start_gen_u.load(std::sync::atomic::Ordering::SeqCst);
                let _ = ui_tx_u
                    .send(UiMsg::WebRtcMediaReady {
                        start_gen: cur_ws_gen,
                        bridge,
                    })
                    .await;
                tick().await;
                tick().await;

                // Now transition to InLobby while media is live
                let _ = ui_tx_u
                    .send(UiMsg::Conference(ConferenceEvent::StateChanged(
                        ConferenceState::InLobby,
                    )))
                    .await;
                tick().await;
                tick().await;
                let mut sent_close = false;
                while let Ok(cmd) = cmd_rx.try_recv() {
                    if matches!(cmd, conflux_core::WebRtcMediaCommand::Close) {
                        sent_close = true;
                    }
                }
                let (mic_still_on, cmd_still_on, inhibit_still_on, started_now, pending_now) = {
                    let m = media_u.borrow();
                    (
                        m.webrtc_mic.is_some(),
                        m.webrtc_cmd_tx.is_some(),
                        m.inhibit_active,
                        m.webrtc_media_started,
                        m.webrtc_media_pending,
                    )
                };
                if mic_still_on
                    || cmd_still_on
                    || !sent_close
                    || inhibit_still_on
                    || started_now
                    || !pending_now
                {
                    failures.push(format!(
                        "R19.1: ConferenceState::InLobby left live media/inhibit active in waiting room (mic={mic_still_on}, cmd={cmd_still_on}, closed={sent_close}, inhibit={inhibit_still_on}, started={started_now}, pending={pending_now})"
                    ));
                }
                leave_btn_u.emit_clicked();
                tick().await;
            }

            // R19.2a: Trailing SfB MeetingEvent::Error arriving on Join screen must NOT overwrite Ready pill with "Reconnecting…"
            {
                stack_u.set_visible_child_name("join");
                tick().await;
                let _ = ui_tx_u
                    .send(UiMsg::Meeting(MeetingEvent::Error(
                        "UCWA poll failed".into(),
                    )))
                    .await;
                tick().await;
                let pill_now = status_badge_u.text().to_string();
                let reconn_now = media_u.borrow().is_reconnecting;
                if pill_now == "Reconnecting…" || reconn_now {
                    failures.push(format!(
                        "R19.2a: trailing SfB MeetingEvent::Error clobbered Join screen (pill={pill_now:?}, is_reconnecting={reconn_now})"
                    ));
                }
            }

            // R20.1: Meeting -> InLobby -> Connected must clear coupled participant/popout/raise-hand widgets
            // (no duplicate/ghost participant rows) and SrtpAudioReady/SrtpVideoReady must be ignored on Lobby.
            {
                let _ = ui_tx_u
                    .send(UiMsg::Conference(ConferenceEvent::StateChanged(
                        ConferenceState::Connected,
                    )))
                    .await;
                tick().await;
                let alice = conflux_core::ConferenceParticipant {
                    id: "alice-r20".into(),
                    display_name: "Alice R20".into(),
                    role: conflux_core::ConferenceRole::Attendee,
                    audio_muted: false,
                    video_active: false,
                    screen_sharing: false,
                    hand_raised: false,
                    in_lobby: false,
                    reaction_emoji: None,
                };
                let _ = ui_tx_u
                    .send(UiMsg::Conference(ConferenceEvent::ParticipantJoined(
                        alice.clone(),
                    )))
                    .await;
                tick().await;
                popout_chk_u.set_active(true);
                *raised_state_u.borrow_mut() = true;
                set_dock_btn_state(
                    &raise_hand_u,
                    "conflux-hand-symbolic",
                    "Lower Hand",
                    DockStyle::Active,
                );
                // Force live media flag so InLobby triggers teardown_media
                media_u.borrow_mut().webrtc_media_started = true;
                let _ = ui_tx_u
                    .send(UiMsg::Conference(ConferenceEvent::StateChanged(
                        ConferenceState::InLobby,
                    )))
                    .await;
                tick().await;
                tick().await;
                let mut rows_in_lobby = 0usize;
                let mut c = participants_list_u.first_child();
                while let Some(child) = c {
                    rows_in_lobby += 1;
                    c = child.next_sibling();
                }
                if rows_in_lobby != 0 || popout_chk_u.is_active() || *raised_state_u.borrow() {
                    failures.push(format!(
                        "R20.1a: ConferenceState::InLobby left stale widgets after teardown (rows={rows_in_lobby}, popout={}, raised={})",
                        popout_chk_u.is_active(),
                        *raised_state_u.borrow()
                    ));
                }
                // Re-admit and verify join + leave leaves 0 ghost rows
                let _ = ui_tx_u
                    .send(UiMsg::Conference(ConferenceEvent::StateChanged(
                        ConferenceState::Connected,
                    )))
                    .await;
                let _ = ui_tx_u
                    .send(UiMsg::Conference(ConferenceEvent::ParticipantJoined(alice)))
                    .await;
                tick().await;
                let _ = ui_tx_u
                    .send(UiMsg::Conference(ConferenceEvent::ParticipantLeft {
                        id: "alice-r20".into(),
                    }))
                    .await;
                tick().await;
                let mut ghost_rows = 0usize;
                let mut c = participants_list_u.first_child();
                while let Some(child) = c {
                    ghost_rows += 1;
                    c = child.next_sibling();
                }
                if ghost_rows != 0 {
                    failures.push(format!(
                        "R20.1b: Meeting -> InLobby -> Connected left {ghost_rows} ghost participant row(s) after ParticipantLeft"
                    ));
                }

                // While on Lobby, SrtpAudioReady / SrtpVideoReady must be ignored
                let _ = ui_tx_u
                    .send(UiMsg::Conference(ConferenceEvent::StateChanged(
                        ConferenceState::InLobby,
                    )))
                    .await;
                tick().await;
                let _ = ui_tx_u
                    .send(UiMsg::SrtpAudioReady {
                        local_rx_port: 54321,
                        remote_tx_port: 54322,
                        remote_key: [0u8; 30],
                    })
                    .await;
                let _ = ui_tx_u
                    .send(UiMsg::SrtpVideoReady {
                        local_rx_port: 54323,
                        remote_tx_port: 54324,
                        remote_key: [0u8; 30],
                        payload_type: 121,
                        video_quality: None,
                    })
                    .await;
                tick().await;
                let (ep_set, vport_set) = {
                    let m = media_u.borrow();
                    (m.audio_endpoint.is_some(), m.video_tx_port.is_some())
                };
                if ep_set || vport_set {
                    failures.push(format!(
                        "R20.1c: SrtpAudioReady/SrtpVideoReady activated SRTP media while on Lobby (audio_ep={ep_set}, video_port={vport_set})"
                    ));
                }
                leave_btn_u.emit_clicked();
                tick().await;
            }

            // R20.2: Stale queued WebRtcMediaReady / WebRtcMediaFailed from an older webrtc_start_gen
            // must be rejected even while staying on "meeting" (e.g. after SwitchToBreakoutRoom teardown).
            {
                let _ = ui_tx_u
                    .send(UiMsg::Conference(ConferenceEvent::StateChanged(
                        ConferenceState::Connected,
                    )))
                    .await;
                tick().await;
                let old_ws_gen = webrtc_start_gen_u.load(std::sync::atomic::Ordering::SeqCst);
                let _ = ui_tx_u
                    .send(UiMsg::SwitchToBreakoutRoom {
                        room_name: "Breakout R20".into(),
                        join_url: "http://127.0.0.1:9/b/br-r20".into(),
                    })
                    .await;
                tick().await;
                // Deliver a stale WebRtcMediaReady from old_ws_gen -> must be closed without setting webrtc_media_started
                let (outbound_tx, _outbound_rx) = tokio::sync::mpsc::channel(4);
                let (_inbound_tx, inbound_rx) = tokio::sync::broadcast::channel(4);
                let (_speakers_tx, speakers_rx) = tokio::sync::broadcast::channel(4);
                let (cmd_tx, mut cmd_rx) = tokio::sync::mpsc::channel(8);
                let (_codec_tx, negotiated_video_codec) =
                    tokio::sync::watch::channel(conflux_media::VideoCodec::Vp8);
                let (_sim_tx, negotiated_simulcast_rids) =
                    tokio::sync::watch::channel(Vec::<String>::new());
                let stale_bridge = conflux_core::ConferenceMediaBridge {
                    outbound_tx,
                    inbound_rx,
                    speakers_rx,
                    cmd_tx,
                    keyframe_requested: Arc::new(std::sync::atomic::AtomicBool::new(false)),
                    screen_keyframe_requested: Arc::new(std::sync::atomic::AtomicBool::new(false)),
                    quality: Arc::new(conflux_media::AdaptiveVideoQuality::new(
                        conflux_media::AdaptiveBitrateConfig::webrtc_camera(),
                    )),
                    sfu_subscribed_simulcast_mask: Arc::new(std::sync::atomic::AtomicU8::new(
                        conflux_media::SIMULCAST_MASK_ALL,
                    )),
                    negotiated_video_codec,
                    negotiated_simulcast_rids,
                    screen_audio_mode: conflux_core::ScreenAudioMode::DedicatedTrack,
                    e2ee: None,
                };
                let _ = ui_tx_u
                    .send(UiMsg::WebRtcMediaReady {
                        start_gen: old_ws_gen,
                        bridge: stale_bridge,
                    })
                    .await;
                // Deliver a stale WebRtcMediaFailed from old_ws_gen -> must NOT clobber active breakout with "Media error"
                let _ = ui_tx_u
                    .send(UiMsg::WebRtcMediaFailed {
                        start_gen: old_ws_gen,
                    })
                    .await;
                tick().await;
                let mut closed_stale = false;
                while let Ok(cmd) = cmd_rx.try_recv() {
                    if matches!(cmd, conflux_core::WebRtcMediaCommand::Close) {
                        closed_stale = true;
                    }
                }
                let pill_after_stale_fail = status_badge_u.text().to_string();
                let (since_after_stale_fail, cmd_tx_installed) = {
                    let m = media_u.borrow();
                    (m.connected_since.is_some(), m.webrtc_cmd_tx.is_some())
                };
                if !closed_stale
                    || cmd_tx_installed
                    || pill_after_stale_fail == "Media error"
                    || !since_after_stale_fail
                {
                    failures.push(format!(
                        "R20.2: stale WebRtcMediaReady/Failed clobbered active meeting/breakout (closed={closed_stale}, cmd_tx={cmd_tx_installed}, pill={pill_after_stale_fail:?}, connected_since={since_after_stale_fail})"
                    ));
                }
                leave_btn_u.emit_clicked();
                tick().await;
            }

            // R20.4: Auto-hidden floating call dock (`controls_wrap`) must reappear when entering a new meeting
            {
                let _ = ui_tx_u
                    .send(UiMsg::Conference(ConferenceEvent::StateChanged(
                        ConferenceState::Connected,
                    )))
                    .await;
                tick().await;
                // Simulate 4s pointer-inactivity auto-hide in Meeting #1
                controls_wrap_u.set_visible(false);
                // Exit Meeting #1 cleanly (server-ended or Ctrl+Shift+Q)
                let _ = ui_tx_u
                    .send(UiMsg::Conference(ConferenceEvent::StateChanged(
                        ConferenceState::Left,
                    )))
                    .await;
                tick().await;
                // Enter Meeting #2 -> bottom control dock MUST be visible again!
                let _ = ui_tx_u
                    .send(UiMsg::Conference(ConferenceEvent::StateChanged(
                        ConferenceState::Connected,
                    )))
                    .await;
                tick().await;
                if !controls_wrap_u.is_visible() {
                    failures.push(
                        "R20.4: auto-hidden controls_wrap remained invisible when entering Meeting #2"
                            .to_string(),
                    );
                }
                controls_wrap_u.set_visible(true);
                leave_btn_u.emit_clicked();
                tick().await;
            }

            // R21.1: PresentationUpdated arriving while on Lobby must NOT populate active_slide or show wb_draw_bar
            {
                let wb_caps = conflux_core::Capabilities {
                    whiteboard_draw: true,
                    ..Default::default()
                };
                let _ = ui_tx_u.send(UiMsg::CapabilitiesUpdated(wb_caps)).await;
                let _ = ui_tx_u
                    .send(UiMsg::Conference(ConferenceEvent::StateChanged(
                        ConferenceState::InLobby,
                    )))
                    .await;
                tick().await;
                let slide = conflux_core::PresentationSlide {
                    presentation_id: "pres-r21".into(),
                    page_id: "page-r21".into(),
                    page_num: 1,
                    total_pages: 1,
                    presentation_name: "Deck R21".into(),
                    image_url: None,
                    image_bytes: None,
                    width: 640.0,
                    height: 480.0,
                    annotations: Vec::new(),
                };
                let _ = ui_tx_u
                    .send(UiMsg::Conference(ConferenceEvent::PresentationUpdated(
                        slide,
                    )))
                    .await;
                tick().await;
                tick().await;
                let _ = ui_tx_u
                    .send(UiMsg::Conference(ConferenceEvent::StateChanged(
                        ConferenceState::Connected,
                    )))
                    .await;
                tick().await;
                if wb_draw_bar_u.is_visible() || active_slide_u.borrow().is_some() {
                    failures.push(format!(
                        "R21.1: PresentationUpdated in Lobby leaked wb_draw_bar / active_slide over blank stage (wb_vis={}, slide_some={})",
                        wb_draw_bar_u.is_visible(),
                        active_slide_u.borrow().is_some()
                    ));
                }
                leave_btn_u.emit_clicked();
                tick().await;
            }

            // R21.2: SessionScoped messages already queued in ui_tx from a previous session_gen must be
            // dropped after Leave (must NOT yank user back to "meeting" or append ghost participants).
            {
                let stale_gen = session_gen_u.load(std::sync::atomic::Ordering::SeqCst);
                let _ = ui_tx_u
                    .send(UiMsg::SessionScoped {
                        session_gen: stale_gen,
                        msg: Box::new(UiMsg::Conference(ConferenceEvent::StateChanged(
                            ConferenceState::Connected,
                        ))),
                    })
                    .await;
                let _ = ui_tx_u
                    .send(UiMsg::SessionScoped {
                        session_gen: stale_gen,
                        msg: Box::new(UiMsg::Conference(ConferenceEvent::ParticipantJoined(
                            conflux_core::ConferenceParticipant {
                                id: "ghost-r21".into(),
                                display_name: "Ghost R21".into(),
                                role: conflux_core::ConferenceRole::Attendee,
                                audio_muted: false,
                                video_active: false,
                                screen_sharing: false,
                                hand_raised: false,
                                in_lobby: false,
                                reaction_emoji: None,
                            },
                        ))),
                    })
                    .await;
                // User clicks Leave BEFORE those queued events are drained (bumping session_gen)
                leave_btn_u.emit_clicked();
                tick().await;
                tick().await;
                let cur_page = stack_u.visible_child_name().map(|s| s.to_string());
                let inhibit_leaked = media_u.borrow().inhibit_active;
                let ghost_present = participants_list_u.first_child().is_some();
                if cur_page.as_deref() != Some("join") || inhibit_leaked || ghost_present {
                    failures.push(format!(
                        "R21.2: stale queued SessionScoped events after Leave corrupted Join screen (page={cur_page:?}, inhibit={inhibit_leaked}, ghost={ghost_present})"
                    ));
                }
                leave_btn_u.emit_clicked();
                tick().await;
            }

            // R21.4: Spending >= 4s on Join screen (with controls_wrap already visible=true) and then
            // entering Meeting must reset the dock inactivity timer so controls_wrap stays visible past 1.2s.
            {
                stack_u.set_visible_child_name("join");
                controls_wrap_u.set_visible(true);
                glib::timeout_future(std::time::Duration::from_millis(4150)).await;
                let _ = ui_tx_u
                    .send(UiMsg::Conference(ConferenceEvent::StateChanged(
                        ConferenceState::Connected,
                    )))
                    .await;
                tick().await;
                glib::timeout_future(std::time::Duration::from_millis(1250)).await;
                if !controls_wrap_u.is_visible() {
                    failures.push(
                        "R21.4: controls_wrap vanished within <=1.2s of entering Meeting after >=4s on Join screen"
                            .to_string(),
                    );
                }
                controls_wrap_u.set_visible(true);
                leave_btn_u.emit_clicked();
                tick().await;
            }

            // R22.1: cleanup_session_on_exit (server-initiated Failed/Denied/Left) must bump session_gen
            // so trailing SessionScoped Connected/ParticipantJoined events queued behind it are dropped.
            {
                let _ = ui_tx_u
                    .send(UiMsg::Conference(ConferenceEvent::StateChanged(
                        ConferenceState::Connected,
                    )))
                    .await;
                tick().await;
                let cur_gen = session_gen_u.load(std::sync::atomic::Ordering::SeqCst);
                let _ = ui_tx_u
                    .send(UiMsg::SessionScoped {
                        session_gen: cur_gen,
                        msg: Box::new(UiMsg::Conference(ConferenceEvent::StateChanged(
                            ConferenceState::Failed("Kicked by host".into()),
                        ))),
                    })
                    .await;
                let _ = ui_tx_u
                    .send(UiMsg::SessionScoped {
                        session_gen: cur_gen,
                        msg: Box::new(UiMsg::Conference(ConferenceEvent::StateChanged(
                            ConferenceState::Connected,
                        ))),
                    })
                    .await;
                let _ = ui_tx_u
                    .send(UiMsg::SessionScoped {
                        session_gen: cur_gen,
                        msg: Box::new(UiMsg::Conference(ConferenceEvent::ParticipantJoined(
                            conflux_core::ConferenceParticipant {
                                id: "ghost-r22".into(),
                                display_name: "Ghost R22".into(),
                                role: conflux_core::ConferenceRole::Attendee,
                                audio_muted: false,
                                video_active: false,
                                screen_sharing: false,
                                hand_raised: false,
                                in_lobby: false,
                                reaction_emoji: None,
                            },
                        ))),
                    })
                    .await;
                tick().await;
                tick().await;
                let cur_page = stack_u.visible_child_name().map(|s| s.to_string());
                let (inhibit_leaked, roster_nonempty) = {
                    let m = media_u.borrow();
                    (m.inhibit_active, !m.roster_participants.is_empty())
                };
                if cur_page.as_deref() != Some("join") || inhibit_leaked || roster_nonempty {
                    failures.push(format!(
                        "R22.1: server-initiated Failed did not bump session_gen, allowing trailing queued events to yank back to meeting (page={cur_page:?}, inhibit={inhibit_leaked}, roster={roster_nonempty})"
                    ));
                }
                leave_btn_u.emit_clicked();
                tick().await;
            }

            // R22.2: Unscoped async callbacks (ChatSendFailed, RaiseHandFailed, RdpScreenStopped)
            // arriving after Leave (on Join screen) must NOT leak chat text, flip Raise Hand, or clobber status tooltip.
            {
                stack_u.set_visible_child_name("join");
                tick().await;
                let _ = ui_tx_u
                    .send(UiMsg::ChatSendFailed {
                        text: "meeting-1 secret".into(),
                        error: "closed".into(),
                    })
                    .await;
                let _ = ui_tx_u
                    .send(UiMsg::RaiseHandFailed {
                        reverted_to: true,
                        error: "closed".into(),
                    })
                    .await;
                let _ = ui_tx_u.send(UiMsg::RdpScreenStopped).await;
                tick().await;
                let leaked_chat = chat_buf_u
                    .text(&chat_buf_u.start_iter(), &chat_buf_u.end_iter(), false)
                    .to_string();
                let leaked_raise = *raised_state_u.borrow();
                let leaked_tip = status_pill_u
                    .tooltip_text()
                    .map(|s| s.to_string())
                    .unwrap_or_default();
                if !leaked_chat.is_empty() || leaked_raise || leaked_tip == "Connected to meeting" {
                    failures.push(format!(
                        "R22.2: post-Leave ChatSendFailed/RaiseHandFailed/RdpScreenStopped leaked onto Join (chat={leaked_chat:?}, raised={leaked_raise}, tip={leaked_tip:?})"
                    ));
                }
                chat_buf_u.set_text("");
                *raised_state_u.borrow_mut() = false;
                leave_btn_u.emit_clicked();
                tick().await;
            }

            // R22.3: Revoking caps.screenshare mid-share must stop active local screen share & hide presenter_dock_btn
            {
                let ss_caps = conflux_core::Capabilities {
                    screenshare: true,
                    ..Default::default()
                };
                let _ = ui_tx_u
                    .send(UiMsg::Conference(ConferenceEvent::StateChanged(
                        ConferenceState::Connected,
                    )))
                    .await;
                let _ = ui_tx_u
                    .send(UiMsg::Conference(ConferenceEvent::CapabilitiesChanged(
                        ss_caps,
                    )))
                    .await;
                tick().await;
                share_btn_u.emit_clicked();
                tick().await;
                tick().await;
                let was_sharing = media_u.borrow().fake_screen_sharing;
                let no_ss_caps = conflux_core::Capabilities {
                    screenshare: false,
                    ..Default::default()
                };
                let _ = ui_tx_u
                    .send(UiMsg::Conference(ConferenceEvent::CapabilitiesChanged(
                        no_ss_caps,
                    )))
                    .await;
                tick().await;
                tick().await;
                let still_sharing = media_u.borrow().fake_screen_sharing;
                let pres_vis = presenter_dock_u.is_visible();
                if !was_sharing || still_sharing || pres_vis || share_btn_u.is_visible() {
                    failures.push(format!(
                        "R22.3: revoking caps.screenshare hid share_btn while leaving local share/presenter running (was={was_sharing}, still={still_sharing}, pres_vis={pres_vis}, share_vis={})",
                        share_btn_u.is_visible()
                    ));
                }
                leave_btn_u.emit_clicked();
                tick().await;
            }

            // R22.4: Permanent LiveKit media disconnect after Reconnecting must clear orange "Reconnecting…" pill
            {
                let _ = ui_tx_u
                    .send(UiMsg::Conference(ConferenceEvent::StateChanged(
                        ConferenceState::Connected,
                    )))
                    .await;
                tick().await;
                let _ = ui_tx_u
                    .send(UiMsg::Conference(ConferenceEvent::Error(
                        "Reconnecting LiveKit (attempt 1)…".into(),
                    )))
                    .await;
                tick().await;
                let _ = ui_tx_u
                    .send(UiMsg::Conference(ConferenceEvent::Error(
                        "LiveKit media disconnected: server leave".into(),
                    )))
                    .await;
                tick().await;
                let reconn_stuck = media_u.borrow().is_reconnecting;
                let badge_after_disc = status_badge_u.text().to_string();
                if reconn_stuck || badge_after_disc == "Reconnecting…" {
                    failures.push(format!(
                        "R22.4: terminal LiveKit media disconnect left header stuck on Reconnecting… (is_reconnecting={reconn_stuck}, badge={badge_after_disc:?})"
                    ));
                }
                leave_btn_u.emit_clicked();
                tick().await;
            }

            // R22.5: Toggling "Hide Self-View" ON then OFF must restore local camera PiP even when using MediaState.video fallback
            {
                let _ = ui_tx_u
                    .send(UiMsg::Conference(ConferenceEvent::StateChanged(
                        ConferenceState::Connected,
                    )))
                    .await;
                tick().await;
                cam_btn_u.emit_clicked();
                tick().await;
                let had_video_fallback = media_u.borrow().video.is_some();
                hide_self_chk_u.set_active(true);
                tick().await;
                hide_self_chk_u.set_active(false);
                tick().await;
                if !had_video_fallback || !local_prev_u.is_visible() {
                    failures.push(format!(
                        "R22.5: toggling Hide Self-View OFF failed to restore local PiP for MediaState.video (video_some={had_video_fallback}, pip_vis={})",
                        local_prev_u.is_visible()
                    ));
                }
                leave_btn_u.emit_clicked();
                tick().await;
            }

            if failures.is_empty() {
                info!("[ux-regression] ALL Round 1 + Round 2 UX assertions PASSED!");
                app_u.quit();
            } else {
                for f in &failures {
                    error!("[ux-regression] FAILED: {f}");
                }
                std::process::exit(1);
            }
        });
    }
}

async fn cleanup_failed_join_forwarder(
    fwd_abort: &tokio::task::AbortHandle,
    main_task_slot: &tokio::sync::Mutex<Option<tokio::task::JoinHandle<()>>>,
    session_gen: &std::sync::atomic::AtomicU64,
    my_gen: u64,
) {
    fwd_abort.abort();
    let mut slot = main_task_slot.lock().await;
    if session_gen.load(std::sync::atomic::Ordering::SeqCst) == my_gen
        && let Some(h) = slot.take()
    {
        h.abort();
    }
}

fn should_forward_sfb_event(
    sfb_active_gen: &std::sync::atomic::AtomicU64,
    session_gen: &std::sync::atomic::AtomicU64,
) -> bool {
    let active = sfb_active_gen.load(std::sync::atomic::Ordering::SeqCst);
    active != 0 && active == session_gen.load(std::sync::atomic::Ordering::SeqCst)
}

fn can_commit_breakout_transition(
    session_gen: &std::sync::atomic::AtomicU64,
    expected_session_gen: u64,
    breakout_gen: &std::sync::atomic::AtomicU64,
    expected_breakout_gen: u64,
) -> bool {
    session_gen.load(std::sync::atomic::Ordering::SeqCst) == expected_session_gen
        && breakout_gen.load(std::sync::atomic::Ordering::SeqCst) == expected_breakout_gen
}

#[allow(clippy::too_many_arguments)]
async fn abort_and_clear_session_slots(
    gen_ref: &std::sync::atomic::AtomicU64,
    expected_gen: u64,
    in_br_slot: &std::sync::atomic::AtomicBool,
    av_neg_slot: &std::sync::Mutex<Option<tokio::task::JoinHandle<()>>>,
    as_init_slot: &std::sync::Mutex<Option<tokio::task::JoinHandle<()>>>,
    br_task_slot: &tokio::sync::Mutex<Option<tokio::task::JoinHandle<()>>>,
    main_task_slot: &tokio::sync::Mutex<Option<tokio::task::JoinHandle<()>>>,
    vsr_slot: &tokio::sync::Mutex<Option<tokio::task::JoinHandle<()>>>,
    nice_slot: &tokio::sync::Mutex<Option<NiceIceSession>>,
    offer_slot: &tokio::sync::Mutex<Option<conflux_sfb::AppSharingOffer>>,
    msis_slot: &tokio::sync::Mutex<HashMap<u32, String>>,
    labels_slot: &tokio::sync::Mutex<HashMap<u32, String>>,
    br_slot: &tokio::sync::Mutex<Option<Arc<dyn conflux_core::BreakoutController>>>,
    polls_slot: &tokio::sync::Mutex<Option<Arc<dyn conflux_core::PollController>>>,
) -> bool {
    let still_owner = || gen_ref.load(std::sync::atomic::Ordering::SeqCst) == expected_gen;
    if !still_owner() {
        return false;
    }
    in_br_slot.store(false, std::sync::atomic::Ordering::SeqCst);
    if let Ok(mut g) = av_neg_slot.lock() {
        if !still_owner() {
            return false;
        }
        if let Some(h) = g.take() {
            h.abort();
        }
    }
    if let Ok(mut g) = as_init_slot.lock() {
        if !still_owner() {
            return false;
        }
        if let Some(h) = g.take() {
            h.abort();
        }
    }
    {
        let mut g = br_task_slot.lock().await;
        if !still_owner() {
            return false;
        }
        if let Some(h) = g.take() {
            h.abort();
        }
    }
    {
        let mut g = main_task_slot.lock().await;
        if !still_owner() {
            return false;
        }
        if let Some(h) = g.take() {
            h.abort();
        }
    }
    {
        let mut g = vsr_slot.lock().await;
        if !still_owner() {
            return false;
        }
        if let Some(h) = g.take() {
            h.abort();
        }
    }
    {
        let mut g = nice_slot.lock().await;
        if !still_owner() {
            return false;
        }
        *g = None;
    }
    {
        let mut g = offer_slot.lock().await;
        if !still_owner() {
            return false;
        }
        *g = None;
    }
    {
        let mut g = msis_slot.lock().await;
        if !still_owner() {
            return false;
        }
        g.clear();
    }
    {
        let mut g = labels_slot.lock().await;
        if !still_owner() {
            return false;
        }
        g.clear();
    }
    {
        let mut g = br_slot.lock().await;
        if !still_owner() {
            return false;
        }
        *g = None;
    }
    {
        let mut g = polls_slot.lock().await;
        if !still_owner() {
            return false;
        }
        *g = None;
    }
    still_owner()
}

fn disarm_sfb_if_owner(sfb_active_gen: &std::sync::atomic::AtomicU64, my_gen: u64) {
    let _ = sfb_active_gen.compare_exchange(
        my_gen,
        0,
        std::sync::atomic::Ordering::SeqCst,
        std::sync::atomic::Ordering::SeqCst,
    );
}

#[cfg(test)]
mod r18_tests {
    use super::{
        abort_and_clear_session_slots, can_commit_breakout_transition,
        cleanup_failed_join_forwarder, disarm_sfb_if_owner, should_forward_sfb_event,
    };
    use std::collections::HashMap;
    use std::sync::Arc;
    use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};

    #[tokio::test]
    async fn r18_3_stale_join_error_cleanup_must_not_abort_newer_forwarder() {
        let session_gen = AtomicU64::new(1);
        let main_task_slot: tokio::sync::Mutex<Option<tokio::task::JoinHandle<()>>> =
            tokio::sync::Mutex::new(None);

        // Join #1 spawns its forwarder
        let fwd1 = tokio::spawn(std::future::pending::<()>());
        let fwd1_abort = fwd1.abort_handle();
        *main_task_slot.lock().await = Some(fwd1);

        // Join #2 supersedes Join #1 and installs its own forwarder
        session_gen.store(2, Ordering::SeqCst);
        let fwd2 = tokio::spawn(std::future::pending::<()>());
        let fwd2_abort = fwd2.abort_handle();
        if let Some(prev) = main_task_slot.lock().await.replace(fwd2) {
            prev.abort();
        }

        // Now Join #1's backend.join() returns Err and runs cleanup
        cleanup_failed_join_forwarder(&fwd1_abort, &main_task_slot, &session_gen, 1).await;
        tokio::task::yield_now().await;

        let slot = main_task_slot.lock().await;
        let still_present = slot.is_some();
        let still_alive = slot.as_ref().is_some_and(|h| !h.is_finished());
        drop(slot);
        fwd2_abort.abort();

        assert!(
            still_present && still_alive,
            "R18.3: stale Join #1 error cleanup stole/aborted Join #2's active forwarder (present={still_present}, alive={still_alive})"
        );
    }

    #[test]
    fn r19_2_sfb_forwarder_drops_stale_events_after_leave_or_new_join() {
        let session_gen = AtomicU64::new(2);
        let sfb_active_gen = AtomicU64::new(0);
        assert!(
            !should_forward_sfb_event(&sfb_active_gen, &session_gen),
            "R19.2b: SfB forwarder must drop events when no SfB session is active (sfb_active_gen=0)"
        );
        sfb_active_gen.store(1, Ordering::SeqCst);
        assert!(
            !should_forward_sfb_event(&sfb_active_gen, &session_gen),
            "R19.2b: SfB forwarder must drop stale events from superseded SfB generation (1 != 2)"
        );
        sfb_active_gen.store(2, Ordering::SeqCst);
        assert!(
            should_forward_sfb_event(&sfb_active_gen, &session_gen),
            "R19.2b: SfB forwarder must allow events for active SfB generation (2 == 2)"
        );
    }

    #[test]
    fn r19_3_stale_breakout_join_must_not_commit_after_return_to_main_room() {
        let session_gen = AtomicU64::new(1);
        let breakout_gen = AtomicU64::new(1);
        assert!(can_commit_breakout_transition(
            &session_gen,
            1,
            &breakout_gen,
            1
        ));
        // User clicks "Return to Main Room" while Breakout #1 is still connecting:
        // session_gen stays 1, breakout_gen advances to 2.
        breakout_gen.fetch_add(1, Ordering::SeqCst);
        assert!(
            !can_commit_breakout_transition(&session_gen, 1, &breakout_gen, 1),
            "R19.3: abandoned SwitchToBreakoutRoom(br_gen=1) must NOT commit over ReturnToMainRoom(br_gen=2)"
        );
    }

    #[test]
    fn r20_3_superseded_sfb_disarm_must_not_zero_newer_session() {
        let session_gen = AtomicU64::new(2);
        let sfb_active_gen = AtomicU64::new(2);
        // Superseded Session #1 (my_gen=1) finishes and attempts to disarm SfB generation:
        disarm_sfb_if_owner(&sfb_active_gen, 1);
        assert!(
            should_forward_sfb_event(&sfb_active_gen, &session_gen),
            "R20.3: superseded Session #1 disarming sfb_active_gen must NOT zero Session #2's active generation"
        );
        // Owner Session #2 (my_gen=2) disarming DOES clear it:
        disarm_sfb_if_owner(&sfb_active_gen, 2);
        assert!(
            !should_forward_sfb_event(&sfb_active_gen, &session_gen),
            "R20.3: owning Session #2 disarming sfb_active_gen must clear it"
        );
    }

    #[tokio::test]
    async fn r21_3_cleanup_session_on_exit_must_not_abort_newer_session_slots() {
        let session_gen = Arc::new(AtomicU64::new(1));
        let in_br = Arc::new(AtomicBool::new(false));
        let av_neg = Arc::new(std::sync::Mutex::new(None));
        let as_init = Arc::new(std::sync::Mutex::new(None));
        let br_task = Arc::new(tokio::sync::Mutex::new(None));
        let main_task = Arc::new(tokio::sync::Mutex::new(None));
        let vsr_task = Arc::new(tokio::sync::Mutex::new(None));
        let nice_slot = Arc::new(tokio::sync::Mutex::new(None));
        let offer_slot = Arc::new(tokio::sync::Mutex::new(None));
        let msis_slot = Arc::new(tokio::sync::Mutex::new(HashMap::new()));
        let labels_slot = Arc::new(tokio::sync::Mutex::new(HashMap::new()));
        let br_slot = Arc::new(tokio::sync::Mutex::new(None));
        let polls_slot = Arc::new(tokio::sync::Mutex::new(None));

        // Hold br_task lock so Session #1's cleanup pauses right after its initial gen==1 check
        let hold_br = br_task.lock().await;
        let cleanup_fut = tokio::spawn({
            let gen_c = Arc::clone(&session_gen);
            let in_br_c = Arc::clone(&in_br);
            let av_c = Arc::clone(&av_neg);
            let as_c = Arc::clone(&as_init);
            let br_t_c = Arc::clone(&br_task);
            let main_t_c = Arc::clone(&main_task);
            let vsr_c = Arc::clone(&vsr_task);
            let nice_c = Arc::clone(&nice_slot);
            let offer_c = Arc::clone(&offer_slot);
            let msis_c = Arc::clone(&msis_slot);
            let labels_c = Arc::clone(&labels_slot);
            let br_s_c = Arc::clone(&br_slot);
            let polls_c = Arc::clone(&polls_slot);
            async move {
                abort_and_clear_session_slots(
                    &gen_c, 1, &in_br_c, &av_c, &as_c, &br_t_c, &main_t_c, &vsr_c, &nice_c,
                    &offer_c, &msis_c, &labels_c, &br_s_c, &polls_c,
                )
                .await
            }
        });
        tokio::task::yield_now().await;

        // Session #2 starts and installs its live main_task forwarder
        session_gen.store(2, Ordering::SeqCst);
        let fwd2 = tokio::spawn(std::future::pending::<()>());
        let fwd2_abort = fwd2.abort_handle();
        *main_task.lock().await = Some(fwd2);

        // Release br_task lock so Session #1 cleanup resumes
        drop(hold_br);
        let _ = cleanup_fut.await;
        tokio::task::yield_now().await;

        let slot = main_task.lock().await;
        let still_present = slot.is_some();
        let still_alive = slot.as_ref().is_some_and(|h| !h.is_finished());
        drop(slot);
        fwd2_abort.abort();

        assert!(
            still_present && still_alive,
            "R21.3: delayed cleanup_session_on_exit aborted Session #2's main_task forwarder (present={still_present}, alive={still_alive})"
        );
    }
}
