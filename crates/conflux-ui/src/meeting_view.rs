use crate::i18n::tr;
use crate::theme::{DockStyle, make_dock_button};
use gtk4::glib;
use gtk4::prelude::*;
use gtk4::{
    Box as GtkBox, Button, CheckButton, ContentFit, EmojiChooser, Entry, EventControllerMotion,
    Label, ListBox, MenuButton, Orientation, Overflow, Overlay, Paned, Picture, ScrolledWindow,
    Separator, Stack, StackTransitionType, TextBuffer, TextView, WrapMode,
};
use std::cell::RefCell;
use std::rc::Rc;

pub(crate) struct MeetingView {
    pub(crate) root: GtkBox,
    pub(crate) stage_container: GtkBox,
    pub(crate) video_picture: Picture,
    pub(crate) local_preview_picture: Picture,
    pub(crate) local_preview_frame: Overlay,
    pub(crate) fullscreen_overlay_btn: Button,
    pub(crate) diagnostics_hud: GtkBox,
    pub(crate) diagnostics_hud_body: Label,
    pub(crate) diagnostics_hud_close_btn: Button,
    pub(crate) sidebar: GtkBox,
    pub(crate) sidebar_stack: Stack,
    pub(crate) sidebar_title: Label,
    pub(crate) sidebar_close_btn: Button,
    pub(crate) chat_list: ListBox,
    pub(crate) chat_scroll: ScrolledWindow,
    pub(crate) chat_recipient_row: GtkBox,
    pub(crate) chat_recipient_dropdown: gtk4::DropDown,
    pub(crate) chat_view: TextView,
    pub(crate) chat_buffer: TextBuffer,
    pub(crate) chat_send_btn: Button,
    pub(crate) typing_label: Label,
    pub(crate) mod_controls_bar: GtkBox,
    pub(crate) mod_mute_all_btn: Button,
    pub(crate) participants_list: ListBox,
    pub(crate) reaction_toast_label: Label,
    pub(crate) reactions_btn: MenuButton,
    pub(crate) reaction_buttons: Vec<(String, Button)>,
    pub(crate) whiteboard_draw_bar: GtkBox,
    pub(crate) wb_draw_toggle_btn: gtk4::ToggleButton,
    pub(crate) wb_color_btn: Button,
    pub(crate) wb_clear_btn: Button,
    pub(crate) breakouts_list: ListBox,
    pub(crate) breakout_controls_box: GtkBox,
    pub(crate) breakout_active_banner: GtkBox,
    pub(crate) breakout_active_label: Label,
    pub(crate) breakout_leave_btn: Button,
    pub(crate) breakout_room_count_spin: gtk4::SpinButton,
    pub(crate) breakout_create_btn: Button,
    pub(crate) breakout_close_all_btn: Button,
    pub(crate) breakout_broadcast_entry: Entry,
    pub(crate) breakout_broadcast_btn: Button,
    pub(crate) poll_controls_box: GtkBox,
    pub(crate) poll_question_entry: Entry,
    pub(crate) poll_start_yn_btn: Button,
    pub(crate) poll_publish_btn: Button,
    pub(crate) poll_cancel_btn: Button,
    pub(crate) poll_question_label: Label,
    pub(crate) poll_status_label: Label,
    pub(crate) poll_options_box: GtkBox,
    pub(crate) controls_wrap: GtkBox,
    pub(crate) mic_btn: Button,
    pub(crate) speaker_btn: Button,
    pub(crate) cam_btn: Button,
    pub(crate) share_btn: Button,
    pub(crate) raise_hand_btn: Button,
    pub(crate) people_dock_btn: Button,
    pub(crate) breakouts_dock_btn: Button,
    pub(crate) polls_dock_btn: Button,
    pub(crate) presenter_dock_btn: Button,
    pub(crate) sidebar_dock_btn: Button,
    pub(crate) leave_btn: Button,
}

impl MeetingView {
    pub(crate) fn new(
        hide_self_check: &CheckButton,
        fullscreen_check: &CheckButton,
        stack: &Stack,
    ) -> Self {
        let meeting_root = GtkBox::builder()
            .orientation(Orientation::Vertical)
            .spacing(0)
            .css_classes(["meeting-root"])
            .build();
        let paned = Paned::builder()
            .orientation(Orientation::Horizontal)
            .vexpand(true)
            .wide_handle(true)
            .resize_start_child(true)
            .resize_end_child(false)
            .shrink_start_child(true)
            .shrink_end_child(true)
            .position(820)
            .build();

        // Dynamic dark stage container rebuilt according to selected LayoutMode
        let stage_container = GtkBox::builder()
            .orientation(Orientation::Vertical)
            .hexpand(true)
            .vexpand(true)
            .css_classes(["meeting-stage"])
            .build();
        let video_picture = Picture::builder()
            .hexpand(true)
            .vexpand(true)
            .can_shrink(true)
            .content_fit(ContentFit::Contain)
            .build();

        // Compact rounded self-view PiP strictly clamped to 184x104 regardless of webcam resolution
        let local_preview_picture = Picture::builder()
            .hexpand(true)
            .vexpand(true)
            .can_shrink(true)
            .content_fit(ContentFit::Cover)
            .build();
        let local_preview_clamp = ScrolledWindow::builder()
            .hscrollbar_policy(gtk4::PolicyType::External)
            .vscrollbar_policy(gtk4::PolicyType::External)
            .propagate_natural_width(false)
            .propagate_natural_height(false)
            .min_content_width(184)
            .max_content_width(184)
            .min_content_height(104)
            .max_content_height(104)
            .child(&local_preview_picture)
            .build();
        let local_preview_pill = Label::builder()
            .label("You")
            .halign(gtk4::Align::Start)
            .valign(gtk4::Align::End)
            .margin_start(4)
            .margin_bottom(4)
            .css_classes(["name-pill"])
            .build();
        let local_preview_hide_btn = Button::builder()
            .icon_name("window-close-symbolic")
            .tooltip_text("Hide self-view")
            .halign(gtk4::Align::End)
            .valign(gtk4::Align::Start)
            .margin_end(6)
            .margin_top(6)
            .focus_on_click(false)
            .visible(false)
            .css_classes(["pip-close-btn"])
            .build();
        let local_preview_frame = Overlay::builder()
            .width_request(184)
            .height_request(104)
            .halign(gtk4::Align::End)
            .valign(gtk4::Align::End)
            .margin_end(14)
            .margin_bottom(14)
            .overflow(Overflow::Hidden)
            .css_classes(["self-pip"])
            .visible(false)
            .build();
        local_preview_frame.set_child(Some(&local_preview_clamp));
        local_preview_frame.add_overlay(&local_preview_pill);
        local_preview_frame.add_overlay(&local_preview_hide_btn);
        {
            let pip_motion = EventControllerMotion::new();
            let hide_enter = local_preview_hide_btn.clone();
            pip_motion.connect_enter(move |_, _, _| hide_enter.set_visible(true));
            let hide_leave = local_preview_hide_btn.clone();
            pip_motion.connect_leave(move |_| hide_leave.set_visible(false));
            local_preview_frame.add_controller(pip_motion);
        }
        {
            let hide_self_c = hide_self_check.clone();
            local_preview_hide_btn.connect_clicked(move |_| {
                hide_self_c.set_active(true);
            });
        }

        // Return to Lobby button (placed inside the bottom floating control dock so it never covers video)
        let breakout_active_banner = GtkBox::builder()
            .orientation(Orientation::Horizontal)
            .spacing(4)
            .visible(false)
            .build();
        let breakout_leave_btn = make_dock_button(
            "go-previous-symbolic",
            "Return to Lobby",
            "Return to the main room (lobby)",
            DockStyle::Active,
        );
        breakout_leave_btn.set_widget_name("dock-icon-only");
        crate::theme::set_dock_btn_state(
            &breakout_leave_btn,
            "go-previous-symbolic",
            "Return to Lobby",
            DockStyle::Active,
        );
        breakout_leave_btn.set_tooltip_text(Some("Return to Lobby"));
        breakout_active_banner.append(&breakout_leave_btn);
        breakout_active_banner.append(&Separator::new(Orientation::Vertical));

        // Breakout room name & countdown pill (mounted in the HeaderBar by app.rs)
        let breakout_active_label = Label::builder()
            .label("In Breakout Room")
            .valign(gtk4::Align::Center)
            .visible(false)
            .css_classes(["protocol-badge"])
            .build();
        {
            let lbl_vis = breakout_active_label.clone();
            breakout_active_banner.connect_visible_notify(move |b| {
                let active = b.property::<bool>("visible");
                lbl_vis.set_visible(active);
                if active && let Some(wrap) = b.parent().and_then(|p| p.parent()) {
                    wrap.set_visible(true);
                }
            });
            let btn_tip = breakout_leave_btn.clone();
            breakout_active_label.connect_label_notify(move |lbl| {
                let text = lbl.text();
                if text.is_empty() {
                    btn_tip.set_tooltip_text(Some("Return to Lobby"));
                } else {
                    btn_tip.set_tooltip_text(Some(&format!("Return to Lobby ({text})")));
                }
            });
        }

        // Top-right stage overlay: Fullscreen toggle (always accessible on the stage)
        let fullscreen_overlay_btn = make_dock_button(
            "view-fullscreen-symbolic",
            "Fullscreen",
            &tr("dock.fullscreen_tooltip"),
            DockStyle::Normal,
        );
        fullscreen_overlay_btn.set_widget_name("dock-icon-only");
        crate::theme::set_dock_btn_state(
            &fullscreen_overlay_btn,
            "view-fullscreen-symbolic",
            "Fullscreen",
            DockStyle::Normal,
        );
        fullscreen_overlay_btn.set_tooltip_text(Some(&tr("dock.fullscreen_tooltip")));
        fullscreen_overlay_btn.set_halign(gtk4::Align::End);
        fullscreen_overlay_btn.set_valign(gtk4::Align::Start);
        fullscreen_overlay_btn.set_margin_end(14);
        fullscreen_overlay_btn.set_margin_top(14);

        let reaction_toast_label = Label::builder()
            .label("")
            .halign(gtk4::Align::Center)
            .valign(gtk4::Align::Start)
            .margin_top(14)
            .visible(false)
            .css_classes(["protocol-badge"])
            .build();

        let whiteboard_draw_bar = GtkBox::builder()
            .orientation(Orientation::Horizontal)
            .spacing(4)
            .halign(gtk4::Align::Start)
            .valign(gtk4::Align::Start)
            .margin_start(14)
            .margin_top(14)
            .visible(false)
            .css_classes(["wb-toolbar"])
            .build();
        let wb_draw_toggle_btn = gtk4::ToggleButton::builder()
            .icon_name("document-edit-symbolic")
            .tooltip_text("Draw on Whiteboard")
            .focus_on_click(false)
            .build();
        let wb_color_btn = Button::builder()
            .label("● Red")
            .tooltip_text("Cycle pen color")
            .focus_on_click(false)
            .build();
        let wb_clear_btn = Button::builder()
            .icon_name("edit-clear-symbolic")
            .tooltip_text("Clear whiteboard annotations")
            .focus_on_click(false)
            .build();
        whiteboard_draw_bar.append(&wb_draw_toggle_btn);
        whiteboard_draw_bar.append(&wb_color_btn);
        whiteboard_draw_bar.append(&wb_clear_btn);

        let diagnostics_hud = GtkBox::builder()
            .orientation(Orientation::Vertical)
            .spacing(4)
            .halign(gtk4::Align::Start)
            .valign(gtk4::Align::Start)
            .margin_start(14)
            .margin_top(64)
            .visible(false)
            .css_classes(["diagnostics-hud"])
            .build();
        let diagnostics_hud_header = GtkBox::builder()
            .orientation(Orientation::Horizontal)
            .spacing(10)
            .build();
        let diagnostics_hud_title = Label::builder()
            .label(tr("hud.title"))
            .xalign(0.0)
            .hexpand(true)
            .css_classes(["diagnostics-hud-title"])
            .build();
        let diagnostics_hud_close_btn = Button::builder()
            .icon_name("window-close-symbolic")
            .focus_on_click(false)
            .css_classes(["diagnostics-hud-close"])
            .build();
        diagnostics_hud_header.append(&diagnostics_hud_title);
        diagnostics_hud_header.append(&diagnostics_hud_close_btn);
        let diagnostics_hud_body = Label::builder()
            .label("Codec: —\nQuality: —\nSimulcast: —\nNetwork: —\nE2EE: —")
            .xalign(0.0)
            .selectable(true)
            .css_classes(["diagnostics-hud-body"])
            .build();
        diagnostics_hud.append(&diagnostics_hud_header);
        diagnostics_hud.append(&diagnostics_hud_body);

        let stage_overlay = Overlay::builder()
            .hexpand(true)
            .vexpand(true)
            .margin_top(2)
            .margin_bottom(4)
            .margin_start(4)
            .margin_end(4)
            .overflow(Overflow::Hidden)
            .css_classes(["meeting-stage"])
            .build();
        stage_overlay.set_child(Some(&stage_container));
        stage_overlay.add_overlay(&local_preview_frame);
        stage_overlay.add_overlay(&fullscreen_overlay_btn);
        stage_overlay.add_overlay(&reaction_toast_label);
        stage_overlay.add_overlay(&whiteboard_draw_bar);
        stage_overlay.add_overlay(&diagnostics_hud);
        paned.set_start_child(Some(&stage_overlay));

        // Tabbed Sidebar Drawer: Chat | People
        let sidebar = GtkBox::builder()
            .orientation(Orientation::Vertical)
            .spacing(8)
            .margin_top(8)
            .margin_bottom(6)
            .margin_start(4)
            .margin_end(8)
            .width_request(320)
            .css_classes(["sidebar-drawer"])
            .build();

        let sidebar_stack = Stack::builder()
            .transition_type(StackTransitionType::Crossfade)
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

        let chat_send_btn = Button::builder()
            .icon_name("mail-send-symbolic")
            .tooltip_text(tr("chat.send_tooltip"))
            .valign(gtk4::Align::End)
            .css_classes(["suggested-action"])
            .build();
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

        // Breakouts tab (capability-driven: shown only when backend advertises `breakout_rooms`)
        let breakouts_tab = GtkBox::builder()
            .orientation(Orientation::Vertical)
            .spacing(8)
            .vexpand(true)
            .build();

        let breakout_controls_box = GtkBox::builder()
            .orientation(Orientation::Vertical)
            .spacing(6)
            .visible(false)
            .build();
        let breakout_btn_row = GtkBox::new(Orientation::Horizontal, 6);
        let breakout_room_count_spin = gtk4::SpinButton::with_range(1.0, 24.0, 1.0);
        breakout_room_count_spin.set_value(15.0);
        breakout_room_count_spin.set_width_chars(2);
        breakout_room_count_spin.set_tooltip_text(Some(&tr("breakouts.room_count_tooltip")));
        let breakout_create_btn = Button::builder()
            .label(tr("breakouts.create_rooms"))
            .css_classes(["suggested-action"])
            .hexpand(true)
            .build();
        let breakout_close_all_btn = Button::builder()
            .label(tr("breakouts.close_all"))
            .css_classes(["destructive-action"])
            .build();
        breakout_btn_row.append(&breakout_room_count_spin);
        breakout_btn_row.append(&breakout_create_btn);
        breakout_btn_row.append(&breakout_close_all_btn);

        let breakout_broadcast_row = GtkBox::new(Orientation::Horizontal, 6);
        let breakout_broadcast_entry = Entry::builder()
            .placeholder_text(tr("breakouts.broadcast_placeholder"))
            .hexpand(true)
            .build();
        let breakout_broadcast_btn = Button::with_label(&tr("breakouts.send"));
        breakout_broadcast_row.append(&breakout_broadcast_entry);
        breakout_broadcast_row.append(&breakout_broadcast_btn);

        breakout_controls_box.append(&breakout_btn_row);
        breakout_controls_box.append(&breakout_broadcast_row);
        breakout_controls_box.append(&Separator::new(Orientation::Horizontal));

        let breakouts_list = ListBox::builder()
            .selection_mode(gtk4::SelectionMode::None)
            .css_classes(["chat-list"])
            .build();
        let breakouts_scroll = ScrolledWindow::builder()
            .vexpand(true)
            .child(&breakouts_list)
            .build();

        breakouts_tab.append(&breakout_controls_box);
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
            .hexpand(true)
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
        paned.set_end_child(Some(&sidebar));

        // Floating Icon-First Control Dock (overlaid at bottom-center of the dark stage)
        let controls_wrap = GtkBox::builder()
            .orientation(Orientation::Horizontal)
            .halign(gtk4::Align::Center)
            .valign(gtk4::Align::End)
            .margin_bottom(14)
            .build();
        let controls = GtkBox::builder()
            .orientation(Orientation::Horizontal)
            .spacing(4)
            .css_classes(["control-dock"])
            .build();
        let mic_btn = make_dock_button(
            "microphone-disabled-symbolic",
            &tr("dock.muted"),
            &tr("dock.mic_tooltip"),
            DockStyle::Danger,
        );
        mic_btn.set_widget_name("dock-icon-only");
        crate::theme::set_dock_btn_state(
            &mic_btn,
            "microphone-disabled-symbolic",
            &tr("dock.muted"),
            DockStyle::Danger,
        );
        let speaker_btn = make_dock_button(
            "audio-volume-high-symbolic",
            &tr("dock.audio"),
            &tr("dock.audio_tooltip"),
            DockStyle::Normal,
        );
        let cam_btn = make_dock_button(
            "camera-disabled-symbolic",
            &tr("dock.camera"),
            &tr("dock.camera_tooltip"),
            DockStyle::Danger,
        );
        cam_btn.set_widget_name("dock-icon-only");
        crate::theme::set_dock_btn_state(
            &cam_btn,
            "camera-disabled-symbolic",
            &tr("dock.camera"),
            DockStyle::Danger,
        );
        let share_btn = make_dock_button(
            "screen-shared-symbolic",
            &tr("dock.share"),
            &tr("dock.share_tooltip"),
            DockStyle::Normal,
        );
        share_btn.set_widget_name("dock-icon-only");
        crate::theme::set_dock_btn_state(
            &share_btn,
            "screen-shared-symbolic",
            &tr("dock.share"),
            DockStyle::Normal,
        );
        let raise_hand_btn = make_dock_button(
            "conflux-hand-symbolic",
            &tr("dock.raise_hand"),
            &tr("dock.raise_hand_tooltip"),
            DockStyle::Normal,
        );
        raise_hand_btn.set_widget_name("dock-icon-only");
        crate::theme::set_dock_btn_state(
            &raise_hand_btn,
            "conflux-hand-symbolic",
            &tr("dock.raise_hand"),
            DockStyle::Normal,
        );
        raise_hand_btn.set_visible(false);
        let people_dock_btn = make_dock_button(
            "system-users-symbolic",
            &tr("dock.people"),
            &tr("dock.people_tooltip"),
            DockStyle::Normal,
        );
        let breakouts_dock_btn = make_dock_button(
            "view-grid-symbolic",
            &tr("dock.rooms"),
            &tr("dock.rooms_tooltip"),
            DockStyle::Normal,
        );
        breakouts_dock_btn.set_visible(false);
        let polls_dock_btn = make_dock_button(
            "view-list-symbolic",
            &tr("dock.polls"),
            &tr("dock.polls_tooltip"),
            DockStyle::Normal,
        );
        polls_dock_btn.set_visible(false);
        let presenter_dock_btn = make_dock_button(
            "window-new-symbolic",
            &tr("dock.presenter_view"),
            &tr("dock.presenter_view_tooltip"),
            DockStyle::Normal,
        );
        presenter_dock_btn.set_visible(false);
        let sidebar_dock_btn = make_dock_button(
            "chat-message-new-symbolic",
            &tr("dock.chat"),
            &tr("dock.chat_tooltip"),
            DockStyle::Active,
        );
        sidebar_dock_btn.set_widget_name("dock-icon-only");
        crate::theme::set_dock_btn_state(
            &sidebar_dock_btn,
            "chat-message-new-symbolic",
            &tr("dock.chat"),
            DockStyle::Active,
        );
        let leave_btn = make_dock_button(
            "call-stop-symbolic",
            &tr("dock.leave"),
            &tr("dock.leave_tooltip"),
            DockStyle::Leave,
        );
        leave_btn.set_widget_name("dock-icon-only");
        crate::theme::set_dock_btn_state(
            &leave_btn,
            "call-stop-symbolic",
            &tr("dock.leave"),
            DockStyle::Leave,
        );

        let more_popover = gtk4::Popover::builder()
            .position(gtk4::PositionType::Top)
            .autohide(true)
            .css_classes(["dark-popover"])
            .build();
        let more_box = GtkBox::builder()
            .orientation(Orientation::Vertical)
            .spacing(4)
            .margin_top(8)
            .margin_bottom(8)
            .margin_start(8)
            .margin_end(8)
            .width_request(180)
            .build();
        for btn in [
            &speaker_btn,
            &presenter_dock_btn,
            &people_dock_btn,
            &breakouts_dock_btn,
            &polls_dock_btn,
        ] {
            btn.set_hexpand(true);
            let pop = more_popover.clone();
            btn.connect_clicked(move |_| pop.popdown());
            more_box.append(btn);
        }
        more_popover.set_child(Some(&more_box));

        let more_btn = gtk4::MenuButton::builder()
            .icon_name("view-more-symbolic")
            .popover(&more_popover)
            .tooltip_text(tr("dock.more_tooltip"))
            .focus_on_click(false)
            .css_classes(["dock-more-btn"])
            .build();

        let reactions_popover = gtk4::Popover::builder()
            .position(gtk4::PositionType::Top)
            .autohide(true)
            .css_classes(["dark-popover"])
            .build();
        let reactions_row = GtkBox::builder()
            .orientation(Orientation::Horizontal)
            .spacing(4)
            .margin_top(6)
            .margin_bottom(6)
            .margin_start(6)
            .margin_end(6)
            .build();
        let mut reaction_buttons: Vec<(String, Button)> = Vec::new();
        for emoji in ["👍", "👏", "❤️", "🎉", "😂", "☕"] {
            let b = Button::builder()
                .label(emoji)
                .focus_on_click(false)
                .css_classes(["flat"])
                .build();
            let pop = reactions_popover.clone();
            b.connect_clicked(move |_| pop.popdown());
            reactions_row.append(&b);
            reaction_buttons.push((emoji.to_string(), b));
        }
        reactions_popover.set_child(Some(&reactions_row));
        let reactions_btn = MenuButton::builder()
            .icon_name("face-smile-symbolic")
            .popover(&reactions_popover)
            .tooltip_text("Send Reaction")
            .focus_on_click(false)
            .visible(false)
            .css_classes(["dock-more-btn"])
            .build();

        // Keep only the core always-needed call controls on the floating stage bar
        // so it never overflows or gets cut off on narrower windows.
        controls.append(&breakout_active_banner);
        controls.append(&mic_btn);
        controls.append(&cam_btn);
        controls.append(&share_btn);
        controls.append(&raise_hand_btn);
        controls.append(&reactions_btn);
        controls.append(&Separator::new(Orientation::Vertical));
        controls.append(&sidebar_dock_btn);
        controls.append(&more_btn);
        controls.append(&Separator::new(Orientation::Vertical));
        controls.append(&leave_btn);
        controls_wrap.append(&controls);
        stage_overlay.add_overlay(&controls_wrap);

        // Auto-hide the floating dock after 4s of pointer inactivity on the stage (reappears on move)
        {
            let dock_hovered = Rc::new(RefCell::new(false));
            let more_open = Rc::new(RefCell::new(false));
            let reactions_open = Rc::new(RefCell::new(false));
            let last_motion = Rc::new(RefCell::new(std::time::Instant::now()));

            {
                let mo_show = Rc::clone(&more_open);
                more_popover.connect_show(move |_| *mo_show.borrow_mut() = true);
                let mo_close = Rc::clone(&more_open);
                let lm_close = Rc::clone(&last_motion);
                more_popover.connect_closed(move |_| {
                    *mo_close.borrow_mut() = false;
                    *lm_close.borrow_mut() = std::time::Instant::now();
                });
            }
            {
                let ro_show = Rc::clone(&reactions_open);
                reactions_popover.connect_show(move |_| *ro_show.borrow_mut() = true);
                let ro_close = Rc::clone(&reactions_open);
                let lm_close = Rc::clone(&last_motion);
                reactions_popover.connect_closed(move |_| {
                    *ro_close.borrow_mut() = false;
                    *lm_close.borrow_mut() = std::time::Instant::now();
                });
            }

            let dock_motion = EventControllerMotion::new();
            let h_enter = Rc::clone(&dock_hovered);
            dock_motion.connect_enter(move |_, _, _| *h_enter.borrow_mut() = true);
            let h_leave = Rc::clone(&dock_hovered);
            let lm_leave = Rc::clone(&last_motion);
            dock_motion.connect_leave(move |_| {
                *h_leave.borrow_mut() = false;
                *lm_leave.borrow_mut() = std::time::Instant::now();
            });
            controls_wrap.add_controller(dock_motion);

            let stage_motion = EventControllerMotion::new();
            let lm_move = Rc::clone(&last_motion);
            let dock_show = controls_wrap.clone();
            let fs_check_ref = fullscreen_check.clone();
            let stage_ov_weak = stage_overlay.downgrade();
            stage_motion.connect_motion(move |_, _, y| {
                *lm_move.borrow_mut() = std::time::Instant::now();
                if !fs_check_ref.is_active() {
                    dock_show.set_visible(true);
                } else if let Some(ov) = stage_ov_weak.upgrade() {
                    // In Fullscreen mode, reveal the dock whenever the pointer approaches the bottom strip.
                    let h = ov.height() as f64;
                    if h <= 0.0 || y >= (h - 140.0).max(0.0) {
                        dock_show.set_visible(true);
                    }
                }
            });
            stage_overlay.add_controller(stage_motion);

            {
                let lm_vis = Rc::clone(&last_motion);
                controls_wrap.connect_visible_notify(move |w| {
                    if w.property::<bool>("visible") {
                        *lm_vis.borrow_mut() = std::time::Instant::now();
                    }
                });
            }

            {
                let lm_stack = Rc::clone(&last_motion);
                let h_stack = Rc::clone(&dock_hovered);
                let dock_stack = controls_wrap.downgrade();
                stack.connect_visible_child_name_notify(move |s| {
                    if s.visible_child_name().as_deref() == Some("meeting") {
                        *lm_stack.borrow_mut() = std::time::Instant::now();
                        *h_stack.borrow_mut() = false;
                        if let Some(dock) = dock_stack.upgrade() {
                            dock.set_visible(true);
                        }
                    }
                });
            }

            let dock_timer = controls_wrap.downgrade();
            let h_timer = Rc::clone(&dock_hovered);
            let mo_timer = Rc::clone(&more_open);
            let ro_timer = Rc::clone(&reactions_open);
            let lm_timer = Rc::clone(&last_motion);
            let stack_timer = stack.downgrade();
            glib::timeout_add_seconds_local(1, move || {
                let (Some(dock_timer), Some(stack_timer)) =
                    (dock_timer.upgrade(), stack_timer.upgrade())
                else {
                    return glib::ControlFlow::Break;
                };
                if stack_timer.visible_child_name().as_deref() == Some("meeting")
                    && !*h_timer.borrow()
                    && !*mo_timer.borrow()
                    && !*ro_timer.borrow()
                    && lm_timer.borrow().elapsed().as_secs() >= 4
                {
                    dock_timer.set_visible(false);
                }
                glib::ControlFlow::Continue
            });
        }

        meeting_root.append(&paned);

        Self {
            root: meeting_root,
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
        }
    }
}
