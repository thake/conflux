use super::*;

pub(super) struct SidebarDrawer {
    pub(super) sidebar: GtkBox,
    pub(super) sidebar_stack: Stack,
    pub(super) sidebar_title: Label,
    pub(super) sidebar_close_btn: Button,
    pub(super) chat_list: ListBox,
    pub(super) chat_scroll: ScrolledWindow,
    pub(super) chat_new_msgs_btn: Button,
    pub(super) chat_recipient_row: GtkBox,
    pub(super) chat_recipient_dropdown: gtk4::DropDown,
    pub(super) chat_view: TextView,
    pub(super) chat_buffer: TextBuffer,
    pub(super) chat_send_btn: Button,
    pub(super) typing_label: Label,
    pub(super) mod_controls_bar: GtkBox,
    pub(super) mod_mute_all_btn: Button,
    pub(super) participants_search: gtk4::SearchEntry,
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
        .width_request(220)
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
        .tooltip_text(tr("sidebar.close_tooltip"))
        .focus_on_click(false)
        .css_classes(["flat"])
        .build();
    crate::icons::set_button_portable_icon(&sidebar_close_btn, "window-close-symbolic");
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
    let chat_new_msgs_btn = Button::builder()
        .label(tr("chat.new_messages_single"))
        .halign(gtk4::Align::Center)
        .valign(gtk4::Align::End)
        .margin_bottom(8)
        .visible(false)
        .focus_on_click(false)
        .css_classes(["suggested-action", "pill", "chat-new-msgs-pill"])
        .build();
    {
        let sc = chat_scroll.clone();
        chat_new_msgs_btn.connect_clicked(move |btn| {
            btn.set_visible(false);
            let adj = sc.vadjustment();
            adj.set_value((adj.upper() - adj.page_size()).max(0.0));
        });
        let btn_adj = chat_new_msgs_btn.downgrade();
        let hide_if_bottom = move |adj: &gtk4::Adjustment| {
            if adj.value() + adj.page_size() >= adj.upper() - 32.0
                && let Some(b) = btn_adj.upgrade()
                && b.is_visible()
            {
                b.set_visible(false);
            }
        };
        let hide_val = hide_if_bottom.clone();
        chat_scroll
            .vadjustment()
            .connect_value_changed(move |adj| hide_val(adj));
        chat_scroll
            .vadjustment()
            .connect_changed(move |adj| hide_if_bottom(adj));
    }
    let chat_scroll_overlay = Overlay::builder().vexpand(true).build();
    chat_scroll_overlay.set_child(Some(&chat_scroll));
    chat_scroll_overlay.add_overlay(&chat_new_msgs_btn);
    chat_scroll_overlay.set_measure_overlay(&chat_new_msgs_btn, false);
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
        .margin_end(8)
        .ellipsize(gtk4::pango::EllipsizeMode::End)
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

    let emoji_popover = build_fast_emoji_popover(&chat_buffer, &chat_view);
    let emoji_btn = MenuButton::builder()
        .popover(&emoji_popover)
        .tooltip_text(tr("chat.emoji_tooltip"))
        .valign(gtk4::Align::End)
        .focus_on_click(false)
        .css_classes(["flat"])
        .build();
    crate::icons::set_menu_button_portable_icon(&emoji_btn, "face-smile-symbolic");
    emoji_btn.update_property(&[gtk4::accessible::Property::Label(&tr("chat.emoji_tooltip"))]);

    let chat_send_btn = Button::builder()
        .tooltip_text(tr("chat.send_tooltip"))
        .valign(gtk4::Align::End)
        .focus_on_click(false)
        .css_classes(["suggested-action"])
        .build();
    crate::icons::set_button_portable_icon(&chat_send_btn, "mail-send-symbolic");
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
        .label(tr("chat.to_label"))
        .css_classes(["dim-label", "chat-time"])
        .build();
    let everyone_lbl = tr("chat.everyone");
    let chat_recipient_dropdown = make_ellipsizing_dropdown(&[&everyone_lbl], 22);
    chat_recipient_dropdown.set_hexpand(true);
    chat_recipient_row.append(&to_lbl);
    chat_recipient_row.append(&chat_recipient_dropdown);

    chat_tab.append(&chat_scroll_overlay);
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
    mod_mute_all_box.append(&crate::icons::make_portable_icon_image_sized(
        "microphone-disabled-symbolic",
        16,
    ));
    mod_mute_all_box.append(
        &Label::builder()
            .label(tr("people.mute_all"))
            .ellipsize(gtk4::pango::EllipsizeMode::End)
            .build(),
    );
    let mod_mute_all_btn = Button::builder()
        .child(&mod_mute_all_box)
        .tooltip_text(tr("people.mute_all_tooltip"))
        .hexpand(true)
        .build();
    mod_controls_bar.append(&mod_mute_all_btn);
    let participants_search = gtk4::SearchEntry::builder()
        .placeholder_text(tr("people.search_placeholder"))
        .hexpand(true)
        .build();
    let participants_list = ListBox::builder()
        .selection_mode(gtk4::SelectionMode::None)
        .css_classes(["participants-list"])
        .build();
    {
        let list_for_search = participants_list.clone();
        participants_search.connect_search_changed(move |_| {
            list_for_search.invalidate_filter();
        });
    }
    let participants_scroll = ScrolledWindow::builder()
        .vexpand(true)
        .hscrollbar_policy(gtk4::PolicyType::Never)
        .propagate_natural_width(false)
        .child(&participants_list)
        .build();
    people_tab.append(&mod_controls_bar);
    people_tab.append(&participants_search);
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
        .margin_end(6)
        .build();

    // Phase 1: Moderator Setup controls (visible only when can_breakout_control && no active rooms)
    let breakout_setup_box = GtkBox::builder()
        .orientation(Orientation::Vertical)
        .spacing(6)
        .visible(false)
        .build();

    let breakout_template_row = GtkBox::new(Orientation::Horizontal, 6);
    let breakout_template_dropdown =
        make_ellipsizing_dropdown(&[&tr("breakouts.template_custom")], 18);
    breakout_template_dropdown.set_hexpand(true);
    breakout_template_dropdown.set_tooltip_text(Some(&tr("breakouts.template_select_tooltip")));
    breakout_template_dropdown.update_property(&[gtk4::accessible::Property::Label(&tr(
        "breakouts.template_select_tooltip",
    ))]);
    let breakout_template_duplicate_btn = Button::builder()
        .css_classes(["flat"])
        .tooltip_text(tr("breakouts.template_duplicate_tooltip"))
        .sensitive(false)
        .build();
    crate::icons::set_button_portable_icon(&breakout_template_duplicate_btn, "edit-copy-symbolic");
    breakout_template_duplicate_btn.update_property(&[gtk4::accessible::Property::Label(&tr(
        "breakouts.template_duplicate_tooltip",
    ))]);
    let breakout_template_delete_btn = Button::builder()
        .css_classes(["flat"])
        .tooltip_text(tr("breakouts.template_delete_tooltip"))
        .sensitive(false)
        .build();
    crate::icons::set_button_portable_icon(&breakout_template_delete_btn, "user-trash-symbolic");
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
        .width_chars(6)
        .hexpand(true)
        .build();
    breakout_template_name_entry.update_property(&[gtk4::accessible::Property::Label(&tr(
        "breakouts.template_name_placeholder",
    ))]);
    let breakout_template_save_lbl = Label::builder()
        .label(tr("breakouts.template_save"))
        .ellipsize(gtk4::pango::EllipsizeMode::End)
        .max_width_chars(10)
        .build();
    let breakout_template_save_btn = Button::builder()
        .child(&breakout_template_save_lbl)
        .tooltip_text(tr("breakouts.template_save"))
        .sensitive(false)
        .build();
    breakout_template_save_row.append(&breakout_template_name_entry);
    breakout_template_save_row.append(&breakout_template_save_btn);

    let breakout_rooms_row = GtkBox::new(Orientation::Horizontal, 6);
    let breakout_rooms_lbl = Label::builder()
        .label(tr("breakouts.rooms_label"))
        .xalign(0.0)
        .hexpand(true)
        .ellipsize(gtk4::pango::EllipsizeMode::End)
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
        .orientation(Orientation::Vertical)
        .spacing(2)
        .visible(false)
        .build();
    let breakout_duration_lbl = Label::builder()
        .label(tr("breakouts.duration_label"))
        .xalign(0.0)
        .hexpand(true)
        .ellipsize(gtk4::pango::EllipsizeMode::End)
        .css_classes(["dim-label", "chat-time"])
        .build();
    let breakout_duration_spin = gtk4::SpinButton::with_range(0.0, 1440.0, 1.0);
    configure_unlimited_duration_spin(&breakout_duration_spin);
    breakout_duration_spin.set_hexpand(true);
    breakout_duration_spin.set_value(0.0);
    breakout_duration_spin.update_property(&[gtk4::accessible::Property::Label(&tr(
        "breakouts.duration_label",
    ))]);
    breakout_duration_row.append(&breakout_duration_lbl);
    breakout_duration_row.append(&breakout_duration_spin);

    let breakout_free_join_lbl = Label::builder()
        .label(tr("breakouts.free_join"))
        .wrap(true)
        .xalign(0.0)
        .build();
    let breakout_free_join_check = CheckButton::builder()
        .child(&breakout_free_join_lbl)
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
    // Embed `breakout_names_list` directly inside the outer `breakouts_scroll` (no tiny 160px
    // nested scroll cap) so Room Names get full priority and space ahead of attendee assignment.
    let breakout_names_expander = gtk4::Expander::builder()
        .label(tr("breakouts.room_names_heading"))
        .expanded(false)
        .child(&breakout_names_list)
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
    let breakout_close_all_lbl = Label::builder()
        .label(tr("breakouts.close_all"))
        .ellipsize(gtk4::pango::EllipsizeMode::End)
        .build();
    let breakout_close_all_btn = Button::builder()
        .child(&breakout_close_all_lbl)
        .tooltip_text(tr("breakouts.close_all"))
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
        .width_chars(8)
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
    let breakout_assign_title = Label::builder()
        .label(tr("breakouts.assign_heading"))
        .xalign(0.0)
        .hexpand(true)
        .ellipsize(gtk4::pango::EllipsizeMode::End)
        .css_classes(["dim-label", "chat-time"])
        .build();
    let breakout_assign_actions = GtkBox::new(Orientation::Horizontal, 4);
    let auto_assign_lbl = Label::builder()
        .label(tr("breakouts.auto_assign"))
        .ellipsize(gtk4::pango::EllipsizeMode::End)
        .xalign(0.0)
        .build();
    let breakout_auto_assign_btn = Button::builder()
        .child(&auto_assign_lbl)
        .tooltip_text(tr("breakouts.auto_assign"))
        .css_classes(["flat"])
        .hexpand(true)
        .visible(false)
        .build();
    let clear_assign_lbl = Label::builder()
        .label(tr("breakouts.clear_assign"))
        .ellipsize(gtk4::pango::EllipsizeMode::End)
        .build();
    let breakout_clear_assign_btn = Button::builder()
        .child(&clear_assign_lbl)
        .tooltip_text(tr("breakouts.clear_assign"))
        .css_classes(["flat"])
        .visible(false)
        .sensitive(false)
        .build();
    breakout_assign_actions.append(&breakout_auto_assign_btn);
    breakout_assign_actions.append(&breakout_clear_assign_btn);
    let breakout_assign_list = ListBox::builder()
        .selection_mode(gtk4::SelectionMode::None)
        .css_classes(["chat-list"])
        .build();
    // Embed `breakout_assign_list` directly inside `breakouts_scroll` instead of nesting a
    // second capped `ScrolledWindow`, and keep action buttons on their own row beneath the title
    // so long localized labels (DE/ES/NL/PL) never clip horizontally.
    breakout_assign_box.append(&breakout_assign_title);
    breakout_assign_box.append(&breakout_assign_actions);
    breakout_assign_box.append(&breakout_assign_list);

    breakouts_content.append(&breakout_setup_box);
    breakouts_content.append(&breakout_active_controls_box);
    breakouts_content.append(&breakouts_list);
    breakouts_content.append(&breakout_assign_box);

    let breakouts_scroll = ScrolledWindow::builder()
        .vexpand(true)
        .propagate_natural_width(false)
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
    let poll_options_exp_lbl = Label::builder()
        .label(tr("polls.custom_options_heading"))
        .ellipsize(gtk4::pango::EllipsizeMode::End)
        .xalign(0.0)
        .build();
    let poll_options_expander = gtk4::Expander::builder()
        .label_widget(&poll_options_exp_lbl)
        .expanded(false)
        .child(&poll_custom_box)
        .build();
    let poll_start_yn_btn = Button::builder()
        .label(tr("polls.start_yn"))
        .css_classes(["suggested-action"])
        .hexpand(true)
        .build();
    let poll_actions_row = GtkBox::builder()
        .orientation(Orientation::Horizontal)
        .spacing(6)
        .homogeneous(false)
        .build();
    let poll_publish_lbl = Label::builder()
        .label(tr("polls.publish"))
        .ellipsize(gtk4::pango::EllipsizeMode::End)
        .build();
    let poll_publish_btn = Button::builder()
        .child(&poll_publish_lbl)
        .tooltip_text(tr("polls.publish"))
        .sensitive(false)
        .hexpand(true)
        .build();
    let poll_cancel_lbl = Label::builder()
        .label(tr("polls.end"))
        .ellipsize(gtk4::pango::EllipsizeMode::End)
        .build();
    let poll_cancel_btn = Button::builder()
        .child(&poll_cancel_lbl)
        .tooltip_text(tr("polls.end"))
        .sensitive(false)
        .hexpand(true)
        .css_classes(["destructive-action"])
        .build();
    poll_actions_row.append(&poll_publish_btn);
    poll_actions_row.append(&poll_cancel_btn);
    poll_controls_box.append(&poll_question_entry);
    poll_controls_box.append(&poll_options_expander);
    poll_controls_box.append(&poll_start_yn_btn);
    poll_controls_box.append(&poll_actions_row);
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
    let polls_scroll_body = GtkBox::builder()
        .orientation(Orientation::Vertical)
        .spacing(8)
        .build();
    polls_scroll_body.append(&poll_controls_box);
    polls_scroll_body.append(&poll_card);
    let polls_scroll = ScrolledWindow::builder()
        .vexpand(true)
        .hscrollbar_policy(gtk4::PolicyType::Never)
        .propagate_natural_width(false)
        .child(&polls_scroll_body)
        .build();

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
        chat_new_msgs_btn,
        chat_recipient_row,
        chat_recipient_dropdown,
        chat_view,
        chat_buffer,
        chat_send_btn,
        typing_label,
        mod_controls_bar,
        mod_mute_all_btn,
        participants_search,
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

/// Curated meeting & chat emojis rendered in a lightweight `Popover` grid.
///
/// Replaces GTK4's built-in `GtkEmojiChooser`, which synchronously parses CLDR and lays out
/// ~3,600 Noto Color Emoji widgets on the main thread (causing a multi-second UI stall).
const CHAT_QUICK_EMOJIS: &[&str] = &[
    "😀", "😂", "😊", "😍", "🤔", "😎", "😢", "😮", "👍", "👎", "👏", "🙌", "🙏", "🤝", "👋", "✋",
    "❤️", "🔥", "🎉", "✨", "⭐", "💯", "✅", "❌", "💡", "🚀", "📌", "📎", "📝", "💻", "📊", "⏰",
    "👀", "🎯", "⚡", "🛠️", "🐛", "❓", "❗", "☕", "🍕", "🎵", "🔇", "🔊", "🎥", "🖥️", "🌍", "🏆",
];

fn build_fast_emoji_popover(chat_buffer: &TextBuffer, chat_view: &TextView) -> Popover {
    let grid = gtk4::Grid::builder()
        .row_spacing(2)
        .column_spacing(2)
        .margin_top(6)
        .margin_bottom(6)
        .margin_start(6)
        .margin_end(6)
        .build();
    let popover = Popover::builder()
        .position(gtk4::PositionType::Top)
        .child(&grid)
        .build();
    for (idx, &emoji) in CHAT_QUICK_EMOJIS.iter().enumerate() {
        let btn = Button::builder()
            .label(emoji)
            .focus_on_click(false)
            .css_classes(["flat", "reaction-emoji-btn"])
            .build();
        let buf = chat_buffer.clone();
        let view_w = chat_view.downgrade();
        let pop_w = popover.downgrade();
        btn.connect_clicked(move |_| {
            buf.insert_at_cursor(emoji);
            if let Some(pop) = pop_w.upgrade() {
                pop.popdown();
            }
            if let Some(view) = view_w.upgrade() {
                view.grab_focus();
            }
        });
        grid.attach(&btn, (idx % 8) as i32, (idx / 8) as i32, 1, 1);
    }
    // Restore focus to `chat_view` whenever the popover closes (including Escape or click-outside)
    // so pressing Space afterward never falls through to global Push-to-Talk.
    let view_closed_w = chat_view.downgrade();
    popover.connect_closed(move |_| {
        let vw = view_closed_w.clone();
        gtk4::glib::idle_add_local_once(move || {
            if let Some(view) = vw.upgrade()
                && view.is_mapped()
                && view.is_sensitive()
            {
                view.grab_focus();
            }
        });
    });
    popover
}

/// Configures a breakout duration `SpinButton` (`0..=1440`) so `0` renders as localized
/// `"Unlimited"` (and parses `"Unlimited"` / `"0"` back to `0.0`).
pub(crate) fn configure_unlimited_duration_spin(spin: &gtk4::SpinButton) {
    spin.set_numeric(false);
    let min_chars = (tr("breakouts.duration_unlimited").chars().count() as i32 + 1).clamp(6, 10);
    spin.set_width_chars(min_chars);
    spin.connect_output(|s| {
        if s.value_as_int() <= 0 {
            let lbl = tr("breakouts.duration_unlimited");
            if s.text().as_str() != lbl {
                s.set_text(&lbl);
            }
            gtk4::glib::Propagation::Stop
        } else {
            gtk4::glib::Propagation::Proceed
        }
    });
    spin.connect_input(|s| {
        let raw = s.text();
        let trimmed = raw.trim();
        let unlimited = tr("breakouts.duration_unlimited");
        if trimmed.is_empty()
            || trimmed.to_lowercase() == unlimited.to_lowercase()
            || trimmed.eq_ignore_ascii_case("unlimited")
            || trimmed == "0"
        {
            return Some(Ok(0.0));
        }
        match trimmed.parse::<f64>() {
            Ok(v) if v.is_finite() => Some(Ok(v.round().clamp(0.0, 1440.0))),
            _ => Some(Err(())),
        }
    });
    spin.update();
}

pub(crate) fn make_ellipsizing_dropdown(items: &[&str], max_chars: i32) -> gtk4::DropDown {
    let factory = gtk4::SignalListItemFactory::new();
    factory.connect_setup(move |_, obj| {
        if let Some(item) = obj.downcast_ref::<gtk4::ListItem>() {
            let lbl = Label::builder()
                .xalign(0.0)
                .ellipsize(gtk4::pango::EllipsizeMode::End)
                .max_width_chars(max_chars)
                .build();
            item.set_child(Some(&lbl));
        }
    });
    factory.connect_bind(|_, obj| {
        if let Some(item) = obj.downcast_ref::<gtk4::ListItem>()
            && let Some(lbl) = item.child().and_downcast::<Label>()
            && let Some(so) = item.item().and_downcast::<gtk4::StringObject>()
        {
            lbl.set_text(&so.string());
        }
    });
    let list_factory = gtk4::SignalListItemFactory::new();
    list_factory.connect_setup(|_, obj| {
        if let Some(item) = obj.downcast_ref::<gtk4::ListItem>() {
            let lbl = Label::builder().xalign(0.0).build();
            item.set_child(Some(&lbl));
        }
    });
    list_factory.connect_bind(|_, obj| {
        if let Some(item) = obj.downcast_ref::<gtk4::ListItem>()
            && let Some(lbl) = item.child().and_downcast::<Label>()
            && let Some(so) = item.item().and_downcast::<gtk4::StringObject>()
        {
            lbl.set_text(&so.string());
        }
    });
    let dd = gtk4::DropDown::new(Some(gtk4::StringList::new(items)), gtk4::Expression::NONE);
    dd.set_factory(Some(&factory));
    dd.set_list_factory(Some(&list_factory));
    dd
}
