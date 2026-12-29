//! GNOME Settings-style Preferences dialog with icon-labeled sidebar navigation
//! and seven cleanly categorized pages: General, Audio, Video & Sharing, Background,
//! Shortcuts, Notifications, and Meeting Links.

use crate::config::UserSettings;
use crate::i18n::{language_dropdown_options, tr};
use crate::shortcuts::ShortcutAction;
use crate::theme::AppearanceMode;
use conflux_media::{BackgroundEffect, BackgroundPreset, NoiseSuppressionMode};
use gtk4::prelude::*;
use gtk4::{
    Box as GtkBox, Button, CheckButton, DropDown, HeaderBar, Image, Label, ListBox, ListBoxRow,
    Orientation, ProgressBar, ScrolledWindow, SelectionMode, Separator, SpinButton, Stack,
    StackTransitionType, StringList, Window,
};
use std::cell::{Cell, RefCell};
use std::rc::Rc;

pub(crate) struct SettingsDialog {
    pub(crate) window: Window,
    pub(crate) stack: Stack,
    pub(crate) mic_dropdown: DropDown,
    pub(crate) mic_targets: Rc<RefCell<Vec<Option<String>>>>,
    pub(crate) speaker_dropdown: DropDown,
    pub(crate) speaker_targets: Rc<RefCell<Vec<Option<String>>>>,
    pub(crate) camera_dropdown: DropDown,
    pub(crate) camera_targets: Rc<RefCell<Vec<Option<String>>>>,
    pub(crate) suppress_device_sync: Rc<Cell<bool>>,
    pub(crate) initial_selected_mic: Option<String>,
    pub(crate) initial_selected_speaker: Option<String>,
    pub(crate) initial_selected_camera: Option<String>,
    pub(crate) lang_dropdown: DropDown,
    pub(crate) lang_codes: Vec<&'static str>,
    pub(crate) lang_restart_hint: Label,
    pub(crate) appearance_dropdown: DropDown,
    pub(crate) appearance_modes: [AppearanceMode; 3],
    pub(crate) initial_bg_effect: BackgroundEffect,
    pub(crate) bg_off_radio: CheckButton,
    pub(crate) bg_soft_radio: CheckButton,
    pub(crate) bg_strong_radio: CheckButton,
    pub(crate) bg_office_radio: CheckButton,
    pub(crate) bg_studio_radio: CheckButton,
    pub(crate) bg_grad_radio: CheckButton,
    pub(crate) bg_custom_radio: CheckButton,
    pub(crate) bg_browse_btn: Button,
    pub(crate) bg_custom_card: GtkBox,
    pub(crate) bg_custom_thumb: gtk4::Picture,
    pub(crate) bg_custom_name_lbl: Label,
    pub(crate) bg_custom_clear_btn: Button,
    pub(crate) bg_rules: crate::app::settings_wiring::background_rules_ui::BgRulesWidgets,
    pub(crate) bg_adv: crate::app::settings_wiring::segmentation_ui::BgAdvancedWidgets,
    pub(crate) mic_level_bar: ProgressBar,
    pub(crate) mic_clip_hint: Label,
    pub(crate) test_mic_btn: Button,
    pub(crate) test_speaker_btn: Button,
    pub(crate) test_video_btn: Button,
    pub(crate) test_video_preview: gtk4::Picture,
    pub(crate) share_start_mode_dropdown: DropDown,
    pub(crate) share_screen_audio_check: CheckButton,
    pub(crate) simulcast_check: CheckButton,
    pub(crate) max_videos_per_page_spin: SpinButton,
    pub(crate) cam_res_dropdown: DropDown,
    pub(crate) video_codec_dropdown: DropDown,
    pub(crate) ns_dropdown: DropDown,
    pub(crate) ns_modes: [NoiseSuppressionMode; 4],
    pub(crate) initial_audio_dsp: conflux_media::AudioProcessingConfig,
    pub(crate) aec_check: CheckButton,
    pub(crate) agc_check: CheckButton,
    pub(crate) hw_accel_check: CheckButton,
    pub(crate) hw_accel_hint: Label,
    pub(crate) settings_br_rooms_spin: SpinButton,
    pub(crate) settings_br_duration_spin: SpinButton,
    pub(crate) shortcut_buttons: Vec<(ShortcutAction, Button)>,
    pub(crate) shortcuts_reset_btn: Button,
    pub(crate) notif_sound_check: CheckButton,
    pub(crate) notif_desktop_check: CheckButton,
    pub(crate) notif_unfocused_check: CheckButton,
    pub(crate) notif_chat_check: CheckButton,
    pub(crate) notif_join_check: CheckButton,
    pub(crate) notif_hand_check: CheckButton,
    pub(crate) notif_lobby_check: CheckButton,
    pub(crate) notif_conn_check: CheckButton,
    pub(crate) notif_test_btn: Button,
}

fn make_section_heading(text: &str) -> Label {
    Label::builder()
        .label(text)
        .css_classes(["title-4"])
        .xalign(0.0)
        .build()
}

fn make_group_heading(text: &str) -> Label {
    Label::builder()
        .label(text)
        .css_classes(["heading"])
        .xalign(0.0)
        .margin_top(4)
        .build()
}

fn make_page_container() -> GtkBox {
    GtkBox::builder()
        .orientation(Orientation::Vertical)
        .spacing(10)
        .margin_top(20)
        .margin_bottom(20)
        .margin_start(24)
        .margin_end(24)
        .build()
}

fn make_sidebar_row(page_id: &str, icon_name: &str, title: &str) -> ListBoxRow {
    let row_box = GtkBox::builder()
        .orientation(Orientation::Horizontal)
        .spacing(10)
        .margin_top(8)
        .margin_bottom(8)
        .margin_start(10)
        .margin_end(10)
        .build();
    let icon = Image::from_icon_name(icon_name);
    icon.set_pixel_size(16);
    let lbl = Label::builder()
        .label(title)
        .xalign(0.0)
        .hexpand(true)
        .build();
    row_box.append(&icon);
    row_box.append(&lbl);

    let row = ListBoxRow::builder()
        .child(&row_box)
        .css_classes(["settings-nav-row"])
        .build();
    row.set_widget_name(page_id);
    row.update_property(&[gtk4::accessible::Property::Label(title)]);
    row
}

impl SettingsDialog {
    pub(crate) fn new(parent: &impl IsA<Window>, loaded_settings: &UserSettings) -> Self {
        let window = Window::builder()
            .title(format!("{} — Conflux", tr("settings.title")))
            .transient_for(parent)
            .destroy_with_parent(true)
            .default_width(740)
            .default_height(580)
            .resizable(true)
            .hide_on_close(true)
            .build();

        let header = HeaderBar::builder()
            .show_title_buttons(true)
            .title_widget(
                &Label::builder()
                    .label(tr("settings.title"))
                    .css_classes(["title"])
                    .build(),
            )
            .build();
        window.set_titlebar(Some(&header));

        let stack = Stack::builder()
            .transition_type(StackTransitionType::Crossfade)
            .vhomogeneous(false)
            .hexpand(true)
            .vexpand(true)
            .build();

        let sidebar_list = ListBox::builder()
            .selection_mode(SelectionMode::Single)
            .width_request(205)
            .css_classes(["settings-sidebar"])
            .build();

        let nav_items: [(&str, &str, String); 7] = [
            (
                "general",
                "preferences-desktop-appearance-symbolic",
                tr("settings.nav_general"),
            ),
            (
                "audio",
                "audio-input-microphone-symbolic",
                tr("settings.nav_audio"),
            ),
            ("video", "camera-web-symbolic", tr("settings.nav_video")),
            (
                "background",
                "image-x-generic-symbolic",
                tr("settings.nav_background"),
            ),
            (
                "shortcuts",
                "preferences-desktop-keyboard-shortcuts-symbolic",
                tr("settings.nav_shortcuts"),
            ),
            (
                "notifications",
                "preferences-system-notifications-symbolic",
                tr("settings.nav_notifications"),
            ),
            ("help", "help-about-symbolic", tr("settings.nav_help")),
        ];

        for (id, icon, label) in &nav_items {
            sidebar_list.append(&make_sidebar_row(id, icon, label));
        }

        // --- Enumerate media devices ---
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

        let make_device_dropdown = |devs: &[conflux_media::MediaDeviceInfo]| {
            let mut names = vec![tr("settings.device_default")];
            let mut targets: Vec<Option<String>> = vec![None];
            for d in devs {
                names.push(d.display_name.clone());
                targets.push(d.target_object.clone());
            }
            let strs: Vec<&str> = names.iter().map(|s| s.as_str()).collect();
            let dd = DropDown::new(Some(StringList::new(&strs)), gtk4::Expression::NONE);
            dd.set_selected(0);
            (dd, targets)
        };

        let (mic_dropdown, mic_targets) = make_device_dropdown(&mic_devices);
        let (speaker_dropdown, speaker_targets) = make_device_dropdown(&speaker_devices);
        let (camera_dropdown, camera_targets) = make_device_dropdown(&camera_devices);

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

        // ============================================================
        // 1. General Page (Appearance, Language, Meetings & Breakouts)
        // ============================================================
        let general_page = make_page_container();
        general_page.append(&make_section_heading(&tr("settings.nav_general")));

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
        general_page.append(
            &Label::builder()
                .label(tr("settings.appearance"))
                .xalign(0.0)
                .build(),
        );
        general_page.append(&appearance_dropdown);

        let lang_opts = language_dropdown_options();
        let lang_labels: Vec<&str> = lang_opts.iter().map(|(_, lbl)| lbl.as_str()).collect();
        let lang_codes: Vec<&'static str> = lang_opts.iter().map(|(code, _)| *code).collect();
        let lang_dropdown =
            DropDown::new(Some(StringList::new(&lang_labels)), gtk4::Expression::NONE);
        let initial_lang_idx = lang_codes
            .iter()
            .position(|c| c.eq_ignore_ascii_case(&loaded_settings.language))
            .unwrap_or(0) as u32;
        lang_dropdown.set_selected(initial_lang_idx);
        let lang_restart_hint = Label::builder()
            .label(tr("settings.language_restart_hint"))
            .xalign(0.0)
            .wrap(true)
            .visible(false)
            .css_classes(["dim-label", "chat-time"])
            .build();
        general_page.append(
            &Label::builder()
                .label(tr("settings.language"))
                .xalign(0.0)
                .build(),
        );
        general_page.append(&lang_dropdown);
        general_page.append(&lang_restart_hint);

        general_page.append(&Separator::new(Orientation::Horizontal));
        general_page.append(&make_group_heading(&tr("settings.section_meetings")));

        let br_rooms_row = GtkBox::new(Orientation::Horizontal, 10);
        let br_rooms_lbl = Label::builder()
            .label(tr("settings.breakout_rooms"))
            .xalign(0.0)
            .hexpand(true)
            .build();
        let settings_br_rooms_spin = SpinButton::with_range(1.0, 24.0, 1.0);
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
        let settings_br_duration_spin = SpinButton::with_range(1.0, 180.0, 1.0);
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
        general_page.append(&br_rooms_row);
        general_page.append(&br_duration_row);
        general_page.append(&br_settings_hint);

        // ============================================================
        // 2. Audio Page (Devices, DSP Processing, Live Test)
        // ============================================================
        let audio_page = make_page_container();
        audio_page.append(&make_section_heading(&tr("settings.nav_audio")));
        audio_page.append(&make_group_heading(&tr("settings.section_devices")));
        audio_page.append(
            &Label::builder()
                .label(tr("settings.microphone"))
                .xalign(0.0)
                .build(),
        );
        audio_page.append(&mic_dropdown);
        audio_page.append(
            &Label::builder()
                .label(tr("settings.speaker"))
                .xalign(0.0)
                .build(),
        );
        audio_page.append(&speaker_dropdown);

        audio_page.append(&Separator::new(Orientation::Horizontal));
        audio_page.append(&make_group_heading(&tr("settings.section_processing")));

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

        audio_page.append(&ns_lbl);
        audio_page.append(&ns_dropdown);
        audio_page.append(&audio_dsp_checks_row);

        audio_page.append(&Separator::new(Orientation::Horizontal));
        let mic_level_lbl = Label::builder()
            .label(tr("settings.mic_level"))
            .xalign(0.0)
            .build();
        let mic_level_bar = ProgressBar::builder()
            .fraction(0.0)
            .hexpand(true)
            .css_classes(["mic-level-bar"])
            .build();
        let mic_clip_hint = Label::builder()
            .label(tr("settings.mic_clipping_warning"))
            .xalign(0.0)
            .wrap(true)
            .visible(false)
            .css_classes(["mic-clip-warning"])
            .build();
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
        audio_page.append(&mic_level_lbl);
        audio_page.append(&mic_level_bar);
        audio_page.append(&mic_clip_hint);
        audio_page.append(&audio_test_row);

        // ============================================================
        // 3. Video & Sharing Page (Camera, Quality, GPU, Screen Share)
        // ============================================================
        let video_page = make_page_container();
        video_page.append(&make_section_heading(&tr("settings.nav_video")));
        video_page.append(
            &Label::builder()
                .label(tr("settings.camera"))
                .xalign(0.0)
                .build(),
        );
        video_page.append(&camera_dropdown);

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

        let video_codec_lbl = Label::builder()
            .label(tr("settings.video_codec"))
            .xalign(0.0)
            .build();
        let codec_auto_lbl = tr("settings.video_codec_auto");
        let codec_labels: [&str; 5] = [
            codec_auto_lbl.as_str(),
            "H.264 (GPU / Wide Compat)",
            "VP8 (Universal WebRTC)",
            "VP9 (3-Layer Simulcast × L1T3 SVC)",
            "AV1 (Next-Gen)",
        ];
        let video_codec_dropdown = DropDown::from_strings(&codec_labels);
        let env_codec_override = conflux_media::env_video_codec_policy();
        let active_codec_policy = env_codec_override.unwrap_or_else(|| {
            conflux_media::WebRtcVideoCodecPolicy::from_setting_key(
                &loaded_settings.video_codec_preference,
            )
        });
        let initial_codec_idx = conflux_media::WebRtcVideoCodecPolicy::ALL_SETTING_POLICIES
            .iter()
            .position(|p| *p == active_codec_policy)
            .unwrap_or(0) as u32;
        video_codec_dropdown.set_selected(initial_codec_idx);
        video_codec_dropdown.set_sensitive(env_codec_override.is_none());
        let codec_tooltip = if env_codec_override.is_some() {
            tr("settings.video_codec_env_override")
        } else {
            tr("settings.video_codec_tooltip")
        };
        video_codec_dropdown.set_tooltip_text(Some(&codec_tooltip));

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

        let simulcast_check = CheckButton::with_label(&tr("settings.simulcast_enabled"));
        simulcast_check.set_active(loaded_settings.simulcast_enabled);
        simulcast_check.set_tooltip_text(Some(&tr("settings.simulcast_enabled_tooltip")));

        let max_videos_row = GtkBox::new(Orientation::Horizontal, 10);
        let max_videos_lbl = Label::builder()
            .label(tr("settings.max_videos_per_page"))
            .xalign(0.0)
            .hexpand(true)
            .build();
        let max_videos_per_page_spin = SpinButton::with_range(1.0, 25.0, 1.0);
        max_videos_per_page_spin
            .set_value(f64::from(loaded_settings.max_videos_per_page.clamp(1, 25)));
        max_videos_per_page_spin
            .set_tooltip_text(Some(&tr("settings.max_videos_per_page_tooltip")));
        max_videos_row.append(&max_videos_lbl);
        max_videos_row.append(&max_videos_per_page_spin);

        let test_video_btn = Button::with_label(&tr("settings.test_video"));
        let test_video_preview = gtk4::Picture::builder()
            .height_request(180)
            .can_shrink(true)
            .content_fit(gtk4::ContentFit::Contain)
            .visible(false)
            .css_classes(["video-tile"])
            .build();

        video_page.append(&cam_res_lbl);
        video_page.append(&cam_res_dropdown);
        video_page.append(&video_codec_lbl);
        video_page.append(&video_codec_dropdown);
        video_page.append(&hw_accel_check);
        video_page.append(&hw_accel_hint);
        video_page.append(&simulcast_check);
        video_page.append(&max_videos_row);
        video_page.append(&test_video_btn);
        video_page.append(&test_video_preview);

        video_page.append(&Separator::new(Orientation::Horizontal));
        video_page.append(&make_group_heading(&tr("settings.section_sharing")));

        let share_start_lbl = Label::builder()
            .label(tr("settings.share_start_mode"))
            .xalign(0.0)
            .build();
        let share_start_options = [
            tr("settings.share_start_auto"),
            tr("settings.share_start_full"),
            tr("settings.share_start_minimal"),
        ];
        let share_start_refs: Vec<&str> = share_start_options.iter().map(String::as_str).collect();
        let share_start_mode_dropdown = DropDown::from_strings(&share_start_refs);
        let share_start_idx = match loaded_settings.share_start_mode.as_str() {
            "full_window" => 1,
            "minimal" => 2,
            _ => 0,
        };
        share_start_mode_dropdown.set_selected(share_start_idx);
        share_start_mode_dropdown.set_tooltip_text(Some(&tr("settings.share_start_mode_tooltip")));

        let share_screen_audio_check = CheckButton::with_label(&tr("settings.share_screen_audio"));
        share_screen_audio_check.set_active(loaded_settings.share_screen_audio);
        share_screen_audio_check.set_tooltip_text(Some(&tr("settings.share_screen_audio_tooltip")));

        video_page.append(&share_start_lbl);
        video_page.append(&share_start_mode_dropdown);
        video_page.append(&share_screen_audio_check);

        // ============================================================
        // 4. Background Page (AI Blur & Virtual Backgrounds)
        // ============================================================
        let bg_page = make_page_container();
        bg_page.append(&make_section_heading(&tr("settings.bg_heading")));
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
        let bg_custom_card = GtkBox::builder()
            .orientation(Orientation::Horizontal)
            .spacing(10)
            .valign(gtk4::Align::Center)
            .visible(false)
            .css_classes(["help-protocol-card"])
            .build();
        let bg_custom_thumb = gtk4::Picture::builder()
            .width_request(96)
            .height_request(54)
            .content_fit(gtk4::ContentFit::Cover)
            .css_classes(["video-tile"])
            .build();
        let bg_custom_name_lbl = Label::builder()
            .xalign(0.0)
            .hexpand(true)
            .ellipsize(gtk4::pango::EllipsizeMode::Middle)
            .css_classes(["dim-label", "chat-time"])
            .build();
        let bg_custom_clear_btn = Button::builder()
            .icon_name("edit-clear-symbolic")
            .tooltip_text(tr("settings.bg_clear"))
            .valign(gtk4::Align::Center)
            .build();
        bg_custom_clear_btn
            .update_property(&[gtk4::accessible::Property::Label(&tr("settings.bg_clear"))]);
        bg_custom_card.append(&bg_custom_thumb);
        bg_custom_card.append(&bg_custom_name_lbl);
        bg_custom_card.append(&bg_custom_clear_btn);
        match initial_bg_effect {
            BackgroundEffect::Off => bg_off_radio.set_active(true),
            BackgroundEffect::SoftBlur => bg_soft_radio.set_active(true),
            BackgroundEffect::StrongBlur => bg_strong_radio.set_active(true),
            BackgroundEffect::Preset(BackgroundPreset::ModernOffice) => {
                bg_office_radio.set_active(true);
            }
            BackgroundEffect::Preset(BackgroundPreset::WarmStudio) => {
                bg_studio_radio.set_active(true);
            }
            BackgroundEffect::Preset(BackgroundPreset::MinimalGradient) => {
                bg_grad_radio.set_active(true);
            }
            BackgroundEffect::Image(_) => bg_custom_radio.set_active(true),
            BackgroundEffect::Preset(
                BackgroundPreset::AnimatedAurora | BackgroundPreset::AnimatedStudio,
            )
            | BackgroundEffect::Video(_) => {}
        }
        let bg_adv = crate::app::settings_wiring::segmentation_ui::build_bg_advanced_widgets(
            &bg_off_radio,
            &initial_bg_effect,
            &loaded_settings.segmentation_quality,
        );
        bg_page.append(&bg_desc);
        bg_page.append(&bg_off_radio);
        bg_page.append(&bg_soft_radio);
        bg_page.append(&bg_strong_radio);
        bg_page.append(&Separator::new(Orientation::Horizontal));
        bg_page.append(&bg_office_radio);
        bg_page.append(&bg_studio_radio);
        bg_page.append(&bg_grad_radio);
        bg_page.append(&bg_adv.animated_box);
        let bg_rules = crate::app::settings_wiring::background_rules_ui::build_bg_rules_section();
        bg_page.append(&bg_custom_row);
        bg_page.append(&bg_custom_card);
        bg_page.append(&bg_adv.seg_box);
        bg_page.append(&bg_rules.root);

        // ============================================================
        // 5. Shortcuts Page
        // ============================================================
        let shortcuts_page = make_page_container();
        shortcuts_page.append(&make_section_heading(&tr("shortcuts.heading")));
        let shortcuts_hint = Label::builder()
            .label(tr("shortcuts.hint"))
            .wrap(true)
            .xalign(0.0)
            .css_classes(["dim-label", "chat-time"])
            .build();
        shortcuts_page.append(&shortcuts_hint);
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
            shortcuts_page.append(&row);
            shortcut_buttons.push((action, btn));
        }
        let shortcuts_reset_btn = Button::with_label(&tr("shortcuts.reset"));
        shortcuts_page.append(&Separator::new(Orientation::Horizontal));
        shortcuts_page.append(&shortcuts_reset_btn);

        // ============================================================
        // 6. Notifications Page
        // ============================================================
        let notifications_page = make_page_container();
        notifications_page.append(&make_section_heading(&tr("notifications.heading")));
        let notif_sound_check = CheckButton::with_label(&tr("notifications.sound_enabled"));
        notif_sound_check.set_active(loaded_settings.notifications.sound_enabled);
        let notif_desktop_check = CheckButton::with_label(&tr("notifications.desktop_enabled"));
        notif_desktop_check.set_active(loaded_settings.notifications.desktop_enabled);
        let notif_unfocused_check = CheckButton::with_label(&tr("notifications.only_unfocused"));
        notif_unfocused_check.set_active(loaded_settings.notifications.only_when_unfocused);
        let notif_events_lbl = Label::builder()
            .label(tr("notifications.events_heading"))
            .xalign(0.0)
            .css_classes(["heading"])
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
        notifications_page.append(&notif_sound_check);
        notifications_page.append(&notif_desktop_check);
        notifications_page.append(&notif_unfocused_check);
        notifications_page.append(&Separator::new(Orientation::Horizontal));
        notifications_page.append(&notif_events_lbl);
        notifications_page.append(&notif_chat_check);
        notifications_page.append(&notif_join_check);
        notifications_page.append(&notif_hand_check);
        notifications_page.append(&notif_lobby_check);
        notifications_page.append(&notif_conn_check);
        notifications_page.append(&Separator::new(Orientation::Horizontal));
        notifications_page.append(&notif_test_btn);

        // ============================================================
        // 7. Meeting Links & Help Page (Per-Product Guide)
        // ============================================================
        let help_page = crate::help_page::build_help_page();

        stack.add_named(&general_page, Some("general"));
        stack.add_named(&audio_page, Some("audio"));
        stack.add_named(&video_page, Some("video"));
        stack.add_named(&bg_page, Some("background"));
        stack.add_named(&shortcuts_page, Some("shortcuts"));
        stack.add_named(&notifications_page, Some("notifications"));
        stack.add_named(&help_page, Some("help"));
        stack.set_visible_child_name("general");

        // Bidirectional sync between GNOME-style left sidebar and right content stack
        {
            let stack_c = stack.clone();
            sidebar_list.connect_row_selected(move |_, row_opt| {
                if let Some(row) = row_opt {
                    let name = row.widget_name();
                    if stack_c.visible_child_name().as_deref() != Some(name.as_str()) {
                        stack_c.set_visible_child_name(name.as_str());
                    }
                }
            });
            let list_c = sidebar_list.clone();
            stack.connect_visible_child_name_notify(move |st| {
                if let Some(target) = st.visible_child_name() {
                    let mut idx = 0;
                    while let Some(row) = list_c.row_at_index(idx) {
                        if row.widget_name() == target {
                            if list_c.selected_row().as_ref() != Some(&row) {
                                list_c.select_row(Some(&row));
                            }
                            break;
                        }
                        idx += 1;
                    }
                }
            });
        }
        if let Some(first_row) = sidebar_list.row_at_index(0) {
            sidebar_list.select_row(Some(&first_row));
        }

        let content_scroll = ScrolledWindow::builder()
            .hscrollbar_policy(gtk4::PolicyType::Never)
            .vscrollbar_policy(gtk4::PolicyType::Automatic)
            .hexpand(true)
            .vexpand(true)
            .child(&stack)
            .build();
        {
            let scroll_reset = content_scroll.clone();
            stack.connect_visible_child_name_notify(move |_| {
                scroll_reset.vadjustment().set_value(0.0);
            });
        }

        let split = GtkBox::new(Orientation::Horizontal, 0);
        split.append(&sidebar_list);
        split.append(&Separator::new(Orientation::Vertical));
        split.append(&content_scroll);
        window.set_child(Some(&split));

        Self {
            window,
            stack,
            mic_dropdown,
            mic_targets: Rc::new(RefCell::new(mic_targets)),
            speaker_dropdown,
            speaker_targets: Rc::new(RefCell::new(speaker_targets)),
            camera_dropdown,
            camera_targets: Rc::new(RefCell::new(camera_targets)),
            suppress_device_sync: Rc::new(Cell::new(false)),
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
            bg_custom_card,
            bg_custom_thumb,
            bg_custom_name_lbl,
            bg_custom_clear_btn,
            bg_rules,
            bg_adv,
            mic_level_bar,
            mic_clip_hint,
            test_mic_btn,
            test_speaker_btn,
            test_video_btn,
            test_video_preview,
            share_start_mode_dropdown,
            share_screen_audio_check,
            simulcast_check,
            max_videos_per_page_spin,
            cam_res_dropdown,
            video_codec_dropdown,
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
        }
    }
}
