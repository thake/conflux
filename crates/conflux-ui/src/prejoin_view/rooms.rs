use super::*;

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
            .resizable(true)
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
            let edit_tip = tr("rooms.edit_tooltip");
            let edit_btn = Button::builder()
                .tooltip_text(&edit_tip)
                .css_classes(["flat"])
                .focus_on_click(false)
                .build();
            crate::icons::set_button_portable_icon(&edit_btn, "document-edit-symbolic");
            edit_btn.update_property(&[gtk4::accessible::Property::Label(&edit_tip)]);
            {
                let cb = Rc::clone(&on_action);
                let room_c = room.clone();
                edit_btn.connect_clicked(move |_| {
                    cb(RoomListAction::EditSaved(room_c.clone()));
                });
            }
            let del_tip = tr("rooms.delete_tooltip");
            let del_btn = Button::builder()
                .tooltip_text(&del_tip)
                .css_classes(["flat"])
                .focus_on_click(false)
                .build();
            crate::icons::set_button_portable_icon(&del_btn, "user-trash-symbolic");
            del_btn.update_property(&[gtk4::accessible::Property::Label(&del_tip)]);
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

            let save_tip = tr("rooms.save_tooltip");
            let save_btn = Button::builder()
                .tooltip_text(&save_tip)
                .valign(gtk4::Align::Center)
                .css_classes(["flat"])
                .focus_on_click(false)
                .build();
            crate::icons::set_button_portable_icon(&save_btn, "bookmark-new-symbolic");
            save_btn.update_property(&[gtk4::accessible::Property::Label(&save_tip)]);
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
