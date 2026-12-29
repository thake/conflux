use super::*;

pub(super) struct SidebarDrawer {
    pub(super) sidebar: GtkBox,
    pub(super) sidebar_stack: Stack,
    pub(super) sidebar_title: Label,
    pub(super) sidebar_close_btn: Button,
    pub(super) chat_list: ListBox,
    pub(super) chat_scroll: ScrolledWindow,
    pub(super) chat_recipient_row: GtkBox,
    pub(super) chat_recipient_dropdown: gtk4::DropDown,
    pub(super) chat_view: TextView,
    pub(super) chat_buffer: TextBuffer,
    pub(super) chat_send_btn: Button,
    pub(super) typing_label: Label,
    pub(super) mod_controls_bar: GtkBox,
    pub(super) mod_mute_all_btn: Button,
    pub(super) participants_list: ListBox,
    pub(super) breakouts_list: ListBox,
    pub(super) breakout_setup_box: GtkBox,
    pub(super) breakout_active_controls_box: GtkBox,
    pub(super) breakout_room_count_spin: gtk4::SpinButton,
    pub(super) breakout_create_btn: Button,
    pub(super) breakout_extend_btn: Button,
    pub(super) breakout_close_all_btn: Button,
    pub(super) breakout_template_dropdown: gtk4::DropDown,
    pub(super) breakout_template_name_entry: Entry,
    pub(super) breakout_template_save_btn: Button,
    pub(super) breakout_template_duplicate_btn: Button,
    pub(super) breakout_template_delete_btn: Button,
    pub(super) breakout_duration_row: GtkBox,
    pub(super) breakout_duration_spin: gtk4::SpinButton,
    pub(super) breakout_free_join_check: CheckButton,
    pub(super) breakout_names_box: GtkBox,
    pub(super) breakout_names_expander: gtk4::Expander,
    pub(super) breakout_names_list: ListBox,
    pub(super) breakout_broadcast_row: GtkBox,
    pub(super) breakout_broadcast_entry: Entry,
    pub(super) breakout_broadcast_btn: Button,
    pub(super) breakout_assign_box: GtkBox,
    pub(super) breakout_assign_title: Label,
    pub(super) breakout_auto_assign_btn: Button,
    pub(super) breakout_clear_assign_btn: Button,
    pub(super) breakout_assign_list: ListBox,
    pub(super) poll_controls_box: GtkBox,
    pub(super) poll_question_entry: Entry,
    pub(super) poll_options_expander: gtk4::Expander,
    pub(super) poll_custom_options_list: ListBox,
    pub(super) poll_add_option_btn: Button,
    pub(super) poll_start_yn_btn: Button,
    pub(super) poll_publish_btn: Button,
    pub(super) poll_cancel_btn: Button,
    pub(super) poll_question_label: Label,
    pub(super) poll_status_label: Label,
    pub(super) poll_options_box: GtkBox,
}

pub(super) fn build_sidebar_drawer() -> SidebarDrawer {
    // Tabbed Sidebar Drawer: Chat | People
    let sidebar = GtkBox::builder()
        .orientation(Orientation::Vertical)
        .spacing(8)
        .margin_top(8)
        .margin_bottom(6)
        .margin_start(4)
        .margin_end(8)
        .width_request(280)
        .css_classes(["sidebar-drawer"])
        .build();

    let sidebar_stack = Stack::builder()
        .transition_type(StackTransitionType::Crossfade)
        .hhomogeneous(false)
        .vexpand(true)
        .build();
    let sidebar_header = GtkBox::builder()
        .orientation(Orientation::Horizontal)
        .spacing(6)
        .margin_start(4)
        .build();
    let sidebar_title = Label::builder()
        .label(tr("sidebar.chat_title"))
        .css_classes(["heading"])
        .xalign(0.0)
        .hexpand(true)
        .build();
    let sidebar_close_btn = Button::builder()
        .icon_name("window-close-symbolic")
        .tooltip_text(tr("sidebar.close_tooltip"))
        .focus_on_click(false)
        .css_classes(["flat"])
        .build();
    sidebar_close_btn.update_property(&[gtk4::accessible::Property::Label(&tr(
        "sidebar.close_tooltip",
    ))]);
    sidebar_header.append(&sidebar_title);
    sidebar_header.append(&sidebar_close_btn);

    // Chat tab
    let chat_tab = GtkBox::builder()
        .orientation(Orientation::Vertical)
        .spacing(8)
        .vexpand(true)
        .build();
    let chat_list = ListBox::builder()
        .selection_mode(gtk4::SelectionMode::None)
        .css_classes(["chat-list"])
        .build();
    let chat_scroll = ScrolledWindow::builder()
        .vexpand(true)
        .hscrollbar_policy(gtk4::PolicyType::Never)
        .child(&chat_list)
        .build();
    let chat_input_row = GtkBox::builder()
        .orientation(Orientation::Horizontal)
        .spacing(6)
        .valign(gtk4::Align::End)
        .build();
    let chat_view = TextView::builder()
        .wrap_mode(WrapMode::WordChar)
        .accepts_tab(false)
        .top_margin(7)
        .bottom_margin(7)
        .left_margin(9)
        .right_margin(9)
        .hexpand(true)
        .build();
    let chat_buffer = chat_view.buffer();
    let chat_placeholder = Label::builder()
        .label(tr("chat.placeholder"))
        .halign(gtk4::Align::Start)
        .valign(gtk4::Align::Center)
        .margin_start(10)
        .css_classes(["dim-label", "chat-placeholder"])
        .can_target(false)
        .build();
    {
        let ph = chat_placeholder.clone();
        chat_buffer.connect_changed(move |buf| {
            ph.set_visible(buf.char_count() == 0);
        });
    }
    let chat_input_scroll = ScrolledWindow::builder()
        .hexpand(true)
        .min_content_height(36)
        .max_content_height(104)
        .propagate_natural_height(true)
        .hscrollbar_policy(gtk4::PolicyType::Never)
        .vscrollbar_policy(gtk4::PolicyType::Automatic)
        .css_classes(["chat-input-box"])
        .child(&chat_view)
        .build();
    let chat_input_overlay = Overlay::builder().hexpand(true).build();
    chat_input_overlay.set_child(Some(&chat_input_scroll));
    chat_input_overlay.add_overlay(&chat_placeholder);
    chat_input_overlay.set_measure_overlay(&chat_placeholder, false);

    let emoji_chooser = EmojiChooser::new();
    {
        let buf_e = chat_buffer.clone();
        emoji_chooser.connect_emoji_picked(move |_, emoji| {
            buf_e.insert_at_cursor(emoji);
        });
    }
    let emoji_btn = MenuButton::builder()
        .icon_name("face-smile-symbolic")
        .popover(&emoji_chooser)
        .tooltip_text(tr("chat.emoji_tooltip"))
        .valign(gtk4::Align::End)
        .css_classes(["flat"])
        .build();
    emoji_btn.update_property(&[gtk4::accessible::Property::Label(&tr("chat.emoji_tooltip"))]);

    let chat_send_btn = Button::builder()
        .icon_name("mail-send-symbolic")
        .tooltip_text(tr("chat.send_tooltip"))
        .valign(gtk4::Align::End)
        .css_classes(["suggested-action"])
        .build();
    chat_send_btn.update_property(&[gtk4::accessible::Property::Label(&tr("chat.send_tooltip"))]);
    chat_input_row.append(&chat_input_overlay);
    chat_input_row.append(&emoji_btn);
    chat_input_row.append(&chat_send_btn);

    let typing_label = Label::builder()
        .label("")
        .xalign(0.0)
        .margin_start(6)
        .ellipsize(gtk4::pango::EllipsizeMode::End)
        .visible(false)
        .css_classes(["dim-label", "typing-indicator"])
        .build();

    let chat_recipient_row = GtkBox::builder()
        .orientation(Orientation::Horizontal)
        .spacing(6)
        .visible(false)
        .build();
    let to_lbl = Label::builder()
        .label("To:")
        .css_classes(["dim-label", "chat-time"])
        .build();
    let chat_recipient_dropdown = gtk4::DropDown::from_strings(&["Everyone (Public)"]);
    chat_recipient_dropdown.set_hexpand(true);
    chat_recipient_row.append(&to_lbl);
    chat_recipient_row.append(&chat_recipient_dropdown);

    chat_tab.append(&chat_scroll);
    chat_tab.append(&typing_label);
    chat_tab.append(&chat_recipient_row);
    chat_tab.append(&chat_input_row);

    // People tab (with optional Moderator controls header)
    let people_tab = GtkBox::builder()
        .orientation(Orientation::Vertical)
        .spacing(6)
        .vexpand(true)
        .build();
    let mod_controls_bar = GtkBox::builder()
        .orientation(Orientation::Horizontal)
        .spacing(6)
        .visible(false)
        .build();
    let mod_mute_all_box = GtkBox::builder()
        .orientation(Orientation::Horizontal)
        .spacing(6)
        .halign(gtk4::Align::Center)
        .build();
    mod_mute_all_box.append(&gtk4::Image::from_icon_name("microphone-disabled-symbolic"));
    mod_mute_all_box.append(&Label::new(Some("Mute All")));
    let mod_mute_all_btn = Button::builder()
        .child(&mod_mute_all_box)
        .tooltip_text("Mute all participants (except presenters)")
        .hexpand(true)
        .build();
    mod_controls_bar.append(&mod_mute_all_btn);
    let participants_list = ListBox::builder()
        .selection_mode(gtk4::SelectionMode::None)
        .css_classes(["participants-list"])
        .build();
    let participants_scroll = ScrolledWindow::builder()
        .vexpand(true)
        .child(&participants_list)
        .build();
    people_tab.append(&mod_controls_bar);
    people_tab.append(&participants_scroll);

    // Breakouts tab (capability-driven & phase-aware: setup vs. active rooms inside one smooth scroll)
    let breakouts_tab = GtkBox::builder()
        .orientation(Orientation::Vertical)
        .spacing(8)
        .vexpand(true)
        .build();
    let breakouts_content = GtkBox::builder()
        .orientation(Orientation::Vertical)
        .spacing(8)
        .build();

    // Phase 1: Moderator Setup controls (visible only when can_breakout_control && no active rooms)
    let breakout_setup_box = GtkBox::builder()
        .orientation(Orientation::Vertical)
        .spacing(6)
        .visible(false)
        .build();

    let breakout_template_row = GtkBox::new(Orientation::Horizontal, 6);
    let breakout_template_dropdown =
        gtk4::DropDown::from_strings(&[&tr("breakouts.template_custom")]);
    breakout_template_dropdown.set_hexpand(true);
    breakout_template_dropdown.set_tooltip_text(Some(&tr("breakouts.template_select_tooltip")));
    breakout_template_dropdown.update_property(&[gtk4::accessible::Property::Label(&tr(
        "breakouts.template_select_tooltip",
    ))]);
    let breakout_template_duplicate_btn = Button::builder()
        .icon_name("edit-copy-symbolic")
        .css_classes(["flat"])
        .tooltip_text(tr("breakouts.template_duplicate_tooltip"))
        .sensitive(false)
        .build();
    breakout_template_duplicate_btn.update_property(&[gtk4::accessible::Property::Label(&tr(
        "breakouts.template_duplicate_tooltip",
    ))]);
    let breakout_template_delete_btn = Button::builder()
        .icon_name("user-trash-symbolic")
        .css_classes(["flat"])
        .tooltip_text(tr("breakouts.template_delete_tooltip"))
        .sensitive(false)
        .build();
    breakout_template_delete_btn.update_property(&[gtk4::accessible::Property::Label(&tr(
        "breakouts.template_delete_tooltip",
    ))]);
    breakout_template_row.append(&breakout_template_dropdown);
    breakout_template_row.append(&breakout_template_duplicate_btn);
    breakout_template_row.append(&breakout_template_delete_btn);

    let breakout_template_save_row = GtkBox::new(Orientation::Horizontal, 6);
    let breakout_template_name_entry = Entry::builder()
        .placeholder_text(tr("breakouts.template_name_placeholder"))
        .enable_emoji_completion(true)
        .hexpand(true)
        .build();
    breakout_template_name_entry.update_property(&[gtk4::accessible::Property::Label(&tr(
        "breakouts.template_name_placeholder",
    ))]);
    let breakout_template_save_btn = Button::builder()
        .label(tr("breakouts.template_save"))
        .sensitive(false)
        .build();
    breakout_template_save_row.append(&breakout_template_name_entry);
    breakout_template_save_row.append(&breakout_template_save_btn);

    let breakout_rooms_row = GtkBox::new(Orientation::Horizontal, 6);
    let breakout_rooms_lbl = Label::builder()
        .label(tr("breakouts.rooms_label"))
        .xalign(0.0)
        .hexpand(true)
        .css_classes(["dim-label", "chat-time"])
        .build();
    let breakout_room_count_spin = gtk4::SpinButton::with_range(1.0, 24.0, 1.0);
    breakout_room_count_spin.set_value(15.0);
    breakout_room_count_spin.set_width_chars(3);
    breakout_room_count_spin.set_tooltip_text(Some(&tr("breakouts.room_count_tooltip")));
    breakout_room_count_spin.update_property(&[gtk4::accessible::Property::Label(&tr(
        "breakouts.room_count_tooltip",
    ))]);
    breakout_rooms_row.append(&breakout_rooms_lbl);
    breakout_rooms_row.append(&breakout_room_count_spin);

    let breakout_duration_row = GtkBox::builder()
        .orientation(Orientation::Horizontal)
        .spacing(6)
        .visible(false)
        .build();
    let breakout_duration_lbl = Label::builder()
        .label(tr("breakouts.duration_label"))
        .xalign(0.0)
        .hexpand(true)
        .css_classes(["dim-label", "chat-time"])
        .build();
    let breakout_duration_spin = gtk4::SpinButton::with_range(1.0, 180.0, 1.0);
    breakout_duration_spin.set_value(15.0);
    breakout_duration_spin.set_width_chars(3);
    breakout_duration_spin.update_property(&[gtk4::accessible::Property::Label(&tr(
        "breakouts.duration_label",
    ))]);
    breakout_duration_row.append(&breakout_duration_lbl);
    breakout_duration_row.append(&breakout_duration_spin);

    let breakout_free_join_check = CheckButton::builder()
        .label(tr("breakouts.free_join"))
        .active(true)
        .visible(false)
        .build();

    let breakout_names_box = GtkBox::builder()
        .orientation(Orientation::Vertical)
        .spacing(4)
        .visible(false)
        .build();
    let breakout_names_list = ListBox::builder()
        .selection_mode(gtk4::SelectionMode::None)
        .css_classes(["chat-list"])
        .build();
    let breakout_names_scroll = ScrolledWindow::builder()
        .max_content_height(160)
        .propagate_natural_height(true)
        .hscrollbar_policy(gtk4::PolicyType::Never)
        .child(&breakout_names_list)
        .build();
    let breakout_names_expander = gtk4::Expander::builder()
        .label(tr("breakouts.room_names_heading"))
        .expanded(false)
        .child(&breakout_names_scroll)
        .build();
    breakout_names_box.append(&breakout_names_expander);

    let breakout_create_btn = Button::builder()
        .label(tr("breakouts.create_rooms"))
        .css_classes(["suggested-action"])
        .hexpand(true)
        .build();

    breakout_setup_box.append(&breakout_template_row);
    breakout_setup_box.append(&breakout_template_save_row);
    breakout_setup_box.append(&breakout_rooms_row);
    breakout_setup_box.append(&breakout_duration_row);
    breakout_setup_box.append(&breakout_free_join_check);
    breakout_setup_box.append(&breakout_names_box);
    breakout_setup_box.append(&breakout_create_btn);
    breakout_setup_box.append(&Separator::new(Orientation::Horizontal));

    // Phase 2: Moderator Active-Rooms controls (visible only when can_breakout_control && rooms active)
    let breakout_active_controls_box = GtkBox::builder()
        .orientation(Orientation::Vertical)
        .spacing(6)
        .visible(false)
        .build();
    let breakout_active_btn_row = GtkBox::new(Orientation::Horizontal, 6);
    let breakout_extend_btn = Button::builder()
        .label(tr("breakouts.extend_5m"))
        .tooltip_text(tr("breakouts.extend_tooltip"))
        .visible(false)
        .build();
    breakout_extend_btn.update_property(&[gtk4::accessible::Property::Label(&tr(
        "breakouts.extend_tooltip",
    ))]);
    let breakout_close_all_btn = Button::builder()
        .label(tr("breakouts.close_all"))
        .css_classes(["destructive-action"])
        .hexpand(true)
        .build();
    breakout_active_btn_row.append(&breakout_extend_btn);
    breakout_active_btn_row.append(&breakout_close_all_btn);

    let breakout_broadcast_row = GtkBox::builder()
        .orientation(Orientation::Horizontal)
        .spacing(6)
        .visible(false)
        .build();
    let breakout_broadcast_entry = Entry::builder()
        .placeholder_text(tr("breakouts.broadcast_placeholder"))
        .enable_emoji_completion(true)
        .hexpand(true)
        .build();
    let breakout_broadcast_btn = Button::with_label(&tr("breakouts.send"));
    breakout_broadcast_row.append(&breakout_broadcast_entry);
    breakout_broadcast_row.append(&breakout_broadcast_btn);

    breakout_active_controls_box.append(&breakout_active_btn_row);
    breakout_active_controls_box.append(&breakout_broadcast_row);
    breakout_active_controls_box.append(&Separator::new(Orientation::Horizontal));

    let breakouts_list = ListBox::builder()
        .selection_mode(gtk4::SelectionMode::None)
        .css_classes(["chat-list"])
        .build();

    let breakout_assign_box = GtkBox::builder()
        .orientation(Orientation::Vertical)
        .spacing(4)
        .visible(false)
        .build();
    let breakout_assign_header = GtkBox::new(Orientation::Horizontal, 6);
    let breakout_assign_title = Label::builder()
        .label(tr("breakouts.assign_heading"))
        .xalign(0.0)
        .hexpand(true)
        .css_classes(["dim-label", "chat-time"])
        .build();
    let breakout_auto_assign_btn = Button::builder()
        .label(tr("breakouts.auto_assign"))
        .css_classes(["flat"])
        .visible(false)
        .build();
    let breakout_clear_assign_btn = Button::builder()
        .label(tr("breakouts.clear_assign"))
        .css_classes(["flat"])
        .visible(false)
        .sensitive(false)
        .build();
    breakout_assign_header.append(&breakout_assign_title);
    breakout_assign_header.append(&breakout_auto_assign_btn);
    breakout_assign_header.append(&breakout_clear_assign_btn);
    let breakout_assign_list = ListBox::builder()
        .selection_mode(gtk4::SelectionMode::None)
        .css_classes(["chat-list"])
        .build();
    let breakout_assign_scroll = ScrolledWindow::builder()
        .max_content_height(180)
        .propagate_natural_height(true)
        .hscrollbar_policy(gtk4::PolicyType::Never)
        .child(&breakout_assign_list)
        .build();
    breakout_assign_box.append(&breakout_assign_header);
    breakout_assign_box.append(&breakout_assign_scroll);

    breakouts_content.append(&breakout_setup_box);
    breakouts_content.append(&breakout_active_controls_box);
    breakouts_content.append(&breakouts_list);
    breakouts_content.append(&breakout_assign_box);

    let breakouts_scroll = ScrolledWindow::builder()
        .vexpand(true)
        .hscrollbar_policy(gtk4::PolicyType::Never)
        .child(&breakouts_content)
        .build();

    breakouts_tab.append(&breakouts_scroll);

    // Polls tab (capability-driven: shown only when backend advertises `polls`)
    let polls_tab = GtkBox::builder()
        .orientation(Orientation::Vertical)
        .spacing(8)
        .vexpand(true)
        .build();
    let poll_controls_box = GtkBox::builder()
        .orientation(Orientation::Vertical)
        .spacing(6)
        .visible(false)
        .build();
    let poll_question_entry = Entry::builder()
        .placeholder_text(tr("polls.question_placeholder"))
        .enable_emoji_completion(true)
        .hexpand(true)
        .build();
    let poll_custom_box = GtkBox::builder()
        .orientation(Orientation::Vertical)
        .spacing(4)
        .build();
    let poll_custom_options_list = ListBox::builder()
        .selection_mode(gtk4::SelectionMode::None)
        .css_classes(["chat-list"])
        .build();
    let poll_add_option_btn = Button::builder()
        .label(tr("polls.add_option"))
        .css_classes(["flat"])
        .halign(gtk4::Align::Start)
        .build();
    poll_custom_box.append(&poll_custom_options_list);
    poll_custom_box.append(&poll_add_option_btn);
    let poll_options_expander = gtk4::Expander::builder()
        .label(tr("polls.custom_options_heading"))
        .expanded(false)
        .child(&poll_custom_box)
        .build();
    let poll_btn_row = GtkBox::new(Orientation::Horizontal, 6);
    let poll_start_yn_btn = Button::builder()
        .label(tr("polls.start_yn"))
        .css_classes(["suggested-action"])
        .hexpand(true)
        .build();
    let poll_publish_btn = Button::builder()
        .label(tr("polls.publish"))
        .sensitive(false)
        .build();
    let poll_cancel_btn = Button::builder()
        .label(tr("polls.end"))
        .sensitive(false)
        .css_classes(["destructive-action"])
        .build();
    poll_btn_row.append(&poll_start_yn_btn);
    poll_btn_row.append(&poll_publish_btn);
    poll_btn_row.append(&poll_cancel_btn);
    poll_controls_box.append(&poll_question_entry);
    poll_controls_box.append(&poll_options_expander);
    poll_controls_box.append(&poll_btn_row);
    poll_controls_box.append(&Separator::new(Orientation::Horizontal));

    let poll_card = GtkBox::builder()
        .orientation(Orientation::Vertical)
        .spacing(8)
        .css_classes(["poll-card"])
        .build();
    let poll_question_label = Label::builder()
        .label(tr("polls.no_active"))
        .wrap(true)
        .xalign(0.0)
        .css_classes(["heading"])
        .build();
    let poll_status_label = Label::builder()
        .label(tr("polls.waiting_hint"))
        .wrap(true)
        .xalign(0.0)
        .css_classes(["dim-label", "chat-time"])
        .build();
    let poll_options_box = GtkBox::builder()
        .orientation(Orientation::Vertical)
        .spacing(6)
        .build();
    poll_card.append(&poll_question_label);
    poll_card.append(&poll_status_label);
    poll_card.append(&poll_options_box);
    let polls_scroll = ScrolledWindow::builder()
        .vexpand(true)
        .child(&poll_card)
        .build();

    polls_tab.append(&poll_controls_box);
    polls_tab.append(&polls_scroll);

    sidebar_stack.add_titled(&chat_tab, Some("chat"), "Chat");
    sidebar_stack.add_titled(&people_tab, Some("people"), "People");
    sidebar_stack.add_titled(&breakouts_tab, Some("breakouts"), "Breakouts");
    sidebar_stack.add_titled(&polls_tab, Some("polls"), "Polls");

    sidebar.append(&sidebar_header);
    sidebar.append(&Separator::new(Orientation::Horizontal));
    sidebar.append(&sidebar_stack);

    SidebarDrawer {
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
        breakouts_list,
        breakout_setup_box,
        breakout_active_controls_box,
        breakout_room_count_spin,
        breakout_create_btn,
        breakout_extend_btn,
        breakout_close_all_btn,
        breakout_template_dropdown,
        breakout_template_name_entry,
        breakout_template_save_btn,
        breakout_template_duplicate_btn,
        breakout_template_delete_btn,
        breakout_duration_row,
        breakout_duration_spin,
        breakout_free_join_check,
        breakout_names_box,
        breakout_names_expander,
        breakout_names_list,
        breakout_broadcast_row,
        breakout_broadcast_entry,
        breakout_broadcast_btn,
        breakout_assign_box,
        breakout_assign_title,
        breakout_auto_assign_btn,
        breakout_clear_assign_btn,
        breakout_assign_list,
        poll_controls_box,
        poll_question_entry,
        poll_options_expander,
        poll_custom_options_list,
        poll_add_option_btn,
        poll_start_yn_btn,
        poll_publish_btn,
        poll_cancel_btn,
        poll_question_label,
        poll_status_label,
        poll_options_box,
    }
}
