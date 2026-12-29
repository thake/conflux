use crate::config::UserSettings;
use crate::i18n::tr;
use crate::shortcuts::ShortcutAction;
use gtk4::prelude::*;
use gtk4::{Box as GtkBox, Button, CheckButton, Label, Orientation, Separator};

pub(super) struct ShortcutsPageWidgets {
    pub(super) page: GtkBox,
    pub(super) shortcut_buttons: Vec<(ShortcutAction, Button)>,
    pub(super) shortcuts_reset_btn: Button,
}

pub(super) struct NotificationsPageWidgets {
    pub(super) page: GtkBox,
    pub(super) notif_sound_check: CheckButton,
    pub(super) notif_desktop_check: CheckButton,
    pub(super) notif_unfocused_check: CheckButton,
    pub(super) notif_chat_check: CheckButton,
    pub(super) notif_join_check: CheckButton,
    pub(super) notif_hand_check: CheckButton,
    pub(super) notif_lobby_check: CheckButton,
    pub(super) notif_conn_check: CheckButton,
    pub(super) notif_test_btn: Button,
}

fn make_page_container() -> GtkBox {
    GtkBox::builder()
        .orientation(Orientation::Vertical)
        .spacing(10)
        .margin_top(16)
        .margin_bottom(16)
        .margin_start(20)
        .margin_end(20)
        .hexpand(true)
        .build()
}

fn make_section_heading(text: &str) -> Label {
    Label::builder()
        .label(text)
        .xalign(0.0)
        .css_classes(["title-3"])
        .margin_bottom(2)
        .build()
}

pub(super) fn build_shortcuts_page(loaded_settings: &UserSettings) -> ShortcutsPageWidgets {
    let page = make_page_container();
    page.append(&make_section_heading(&tr("shortcuts.heading")));
    let shortcuts_hint = Label::builder()
        .label(tr("shortcuts.hint"))
        .wrap(true)
        .xalign(0.0)
        .css_classes(["dim-label", "chat-time"])
        .build();
    page.append(&shortcuts_hint);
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
        page.append(&row);
        shortcut_buttons.push((action, btn));
    }
    let shortcuts_reset_btn = Button::with_label(&tr("shortcuts.reset"));
    page.append(&Separator::new(Orientation::Horizontal));
    page.append(&shortcuts_reset_btn);
    ShortcutsPageWidgets {
        page,
        shortcut_buttons,
        shortcuts_reset_btn,
    }
}

pub(super) fn build_notifications_page(loaded_settings: &UserSettings) -> NotificationsPageWidgets {
    let page = make_page_container();
    page.append(&make_section_heading(&tr("notifications.heading")));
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
    page.append(&notif_sound_check);
    page.append(&notif_desktop_check);
    page.append(&notif_unfocused_check);
    page.append(&Separator::new(Orientation::Horizontal));
    page.append(&notif_events_lbl);
    page.append(&notif_chat_check);
    page.append(&notif_join_check);
    page.append(&notif_hand_check);
    page.append(&notif_lobby_check);
    page.append(&notif_conn_check);
    page.append(&Separator::new(Orientation::Horizontal));
    page.append(&notif_test_btn);
    NotificationsPageWidgets {
        page,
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
