use crate::config::UserSettings;
use crate::theme::{initials_for, make_dock_button, DockStyle};
use gtk4::prelude::*;
use gtk4::{
    Box as GtkBox, Button, ContentFit, Entry, Label, MenuButton, Orientation, Overflow, Overlay,
    Picture, Popover, Spinner,
};

pub(crate) struct PreJoinView {
    pub(crate) root: GtkBox,
    pub(crate) prejoin_picture: Picture,
    pub(crate) prejoin_placeholder: GtkBox,
    pub(crate) prejoin_cam_btn: Button,
    pub(crate) prejoin_mic_btn: Button,
    pub(crate) url_entry: Entry,
    pub(crate) recent_box: GtkBox,
    pub(crate) recent_btn: MenuButton,
    pub(crate) recent_popover: Popover,
    pub(crate) name_entry: Entry,
    pub(crate) probe_btn: Button,
    pub(crate) join_btn: Button,
    pub(crate) join_status: Label,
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
                .label("No recent meetings yet")
                .css_classes(["dim-label"])
                .build(),
        );
        recent_btn.set_visible(false);
    } else {
        for url in meetings {
            let item = Button::builder()
                .label(url)
                .css_classes(["flat"])
                .build();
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

impl PreJoinView {
    pub(crate) fn new(loaded_settings: &UserSettings, initial_url: Option<String>) -> Self {
        let join_outer = GtkBox::builder()
            .orientation(Orientation::Horizontal)
            .spacing(32)
            .halign(gtk4::Align::Center)
            .valign(gtk4::Align::Center)
            .margin_top(32)
            .margin_bottom(32)
            .margin_start(40)
            .margin_end(40)
            .build();

        // Left column: Pre-join camera & audio preview ("Green Room")
        let preview_col = GtkBox::builder()
            .orientation(Orientation::Vertical)
            .spacing(12)
            .width_request(420)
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
        let prejoin_avatar = Label::builder()
            .label(initials_for(&loaded_settings.display_name))
            .halign(gtk4::Align::Center)
            .css_classes(["avatar-circle", "avatar-c0"])
            .build();
        let prejoin_hint = Label::builder()
            .label("Camera is off")
            .css_classes(["preview-hint"])
            .build();
        prejoin_placeholder.append(&prejoin_avatar);
        prejoin_placeholder.append(&prejoin_hint);

        let prejoin_overlay = Overlay::builder()
            .width_request(420)
            .height_request(248)
            .overflow(Overflow::Hidden)
            .css_classes(["preview-card"])
            .build();
        prejoin_overlay.set_child(Some(&prejoin_picture));
        prejoin_overlay.add_overlay(&prejoin_placeholder);

        let prejoin_pill = Label::builder()
            .label("Preview")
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
            .build();
        let prejoin_cam_btn = make_dock_button(
            "camera-disabled-symbolic",
            "Camera Off",
            "Preview your camera before joining",
            DockStyle::Danger,
        );
        let prejoin_mic_btn = make_dock_button(
            if loaded_settings.join_muted {
                "microphone-disabled-symbolic"
            } else {
                "audio-input-microphone-symbolic"
            },
            if loaded_settings.join_muted {
                "Join Muted"
            } else {
                "Mic Ready"
            },
            "Click to toggle whether you join muted",
            if loaded_settings.join_muted {
                DockStyle::Danger
            } else {
                DockStyle::Normal
            },
        );
        prejoin_controls.append(&prejoin_mic_btn);
        prejoin_controls.append(&prejoin_cam_btn);

        preview_col.append(&prejoin_overlay);
        preview_col.append(&prejoin_controls);

        // Right column: Meeting link + guest display name + actions
        let join_box = GtkBox::builder()
            .orientation(Orientation::Vertical)
            .spacing(12)
            .valign(gtk4::Align::Center)
            .width_request(400)
            .css_classes(["join-card"])
            .build();

        let title = Label::builder()
            .label("Join Meeting")
            .css_classes(["title-1"])
            .xalign(0.0)
            .build();
        let subtitle = Label::builder()
            .label("Conflux — Native Video Conferencing")
            .css_classes(["dim-label"])
            .xalign(0.0)
            .margin_bottom(6)
            .build();

        let url_label = Label::builder()
            .label("Meeting Link")
            .css_classes(["caption-heading"])
            .xalign(0.0)
            .build();
        let url_row = GtkBox::new(Orientation::Horizontal, 6);
        let url_entry = Entry::builder()
            .placeholder_text("https://meet.company.com/organizer/MEETINGID")
            .hexpand(true)
            .build();
        if let Some(url) = initial_url {
            url_entry.set_text(&url);
        }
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
            .tooltip_text("Recent meetings")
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
        url_row.append(&recent_btn);

        let name_label = Label::builder()
            .label("Display Name")
            .css_classes(["caption-heading"])
            .xalign(0.0)
            .build();
        let name_entry = Entry::builder()
            .placeholder_text("Your guest display name")
            .text(&loaded_settings.display_name)
            .build();

        let join_actions = GtkBox::new(Orientation::Horizontal, 8);
        join_actions.set_margin_top(6);
        let probe_btn = Button::with_label("Check Link");
        let join_btn = Button::builder()
            .label("Join Now")
            .css_classes(["suggested-action"])
            .hexpand(true)
            .build();
        join_actions.append(&probe_btn);
        join_actions.append(&join_btn);

        let initial_hint = conflux_media::check_runtime_plugins()
            .warning_banner()
            .unwrap_or_else(|| {
                "Enter a meeting URL above and verify your camera & audio on the left.".into()
            });
        let join_status = Label::builder()
            .wrap(true)
            .xalign(0.0)
            .css_classes(["dim-label"])
            .label(&initial_hint)
            .build();

        join_box.append(&title);
        join_box.append(&subtitle);
        join_box.append(&url_label);
        join_box.append(&url_row);
        join_box.append(&name_label);
        join_box.append(&name_entry);
        join_box.append(&join_actions);
        join_box.append(&join_status);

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
            url_entry,
            recent_box,
            recent_btn,
            recent_popover,
            name_entry,
            probe_btn,
            join_btn,
            join_status,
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
            .label("Waiting in the Lobby")
            .css_classes(["title-2"])
            .build();
        let lobby_label = Label::builder()
            .label("Someone in the meeting will let you in soon...")
            .css_classes(["dim-label"])
            .wrap(true)
            .justify(gtk4::Justification::Center)
            .build();
        let lobby_cancel_btn = make_dock_button(
            "call-stop-symbolic",
            "Leave Lobby",
            "Cancel waiting and return to join screen",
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
