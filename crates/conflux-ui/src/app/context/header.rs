use super::*;

pub(crate) fn format_shortcut_hint(sc: &ShortcutSettings) -> String {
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
}

pub(crate) struct HeaderWidgets {
    #[cfg_attr(not(any(debug_assertions, feature = "test-harness")), allow(dead_code))]
    pub(crate) devices_btn: Button,
    pub(crate) layout_popover: Popover,
    pub(crate) layout_btn: MenuButton,
    pub(crate) gallery_mode_btn: CheckButton,
    pub(crate) speaker_mode_btn: CheckButton,
    pub(crate) top_strip_btn: CheckButton,
    pub(crate) strip_left_btn: CheckButton,
    pub(crate) side_by_side_btn: CheckButton,
    pub(crate) focus_mode_btn: CheckButton,
    pub(crate) hide_self_check: CheckButton,
    pub(crate) enlarge_self_check: CheckButton,
    pub(crate) hide_non_video_check: CheckButton,
    pub(crate) hide_whiteboard_check: CheckButton,
    pub(crate) show_sidebar_check: CheckButton,
    pub(crate) popout_screen_check: CheckButton,
    pub(crate) fullscreen_check: CheckButton,
    pub(crate) diagnostics_hud_check: CheckButton,
    pub(crate) unpin_btn: Button,
    #[cfg_attr(not(any(debug_assertions, feature = "test-harness")), allow(dead_code))]
    pub(crate) stats_popover: Popover,
    pub(crate) stats_conn_lbl: Label,
    pub(crate) stats_audio_lbl: Label,
    pub(crate) stats_video_lbl: Label,
    pub(crate) stats_screen_lbl: Label,
    pub(crate) stats_e2ee_lbl: Label,
    pub(crate) stats_keys_lbl: Label,
    pub(crate) status_pill: GtkBox,
    pub(crate) status_dot: GtkBox,
    pub(crate) status_badge: Label,
    pub(crate) protocol_badge: Label,
    pub(crate) e2ee_badge: Label,
}

impl HeaderWidgets {
    pub(crate) fn new(
        header: &HeaderBar,
        loaded_settings: &UserSettings,
        settings_window: &gtk4::Window,
    ) -> Self {
        let devices_btn = Button::builder()
            .tooltip_text(tr("settings.tooltip"))
            .build();
        crate::icons::set_button_portable_icon(&devices_btn, "preferences-system-symbolic");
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
        let strip_left_btn = CheckButton::builder()
            .label(tr("view.opt_strip_left"))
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
        let enlarge_self_check = CheckButton::with_label(&tr("view.enlarge_self"));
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
        layout_box.append(&strip_left_btn);
        layout_box.append(&side_by_side_btn);
        layout_box.append(&focus_mode_btn);
        layout_box.append(&Separator::new(Orientation::Horizontal));
        layout_box.append(&hide_self_check);
        layout_box.append(&enlarge_self_check);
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
            .label(tr("app.status.ready"))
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

        Self {
            devices_btn,
            layout_popover,
            layout_btn,
            gallery_mode_btn,
            speaker_mode_btn,
            top_strip_btn,
            strip_left_btn,
            side_by_side_btn,
            focus_mode_btn,
            hide_self_check,
            enlarge_self_check,
            hide_non_video_check,
            hide_whiteboard_check,
            show_sidebar_check,
            popout_screen_check,
            fullscreen_check,
            diagnostics_hud_check,
            unpin_btn,
            stats_popover,
            stats_conn_lbl,
            stats_audio_lbl,
            stats_video_lbl,
            stats_screen_lbl,
            stats_e2ee_lbl,
            stats_keys_lbl,
            status_pill,
            status_dot,
            status_badge,
            protocol_badge,
            e2ee_badge,
        }
    }
}
