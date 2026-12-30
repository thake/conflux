use crate::i18n::tr;
use crate::theme::{DockStyle, make_dock_button};
use gtk4::prelude::*;
use gtk4::{
    Box as GtkBox, Button, CenterBox, CheckButton, ContentFit, Entry, Label, ListBox, MenuButton,
    Orientation, Overflow, Overlay, Paned, Picture, Popover, ScrolledWindow, Separator, Stack,
    StackTransitionType, TextBuffer, TextView, WrapMode,
};

mod drawer;
mod self_pip;
pub(crate) use drawer::{configure_unlimited_duration_spin, make_ellipsizing_dropdown};
pub(crate) use self_pip::{
    build_docked_self_tile, local_preview_paintable, set_docked_self_speaking,
    sync_docked_self_paintable,
};

pub(crate) struct MeetingView {
    pub(crate) root: GtkBox,
    pub(crate) stage_container: GtkBox,
    pub(crate) video_picture: Picture,
    pub(crate) local_preview_picture: Picture,
    pub(crate) local_preview_clamp: ScrolledWindow,
    pub(crate) local_preview_frame: Overlay,
    pub(crate) local_preview_hand_badge: Label,
    pub(crate) local_preview_reaction_badge: Label,
    pub(crate) local_preview_mute_badge: gtk4::Image,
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
    pub(crate) chat_new_msgs_btn: Button,
    pub(crate) chat_recipient_row: GtkBox,
    pub(crate) chat_recipient_dropdown: gtk4::DropDown,
    pub(crate) chat_view: TextView,
    pub(crate) chat_buffer: TextBuffer,
    pub(crate) chat_send_btn: Button,
    pub(crate) typing_label: Label,
    pub(crate) mod_controls_bar: GtkBox,
    pub(crate) mod_mute_all_btn: Button,
    pub(crate) participants_search: gtk4::SearchEntry,
    pub(crate) participants_list: ListBox,
    pub(crate) reaction_toast_label: Label,
    pub(crate) reactions_btn: MenuButton,
    pub(crate) reactions_grid: GtkBox,
    pub(crate) whiteboard_draw_bar: GtkBox,
    pub(crate) pres_prev_btn: Button,
    pub(crate) pres_page_label: Label,
    pub(crate) pres_next_btn: Button,
    pub(crate) pres_upload_btn: Button,
    pub(crate) pres_more_upload_btn: Button,
    pub(crate) wb_draw_toggle_btn: gtk4::ToggleButton,
    pub(crate) wb_color_btn: Button,
    pub(crate) wb_clear_btn: Button,
    pub(crate) breakouts_list: ListBox,
    pub(crate) breakout_setup_box: GtkBox,
    pub(crate) breakout_active_controls_box: GtkBox,
    pub(crate) breakout_active_banner: GtkBox,
    pub(crate) breakout_active_label: Label,
    pub(crate) breakout_leave_btn: Button,
    pub(crate) breakout_room_count_spin: gtk4::SpinButton,
    pub(crate) breakout_create_btn: Button,
    pub(crate) breakout_extend_btn: Button,
    pub(crate) breakout_close_all_btn: Button,
    pub(crate) breakout_template_dropdown: gtk4::DropDown,
    pub(crate) breakout_template_name_entry: Entry,
    pub(crate) breakout_template_save_btn: Button,
    pub(crate) breakout_template_duplicate_btn: Button,
    pub(crate) breakout_template_delete_btn: Button,
    pub(crate) breakout_duration_row: GtkBox,
    pub(crate) breakout_duration_spin: gtk4::SpinButton,
    pub(crate) breakout_free_join_check: CheckButton,
    pub(crate) breakout_names_box: GtkBox,
    pub(crate) breakout_names_expander: gtk4::Expander,
    pub(crate) breakout_names_list: ListBox,
    pub(crate) breakout_broadcast_row: GtkBox,
    pub(crate) breakout_broadcast_entry: Entry,
    pub(crate) breakout_broadcast_btn: Button,
    pub(crate) breakout_assign_box: GtkBox,
    pub(crate) breakout_assign_title: Label,
    pub(crate) breakout_auto_assign_btn: Button,
    pub(crate) breakout_clear_assign_btn: Button,
    pub(crate) breakout_assign_list: ListBox,
    pub(crate) poll_controls_box: GtkBox,
    pub(crate) poll_question_entry: Entry,
    pub(crate) poll_options_expander: gtk4::Expander,
    pub(crate) poll_custom_options_list: ListBox,
    pub(crate) poll_add_option_btn: Button,
    pub(crate) poll_start_yn_btn: Button,
    pub(crate) poll_publish_btn: Button,
    pub(crate) poll_cancel_btn: Button,
    pub(crate) poll_question_label: Label,
    pub(crate) poll_status_label: Label,
    pub(crate) poll_options_box: GtkBox,
    pub(crate) controls_wrap: GtkBox,
    pub(crate) stage_pager_slot: GtkBox,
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
    pub(crate) more_btn: MenuButton,
    pub(crate) leave_btn: Button,
}

impl MeetingView {
    pub(crate) fn new(hide_self_check: &CheckButton, enlarge_self_check: &CheckButton) -> Self {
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
        let self_pip = self_pip::build_self_pip(hide_self_check, enlarge_self_check);
        let local_preview_picture = self_pip.picture;
        let local_preview_clamp = self_pip.clamp;
        let local_preview_frame = self_pip.frame;
        let local_preview_hand_badge = self_pip.hand_badge;
        let local_preview_reaction_badge = self_pip.reaction_badge;
        let local_preview_mute_badge = self_pip.mute_badge;

        // Return to Main Room button (placed inside the bottom floating control dock so it never covers video)
        let breakout_active_banner = GtkBox::builder()
            .orientation(Orientation::Horizontal)
            .spacing(4)
            .visible(false)
            .build();
        let main_room_lbl = tr("breakouts.main_room");
        let return_main_tip = tr("breakouts.return_main");
        let breakout_leave_btn = make_dock_button(
            "go-previous-symbolic",
            &main_room_lbl,
            &return_main_tip,
            DockStyle::Active,
        );
        crate::theme::set_dock_btn_state(
            &breakout_leave_btn,
            "go-previous-symbolic",
            &main_room_lbl,
            DockStyle::Active,
        );
        breakout_leave_btn.set_tooltip_text(Some(&return_main_tip));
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
                let base = tr("breakouts.return_main");
                if text.is_empty() {
                    btn_tip.set_tooltip_text(Some(&base));
                } else {
                    btn_tip.set_tooltip_text(Some(&format!("{base} ({text})")));
                }
            });
        }

        // Top-right stage overlay: Fullscreen toggle (always accessible on the stage)
        let fullscreen_overlay_btn = make_dock_button(
            "view-fullscreen-symbolic",
            &tr("dock.fullscreen"),
            &tr("dock.fullscreen_tooltip"),
            DockStyle::Normal,
        );
        fullscreen_overlay_btn.set_widget_name("dock-icon-only");
        crate::theme::set_dock_btn_state(
            &fullscreen_overlay_btn,
            "view-fullscreen-symbolic",
            &tr("dock.fullscreen"),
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
        let pres_prev_btn = Button::builder()
            .tooltip_text(tr("presentation.prev_slide"))
            .sensitive(false)
            .focus_on_click(false)
            .build();
        crate::icons::set_button_portable_icon(&pres_prev_btn, "go-previous-symbolic");
        pres_prev_btn.update_property(&[gtk4::accessible::Property::Label(&tr(
            "presentation.prev_slide",
        ))]);
        let pres_page_label = Label::builder()
            .label("1 / 1")
            .margin_start(4)
            .margin_end(4)
            .css_classes(["caption-heading"])
            .build();
        let pres_next_btn = Button::builder()
            .tooltip_text(tr("presentation.next_slide"))
            .sensitive(false)
            .focus_on_click(false)
            .build();
        crate::icons::set_button_portable_icon(&pres_next_btn, "go-next-symbolic");
        pres_next_btn.update_property(&[gtk4::accessible::Property::Label(&tr(
            "presentation.next_slide",
        ))]);
        let pres_upload_btn = Button::builder()
            .tooltip_text(tr("presentation.upload_slides"))
            .focus_on_click(false)
            .build();
        crate::icons::set_button_portable_icon(&pres_upload_btn, "document-send-symbolic");
        pres_upload_btn.update_property(&[gtk4::accessible::Property::Label(&tr(
            "presentation.upload_slides",
        ))]);
        let wb_draw_toggle_btn = gtk4::ToggleButton::builder()
            .tooltip_text("Draw on Whiteboard")
            .focus_on_click(false)
            .build();
        crate::icons::set_button_portable_icon(&wb_draw_toggle_btn, "document-edit-symbolic");
        wb_draw_toggle_btn
            .update_property(&[gtk4::accessible::Property::Label("Draw on Whiteboard")]);
        let wb_color_btn = Button::builder()
            .label("● Red")
            .tooltip_text("Cycle pen color")
            .focus_on_click(false)
            .build();
        let wb_clear_btn = Button::builder()
            .tooltip_text("Clear whiteboard annotations")
            .focus_on_click(false)
            .build();
        crate::icons::set_button_portable_icon(&wb_clear_btn, "edit-clear-symbolic");
        wb_clear_btn.update_property(&[gtk4::accessible::Property::Label(
            "Clear whiteboard annotations",
        )]);
        whiteboard_draw_bar.append(&pres_prev_btn);
        whiteboard_draw_bar.append(&pres_page_label);
        whiteboard_draw_bar.append(&pres_next_btn);
        whiteboard_draw_bar.append(&pres_upload_btn);
        whiteboard_draw_bar.append(&Separator::new(Orientation::Vertical));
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
            .tooltip_text(tr("sidebar.close_tooltip"))
            .focus_on_click(false)
            .css_classes(["diagnostics-hud-close"])
            .build();
        crate::icons::set_button_portable_icon(&diagnostics_hud_close_btn, "window-close-symbolic");
        diagnostics_hud_close_btn.update_property(&[gtk4::accessible::Property::Label(&tr(
            "sidebar.close_tooltip",
        ))]);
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

        let stage_col = GtkBox::builder()
            .orientation(Orientation::Vertical)
            .spacing(0)
            .hexpand(true)
            .vexpand(true)
            .build();
        stage_col.append(&stage_overlay);
        paned.set_start_child(Some(&stage_col));

        let drawer = drawer::build_sidebar_drawer();
        paned.set_end_child(Some(&drawer.sidebar));
        // Keep the sidebar drawer compact (~340 px, max 38% of window width) whenever opened
        // across any monitor resolution or after maximizing/resizing while the drawer was hidden,
        // instead of leaving a stale fixed pixel split that makes Chat wider than the stage.
        {
            const DEFAULT_SIDEBAR_WIDTH: i32 = 348;
            const MIN_SIDEBAR_WIDTH: i32 = 300;
            const MAX_SIDEBAR_WIDTH: i32 = 520;
            let desired_w = std::rc::Rc::new(std::cell::Cell::new(DEFAULT_SIDEBAR_WIDTH));
            let applying = std::rc::Rc::new(std::cell::Cell::new(false));
            let initialized = std::rc::Rc::new(std::cell::Cell::new(false));
            let apply_sidebar_width = {
                let (desired_w, applying, initialized) = (
                    std::rc::Rc::clone(&desired_w),
                    std::rc::Rc::clone(&applying),
                    std::rc::Rc::clone(&initialized),
                );
                move |p: &Paned| {
                    let total_w = p.width();
                    if total_w <= 400 {
                        return;
                    }
                    let min_sb = if total_w < 800 {
                        220
                    } else {
                        MIN_SIDEBAR_WIDTH
                    };
                    let min_stage = if total_w < 800 { 240 } else { 320 };
                    let max_w = (total_w * 38 / 100).clamp(min_sb, MAX_SIDEBAR_WIDTH);
                    let target_w = desired_w.get().clamp(min_sb, max_w);
                    let target_pos = (total_w - target_w).max(min_stage);
                    applying.set(true);
                    p.set_position(target_pos);
                    applying.set(false);
                    initialized.set(true);
                }
            };
            {
                let paned_w = paned.downgrade();
                let apply_c = apply_sidebar_width.clone();
                let schedule_apply = move |sb: &GtkBox| {
                    if !sb.is_visible() {
                        return;
                    }
                    if let Some(p) = paned_w.upgrade() {
                        apply_c(&p);
                        let (paned_idle, apply_idle, sb_idle) =
                            (p.downgrade(), apply_c.clone(), sb.downgrade());
                        gtk4::glib::idle_add_local_once(move || {
                            if let (Some(p), Some(s)) = (paned_idle.upgrade(), sb_idle.upgrade())
                                && s.is_visible()
                            {
                                apply_idle(&p);
                            }
                        });
                    }
                };
                let sc_vis = schedule_apply.clone();
                drawer
                    .sidebar
                    .connect_notify_local(Some("visible"), move |sb, _| sc_vis(sb));
                drawer.sidebar.connect_map(move |sb| schedule_apply(sb));
            }
            {
                let sb_w = drawer.sidebar.downgrade();
                let clamp_queued = std::rc::Rc::new(std::cell::Cell::new(false));
                paned.connect_position_notify(move |p| {
                    if applying.get() || !initialized.get() {
                        return;
                    }
                    let Some(sb) = sb_w.upgrade() else {
                        return;
                    };
                    if !sb.is_visible() {
                        return;
                    }
                    let total_w = p.width();
                    if total_w <= 400 {
                        return;
                    }
                    let min_sb = if total_w < 800 {
                        220
                    } else {
                        MIN_SIDEBAR_WIDTH
                    };
                    let w = total_w - p.position();
                    if crate::stage::is_pointer_button_held(p) {
                        if (min_sb..=MAX_SIDEBAR_WIDTH).contains(&w) {
                            desired_w.set(w);
                        }
                        return;
                    }
                    // When the window shrinks / un-maximizes while the drawer is open,
                    // `resize_end_child(false)` keeps the old pixel width and squeezes the stage.
                    // Defer re-clamping to idle without overwriting `desired_w`.
                    let max_w = (total_w * 33 / 100).clamp(min_sb, MAX_SIDEBAR_WIDTH);
                    if w > max_w && !clamp_queued.replace(true) {
                        let (pw, sb_i, app_i, q_i) = (
                            p.downgrade(),
                            sb.downgrade(),
                            std::rc::Rc::clone(&applying),
                            std::rc::Rc::clone(&clamp_queued),
                        );
                        gtk4::glib::idle_add_local_once(move || {
                            q_i.set(false);
                            let (Some(p), Some(s)) = (pw.upgrade(), sb_i.upgrade()) else {
                                return;
                            };
                            if !s.is_visible() || crate::stage::is_pointer_button_held(&p) {
                                return;
                            }
                            let tw = p.width();
                            if tw <= 400 {
                                return;
                            }
                            let msb = if tw < 800 { 220 } else { MIN_SIDEBAR_WIDTH };
                            let mstage = if tw < 800 { 240 } else { 320 };
                            let mw = (tw * 33 / 100).clamp(msb, MAX_SIDEBAR_WIDTH);
                            let target_pos = (tw - mw).max(mstage);
                            if tw - p.position() > mw && target_pos != p.position() {
                                app_i.set(true);
                                p.set_position(target_pos);
                                app_i.set(false);
                            }
                        });
                    }
                });
            }
        }
        let sidebar = drawer.sidebar;
        let sidebar_stack = drawer.sidebar_stack;
        let sidebar_title = drawer.sidebar_title;
        let sidebar_close_btn = drawer.sidebar_close_btn;
        let chat_list = drawer.chat_list;
        let chat_scroll = drawer.chat_scroll;
        let chat_new_msgs_btn = drawer.chat_new_msgs_btn;
        let chat_recipient_row = drawer.chat_recipient_row;
        let chat_recipient_dropdown = drawer.chat_recipient_dropdown;
        let chat_view = drawer.chat_view;
        let chat_buffer = drawer.chat_buffer;
        let chat_send_btn = drawer.chat_send_btn;
        let typing_label = drawer.typing_label;
        let mod_controls_bar = drawer.mod_controls_bar;
        let mod_mute_all_btn = drawer.mod_mute_all_btn;
        let participants_search = drawer.participants_search;
        let participants_list = drawer.participants_list;
        let breakouts_list = drawer.breakouts_list;
        let breakout_setup_box = drawer.breakout_setup_box;
        let breakout_active_controls_box = drawer.breakout_active_controls_box;
        let breakout_room_count_spin = drawer.breakout_room_count_spin;
        let breakout_create_btn = drawer.breakout_create_btn;
        let breakout_extend_btn = drawer.breakout_extend_btn;
        let breakout_close_all_btn = drawer.breakout_close_all_btn;
        let breakout_template_dropdown = drawer.breakout_template_dropdown;
        let breakout_template_name_entry = drawer.breakout_template_name_entry;
        let breakout_template_save_btn = drawer.breakout_template_save_btn;
        let breakout_template_duplicate_btn = drawer.breakout_template_duplicate_btn;
        let breakout_template_delete_btn = drawer.breakout_template_delete_btn;
        let breakout_duration_row = drawer.breakout_duration_row;
        let breakout_duration_spin = drawer.breakout_duration_spin;
        let breakout_free_join_check = drawer.breakout_free_join_check;
        let breakout_names_box = drawer.breakout_names_box;
        let breakout_names_expander = drawer.breakout_names_expander;
        let breakout_names_list = drawer.breakout_names_list;
        let breakout_broadcast_row = drawer.breakout_broadcast_row;
        let breakout_broadcast_entry = drawer.breakout_broadcast_entry;
        let breakout_broadcast_btn = drawer.breakout_broadcast_btn;
        let breakout_assign_box = drawer.breakout_assign_box;
        let breakout_assign_title = drawer.breakout_assign_title;
        let breakout_auto_assign_btn = drawer.breakout_auto_assign_btn;
        let breakout_clear_assign_btn = drawer.breakout_clear_assign_btn;
        let breakout_assign_list = drawer.breakout_assign_list;
        let poll_controls_box = drawer.poll_controls_box;
        let poll_question_entry = drawer.poll_question_entry;
        let poll_options_expander = drawer.poll_options_expander;
        let poll_custom_options_list = drawer.poll_custom_options_list;
        let poll_add_option_btn = drawer.poll_add_option_btn;
        let poll_start_yn_btn = drawer.poll_start_yn_btn;
        let poll_publish_btn = drawer.poll_publish_btn;
        let poll_cancel_btn = drawer.poll_cancel_btn;
        let poll_question_label = drawer.poll_question_label;
        let poll_status_label = drawer.poll_status_label;
        let poll_options_box = drawer.poll_options_box;

        // Always-visible bottom control row (centered action buttons + bottom-right pagination)
        let controls_wrap = GtkBox::builder()
            .orientation(Orientation::Horizontal)
            .hexpand(true)
            .halign(gtk4::Align::Fill)
            .valign(gtk4::Align::Center)
            .vexpand(false)
            .margin_top(2)
            .margin_bottom(6)
            .margin_start(10)
            .margin_end(10)
            .build();
        let controls_row = CenterBox::builder()
            .hexpand(true)
            .valign(gtk4::Align::Center)
            .build();
        let stage_pager_slot = GtkBox::builder()
            .orientation(Orientation::Horizontal)
            .halign(gtk4::Align::End)
            .valign(gtk4::Align::Center)
            .visible(false)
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
        let presenter_dock_btn = Button::builder()
            .label(tr("dock.presenter_view"))
            .tooltip_text(tr("dock.presenter_view_tooltip"))
            .valign(gtk4::Align::Center)
            .focus_on_click(false)
            .visible(false)
            .css_classes(["presenter-mode-btn"])
            .build();
        presenter_dock_btn.update_property(&[gtk4::accessible::Property::Label(&tr(
            "dock.presenter_view",
        ))]);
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
        let pres_more_upload_btn = make_dock_button(
            "document-open-symbolic",
            &tr("presentation.upload_dialog_title"),
            &tr("presentation.upload_slides"),
            DockStyle::Normal,
        );
        pres_more_upload_btn.set_visible(false);
        for btn in [
            &speaker_btn,
            &people_dock_btn,
            &breakouts_dock_btn,
            &polls_dock_btn,
            &pres_more_upload_btn,
        ] {
            btn.set_hexpand(true);
            let pop = more_popover.clone();
            btn.connect_clicked(move |_| pop.popdown());
            more_box.append(btn);
        }
        more_popover.set_child(Some(&more_box));

        let more_btn = gtk4::MenuButton::builder()
            .popover(&more_popover)
            .tooltip_text(tr("dock.more_tooltip"))
            .focus_on_click(false)
            .css_classes(["dock-more-btn"])
            .build();
        crate::icons::set_menu_button_portable_icon(&more_btn, "view-more-symbolic");
        more_btn.update_property(&[gtk4::accessible::Property::Label(&tr("dock.more_tooltip"))]);

        let reactions_popover = gtk4::Popover::builder()
            .position(gtk4::PositionType::Top)
            .autohide(true)
            .css_classes(["dark-popover"])
            .build();
        let reactions_grid = GtkBox::builder()
            .orientation(Orientation::Vertical)
            .spacing(4)
            .margin_top(6)
            .margin_bottom(6)
            .margin_start(6)
            .margin_end(6)
            .build();
        reactions_popover.set_child(Some(&reactions_grid));
        let reactions_tip = tr("dock.reactions_tooltip");
        let reactions_btn = MenuButton::builder()
            .popover(&reactions_popover)
            .tooltip_text(&reactions_tip)
            .focus_on_click(false)
            .visible(false)
            .css_classes(["dock-more-btn"])
            .build();
        crate::icons::set_menu_button_portable_icon(&reactions_btn, "face-smile-symbolic");
        reactions_btn.update_property(&[gtk4::accessible::Property::Label(&reactions_tip)]);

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
        controls_row.set_center_widget(Some(&controls));
        controls_row.set_end_widget(Some(&stage_pager_slot));
        controls_wrap.append(&controls_row);
        stage_col.append(&controls_wrap);

        meeting_root.append(&paned);

        Self {
            root: meeting_root,
            stage_container,
            video_picture,
            local_preview_picture,
            local_preview_clamp,
            local_preview_frame,
            local_preview_hand_badge,
            local_preview_reaction_badge,
            local_preview_mute_badge,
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
            reaction_toast_label,
            reactions_btn,
            reactions_grid,
            whiteboard_draw_bar,
            pres_prev_btn,
            pres_page_label,
            pres_next_btn,
            pres_upload_btn,
            pres_more_upload_btn,
            wb_draw_toggle_btn,
            wb_color_btn,
            wb_clear_btn,
            breakouts_list,
            breakout_setup_box,
            breakout_active_controls_box,
            breakout_active_banner,
            breakout_active_label,
            breakout_leave_btn,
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
            controls_wrap,
            stage_pager_slot,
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
            more_btn,
            leave_btn,
        }
    }
}
