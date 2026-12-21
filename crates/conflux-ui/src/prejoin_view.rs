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

pub(crate) enum RoomListAction {
    SelectUrl(String),
    SaveRecent { url: String, suggested_name: String },
    EditSaved(SavedRoom),
    DeleteSaved(String),
    FilterTag(String),
}

pub(crate) struct SaveRoomDialog {
    pub(crate) window: Window,
    pub(crate) name_entry: Entry,
    pub(crate) url_entry: Entry,
    pub(crate) tags_entry: Entry,
    pub(crate) save_btn: Button,
    pub(crate) cancel_btn: Button,
}

impl SaveRoomDialog {
    pub(crate) fn new(parent: &impl IsA<Window>) -> Self {
        let window = Window::builder()
            .title(tr("rooms.dialog_title"))
            .transient_for(parent)
            .modal(true)
            .destroy_with_parent(true)
            .default_width(440)
            .resizable(false)
            .hide_on_close(true)
            .build();
        let header = HeaderBar::builder().show_title_buttons(true).build();
        window.set_titlebar(Some(&header));

        let body = GtkBox::builder()
            .orientation(Orientation::Vertical)
            .spacing(10)
            .margin_top(16)
            .margin_bottom(16)
            .margin_start(20)
            .margin_end(20)
            .build();

        let name_lbl = Label::builder()
            .label(tr("rooms.field_name"))
            .css_classes(["caption-heading"])
            .xalign(0.0)
            .build();
        let name_entry = Entry::builder()
            .placeholder_text(tr("rooms.field_name_placeholder"))
            .hexpand(true)
            .build();

        let url_lbl = Label::builder()
            .label(tr("rooms.field_url"))
            .css_classes(["caption-heading"])
            .xalign(0.0)
            .build();
        let url_entry = Entry::builder()
            .placeholder_text("https://meet.company.com/room")
            .hexpand(true)
            .build();

        let tags_lbl = Label::builder()
            .label(tr("rooms.field_tags"))
            .css_classes(["caption-heading"])
            .xalign(0.0)
            .build();
        let tags_entry = Entry::builder()
            .placeholder_text(tr("rooms.field_tags_placeholder"))
            .hexpand(true)
            .build();

        let actions = GtkBox::builder()
            .orientation(Orientation::Horizontal)
            .spacing(8)
            .halign(gtk4::Align::End)
            .margin_top(8)
            .build();
        let cancel_btn = Button::with_label(&tr("rooms.cancel_btn"));
        let save_btn = Button::builder()
            .label(tr("rooms.save_btn"))
            .css_classes(["suggested-action"])
            .sensitive(false)
            .build();
        actions.append(&cancel_btn);
        actions.append(&save_btn);

        // Dynamically enable/disable Save Room button based on valid meeting URL with a host
        {
            let save_sens = save_btn.clone();
            url_entry.connect_changed(move |e| {
                let raw = e.text();
                let trimmed = raw.trim();
                let valid = !trimmed.is_empty()
                    && crate::config::extract_host_key(&normalize_meeting_url(trimmed)).is_some();
                save_sens.set_sensitive(valid);
                if !trimmed.is_empty() && !valid {
                    e.add_css_class("error");
                } else {
                    e.remove_css_class("error");
                }
            });
        }
        // Pressing Enter in any Save Room dialog field submits; Escape closes cleanly
        {
            let save_act = save_btn.clone();
            name_entry.connect_activate(move |_| {
                if save_act.is_sensitive() {
                    save_act.emit_clicked();
                }
            });
            let save_act2 = save_btn.clone();
            url_entry.connect_activate(move |_| {
                if save_act2.is_sensitive() {
                    save_act2.emit_clicked();
                }
            });
            let save_act3 = save_btn.clone();
            tags_entry.connect_activate(move |_| {
                if save_act3.is_sensitive() {
                    save_act3.emit_clicked();
                }
            });
            let win_esc = window.downgrade();
            let esc_ctrl = gtk4::EventControllerKey::new();
            esc_ctrl.connect_key_pressed(move |_, key, _, _| {
                if key == gtk4::gdk::Key::Escape {
                    if let Some(w) = win_esc.upgrade() {
                        w.close();
                    }
                    return gtk4::glib::Propagation::Stop;
                }
                gtk4::glib::Propagation::Proceed
            });
            window.add_controller(esc_ctrl);
        }

        body.append(&name_lbl);
        body.append(&name_entry);
        body.append(&url_lbl);
        body.append(&url_entry);
        body.append(&tags_lbl);
        body.append(&tags_entry);
        body.append(&actions);
        window.set_child(Some(&body));

        Self {
            window,
            name_entry,
            url_entry,
            tags_entry,
            save_btn,
            cancel_btn,
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum PassphraseMode {
    /// No passphrase or passcode needed (field hidden).
    None,
    /// End-to-end encryption (SFrame) shared room secret detected/requested.
    E2ee,
    /// Server-required meeting passcode detected (e.g. CMS HTTP 401).
    Passcode,
}

/// Normalizes user-typed meeting links before protocol detection or joining.
/// Prepends `https://` (or `http://` for loopback hosts) when the user omits the scheme
/// (e.g. `meet.jit.si/standup` -> `https://meet.jit.si/standup`).
pub(crate) fn normalize_meeting_url(raw: &str) -> String {
    let trimmed = raw.trim();
    if trimmed.is_empty() {
        return String::new();
    }
    let lower = trimmed.to_ascii_lowercase();
    if trimmed.contains("://")
        || lower.starts_with("lync15:")
        || lower.starts_with("lync15classic:")
        || lower.starts_with("sfb:")
        || lower.starts_with("conf:")
    {
        return trimmed.to_string();
    }
    let host_part = trimmed
        .split(['/', '?', '#'])
        .next()
        .unwrap_or("")
        .to_ascii_lowercase();
    let is_loopback = host_part == "localhost"
        || host_part.starts_with("localhost:")
        || host_part == "127.0.0.1"
        || host_part.starts_with("127.0.0.1:")
        || host_part.starts_with("[::1]");
    if is_loopback {
        format!("http://{trimmed}")
    } else if host_part.contains('.') && !trimmed.contains(' ') {
        format!("https://{trimmed}")
    } else {
        trimmed.to_string()
    }
}

/// Detects from a meeting URL alone whether end-to-end encryption (E2EE) passphrase input
/// should be presented automatically.
pub(crate) fn detect_url_passphrase_mode(url: &str) -> PassphraseMode {
    let lower = url.trim().to_ascii_lowercase();
    if lower.is_empty() {
        return PassphraseMode::None;
    }
    if lower.contains("#e2ee")
        || lower.contains("e2ee=true")
        || lower.contains("e2ee=1")
        || lower.contains("e2ee=on")
        || lower.contains("perparticipante2ee=true")
        || lower.contains("config.e2ee")
    {
        PassphraseMode::E2ee
    } else {
        PassphraseMode::None
    }
}

/// Extracts an inline E2EE secret if supplied in the URL fragment (`#e2ee=mysecret`).
pub(crate) fn extract_url_e2ee_secret(url: &str) -> Option<String> {
    let (_, frag) = url.trim().split_once('#')?;
    for part in frag.split('&') {
        if let Some((k, v)) = part.split_once('=')
            && (k.eq_ignore_ascii_case("e2ee") || k.eq_ignore_ascii_case("e2ee_key"))
        {
            let val = v.trim();
            if !val.is_empty()
                && !val.eq_ignore_ascii_case("true")
                && !val.eq_ignore_ascii_case("1")
                && !val.eq_ignore_ascii_case("on")
            {
                return Some(val.to_string());
            }
        }
    }
    None
}

/// Returns `true` when a join error message specifically indicates the server requires a
/// meeting passcode/access code/PIN (never firing on generic JWT/Matrix/SfB HTTP 401 errors).
pub(crate) fn error_requests_passcode(err: &str) -> bool {
    let lower = err.to_ascii_lowercase();
    if lower.contains("access token")
        || lower.contains("jwt")
        || lower.contains("matrix")
        || lower.contains("guest access")
        || lower.contains("sessiontoken")
    {
        return false;
    }
    lower.contains("passcode")
        || lower.contains("invalidpasscode")
        || lower.contains("access code")
        || lower.contains("invalidaccesscode")
        || lower.contains("pin required")
        || lower.contains("room password")
        || (lower.contains("cms") && (lower.contains("401") || lower.contains("unauthorized")))
}

/// Appends or replaces the `passcode=` query parameter on a meeting URL (e.g. CMS Web Bridge 3
/// or BigBlueButton Greenlight), trimming whitespace and stripping any stale redacted `secret=`.
pub(crate) fn append_passcode_to_url(raw_url: &str, passcode: &str) -> String {
    let clean_url = raw_url.trim();
    let trimmed = passcode.trim();
    if trimmed.is_empty() {
        return clean_url.to_string();
    }
    let (without_frag, frag) = match clean_url.split_once('#') {
        Some((before, f)) => (before, Some(f)),
        None => (clean_url, None),
    };
    let encoded: String = trimmed
        .bytes()
        .map(|b| {
            if b.is_ascii_alphanumeric() || matches!(b, b'-' | b'_' | b'.' | b'~') {
                (b as char).to_string()
            } else {
                format!("%{b:02X}")
            }
        })
        .collect();
    let rebuilt = if let Some((base, query)) = without_frag.split_once('?') {
        let mut kept: Vec<&str> = query
            .split('&')
            .filter(|kv| {
                let k = kv.split('=').next().unwrap_or("");
                !k.is_empty()
                    && !k.eq_ignore_ascii_case("passcode")
                    && !k.eq_ignore_ascii_case("password")
                    && !k.eq_ignore_ascii_case("access_code")
                    && !k.eq_ignore_ascii_case("secret")
            })
            .collect();
        let param = format!("passcode={encoded}");
        kept.push(&param);
        format!("{base}?{}", kept.join("&"))
    } else {
        format!("{without_frag}?passcode={encoded}")
    };
    match frag {
        Some(f) => format!("{rebuilt}#{f}"),
        None => rebuilt,
    }
}

pub(crate) struct PreJoinView {
    pub(crate) root: GtkBox,
    pub(crate) prejoin_picture: Picture,
    pub(crate) prejoin_placeholder: GtkBox,
    pub(crate) prejoin_cam_btn: Button,
    pub(crate) prejoin_mic_btn: Button,
    pub(crate) prejoin_mic_bar: ProgressBar,
    pub(crate) prejoin_mic_test_btn: Button,
    pub(crate) prejoin_bg_dropdown: DropDown,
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

pub(crate) fn refresh_recent_meetings_popover(
    recent_box: &GtkBox,
    recent_btn: &MenuButton,
    recent_popover: &Popover,
    url_entry: &Entry,
    meetings: &[String],
) {
    while let Some(child) = recent_box.first_child() {
        recent_box.remove(&child);
    }
    if meetings.is_empty() {
        recent_box.append(
            &Label::builder()
                .label(tr("prejoin.no_recent_meetings"))
                .css_classes(["dim-label"])
                .build(),
        );
        recent_btn.set_visible(false);
    } else {
        for url in meetings {
            let item = Button::builder().label(url).css_classes(["flat"]).build();
            let u = url.clone();
            let entry_c = url_entry.clone();
            let pop_c = recent_popover.clone();
            item.connect_clicked(move |_| {
                entry_c.set_text(&u);
                pop_c.popdown();
            });
            recent_box.append(&item);
        }
        recent_btn.set_visible(true);
    }
}

/// Renders the startup **Saved Rooms** + **Recent Rooms** list filtered by `query`.
pub(crate) fn refresh_rooms_list(
    rooms_list: &GtkBox,
    saved_rooms: &[SavedRoom],
    recent_meetings: &[String],
    query: &str,
    on_action: Rc<dyn Fn(RoomListAction)>,
) {
    while let Some(child) = rooms_list.first_child() {
        rooms_list.remove(&child);
    }

    let matching_saved: Vec<&SavedRoom> = saved_rooms
        .iter()
        .filter(|r| matches_room_query(query, &r.name, &r.url, &r.tags))
        .collect();

    // Recent rooms not already represented in saved_rooms
    let matching_recent: Vec<&String> = recent_meetings
        .iter()
        .filter(|u| !saved_rooms.iter().any(|s| s.url.eq_ignore_ascii_case(u)))
        .filter(|u| {
            let suggested = suggest_room_name(u);
            matches_room_query(query, &suggested, u, &[])
        })
        .collect();

    if matching_saved.is_empty() && matching_recent.is_empty() {
        let msg = if query.trim().is_empty() {
            tr("rooms.empty_hint")
        } else {
            tr("rooms.no_matches")
        };
        rooms_list.append(
            &Label::builder()
                .label(msg)
                .xalign(0.0)
                .wrap(true)
                .margin_top(6)
                .css_classes(["dim-label"])
                .build(),
        );
        return;
    }

    if !matching_saved.is_empty() {
        rooms_list.append(
            &Label::builder()
                .label(tr("rooms.saved_section"))
                .xalign(0.0)
                .margin_top(2)
                .margin_bottom(2)
                .css_classes(["rooms-section-title"])
                .build(),
        );
        for room in matching_saved {
            let row = GtkBox::builder()
                .orientation(Orientation::Horizontal)
                .spacing(6)
                .css_classes(["room-row"])
                .build();

            let info_col = GtkBox::builder()
                .orientation(Orientation::Vertical)
                .spacing(2)
                .hexpand(true)
                .build();

            let title_lbl = Label::builder()
                .label(&room.name)
                .xalign(0.0)
                .ellipsize(gtk4::pango::EllipsizeMode::End)
                .css_classes(["room-row-title"])
                .build();
            let host_or_url = extract_host_key(&room.url)
                .map(|h| format!("{h} · {}", room.url))
                .unwrap_or_else(|| room.url.clone());
            let url_lbl = Label::builder()
                .label(&host_or_url)
                .xalign(0.0)
                .ellipsize(gtk4::pango::EllipsizeMode::End)
                .css_classes(["room-row-url"])
                .build();
            info_col.append(&title_lbl);
            info_col.append(&url_lbl);

            let select_btn = Button::builder()
                .child(&info_col)
                .hexpand(true)
                .css_classes(["flat", "room-row-btn"])
                .build();
            {
                let cb = Rc::clone(&on_action);
                let url_c = room.url.clone();
                select_btn.connect_clicked(move |_| {
                    cb(RoomListAction::SelectUrl(url_c.clone()));
                });
            }

            let left_col = GtkBox::builder()
                .orientation(Orientation::Vertical)
                .spacing(3)
                .hexpand(true)
                .build();
            left_col.append(&select_btn);

            if !room.tags.is_empty() {
                let tags_row = GtkBox::builder()
                    .orientation(Orientation::Horizontal)
                    .spacing(4)
                    .margin_start(6)
                    .build();
                for tag in &room.tags {
                    let chip = Button::builder()
                        .label(format!("#{tag}"))
                        .css_classes(["room-tag-chip"])
                        .focus_on_click(false)
                        .build();
                    let cb = Rc::clone(&on_action);
                    let tag_c = tag.clone();
                    chip.connect_clicked(move |_| {
                        cb(RoomListAction::FilterTag(tag_c.clone()));
                    });
                    tags_row.append(&chip);
                }
                left_col.append(&tags_row);
            }

            let btn_col = GtkBox::builder()
                .orientation(Orientation::Horizontal)
                .spacing(2)
                .valign(gtk4::Align::Center)
                .build();
            let edit_btn = Button::builder()
                .icon_name("document-edit-symbolic")
                .tooltip_text(tr("rooms.edit_tooltip"))
                .css_classes(["flat"])
                .focus_on_click(false)
                .build();
            {
                let cb = Rc::clone(&on_action);
                let room_c = room.clone();
                edit_btn.connect_clicked(move |_| {
                    cb(RoomListAction::EditSaved(room_c.clone()));
                });
            }
            let del_btn = Button::builder()
                .icon_name("user-trash-symbolic")
                .tooltip_text(tr("rooms.delete_tooltip"))
                .css_classes(["flat"])
                .focus_on_click(false)
                .build();
            {
                let cb = Rc::clone(&on_action);
                let id_c = room.id.clone();
                del_btn.connect_clicked(move |_| {
                    cb(RoomListAction::DeleteSaved(id_c.clone()));
                });
            }
            btn_col.append(&edit_btn);
            btn_col.append(&del_btn);

            row.append(&left_col);
            row.append(&btn_col);
            rooms_list.append(&row);
        }
    }

    if !matching_recent.is_empty() {
        rooms_list.append(
            &Label::builder()
                .label(tr("rooms.recent_section"))
                .xalign(0.0)
                .margin_top(10)
                .margin_bottom(2)
                .css_classes(["rooms-section-title"])
                .build(),
        );
        for url in matching_recent {
            let suggested = suggest_room_name(url);
            let row = GtkBox::builder()
                .orientation(Orientation::Horizontal)
                .spacing(6)
                .css_classes(["room-row"])
                .build();

            let info_col = GtkBox::builder()
                .orientation(Orientation::Vertical)
                .spacing(2)
                .hexpand(true)
                .build();
            info_col.append(
                &Label::builder()
                    .label(&suggested)
                    .xalign(0.0)
                    .ellipsize(gtk4::pango::EllipsizeMode::End)
                    .css_classes(["room-row-title"])
                    .build(),
            );
            info_col.append(
                &Label::builder()
                    .label(url)
                    .xalign(0.0)
                    .ellipsize(gtk4::pango::EllipsizeMode::End)
                    .css_classes(["room-row-url"])
                    .build(),
            );
            let select_btn = Button::builder()
                .child(&info_col)
                .hexpand(true)
                .css_classes(["flat", "room-row-btn"])
                .build();
            {
                let cb = Rc::clone(&on_action);
                let url_c = url.clone();
                select_btn.connect_clicked(move |_| {
                    cb(RoomListAction::SelectUrl(url_c.clone()));
                });
            }

            let save_btn = Button::builder()
                .icon_name("bookmark-new-symbolic")
                .tooltip_text(tr("rooms.save_tooltip"))
                .valign(gtk4::Align::Center)
                .css_classes(["flat"])
                .focus_on_click(false)
                .build();
            {
                let cb = Rc::clone(&on_action);
                let url_c = url.clone();
                let name_c = suggested.clone();
                save_btn.connect_clicked(move |_| {
                    cb(RoomListAction::SaveRecent {
                        url: url_c.clone(),
                        suggested_name: name_c.clone(),
                    });
                });
            }

            row.append(&select_btn);
            row.append(&save_btn);
            rooms_list.append(&row);
        }
    }
}

impl PreJoinView {
    pub(crate) fn new(loaded_settings: &UserSettings, initial_url: Option<String>) -> Self {
        let join_outer = GtkBox::builder()
            .orientation(Orientation::Horizontal)
            .spacing(28)
            .halign(gtk4::Align::Center)
            .valign(gtk4::Align::Center)
            .margin_top(16)
            .margin_bottom(16)
            .margin_start(32)
            .margin_end(32)
            .build();

        // Left column: Pre-join camera & audio preview ("Green Room")
        let preview_col = GtkBox::builder()
            .orientation(Orientation::Vertical)
            .spacing(10)
            .valign(gtk4::Align::Center)
            .width_request(430)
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

        let prejoin_overlay = Overlay::builder()
            .width_request(430)
            .height_request(242)
            .overflow(Overflow::Hidden)
            .css_classes(["preview-card"])
            .build();
        prejoin_overlay.set_child(Some(&prejoin_picture));
        prejoin_overlay.add_overlay(&prejoin_placeholder);

        let prejoin_pill = Label::builder()
            .label(tr("prejoin.preview"))
            .halign(gtk4::Align::Start)
            .valign(gtk4::Align::End)
            .margin_start(10)
            .margin_bottom(10)
            .css_classes(["name-pill"])
            .build();
        prejoin_overlay.add_overlay(&prejoin_pill);

        let prejoin_controls = GtkBox::builder()
            .orientation(Orientation::Horizontal)
            .spacing(10)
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

        // Live Green Room microphone meter + quick test toggle
        let prejoin_mic_row = GtkBox::builder()
            .orientation(Orientation::Horizontal)
            .spacing(8)
            .valign(gtk4::Align::Center)
            .build();
        let prejoin_mic_bar = ProgressBar::builder()
            .fraction(0.0)
            .hexpand(true)
            .valign(gtk4::Align::Center)
            .css_classes(["prejoin-mic-bar"])
            .build();
        let prejoin_mic_test_btn = Button::builder()
            .label(tr("prejoin.mic_test"))
            .css_classes(["flat"])
            .build();
        prejoin_mic_row.append(&prejoin_mic_bar);
        prejoin_mic_row.append(&prejoin_mic_test_btn);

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
            };
        prejoin_bg_dropdown.set_selected(initial_bg_idx);
        let prejoin_devices_btn = Button::builder()
            .icon_name("preferences-system-symbolic")
            .tooltip_text(tr("prejoin.device_settings"))
            .build();
        prejoin_bg_row.append(&prejoin_bg_lbl);
        prejoin_bg_row.append(&prejoin_bg_dropdown);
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
            .width_request(510)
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
            .icon_name("help-about-symbolic")
            .tooltip_text(tr("prejoin.link_help_tooltip"))
            .css_classes(["flat"])
            .focus_on_click(false)
            .build();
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
            .icon_name("bookmark-new-symbolic")
            .tooltip_text(tr("rooms.save_tooltip"))
            .build();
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
            .icon_name("document-open-recent-symbolic")
            .popover(&recent_popover)
            .tooltip_text(tr("prejoin.recent_meetings"))
            .visible(!loaded_settings.recent_meetings.is_empty())
            .build();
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
            .visible(plugin_warning.is_some())
            .css_classes(["dim-label", "chat-time"])
            .label(plugin_warning.as_deref().unwrap_or(""))
            .build();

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
        // Real passcode prompts
        assert!(error_requests_passcode(
            "CMS join failed (401 Unauthorized)"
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
}
