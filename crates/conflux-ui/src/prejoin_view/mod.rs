use crate::config::{
    SavedRoom, UserSettings, extract_host_key, matches_room_query, suggest_room_name,
};
use crate::i18n::tr;
use crate::theme::{DockStyle, initials_for, make_dock_button};
use gtk4::prelude::*;
use gtk4::{
    Box as GtkBox, Button, ContentFit, DropDown, Entry, HeaderBar, Label, MenuButton, Orientation,
    Overflow, Overlay, PasswordEntry, Picture, Popover, ProgressBar, ScrolledWindow, SearchEntry,
    Separator, Spinner, StringList, Window,
};
use std::rc::Rc;

mod rooms;
pub(crate) use rooms::*;

pub(crate) struct PreJoinView {
    pub(crate) root: GtkBox,
    pub(crate) prejoin_picture: Picture,
    pub(crate) prejoin_placeholder: GtkBox,
    pub(crate) prejoin_cam_btn: Button,
    pub(crate) prejoin_mic_btn: Button,
    pub(crate) prejoin_mic_bar: ProgressBar,
    pub(crate) prejoin_mic_test_btn: Button,
    pub(crate) prejoin_bg_dropdown: DropDown,
    pub(crate) prejoin_bg_browse_btn: Button,
    pub(crate) prejoin_devices_btn: Button,
    pub(crate) url_entry: Entry,
    pub(crate) save_room_btn: Button,
    pub(crate) link_help_btn: Button,
    pub(crate) recent_box: GtkBox,
    pub(crate) recent_btn: MenuButton,
    pub(crate) recent_popover: Popover,
    pub(crate) name_entry: Entry,
    pub(crate) host_name_hint: Label,
    pub(crate) passphrase_box: GtkBox,
    pub(crate) passphrase_label: Label,
    pub(crate) e2ee_entry: PasswordEntry,
    pub(crate) e2ee_active_hint: Label,
    pub(crate) probe_btn: Button,
    pub(crate) join_btn: Button,
    pub(crate) join_status: Label,
    pub(crate) rooms_search_entry: SearchEntry,
    pub(crate) rooms_list: GtkBox,
}

impl PreJoinView {
    pub(crate) fn new(loaded_settings: &UserSettings, initial_url: Option<String>) -> Self {
        let join_outer = GtkBox::builder()
            .orientation(Orientation::Horizontal)
            .spacing(24)
            .halign(gtk4::Align::Center)
            .valign(gtk4::Align::Center)
            .margin_top(16)
            .margin_bottom(16)
            .margin_start(16)
            .margin_end(16)
            .build();

        // Left column: Pre-join camera & audio preview ("Green Room")
        let preview_col = GtkBox::builder()
            .orientation(Orientation::Vertical)
            .spacing(10)
            .valign(gtk4::Align::Center)
            .width_request(360)
            .build();
        let prejoin_picture = Picture::builder()
            .hexpand(true)
            .vexpand(true)
            .can_shrink(true)
            .content_fit(ContentFit::Cover)
            .build();
        let prejoin_placeholder = GtkBox::builder()
            .orientation(Orientation::Vertical)
            .spacing(10)
            .halign(gtk4::Align::Center)
            .valign(gtk4::Align::Center)
            .build();
        let initial_name = initial_url
            .as_deref()
            .and_then(|u| loaded_settings.display_name_for_url(u))
            .unwrap_or(&loaded_settings.display_name);
        let prejoin_avatar = Label::builder()
            .label(initials_for(initial_name))
            .halign(gtk4::Align::Center)
            .css_classes(["avatar-circle", "avatar-c0"])
            .build();
        let prejoin_hint = Label::builder()
            .label(tr("prejoin.camera_is_off"))
            .css_classes(["preview-hint"])
            .build();
        prejoin_placeholder.append(&prejoin_avatar);
        prejoin_placeholder.append(&prejoin_hint);

        let prejoin_canvas = GtkBox::builder()
            .width_request(360)
            .height_request(204)
            .build();
        let prejoin_overlay = Overlay::builder()
            .width_request(360)
            .height_request(204)
            .halign(gtk4::Align::Center)
            .valign(gtk4::Align::Center)
            .overflow(Overflow::Hidden)
            .css_classes(["preview-card"])
            .build();
        prejoin_overlay.set_child(Some(&prejoin_canvas));
        // Keep `prejoin_picture` as an unmeasured overlay so receiving a 720p/1080p camera frame
        // never inflates `prejoin_overlay`'s GTK natural size and causes a Pre-Join layout jump.
        prejoin_overlay.add_overlay(&prejoin_picture);
        prejoin_overlay.set_measure_overlay(&prejoin_picture, false);
        prejoin_overlay.add_overlay(&prejoin_placeholder);
        prejoin_overlay.set_measure_overlay(&prejoin_placeholder, false);

        let prejoin_pill = Label::builder()
            .label(tr("prejoin.preview"))
            .halign(gtk4::Align::Start)
            .valign(gtk4::Align::End)
            .margin_start(10)
            .margin_bottom(10)
            .css_classes(["name-pill"])
            .build();
        prejoin_overlay.add_overlay(&prejoin_pill);
        prejoin_overlay.set_measure_overlay(&prejoin_pill, false);

        let prejoin_controls = GtkBox::builder()
            .orientation(Orientation::Horizontal)
            .spacing(10)
            .homogeneous(true)
            .halign(gtk4::Align::Center)
            .css_classes(["prejoin-controls"])
            .build();
        let prejoin_cam_btn = make_dock_button(
            "camera-disabled-symbolic",
            &tr("prejoin.camera_off"),
            &tr("prejoin.camera_preview_tooltip"),
            DockStyle::Danger,
        );
        let prejoin_mic_btn = make_dock_button(
            if loaded_settings.join_muted {
                "microphone-disabled-symbolic"
            } else {
                "audio-input-microphone-symbolic"
            },
            &tr(if loaded_settings.join_muted {
                "prejoin.join_muted"
            } else {
                "prejoin.mic_ready"
            }),
            &tr("prejoin.mic_toggle_tooltip"),
            if loaded_settings.join_muted {
                DockStyle::Danger
            } else {
                DockStyle::Normal
            },
        );
        prejoin_controls.append(&prejoin_mic_btn);
        prejoin_controls.append(&prejoin_cam_btn);

        // Always-on Green Room microphone level meter (no manual "Test Mic" button required)
        let prejoin_mic_row = GtkBox::builder()
            .orientation(Orientation::Horizontal)
            .spacing(8)
            .valign(gtk4::Align::Center)
            .build();
        let prejoin_mic_icon =
            crate::icons::make_portable_icon_image_sized("audio-input-microphone-symbolic", 16);
        prejoin_mic_icon.set_tooltip_text(Some(&tr("prejoin.mic_test")));
        let prejoin_mic_bar = ProgressBar::builder()
            .fraction(0.0)
            .hexpand(true)
            .valign(gtk4::Align::Center)
            .css_classes(["mic-level-bar"])
            .build();
        // Kept hidden for backward-compatible test harness references; mic meter runs automatically.
        let prejoin_mic_test_btn = Button::builder()
            .label(tr("prejoin.mic_test"))
            .css_classes(["flat"])
            .visible(false)
            .build();
        prejoin_mic_row.append(&prejoin_mic_icon);
        prejoin_mic_row.append(&prejoin_mic_bar);

        // Quick Green Room background blur / virtual background selector + device settings button
        let prejoin_bg_row = GtkBox::builder()
            .orientation(Orientation::Horizontal)
            .spacing(8)
            .valign(gtk4::Align::Center)
            .build();
        let prejoin_bg_lbl = Label::builder()
            .label(tr("prejoin.bg_effect"))
            .css_classes(["caption-heading"])
            .xalign(0.0)
            .build();
        let bg_labels = [
            tr("settings.bg_off"),
            tr("settings.bg_soft"),
            tr("settings.bg_strong"),
            tr("settings.bg_office"),
            tr("settings.bg_studio"),
            tr("settings.bg_gradient"),
            tr("settings.bg_custom"),
            tr("settings.bg_aurora"),
            tr("settings.bg_studio_motion"),
            tr("settings.bg_custom_video"),
        ];
        let bg_refs: Vec<&str> = bg_labels.iter().map(String::as_str).collect();
        let prejoin_bg_dropdown =
            DropDown::new(Some(StringList::new(&bg_refs)), gtk4::Expression::NONE);
        prejoin_bg_dropdown.set_hexpand(true);
        let initial_bg_idx =
            match conflux_media::BackgroundEffect::from_key(&loaded_settings.background_effect) {
                conflux_media::BackgroundEffect::Off => 0,
                conflux_media::BackgroundEffect::SoftBlur => 1,
                conflux_media::BackgroundEffect::StrongBlur => 2,
                conflux_media::BackgroundEffect::Preset(
                    conflux_media::BackgroundPreset::ModernOffice,
                ) => 3,
                conflux_media::BackgroundEffect::Preset(
                    conflux_media::BackgroundPreset::WarmStudio,
                ) => 4,
                conflux_media::BackgroundEffect::Preset(
                    conflux_media::BackgroundPreset::MinimalGradient,
                ) => 5,
                conflux_media::BackgroundEffect::Image(_) => 6,
                conflux_media::BackgroundEffect::Preset(
                    conflux_media::BackgroundPreset::AnimatedAurora,
                ) => 7,
                conflux_media::BackgroundEffect::Preset(
                    conflux_media::BackgroundPreset::AnimatedStudio,
                ) => 8,
                conflux_media::BackgroundEffect::Video(_) => 9,
            };
        prejoin_bg_dropdown.set_selected(initial_bg_idx);
        let prejoin_bg_browse_btn = Button::builder()
            .tooltip_text(tr("settings.bg_choose"))
            .visible(initial_bg_idx == 6 || initial_bg_idx == 9)
            .build();
        crate::icons::set_button_portable_icon(&prejoin_bg_browse_btn, "folder-open-symbolic");
        prejoin_bg_browse_btn
            .update_property(&[gtk4::accessible::Property::Label(&tr("settings.bg_choose"))]);
        let prejoin_devices_btn = Button::builder()
            .tooltip_text(tr("prejoin.device_settings"))
            .build();
        crate::icons::set_button_portable_icon(&prejoin_devices_btn, "preferences-system-symbolic");
        prejoin_devices_btn.update_property(&[gtk4::accessible::Property::Label(&tr(
            "prejoin.device_settings",
        ))]);
        prejoin_bg_row.append(&prejoin_bg_lbl);
        prejoin_bg_row.append(&prejoin_bg_dropdown);
        prejoin_bg_row.append(&prejoin_bg_browse_btn);
        prejoin_bg_row.append(&prejoin_devices_btn);

        preview_col.append(&prejoin_overlay);
        preview_col.append(&prejoin_controls);
        preview_col.append(&prejoin_mic_row);
        preview_col.append(&prejoin_bg_row);

        // Right column: Join Form + Saved & Recent Conference Rooms with Quick Search
        let join_box = GtkBox::builder()
            .orientation(Orientation::Vertical)
            .spacing(6)
            .valign(gtk4::Align::Center)
            .width_request(360)
            .hexpand(true)
            .css_classes(["join-card"])
            .build();

        let title = Label::builder()
            .label(tr("prejoin.title"))
            .css_classes(["title-2"])
            .xalign(0.0)
            .build();
        let subtitle = Label::builder()
            .label(tr("prejoin.subtitle"))
            .css_classes(["dim-label"])
            .xalign(0.0)
            .margin_bottom(2)
            .build();

        let url_header_row = GtkBox::new(Orientation::Horizontal, 6);
        let url_label = Label::builder()
            .label(tr("prejoin.meeting_link"))
            .css_classes(["caption-heading"])
            .xalign(0.0)
            .hexpand(true)
            .build();
        let link_help_btn = Button::builder()
            .tooltip_text(tr("prejoin.link_help_tooltip"))
            .css_classes(["flat"])
            .focus_on_click(false)
            .build();
        crate::icons::set_button_portable_icon(&link_help_btn, "help-about-symbolic");
        link_help_btn.update_property(&[gtk4::accessible::Property::Label(&tr(
            "prejoin.link_help_tooltip",
        ))]);
        url_header_row.append(&url_label);
        url_header_row.append(&link_help_btn);
        let url_row = GtkBox::new(Orientation::Horizontal, 6);
        let url_entry = Entry::builder()
            .placeholder_text("https://meet.company.com/organizer/MEETINGID")
            .hexpand(true)
            .build();
        if let Some(ref url) = initial_url {
            url_entry.set_text(url);
        }
        let save_room_btn = Button::builder()
            .tooltip_text(tr("rooms.save_tooltip"))
            .build();
        crate::icons::set_button_portable_icon(&save_room_btn, "bookmark-new-symbolic");
        save_room_btn.update_property(&[gtk4::accessible::Property::Label(&tr("rooms.save_btn"))]);
        let recent_popover = Popover::new();
        let recent_box = GtkBox::builder()
            .orientation(Orientation::Vertical)
            .spacing(4)
            .margin_top(6)
            .margin_bottom(6)
            .margin_start(6)
            .margin_end(6)
            .width_request(340)
            .build();
        let recent_btn = MenuButton::builder()
            .popover(&recent_popover)
            .tooltip_text(tr("prejoin.recent_meetings"))
            .visible(!loaded_settings.recent_meetings.is_empty())
            .build();
        crate::icons::set_menu_button_portable_icon(&recent_btn, "document-open-recent-symbolic");
        refresh_recent_meetings_popover(
            &recent_box,
            &recent_btn,
            &recent_popover,
            &url_entry,
            &loaded_settings.recent_meetings,
        );
        recent_popover.set_child(Some(&recent_box));
        url_row.append(&url_entry);
        url_row.append(&save_room_btn);

        let name_header_row = GtkBox::new(Orientation::Horizontal, 8);
        let name_label = Label::builder()
            .label(tr("prejoin.display_name"))
            .css_classes(["caption-heading"])
            .xalign(0.0)
            .hexpand(true)
            .build();
        let host_name_hint = Label::builder()
            .label("")
            .xalign(1.0)
            .visible(false)
            .css_classes(["host-name-hint"])
            .build();
        name_header_row.append(&name_label);
        name_header_row.append(&host_name_hint);

        let name_entry = Entry::builder()
            .placeholder_text(tr("prejoin.display_name_placeholder"))
            .text(initial_name)
            .build();

        // Contextual passphrase / passcode section: HIDDEN by default and automatically shown
        // only when detected from the URL, server config, or a passcode-required auth error.
        let initial_pp_mode = initial_url
            .as_deref()
            .map(detect_url_passphrase_mode)
            .unwrap_or(PassphraseMode::None);
        let passphrase_box = GtkBox::builder()
            .orientation(Orientation::Vertical)
            .spacing(4)
            .visible(initial_pp_mode != PassphraseMode::None)
            .build();
        let passphrase_label = Label::builder()
            .label(tr("prejoin.e2ee_passphrase"))
            .css_classes(["caption-heading"])
            .xalign(0.0)
            .build();
        let e2ee_entry = PasswordEntry::builder()
            .placeholder_text(tr("prejoin.e2ee_placeholder"))
            .show_peek_icon(true)
            .hexpand(true)
            .build();
        let e2ee_active_hint = Label::builder()
            .label(format!("🔒 {}", tr("prejoin.e2ee_active_hint")))
            .xalign(0.0)
            .visible(false)
            .css_classes(["e2ee-hint-active"])
            .build();
        passphrase_box.append(&passphrase_label);
        passphrase_box.append(&e2ee_entry);
        passphrase_box.append(&e2ee_active_hint);

        let join_actions = GtkBox::new(Orientation::Horizontal, 8);
        join_actions.set_margin_top(4);
        // Kept hidden for programmatic probe invocations (e.g. headless E2E tests); normal users
        // simply paste a link and click Join Now without developer diagnostic clutter.
        let probe_btn = Button::builder()
            .label(tr("prejoin.check_link"))
            .visible(false)
            .build();
        let join_btn = Button::builder()
            .label(tr("prejoin.join_now"))
            .css_classes(["suggested-action"])
            .hexpand(true)
            .build();
        join_actions.append(&join_btn);

        let plugin_warning = conflux_media::check_runtime_plugins().warning_banner();
        let join_status = Label::builder()
            .wrap(true)
            .xalign(0.0)
            .visible(false)
            .css_classes(["dim-label", "chat-time"])
            .label("")
            .build();
        if let Some(ref warn_txt) = plugin_warning {
            set_join_status_error(&join_status, warn_txt);
        }

        // Always-visible Conference Rooms browser (Quick Search + Saved Rooms w/ Tags + Recent Rooms)
        let rooms_header = Label::builder()
            .label(tr("rooms.heading"))
            .css_classes(["heading"])
            .xalign(0.0)
            .margin_top(2)
            .build();
        let rooms_search_entry = SearchEntry::builder()
            .placeholder_text(tr("rooms.search_placeholder"))
            .hexpand(true)
            .build();
        let rooms_list = GtkBox::builder()
            .orientation(Orientation::Vertical)
            .spacing(5)
            .margin_top(2)
            .margin_bottom(2)
            .build();
        let rooms_scroll = ScrolledWindow::builder()
            .hscrollbar_policy(gtk4::PolicyType::Never)
            .vscrollbar_policy(gtk4::PolicyType::Automatic)
            .min_content_height(260)
            .max_content_height(290)
            .propagate_natural_height(false)
            .child(&rooms_list)
            .build();

        join_box.append(&title);
        join_box.append(&subtitle);
        join_box.append(&url_header_row);
        join_box.append(&url_row);
        join_box.append(&name_header_row);
        join_box.append(&name_entry);
        join_box.append(&passphrase_box);
        join_box.append(&join_actions);
        join_box.append(&join_status);
        join_box.append(&Separator::new(Orientation::Horizontal));
        join_box.append(&rooms_header);
        join_box.append(&rooms_search_entry);
        join_box.append(&rooms_scroll);

        join_outer.append(&preview_col);
        join_outer.append(&join_box);

        // Keep pre-join avatar initials synced with Display Name entry
        {
            let prejoin_avatar_c = prejoin_avatar.clone();
            name_entry.connect_changed(move |e| {
                prejoin_avatar_c.set_label(&initials_for(&e.text()));
            });
        }

        Self {
            root: join_outer,
            prejoin_picture,
            prejoin_placeholder,
            prejoin_cam_btn,
            prejoin_mic_btn,
            prejoin_mic_bar,
            prejoin_mic_test_btn,
            prejoin_bg_dropdown,
            prejoin_bg_browse_btn,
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
        }
    }
}

pub(crate) struct LobbyView {
    pub(crate) root: GtkBox,
    pub(crate) lobby_label: Label,
    pub(crate) lobby_cancel_btn: Button,
}

impl LobbyView {
    pub(crate) fn new() -> Self {
        let lobby_box = GtkBox::builder()
            .orientation(Orientation::Vertical)
            .spacing(16)
            .halign(gtk4::Align::Center)
            .valign(gtk4::Align::Center)
            .css_classes(["join-card"])
            .width_request(420)
            .build();
        let spinner = Spinner::builder()
            .spinning(true)
            .width_request(48)
            .height_request(48)
            .build();
        let lobby_title = Label::builder()
            .label(tr("lobby.title"))
            .css_classes(["title-2"])
            .build();
        let lobby_label = Label::builder()
            .label(tr("lobby.subtitle"))
            .css_classes(["dim-label"])
            .wrap(true)
            .justify(gtk4::Justification::Center)
            .build();
        let lobby_cancel_btn = make_dock_button(
            "call-stop-symbolic",
            &tr("lobby.leave"),
            &tr("lobby.leave_tooltip"),
            DockStyle::Leave,
        );
        lobby_cancel_btn.set_halign(gtk4::Align::Center);
        lobby_box.append(&spinner);
        lobby_box.append(&lobby_title);
        lobby_box.append(&lobby_label);
        lobby_box.append(&lobby_cancel_btn);

        Self {
            root: lobby_box,
            lobby_label,
            lobby_cancel_btn,
        }
    }
}

pub(crate) fn set_join_status_error(lbl: &Label, text: &str) {
    lbl.remove_css_class("dim-label");
    lbl.remove_css_class("chat-time");
    lbl.add_css_class("join-status-error");
    let formatted = if text.starts_with('⚠') {
        text.to_string()
    } else {
        format!("⚠ {text}")
    };
    lbl.set_text(&formatted);
    lbl.set_visible(true);
}

pub(crate) fn set_join_status_info(lbl: &Label, text: &str) {
    lbl.remove_css_class("join-status-error");
    lbl.add_css_class("dim-label");
    lbl.add_css_class("chat-time");
    lbl.set_text(text);
    lbl.set_visible(true);
}

pub(crate) fn clear_join_status(lbl: &Label) {
    lbl.remove_css_class("join-status-error");
    lbl.add_css_class("dim-label");
    lbl.add_css_class("chat-time");
    lbl.set_text("");
    lbl.set_visible(false);
}

/// Computes a normalized room identity key for passcode/E2EE field lifecycle.
/// Preserves room-identifying query parameters (e.g. CMS `?id=`, BBB `?meetingID=`,
/// SfB `lync15:confjoin?url=`) while stripping fragments and auth/passcode query parameters
/// so editing whitespace or appending a passcode stays on the same room, whereas switching
/// to a different room ID clears any stale passcode/E2EE secret.
pub(crate) fn meeting_room_identity_key(raw_url: &str) -> String {
    let without_frag = raw_url.trim().split('#').next().unwrap_or("").trim();
    let (base, query_opt) = match without_frag.split_once('?') {
        Some((b, q)) => (b, Some(q)),
        None => (without_frag, None),
    };
    let norm_base = base.trim_end_matches('/').to_ascii_lowercase();
    let Some(query) = query_opt else {
        return norm_base;
    };
    let mut kept: Vec<String> = query
        .split('&')
        .filter_map(|pair| {
            let p = pair.trim();
            if p.is_empty() {
                return None;
            }
            let key = p
                .split('=')
                .next()
                .unwrap_or("")
                .trim()
                .to_ascii_lowercase();
            if matches!(
                key.as_str(),
                "passcode"
                    | "password"
                    | "access_code"
                    | "accesscode"
                    | "secret"
                    | "pin"
                    | "pwd"
                    | "key"
                    | "e2ee"
            ) {
                return None;
            }
            Some(p.to_ascii_lowercase())
        })
        .collect();
    if kept.is_empty() {
        norm_base
    } else {
        kept.sort();
        format!("{norm_base}?{}", kept.join("&"))
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn normalizes_schemeless_urls_without_touching_protocol_handlers() {
        assert_eq!(
            normalize_meeting_url("meet.jit.si/my-room"),
            "https://meet.jit.si/my-room"
        );
        assert_eq!(
            normalize_meeting_url("  localhost:8444/standup  "),
            "http://localhost:8444/standup"
        );
        assert_eq!(
            normalize_meeting_url("lync15:confjoin?url=https%3A%2F%2Fmeet.example.com%2Fa%2F1"),
            "lync15:confjoin?url=https%3A%2F%2Fmeet.example.com%2Fa%2F1"
        );
        assert_eq!(normalize_meeting_url("   "), "");
    }

    #[test]
    fn passcode_detection_and_url_rewriting_handle_edge_cases() {
        // Real passcode prompts (including `CoreError::PasscodeRequired`)
        assert!(error_requests_passcode(
            "meeting passcode required: CMS 401: Unauthorized"
        ));
        assert!(error_requests_passcode("invalidPasscode"));
        assert!(error_requests_passcode(
            "BigBlueButton room requires a valid access code"
        ));
        // Non-passcode auth failures MUST NOT trigger a bogus passcode loop
        assert!(!error_requests_passcode(
            "LiveKit access token expired (401 Unauthorized)"
        ));
        assert!(!error_requests_passcode(
            "Matrix server rejected guest access (401 Unauthorized)"
        ));
        assert!(!error_requests_passcode(
            "BBB sessionToken expired (401 Unauthorized)"
        ));

        // Trims trailing spaces and strips stale redacted secret=
        assert_eq!(
            append_passcode_to_url(
                "https://cms.example.com/invited.sf?id=10091500&secret=[REDACTED] ",
                "9850559056"
            ),
            "https://cms.example.com/invited.sf?id=10091500&passcode=9850559056"
        );
        assert_eq!(
            append_passcode_to_url("https://cms.example.com/en-US/meeting/5543327 ", "1234"),
            "https://cms.example.com/en-US/meeting/5543327?passcode=1234"
        );
        // R4.14: Must also strip stale `?password=` so Jitsi password retry replaces wrong password
        assert_eq!(
            append_passcode_to_url("https://meet.jit.si/LockedRoom?password=wrong", "correct"),
            "https://meet.jit.si/LockedRoom?passcode=correct"
        );

        // Inline #e2ee=<secret> extraction
        assert_eq!(
            extract_url_e2ee_secret("https://meet.jit.si/standup#e2ee=my-secret-key"),
            Some("my-secret-key".to_string())
        );
        assert_eq!(
            extract_url_e2ee_secret("https://meet.jit.si/standup#e2ee"),
            None
        );
        assert_eq!(
            extract_url_e2ee_secret("https://meet.jit.si/standup#e2ee=true"),
            None
        );
    }

    #[test]
    fn meeting_room_identity_key_distinguishes_query_rooms_but_ignores_passcode_and_fragment() {
        let cms_a = meeting_room_identity_key("https://cms.example.com/invited.sf?id=10091500");
        let cms_a_pw = meeting_room_identity_key(
            "https://cms.example.com/invited.sf?id=10091500&passcode=9850559056",
        );
        let cms_b = meeting_room_identity_key("https://cms.example.com/invited.sf?id=20099999");
        assert_eq!(cms_a, cms_a_pw);
        assert_ne!(cms_a, cms_b);

        let bbb_a =
            meeting_room_identity_key("https://bbb.example.com/bigbluebutton/api/join?meetingID=A");
        let bbb_b =
            meeting_room_identity_key("https://bbb.example.com/bigbluebutton/api/join?meetingID=B");
        assert_ne!(bbb_a, bbb_b);

        let sfb_a =
            meeting_room_identity_key("lync15:confjoin?url=https%3A%2F%2Fa.example.com%2F1");
        let sfb_b =
            meeting_room_identity_key("lync15:confjoin?url=https%3A%2F%2Fb.example.com%2F2");
        assert_ne!(sfb_a, sfb_b);

        assert_eq!(
            meeting_room_identity_key("https://meet.jit.si/standup"),
            meeting_room_identity_key("https://meet.jit.si/standup/#e2ee=secret")
        );
    }
}
