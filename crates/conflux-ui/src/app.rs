use crate::chat::{
    MAX_CHAT_ROWS, append_chat_row_capped, make_chat_bubble, make_participant_row,
    make_system_divider, sync_drawer_ui, update_typing_label,
};
use crate::config::{
    NotificationSettings, ShortcutSettings, UserSettings, extract_host_key, parse_tags,
    redact_url_secrets, suggest_room_name,
};
use crate::i18n::{Language, language_dropdown_options, tr};
use crate::meeting_view::MeetingView;
use crate::prejoin_view::{
    LobbyView, PreJoinView, RoomListAction, SaveRoomDialog, refresh_recent_meetings_popover,
    refresh_rooms_list,
};
use crate::presentation::{clear_slide_pixbuf_cache, render_presentation_slide_texture};
use crate::shortcuts::{
    ShortcutAction, assign_binding_resolving_conflicts, format_binding, matches_binding,
    matches_key_only,
};
use crate::snapshot_demo::{capture_window_snapshot, load_demo_portrait, make_demo_screen_texture};
use crate::stage::{rebuild_stage, sync_popout_window};
use crate::state::{
    BreakoutTimerEntry, LayoutMode, MediaState, RemoteTileData, UiMsg, format_breakout_countdown,
    hot_switch_audio_devices, hot_switch_camera_device,
};
use crate::theme::{
    AppearanceMode, DockStyle, StatusKind, apply_appearance, load_app_css, set_dock_btn_state,
    set_header_status, set_self_pip_speaking,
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
    Application, ApplicationWindow, Box as GtkBox, Button, CheckButton, DropDown, Entry,
    EventControllerKey, HeaderBar, Label, MenuButton, Orientation, Popover, ProgressBar, Separator,
    Stack, StackTransitionType, StringList, TextView,
};
use std::cell::RefCell;
use std::collections::HashMap;
use std::rc::Rc;
use std::sync::Arc;
use tokio::sync::Mutex;
use tracing::{error, info};

/// Dispatches a configurable sound chime and/or Freedesktop desktop notification according
/// to the user's [`NotificationSettings`] and current window focus state.
fn dispatch_notification(
    app: &Application,
    window: &ApplicationWindow,
    media: &Rc<RefCell<MediaState>>,
    cue: NotificationSound,
    notif_id: &str,
    title: &str,
    body: &str,
) {
    let (persist, spk, cfg) = {
        let m = media.borrow();
        (
            m.persist_settings,
            m.selected_speaker.clone(),
            m.settings.notifications.clone(),
        )
    };
    let event_enabled = match cue {
        NotificationSound::Chat => cfg.on_chat,
        NotificationSound::ParticipantJoined | NotificationSound::ParticipantLeft => {
            cfg.on_participant_join_leave
        }
        NotificationSound::HandRaised => cfg.on_hand_raised,
        NotificationSound::LobbyAdmitted => cfg.on_lobby_event,
        NotificationSound::ConnectionAlert => cfg.on_connection_change,
    };
    if !event_enabled {
        return;
    }
    if cfg.only_when_unfocused && window.is_active() {
        return;
    }
    // Always record into `notification_test_log` (capped at 64 entries) so headless GTK4 E2E
    // tests can verify per-event notification & focus-guard filtering without OS popups!
    {
        let mut m = media.borrow_mut();
        if m.notification_test_log.len() >= 64 {
            m.notification_test_log.remove(0);
        }
        m.notification_test_log.push(format!(
            "{notif_id}:sound={}:desktop={}",
            cfg.sound_enabled, cfg.desktop_enabled
        ));
    }
    if !persist {
        return;
    }
    if cfg.sound_enabled {
        play_sound_cue(spk.as_deref(), cue);
    }
    if cfg.desktop_enabled {
        let notif = gio::Notification::new(title);
        if !body.is_empty() {
            notif.set_body(Some(body));
        }
        app.send_notification(Some(notif_id), &notif);
    }
}

pub fn build_ui(
    app: &Application,
    rt: Arc<tokio::runtime::Runtime>,
    initial_url: Option<String>,
    self_test: bool,
    media_e2e_test: bool,
    bbb_e2e_test: bool,
    snapshot_dir: Option<std::path::PathBuf>,
) {
    load_app_css();
    let persist_settings = !self_test && !media_e2e_test && !bbb_e2e_test && snapshot_dir.is_none();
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

    // Proper Settings Dialog Window (Audio & Video | Background | Breakouts | Shortcuts | Notifications)
    let settings_window = gtk4::Window::builder()
        .title(format!("{} — Conflux", tr("settings.title")))
        .transient_for(&window)
        .destroy_with_parent(true)
        .default_width(580)
        .default_height(620)
        .resizable(false)
        .hide_on_close(true)
        .build();
    let settings_stack = Stack::builder()
        .transition_type(StackTransitionType::Crossfade)
        .build();
    let settings_switcher = gtk4::StackSwitcher::builder()
        .stack(&settings_stack)
        .build();
    let settings_header = HeaderBar::builder()
        .title_widget(&settings_switcher)
        .show_title_buttons(true)
        .build();
    settings_window.set_titlebar(Some(&settings_header));
    settings_window.set_child(Some(&settings_stack));
    let capturing_shortcut: Rc<RefCell<Option<ShortcutAction>>> = Rc::new(RefCell::new(None));

    let devices_box = GtkBox::builder()
        .orientation(Orientation::Vertical)
        .spacing(10)
        .margin_top(18)
        .margin_bottom(18)
        .margin_start(20)
        .margin_end(20)
        .build();

    let all_devices = conflux_media::list_devices();
    let mic_devices: Vec<_> = all_devices
        .iter()
        .filter(|d| d.device_class.contains("Audio/Source"))
        .cloned()
        .collect();
    let speaker_devices: Vec<_> = all_devices
        .iter()
        .filter(|d| d.device_class.contains("Audio/Sink"))
        .cloned()
        .collect();
    let camera_devices: Vec<_> = all_devices
        .iter()
        .filter(|d| d.device_class.contains("Video/Source"))
        .cloned()
        .collect();

    let build_device_dropdown = |label_text: &str, devs: &[conflux_media::MediaDeviceInfo]| {
        let mut names = vec![tr("settings.language_auto")];
        let mut targets: Vec<Option<String>> = vec![None];
        for d in devs {
            names.push(d.display_name.clone());
            targets.push(d.target_object.clone());
        }
        let strs: Vec<&str> = names.iter().map(|s| s.as_str()).collect();
        let dd = DropDown::new(Some(StringList::new(&strs)), gtk4::Expression::NONE);
        dd.set_selected(0);
        let lbl = Label::builder().label(label_text).xalign(0.0).build();
        devices_box.append(&lbl);
        devices_box.append(&dd);
        (dd, targets)
    };

    let (mic_dropdown, mic_targets) =
        build_device_dropdown(&tr("settings.microphone"), &mic_devices);
    let (speaker_dropdown, speaker_targets) =
        build_device_dropdown(&tr("settings.speaker"), &speaker_devices);
    let (camera_dropdown, camera_targets) =
        build_device_dropdown(&tr("settings.camera"), &camera_devices);

    // Language & Appearance row (System Default + 8 locales | System + Dark Calls / Always Dark / Always Light)
    let lang_opts = language_dropdown_options();
    let lang_labels: Vec<&str> = lang_opts.iter().map(|(_, lbl)| lbl.as_str()).collect();
    let lang_codes: Vec<&'static str> = lang_opts.iter().map(|(code, _)| *code).collect();
    let lang_dropdown = DropDown::new(Some(StringList::new(&lang_labels)), gtk4::Expression::NONE);
    let initial_lang_idx = lang_codes
        .iter()
        .position(|c| c.eq_ignore_ascii_case(&loaded_settings.language))
        .unwrap_or(0) as u32;
    lang_dropdown.set_selected(initial_lang_idx);
    let lang_lbl = Label::builder()
        .label(tr("settings.language"))
        .xalign(0.0)
        .build();
    let lang_col = GtkBox::builder()
        .orientation(Orientation::Vertical)
        .spacing(4)
        .hexpand(true)
        .build();
    lang_col.append(&lang_lbl);
    lang_col.append(&lang_dropdown);

    let appearance_modes = [
        AppearanceMode::Dark,
        AppearanceMode::Light,
        AppearanceMode::Auto,
    ];
    let appearance_labels = [
        tr("settings.appearance_dark"),
        tr("settings.appearance_light"),
        tr("settings.appearance_system"),
    ];
    let appearance_refs: Vec<&str> = appearance_labels.iter().map(String::as_str).collect();
    let appearance_dropdown = DropDown::new(
        Some(StringList::new(&appearance_refs)),
        gtk4::Expression::NONE,
    );
    let initial_appearance = AppearanceMode::from_key(&loaded_settings.appearance);
    let initial_appearance_idx = appearance_modes
        .iter()
        .position(|m| *m == initial_appearance)
        .unwrap_or(0) as u32;
    appearance_dropdown.set_selected(initial_appearance_idx);
    let appearance_lbl = Label::builder()
        .label(tr("settings.appearance"))
        .xalign(0.0)
        .build();
    let appearance_col = GtkBox::builder()
        .orientation(Orientation::Vertical)
        .spacing(4)
        .hexpand(true)
        .build();
    appearance_col.append(&appearance_lbl);
    appearance_col.append(&appearance_dropdown);

    let lang_appearance_row = GtkBox::new(Orientation::Horizontal, 12);
    lang_appearance_row.append(&lang_col);
    lang_appearance_row.append(&appearance_col);

    let lang_restart_hint = Label::builder()
        .label(tr("settings.language_restart_hint"))
        .xalign(0.0)
        .wrap(true)
        .visible(false)
        .css_classes(["dim-label", "chat-time"])
        .build();
    devices_box.append(&lang_appearance_row);
    devices_box.append(&lang_restart_hint);

    // Restore persisted device selections if still present; otherwise fall back to System Default
    let select_saved =
        |dd: &DropDown, targets: &[Option<String>], saved: Option<&str>| -> Option<String> {
            if let Some(target) = saved
                && let Some(pos) = targets.iter().position(|t| t.as_deref() == Some(target))
            {
                dd.set_selected(pos as u32);
                return Some(target.to_string());
            }
            None
        };
    let initial_selected_mic = select_saved(
        &mic_dropdown,
        &mic_targets,
        loaded_settings.selected_mic.as_deref(),
    );
    let initial_selected_speaker = select_saved(
        &speaker_dropdown,
        &speaker_targets,
        loaded_settings.selected_speaker.as_deref(),
    );
    let initial_selected_camera = select_saved(
        &camera_dropdown,
        &camera_targets,
        loaded_settings.selected_camera.as_deref(),
    );

    let bg_page = GtkBox::builder()
        .orientation(Orientation::Vertical)
        .spacing(10)
        .margin_top(18)
        .margin_bottom(18)
        .margin_start(20)
        .margin_end(20)
        .build();
    let bg_heading = Label::builder()
        .label(tr("settings.bg_heading"))
        .css_classes(["heading"])
        .xalign(0.0)
        .build();
    let bg_desc = Label::builder()
        .label(tr("settings.bg_desc"))
        .css_classes(["dim-label"])
        .wrap(true)
        .xalign(0.0)
        .margin_bottom(4)
        .build();
    let initial_bg_effect = BackgroundEffect::from_key(&loaded_settings.background_effect);
    let bg_off_radio = CheckButton::with_label(&tr("settings.bg_off"));
    let bg_soft_radio = CheckButton::builder()
        .label(tr("settings.bg_soft"))
        .group(&bg_off_radio)
        .build();
    let bg_strong_radio = CheckButton::builder()
        .label(tr("settings.bg_strong"))
        .group(&bg_off_radio)
        .build();
    let bg_office_radio = CheckButton::builder()
        .label(tr("settings.bg_office"))
        .group(&bg_off_radio)
        .build();
    let bg_studio_radio = CheckButton::builder()
        .label(tr("settings.bg_studio"))
        .group(&bg_off_radio)
        .build();
    let bg_grad_radio = CheckButton::builder()
        .label(tr("settings.bg_gradient"))
        .group(&bg_off_radio)
        .build();
    let bg_custom_row = GtkBox::new(Orientation::Horizontal, 10);
    let bg_custom_radio = CheckButton::builder()
        .label(tr("settings.bg_custom"))
        .group(&bg_off_radio)
        .hexpand(true)
        .build();
    let bg_browse_btn = Button::builder()
        .label(tr("settings.bg_choose"))
        .tooltip_text("Choose a virtual background image (PNG / JPEG / WebP)")
        .build();
    bg_custom_row.append(&bg_custom_radio);
    bg_custom_row.append(&bg_browse_btn);
    match initial_bg_effect {
        BackgroundEffect::Off => bg_off_radio.set_active(true),
        BackgroundEffect::SoftBlur => bg_soft_radio.set_active(true),
        BackgroundEffect::StrongBlur => bg_strong_radio.set_active(true),
        BackgroundEffect::Preset(BackgroundPreset::ModernOffice) => {
            bg_office_radio.set_active(true);
        }
        BackgroundEffect::Preset(BackgroundPreset::WarmStudio) => bg_studio_radio.set_active(true),
        BackgroundEffect::Preset(BackgroundPreset::MinimalGradient) => {
            bg_grad_radio.set_active(true);
        }
        BackgroundEffect::Image(_) => bg_custom_radio.set_active(true),
    }
    bg_page.append(&bg_heading);
    bg_page.append(&bg_desc);
    bg_page.append(&bg_off_radio);
    bg_page.append(&bg_soft_radio);
    bg_page.append(&bg_strong_radio);
    bg_page.append(&Separator::new(Orientation::Horizontal));
    bg_page.append(&bg_office_radio);
    bg_page.append(&bg_studio_radio);
    bg_page.append(&bg_grad_radio);
    bg_page.append(&bg_custom_row);

    let mic_level_lbl = Label::builder()
        .label(tr("settings.mic_level"))
        .xalign(0.0)
        .margin_top(4)
        .build();
    let mic_level_bar = ProgressBar::builder().fraction(0.0).hexpand(true).build();
    let audio_test_row = GtkBox::new(Orientation::Horizontal, 8);
    let test_mic_btn = Button::builder()
        .label(tr("settings.test_mic"))
        .hexpand(true)
        .build();
    let test_speaker_btn = Button::builder()
        .label(tr("settings.test_speaker"))
        .hexpand(true)
        .build();
    audio_test_row.append(&test_mic_btn);
    audio_test_row.append(&test_speaker_btn);

    let presenter_companion_check = CheckButton::with_label(&tr("settings.presenter_on_share"));
    presenter_companion_check.set_active(loaded_settings.presenter_window_on_share);
    presenter_companion_check.set_tooltip_text(Some(&tr("settings.presenter_on_share_tooltip")));

    let share_screen_audio_check = CheckButton::with_label(&tr("settings.share_screen_audio"));
    share_screen_audio_check.set_active(loaded_settings.share_screen_audio);
    share_screen_audio_check.set_tooltip_text(Some(&tr("settings.share_screen_audio_tooltip")));

    let simulcast_check = CheckButton::with_label(&tr("settings.simulcast_enabled"));
    simulcast_check.set_active(loaded_settings.simulcast_enabled);
    simulcast_check.set_tooltip_text(Some(&tr("settings.simulcast_enabled_tooltip")));

    let cam_res_lbl = Label::builder()
        .label(tr("settings.camera_resolution"))
        .xalign(0.0)
        .build();
    let cam_res_presets = conflux_media::CameraResolutionPreset::ALL;
    let cam_res_labels = [
        "360p (640×360 · 20 fps)",
        "480p (640×480 · 24 fps)",
        "720p HD (1280×720 · 30 fps)",
        "1080p Full HD (1920×1080 · 30 fps)",
    ];
    let cam_res_dropdown = DropDown::from_strings(&cam_res_labels);
    let initial_cam_res = conflux_media::camera_resolution_preset();
    let initial_cam_res_idx = cam_res_presets
        .iter()
        .position(|p| *p == initial_cam_res)
        .unwrap_or(2) as u32;
    cam_res_dropdown.set_selected(initial_cam_res_idx);
    cam_res_dropdown.set_tooltip_text(Some(&tr("settings.camera_resolution_tooltip")));

    // Protocol-independent Audio Processing controls (AI Studio DeepFilterNet3 default!)
    let ns_lbl = Label::builder()
        .label(tr("settings.noise_suppression"))
        .xalign(0.0)
        .build();
    let ns_modes = [
        NoiseSuppressionMode::AiStudio,
        NoiseSuppressionMode::AiFast,
        NoiseSuppressionMode::Standard,
        NoiseSuppressionMode::Off,
    ];
    let ns_labels = [
        tr("settings.ns_ai_studio"),
        tr("settings.ns_ai_fast"),
        tr("settings.ns_standard"),
        tr("settings.ns_off"),
    ];
    let ns_label_refs: Vec<&str> = ns_labels.iter().map(String::as_str).collect();
    let ns_dropdown = DropDown::from_strings(&ns_label_refs);
    let initial_audio_dsp = loaded_settings.audio_processing_config();
    let initial_ns_idx = ns_modes
        .iter()
        .position(|&m| m == initial_audio_dsp.noise_suppression)
        .unwrap_or(0);
    ns_dropdown.set_selected(initial_ns_idx as u32);

    let audio_dsp_checks_row = GtkBox::new(Orientation::Horizontal, 16);
    let aec_check = CheckButton::with_label(&tr("settings.echo_cancellation"));
    aec_check.set_active(initial_audio_dsp.echo_cancellation);
    let agc_check = CheckButton::with_label(&tr("settings.auto_gain_control"));
    agc_check.set_active(initial_audio_dsp.auto_gain_control);
    audio_dsp_checks_row.append(&aec_check);
    audio_dsp_checks_row.append(&agc_check);

    let hw_force_off = conflux_media::is_hw_accel_force_disabled();
    let hw_accel_check = CheckButton::with_label(&tr("settings.hardware_acceleration"));
    hw_accel_check.set_active(!hw_force_off && loaded_settings.hardware_acceleration);
    hw_accel_check.set_sensitive(!hw_force_off);
    hw_accel_check.set_tooltip_text(Some(&tr("settings.hardware_acceleration_tooltip")));
    let hw_accel_hint = Label::builder()
        .label(format!("GPU: {}", conflux_media::active_summary_label()))
        .xalign(0.0)
        .css_classes(["dim-label", "chat-time"])
        .build();

    let test_video_btn = Button::with_label(&tr("settings.test_video"));
    devices_box.append(&Separator::new(Orientation::Horizontal));
    devices_box.append(&ns_lbl);
    devices_box.append(&ns_dropdown);
    devices_box.append(&audio_dsp_checks_row);
    devices_box.append(&Separator::new(Orientation::Horizontal));
    devices_box.append(&hw_accel_check);
    devices_box.append(&hw_accel_hint);
    devices_box.append(&cam_res_lbl);
    devices_box.append(&cam_res_dropdown);
    devices_box.append(&simulcast_check);
    devices_box.append(&presenter_companion_check);
    devices_box.append(&share_screen_audio_check);
    devices_box.append(&Separator::new(Orientation::Horizontal));
    devices_box.append(&mic_level_lbl);
    devices_box.append(&mic_level_bar);
    devices_box.append(&audio_test_row);
    devices_box.append(&test_video_btn);

    // Breakouts settings tab (default room count & duration in minutes)
    let breakouts_settings_box = GtkBox::builder()
        .orientation(Orientation::Vertical)
        .spacing(12)
        .margin_top(18)
        .margin_bottom(18)
        .margin_start(20)
        .margin_end(20)
        .build();
    let br_rooms_row = GtkBox::new(Orientation::Horizontal, 10);
    let br_rooms_lbl = Label::builder()
        .label(tr("settings.breakout_rooms"))
        .xalign(0.0)
        .hexpand(true)
        .build();
    let settings_br_rooms_spin = gtk4::SpinButton::with_range(1.0, 24.0, 1.0);
    settings_br_rooms_spin.set_value(f64::from(
        loaded_settings.breakout_default_rooms.clamp(1, 24),
    ));
    br_rooms_row.append(&br_rooms_lbl);
    br_rooms_row.append(&settings_br_rooms_spin);

    let br_duration_row = GtkBox::new(Orientation::Horizontal, 10);
    let br_duration_lbl = Label::builder()
        .label(tr("settings.breakout_minutes"))
        .xalign(0.0)
        .hexpand(true)
        .build();
    let settings_br_duration_spin = gtk4::SpinButton::with_range(1.0, 180.0, 1.0);
    settings_br_duration_spin.set_value(f64::from(
        loaded_settings.breakout_default_minutes.clamp(1, 180),
    ));
    br_duration_row.append(&br_duration_lbl);
    br_duration_row.append(&settings_br_duration_spin);

    let br_settings_hint = Label::builder()
        .label(tr("settings.breakout_hint"))
        .wrap(true)
        .xalign(0.0)
        .css_classes(["dim-label", "chat-time"])
        .build();
    breakouts_settings_box.append(&br_rooms_row);
    breakouts_settings_box.append(&br_duration_row);
    breakouts_settings_box.append(&br_settings_hint);

    // Shortcuts settings tab (industry-standard configurable keybindings + conflict resolution)
    let shortcuts_box = GtkBox::builder()
        .orientation(Orientation::Vertical)
        .spacing(10)
        .margin_top(18)
        .margin_bottom(18)
        .margin_start(20)
        .margin_end(20)
        .build();
    let shortcuts_heading = Label::builder()
        .label(tr("shortcuts.heading"))
        .xalign(0.0)
        .css_classes(["title-4"])
        .build();
    let shortcuts_hint = Label::builder()
        .label(tr("shortcuts.hint"))
        .wrap(true)
        .xalign(0.0)
        .css_classes(["dim-label", "chat-time"])
        .build();
    shortcuts_box.append(&shortcuts_heading);
    shortcuts_box.append(&shortcuts_hint);
    let mut shortcut_buttons: Vec<(ShortcutAction, Button)> = Vec::new();
    for action in ShortcutAction::ALL {
        let row = GtkBox::new(Orientation::Horizontal, 10);
        let lbl = Label::builder()
            .label(tr(action.i18n_key()))
            .xalign(0.0)
            .hexpand(true)
            .build();
        let cur = action.get(&loaded_settings.shortcuts);
        let btn_text = if cur.is_empty() {
            tr("shortcuts.disabled")
        } else {
            cur.to_string()
        };
        let btn = Button::builder()
            .label(&btn_text)
            .width_request(140)
            .build();
        row.append(&lbl);
        row.append(&btn);
        shortcuts_box.append(&row);
        shortcut_buttons.push((action, btn));
    }
    let shortcuts_reset_btn = Button::with_label(&tr("shortcuts.reset"));
    shortcuts_box.append(&Separator::new(Orientation::Horizontal));
    shortcuts_box.append(&shortcuts_reset_btn);

    // Notifications settings tab (configurable sounds + desktop alerts + per-event toggles)
    let notifications_box = GtkBox::builder()
        .orientation(Orientation::Vertical)
        .spacing(10)
        .margin_top(18)
        .margin_bottom(18)
        .margin_start(20)
        .margin_end(20)
        .build();
    let notif_heading = Label::builder()
        .label(tr("notifications.heading"))
        .xalign(0.0)
        .css_classes(["title-4"])
        .build();
    let notif_sound_check = CheckButton::with_label(&tr("notifications.sound_enabled"));
    notif_sound_check.set_active(loaded_settings.notifications.sound_enabled);
    let notif_desktop_check = CheckButton::with_label(&tr("notifications.desktop_enabled"));
    notif_desktop_check.set_active(loaded_settings.notifications.desktop_enabled);
    let notif_unfocused_check = CheckButton::with_label(&tr("notifications.only_unfocused"));
    notif_unfocused_check.set_active(loaded_settings.notifications.only_when_unfocused);
    let notif_events_lbl = Label::builder()
        .label(tr("notifications.events_heading"))
        .xalign(0.0)
        .css_classes(["dim-label"])
        .build();
    let notif_chat_check = CheckButton::with_label(&tr("notifications.on_chat"));
    notif_chat_check.set_active(loaded_settings.notifications.on_chat);
    let notif_join_check = CheckButton::with_label(&tr("notifications.on_join_leave"));
    notif_join_check.set_active(loaded_settings.notifications.on_participant_join_leave);
    let notif_hand_check = CheckButton::with_label(&tr("notifications.on_hand_raised"));
    notif_hand_check.set_active(loaded_settings.notifications.on_hand_raised);
    let notif_lobby_check = CheckButton::with_label(&tr("notifications.on_lobby"));
    notif_lobby_check.set_active(loaded_settings.notifications.on_lobby_event);
    let notif_conn_check = CheckButton::with_label(&tr("notifications.on_connection"));
    notif_conn_check.set_active(loaded_settings.notifications.on_connection_change);
    let notif_test_btn = Button::with_label(&tr("notifications.test_sound"));
    notifications_box.append(&notif_heading);
    notifications_box.append(&notif_sound_check);
    notifications_box.append(&notif_desktop_check);
    notifications_box.append(&notif_unfocused_check);
    notifications_box.append(&Separator::new(Orientation::Horizontal));
    notifications_box.append(&notif_events_lbl);
    notifications_box.append(&notif_chat_check);
    notifications_box.append(&notif_join_check);
    notifications_box.append(&notif_hand_check);
    notifications_box.append(&notif_lobby_check);
    notifications_box.append(&notif_conn_check);
    notifications_box.append(&Separator::new(Orientation::Horizontal));
    notifications_box.append(&notif_test_btn);

    settings_stack.add_titled(&devices_box, Some("devices"), &tr("settings.tab_av"));
    settings_stack.add_titled(&bg_page, Some("background"), &tr("settings.tab_background"));
    settings_stack.add_titled(
        &breakouts_settings_box,
        Some("breakouts"),
        &tr("settings.tab_breakouts"),
    );
    settings_stack.add_titled(
        &shortcuts_box,
        Some("shortcuts"),
        &tr("settings.tab_shortcuts"),
    );
    settings_stack.add_titled(
        &notifications_box,
        Some("notifications"),
        &tr("settings.tab_notifications"),
    );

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

    // --- 1. Join Screen ("Green Room" two-column layout) ---
    let prejoin = PreJoinView::new(&loaded_settings, initial_url);
    stack.add_named(&prejoin.root, Some("join"));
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
        recent_box,
        recent_btn,
        recent_popover,
        name_entry,
        host_name_hint,
        e2ee_entry,
        e2ee_active_hint,
        probe_btn,
        join_btn,
        join_status,
        rooms_search_entry,
        rooms_list,
        ..
    } = prejoin;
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
    let session_gen: Arc<std::sync::atomic::AtomicU64> =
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
        webrtc_speakers_task: None,
        webrtc_media_started: false,
        stage_is_whiteboard: false,
        breakout_timers: Vec::new(),
        breakout_active_name: None,
        breakout_active_deadline: None,
    }));
    {
        let sidebar_pw = sidebar.clone();
        let sidebar_stack_pw = sidebar_stack.clone();
        let sidebar_title_pw = sidebar_title.clone();
        let sidebar_dock_pw = sidebar_dock_btn.clone();
        let people_dock_pw = people_dock_btn.clone();
        let show_sidebar_pw = show_sidebar_check.clone();
        let media_pw_chat = Rc::clone(&media);
        let pw = crate::presenter_window::PresenterWindow::new(
            Rc::clone(&media),
            window.clone(),
            mic_btn.clone(),
            cam_btn.clone(),
            share_btn.clone(),
            move || {
                show_sidebar_pw.set_active(true);
                let count = {
                    let mut m = media_pw_chat.borrow_mut();
                    m.unread_chat_count = 0;
                    if let Some(ref pw_inner) = m.presenter_window {
                        pw_inner.sync_control_states(&m);
                    }
                    m.roster_participants.len()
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
                if active {
                    m.start_screen_audio();
                } else {
                    m.stop_screen_audio();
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
            if m.webrtc_video_tx.is_some() && m.webrtc_simulcast_rids.len() >= 2 {
                hot_switch_camera_device(&mut m, &preview_pic_sim, &preview_frame_sim);
            }
        });
    }
    {
        let media_res = Rc::clone(&media);
        let preview_pic_res = local_preview_picture.clone();
        let preview_frame_res = local_preview_frame.clone();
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
            if m.webrtc_video_tx.is_some() || m.srtp_video_tx.is_some() {
                hot_switch_camera_device(&mut m, &preview_pic_res, &preview_frame_res);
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
                hot_switch_audio_devices(&mut m);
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
            hot_switch_audio_devices(&mut m);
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
            hot_switch_audio_devices(&mut m);
        });
    }
    {
        let media_hw = Rc::clone(&media);
        let lp_pic_hw = local_preview_picture.clone();
        let lp_frame_hw = local_preview_frame.clone();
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
            hot_switch_camera_device(&mut m, &lp_pic_hw, &lp_frame_hw);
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
            sw_ctrl.connect_key_pressed(move |_, key, _, mods| {
                let maybe_action = *cap_key.borrow();
                if let Some(action) = maybe_action {
                    if key == gdk::Key::Escape {
                        *cap_key.borrow_mut() = None;
                        refresh_key();
                        return glib::Propagation::Stop;
                    }
                    if key == gdk::Key::BackSpace || key == gdk::Key::Delete {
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
                if key == gdk::Key::Escape {
                    if let Some(sw) = sw_key.upgrade() {
                        sw.set_visible(false);
                    }
                    return glib::Propagation::Stop;
                }
                glib::Propagation::Proceed
            });
            settings_window.add_controller(sw_ctrl);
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
            settings_window.connect_close_request(move |_| {
                if cap_close.borrow_mut().take().is_some() {
                    refresh_close();
                }
                // UX Fix #2: Stop active MicLevelMonitor when Settings dialog closes
                let mut m = media_close.borrow_mut();
                if m.mic_monitor.take().is_some() {
                    mic_bar_close.set_fraction(0.0);
                    prejoin_bar_close.set_fraction(0.0);
                    test_mic_close.set_label(&tr("settings.test_mic"));
                    prejoin_test_close.set_label(&tr("prejoin.mic_test"));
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
        lang_dropdown.connect_selected_notify(move |dd| {
            let idx = dd.selected() as usize;
            if let Some(&code) = lang_codes.get(idx) {
                let resolved = crate::i18n::init_from_setting(code);
                let mut m = media_lang.borrow_mut();
                m.settings.language = code.to_string();
                if m.persist_settings {
                    m.settings.save();
                }
                restart_hint.set_text(&crate::i18n::tr_for(
                    resolved,
                    "settings.language_restart_hint",
                ));
                restart_hint.set_visible(true);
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
                let (s, mu, lv) = if let Some(a) = m.srtp_audio.as_ref() {
                    (a.is_local_speaking(), a.is_muted(), a.local_mic_level())
                } else if let Some(w) = m.webrtc_mic.as_ref() {
                    (w.is_local_speaking(), w.is_muted(), w.local_mic_level())
                } else if let Some(mon) = m.mic_monitor.as_ref() {
                    (false, true, mon.level())
                } else {
                    (false, true, 0.0)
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
                if speaking && !is_muted && !ptt_active {
                    mic_btn_sp.add_css_class("dock-btn-speaking");
                } else {
                    mic_btn_sp.remove_css_class("dock-btn-speaking");
                }
            } else if (is_muted || ptt_active) && mic_btn_sp.has_css_class("dock-btn-speaking") {
                mic_btn_sp.remove_css_class("dock-btn-speaking");
            }
            glib::ControlFlow::Continue
        });
    }

    // Outbound UCWA typing indicator (throttled to once every 3s while typing in chat)
    {
        let client_t = Arc::clone(&client);
        let rt_t = Arc::clone(&rt);
        let media_t = Rc::clone(&media);
        let stack_t = stack.clone();
        chat_buffer.connect_changed(move |buf| {
            if buf.char_count() == 0 || stack_t.visible_child_name().as_deref() != Some("meeting") {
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
                let c = Arc::clone(&client_t);
                rt_t.spawn(async move {
                    let _ = c.lock().await.send_typing_indicator().await;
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
                    format!("{} left", format_breakout_countdown(rem))
                } else {
                    format!("{}m", entry.duration_secs / 60)
                };
                entry.meta_label.set_text(&format!(
                    "{} participants · {rem_text}",
                    entry.participant_count
                ));
            }
            if let Some(ref name) = m.breakout_active_name {
                if let Some(deadline) = m.breakout_active_deadline {
                    let rem = deadline.saturating_duration_since(now).as_secs();
                    br_active_lbl_t
                        .set_text(&format!("{name} · {} left", format_breakout_countdown(rem)));
                } else {
                    br_active_lbl_t.set_text(name);
                }
            }
            let before_typing = m.typing_users.len();
            m.typing_users.retain(|_, ts| ts.elapsed().as_secs() < 5);
            if m.typing_users.len() != before_typing {
                update_typing_label(&typing_lbl_t, &m.typing_users);
            }
            if let Some(started) = m.connected_since {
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
                if m.rdp_active {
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

    // Pre-join "Green Room" quick controls: Device Settings button, Mic Test meter, Background Effect dropdown, E2EE passphrase
    {
        let sw_prejoin = settings_window.clone();
        prejoin_devices_btn.connect_clicked(move |_| {
            sw_prejoin.present();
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
        ];
        prejoin_bg_dropdown.connect_selected_notify(move |dd| {
            let idx = dd.selected() as usize;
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
        e2ee_entry.connect_changed(move |entry| {
            let txt = entry.text();
            let active = !txt.trim().is_empty();
            conflux_media::set_global_e2ee_passphrase(if active {
                Some(txt.to_string())
            } else {
                None
            });
            hint_c.set_visible(active);
        });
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
    {
        let media_host = Rc::clone(&media);
        let name_entry_h = name_entry.clone();
        let host_hint_h = host_name_hint.clone();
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
                    name_entry_h.set_text(&dn);
                    host_hint_h.set_text(&tr("rooms.host_name_recalled").replace("{host}", &host));
                    host_hint_h.set_visible(true);
                } else {
                    host_hint_h.set_visible(false);
                }
            } else {
                host_hint_h.set_visible(false);
            }
        };
        // Check initial URL on startup too
        apply_host_name(&url_entry.text());
        url_entry.connect_changed(move |e| {
            apply_host_name(&e.text());
        });
    }
    // UX Fix #6: Hide the "Display name recalled for <host>" badge if the user edits the name away
    {
        let media_nh = Rc::clone(&media);
        let url_nh = url_entry.clone();
        let hint_nh = host_name_hint.clone();
        name_entry.connect_changed(move |e| {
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
            let cur_url = url_src.text().to_string();
            let clean = redact_url_secrets(cur_url.trim());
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
            let url = dlg_url.text().to_string();
            let name = dlg_name.text().to_string();
            let tags = parse_tags(&dlg_tags.text());
            let eid = editing_id.borrow_mut().take();
            let saved = {
                let mut m = media_s.borrow_mut();
                let res = m.settings.save_room(eid.as_deref(), &name, &url, tags);
                if res.is_some() && m.persist_settings {
                    m.settings.save();
                }
                res.is_some()
            };
            if saved {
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
            set_dock_btn_state(
                &prejoin_mic_c,
                if next_muted {
                    "microphone-disabled-symbolic"
                } else {
                    "audio-input-microphone-symbolic"
                },
                if next_muted {
                    "Join Muted"
                } else {
                    "Mic Ready"
                },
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
                    "Camera Off",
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
                                "Camera On",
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
                m.srtp_video_tx.is_some() || m.webrtc_video_tx.is_some()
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
        hide_whiteboard_check.connect_toggled(move |b| {
            {
                let mut m = media.borrow_mut();
                m.hide_whiteboard = b.is_active();
                m.settings.hide_whiteboard = b.is_active();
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
            set_dock_btn_state(
                &polls_dock_c,
                "view-list-symbolic",
                &tr("dock.polls"),
                if open && tab == "polls" {
                    DockStyle::Active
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
                    set_dock_btn_state(
                        &polls_dock_c,
                        "view-list-symbolic",
                        &tr("dock.polls"),
                        DockStyle::Normal,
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
                let (count, unread) = {
                    let m = media_c.borrow();
                    (m.roster_participants.len(), m.unread_chat_count)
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
                    set_dock_btn_state(
                        &polls_dock_c,
                        "view-list-symbolic",
                        &tr("dock.polls"),
                        DockStyle::Normal,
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
        popout_screen_check.connect_toggled(move |b| {
            media.borrow_mut().screen_popped_out = b.is_active();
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
            if matches_binding(&shortcuts.toggle_fullscreen, key, mods) {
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
                    share_btn_key.emit_clicked();
                    return glib::Propagation::Stop;
                }
                if matches_binding(&shortcuts.toggle_raise_hand, key, mods)
                    && raise_hand_key.is_visible()
                {
                    raise_hand_key.emit_clicked();
                    return glib::Propagation::Stop;
                }
                if matches_binding(&shortcuts.toggle_chat, key, mods) {
                    chat_btn_key.emit_clicked();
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
                    }
                    return glib::Propagation::Stop;
                }
            }
            // Push-to-Talk: hold configured PTT key while muted (and not typing) to unmute temporarily
            if !typing && matches_binding(&shortcuts.push_to_talk, key, mods) {
                let mut m = media_key.borrow_mut();
                if !m.ptt_active {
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
                if let Ok(mon) = MicLevelMonitor::new_with_dsp(
                    m.selected_mic.as_deref(),
                    Arc::clone(&m.audio_dsp),
                ) {
                    m.mic_monitor = Some(mon);
                }
            }
            hot_switch_audio_devices(&mut m);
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
            hot_switch_audio_devices(&mut m);
        });
    }
    {
        let media = Rc::clone(&media);
        let local_preview_pic_c = local_preview_picture.clone();
        let local_preview_frm_c = local_preview_frame.clone();
        let prejoin_pic_c = prejoin_picture.clone();
        let prejoin_ph_c = prejoin_placeholder.clone();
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
                            prejoin_pic_c.set_paintable(None::<&gdk::Paintable>);
                            prejoin_ph_c.set_visible(true);
                        }
                    }
                    Err(e) => {
                        error!(error = %e, "Failed to hot-switch pre-join camera");
                        prejoin_pic_c.set_paintable(None::<&gdk::Paintable>);
                        prejoin_ph_c.set_visible(true);
                    }
                }
            }
            hot_switch_camera_device(&mut m, &local_preview_pic_c, &local_preview_frm_c);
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
        let bg_custom_c = bg_custom_radio.clone();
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
            dialog.open(Some(&win_c), gio::Cancellable::NONE, move |res| {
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
        rt.spawn(async move {
            loop {
                match rx.recv().await {
                    Ok(ev) => {
                        if tx.send(UiMsg::Meeting(ev)).await.is_err() {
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
        let poll_question_for_loop = poll_question_label.clone();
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
                    let mut m = media.borrow_mut();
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
                    m.stop_screen_audio();
                    m.webrtc_speaker_dev_tx = None;
                    m.webrtc_speaker_muted
                        .store(false, std::sync::atomic::Ordering::Relaxed);
                    m.webrtc_media_started = false;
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
            let cleanup_session_on_exit = |disconnect_backends: bool| {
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
                diag_hud_chk_for_loop.set_active(false);
                fullscreen_check_for_loop.set_active(false);
                popout_check_for_loop.set_active(false);
                *current_poll_id_for_loop.borrow_mut() = None;
                poll_question_for_loop.set_text(&tr("polls.none_active"));
                poll_status_for_loop.set_text(&tr("polls.wait_hint"));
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
                wb_draw_bar_for_loop.set_visible(false);
                {
                    let mut m = media.borrow_mut();
                    m.breakout_active_name = None;
                    m.breakout_active_deadline = None;
                    m.raised_hands.clear();
                }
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
                if !disconnect_backends {
                    return;
                }
                let expected_gen = session_gen_for_loop.load(std::sync::atomic::Ordering::SeqCst);
                let gen_ref = Arc::clone(&session_gen_for_loop);
                let active_slot = Arc::clone(&active_backend_for_loop);
                let parked_slot = Arc::clone(&parked_main_for_loop);
                let br_slot = Arc::clone(&active_breakouts_for_loop);
                let polls_slot = Arc::clone(&active_polls_for_loop);
                let br_task_slot = Arc::clone(&breakout_task_for_loop);
                let main_task_slot = Arc::clone(&main_task_for_loop);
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
                    if gen_ref.load(std::sync::atomic::Ordering::SeqCst) != expected_gen {
                        return;
                    }
                    in_br_slot.store(false, std::sync::atomic::Ordering::SeqCst);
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
                    msis_slot.lock().await.clear();
                    labels_slot.lock().await.clear();
                    *br_slot.lock().await = None;
                    *polls_slot.lock().await = None;
                    if gen_ref.load(std::sync::atomic::Ordering::SeqCst) != expected_gen {
                        return;
                    }
                    if let Some(mut act) = active_slot.lock().await.take() {
                        let _ = act.leave().await;
                    }
                    if let Some(mut main_b) = parked_slot.lock().await.take() {
                        let _ = main_b.leave().await;
                    }
                    if gen_ref.load(std::sync::atomic::Ordering::SeqCst) == expected_gen {
                        let _ = client_slot.lock().await.leave().await;
                    }
                });
            };
            let latest_presentation: Rc<RefCell<Option<conflux_core::PresentationSlide>>> =
                Rc::new(RefCell::new(None));
            let presentation_render_pending = Rc::new(std::cell::Cell::new(false));
            while let Ok(msg) = ui_rx.recv().await {
                match msg {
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
                        }
                        chat_recipient_row_for_loop.set_visible(caps.private_chat);
                        mod_controls_bar_for_loop.set_visible(caps.moderator_controls);
                        can_moderate_for_loop.set(caps.moderator_controls);
                        can_wb_draw_for_loop.set(caps.whiteboard_draw);
                        wb_draw_bar_for_loop.set_visible(
                            caps.whiteboard_draw && active_slide_for_loop.borrow().is_some(),
                        );
                        reactions_btn_for_loop.set_visible(caps.reactions);
                        hide_wb_check_for_loop.set_visible(caps.presentation_view);
                        breakouts_dock_for_loop.set_visible(caps.breakout_rooms);
                        breakout_controls_for_loop.set_visible(caps.breakout_control);
                        polls_dock_for_loop.set_visible(caps.polls);
                        poll_controls_for_loop.set_visible(caps.polls && caps.breakout_control);
                        raise_hand_for_loop.set_visible(caps.raise_hand);
                        if !caps.breakout_rooms {
                            breakout_banner_for_loop.set_visible(false);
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
                                set_header_status(
                                    &status_pill,
                                    &status_dot,
                                    &status_badge,
                                    StatusKind::Waiting,
                                    "Connecting…",
                                    "Connecting to meeting",
                                );
                            }
                            ConferenceState::InLobby => {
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
                                let was_lobby =
                                    stack.visible_child_name().as_deref() == Some("lobby");
                                stack.set_visible_child_name("meeting");
                                layout_btn_for_loop.set_visible(true);
                                {
                                    let mut m = media.borrow_mut();
                                    m.prejoin_video = None;
                                    m.mic_monitor = None;
                                    if m.connected_since.is_none() {
                                        m.connected_since = Some(std::time::Instant::now());
                                    }
                                }
                                set_header_status(
                                    &status_pill,
                                    &status_dot,
                                    &status_badge,
                                    StatusKind::Live,
                                    "00:00",
                                    "Connected to meeting",
                                );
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
                                cleanup_session_on_exit(true);
                                stack.set_visible_child_name("join");
                                layout_btn_for_loop.set_visible(false);
                                protocol_badge_for_loop.set_visible(false);
                                breakout_banner_for_loop.set_visible(false);
                                join_status.set_text(&format!("Entry denied: {reason}"));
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
                                if stack.visible_child_name().as_deref() != Some("join") {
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
                                    cleanup_session_on_exit(false);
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
                                cleanup_session_on_exit(true);
                                stack.set_visible_child_name("join");
                                layout_btn_for_loop.set_visible(false);
                                protocol_badge_for_loop.set_visible(false);
                                breakout_banner_for_loop.set_visible(false);
                                join_status.set_text(&format!("Connection failed: {err}"));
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
                            let local_name = name_entry_for_media.text().to_string();
                            let (added, count, unread) = {
                                let mut m = media.borrow_mut();
                                let already =
                                    m.roster_participants.iter().any(|(id, _)| id == &p.id);
                                if !already && !p.display_name.eq_ignore_ascii_case(&local_name) {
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
                                if settled && !p.display_name.eq_ignore_ascii_case(&local_name) {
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
                                if can_moderate_for_loop.get() {
                                    attach_moderator_menu(
                                        &row_widget,
                                        &p.id,
                                        p.in_lobby,
                                        &active_backend_for_loop,
                                        &rt_for_media,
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
                                    sidebar_for_loop.is_visible(),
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
                            let mut child = participants_list.first_child();
                            let mut found = false;
                            while let Some(w) = child {
                                let next = w.next_sibling();
                                let matches_id = w.widget_name() == p.id.as_str()
                                    || w.first_child()
                                        .is_some_and(|c| c.widget_name() == p.id.as_str());
                                if matches_id {
                                    if let Ok(lbr) = w.clone().downcast::<gtk4::ListBoxRow>() {
                                        lbr.set_child(Some(&make_participant_row(
                                            &p.display_name,
                                            &status_lbl,
                                        )));
                                    } else {
                                        participants_list.remove(&w);
                                        let row = gtk4::ListBoxRow::builder()
                                            .name(&p.id)
                                            .selectable(false)
                                            .activatable(false)
                                            .child(&make_participant_row(
                                                &p.display_name,
                                                &status_lbl,
                                            ))
                                            .build();
                                        participants_list.append(&row);
                                    }
                                    found = true;
                                    break;
                                }
                                child = next;
                            }
                            if !found {
                                let mut m = media.borrow_mut();
                                if !m.roster_participants.iter().any(|(id, _)| id == &p.id) {
                                    m.roster_participants
                                        .push((p.id.clone(), p.display_name.clone()));
                                    let row = gtk4::ListBoxRow::builder()
                                        .name(&p.id)
                                        .selectable(false)
                                        .activatable(false)
                                        .child(&make_participant_row(&p.display_name, &status_lbl))
                                        .build();
                                    participants_list.append(&row);
                                }
                            } else {
                                let mut m = media.borrow_mut();
                                if let Some(entry) =
                                    m.roster_participants.iter_mut().find(|(id, _)| id == &p.id)
                                {
                                    entry.1 = p.display_name.clone();
                                }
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
                            let local_name = name_entry_for_media.text().to_string();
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
                                m.raised_hands.remove(&id);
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
                                sidebar_for_loop.is_visible(),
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
                                let is_remote_presenter = !presenter_id.is_empty()
                                    && m.roster_participants
                                        .iter()
                                        .any(|(id, _)| id == &presenter_id);
                                m.remote_tiles
                                    .retain(|t| t.label != "Screen Share" && t.ssrc != 0x5353_0001);
                                if !is_remote_presenter {
                                    let was_rdp_sharing = m.screen_capture.take().is_some();
                                    let was_webrtc_sharing = m.screencast.take().is_some()
                                        || m.webrtc_screen_tx.take().is_some()
                                        || m.fake_screen_sharing;
                                    m.fake_screen_sharing = false;
                                    m.stop_screen_audio();
                                    was_rdp_sharing || was_webrtc_sharing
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
                                    sidebar_for_loop.is_visible(),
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
                            let local_name = name_entry_for_media.text().to_string();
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
                        ConferenceEvent::PresentationUpdated(slide) => {
                            *active_slide_for_loop.borrow_mut() = Some(slide.clone());
                            wb_draw_bar_for_loop.set_visible(can_wb_draw_for_loop.get());
                            // Latest-only coalescing so rapid whiteboard drag strokes never pile up
                            // redundant 3.68 MB Cairo rasterizations on the GTK main thread.
                            *latest_presentation.borrow_mut() = Some(slide);
                            if !presentation_render_pending.replace(true) {
                                let slot = Rc::clone(&latest_presentation);
                                let pending = Rc::clone(&presentation_render_pending);
                                let video_pic_p = video_picture.clone();
                                let stage_p = stage_container.clone();
                                let local_prev_p = local_preview_for_loop.clone();
                                let media_p = Rc::clone(&media);
                                let layout_btn_p = layout_btn_for_loop.clone();
                                glib::idle_add_local_once(move || {
                                    pending.set(false);
                                    let Some(slide) = slot.borrow_mut().take() else {
                                        return;
                                    };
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
                            wb_draw_bar_for_loop.set_visible(false);
                            *latest_presentation.borrow_mut() = None;
                            clear_slide_pixbuf_cache();
                            video_picture.set_paintable(None::<&gdk::Paintable>);
                            {
                                let mut m = media.borrow_mut();
                                m.rdp_active = false;
                                m.stage_is_whiteboard = false;
                                m.rdp_resolution = None;
                            }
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
                                    let rem_secs = room.remaining_secs.or(Some(room.duration_secs));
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
                                    let rt_br = Arc::clone(&rt_for_media);
                                    let tx_br = tx_for_media.clone();
                                    join_br_btn.connect_clicked(move |_| {
                                        let rid = rid.clone();
                                        let br_slot = Arc::clone(&br_slot);
                                        let tx_br = tx_br.clone();
                                        rt_br.spawn(async move {
                                            if let Some(ctrl) = br_slot.lock().await.clone() {
                                                match ctrl.join_room(&rid).await {
                                                    Ok(target) => {
                                                        let _ = tx_br
                                                            .send(UiMsg::SwitchToBreakoutRoom {
                                                                room_name: target.room_name,
                                                                join_url: target.join_url,
                                                            })
                                                            .await;
                                                    }
                                                    Err(e) => {
                                                        error!(error = %e, "Failed to join breakout room");
                                                    }
                                                }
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
                                    vote_btn.connect_clicked(move |_| {
                                        let pid = pid.clone();
                                        let polls_slot = Arc::clone(&polls_slot);
                                        rt_p.spawn(async move {
                                            if let Some(ctrl) = polls_slot.lock().await.clone()
                                                && let Err(e) = ctrl.vote(&pid, vec![oid]).await
                                            {
                                                error!(error = %e, "Failed to submit poll vote");
                                            }
                                        });
                                    });
                                    poll_options_for_loop.append(&vote_btn);
                                }
                                let on_polls = sidebar_for_loop.is_visible()
                                    && sidebar_stack_for_loop.visible_child_name().as_deref()
                                        == Some("polls");
                                if !poll.ended && !on_polls {
                                    set_dock_btn_state(
                                        &polls_dock_for_loop,
                                        "view-list-symbolic",
                                        "Polls •",
                                        DockStyle::Unread,
                                    );
                                }
                            } else {
                                *current_poll_id_for_loop.borrow_mut() = None;
                                poll_question_for_loop.set_text("No active poll");
                                poll_status_for_loop
                                    .set_text("Start a poll or wait for the presenter.");
                                set_dock_btn_state(
                                    &polls_dock_for_loop,
                                    "view-list-symbolic",
                                    "Polls",
                                    DockStyle::Normal,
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
                            }
                            chat_recipient_row_for_loop.set_visible(caps.private_chat);
                            mod_controls_bar_for_loop.set_visible(caps.moderator_controls);
                            can_moderate_for_loop.set(caps.moderator_controls);
                            can_wb_draw_for_loop.set(caps.whiteboard_draw);
                            wb_draw_bar_for_loop.set_visible(
                                caps.whiteboard_draw && active_slide_for_loop.borrow().is_some(),
                            );
                            reactions_btn_for_loop.set_visible(caps.reactions);
                            hide_wb_check_for_loop.set_visible(caps.presentation_view);
                            breakouts_dock_for_loop.set_visible(caps.breakout_rooms);
                            breakout_controls_for_loop.set_visible(caps.breakout_control);
                            polls_dock_for_loop.set_visible(caps.polls);
                            poll_controls_for_loop.set_visible(caps.polls && caps.breakout_control);
                            raise_hand_for_loop.set_visible(caps.raise_hand);
                        }
                        ConferenceEvent::LocalAudioMuted(muted) => {
                            if muted {
                                {
                                    let mut m = media.borrow_mut();
                                    m.ptt_active = false;
                                    if let Some(ref mic) = m.webrtc_mic {
                                        mic.set_muted(true);
                                    }
                                    // Use `sync_webrtc_server_mic_mute()` so `MixIntoMainAudio`
                                    // backends (CMS) preserve active desktop screen-share audio (`H3`).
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
                                    m.webrtc_media_started = true;
                                    true
                                } else {
                                    false
                                }
                            };
                            status_pill.set_tooltip_text(Some(&detail));
                            if start_webrtc {
                                let backend_slot = Arc::clone(&active_backend_for_loop);
                                let tx = tx_for_media.clone();
                                rt_for_media.spawn(async move {
                                    // Wait briefly if join() is still storing the newly-connected backend into active_slot
                                    let mut started = false;
                                    for _ in 0..80 {
                                        let guard = backend_slot.lock().await;
                                        if let Some(backend) = guard.as_ref() {
                                            match backend.start_webrtc_media().await {
                                                Ok(Some(bridge)) => {
                                                    let _ = tx.send(UiMsg::WebRtcMediaReady(bridge)).await;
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
                                    if !started {
                                        let _ = tx.send(UiMsg::WebRtcMediaFailed).await;
                                    }
                                });
                            }
                        }
                        ConferenceEvent::Error(err) => {
                            error!(%err, "Conference backend error");
                            let lower = err.to_ascii_lowercase();
                            if err.starts_with("Reconnecting") || lower.contains("reconnecting") {
                                set_header_status(
                                    &status_pill,
                                    &status_dot,
                                    &status_badge,
                                    StatusKind::Waiting,
                                    "Reconnecting…",
                                    &err,
                                );
                                dispatch_notification(
                                    &app_for_quit,
                                    &window_for_loop,
                                    &media,
                                    NotificationSound::ConnectionAlert,
                                    "conflux-connection",
                                    "Connection Interrupted",
                                    &err,
                                );
                            } else {
                                status_pill.set_tooltip_text(Some(&err));
                            }
                        }
                    },
                    UiMsg::ProbeResult(Ok(summary)) => join_status.set_text(&summary),
                    UiMsg::ProbeResult(Err(err)) => {
                        join_status.set_text(&format!("Probe failed: {err}"));
                    }
                    UiMsg::JoinError(err) => {
                        stack.set_visible_child_name("join");
                        protocol_badge_for_loop.set_visible(false);
                        protocol_badge_for_loop.set_text("");
                        media.borrow_mut().connected_since = None;
                        let main_task_slot = Arc::clone(&main_task_for_loop);
                        rt_for_media.spawn(async move {
                            if let Some(h) = main_task_slot.lock().await.take() {
                                h.abort();
                            }
                        });
                        set_header_status(
                            &status_pill,
                            &status_dot,
                            &status_badge,
                            StatusKind::Off,
                            "Error",
                            &err,
                        );
                        join_status.set_text(&format!("Join failed: {err}"));
                    }
                    UiMsg::MediaStatus(text) => {
                        media.borrow_mut().last_media_detail = text.clone();
                        status_pill.set_tooltip_text(Some(&text));
                    }
                    UiMsg::GalleryStreamAdded(stream) => {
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
                        // Snapshot live mute + camera state BEFORE `teardown_media` so switching to
                        // a breakout room never silently unmutes a muted microphone or loses an
                        // active webcam (`C2` privacy & UX fix)!
                        let (preserve_muted, preserve_cam) = {
                            let m = media.borrow();
                            let muted = m
                                .webrtc_mic
                                .as_ref()
                                .map_or(m.prejoin_join_muted, |w| w.is_muted());
                            let cam = m.webrtc_video_tx.is_some() || m.prejoin_cam_wanted;
                            (muted, cam)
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
                            m.prejoin_join_muted = preserve_muted;
                            m.prejoin_cam_wanted = preserve_cam;
                        }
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
                        let in_br_flag = Arc::clone(&in_breakout_for_loop);
                        let tx_br = tx_for_media.clone();
                        let display_name = name_entry_for_media.text().to_string();
                        rt_for_media.spawn(async move {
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
                            let registry = default_registry();
                            match registry.create_backend_for_url(&join_url) {
                                Ok(mut br_backend) => {
                                    let mut rx = br_backend.subscribe();
                                    let tx_ev = tx_br.clone();
                                    let flag = Arc::clone(&in_br_flag);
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
                                            if !flag.load(std::sync::atomic::Ordering::SeqCst) {
                                                break;
                                            }
                                            match ev {
                                                ConferenceEvent::StateChanged(ConferenceState::Connected) => {
                                                    saw_connected = true;
                                                    if tx_ev
                                                        .send(UiMsg::Conference(ConferenceEvent::StateChanged(
                                                            ConferenceState::Connected,
                                                        )))
                                                        .await
                                                        .is_err()
                                                    {
                                                        break;
                                                    }
                                                }
                                                ConferenceEvent::StateChanged(ConferenceState::Left)
                                                    if saw_connected =>
                                                {
                                                    let _ = tx_ev.send(UiMsg::ReturnToMainRoom).await;
                                                    break;
                                                }
                                                ConferenceEvent::StateChanged(
                                                    ConferenceState::Failed(_) | ConferenceState::Denied { .. },
                                                ) => {
                                                    let _ = tx_ev.send(UiMsg::ReturnToMainRoom).await;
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
                                                    if tx_ev.send(UiMsg::Conference(other)).await.is_err() {
                                                        break;
                                                    }
                                                }
                                            }
                                        }
                                    });
                                    *br_task_slot.lock().await = Some(fwd);
                                    if let Err(e) = br_backend.join(&join_url, &display_name).await {
                                        error!(error = %e, "Failed to connect to breakout room; returning to main room");
                                        let _ = tx_br.send(UiMsg::ReturnToMainRoom).await;
                                        return;
                                    }
                                    *active_slot.lock().await = Some(br_backend);
                                }
                                Err(e) => {
                                    error!(error = %e, "Unsupported breakout room URL; returning to main room");
                                    let _ = tx_br.send(UiMsg::ReturnToMainRoom).await;
                                }
                            }
                        });
                    }
                    UiMsg::ReturnToMainRoom => {
                        breakout_banner_for_loop.set_visible(false);
                        media.borrow_mut().breakout_active_name = None;
                        if !in_breakout_for_loop.swap(false, std::sync::atomic::Ordering::SeqCst) {
                            continue;
                        }
                        info!("Returning from breakout room to main room");
                        let (preserve_muted, preserve_cam) = {
                            let m = media.borrow();
                            let muted = m
                                .webrtc_mic
                                .as_ref()
                                .map_or(m.prejoin_join_muted, |w| w.is_muted());
                            let cam = m.webrtc_video_tx.is_some() || m.prejoin_cam_wanted;
                            (muted, cam)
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
                        // Keep `webrtc_media_started = true` and restore live mute + camera state (`C2`)
                        {
                            let mut m = media.borrow_mut();
                            m.webrtc_media_started = true;
                            m.prejoin_join_muted = preserve_muted;
                            m.prejoin_cam_wanted = preserve_cam;
                        }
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
                        let active_slot = Arc::clone(&active_backend_for_loop);
                        let parked_slot = Arc::clone(&parked_main_for_loop);
                        let br_task_slot = Arc::clone(&breakout_task_for_loop);
                        let br_ctrl_slot = Arc::clone(&active_breakouts_for_loop);
                        let tx_ret = tx_for_media.clone();
                        rt_for_media.spawn(async move {
                            if let Some(h) = br_task_slot.lock().await.take() {
                                h.abort();
                            }
                            if let Some(mut br_backend) = active_slot.lock().await.take() {
                                let _ = br_backend.leave().await;
                            }
                            if let Some(main_backend) = parked_slot.lock().await.take() {
                                for p in main_backend.participants().await {
                                    let _ = tx_ret
                                        .send(UiMsg::Conference(ConferenceEvent::ParticipantJoined(p)))
                                        .await;
                                }
                                if let Some(pres) = main_backend.presentation()
                                    && let Ok(Some(slide)) = pres.current_slide().await
                                {
                                    let _ = tx_ret
                                        .send(UiMsg::Conference(ConferenceEvent::PresentationUpdated(slide)))
                                        .await;
                                }
                                let mut media_res = main_backend.start_webrtc_media().await;
                                if media_res.is_err() {
                                    tokio::time::sleep(std::time::Duration::from_millis(400)).await;
                                    media_res = main_backend.start_webrtc_media().await;
                                }
                                match media_res {
                                    Ok(Some(bridge)) => {
                                        let _ = tx_ret.send(UiMsg::WebRtcMediaReady(bridge)).await;
                                    }
                                    Ok(None) => {
                                        let _ = tx_ret.send(UiMsg::WebRtcMediaFailed).await;
                                    }
                                    Err(e) => {
                                        tracing::warn!(error = %e, "Failed to restart main-room media after returning from breakout");
                                        let _ = tx_ret.send(UiMsg::WebRtcMediaFailed).await;
                                    }
                                }
                                *active_slot.lock().await = Some(main_backend);
                            }
                            if let Some(ctrl) = br_ctrl_slot.lock().await.clone() {
                                let _ = ctrl.leave_room().await;
                            }
                        });
                    }
                    UiMsg::WebRtcMediaReady(mut bridge) => {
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
                        match WebRtcMicSender::start_with_dsp(
                            bridge.outbound_tx.clone(),
                            mic_dev.as_deref(),
                            join_muted,
                            audio_dsp_handle,
                            Some(&echo_probe),
                        ) {
                            Ok(mic) => {
                                media.borrow_mut().webrtc_mic = Some(mic);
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
                            }
                            Err(e) => {
                                error!(error = %e, "Failed to start WebRTC Opus mic sender");
                            }
                        }
                        let _ = bridge
                            .cmd_tx
                            .try_send(conflux_core::WebRtcMediaCommand::SetMicMuted(join_muted));

                        let initial_codec = *bridge.negotiated_video_codec.borrow();
                        let initial_sim_rids = bridge.negotiated_simulcast_rids.borrow().clone();
                        let mut codec_rx = bridge.negotiated_video_codec.clone();
                        let mut sim_rids_rx = bridge.negotiated_simulcast_rids.clone();
                        let mut cur_spk_dev = spk_dev;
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
                                    }
                                    Ok(()) = codec_rx.changed() => {
                                        let next_codec = *codec_rx.borrow_and_update();
                                        let _ = tx_gal.send(UiMsg::WebRtcVideoCodecChanged(next_codec)).await;
                                    }
                                    Ok(()) = sim_rids_rx.changed() => {
                                        let next_rids = sim_rids_rx.borrow_and_update().clone();
                                        let _ = tx_gal.send(UiMsg::WebRtcSimulcastChanged(next_rids)).await;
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
                                                    if let Some((ssrc, _tile)) = video_tiles.remove(&sample.mid) {
                                                        let _ = tx_gal
                                                            .send(UiMsg::GalleryStreamRemoved(ssrc))
                                                            .await;
                                                    }
                                                    continue;
                                                }
                                                if !video_tiles.contains_key(&sample.mid) {
                                                    match WebRtcVideoDecoderTile::start(&sample.codec) {
                                                        Ok(tile) => {
                                                            let is_ss = sample.mid == "screenshare";
                                                            let ssrc = if is_ss {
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
                                                            let _ = tx_gal
                                                                .send(UiMsg::GalleryStreamLabeledAdded {
                                                                    stream: RemoteVideoStream {
                                                                        ssrc,
                                                                        sink: tile.sink_element().clone(),
                                                                    },
                                                                    mid: Some(sample.mid.clone()),
                                                                    label,
                                                                })
                                                                .await;
                                                            video_tiles.insert(sample.mid.clone(), (ssrc, tile));
                                                        }
                                                        Err(e) => {
                                                            error!(
                                                                mid = %sample.mid,
                                                                codec = %sample.codec,
                                                                error = %e,
                                                                "Failed to start WebRTC video decoder tile"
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
                                        if tx_spk.send(UiMsg::WebRtcSpeakers(ids)).await.is_err() {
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
                            e2ee_badge_for_loop.set_visible(e2ee_active);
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
                    UiMsg::WebRtcMediaFailed => {
                        media.borrow_mut().webrtc_media_started = false;
                    }
                    UiMsg::WebRtcSimulcastChanged(next_rids) => {
                        let mut m = media.borrow_mut();
                        if m.webrtc_simulcast_rids != next_rids {
                            m.webrtc_simulcast_rids = next_rids;
                            if m.webrtc_video_tx.is_some() {
                                hot_switch_camera_device(
                                    &mut m,
                                    &local_preview_pic_for_loop,
                                    &local_preview_for_loop,
                                );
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
                            {
                                hot_switch_camera_device(
                                    &mut m,
                                    &local_preview_pic_for_loop,
                                    &local_preview_for_loop,
                                );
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
                                        if let Some(ref kf) = m.webrtc_keyframe_flag {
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
                            let next_speaker = ids.first().and_then(|sid| {
                                m.roster_participants
                                    .iter()
                                    .find(|(id, _)| id == sid)
                                    .map(|(_, name)| name.clone())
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
                                    status_badge.set_text("Screen Capture Failed");
                                }
                            }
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
                                status_badge.set_text("Screen Capture Failed");
                            }
                        }
                    }
                    UiMsg::ScreenCastReady(Err(err)) => {
                        error!(error = %err, "Wayland ScreenCast failed");
                        status_badge.set_text("Screen share cancelled");
                    }
                    UiMsg::Meeting(ev) => match ev {
                        MeetingEvent::StateChanged(st) => match st {
                            MeetingState::Resolving => {
                                set_header_status(
                                    &status_pill,
                                    &status_dot,
                                    &status_badge,
                                    StatusKind::Waiting,
                                    "Resolving...",
                                    "Resolving meeting URL",
                                );
                            }
                            MeetingState::Joining => {
                                set_header_status(
                                    &status_pill,
                                    &status_dot,
                                    &status_badge,
                                    StatusKind::Waiting,
                                    "Joining...",
                                    "Authenticating with meeting server",
                                );
                            }
                            MeetingState::InLobby { message } => {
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
                                let was_lobby = {
                                    let mut m = media.borrow_mut();
                                    let was_in_lobby =
                                        stack.visible_child_name().as_deref() == Some("lobby");
                                    m.prejoin_video = None;
                                    m.mic_monitor = None;
                                    m.last_media_detail = "Connected to meeting".into();
                                    if m.connected_since.is_none() {
                                        m.connected_since = Some(std::time::Instant::now());
                                    }
                                    was_in_lobby
                                };
                                set_header_status(
                                    &status_pill,
                                    &status_dot,
                                    &status_badge,
                                    StatusKind::Live,
                                    "00:00",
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
                                cleanup_session_on_exit(true);
                                set_header_status(
                                    &status_pill,
                                    &status_dot,
                                    &status_badge,
                                    StatusKind::Off,
                                    "Denied",
                                    &reason,
                                );
                                join_status.set_text(&format!("Lobby denied: {reason}"));
                                stack.set_visible_child_name("join");
                            }
                            MeetingState::Left => {
                                if stack.visible_child_name().as_deref() != Some("join") {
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
                                    cleanup_session_on_exit(false);
                                    set_header_status(
                                        &status_pill,
                                        &status_dot,
                                        &status_badge,
                                        StatusKind::Off,
                                        "Ready",
                                        "Not connected to a meeting",
                                    );
                                    stack.set_visible_child_name("join");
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
                                cleanup_session_on_exit(true);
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
                            let local_name = name_entry_for_media.text().to_string();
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
                            let local_name = name_entry_for_media.text().to_string();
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
                            let local_name = name_entry_for_media.text().to_string();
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
                            let local_name = name_entry_for_media.text().to_string();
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
                                let sidebar_open = show_sidebar_for_loop.is_active();
                                let on_chat_tab =
                                    sidebar_stack_for_loop.visible_child_name().as_deref()
                                        == Some("chat");
                                if !sidebar_open || !on_chat_tab {
                                    let (count, unread) = {
                                        let mut m = media.borrow_mut();
                                        m.unread_chat_count += 1;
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
                                        sidebar_open,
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
                                            .send(UiMsg::SrtpAudioReady {
                                                local_rx_port: a.local_rx_port,
                                                remote_tx_port: a.remote_tx_port,
                                                remote_key: a.remote_key,
                                            })
                                            .await;
                                    }
                                    if let Some(v) = res.video {
                                        let _ = tx
                                            .send(UiMsg::SrtpVideoReady {
                                                local_rx_port: v.local_rx_port,
                                                remote_tx_port: v.remote_tx_port,
                                                remote_key: v.remote_key,
                                                payload_type: v.payload_type,
                                                video_quality: res.video_quality,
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
                            let local_name = name_entry_for_media.text().to_string();
                            let remote_takeover = {
                                let m = media.borrow();
                                (m.screencast.is_some() || m.screen_capture.is_some())
                                    && !presenter_name.eq_ignore_ascii_case(&local_name)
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
                            if err.starts_with("Reconnecting") {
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
            rt_c.spawn(async move {
                if let Some(backend) = backend_slot.lock().await.as_ref()
                    && let Err(e) = backend.set_raise_hand(next).await
                {
                    error!(error = %e, "Failed to toggle raise hand");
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
                    set_dock_btn_state(
                        &polls_btn_c,
                        "view-list-symbolic",
                        &tr("dock.polls"),
                        DockStyle::Normal,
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
        breakout_create_btn.connect_clicked(move |_| {
            let room_count = count_spin.value_as_int().clamp(1, 24) as u32;
            let duration_minutes = media_br
                .borrow()
                .settings
                .breakout_default_minutes
                .clamp(1, 180);
            let br_slot = Arc::clone(&br_slot);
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
                }
            });
        });
    }
    {
        let br_slot = Arc::clone(&active_breakouts);
        let rt_c = Arc::clone(&rt);
        breakout_close_all_btn.connect_clicked(move |_| {
            let br_slot = Arc::clone(&br_slot);
            rt_c.spawn(async move {
                if let Some(ctrl) = br_slot.lock().await.clone()
                    && let Err(e) = ctrl.close_all_rooms().await
                {
                    error!(error = %e, "Failed to close breakout rooms");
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
                }
            });
        });
    }
    {
        let br_slot = Arc::clone(&active_breakouts);
        let entry = breakout_broadcast_entry.clone();
        let rt_c = Arc::clone(&rt);
        breakout_broadcast_btn.connect_clicked(move |_| {
            let msg = entry.text().to_string();
            if msg.trim().is_empty() {
                return;
            }
            entry.set_text("");
            let br_slot = Arc::clone(&br_slot);
            rt_c.spawn(async move {
                if let Some(ctrl) = br_slot.lock().await.clone()
                    && let Err(e) = ctrl.send_broadcast_message(&msg).await
                {
                    error!(error = %e, "Failed to broadcast to breakouts");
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
            rt_c.spawn(async move {
                if let Some(ctrl) = polls_slot.lock().await.clone()
                    && let Err(e) = ctrl
                        .create_poll(&question, vec!["Yes".into(), "No".into()])
                        .await
                {
                    error!(error = %e, "Failed to start poll");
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
        let rt_c = Arc::clone(&rt);
        poll_publish_btn.connect_clicked(move |_| {
            let Some(pid) = poll_id_ref.borrow().clone() else {
                return;
            };
            let polls_slot = Arc::clone(&polls_slot);
            rt_c.spawn(async move {
                if let Some(ctrl) = polls_slot.lock().await.clone()
                    && let Err(e) = ctrl.publish_results(&pid).await
                {
                    error!(error = %e, "Failed to publish poll results");
                }
            });
        });
    }
    {
        let polls_slot = Arc::clone(&active_polls);
        let rt_c = Arc::clone(&rt);
        poll_cancel_btn.connect_clicked(move |_| {
            let polls_slot = Arc::clone(&polls_slot);
            rt_c.spawn(async move {
                if let Some(ctrl) = polls_slot.lock().await.clone()
                    && let Err(e) = ctrl.cancel_poll().await
                {
                    error!(error = %e, "Failed to end poll");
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
            let url = url_entry.text().to_string();
            if url.trim().is_empty() {
                join_status_p.set_text("Please enter a meeting link first.");
                url_entry.grab_focus();
                return;
            }
            let client = Arc::clone(&client);
            let tx = tx.clone();
            rt.spawn(async move {
                let registry = default_registry();
                if let Some(provider) = registry.detect(&url)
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
        let rt = Arc::clone(&rt);
        let url_entry = url_entry.clone();
        let recent_box_j = recent_box.clone();
        let recent_btn_j = recent_btn.clone();
        let recent_pop_j = recent_popover.clone();
        let name_entry = name_entry.clone();
        let join_status_j = join_status.clone();
        let e2ee_entry_j = e2ee_entry.clone();
        let prejoin_mic_test_j = prejoin_mic_test_btn.clone();
        let prejoin_mic_bar_j = prejoin_mic_bar.clone();
        let rebuild_rooms_j = Rc::clone(&rebuild_rooms);
        let media_join = Rc::clone(&media);
        let tx = ui_tx.clone();
        join_btn.connect_clicked(move |_| {
            let url = url_entry.text().to_string();
            if url.trim().is_empty() {
                join_status_j.set_text("Please enter a meeting link first.");
                url_entry.grab_focus();
                return;
            }
            join_status_j.set_text(&tr("app.status.joining"));
            session_gen_join.fetch_add(1, std::sync::atomic::Ordering::SeqCst);
            let name = name_entry.text().to_string();
            let e2ee_pass = e2ee_entry_j.text();
            conflux_media::set_global_e2ee_passphrase(if e2ee_pass.trim().is_empty() {
                None
            } else {
                Some(e2ee_pass.to_string())
            });
            prejoin_mic_test_j.set_label(&tr("prejoin.mic_test"));
            prejoin_mic_bar_j.set_fraction(0.0);
            let safe_url = redact_url_secrets(&url);
            info!(url = %safe_url, %name, "Join button clicked");
            let updated_recent = {
                let mut m = media_join.borrow_mut();
                m.prejoin_video = None;
                m.mic_monitor = None;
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
                in_br_flag.store(false, std::sync::atomic::Ordering::SeqCst);
                if let Some(prev) = main_task_slot.lock().await.take() {
                    prev.abort();
                }
                if let Some(mut prev_b) = backend_slot.lock().await.take() {
                    let _ = prev_b.leave().await;
                }
                let registry = default_registry();
                if let Some(provider) = registry.detect(&url)
                    && provider.protocol_id() != "sfb"
                {
                    let safe_url = redact_url_secrets(&url);
                    info!(protocol = provider.protocol_id(), url = %safe_url, "Joining via detected conference backend");
                    match provider.create_backend() {
                        Ok(mut backend) => {
                            let caps = backend.capabilities();
                            let _ = tx.send(UiMsg::CapabilitiesUpdated(caps)).await;
                            let _ = tx
                                .send(UiMsg::ProtocolBadge(provider.display_name().to_string()))
                                .await;
                            let mut rx = backend.subscribe();
                            let tx_ev = tx.clone();
                            let in_br_ev = Arc::clone(&in_br_flag);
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
                                    if in_br_ev.load(std::sync::atomic::Ordering::SeqCst) {
                                        match ev {
                                            ConferenceEvent::BreakoutRoomsUpdated(rooms) => {
                                                let empty = rooms.is_empty();
                                                if tx_ev
                                                    .send(UiMsg::Conference(ConferenceEvent::BreakoutRoomsUpdated(rooms)))
                                                    .await
                                                    .is_err()
                                                {
                                                    break;
                                                }
                                                if empty {
                                                    let _ = tx_ev.send(UiMsg::ReturnToMainRoom).await;
                                                }
                                            }
                                            ConferenceEvent::BreakoutRoomLeft => {
                                                let _ = tx_ev.send(UiMsg::ReturnToMainRoom).await;
                                            }
                                            _ => {}
                                        }
                                        continue;
                                    }
                                    if tx_ev.send(UiMsg::Conference(ev)).await.is_err() {
                                        break;
                                    }
                                }
                            });
                            *main_task_slot.lock().await = Some(fwd_handle);
                            if let Err(e) = backend.join(&url, &name).await {
                                error!(error = %e, "Conference backend join failed");
                                let _ = tx.send(UiMsg::JoinError(e.to_string())).await;
                                return;
                            }
                            *breakouts_slot.lock().await = backend.breakouts();
                            *polls_slot.lock().await = backend.polls();
                            *backend_slot.lock().await = Some(backend);
                        }
                        Err(e) => {
                            error!(error = %e, "Conference backend creation failed");
                            let _ = tx.send(UiMsg::JoinError(e.to_string())).await;
                        }
                    }
                    return;
                }
                *backend_slot.lock().await = None;
                *breakouts_slot.lock().await = None;
                *polls_slot.lock().await = None;
                let _ = tx
                    .send(UiMsg::ProtocolBadge("SfB 2019 · SRTP".to_string()))
                    .await;
                let _ = tx.send(UiMsg::CapabilitiesUpdated(conflux_core::sfb_backend::sfb_capabilities())).await;
                let mut guard = client.lock().await;
                if let Err(e) = guard.join(&url, &name).await {
                    let _ = tx.send(UiMsg::JoinError(e.to_string())).await;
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
            chat_buf_for_send.set_text("");
            let selected_recipient_id = {
                let idx = chat_dd_for_send.selected() as usize;
                chat_recips_for_send
                    .borrow()
                    .get(idx)
                    .and_then(|(id, _)| id.clone())
            };
            let client = Arc::clone(&client);
            let backend_slot = Arc::clone(&backend_slot);
            rt_chat.spawn(async move {
                if let Some(backend) = backend_slot.lock().await.as_ref() {
                    let res = if let Some(ref rec_id) = selected_recipient_id {
                        backend.send_private_chat(rec_id, &text).await
                    } else {
                        backend.send_chat(&text).await
                    };
                    if let Err(e) = res {
                        error!(error = %e, "Failed to send chat via backend");
                    }
                    return;
                }
                let guard = client.lock().await;
                if let Err(e) = guard.send_chat(&text).await {
                    error!(error = %e, "Failed to send chat");
                }
            });
        };
        let send_click = send_action.clone();
        chat_send_btn.connect_clicked(move |_| send_click());

        // Wire quick emoji reaction popover buttons (auto-dismiss popover after selection)
        for (emoji, btn) in reaction_buttons {
            let backend_r = Arc::clone(&active_backend);
            let rt_r = Arc::clone(&rt);
            let reactions_pop_btn = reactions_btn.clone();
            btn.connect_clicked(move |_| {
                reactions_pop_btn.popdown();
                let b = Arc::clone(&backend_r);
                let em = emoji.clone();
                rt_r.spawn(async move {
                    if let Some(backend) = b.lock().await.as_ref()
                        && let Err(e) = backend.send_reaction(&em).await
                    {
                        error!(error = %e, "Failed to send reaction");
                    }
                });
            });
        }

        // Wire Moderator "Mute All" button
        {
            let backend_m = Arc::clone(&active_backend);
            let rt_m = Arc::clone(&rt);
            mod_mute_all_btn.connect_clicked(move |_| {
                let b = Arc::clone(&backend_m);
                rt_m.spawn(async move {
                    if let Some(backend) = b.lock().await.as_ref()
                        && let Some(mod_ctl) = backend.moderation()
                        && let Err(e) = mod_ctl.mute_all(true).await
                    {
                        error!(error = %e, "Moderator mute_all failed");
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
                    rt_clear.spawn(async move {
                        if let Some(backend) = b.lock().await.as_ref()
                            && let Some(wb) = backend.whiteboard()
                            && let Err(e) = wb.delete_annotations(&page_id, ids).await
                        {
                            error!(error = %e, "Failed to clear whiteboard annotations");
                        }
                    });
                }
            });

            let drag = gtk4::GestureDrag::new();
            let stroke_pts: Rc<RefCell<Vec<(f64, f64)>>> = Rc::new(RefCell::new(Vec::new()));
            let stroke_origin: Rc<RefCell<(f64, f64)>> = Rc::new(RefCell::new((0.0, 0.0)));
            let draw_toggle_b = wb_draw_toggle_btn.clone();
            let vid_pic_b = video_picture.clone();
            let pts_begin = Rc::clone(&stroke_pts);
            let orig_begin = Rc::clone(&stroke_origin);
            drag.connect_drag_begin(move |_, sx, sy| {
                pts_begin.borrow_mut().clear();
                if !draw_toggle_b.is_active() {
                    return;
                }
                let w = vid_pic_b.width().max(1) as f64;
                let h = vid_pic_b.height().max(1) as f64;
                *orig_begin.borrow_mut() = (sx, sy);
                pts_begin
                    .borrow_mut()
                    .push(((sx / w).clamp(0.0, 1.0), (sy / h).clamp(0.0, 1.0)));
            });
            let draw_toggle_u = wb_draw_toggle_btn.clone();
            let vid_pic_u = video_picture.clone();
            let pts_upd = Rc::clone(&stroke_pts);
            let orig_upd = Rc::clone(&stroke_origin);
            drag.connect_drag_update(move |_, ox, oy| {
                if !draw_toggle_u.is_active() {
                    return;
                }
                let (sx, sy) = *orig_upd.borrow();
                let w = vid_pic_u.width().max(1) as f64;
                let h = vid_pic_u.height().max(1) as f64;
                let mut pts = pts_upd.borrow_mut();
                if pts.len() < 512 {
                    pts.push((
                        ((sx + ox) / w).clamp(0.0, 1.0),
                        ((sy + oy) / h).clamp(0.0, 1.0),
                    ));
                }
            });
            let draw_toggle_e = wb_draw_toggle_btn.clone();
            let slide_end = Rc::clone(&active_slide_for_draw);
            let pts_end = Rc::clone(&stroke_pts);
            let color_idx_end = Rc::clone(&wb_color_idx);
            let backend_draw = Arc::clone(&active_backend);
            let rt_draw = Arc::clone(&rt);
            drag.connect_drag_end(move |_, _, _| {
                if !draw_toggle_e.is_active() {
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
                rt_draw.spawn(async move {
                    if let Some(backend) = b.lock().await.as_ref()
                        && let Some(wb) = backend.whiteboard()
                        && let Err(e) = wb.submit_annotation(&page_id, shape).await
                    {
                        error!(error = %e, "Failed to submit whiteboard drawing stroke");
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
        mic_btn.connect_clicked(move |_| {
            let mut m = media.borrow_mut();
            m.ptt_active = false;
            if let Some(wmic) = m.webrtc_mic.as_ref() {
                let next = !wmic.is_muted();
                wmic.set_muted(next);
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
        let video_picture = video_picture.clone();
        let stage_container = stage_container.clone();
        let layout_btn = layout_btn.clone();
        let local_preview_picture = local_preview_picture.clone();
        let local_preview_frame = local_preview_frame.clone();
        test_video_btn.connect_clicked(move |_| {
            {
                let mut m = media.borrow_mut();
                if let Some(v_tx_port) = m.video_tx_port {
                    let vcfg = SrtpEndpointConfig {
                        local_bind_port: 0,
                        remote_host: "127.0.0.1".into(),
                        remote_port: v_tx_port,
                        local_key: m.local_video_srtp_key.raw,
                        remote_key: m.local_video_srtp_key.raw,
                    };
                    match SrtpVideoSender::new_test_pattern_with_preview(
                        &vcfg,
                        m.video_payload_type,
                        "smpte",
                        true,
                    ) {
                        Ok(tx) => {
                            if let Some(sink) = tx.preview_sink_element() {
                                let paintable = sink.property::<gdk::Paintable>("paintable");
                                local_preview_picture.set_paintable(Some(&paintable));
                                local_preview_frame.set_visible(!m.hide_self_view);
                            }
                            if let Err(e) = tx.start() {
                                error!(error = %e, "Failed to start live SRTP test video");
                                local_preview_picture.set_paintable(None::<&gdk::Paintable>);
                                local_preview_frame.set_visible(false);
                            } else {
                                info!("Started live SRTP SMPTE test video sender");
                                m.srtp_video_tx = Some(tx);
                                return;
                            }
                        }
                        Err(e) => error!(error = %e, "SRTP test video init failed"),
                    }
                }
                match VideoPipeline::new(VideoSource::TestPattern) {
                    Ok(vp) => {
                        let paintable = vp.sink_element().property::<gdk::Paintable>("paintable");
                        video_picture.set_paintable(Some(&paintable));
                        if let Err(e) = vp.start() {
                            error!(error = %e, "Failed to start test video");
                        } else {
                            info!("Started GStreamer gtk4paintablesink test video");
                            m.video = Some(vp);
                            m.rdp_active = true;
                        }
                    }
                    Err(e) => error!(error = %e, "Failed to create test video pipeline"),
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
        let rt = Arc::clone(&rt);
        let tx = ui_tx.clone();
        let media = Rc::clone(&media);
        let client = Arc::clone(&client);
        let offer_slot = Arc::clone(&app_sharing_offer);
        let share_btn_clone = share_btn.clone();
        let presenter_dock_share = presenter_dock_btn.clone();
        let sharer_rx_share = Arc::clone(&sharer_frame_rx);
        let status_pill_share = status_pill.clone();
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
                    m.rdp_active = false;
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
            let tx = tx.clone();
            rt.spawn(async move {
                let res = request_wayland_screencast()
                    .await
                    .map_err(|e| e.to_string());
                let _ = tx.send(UiMsg::ScreenCastReady(res)).await;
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
        btn.connect_clicked(move |_| {
            stack.set_visible_child_name("join");
            layout_btn.set_visible(false);
            protocol_badge.set_visible(false);
            protocol_badge.set_text("");
            e2ee_badge_leave.set_visible(false);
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
                "Camera Off",
                DockStyle::Danger,
            );
            test_mic_btn.set_label(&tr("settings.test_mic"));
            rebuild_rooms_leave();
            *current_poll_id.borrow_mut() = None;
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
                m.audio = None;
                m.srtp_audio = None;
                m.srtp_video_tx = None;
                m.srtp_video_rx = None;
                m.remote_tiles.clear();
                m.last_viewport_reports.clear();
                m.roster_participants.clear();
                m.pinned_ssrcs.clear();
                m.raised_hands.clear();
                m.layout_mode = LayoutMode::Gallery;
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
                m.stop_screen_audio();
                m.webrtc_speaker_dev_tx = None;
                m.webrtc_speaker_muted
                    .store(false, std::sync::atomic::Ordering::Relaxed);
                m.webrtc_media_started = false;
                m.prejoin_cam_wanted = false;
                m.screen_popped_out = false;
                m.breakout_timers.clear();
                m.breakout_active_name = None;
                m.breakout_active_deadline = None;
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
            prog_layout_leave.set(true);
            gallery_mode_btn.set_active(true);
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
        let nice_close = Arc::clone(&nice_ice);
        let settings_win_close = settings_window.clone();
        let ui_tx_close = ui_tx.clone();
        let rt = Arc::clone(&rt);
        let media = Rc::clone(&media);
        window.connect_close_request(move |_| {
            // Closing `ui_tx` immediately terminates the `glib::spawn_future_local` event loop
            // so `window`, `stack`, `media`, and all GLib timers drop cleanly on window close.
            ui_tx_close.close();
            clear_slide_pixbuf_cache();
            let (popout_to_close, pw_to_destroy) = {
                let mut m = media.borrow_mut();
                m.audio = None;
                m.srtp_audio = None;
                m.srtp_video_tx = None;
                m.srtp_video_rx = None;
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
            if let Some(w) = popout_to_close {
                w.set_child(None::<&gtk4::Widget>);
                w.destroy();
            }
            let c = Arc::clone(&client);
            let b = Arc::clone(&backend_slot);
            let p = Arc::clone(&parked_slot);
            let mt = Arc::clone(&main_task_close);
            let bt = Arc::clone(&br_task_close);
            let vt = Arc::clone(&vsr_task_close);
            let ni = Arc::clone(&nice_close);
            rt.block_on(async move {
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
                let _ = tokio::time::timeout(std::time::Duration::from_secs(2), async move {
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
        let e2ee_entry_t = e2ee_entry.clone();
        let e2ee_hint_t = e2ee_active_hint.clone();
        let diag_hud_chk_t = diagnostics_hud_check.clone();
        let diag_hud_t = diagnostics_hud.clone();
        let diag_hud_close_t = diagnostics_hud_close_btn.clone();
        let url_entry_t = url_entry.clone();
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
            if settings_stack_t.visible_child_name().as_deref() != Some("devices") {
                fail("Settings dialog did not default to Audio & Video tab");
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
            e2ee_entry_t.set_text("e2e-sframe-secret");
            tick().await;
            if !e2ee_hint_t.is_visible()
                || conflux_media::global_e2ee_passphrase().as_deref() != Some("e2e-sframe-secret")
            {
                fail("Green Room E2EE passphrase entry did not activate E2EE state & hint");
            }
            e2ee_entry_t.set_text("");
            tick().await;
            if e2ee_hint_t.is_visible() || conflux_media::global_e2ee_passphrase().is_some() {
                fail("Clearing E2EE passphrase entry did not deactivate E2EE state & hint");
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

            settings_stack_t.set_visible_child_name("devices");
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
                    fail(
                        "Standalone LiveKit simultaneous webcam + screen share + screen audio + Presenter Companion failed in GTK4 UI",
                    );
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
                        Some("meeting") => break,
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
        let window_s = window.clone();
        let settings_window_s = settings_window.clone();
        let settings_stack_s = settings_stack.clone();
        let bg_office_s = bg_office_radio.clone();
        let stack_s = stack.clone();
        let status_pill_s = status_pill.clone();
        let status_dot_s = status_dot.clone();
        let status_badge_s = status_badge.clone();
        let url_entry_s = url_entry.clone();
        let name_entry_s = name_entry.clone();
        let prejoin_pic_s = prejoin_picture.clone();
        let prejoin_ph_s = prejoin_placeholder.clone();
        let prejoin_cam_s = prejoin_cam_btn.clone();
        let prejoin_mic_bar_s = prejoin_mic_bar.clone();
        let prejoin_bg_dd_s = prejoin_bg_dropdown.clone();
        let host_hint_s = host_name_hint.clone();
        let save_dlg_win_s = save_room_dialog.window.clone();
        let save_dlg_name_s = save_room_dialog.name_entry.clone();
        let save_dlg_url_s = save_room_dialog.url_entry.clone();
        let save_dlg_tags_s = save_room_dialog.tags_entry.clone();
        let rebuild_rooms_s = Rc::clone(&rebuild_rooms);
        let participants_list_s = participants_list.clone();
        let mod_controls_s = mod_controls_bar.clone();
        let chat_list_s = chat_list.clone();
        let chat_recip_row_s = chat_recipient_row.clone();
        let typing_label_s = typing_label.clone();
        let stage_container_s = stage_container.clone();
        let video_picture_s = video_picture.clone();
        let local_preview_picture_s = local_preview_picture.clone();
        let local_preview_frame_s = local_preview_frame.clone();
        let layout_btn_s = layout_btn.clone();
        let gallery_btn_s = gallery_mode_btn.clone();
        let speaker_btn_s = speaker_mode_btn.clone();
        let top_strip_btn_s = top_strip_btn.clone();
        let side_by_side_btn_s = side_by_side_btn.clone();
        let focus_btn_s = focus_mode_btn.clone();
        let show_sidebar_s = show_sidebar_check.clone();
        let sidebar_s = sidebar.clone();
        let sidebar_title_s = sidebar_title.clone();
        let sidebar_stack_s = sidebar_stack.clone();
        let chat_dock_s = sidebar_dock_btn.clone();
        let people_dock_s = people_dock_btn.clone();
        let mic_btn_s = mic_btn.clone();
        let cam_btn_s = cam_btn.clone();
        let raise_hand_s = raise_hand_btn.clone();
        let reactions_btn_s = reactions_btn.clone();
        let wb_draw_bar_s = whiteboard_draw_bar.clone();
        let protocol_badge_s = protocol_badge.clone();
        let e2ee_badge_s = e2ee_badge.clone();
        let diag_hud_chk_s = diagnostics_hud_check.clone();
        let diag_hud_body_s = diagnostics_hud_body.clone();
        let breakouts_dock_s = breakouts_dock_btn.clone();
        let breakouts_list_s = breakouts_list.clone();
        let breakout_banner_s = breakout_active_banner.clone();
        let breakout_label_s = breakout_active_label.clone();
        let polls_dock_s = polls_dock_btn.clone();
        let poll_controls_s = poll_controls_box.clone();
        let poll_q_lbl_s = poll_question_label.clone();
        let poll_status_s = poll_status_label.clone();
        let poll_opts_s = poll_options_box.clone();
        let media_s = Rc::clone(&media);
        let app_handle = app.clone();

        glib::spawn_future_local(async move {
            let _ = std::fs::create_dir_all(&dir);
            let wait_frame = || glib::timeout_future(std::time::Duration::from_millis(360));

            let tex_anna = load_demo_portrait("anna.jpg", [36, 62, 92], [78, 168, 222]);
            let tex_lukas = load_demo_portrait("lukas.jpg", [48, 72, 58], [108, 204, 152]);
            let tex_marie = load_demo_portrait("marie.jpg", [78, 52, 86], [212, 134, 218]);
            let tex_self = load_demo_portrait("felix.jpg", [58, 60, 74], [244, 182, 92]);
            let tex_screen = make_demo_screen_texture(1280, 720);

            // 1. Join Screen ("Green Room" with active camera preview, Saved & Recent Rooms, Quick Search & per-host name recall)
            {
                let mut m = media_s.borrow_mut();
                m.settings.record_host_display_name(
                    "https://bbb.contoso.example/b/weekly-arch",
                    "Felix Wagner (Engineering)",
                );
                m.settings.save_room(
                    None,
                    "Weekly Architecture Standup",
                    "https://bbb.contoso.example/b/weekly-arch",
                    parse_tags("engineering, daily, bbb"),
                );
                m.settings.save_room(
                    None,
                    "MatrixRTC Design Sync",
                    "matrix://chat.contoso.example/design-sync",
                    parse_tags("design, e2ee, matrix"),
                );
                m.settings
                    .record_recent_meeting("https://meet.jit.si/friday-coffee-chat");
            }
            rebuild_rooms_s();
            url_entry_s.set_text("https://bbb.contoso.example/b/weekly-arch");
            name_entry_s.set_text("Felix Wagner (Engineering)");
            host_hint_s.set_text("Display name recalled for bbb.contoso.example");
            host_hint_s.set_visible(true);
            prejoin_mic_bar_s.set_fraction(0.42);
            prejoin_bg_dd_s.set_selected(1);
            prejoin_pic_s.set_paintable(Some(&tex_self));
            prejoin_ph_s.set_visible(false);
            set_dock_btn_state(
                &prejoin_cam_s,
                "camera-web-symbolic",
                "Camera On",
                DockStyle::Normal,
            );
            stack_s.set_visible_child_name("join");
            set_header_status(
                &status_pill_s,
                &status_dot_s,
                &status_badge_s,
                StatusKind::Off,
                "Ready",
                "Not connected to a meeting",
            );
            wait_frame().await;
            if let Err(e) = capture_window_snapshot(&window_s, &dir.join("01_join_screen.png")) {
                error!(error = %e, "Snapshot 01 failed");
            }

            // 14. Save Conference Room Dialog (custom name + URL + optional tags)
            save_dlg_win_s.set_title(Some(&tr("rooms.dialog_title")));
            save_dlg_name_s.set_text("Frontend Weekly Review");
            save_dlg_url_s.set_text("https://meet.jit.si/frontend-weekly");
            save_dlg_tags_s.set_text("frontend, team, jitsi");
            save_dlg_win_s.present();
            wait_frame().await;
            if let Err(e) =
                capture_window_snapshot(&save_dlg_win_s, &dir.join("14_save_room_dialog.png"))
            {
                error!(error = %e, "Snapshot 14 failed");
            }
            save_dlg_win_s.close();

            // 9, 10, 16, 17. Settings Dialog tabs (OS theme alongside Pre-Join)
            settings_stack_s.set_visible_child_name("devices");
            settings_window_s.present();
            wait_frame().await;
            if let Err(e) = capture_window_snapshot(
                &settings_window_s,
                &dir.join("09_settings_audio_video.png"),
            ) {
                error!(error = %e, "Snapshot 09 failed");
            }
            settings_stack_s.set_visible_child_name("background");
            bg_office_s.set_active(true);
            wait_frame().await;
            if let Err(e) =
                capture_window_snapshot(&settings_window_s, &dir.join("10_settings_background.png"))
            {
                error!(error = %e, "Snapshot 10 failed");
            }
            settings_stack_s.set_visible_child_name("shortcuts");
            wait_frame().await;
            if let Err(e) =
                capture_window_snapshot(&settings_window_s, &dir.join("16_settings_shortcuts.png"))
            {
                error!(error = %e, "Snapshot 16 failed");
            }
            settings_stack_s.set_visible_child_name("notifications");
            wait_frame().await;
            if let Err(e) = capture_window_snapshot(
                &settings_window_s,
                &dir.join("17_settings_notifications.png"),
            ) {
                error!(error = %e, "Snapshot 17 failed");
            }
            settings_window_s.close();

            // 2. Lobby Screen
            stack_s.set_visible_child_name("lobby");
            set_header_status(
                &status_pill_s,
                &status_dot_s,
                &status_badge_s,
                StatusKind::Waiting,
                "In Lobby",
                "Waiting for organizer admission",
            );
            wait_frame().await;
            if let Err(e) = capture_window_snapshot(&window_s, &dir.join("02_lobby_screen.png")) {
                error!(error = %e, "Snapshot 02 failed");
            }

            // Populate realistic active meeting data (3 video feeds, 2 audio-only attendees,
            // local camera PiP, participants list, chat messages, and a shared screen slide).
            stack_s.set_visible_child_name("meeting");
            set_header_status(
                &status_pill_s,
                &status_dot_s,
                &status_badge_s,
                StatusKind::Live,
                "14:28",
                "Connected (Live ICE/SRTP Gallery Video)",
            );
            set_dock_btn_state(
                &mic_btn_s,
                "audio-input-microphone-symbolic",
                "Mic",
                DockStyle::Normal,
            );
            set_dock_btn_state(
                &cam_btn_s,
                "camera-web-symbolic",
                "Camera",
                DockStyle::Normal,
            );

            let demo_participants = [
                ("p1", "Anna Weber", "Presenter"),
                ("p2", "Lukas Becker", "Attendee"),
                ("p3", "Marie Hoffmann", "Attendee"),
                ("p4", "Jonas Richter", "Attendee"),
                ("p5", "Clara Neumann", "Guest"),
            ];
            for (_, name, role) in &demo_participants {
                participants_list_s.append(&make_participant_row(name, role));
            }
            chat_list_s.append(&make_system_divider("Anna Weber joined", "09:01"));
            for (sender, text, time, is_self) in [
                (
                    "Anna Weber",
                    "Welcome everyone! Let's review the Q4 architecture roadmap.",
                    "09:02",
                    false,
                ),
                (
                    "Lukas Becker",
                    "Audio and video are crystal clear on Linux 👍",
                    "09:03",
                    false,
                ),
                (
                    "Felix Wagner",
                    "Sharing the architecture diagram shortly:\nhttps://docs.contoso.example/q4-roadmap",
                    "09:04",
                    true,
                ),
            ] {
                chat_list_s.append(&make_chat_bubble(sender, text, time, is_self));
            }
            chat_list_s.append(&make_system_divider("Anna Weber started sharing", "09:05"));
            typing_label_s.set_text("Marie Hoffmann is typing…");
            typing_label_s.set_visible(true);

            local_preview_picture_s.set_paintable(Some(&tex_self));
            local_preview_frame_s.set_visible(true);
            video_picture_s.set_paintable(Some(&tex_screen));

            {
                let mut m = media_s.borrow_mut();
                m.remote_tiles = vec![
                    RemoteTileData {
                        ssrc: 4828,
                        mid: None,
                        label: "Anna Weber".into(),
                        paintable: tex_anna.upcast(),
                    },
                    RemoteTileData {
                        ssrc: 4928,
                        mid: None,
                        label: "Lukas Becker".into(),
                        paintable: tex_lukas.upcast(),
                    },
                    RemoteTileData {
                        ssrc: 5028,
                        mid: None,
                        label: "Marie Hoffmann".into(),
                        paintable: tex_marie.upcast(),
                    },
                ];
                m.roster_participants = demo_participants
                    .iter()
                    .map(|(id, name, _)| ((*id).to_string(), (*name).to_string()))
                    .collect();
                m.rdp_active = false;
                m.active_speaker_name = Some("Anna Weber".into());
                m.layout_mode = LayoutMode::Gallery;
            }

            // 3. Meeting — Gallery View (3 video tiles + 2 audio-only avatar cards + self-view)
            gallery_btn_s.set_active(true);
            sync_drawer_ui(
                &sidebar_s,
                &sidebar_stack_s,
                &sidebar_title_s,
                &chat_dock_s,
                &people_dock_s,
                true,
                "chat",
                demo_participants.len(),
                0,
            );
            rebuild_stage(
                &stage_container_s,
                &video_picture_s,
                &local_preview_frame_s,
                &media_s,
                &layout_btn_s,
            );
            wait_frame().await;
            if let Err(e) = capture_window_snapshot(&window_s, &dir.join("03_meeting_gallery.png"))
            {
                error!(error = %e, "Snapshot 03 failed");
            }

            // 4. Meeting — Speaker View (Stage + bottom filmstrip)
            media_s.borrow_mut().layout_mode = LayoutMode::Speaker;
            speaker_btn_s.set_active(true);
            rebuild_stage(
                &stage_container_s,
                &video_picture_s,
                &local_preview_frame_s,
                &media_s,
                &layout_btn_s,
            );
            wait_frame().await;
            if let Err(e) = capture_window_snapshot(&window_s, &dir.join("04_meeting_speaker.png"))
            {
                error!(error = %e, "Snapshot 04 failed");
            }

            // 5. Meeting — Gallery at Top (Webcam Focus, local mic sending -> self PiP + Mic speaking)
            media_s.borrow_mut().layout_mode = LayoutMode::TopStrip;
            top_strip_btn_s.set_active(true);
            set_self_pip_speaking(&local_preview_frame_s, true);
            set_dock_btn_state(
                &mic_btn_s,
                "audio-input-microphone-symbolic",
                "Mic",
                DockStyle::Speaking,
            );
            rebuild_stage(
                &stage_container_s,
                &video_picture_s,
                &local_preview_frame_s,
                &media_s,
                &layout_btn_s,
            );
            wait_frame().await;
            if let Err(e) =
                capture_window_snapshot(&window_s, &dir.join("05_meeting_top_strip.png"))
            {
                error!(error = %e, "Snapshot 05 failed");
            }
            set_self_pip_speaking(&local_preview_frame_s, false);
            set_dock_btn_state(
                &mic_btn_s,
                "audio-input-microphone-symbolic",
                "Mic",
                DockStyle::Normal,
            );

            // 6. Meeting — Side-by-Side (Shared Screen + resizable vertical strip)
            {
                let mut m = media_s.borrow_mut();
                m.rdp_active = true;
                m.layout_mode = LayoutMode::SideBySide;
            }
            side_by_side_btn_s.set_active(true);
            rebuild_stage(
                &stage_container_s,
                &video_picture_s,
                &local_preview_frame_s,
                &media_s,
                &layout_btn_s,
            );
            wait_frame().await;
            if let Err(e) =
                capture_window_snapshot(&window_s, &dir.join("06_meeting_side_by_side.png"))
            {
                error!(error = %e, "Snapshot 06 failed");
            }

            // 7. Meeting — Focus View (Full Stage, Sidebar hidden)
            media_s.borrow_mut().layout_mode = LayoutMode::Focus;
            focus_btn_s.set_active(true);
            show_sidebar_s.set_active(false);
            rebuild_stage(
                &stage_container_s,
                &video_picture_s,
                &local_preview_frame_s,
                &media_s,
                &layout_btn_s,
            );
            wait_frame().await;
            if let Err(e) = capture_window_snapshot(&window_s, &dir.join("07_meeting_focus.png")) {
                error!(error = %e, "Snapshot 07 failed");
            }

            // 8. Meeting — People List Drawer (Gallery + People panel + Moderator Controls bar)
            {
                let mut m = media_s.borrow_mut();
                m.rdp_active = false;
                m.layout_mode = LayoutMode::Gallery;
            }
            mod_controls_s.set_visible(true);
            gallery_btn_s.set_active(true);
            show_sidebar_s.set_active(true);
            sync_drawer_ui(
                &sidebar_s,
                &sidebar_stack_s,
                &sidebar_title_s,
                &chat_dock_s,
                &people_dock_s,
                true,
                "people",
                demo_participants.len(),
                0,
            );
            rebuild_stage(
                &stage_container_s,
                &video_picture_s,
                &local_preview_frame_s,
                &media_s,
                &layout_btn_s,
            );
            wait_frame().await;
            if let Err(e) = capture_window_snapshot(&window_s, &dir.join("08_meeting_people.png")) {
                error!(error = %e, "Snapshot 08 failed");
            }

            // 15. Active Meeting — Live Diagnostics HUD (Ctrl+Shift+I) + E2EE Padlock Badge + Quick Reactions + Private 1:1 Chat
            protocol_badge_s.set_text("MatrixRTC · LiveKit");
            protocol_badge_s.set_visible(true);
            e2ee_badge_s.set_visible(true);
            reactions_btn_s.set_visible(true);
            raise_hand_s.set_visible(true);
            chat_recip_row_s.set_visible(true);
            diag_hud_body_s.set_text(
                "Codec:     H.264 (vah264enc, GPU) (720p)\nQuality:   High · 1800 kbps · loss 0.0% · 0 adapts\nSimulcast: q/h/f (active: q,h,f)\nMedia:     3 remote video · audio tx 418 / rx 412\nSecurity:  AES-128-GCM · key #0 · tx 1240 / rx 1236 (0 err)",
            );
            diag_hud_chk_s.set_active(true);
            sync_drawer_ui(
                &sidebar_s,
                &sidebar_stack_s,
                &sidebar_title_s,
                &chat_dock_s,
                &people_dock_s,
                true,
                "chat",
                demo_participants.len(),
                0,
            );
            rebuild_stage(
                &stage_container_s,
                &video_picture_s,
                &local_preview_frame_s,
                &media_s,
                &layout_btn_s,
            );
            if let Some(wrap) = mic_btn_s.parent().and_then(|p| p.parent()) {
                wrap.set_visible(true);
            }
            wait_frame().await;
            if let Err(e) =
                capture_window_snapshot(&window_s, &dir.join("15_diagnostics_hud_e2ee.png"))
            {
                error!(error = %e, "Snapshot 15 failed");
            }
            diag_hud_chk_s.set_active(false);
            e2ee_badge_s.set_visible(false);
            chat_recip_row_s.set_visible(false);

            // 11. BigBlueButton — Interactive Presentation & Whiteboard Draw Bar + Breakouts Drawer
            protocol_badge_s.set_text("BBB v4.0.3 · LiveKit");
            protocol_badge_s.set_visible(true);
            raise_hand_s.set_visible(true);
            wb_draw_bar_s.set_visible(true);
            breakouts_dock_s.set_visible(true);
            polls_dock_s.set_visible(true);
            while let Some(child) = breakouts_list_s.first_child() {
                breakouts_list_s.remove(&child);
            }
            for (rname, pcount, rem_txt) in [
                ("Room 1 — Architecture", 4, "12:45 left"),
                ("Room 2 — Media Engine", 3, "12:45 left"),
                ("Room 3 — Frontend GTK4", 2, "12:45 left"),
                ("Room 4 — QA & Interop", 3, "12:45 left"),
            ] {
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
                info_col.append(
                    &Label::builder()
                        .label(rname)
                        .xalign(0.0)
                        .css_classes(["heading"])
                        .build(),
                );
                info_col.append(
                    &Label::builder()
                        .label(format!("{pcount} participants · {rem_txt}"))
                        .xalign(0.0)
                        .css_classes(["dim-label", "chat-time"])
                        .build(),
                );
                row.append(&info_col);
                row.append(&Button::with_label("Join"));
                breakouts_list_s.append(&row);
            }
            breakout_label_s.set_text("Room 1 — Architecture · 12:45");
            breakout_banner_s.set_visible(true);
            {
                let mut m = media_s.borrow_mut();
                m.rdp_active = true;
                m.stage_is_whiteboard = true;
                m.layout_mode = LayoutMode::SideBySide;
            }
            sidebar_s.set_visible(true);
            sidebar_stack_s.set_visible_child_name("breakouts");
            sidebar_title_s.set_text("Breakouts");
            rebuild_stage(
                &stage_container_s,
                &video_picture_s,
                &local_preview_frame_s,
                &media_s,
                &layout_btn_s,
            );
            if let Some(wrap) = mic_btn_s.parent().and_then(|p| p.parent()) {
                wrap.set_visible(true);
            }
            wait_frame().await;
            if let Some(wrap) = mic_btn_s.parent().and_then(|p| p.parent()) {
                wrap.set_visible(true);
            }
            glib::timeout_future(std::time::Duration::from_millis(80)).await;
            if let Err(e) =
                capture_window_snapshot(&window_s, &dir.join("11_bbb_whiteboard_breakouts.png"))
            {
                error!(error = %e, "Snapshot 11 failed");
            }

            // 12. BigBlueButton / Jitsi / MatrixRTC — Live Polls Drawer (with creator controls)
            breakout_banner_s.set_visible(false);
            wb_draw_bar_s.set_visible(false);
            poll_controls_s.set_visible(true);
            while let Some(child) = poll_opts_s.first_child() {
                poll_opts_s.remove(&child);
            }
            poll_q_lbl_s.set_text("Ship Conflux multi-protocol release?");
            poll_status_s.set_text("Live · 6 vote(s)");
            for lbl in [
                "Yes — Ready to ship  (5 · 83%)",
                "Needs one more check  (1 · 17%)",
                "No  (0 · 0%)",
            ] {
                poll_opts_s.append(&Button::builder().label(lbl).hexpand(true).build());
            }
            sidebar_stack_s.set_visible_child_name("polls");
            sidebar_title_s.set_text("Polls");
            if let Some(wrap) = mic_btn_s.parent().and_then(|p| p.parent()) {
                wrap.set_visible(true);
            }
            wait_frame().await;
            if let Err(e) = capture_window_snapshot(&window_s, &dir.join("12_bbb_live_polls.png")) {
                glib::timeout_future(std::time::Duration::from_millis(200)).await;
                if let Err(e2) =
                    capture_window_snapshot(&window_s, &dir.join("12_bbb_live_polls.png"))
                {
                    error!(error = %e, retry_error = %e2, "Snapshot 12 failed");
                }
            }

            // 13. Compact Presenter Companion Window (floating participant strip while sharing screen)
            {
                let pw = media_s.borrow().presenter_window.clone();
                if let Some(pw) = pw {
                    {
                        let mut m = media_s.borrow_mut();
                        m.unread_chat_count = 2;
                        m.active_speaker_name = Some("Anna Weber".into());
                    }
                    pw.show(&media_s);
                    wait_frame().await;
                    glib::timeout_future(std::time::Duration::from_millis(120)).await;
                    if let Err(e) = capture_window_snapshot(
                        pw.window(),
                        &dir.join("13_presenter_companion.png"),
                    ) {
                        error!(error = %e, "Snapshot 13 failed");
                    }
                    pw.hide();
                }
            }

            info!(dir = %dir.display(), "Captured all 17 UI snapshots");
            app_handle.quit();
        });
    }
}

fn format_participant_status_label(p: &conflux_core::ConferenceParticipant) -> String {
    let mut parts = vec![format!("{:?}", p.role)];
    if p.audio_muted {
        parts.push("Muted".to_string());
    }
    if p.hand_raised {
        parts.push("✋ Hand".to_string());
    }
    if let Some(ref emoji) = p.reaction_emoji {
        parts.push(emoji.clone());
    }
    parts.join(" · ")
}

type ChatRecipientList = Rc<RefCell<Vec<(Option<String>, String)>>>;

fn sync_chat_recipient_dropdown(
    dd: &gtk4::DropDown,
    recipients_slot: &ChatRecipientList,
    roster: &[(String, String)],
) {
    let prev_id = {
        let idx = dd.selected() as usize;
        recipients_slot
            .borrow()
            .get(idx)
            .and_then(|(id, _)| id.clone())
    };
    let mut entries: Vec<(Option<String>, String)> = vec![(None, "Everyone (Public)".to_string())];
    for (id, name) in roster {
        entries.push((Some(id.clone()), name.clone()));
    }
    let labels: Vec<&str> = entries.iter().map(|(_, n)| n.as_str()).collect();
    dd.set_model(Some(&gtk4::StringList::new(&labels)));
    let next_idx = prev_id
        .as_deref()
        .and_then(|pid| {
            entries
                .iter()
                .position(|(id, _)| id.as_deref() == Some(pid))
        })
        .unwrap_or(0);
    *recipients_slot.borrow_mut() = entries;
    dd.set_selected(next_idx as u32);
}

fn attach_moderator_menu(
    row_widget: &GtkBox,
    user_id: &str,
    in_lobby: bool,
    backend_slot: &Arc<Mutex<Option<Box<dyn MeetingBackend>>>>,
    rt: &Arc<tokio::runtime::Runtime>,
) {
    let pop = gtk4::Popover::builder()
        .position(gtk4::PositionType::Left)
        .autohide(true)
        .build();
    let vbox = GtkBox::builder()
        .orientation(Orientation::Vertical)
        .spacing(4)
        .margin_top(6)
        .margin_bottom(6)
        .margin_start(6)
        .margin_end(6)
        .build();

    if in_lobby {
        for (label, allow) in [("Admit", true), ("Deny", false)] {
            let b = Button::with_label(label);
            let bs = Arc::clone(backend_slot);
            let rt_c = Arc::clone(rt);
            let uid = user_id.to_string();
            let pop_c = pop.clone();
            b.connect_clicked(move |_| {
                pop_c.popdown();
                let bs2 = Arc::clone(&bs);
                let uid2 = uid.clone();
                rt_c.spawn(async move {
                    if let Some(backend) = bs2.lock().await.as_ref()
                        && let Some(m) = backend.moderation()
                    {
                        let _ = m.admit_guest(&uid2, allow).await;
                    }
                });
            });
            vbox.append(&b);
        }
    } else {
        for (label, action) in [
            ("Mute", 0u8),
            ("Make Presenter", 1u8),
            ("Remove from Meeting", 2u8),
        ] {
            let b = Button::with_label(label);
            if action == 2 {
                b.add_css_class("destructive-action");
            }
            let bs = Arc::clone(backend_slot);
            let rt_c = Arc::clone(rt);
            let uid = user_id.to_string();
            let pop_c = pop.clone();
            b.connect_clicked(move |_| {
                pop_c.popdown();
                let bs2 = Arc::clone(&bs);
                let uid2 = uid.clone();
                rt_c.spawn(async move {
                    if let Some(backend) = bs2.lock().await.as_ref()
                        && let Some(m) = backend.moderation()
                    {
                        let _ = match action {
                            0 => m.mute_participant(&uid2, true).await,
                            1 => m.assign_presenter(&uid2).await,
                            _ => m.kick_participant(&uid2).await,
                        };
                    }
                });
            });
            vbox.append(&b);
        }
    }

    pop.set_child(Some(&vbox));
    let btn = MenuButton::builder()
        .icon_name("view-more-symbolic")
        .popover(&pop)
        .tooltip_text("Moderator actions")
        .valign(gtk4::Align::Center)
        .css_classes(["flat"])
        .build();
    row_widget.append(&btn);
}

/// Formats verbose `ConferenceEvent::ServerInfo` detail strings into a compact header badge
/// (e.g. `"BigBlueButton 4.0.7 · Media: LiveKit (LiveKit ready)"` -> `"BBB 4.0.7 · LiveKit"`).
fn format_compact_protocol_badge(detail: &str) -> String {
    let trimmed = detail.trim();
    if trimmed.is_empty() {
        return String::new();
    }
    let lower = trimmed.to_ascii_lowercase();
    if lower.starts_with("bigbluebutton") {
        let ver = trimmed
            .split('·')
            .next()
            .unwrap_or("BBB")
            .trim()
            .replace("BigBlueButton", "BBB");
        let transport = if lower.contains("livekit") {
            "LiveKit"
        } else if lower.contains("sfu") || lower.contains("mediasoup") {
            "SFU"
        } else {
            "WebRTC"
        };
        return format!("{ver} · {transport}");
    }
    if lower.starts_with("livekit") {
        return "LiveKit Meet".to_string();
    }
    trimmed.chars().take(28).collect()
}
