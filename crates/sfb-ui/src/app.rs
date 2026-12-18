use crate::chat::{
    make_chat_bubble, make_participant_row, make_system_divider, sync_drawer_ui,
    update_typing_label,
};
use crate::config::UserSettings;
use crate::snapshot_demo::{
    capture_window_snapshot, load_demo_portrait, make_demo_screen_texture,
};
use crate::stage::{rebuild_stage, sync_popout_window};
use crate::state::{
    hot_switch_audio_devices, hot_switch_camera_device, LayoutMode, MediaState, RemoteTileData,
    UiMsg,
};
use crate::theme::{
    initials_for, load_app_css, make_dock_button, set_dock_btn_state, set_header_status,
    set_self_pip_speaking, DockStyle, StatusKind,
};
use gtk4::gdk;
use gtk4::gio;
use gtk4::glib;
use gtk4::prelude::*;
use gtk4::{
    Application, ApplicationWindow, Box as GtkBox, Button, CheckButton, ContentFit, DropDown,
    EmojiChooser, Entry, EventControllerKey, EventControllerMotion, HeaderBar, Label, ListBox,
    MenuButton, Orientation, Overflow, Overlay, Paned, Picture, Popover, ProgressBar,
    ScrolledWindow, Separator, Spinner, Stack, StackTransitionType, StringList, TextView, WrapMode,
};
use sfb_media::{
    build_ms_rtp_vsr_rtcp, play_notification_chime, play_test_chime, request_wayland_screencast,
    spawn_rdp_sharer, spawn_rdp_viewer, AudioPipeline, MicLevelMonitor, MultiStreamVideoReceiver,
    RdpFrame, ScreenCaptureSource, SrtpAudioTransport, SrtpEndpointConfig, SrtpRtcpBridge,
    SrtpVideoSender, VideoPipeline, VideoSource, MS_RTP_VSR_SOURCE_ANY,
};
use sfb_protocol::{
    connect_appsharing_xdata, parse_sdp_answer, parse_sdp_sections, AppSharingOffer,
    AppSharingRole, MeetingClient, MeetingEvent, MeetingState, NiceIceSession, SrtpKeyMaterial,
};
use std::cell::RefCell;
use std::collections::HashMap;
use std::net::SocketAddr;
use std::rc::Rc;
use std::sync::Arc;
use tokio::sync::Mutex;
use tracing::{error, info};

pub fn build_ui(
    app: &Application,
    rt: Arc<tokio::runtime::Runtime>,
    initial_url: Option<String>,
    self_test: bool,
    snapshot_dir: Option<std::path::PathBuf>,
) {
    load_app_css();
    let persist_settings = !self_test && snapshot_dir.is_none();
    let loaded_settings = if persist_settings {
        UserSettings::load()
    } else {
        UserSettings::default()
    };

    let window = ApplicationWindow::builder()
        .application(app)
        .title("Skype for Business")
        .default_width(1180)
        .default_height(740)
        .build();

    let header = HeaderBar::new();
    let devices_popover = Popover::new();
    let devices_box = GtkBox::builder()
        .orientation(Orientation::Vertical)
        .spacing(8)
        .margin_top(10)
        .margin_bottom(10)
        .margin_start(12)
        .margin_end(12)
        .width_request(300)
        .build();

    let all_devices = sfb_media::list_devices();
    let mic_devices: Vec<_> = all_devices
        .iter()
        .filter(|d| d.device_class.contains("Audio/Source"))
        .cloned()
        .collect();
    let speaker_devices: Vec<_> = all_devices
        .iter()
        .filter(|d| d.device_class.contains("Audio/Sink"))
        .cloned()
        .collect();
    let camera_devices: Vec<_> = all_devices
        .iter()
        .filter(|d| d.device_class.contains("Video/Source"))
        .cloned()
        .collect();

    let build_device_dropdown = |label_text: &str, devs: &[sfb_media::MediaDeviceInfo]| {
        let mut names = vec!["System Default".to_string()];
        let mut targets: Vec<Option<String>> = vec![None];
        for d in devs {
            names.push(d.display_name.clone());
            targets.push(d.target_object.clone());
        }
        let strs: Vec<&str> = names.iter().map(|s| s.as_str()).collect();
        let dd = DropDown::new(Some(StringList::new(&strs)), gtk4::Expression::NONE);
        dd.set_selected(0);
        let lbl = Label::builder().label(label_text).xalign(0.0).build();
        devices_box.append(&lbl);
        devices_box.append(&dd);
        (dd, targets)
    };

    let (mic_dropdown, mic_targets) = build_device_dropdown("Microphone", &mic_devices);
    let (speaker_dropdown, speaker_targets) = build_device_dropdown("Speaker", &speaker_devices);
    let (camera_dropdown, camera_targets) = build_device_dropdown("Camera", &camera_devices);

    // Restore persisted device selections if still present
    let select_saved = |dd: &DropDown, targets: &[Option<String>], saved: Option<&str>| {
        if let Some(target) = saved {
            if let Some(pos) = targets.iter().position(|t| t.as_deref() == Some(target)) {
                dd.set_selected(pos as u32);
            }
        }
    };
    select_saved(&mic_dropdown, &mic_targets, loaded_settings.selected_mic.as_deref());
    select_saved(&speaker_dropdown, &speaker_targets, loaded_settings.selected_speaker.as_deref());
    select_saved(&camera_dropdown, &camera_targets, loaded_settings.selected_camera.as_deref());

    let mic_level_lbl = Label::builder()
        .label("Microphone Level")
        .xalign(0.0)
        .margin_top(4)
        .build();
    let mic_level_bar = ProgressBar::builder()
        .fraction(0.0)
        .hexpand(true)
        .build();
    let audio_test_row = GtkBox::new(Orientation::Horizontal, 8);
    let test_mic_btn = Button::builder()
        .label("Test Mic")
        .hexpand(true)
        .build();
    let test_speaker_btn = Button::builder()
        .label("Test Speaker")
        .hexpand(true)
        .build();
    audio_test_row.append(&test_mic_btn);
    audio_test_row.append(&test_speaker_btn);

    let test_video_btn = Button::with_label("Test Local Video");
    devices_box.append(&Separator::new(Orientation::Horizontal));
    devices_box.append(&mic_level_lbl);
    devices_box.append(&mic_level_bar);
    devices_box.append(&audio_test_row);
    devices_box.append(&test_video_btn);
    devices_popover.set_child(Some(&devices_box));

    let devices_btn = MenuButton::builder()
        .label("Devices")
        .icon_name("preferences-system-symbolic")
        .popover(&devices_popover)
        .tooltip_text("Audio & video devices")
        .build();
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
    let gallery_mode_btn = CheckButton::with_label("Gallery (Grid)");
    gallery_mode_btn.set_active(true);
    let speaker_mode_btn = CheckButton::builder()
        .label("Speaker (Stage + Filmstrip)")
        .group(&gallery_mode_btn)
        .build();
    let top_strip_btn = CheckButton::builder()
        .label("Gallery at Top (Webcam Focus)")
        .group(&gallery_mode_btn)
        .build();
    let side_by_side_btn = CheckButton::builder()
        .label("Side-by-Side (Resizable)")
        .group(&gallery_mode_btn)
        .build();
    let focus_mode_btn = CheckButton::builder()
        .label("Focus (Full Stage)")
        .group(&gallery_mode_btn)
        .build();
    let hide_self_check = CheckButton::with_label("Hide Self-View");
    let hide_non_video_check = CheckButton::with_label("Hide Non-Video Participants");
    let show_sidebar_check = CheckButton::builder()
        .label("Show People & Chat")
        .active(true)
        .build();
    let popout_screen_check = CheckButton::with_label("Pop Out Shared Screen");
    let fullscreen_check = CheckButton::with_label("Fullscreen (F11)");
    let unpin_btn = Button::with_label("Clear Pins");
    layout_box.append(&layout_heading);
    layout_box.append(&gallery_mode_btn);
    layout_box.append(&speaker_mode_btn);
    layout_box.append(&top_strip_btn);
    layout_box.append(&side_by_side_btn);
    layout_box.append(&focus_mode_btn);
    layout_box.append(&Separator::new(Orientation::Horizontal));
    layout_box.append(&hide_self_check);
    layout_box.append(&hide_non_video_check);
    layout_box.append(&show_sidebar_check);
    layout_box.append(&popout_screen_check);
    layout_box.append(&fullscreen_check);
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
    let stats_audio_lbl = Label::builder()
        .label("Audio: Idle")
        .xalign(0.0)
        .build();
    let stats_video_lbl = Label::builder()
        .label("Video: 0 remote streams")
        .xalign(0.0)
        .build();
    let stats_screen_lbl = Label::builder()
        .label("Screen Share: Inactive")
        .xalign(0.0)
        .build();
    let stats_keys_lbl = Label::builder()
        .label("Shortcuts: Ctrl+M Mic · Ctrl+E Cam · Space Push-to-Talk · F11 Fullscreen")
        .css_classes(["dim-label", "chat-time"])
        .xalign(0.0)
        .wrap(true)
        .build();
    stats_box.append(&stats_heading);
    stats_box.append(&stats_conn_lbl);
    stats_box.append(&stats_audio_lbl);
    stats_box.append(&stats_video_lbl);
    stats_box.append(&stats_screen_lbl);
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
        .label("Ready")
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
    header.pack_end(&status_menu_btn);
    window.set_titlebar(Some(&header));

    let stack = Stack::builder()
        .transition_type(StackTransitionType::Crossfade)
        .build();
    window.set_child(Some(&stack));

    // Only show View layout switcher when in an active meeting, and clear default button focus ring
    {
        let layout_btn_vis = layout_btn.clone();
        let window_focus = window.clone();
        stack.connect_visible_child_name_notify(move |s| {
            let in_meeting = s.visible_child_name().as_deref() == Some("meeting");
            layout_btn_vis.set_visible(in_meeting);
            if in_meeting {
                GtkWindowExt::set_focus(&window_focus, None::<&gtk4::Widget>);
            }
        });
    }

    // --- 1. Join Screen ("Green Room" two-column layout) ---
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
        .label("LG")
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
        .label("Skype for Business — Native Linux Client")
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
    if loaded_settings.recent_meetings.is_empty() {
        recent_box.append(
            &Label::builder()
                .label("No recent meetings yet")
                .css_classes(["dim-label"])
                .build(),
        );
    } else {
        for url in &loaded_settings.recent_meetings {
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
    }
    recent_popover.set_child(Some(&recent_box));
    let recent_btn = MenuButton::builder()
        .icon_name("document-open-recent-symbolic")
        .popover(&recent_popover)
        .tooltip_text("Recent meetings")
        .visible(!loaded_settings.recent_meetings.is_empty())
        .build();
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

    let join_status = Label::builder()
        .wrap(true)
        .xalign(0.0)
        .css_classes(["dim-label"])
        .label("Enter a meeting URL above and verify your camera & audio on the left.")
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
    stack.add_named(&join_outer, Some("join"));

    // Keep pre-join avatar initials synced with Display Name entry
    {
        let prejoin_avatar_c = prejoin_avatar.clone();
        name_entry.connect_changed(move |e| {
            prejoin_avatar_c.set_label(&initials_for(&e.text()));
        });
    }

    // --- 2. Lobby Screen ---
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
    stack.add_named(&lobby_box, Some("lobby"));

    // --- 3. Active Meeting Screen ---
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
        .margin_start(6)
        .margin_bottom(6)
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

    let exit_fullscreen_btn = make_dock_button(
        "view-restore-symbolic",
        "Exit Fullscreen (F11)",
        "Exit fullscreen mode",
        DockStyle::Normal,
    );
    exit_fullscreen_btn.set_halign(gtk4::Align::End);
    exit_fullscreen_btn.set_valign(gtk4::Align::Start);
    exit_fullscreen_btn.set_margin_end(14);
    exit_fullscreen_btn.set_margin_top(14);
    exit_fullscreen_btn.set_visible(false);

    let stage_overlay = Overlay::builder()
        .hexpand(true)
        .vexpand(true)
        .margin_top(6)
        .margin_bottom(8)
        .margin_start(8)
        .margin_end(4)
        .overflow(Overflow::Hidden)
        .css_classes(["meeting-stage"])
        .build();
    stage_overlay.set_child(Some(&stage_container));
    stage_overlay.add_overlay(&local_preview_frame);
    stage_overlay.add_overlay(&exit_fullscreen_btn);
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
        .label("Meeting Chat")
        .css_classes(["heading"])
        .xalign(0.0)
        .hexpand(true)
        .build();
    let sidebar_close_btn = Button::builder()
        .icon_name("window-close-symbolic")
        .tooltip_text("Close panel")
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
        .label("Send a message… (Shift+Enter for newline)")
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
    let chat_input_overlay = Overlay::builder()
        .hexpand(true)
        .build();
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
        .tooltip_text("Insert emoji")
        .valign(gtk4::Align::End)
        .css_classes(["flat"])
        .build();

    let chat_send_btn = Button::builder()
        .icon_name("mail-send-symbolic")
        .tooltip_text("Send message (Enter)")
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
        .visible(false)
        .css_classes(["dim-label", "typing-indicator"])
        .build();

    chat_tab.append(&chat_scroll);
    chat_tab.append(&typing_label);
    chat_tab.append(&chat_input_row);

    // People tab
    let participants_list = ListBox::builder()
        .selection_mode(gtk4::SelectionMode::None)
        .css_classes(["participants-list"])
        .build();
    let participants_scroll = ScrolledWindow::builder()
        .vexpand(true)
        .child(&participants_list)
        .build();

    sidebar_stack.add_titled(&chat_tab, Some("chat"), "Chat");
    sidebar_stack.add_titled(&participants_scroll, Some("people"), "People");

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
        .spacing(6)
        .css_classes(["control-dock"])
        .build();
    let mic_btn = make_dock_button(
        "microphone-disabled-symbolic",
        "Muted",
        "Toggle microphone",
        DockStyle::Danger,
    );
    let speaker_btn = make_dock_button(
        "audio-volume-high-symbolic",
        "Audio",
        "Mute or unmute meeting speaker",
        DockStyle::Normal,
    );
    let cam_btn = make_dock_button(
        "camera-disabled-symbolic",
        "Camera",
        "Turn camera on or off",
        DockStyle::Danger,
    );
    let share_btn = make_dock_button(
        "screen-shared-symbolic",
        "Share",
        "Share your screen or window",
        DockStyle::Normal,
    );
    let people_dock_btn = make_dock_button(
        "system-users-symbolic",
        "People",
        "Toggle participant list",
        DockStyle::Normal,
    );
    let sidebar_dock_btn = make_dock_button(
        "chat-message-new-symbolic",
        "Chat",
        "Toggle meeting chat",
        DockStyle::Active,
    );
    let leave_btn = make_dock_button(
        "call-stop-symbolic",
        "Leave",
        "Leave meeting",
        DockStyle::Leave,
    );

    controls.append(&mic_btn);
    controls.append(&speaker_btn);
    controls.append(&cam_btn);
    controls.append(&Separator::new(Orientation::Vertical));
    controls.append(&share_btn);
    controls.append(&people_dock_btn);
    controls.append(&sidebar_dock_btn);
    controls.append(&Separator::new(Orientation::Vertical));
    controls.append(&leave_btn);
    controls_wrap.append(&controls);
    stage_overlay.add_overlay(&controls_wrap);

    // Auto-hide the floating dock after 4s of pointer inactivity on the stage (reappears on move)
    {
        let dock_hovered = Rc::new(RefCell::new(false));
        let last_motion = Rc::new(RefCell::new(std::time::Instant::now()));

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
        stage_motion.connect_motion(move |_, _, _| {
            *lm_move.borrow_mut() = std::time::Instant::now();
            if !fs_check_ref.is_active() {
                dock_show.set_visible(true);
            }
        });
        stage_overlay.add_controller(stage_motion);

        let dock_timer = controls_wrap.clone();
        let h_timer = Rc::clone(&dock_hovered);
        let lm_timer = Rc::clone(&last_motion);
        let stack_timer = stack.clone();
        glib::timeout_add_seconds_local(1, move || {
            if stack_timer.visible_child_name().as_deref() == Some("meeting")
                && !*h_timer.borrow()
                && lm_timer.borrow().elapsed().as_secs() >= 4
            {
                dock_timer.set_visible(false);
            }
            glib::ControlFlow::Continue
        });
    }

    meeting_root.append(&paned);
    stack.add_named(&meeting_root, Some("meeting"));
    stack.set_visible_child_name("join");

    // --- Shared State & Async Bridge ---
    let client = Arc::new(Mutex::new(
        MeetingClient::new().expect("failed to initialize HTTP client"),
    ));
    let nice_ice: Arc<Mutex<Option<NiceIceSession>>> = Arc::new(Mutex::new(None));
    let app_sharing_offer: Arc<Mutex<Option<AppSharingOffer>>> = Arc::new(Mutex::new(None));
    let sharer_frame_rx: Arc<Mutex<Option<(tokio::sync::mpsc::Receiver<RdpFrame>, u16, u16)>>> =
        Arc::new(Mutex::new(None));
    let active_video_msis: Arc<Mutex<HashMap<u32, String>>> =
        Arc::new(Mutex::new(HashMap::new()));
    let slot_labels: Arc<Mutex<HashMap<u32, String>>> =
        Arc::new(Mutex::new(HashMap::new()));
    let initial_layout = LayoutMode::from_key(&loaded_settings.default_layout);
    match initial_layout {
        LayoutMode::Gallery => gallery_mode_btn.set_active(true),
        LayoutMode::Speaker => speaker_mode_btn.set_active(true),
        LayoutMode::TopStrip => top_strip_btn.set_active(true),
        LayoutMode::SideBySide => side_by_side_btn.set_active(true),
        LayoutMode::Focus => focus_mode_btn.set_active(true),
    }
    hide_self_check.set_active(loaded_settings.hide_self_view);
    hide_non_video_check.set_active(loaded_settings.hide_non_video);

    let media = Rc::new(RefCell::new(MediaState {
        audio: None,
        srtp_audio: None,
        srtp_video_rx: None,
        remote_tiles: Vec::new(),
        roster_participants: Vec::new(),
        layout_mode: initial_layout,
        pinned_ssrcs: Vec::new(),
        hide_self_view: loaded_settings.hide_self_view,
        hide_non_video: loaded_settings.hide_non_video,
        screen_popped_out: false,
        popout_window: None,
        srtp_video_tx: None,
        video_tx_port: None,
        video_payload_type: 96,
        sdp_version: 1,
        av_started: false,
        app_sharing_started: false,
        rdp_active: false,
        rdp_task: None,
        local_audio_port: 54300,
        local_srtp_key: SrtpKeyMaterial::generate(),
        local_video_srtp_key: SrtpKeyMaterial::generate(),
        video: None,
        screencast: None,
        screen_capture: None,
        selected_mic: loaded_settings.selected_mic.clone(),
        selected_speaker: loaded_settings.selected_speaker.clone(),
        selected_camera: loaded_settings.selected_camera.clone(),
        audio_endpoint: None,
        prejoin_join_muted: loaded_settings.join_muted,
        prejoin_cam_wanted: false,
        unread_chat_count: 0,
        active_speaker_name: None,
        connected_since: None,
        prejoin_video: None,
        mic_monitor: None,
        screen_zoom: 1.0,
        rdp_resolution: None,
        ptt_active: false,
        typing_users: HashMap::new(),
        last_typing_sent: None,
        last_media_detail: "Not connected".into(),
        settings: loaded_settings,
        persist_settings,
    }));

    // Devices popover: Test Mic level monitor & Test Speaker chime
    {
        let media_tm = Rc::clone(&media);
        let test_mic_c = test_mic_btn.clone();
        let mic_bar_c = mic_level_bar.clone();
        test_mic_btn.connect_clicked(move |_| {
            let mut m = media_tm.borrow_mut();
            if m.mic_monitor.is_some() {
                m.mic_monitor = None;
                mic_bar_c.set_fraction(0.0);
                test_mic_c.set_label("Test Mic");
                return;
            }
            match MicLevelMonitor::new(m.selected_mic.as_deref()) {
                Ok(mon) => {
                    m.mic_monitor = Some(mon);
                    test_mic_c.set_label("Stop Mic Test");
                }
                Err(e) => error!(error = %e, "Failed to start MicLevelMonitor"),
            }
        });
    }
    {
        let media_ts = Rc::clone(&media);
        test_speaker_btn.connect_clicked(move |_| {
            let target = media_ts.borrow().selected_speaker.clone();
            play_test_chime(target.as_deref());
        });
    }

    // Poll outbound microphone voice activity & level meter (200ms)
    {
        let media_sp = Rc::clone(&media);
        let pip_frame_sp = local_preview_frame.clone();
        let pip_pill_sp = local_preview_pill.clone();
        let mic_btn_sp = mic_btn.clone();
        let mic_bar_sp = mic_level_bar.clone();
        let was_speaking = Rc::new(RefCell::new(false));
        glib::timeout_add_local(std::time::Duration::from_millis(200), move || {
            let (speaking, is_muted, level) = {
                let m = media_sp.borrow();
                if let Some(a) = m.srtp_audio.as_ref() {
                    (a.is_local_speaking(), a.is_muted(), a.local_mic_level())
                } else if let Some(mon) = m.mic_monitor.as_ref() {
                    (false, true, mon.level())
                } else {
                    (false, true, 0.0)
                }
            };
            mic_bar_sp.set_fraction(level);
            let mut prev = was_speaking.borrow_mut();
            if *prev != speaking {
                *prev = speaking;
                set_self_pip_speaking(&pip_frame_sp, &pip_pill_sp, speaking);
                if !is_muted {
                    set_dock_btn_state(
                        &mic_btn_sp,
                        "audio-input-microphone-symbolic",
                        "Mic",
                        if speaking {
                            DockStyle::Speaking
                        } else {
                            DockStyle::Normal
                        },
                    );
                }
            }
            glib::ControlFlow::Continue
        });
    }

    // Outbound UCWA typing indicator (throttled to once every 3s while typing in chat)
    {
        let client_t = Arc::clone(&client);
        let rt_t = Arc::clone(&rt);
        let media_t = Rc::clone(&media);
        let stack_t = stack.clone();
        chat_buffer.connect_changed(move |buf| {
            if buf.char_count() == 0 || stack_t.visible_child_name().as_deref() != Some("meeting") {
                return;
            }
            let should_send = {
                let mut m = media_t.borrow_mut();
                let ok = m
                    .last_typing_sent
                    .map(|t| t.elapsed().as_secs() >= 3)
                    .unwrap_or(true);
                if ok {
                    m.last_typing_sent = Some(std::time::Instant::now());
                }
                ok
            };
            if should_send {
                let c = Arc::clone(&client_t);
                rt_t.spawn(async move {
                    let _ = c.lock().await.send_typing_indicator().await;
                });
            }
        });
    }

    // Live 1-second call duration timer + Connection & Call Stats popover refresh + typing expiry
    {
        let media_t = Rc::clone(&media);
        let status_badge_t = status_badge.clone();
        let stats_conn_t = stats_conn_lbl.clone();
        let stats_audio_t = stats_audio_lbl.clone();
        let stats_video_t = stats_video_lbl.clone();
        let stats_screen_t = stats_screen_lbl.clone();
        let typing_lbl_t = typing_label.clone();
        glib::timeout_add_seconds_local(1, move || {
            let mut m = media_t.borrow_mut();
            let before_typing = m.typing_users.len();
            m.typing_users.retain(|_, ts| ts.elapsed().as_secs() < 5);
            if m.typing_users.len() != before_typing {
                update_typing_label(&typing_lbl_t, &m.typing_users);
            }
            if let Some(started) = m.connected_since {
                let secs = started.elapsed().as_secs();
                let mins = secs / 60;
                let rem = secs % 60;
                if mins >= 60 {
                    status_badge_t.set_text(&format!(
                        "{:02}:{:02}:{:02}",
                        mins / 60,
                        mins % 60,
                        rem
                    ));
                } else {
                    status_badge_t.set_text(&format!("{:02}:{:02}", mins, rem));
                }
            }
            stats_conn_t.set_text(&format!("Status: {}", m.last_media_detail));
            if let Some(a) = m.srtp_audio.as_ref() {
                stats_audio_t.set_text(&format!(
                    "Audio: G.722 · {} frames rx · AEC/NS: {}",
                    a.rx_decoded_frames(),
                    if a.aec_enabled() { "On" } else { "Off" }
                ));
            } else {
                stats_audio_t.set_text("Audio: Idle");
            }
            let ssrcs: Vec<String> = m.remote_tiles.iter().map(|t| t.ssrc.to_string()).collect();
            if ssrcs.is_empty() {
                stats_video_t.set_text("Video: 0 remote streams");
            } else {
                stats_video_t.set_text(&format!(
                    "Video: {} remote stream(s) [SSRC {}]",
                    ssrcs.len(),
                    ssrcs.join(", ")
                ));
            }
            if m.rdp_active {
                let res = m
                    .rdp_resolution
                    .map(|(w, h)| format!("{w}x{h}"))
                    .unwrap_or_else(|| "active".into());
                stats_screen_t.set_text(&format!(
                    "Screen Share: {res} ({}% zoom)",
                    (m.screen_zoom * 100.0).round() as i32
                ));
            } else if m.screen_capture.is_some() {
                stats_screen_t.set_text("Screen Share: Sharing your screen (16bpp RLE)");
            } else {
                stats_screen_t.set_text("Screen Share: Inactive");
            }
            glib::ControlFlow::Continue
        });
    }

    // Pre-join "Green Room" mic mute preference toggle
    {
        let media_m = Rc::clone(&media);
        let prejoin_mic_c = prejoin_mic_btn.clone();
        prejoin_mic_btn.connect_clicked(move |_| {
            let next_muted = {
                let mut m = media_m.borrow_mut();
                m.prejoin_join_muted = !m.prejoin_join_muted;
                m.settings.join_muted = m.prejoin_join_muted;
                if m.persist_settings {
                    m.settings.save();
                }
                m.prejoin_join_muted
            };
            set_dock_btn_state(
                &prejoin_mic_c,
                if next_muted {
                    "microphone-disabled-symbolic"
                } else {
                    "audio-input-microphone-symbolic"
                },
                if next_muted { "Join Muted" } else { "Mic Ready" },
                if next_muted {
                    DockStyle::Danger
                } else {
                    DockStyle::Normal
                },
            );
        });
    }

    // Pre-join "Green Room" camera preview toggle
    {
        let media_p = Rc::clone(&media);
        let prejoin_pic = prejoin_picture.clone();
        let prejoin_ph = prejoin_placeholder.clone();
        let prejoin_cam_c = prejoin_cam_btn.clone();
        prejoin_cam_btn.connect_clicked(move |_| {
            let mut m = media_p.borrow_mut();
            if m.prejoin_video.is_some() {
                m.prejoin_video = None;
                m.prejoin_cam_wanted = false;
                prejoin_pic.set_paintable(None::<&gdk::Paintable>);
                prejoin_ph.set_visible(true);
                set_dock_btn_state(
                    &prejoin_cam_c,
                    "camera-disabled-symbolic",
                    "Camera Off",
                    DockStyle::Danger,
                );
                return;
            }
            match VideoPipeline::new(VideoSource::Webcam) {
                Ok(v) => {
                    let paintable = v.sink_element().property::<gdk::Paintable>("paintable");
                    prejoin_pic.set_paintable(Some(&paintable));
                    if v.start().is_ok() {
                        prejoin_ph.set_visible(false);
                        m.prejoin_video = Some(v);
                        m.prejoin_cam_wanted = true;
                        set_dock_btn_state(
                            &prejoin_cam_c,
                            "camera-web-symbolic",
                            "Camera On",
                            DockStyle::Normal,
                        );
                    }
                }
                Err(e) => error!(error = %e, "Pre-join webcam preview failed"),
            }
        });
    }

    // Initial stage render + Layout Switcher handlers
    rebuild_stage(
        &stage_container,
        &video_picture,
        &local_preview_frame,
        &media,
        &layout_btn,
    );
    {
        let wire_layout = |btn: &CheckButton, mode: LayoutMode| {
            let media = Rc::clone(&media);
            let stage_container = stage_container.clone();
            let video_picture = video_picture.clone();
            let local_preview_frame = local_preview_frame.clone();
            let layout_btn = layout_btn.clone();
            let layout_popover = layout_popover.clone();
            btn.connect_toggled(move |b| {
                if b.is_active() {
                    {
                        let mut m = media.borrow_mut();
                        m.layout_mode = mode;
                        m.settings.default_layout = mode.as_key().to_string();
                        if m.persist_settings {
                            m.settings.save();
                        }
                    }
                    rebuild_stage(
                        &stage_container,
                        &video_picture,
                        &local_preview_frame,
                        &media,
                        &layout_btn,
                    );
                    layout_popover.popdown();
                }
            });
        };
        wire_layout(&gallery_mode_btn, LayoutMode::Gallery);
        wire_layout(&speaker_mode_btn, LayoutMode::Speaker);
        wire_layout(&top_strip_btn, LayoutMode::TopStrip);
        wire_layout(&side_by_side_btn, LayoutMode::SideBySide);
        wire_layout(&focus_mode_btn, LayoutMode::Focus);
    }
    {
        let media = Rc::clone(&media);
        let local_preview_frame = local_preview_frame.clone();
        hide_self_check.connect_toggled(move |b| {
            let hide = b.is_active();
            let has_cam = {
                let mut m = media.borrow_mut();
                m.hide_self_view = hide;
                m.settings.hide_self_view = hide;
                if m.persist_settings {
                    m.settings.save();
                }
                m.srtp_video_tx.is_some()
            };
            local_preview_frame.set_visible(!hide && has_cam);
        });
    }
    {
        let media = Rc::clone(&media);
        let stage_container = stage_container.clone();
        let video_picture = video_picture.clone();
        let local_preview_frame = local_preview_frame.clone();
        let layout_btn = layout_btn.clone();
        hide_non_video_check.connect_toggled(move |b| {
            {
                let mut m = media.borrow_mut();
                m.hide_non_video = b.is_active();
                m.settings.hide_non_video = b.is_active();
                if m.persist_settings {
                    m.settings.save();
                }
            }
            rebuild_stage(
                &stage_container,
                &video_picture,
                &local_preview_frame,
                &media,
                &layout_btn,
            );
        });
    }
    {
        let sidebar = sidebar.clone();
        let sidebar_stack_c = sidebar_stack.clone();
        let sidebar_title_c = sidebar_title.clone();
        let chat_dock_c = sidebar_dock_btn.clone();
        let people_dock_c = people_dock_btn.clone();
        let media_c = Rc::clone(&media);
        show_sidebar_check.connect_toggled(move |b| {
            let open = b.is_active();
            let tab = sidebar_stack_c
                .visible_child_name()
                .map(|s| s.to_string())
                .unwrap_or_else(|| "chat".to_string());
            let (count, unread) = {
                let mut m = media_c.borrow_mut();
                if open && tab == "chat" {
                    m.unread_chat_count = 0;
                }
                (m.roster_participants.len(), m.unread_chat_count)
            };
            sync_drawer_ui(
                &sidebar,
                &sidebar_stack_c,
                &sidebar_title_c,
                &chat_dock_c,
                &people_dock_c,
                open,
                &tab,
                count,
                unread,
            );
        });
    }
    {
        let sidebar = sidebar.clone();
        let sidebar_stack_c = sidebar_stack.clone();
        let sidebar_title_c = sidebar_title.clone();
        let chat_dock_c = sidebar_dock_btn.clone();
        let people_dock_c = people_dock_btn.clone();
        let show_sidebar_c = show_sidebar_check.clone();
        let media_c = Rc::clone(&media);
        sidebar_dock_btn.connect_clicked(move |_| {
            let open = show_sidebar_c.is_active();
            let on_chat = sidebar_stack_c.visible_child_name().as_deref() == Some("chat");
            if open && on_chat {
                show_sidebar_c.set_active(false);
            } else {
                sidebar_stack_c.set_visible_child_name("chat");
                let count = {
                    let mut m = media_c.borrow_mut();
                    m.unread_chat_count = 0;
                    m.roster_participants.len()
                };
                if !open {
                    show_sidebar_c.set_active(true);
                } else {
                    sync_drawer_ui(
                        &sidebar,
                        &sidebar_stack_c,
                        &sidebar_title_c,
                        &chat_dock_c,
                        &people_dock_c,
                        true,
                        "chat",
                        count,
                        0,
                    );
                }
            }
        });
    }
    {
        let sidebar = sidebar.clone();
        let sidebar_stack_c = sidebar_stack.clone();
        let sidebar_title_c = sidebar_title.clone();
        let chat_dock_c = sidebar_dock_btn.clone();
        let people_dock_c = people_dock_btn.clone();
        let show_sidebar_c = show_sidebar_check.clone();
        let media_c = Rc::clone(&media);
        people_dock_btn.connect_clicked(move |_| {
            let open = show_sidebar_c.is_active();
            let on_people = sidebar_stack_c.visible_child_name().as_deref() == Some("people");
            if open && on_people {
                show_sidebar_c.set_active(false);
            } else {
                sidebar_stack_c.set_visible_child_name("people");
                let (count, unread) = {
                    let m = media_c.borrow();
                    (m.roster_participants.len(), m.unread_chat_count)
                };
                if !open {
                    show_sidebar_c.set_active(true);
                } else {
                    sync_drawer_ui(
                        &sidebar,
                        &sidebar_stack_c,
                        &sidebar_title_c,
                        &chat_dock_c,
                        &people_dock_c,
                        true,
                        "people",
                        count,
                        unread,
                    );
                }
            }
        });
    }
    {
        let show_sidebar_c = show_sidebar_check.clone();
        sidebar_close_btn.connect_clicked(move |_| {
            show_sidebar_c.set_active(false);
        });
    }
    {
        let media = Rc::clone(&media);
        let stage_container = stage_container.clone();
        let video_picture = video_picture.clone();
        let local_preview_frame = local_preview_frame.clone();
        let layout_btn = layout_btn.clone();
        let popout_check_ref = popout_screen_check.clone();
        let layout_popover = layout_popover.clone();
        popout_screen_check.connect_toggled(move |b| {
            media.borrow_mut().screen_popped_out = b.is_active();
            sync_popout_window(
                &stage_container,
                &video_picture,
                &local_preview_frame,
                &media,
                &layout_btn,
                &popout_check_ref,
            );
            layout_popover.popdown();
        });
    }
    {
        let window_fs = window.clone();
        let controls_fs = controls_wrap.clone();
        let sidebar_fs = sidebar.clone();
        let show_sidebar_fs = show_sidebar_check.clone();
        let exit_fs_btn = exit_fullscreen_btn.clone();
        let layout_popover_fs = layout_popover.clone();
        fullscreen_check.connect_toggled(move |b| {
            let fs = b.is_active();
            if fs {
                window_fs.fullscreen();
                controls_fs.set_visible(false);
                sidebar_fs.set_visible(false);
                exit_fs_btn.set_visible(true);
            } else {
                window_fs.unfullscreen();
                controls_fs.set_visible(true);
                sidebar_fs.set_visible(show_sidebar_fs.is_active());
                exit_fs_btn.set_visible(false);
            }
            layout_popover_fs.popdown();
        });
    }
    {
        let fullscreen_check_exit = fullscreen_check.clone();
        exit_fullscreen_btn.connect_clicked(move |_| {
            fullscreen_check_exit.set_active(false);
        });
    }
    // Global keyboard shortcuts (F11/Esc Fullscreen, Ctrl+M/D Mic, Ctrl+E Cam,
    // Ctrl+Shift+C Chat, Ctrl+Shift+P People) + Spacebar Push-to-Talk
    {
        let key_ctrl = EventControllerKey::new();
        let fullscreen_check_key = fullscreen_check.clone();
        let stack_key = stack.clone();
        let window_key = window.clone();
        let mic_btn_key = mic_btn.clone();
        let cam_btn_key = cam_btn.clone();
        let chat_btn_key = sidebar_dock_btn.clone();
        let people_btn_key = people_dock_btn.clone();
        let media_key = Rc::clone(&media);
        key_ctrl.connect_key_pressed(move |_, key, _, mods| {
            if key == gdk::Key::F11 {
                fullscreen_check_key.set_active(!fullscreen_check_key.is_active());
                return glib::Propagation::Stop;
            }
            if key == gdk::Key::Escape && fullscreen_check_key.is_active() {
                fullscreen_check_key.set_active(false);
                return glib::Propagation::Stop;
            }
            if stack_key.visible_child_name().as_deref() != Some("meeting") {
                return glib::Propagation::Proceed;
            }
            let ctrl = mods.contains(gdk::ModifierType::CONTROL_MASK);
            let shift = mods.contains(gdk::ModifierType::SHIFT_MASK);
            if ctrl && !shift && (key == gdk::Key::m || key == gdk::Key::M || key == gdk::Key::d || key == gdk::Key::D) {
                mic_btn_key.emit_clicked();
                return glib::Propagation::Stop;
            }
            if ctrl && !shift && (key == gdk::Key::e || key == gdk::Key::E) {
                cam_btn_key.emit_clicked();
                return glib::Propagation::Stop;
            }
            if ctrl && shift && (key == gdk::Key::c || key == gdk::Key::C) {
                chat_btn_key.emit_clicked();
                return glib::Propagation::Stop;
            }
            if ctrl && shift && (key == gdk::Key::p || key == gdk::Key::P) {
                people_btn_key.emit_clicked();
                return glib::Propagation::Stop;
            }
            // Push-to-Talk: hold Space while muted (and not typing in an Entry) to unmute temporarily
            if key == gdk::Key::space && !ctrl && !shift {
                let typing = GtkWindowExt::focus(&window_key)
                    .map(|w| w.is::<Entry>() || w.is::<gtk4::Text>() || w.is::<TextView>())
                    .unwrap_or(false);
                if !typing {
                    let mut m = media_key.borrow_mut();
                    if !m.ptt_active {
                        if let Some(srtp) = m.srtp_audio.as_mut() {
                            if srtp.is_muted() {
                                srtp.set_muted(false);
                                m.ptt_active = true;
                                set_dock_btn_state(
                                    &mic_btn_key,
                                    "audio-input-microphone-symbolic",
                                    "Mic (PTT)",
                                    DockStyle::Speaking,
                                );
                                return glib::Propagation::Stop;
                            }
                        }
                    }
                }
            }
            glib::Propagation::Proceed
        });

        let media_rel = Rc::clone(&media);
        let mic_btn_rel = mic_btn.clone();
        key_ctrl.connect_key_released(move |_, key, _, _| {
            if key == gdk::Key::space {
                let mut m = media_rel.borrow_mut();
                if m.ptt_active {
                    m.ptt_active = false;
                    if let Some(srtp) = m.srtp_audio.as_mut() {
                        srtp.set_muted(true);
                    }
                    set_dock_btn_state(
                        &mic_btn_rel,
                        "microphone-disabled-symbolic",
                        "Muted",
                        DockStyle::Danger,
                    );
                }
            }
        });
        window.add_controller(key_ctrl);
    }
    {
        let media = Rc::clone(&media);
        let stage_container = stage_container.clone();
        let video_picture = video_picture.clone();
        let local_preview_frame = local_preview_frame.clone();
        let layout_btn = layout_btn.clone();
        let layout_popover = layout_popover.clone();
        unpin_btn.connect_clicked(move |_| {
            media.borrow_mut().pinned_ssrcs.clear();
            rebuild_stage(
                &stage_container,
                &video_picture,
                &local_preview_frame,
                &media,
                &layout_btn,
            );
            layout_popover.popdown();
        });
    }

    // Wire device dropdown selections into MediaState + live mid-call hot-switching
    {
        let media = Rc::clone(&media);
        mic_dropdown.connect_selected_notify(move |dd| {
            let idx = dd.selected() as usize;
            let mut m = media.borrow_mut();
            m.selected_mic = mic_targets.get(idx).cloned().flatten();
            m.settings.selected_mic = m.selected_mic.clone();
            if m.persist_settings {
                m.settings.save();
            }
            hot_switch_audio_devices(&mut m);
        });
    }
    {
        let media = Rc::clone(&media);
        speaker_dropdown.connect_selected_notify(move |dd| {
            let idx = dd.selected() as usize;
            let mut m = media.borrow_mut();
            m.selected_speaker = speaker_targets.get(idx).cloned().flatten();
            m.settings.selected_speaker = m.selected_speaker.clone();
            if m.persist_settings {
                m.settings.save();
            }
            hot_switch_audio_devices(&mut m);
        });
    }
    {
        let media = Rc::clone(&media);
        let local_preview_pic_c = local_preview_picture.clone();
        let local_preview_frm_c = local_preview_frame.clone();
        camera_dropdown.connect_selected_notify(move |dd| {
            let idx = dd.selected() as usize;
            let mut m = media.borrow_mut();
            m.selected_camera = camera_targets.get(idx).cloned().flatten();
            m.settings.selected_camera = m.selected_camera.clone();
            if m.persist_settings {
                m.settings.save();
            }
            hot_switch_camera_device(&mut m, &local_preview_pic_c, &local_preview_frm_c);
        });
    }
    let (ui_tx, ui_rx) = async_channel::unbounded::<UiMsg>();

    // Forward MeetingClient broadcast events into GTK main loop
    {
        let client_guard = rt.block_on(client.lock());
        let mut rx = client_guard.subscribe();
        let tx = ui_tx.clone();
        rt.spawn(async move {
            while let Ok(ev) = rx.recv().await {
                if tx.send(UiMsg::Meeting(ev)).await.is_err() {
                    break;
                }
            }
        });
    }

    // Main GTK event loop handler
    {
        let stack = stack.clone();
        let window_for_loop = window.clone();
        let status_pill = status_pill.clone();
        let status_dot = status_dot.clone();
        let status_badge = status_badge.clone();
        let join_status = join_status.clone();
        let lobby_label = lobby_label.clone();
        let participants_list = participants_list.clone();
        let chat_list = chat_list.clone();
        let chat_scroll_for_loop = chat_scroll.clone();
        let typing_label_for_loop = typing_label.clone();
        let video_picture = video_picture.clone();
        let local_preview_for_loop = local_preview_frame.clone();
        let stage_container = stage_container.clone();
        let layout_btn_for_loop = layout_btn.clone();
        let side_by_side_for_loop = side_by_side_btn.clone();
        let gallery_btn_for_loop = gallery_mode_btn.clone();
        let popout_check_for_loop = popout_screen_check.clone();
        let share_btn_for_loop = share_btn.clone();
        let media = Rc::clone(&media);
        let client_for_media = Arc::clone(&client);
        let nice_for_media = Arc::clone(&nice_ice);
        let as_offer_for_media = Arc::clone(&app_sharing_offer);
        let sharer_rx_for_media = Arc::clone(&sharer_frame_rx);
        let msis_for_media = Arc::clone(&active_video_msis);
        let slot_labels_for_media = Arc::clone(&slot_labels);
        let rt_for_media = Arc::clone(&rt);
        let tx_for_media = ui_tx.clone();
        let mic_btn_for_media = mic_btn.clone();
        let cam_btn_for_media = cam_btn.clone();
        let sidebar_for_loop = sidebar.clone();
        let sidebar_title_for_loop = sidebar_title.clone();
        let sidebar_dock_for_loop = sidebar_dock_btn.clone();
        let people_dock_for_loop = people_dock_btn.clone();
        let sidebar_stack_for_loop = sidebar_stack.clone();
        let show_sidebar_for_loop = show_sidebar_check.clone();
        let name_entry_for_media = name_entry.clone();
        let app_for_quit = app.clone();

        glib::spawn_future_local(async move {
            while let Ok(msg) = ui_rx.recv().await {
                match msg {
                    UiMsg::Quit => {
                        app_for_quit.quit();
                        break;
                    }
                    UiMsg::ProbeResult(Ok(summary)) => join_status.set_text(&summary),
                    UiMsg::ProbeResult(Err(err)) => {
                        join_status.set_text(&format!("Probe failed: {err}"))
                    }
                    UiMsg::JoinError(err) => {
                        stack.set_visible_child_name("join");
                        media.borrow_mut().connected_since = None;
                        set_header_status(&status_pill, &status_dot, &status_badge, StatusKind::Off, "Error", &err);
                        join_status.set_text(&format!("Join failed: {err}"));
                    }
                    UiMsg::MediaStatus(text) => {
                        media.borrow_mut().last_media_detail = text.clone();
                        status_pill.set_tooltip_text(Some(&text));
                    }
                    UiMsg::GalleryStreamAdded(stream) => {
                        let added = {
                            let mut m = media.borrow_mut();
                            if m.remote_tiles.iter().any(|t| t.ssrc == stream.ssrc) {
                                false
                            } else {
                                let tile_idx = m.remote_tiles.len() + 1;
                                let label = slot_labels_for_media
                                    .try_lock()
                                    .ok()
                                    .and_then(|g| g.get(&stream.ssrc).cloned())
                                    .or_else(|| {
                                        msis_for_media
                                            .try_lock()
                                            .ok()
                                            .and_then(|g| g.get(&stream.ssrc).cloned())
                                    })
                                    .unwrap_or_else(|| format!("Participant {tile_idx}"));
                                let paintable = stream.sink.property::<gdk::Paintable>("paintable");
                                m.remote_tiles.push(RemoteTileData {
                                    ssrc: stream.ssrc,
                                    label: label.clone(),
                                    paintable,
                                });
                                info!(ssrc = stream.ssrc, %label, tiles = m.remote_tiles.len(), "Added remote video tile to Gallery View");
                                true
                            }
                        };
                        if added {
                            rebuild_stage(
                                &stage_container,
                                &video_picture,
                                &local_preview_for_loop,
                                &media,
                                &layout_btn_for_loop,
                            );
                        }
                    }
                    UiMsg::RdpScreenFrame(frame) => {
                        let stride = (frame.width * 4) as usize;
                        let bytes = glib::Bytes::from_owned(frame.rgba);
                        let tex = gdk::MemoryTexture::new(
                            frame.width as i32,
                            frame.height as i32,
                            gdk::MemoryFormat::R8g8b8a8,
                            &bytes,
                            stride,
                        );
                        video_picture.set_paintable(Some(&tex));
                        let (became_active, popped_out) = {
                            let mut m = media.borrow_mut();
                            m.rdp_resolution = Some((frame.width, frame.height));
                            if !m.rdp_active {
                                m.rdp_active = true;
                                if !m.screen_popped_out {
                                    m.layout_mode = LayoutMode::SideBySide;
                                }
                                (true, m.screen_popped_out)
                            } else {
                                (false, m.screen_popped_out)
                            }
                        };
                        if became_active {
                            if !popped_out {
                                side_by_side_for_loop.set_active(true);
                            }
                            status_pill.set_tooltip_text(Some("Viewing remote screen share"));
                            sync_popout_window(
                                &stage_container,
                                &video_picture,
                                &local_preview_for_loop,
                                &media,
                                &layout_btn_for_loop,
                                &popout_check_for_loop,
                            );
                        }
                    }
                    UiMsg::RdpScreenStopped => {
                        let popout_to_close = {
                            let mut m = media.borrow_mut();
                            m.rdp_active = false;
                            m.rdp_resolution = None;
                            m.screen_zoom = 1.0;
                            m.screen_capture = None;
                            m.screencast = None;
                            if let Some(h) = m.rdp_task.take() {
                                h.abort();
                            }
                            if m.layout_mode == LayoutMode::SideBySide {
                                m.layout_mode = LayoutMode::Gallery;
                            }
                            m.popout_window.take()
                        };
                        if let Some(w) = popout_to_close {
                            w.set_child(None::<&gtk4::Widget>);
                            w.destroy();
                        }
                        set_dock_btn_state(
                            &share_btn_for_loop,
                            "screen-shared-symbolic",
                            "Share",
                            DockStyle::Normal,
                        );
                        let offer_slot = Arc::clone(&as_offer_for_media);
                        rt_for_media.spawn(async move {
                            *offer_slot.lock().await = None;
                        });
                        video_picture.set_paintable(None::<&gdk::Paintable>);
                        if media.borrow().layout_mode == LayoutMode::Gallery {
                            gallery_btn_for_loop.set_active(true);
                        }
                        rebuild_stage(
                            &stage_container,
                            &video_picture,
                            &local_preview_for_loop,
                            &media,
                            &layout_btn_for_loop,
                        );
                        status_pill.set_tooltip_text(Some("Connected to meeting"));
                    }
                    UiMsg::SrtpAudioReady {
                        local_rx_port,
                        remote_tx_port,
                        remote_key,
                    } => {
                        let mut m = media.borrow_mut();
                        m.audio_endpoint = Some((local_rx_port, remote_tx_port, remote_key));
                        let join_muted = m.prejoin_join_muted;
                        let cfg = SrtpEndpointConfig {
                            local_bind_port: local_rx_port,
                            remote_host: "127.0.0.1".into(),
                            remote_port: remote_tx_port,
                            local_key: m.local_srtp_key.raw,
                            remote_key,
                        };
                        match SrtpAudioTransport::new_with_devices(
                            &cfg,
                            false,
                            m.selected_mic.as_deref(),
                            m.selected_speaker.as_deref(),
                        ) {
                            Ok(mut transport) => {
                                transport.set_muted(join_muted);
                                if let Err(e) = transport.start() {
                                    error!(error = %e, "Failed to start SRTP audio");
                                } else {
                                    m.srtp_audio = Some(transport);
                                    set_dock_btn_state(
                                        &mic_btn_for_media,
                                        if join_muted {
                                            "microphone-disabled-symbolic"
                                        } else {
                                            "audio-input-microphone-symbolic"
                                        },
                                        if join_muted { "Muted" } else { "Mic" },
                                        if join_muted {
                                            DockStyle::Danger
                                        } else {
                                            DockStyle::Normal
                                        },
                                    );
                                    status_pill.set_tooltip_text(Some("Connected (Live ICE/SRTP Audio)"));
                                }
                            }
                            Err(e) => error!(error = %e, "SRTP audio init failed"),
                        }
                    }
                    UiMsg::SrtpVideoReady {
                        local_rx_port,
                        remote_tx_port,
                        remote_key,
                        payload_type,
                    } => {
                        let want_cam = {
                            let mut m = media.borrow_mut();
                            m.video_tx_port = Some(remote_tx_port);
                            m.video_payload_type = u32::from(payload_type);
                            let cfg = SrtpEndpointConfig {
                                local_bind_port: local_rx_port,
                                remote_host: "127.0.0.1".into(),
                                remote_port: remote_tx_port,
                                local_key: m.local_video_srtp_key.raw,
                                remote_key,
                            };
                            match MultiStreamVideoReceiver::new(&cfg, i32::from(payload_type), false) {
                                Ok((rx, mut stream_rx)) => {
                                    if let Err(e) = rx.start() {
                                        error!(error = %e, "Failed to start multi-stream SRTP video receiver");
                                    } else {
                                        m.srtp_video_rx = Some(rx);
                                        let tx = tx_for_media.clone();
                                        rt_for_media.spawn(async move {
                                            while let Some(stream) = stream_rx.recv().await {
                                                if tx.send(UiMsg::GalleryStreamAdded(stream)).await.is_err() {
                                                    break;
                                                }
                                            }
                                        });
                                        status_pill.set_tooltip_text(Some("Connected (Live ICE/SRTP Gallery Video)"));
                                    }
                                }
                                Err(e) => error!(error = %e, "Multi-stream SRTP video receiver init failed"),
                            }
                            m.prejoin_cam_wanted && m.srtp_video_tx.is_none()
                        };
                        if want_cam {
                            cam_btn_for_media.emit_clicked();
                        }
                    }
                    UiMsg::ScreenCastReady(Ok(sc)) => {
                        let node_id = sc.node_id;
                        let fd = sc.raw_fd();
                        let (share_w, share_h) = (sc.width, sc.height);
                        match ScreenCaptureSource::new_pipewire(fd, node_id, share_w, share_h) {
                            Ok((cap, frame_rx)) => {
                                {
                                    let mut m = media.borrow_mut();
                                    if let Some(h) = m.rdp_task.take() {
                                        h.abort();
                                    }
                                    m.rdp_active = false;
                                    m.screen_capture = Some(cap);
                                    m.screencast = Some(sc);
                                }
                                set_dock_btn_state(
                                    &share_btn_for_loop,
                                    "screen-shared-symbolic",
                                    "Stop Share",
                                    DockStyle::Active,
                                );
                                status_pill.set_tooltip_text(Some(&format!(
                                    "Sharing screen ({share_w}x{share_h})"
                                )));
                                let c = Arc::clone(&client_for_media);
                                let offer_slot = Arc::clone(&as_offer_for_media);
                                let rx_slot = Arc::clone(&sharer_rx_for_media);
                                let tx = tx_for_media.clone();
                                rt_for_media.spawn(async move {
                                    let _ = c.lock().await.stop_application_sharing().await;
                                    tokio::time::sleep(std::time::Duration::from_millis(300)).await;
                                    *rx_slot.lock().await = Some((frame_rx, share_w, share_h));
                                    match c
                                        .lock()
                                        .await
                                        .start_application_sharing_with_role(AppSharingRole::Sharer)
                                        .await
                                    {
                                        Ok(offer) => {
                                            info!("GTK4 sent addApplicationSharing SHARER offer (Wayland RDP)");
                                            *offer_slot.lock().await = Some(offer);
                                            let _ = tx
                                                .send(UiMsg::MediaStatus("Sharing Screen (RDP)".into()))
                                                .await;
                                        }
                                        Err(e) => {
                                            error!(error = %e, "Failed to start RDP screen sharing");
                                            let _ = tx
                                                .send(UiMsg::MediaStatus(format!(
                                                    "Screen Share Failed: {e}"
                                                )))
                                                .await;
                                        }
                                    }
                                });
                            }
                            Err(e) => {
                                error!(error = %e, "PipeWire RGBA screen capture init failed");
                                status_badge.set_text("Screen Capture Failed");
                            }
                        }
                    }
                    UiMsg::ScreenCastReady(Err(err)) => {
                        error!(error = %err, "Wayland ScreenCast failed");
                        status_badge.set_text("Screen share cancelled");
                    }
                    UiMsg::Meeting(ev) => match ev {
                        MeetingEvent::StateChanged(st) => match st {
                            MeetingState::Resolving => {
                                set_header_status(&status_pill, &status_dot, &status_badge, StatusKind::Waiting, "Resolving...", "Resolving meeting URL");
                            }
                            MeetingState::Joining => {
                                set_header_status(&status_pill, &status_dot, &status_badge, StatusKind::Waiting, "Joining...", "Authenticating with Skype for Business");
                            }
                            MeetingState::InLobby { message } => {
                                lobby_label.set_text(&message);
                                set_header_status(&status_pill, &status_dot, &status_badge, StatusKind::Waiting, "In Lobby", &message);
                                stack.set_visible_child_name("lobby");
                            }
                            MeetingState::Connected => {
                                let (was_lobby, notify_ok, spk) = {
                                    let mut m = media.borrow_mut();
                                    let was_in_lobby =
                                        stack.visible_child_name().as_deref() == Some("lobby");
                                    m.prejoin_video = None;
                                    m.mic_monitor = None;
                                    m.last_media_detail = "Connected to meeting".into();
                                    if m.connected_since.is_none() {
                                        m.connected_since = Some(std::time::Instant::now());
                                    }
                                    (was_in_lobby, m.persist_settings, m.selected_speaker.clone())
                                };
                                set_header_status(&status_pill, &status_dot, &status_badge, StatusKind::Live, "00:00", "Connected to meeting");
                                stack.set_visible_child_name("meeting");
                                if was_lobby && notify_ok {
                                    play_notification_chime(spk.as_deref());
                                    if !window_for_loop.is_active() {
                                        let notif = gio::Notification::new("Admitted to Meeting");
                                        notif.set_body(Some("You have been admitted from the lobby."));
                                        app_for_quit.send_notification(Some("sfb-admitted"), &notif);
                                    }
                                }
                                let should_start_av = {
                                    let mut m = media.borrow_mut();
                                    if m.av_started {
                                        false
                                    } else {
                                        m.av_started = true;
                                        true
                                    }
                                };
                                if should_start_av {
                                    // Gather libnice OC2007R2 + MRAS Edge relay candidates (Audio + Video) & send addAudioVideo offer
                                    let c = Arc::clone(&client_for_media);
                                    let nice_slot = Arc::clone(&nice_for_media);
                                    let tx = tx_for_media.clone();
                                    let (local_key_b64, local_vkey_b64) = {
                                        let m = media.borrow();
                                        (
                                            m.local_srtp_key.to_sdp_inline_base64(),
                                            m.local_video_srtp_key.to_sdp_inline_base64(),
                                        )
                                    };
                                    rt_for_media.spawn(async move {
                                        tokio::time::sleep(std::time::Duration::from_millis(150)).await;
                                        let mras = c.lock().await.fetch_media_relay_token().await.ok();
                                        if let Some(ref tok) = mras {
                                            let relay_summary = tok
                                                .relays
                                                .first()
                                                .map(|r| r.host_name.clone())
                                                .unwrap_or_else(|| "direct".into());
                                            info!(relay = %relay_summary, "GTK4 session acquired MRAS TURN token");
                                            let _ = tx
                                                .send(UiMsg::MediaStatus(format!(
                                                    "Connected (ICE / {relay_summary})"
                                                )))
                                                .await;
                                        }
                                        match NiceIceSession::gather_av(mras.as_ref(), true).await {
                                            Ok(nice) => {
                                                if let Ok(offer) = nice.build_av_sdp_offer(
                                                    "1001",
                                                    &local_key_b64,
                                                    Some(&local_vkey_b64),
                                                    false,
                                                ) {
                                                    *nice_slot.lock().await = Some(nice);
                                                    let _ = c.lock().await.add_audio_video(&offer).await;
                                                }
                                            }
                                            Err(e) => error!(error = %e, "GTK4 libnice gather failed"),
                                        }
                                    });
                                }
                                // Also subscribe to inbound RDP applicationSharing if available
                                let should_start_as = {
                                    let mut m = media.borrow_mut();
                                    if !m.app_sharing_started {
                                        m.app_sharing_started = true;
                                        true
                                    } else {
                                        false
                                    }
                                };
                                if should_start_as {
                                    let c = Arc::clone(&client_for_media);
                                    let offer_slot = Arc::clone(&as_offer_for_media);
                                    rt_for_media.spawn(async move {
                                        tokio::time::sleep(std::time::Duration::from_millis(600)).await;
                                        match c.lock().await.start_application_sharing().await {
                                            Ok(o) => {
                                                info!("GTK4 sent addApplicationSharing viewer offer");
                                                *offer_slot.lock().await = Some(o);
                                            }
                                            Err(e) => {
                                                info!(error = %e, "addApplicationSharing not started on initial connect (will retry on ScreenShareStarted)");
                                            }
                                        }
                                    });
                                }
                            }
                            MeetingState::Denied { reason } => {
                                media.borrow_mut().connected_since = None;
                                set_header_status(&status_pill, &status_dot, &status_badge, StatusKind::Off, "Denied", &reason);
                                join_status.set_text(&format!("Lobby denied: {reason}"));
                                stack.set_visible_child_name("join");
                            }
                            MeetingState::Left | MeetingState::Disconnected => {
                                media.borrow_mut().connected_since = None;
                                set_header_status(&status_pill, &status_dot, &status_badge, StatusKind::Off, "Ready", "Not connected to a meeting");
                                stack.set_visible_child_name("join");
                            }
                        },
                        MeetingEvent::ParticipantJoined(p) => {
                            if let Some(msi) = p.video_msi {
                                let msis = Arc::clone(&msis_for_media);
                                let name = p.display_name.clone();
                                rt_for_media.spawn(async move {
                                    msis.lock().await.insert(msi, name);
                                });
                            }
                            let local_name = name_entry_for_media.text().to_string();
                            let added_roster = if !p.display_name.eq_ignore_ascii_case(&local_name) {
                                let mut m = media.borrow_mut();
                                if !m.roster_participants.iter().any(|(id, _)| id == &p.id) {
                                    m.roster_participants.push((p.id.clone(), p.display_name.clone()));
                                    true
                                } else {
                                    false
                                }
                            } else {
                                false
                            };
                            let row = make_participant_row(&p.display_name, &format!("{:?}", p.role));
                            participants_list.append(&row);
                            if added_roster {
                                let now_hhmm = chrono::Local::now().format("%H:%M").to_string();
                                chat_list.append(&make_system_divider(
                                    &format!("{} joined", p.display_name),
                                    &now_hhmm,
                                ));
                                let (count, unread) = {
                                    let m = media.borrow();
                                    (m.roster_participants.len(), m.unread_chat_count)
                                };
                                let tab = sidebar_stack_for_loop
                                    .visible_child_name()
                                    .map(|s| s.to_string())
                                    .unwrap_or_else(|| "chat".into());
                                sync_drawer_ui(
                                    &sidebar_for_loop,
                                    &sidebar_stack_for_loop,
                                    &sidebar_title_for_loop,
                                    &sidebar_dock_for_loop,
                                    &people_dock_for_loop,
                                    show_sidebar_for_loop.is_active(),
                                    &tab,
                                    count,
                                    unread,
                                );
                                rebuild_stage(
                                    &stage_container,
                                    &video_picture,
                                    &local_preview_for_loop,
                                    &media,
                                    &layout_btn_for_loop,
                                );
                            }
                        }
                        MeetingEvent::ParticipantUpdated(p) => {
                            let local_name = name_entry_for_media.text().to_string();
                            if !p.display_name.eq_ignore_ascii_case(&local_name) {
                                let changed = {
                                    let mut m = media.borrow_mut();
                                    if !p.audio_muted {
                                        let next = Some(p.display_name.clone());
                                        if m.active_speaker_name != next {
                                            m.active_speaker_name = next;
                                            true
                                        } else {
                                            false
                                        }
                                    } else if m.active_speaker_name.as_deref() == Some(p.display_name.as_str()) {
                                        m.active_speaker_name = None;
                                        true
                                    } else {
                                        false
                                    }
                                };
                                if changed {
                                    rebuild_stage(
                                        &stage_container,
                                        &video_picture,
                                        &local_preview_for_loop,
                                        &media,
                                        &layout_btn_for_loop,
                                    );
                                }
                            }
                        }
                        MeetingEvent::ParticipantLeft { participant_id } => {
                            let left_name = {
                                let mut m = media.borrow_mut();
                                let name = m
                                    .roster_participants
                                    .iter()
                                    .find(|(id, _)| id == &participant_id)
                                    .map(|(_, n)| n.clone());
                                m.roster_participants.retain(|(id, _)| id != &participant_id);
                                name
                            };
                            if let Some(name) = left_name {
                                let now_hhmm = chrono::Local::now().format("%H:%M").to_string();
                                chat_list.append(&make_system_divider(
                                    &format!("{name} left"),
                                    &now_hhmm,
                                ));
                                let (count, unread) = {
                                    let m = media.borrow();
                                    (m.roster_participants.len(), m.unread_chat_count)
                                };
                                let tab = sidebar_stack_for_loop
                                    .visible_child_name()
                                    .map(|s| s.to_string())
                                    .unwrap_or_else(|| "chat".into());
                                sync_drawer_ui(
                                    &sidebar_for_loop,
                                    &sidebar_stack_for_loop,
                                    &sidebar_title_for_loop,
                                    &sidebar_dock_for_loop,
                                    &people_dock_for_loop,
                                    show_sidebar_for_loop.is_active(),
                                    &tab,
                                    count,
                                    unread,
                                );
                                rebuild_stage(
                                    &stage_container,
                                    &video_picture,
                                    &local_preview_for_loop,
                                    &media,
                                    &layout_btn_for_loop,
                                );
                            }
                        }
                        MeetingEvent::ParticipantVideoChanged {
                            participant_id,
                            display_name,
                            video_msi,
                            active,
                        } => {
                            let local_name = name_entry_for_media.text().to_string();
                            info!(%participant_id, ?display_name, ?video_msi, active, "UCWA ParticipantVideoChanged");
                            if let Some(msi) = video_msi {
                                let name = display_name.unwrap_or_else(|| format!("Participant {msi}"));
                                // Skip our own local video MSI so we don't subscribe to ourselves
                                if name.eq_ignore_ascii_case(&local_name) {
                                    continue;
                                }
                                if let Some(tile) = media.borrow_mut().remote_tiles.iter_mut().find(|t| t.ssrc == msi) {
                                    tile.label = name.clone();
                                }
                                let msis = Arc::clone(&msis_for_media);
                                rt_for_media.spawn(async move {
                                    let mut guard = msis.lock().await;
                                    if active {
                                        guard.insert(msi, name);
                                    } else {
                                        guard.remove(&msi);
                                    }
                                });
                            }
                        }
                        MeetingEvent::TypingStatus {
                            participant_name,
                            is_typing,
                        } => {
                            let local_name = name_entry_for_media.text().to_string();
                            if !participant_name.eq_ignore_ascii_case(&local_name) {
                                let mut m = media.borrow_mut();
                                if is_typing {
                                    m.typing_users
                                        .insert(participant_name, std::time::Instant::now());
                                } else {
                                    m.typing_users.remove(&participant_name);
                                }
                                update_typing_label(&typing_label_for_loop, &m.typing_users);
                            }
                        }
                        MeetingEvent::ChatReceived(chat) => {
                            let local_name = name_entry_for_media.text().to_string();
                            let is_self = chat.is_self || chat.sender_name.eq_ignore_ascii_case(&local_name);
                            if !is_self {
                                let mut m = media.borrow_mut();
                                if m.typing_users.remove(&chat.sender_name).is_some() {
                                    update_typing_label(&typing_label_for_loop, &m.typing_users);
                                }
                            }
                            let time_str = chat.timestamp.format("%H:%M").to_string();
                            let row = make_chat_bubble(&chat.sender_name, &chat.text, &time_str, is_self);
                            chat_list.append(&row);
                            let sc = chat_scroll_for_loop.clone();
                            glib::idle_add_local_once(move || {
                                let vadj = sc.vadjustment();
                                vadj.set_value((vadj.upper() - vadj.page_size()).max(0.0));
                            });
                            if !is_self {
                                let sidebar_open = show_sidebar_for_loop.is_active();
                                let on_chat_tab =
                                    sidebar_stack_for_loop.visible_child_name().as_deref() == Some("chat");
                                if !sidebar_open || !on_chat_tab {
                                    let (count, unread) = {
                                        let mut m = media.borrow_mut();
                                        m.unread_chat_count += 1;
                                        (m.roster_participants.len(), m.unread_chat_count)
                                    };
                                    let tab = sidebar_stack_for_loop
                                        .visible_child_name()
                                        .map(|s| s.to_string())
                                        .unwrap_or_else(|| "chat".into());
                                    sync_drawer_ui(
                                        &sidebar_for_loop,
                                        &sidebar_stack_for_loop,
                                        &sidebar_title_for_loop,
                                        &sidebar_dock_for_loop,
                                        &people_dock_for_loop,
                                        sidebar_open,
                                        &tab,
                                        count,
                                        unread,
                                    );
                                }
                                let (notify_ok, spk) = {
                                    let m = media.borrow();
                                    (m.persist_settings, m.selected_speaker.clone())
                                };
                                if notify_ok && !window_for_loop.is_active() {
                                    play_notification_chime(spk.as_deref());
                                    let notif = gio::Notification::new(&format!(
                                        "Chat from {}",
                                        chat.sender_name
                                    ));
                                    notif.set_body(Some(&chat.text));
                                    app_for_quit.send_notification(Some("sfb-chat"), &notif);
                                }
                            }
                        }
                        MeetingEvent::AudioVideoNegotiated { sdp_answer } => {
                            if media.borrow().srtp_audio.is_some() {
                                info!("Ignoring mid-call renegotiation SDP answer (active SRTP bridges preserved)");
                                continue;
                            }
                            let sections = parse_sdp_sections(&sdp_answer);
                            let audio_key = sections
                                .iter()
                                .find(|s| s.media_type == "audio")
                                .and_then(|s| s.remote_srtp_key.clone())
                                .or_else(|| parse_sdp_answer(&sdp_answer).and_then(|p| p.remote_srtp_key));
                            let video_mcu_ssrcs: Vec<u32> = sections
                                .iter()
                                .filter(|s| s.media_type == "video" && s.remote_port > 0)
                                .filter_map(|s| s.ssrc_range_start)
                                .collect();
                            let video_info = sections
                                .iter()
                                .find(|s| s.media_type == "video" && s.remote_port > 0)
                                .and_then(|s| {
                                    let k = s.remote_srtp_key.clone()?;
                                    let pt = s.payload_types.first().copied().unwrap_or(122);
                                    let mcu_ssrc = s.ssrc_range_start.unwrap_or(0);
                                    Some((k, pt, mcu_ssrc, video_mcu_ssrcs))
                                });

                            if let Some(remote_key) = audio_key {
                                let nice_slot = Arc::clone(&nice_for_media);
                                let tx = tx_for_media.clone();
                                let fallback_port = media.borrow().local_audio_port;
                                let local_vkey_raw = media.borrow().local_video_srtp_key.raw;
                                let msis_for_av = Arc::clone(&msis_for_media);
                                let slot_labels_for_av = Arc::clone(&slot_labels_for_media);
                                rt_for_media.spawn(async move {
                                    let _a_sock = std::net::UdpSocket::bind("127.0.0.1:0").ok();
                                    let _v_sock = std::net::UdpSocket::bind("127.0.0.1:0").ok();
                                    let _vrtcp_sock = std::net::UdpSocket::bind("127.0.0.1:0").ok();
                                    let gst_rx_port = _a_sock
                                        .as_ref()
                                        .and_then(|s| s.local_addr().ok())
                                        .map(|a| a.port())
                                        .unwrap_or(fallback_port);
                                    let prealloc_v_rx_port = _v_sock
                                        .as_ref()
                                        .and_then(|s| s.local_addr().ok())
                                        .map(|a| a.port())
                                        .unwrap_or(fallback_port.saturating_add(2));
                                    let prealloc_vrtcp_rx_port = _vrtcp_sock
                                        .as_ref()
                                        .and_then(|s| s.local_addr().ok())
                                        .map(|a| a.port())
                                        .unwrap_or(fallback_port.saturating_add(4));
                                    drop(_a_sock);
                                    drop(_v_sock);
                                    drop(_vrtcp_sock);
                                    let gst_rx_addr: SocketAddr =
                                        format!("127.0.0.1:{gst_rx_port}").parse().unwrap();
                                    let mut guard = nice_slot.lock().await;
                                    if let Some(nice) = guard.as_mut() {
                                        match nice.start_media_bridge(&sdp_answer, gst_rx_addr).await {
                                            Ok(gst_tx_target) => {
                                                let _ = tx
                                                    .send(UiMsg::SrtpAudioReady {
                                                        local_rx_port: gst_rx_port,
                                                        remote_tx_port: gst_tx_target.port(),
                                                        remote_key: remote_key.raw,
                                                    })
                                                    .await;
                                            }
                                            Err(e) => error!(error = %e, "GTK4 libnice audio bridge failed"),
                                        }
                                        if let Some((vkey, vpt, mcu_ssrc, video_mcu_ssrcs)) = video_info {
                                            let v_rx_port = prealloc_v_rx_port;
                                            let v_rx_addr: SocketAddr =
                                                format!("127.0.0.1:{v_rx_port}").parse().unwrap();
                                            match nice.start_video_bridge(&sdp_answer, v_rx_addr).await {
                                                Ok(v_tx_target) => {
                                                    let _ = tx
                                                        .send(UiMsg::SrtpVideoReady {
                                                            local_rx_port: v_rx_port,
                                                            remote_tx_port: v_tx_target.port(),
                                                            remote_key: vkey.raw,
                                                            payload_type: vpt,
                                                        })
                                                        .await;
                                                    let rtcp_rx_addr: SocketAddr =
                                                        format!("127.0.0.1:{prealloc_vrtcp_rx_port}")
                                                            .parse()
                                                            .unwrap();
                                                    if let Ok(rtcp_tx_target) =
                                                        nice.start_video_rtcp_bridge(rtcp_rx_addr).await
                                                    {
                                                        let rcfg = SrtpEndpointConfig {
                                                            local_bind_port: prealloc_vrtcp_rx_port,
                                                            remote_host: "127.0.0.1".into(),
                                                            remote_port: rtcp_tx_target.port(),
                                                            local_key: local_vkey_raw,
                                                            remote_key: vkey.raw,
                                                        };
                                                        if let Ok(rb) = SrtpRtcpBridge::new(&rcfg) {
                                                            let _ = rb.start();
                                                            let msis_for_vsr = Arc::clone(&msis_for_av);
                                                            let labels_for_vsr = Arc::clone(&slot_labels_for_av);
                                                            tokio::spawn(async move {
                                                                let mut req_id: u16 = 1;
                                                                for _ in 0..60 {
                                                                    tokio::time::sleep(std::time::Duration::from_secs(4)).await;
                                                                    let targets: Vec<(u32, String)> = msis_for_vsr
                                                                        .lock()
                                                                        .await
                                                                        .iter()
                                                                        .map(|(&msi, name)| (msi, name.clone()))
                                                                        .take(6)
                                                                        .collect();
                                                                    if targets.is_empty() {
                                                                        let vsr = build_ms_rtp_vsr_rtcp(
                                                                            1001,
                                                                            mcu_ssrc,
                                                                            MS_RTP_VSR_SOURCE_ANY,
                                                                            req_id,
                                                                            vpt,
                                                                        );
                                                                        req_id = req_id.wrapping_add(1).max(1);
                                                                        rb.send_rtcp(&vsr);
                                                                    } else {
                                                                        // Assign each remote participant to its own multiplexed m=video channel (sender_ssrc & mcu_ssrc)!
                                                                        let max_slots = video_mcu_ssrcs.len().max(1);
                                                                        for (idx, (target_msi, name)) in targets.into_iter().take(max_slots).enumerate() {
                                                                            let sender_ssrc = 1001u32 + (idx as u32) * 100;
                                                                            let mcu_s = video_mcu_ssrcs.get(idx).copied().unwrap_or(mcu_ssrc);
                                                                            labels_for_vsr.lock().await.insert(mcu_s, name);
                                                                            let tv = build_ms_rtp_vsr_rtcp(
                                                                                sender_ssrc,
                                                                                mcu_s,
                                                                                target_msi,
                                                                                req_id,
                                                                                vpt,
                                                                            );
                                                                            req_id = req_id.wrapping_add(1).max(1);
                                                                            rb.send_rtcp(&tv);
                                                                        }
                                                                    }
                                                                }
                                                            });
                                                        }
                                                    }
                                                }
                                                Err(e) => error!(error = %e, "GTK4 libnice video bridge failed"),
                                            }
                                        }
                                    }
                                });
                            }
                        }
                        MeetingEvent::ScreenShareStarted { presenter_name, .. } => {
                            let now_hhmm = chrono::Local::now().format("%H:%M").to_string();
                            chat_list.append(&make_system_divider(
                                &format!("{presenter_name} started sharing"),
                                &now_hhmm,
                            ));
                            let local_name = name_entry_for_media.text().to_string();
                            let remote_takeover = {
                                let m = media.borrow();
                                (m.screencast.is_some() || m.screen_capture.is_some())
                                    && !presenter_name.eq_ignore_ascii_case(&local_name)
                                    && presenter_name != "Presenter"
                            };
                            if remote_takeover {
                                info!(%presenter_name, "Another participant took over screen sharing — stopping local share and switching to viewer");
                                let mut m = media.borrow_mut();
                                if let Some(h) = m.rdp_task.take() {
                                    h.abort();
                                }
                                m.screen_capture = None;
                                m.screencast = None;
                                m.rdp_active = false;
                                set_dock_btn_state(
                                    &share_btn_for_loop,
                                    "screen-shared-symbolic",
                                    "Share",
                                    DockStyle::Normal,
                                );
                                status_pill.set_tooltip_text(Some(&format!(
                                    "Viewing {presenter_name}'s screen"
                                )));
                            } else {
                                info!(%presenter_name, "Remote screen share started — ensuring applicationSharing viewer session");
                            }
                            let c = Arc::clone(&client_for_media);
                            let offer_slot = Arc::clone(&as_offer_for_media);
                            rt_for_media.spawn(async move {
                                if remote_takeover {
                                    *offer_slot.lock().await = None;
                                }
                                if offer_slot.lock().await.is_none() {
                                    if let Ok(o) = c.lock().await.start_application_sharing().await {
                                        info!("GTK4 sent addApplicationSharing viewer offer on ScreenShareStarted");
                                        *offer_slot.lock().await = Some(o);
                                    }
                                }
                            });
                        }
                        MeetingEvent::ScreenShareStopped { .. } => {
                            let now_hhmm = chrono::Local::now().format("%H:%M").to_string();
                            chat_list.append(&make_system_divider(
                                "Screen sharing stopped",
                                &now_hhmm,
                            ));
                            let _ = tx_for_media.try_send(UiMsg::RdpScreenStopped);
                        }
                        MeetingEvent::ApplicationSharingNegotiated { sdp_answer } => {
                            if media.borrow().rdp_task.is_some() {
                                info!("Ignoring duplicate/renegotiation ApplicationSharing SDP answer");
                                continue;
                            }
                            if let Some(ans) = parse_sdp_answer(&sdp_answer) {
                                if let (Some((rip, rport)), Some(rufrag), Some(rpwd), Some(rkey)) = (
                                    ans.tcp_pass_relay_endpoint(),
                                    ans.ice_ufrag.clone(),
                                    ans.ice_pwd.clone(),
                                    ans.remote_srtp_key.clone(),
                                ) {
                                    let offer_slot = Arc::clone(&as_offer_for_media);
                                    let rx_slot = Arc::clone(&sharer_rx_for_media);
                                    let c = Arc::clone(&client_for_media);
                                    let tx = tx_for_media.clone();
                                    let handle = rt_for_media.spawn(async move {
                                        let Some(offer) = offer_slot.lock().await.clone() else {
                                            error!("ApplicationSharingNegotiated without local offer");
                                            return;
                                        };
                                        let Ok(peer) = format!("{rip}:{rport}").parse::<SocketAddr>() else {
                                            error!(%rip, rport, "Invalid applicationSharing peer address");
                                            return;
                                        };
                                        match connect_appsharing_xdata(
                                            peer,
                                            offer.ice_ufrag.clone(),
                                            offer.ice_pwd.clone(),
                                            rufrag,
                                            rpwd,
                                            offer.local_srtp_key.clone(),
                                            rkey,
                                            1,
                                        )
                                        .await
                                        {
                                            Ok(tr) => {
                                                for _ in 0..40 {
                                                    if tr.ice_connected.load(std::sync::atomic::Ordering::Relaxed) {
                                                        break;
                                                    }
                                                    tokio::time::sleep(std::time::Duration::from_millis(150)).await;
                                                }
                                                let prflx = tr.prflx_addr.lock().ok().and_then(|g| *g);
                                                let _ = c
                                                    .lock()
                                                    .await
                                                    .renegotiate_application_sharing(&offer, &rip, rport, prflx, tr.local_addr.port())
                                                    .await;
                                                tokio::time::sleep(std::time::Duration::from_millis(500)).await;
                                                if offer.role == AppSharingRole::Sharer {
                                                    if let Some((frame_rx, share_w, share_h)) = rx_slot.lock().await.take() {
                                                        info!(share_w, share_h, "Starting IronRDP server for outbound Wayland screen share");
                                                        let sharer_handle = spawn_rdp_sharer(
                                                            tr.tx.clone(),
                                                            tr.rx,
                                                            frame_rx,
                                                            share_w,
                                                            share_h,
                                                        );
                                                        let _ = sharer_handle.await;
                                                        let _ = tx.send(UiMsg::RdpScreenStopped).await;
                                                    }
                                                } else {
                                                    let (mut frame_rx, rdp_handle) =
                                                        spawn_rdp_viewer(tr.tx.clone(), tr.rx, tr.local_addr);
                                                    while let Some(frame) = frame_rx.recv().await {
                                                        if tx.send(UiMsg::RdpScreenFrame(frame)).await.is_err() {
                                                            break;
                                                        }
                                                    }
                                                    rdp_handle.abort();
                                                    let _ = tx.send(UiMsg::RdpScreenStopped).await;
                                                }
                                            }
                                            Err(e) => {
                                                error!(error = %e, "Failed to connect applicationSharing ICE-TCP transport");
                                            }
                                        }
                                    });
                                    media.borrow_mut().rdp_task = Some(handle);
                                }
                            }
                        }
                        MeetingEvent::Error(err) => {
                            error!(%err, "Meeting protocol error");
                        }
                        _ => {}
                    },
                }
            }
        });
    }

    // --- Button Handlers ---
    {
        let client = Arc::clone(&client);
        let rt = Arc::clone(&rt);
        let url_entry = url_entry.clone();
        let tx = ui_tx.clone();
        probe_btn.connect_clicked(move |_| {
            let url = url_entry.text().to_string();
            let client = Arc::clone(&client);
            let tx = tx.clone();
            rt.spawn(async move {
                let guard = client.lock().await;
                let res = guard.probe(&url).await.map(|report| {
                    let info = &report.launcher;
                    let parsed = &report.meeting_url;
                    let oauth = report
                        .oauth_challenge
                        .as_ref()
                        .map(|o| format!(" | OAuth={}", o.grant_type))
                        .unwrap_or_default();
                    format!(
                        "Server: {} ({}) | valid={} | LWA={} | organizer={}{oauth}",
                        info.server_fqdn.as_deref().unwrap_or("unknown"),
                        info.server_build.as_deref().unwrap_or("unknown"),
                        info.valid_meeting,
                        info.is_lwa_enabled,
                        parsed.organizer
                    )
                });
                let _ = tx
                    .send(UiMsg::ProbeResult(res.map_err(|e| e.to_string())))
                    .await;
            });
        });
    }

    {
        let client = Arc::clone(&client);
        let rt = Arc::clone(&rt);
        let url_entry = url_entry.clone();
        let name_entry = name_entry.clone();
        let media_join = Rc::clone(&media);
        let tx = ui_tx.clone();
        join_btn.connect_clicked(move |_| {
            let url = url_entry.text().to_string();
            let name = name_entry.text().to_string();
            {
                let mut m = media_join.borrow_mut();
                m.mic_monitor = None;
                if m.persist_settings {
                    if !name.trim().is_empty() {
                        m.settings.display_name = name.trim().to_string();
                    }
                    m.settings.record_recent_meeting(&url);
                    m.settings.save();
                }
            }
            let client = Arc::clone(&client);
            let tx = tx.clone();
            rt.spawn(async move {
                let mut guard = client.lock().await;
                if let Err(e) = guard.join(&url, &name).await {
                    let _ = tx.send(UiMsg::JoinError(e.to_string())).await;
                }
            });
        });
    }

    {
        let client = Arc::clone(&client);
        let rt = Arc::clone(&rt);
        let chat_buf_for_send = chat_buffer.clone();
        let send_action = move || {
            let text = chat_buf_for_send
                .text(&chat_buf_for_send.start_iter(), &chat_buf_for_send.end_iter(), false)
                .to_string();
            if text.trim().is_empty() {
                return;
            }
            chat_buf_for_send.set_text("");
            let client = Arc::clone(&client);
            rt.spawn(async move {
                let guard = client.lock().await;
                if let Err(e) = guard.send_chat(&text).await {
                    error!(error = %e, "Failed to send chat");
                }
            });
        };
        let send_click = send_action.clone();
        chat_send_btn.connect_clicked(move |_| send_click());

        // Enter sends immediately; Shift+Enter inserts a newline in the multi-line composer.
        let chat_key = EventControllerKey::new();
        chat_key.connect_key_pressed(move |_, key, _, mods| {
            if (key == gdk::Key::Return || key == gdk::Key::KP_Enter)
                && !mods.contains(gdk::ModifierType::SHIFT_MASK)
            {
                send_action();
                return glib::Propagation::Stop;
            }
            glib::Propagation::Proceed
        });
        chat_view.add_controller(chat_key);
    }

    {
        let media = Rc::clone(&media);
        let mic_btn_clone = mic_btn.clone();
        mic_btn.connect_clicked(move |_| {
            let mut m = media.borrow_mut();
            if let Some(srtp) = m.srtp_audio.as_mut() {
                let next = !srtp.is_muted();
                srtp.set_muted(next);
                set_dock_btn_state(
                    &mic_btn_clone,
                    if next { "microphone-disabled-symbolic" } else { "audio-input-microphone-symbolic" },
                    if next { "Muted" } else { "Mic" },
                    if next { DockStyle::Danger } else { DockStyle::Normal },
                );
                return;
            }
            if m.audio.is_none() {
                match AudioPipeline::new() {
                    Ok(a) => {
                        let _ = a.start();
                        m.audio = Some(a);
                    }
                    Err(e) => {
                        error!(error = %e, "Failed to open audio pipeline");
                        return;
                    }
                }
            }
            if let Some(audio) = m.audio.as_mut() {
                let next = !audio.is_muted();
                audio.set_muted(next);
                set_dock_btn_state(
                    &mic_btn_clone,
                    if next { "microphone-disabled-symbolic" } else { "audio-input-microphone-symbolic" },
                    if next { "Muted" } else { "Mic" },
                    if next { DockStyle::Danger } else { DockStyle::Normal },
                );
            }
        });
    }

    {
        let media = Rc::clone(&media);
        let client = Arc::clone(&client);
        let nice_ice = Arc::clone(&nice_ice);
        let rt = Arc::clone(&rt);
        let video_picture = video_picture.clone();
        let local_preview_picture = local_preview_picture.clone();
        let local_preview_frame = local_preview_frame.clone();
        let cam_btn_clone = cam_btn.clone();
        cam_btn.connect_clicked(move |_| {
            let mut m = media.borrow_mut();
            if m.srtp_video_tx.is_some() || m.video.is_some() {
                m.srtp_video_tx = None;
                m.video = None;
                local_preview_picture.set_paintable(None::<&gdk::Paintable>);
                local_preview_frame.set_visible(false);
                if m.srtp_video_rx.is_none() {
                    video_picture.set_paintable(None::<&gdk::Paintable>);
                }
                set_dock_btn_state(
                    &cam_btn_clone,
                    "camera-disabled-symbolic",
                    "Camera",
                    DockStyle::Danger,
                );
                if m.video_tx_port.is_some() {
                    m.sdp_version += 1;
                    let ver = m.sdp_version;
                    let ak = m.local_srtp_key.to_sdp_inline_base64();
                    let vk = m.local_video_srtp_key.to_sdp_inline_base64();
                    let client = Arc::clone(&client);
                    let nice_ice = Arc::clone(&nice_ice);
                    rt.spawn(async move {
                        let offer = {
                            let guard = nice_ice.lock().await;
                            guard.as_ref().and_then(|n| {
                                n.build_av_sdp_offer_versioned(
                                    "1001",
                                    ver,
                                    &ak,
                                    Some(&vk),
                                    false,
                                    true, // a=recvonly -> tells A/V MCU to clear our video tile on remote clients
                                )
                                .ok()
                            })
                        };
                        if let Some(sdp) = offer {
                            if let Err(e) = client.lock().await.renegotiate_audio_video(&sdp).await
                            {
                                error!(error = %e, "Camera-off UCWA renegotiation failed");
                            }
                        }
                    });
                }
                return;
            }
            if let Some(v_tx_port) = m.video_tx_port {
                let vcfg = SrtpEndpointConfig {
                    local_bind_port: 0,
                    remote_host: "127.0.0.1".into(),
                    remote_port: v_tx_port,
                    local_key: m.local_video_srtp_key.raw,
                    remote_key: m.local_video_srtp_key.raw,
                };
                match SrtpVideoSender::new_webcam_with_device(
                    &vcfg,
                    m.video_payload_type,
                    true,
                    m.selected_camera.as_deref(),
                ) {
                    Ok(tx) => {
                        if let Some(sink) = tx.preview_sink_element() {
                            let paintable = sink.property::<gdk::Paintable>("paintable");
                            local_preview_picture.set_paintable(Some(&paintable));
                            local_preview_frame.set_visible(true);
                        }
                        if let Err(e) = tx.start() {
                            error!(error = %e, "Failed to start live SRTP webcam sender");
                            local_preview_picture.set_paintable(None::<&gdk::Paintable>);
                            local_preview_frame.set_visible(false);
                        } else {
                            info!("Started live SRTP webcam sender (pt={})", m.video_payload_type);
                            m.srtp_video_tx = Some(tx);
                            set_dock_btn_state(
                                &cam_btn_clone,
                                "camera-web-symbolic",
                                "Camera",
                                DockStyle::Normal,
                            );
                            if m.sdp_version > 1 {
                                m.sdp_version += 1;
                                let ver = m.sdp_version;
                                let ak = m.local_srtp_key.to_sdp_inline_base64();
                                let vk = m.local_video_srtp_key.to_sdp_inline_base64();
                                let client = Arc::clone(&client);
                                let nice_ice = Arc::clone(&nice_ice);
                                rt.spawn(async move {
                                    let offer = {
                                        let guard = nice_ice.lock().await;
                                        guard.as_ref().and_then(|n| {
                                            n.build_av_sdp_offer_versioned(
                                                "1001",
                                                ver,
                                                &ak,
                                                Some(&vk),
                                                false,
                                                false, // a=sendrecv -> resumes outbound video
                                            )
                                            .ok()
                                        })
                                    };
                                    if let Some(sdp) = offer {
                                        if let Err(e) =
                                            client.lock().await.renegotiate_audio_video(&sdp).await
                                        {
                                            error!(error = %e, "Camera-on UCWA renegotiation failed");
                                        }
                                    }
                                });
                            }
                            return;
                        }
                    }
                    Err(e) => error!(error = %e, "SRTP webcam sender init failed, falling back to local preview"),
                }
            }
            match VideoPipeline::new(VideoSource::Webcam) {
                Ok(vp) => {
                    let paintable = vp.sink_element().property::<gdk::Paintable>("paintable");
                    video_picture.set_paintable(Some(&paintable));
                    if let Err(e) = vp.start() {
                        error!(error = %e, "Failed to start webcam");
                    } else {
                        m.video = Some(vp);
                        set_dock_btn_state(
                            &cam_btn_clone,
                            "camera-web-symbolic",
                            "Camera",
                            DockStyle::Normal,
                        );
                    }
                }
                Err(e) => error!(error = %e, "Failed to initialize webcam pipeline"),
            }
        });
    }

    {
        let media = Rc::clone(&media);
        let speaker_btn_clone = speaker_btn.clone();
        speaker_btn.connect_clicked(move |_| {
            let mut m = media.borrow_mut();
            if let Some(srtp) = m.srtp_audio.as_mut() {
                let next = !srtp.is_speaker_muted();
                srtp.set_speaker_muted(next);
                set_dock_btn_state(
                    &speaker_btn_clone,
                    if next { "audio-volume-muted-symbolic" } else { "audio-volume-high-symbolic" },
                    if next { "Muted" } else { "Audio" },
                    if next { DockStyle::Danger } else { DockStyle::Normal },
                );
            }
        });
    }

    {
        let media = Rc::clone(&media);
        let video_picture = video_picture.clone();
        let stage_container = stage_container.clone();
        let layout_btn = layout_btn.clone();
        let local_preview_picture = local_preview_picture.clone();
        let local_preview_frame = local_preview_frame.clone();
        test_video_btn.connect_clicked(move |_| {
            {
                let mut m = media.borrow_mut();
                if let Some(v_tx_port) = m.video_tx_port {
                    let vcfg = SrtpEndpointConfig {
                        local_bind_port: 0,
                        remote_host: "127.0.0.1".into(),
                        remote_port: v_tx_port,
                        local_key: m.local_video_srtp_key.raw,
                        remote_key: m.local_video_srtp_key.raw,
                    };
                    match SrtpVideoSender::new_test_pattern_with_preview(
                        &vcfg,
                        m.video_payload_type,
                        "smpte",
                        true,
                    ) {
                        Ok(tx) => {
                            if let Some(sink) = tx.preview_sink_element() {
                                let paintable = sink.property::<gdk::Paintable>("paintable");
                                local_preview_picture.set_paintable(Some(&paintable));
                                local_preview_frame.set_visible(!m.hide_self_view);
                            }
                            if let Err(e) = tx.start() {
                                error!(error = %e, "Failed to start live SRTP test video");
                                local_preview_picture.set_paintable(None::<&gdk::Paintable>);
                                local_preview_frame.set_visible(false);
                            } else {
                                info!("Started live SRTP SMPTE test video sender");
                                m.srtp_video_tx = Some(tx);
                                return;
                            }
                        }
                        Err(e) => error!(error = %e, "SRTP test video init failed"),
                    }
                }
                match VideoPipeline::new(VideoSource::TestPattern) {
                    Ok(vp) => {
                        let paintable = vp.sink_element().property::<gdk::Paintable>("paintable");
                        video_picture.set_paintable(Some(&paintable));
                        if let Err(e) = vp.start() {
                            error!(error = %e, "Failed to start test video");
                        } else {
                            info!("Started GStreamer gtk4paintablesink test video");
                            m.video = Some(vp);
                            m.rdp_active = true;
                        }
                    }
                    Err(e) => error!(error = %e, "Failed to create test video pipeline"),
                }
            }
            rebuild_stage(
                &stage_container,
                &video_picture,
                &local_preview_frame,
                &media,
                &layout_btn,
            );
        });
    }

    {
        let rt = Arc::clone(&rt);
        let tx = ui_tx.clone();
        let media = Rc::clone(&media);
        let client = Arc::clone(&client);
        let offer_slot = Arc::clone(&app_sharing_offer);
        let share_btn_clone = share_btn.clone();
        let status_pill_share = status_pill.clone();
        share_btn.connect_clicked(move |_| {
            {
                let mut m = media.borrow_mut();
                if m.screencast.is_some() || m.screen_capture.is_some() {
                    if let Some(h) = m.rdp_task.take() {
                        h.abort();
                    }
                    m.screen_capture = None;
                    m.screencast = None;
                    m.rdp_active = false;
                    set_dock_btn_state(
                        &share_btn_clone,
                        "screen-shared-symbolic",
                        "Share",
                        DockStyle::Normal,
                    );
                    status_pill_share.set_tooltip_text(Some("Connected to meeting"));
                    let client = Arc::clone(&client);
                    let offer_slot = Arc::clone(&offer_slot);
                    rt.spawn(async move {
                        *offer_slot.lock().await = None;
                        if let Err(e) = client.lock().await.stop_application_sharing().await {
                            error!(error = %e, "Stop RDP screen sharing failed");
                        }
                    });
                    return;
                }
            }
            let tx = tx.clone();
            rt.spawn(async move {
                let res = request_wayland_screencast()
                    .await
                    .map_err(|e| e.to_string());
                let _ = tx.send(UiMsg::ScreenCastReady(res)).await;
            });
        });
    }

    let wire_leave = |btn: &Button| {
        let client = Arc::clone(&client);
        let rt = Arc::clone(&rt);
        let media = Rc::clone(&media);
        let video_picture = video_picture.clone();
        let stage_container = stage_container.clone();
        let layout_btn = layout_btn.clone();
        let gallery_mode_btn = gallery_mode_btn.clone();
        let active_video_msis = Arc::clone(&active_video_msis);
        let local_preview_picture = local_preview_picture.clone();
        let local_preview_frame = local_preview_frame.clone();
        let participants_list = participants_list.clone();
        let chat_list = chat_list.clone();
        let mic_btn = mic_btn.clone();
        let speaker_btn = speaker_btn.clone();
        let cam_btn = cam_btn.clone();
        let share_btn = share_btn.clone();
        btn.connect_clicked(move |_| {
            let popout_to_close = {
                let mut m = media.borrow_mut();
                m.audio = None;
                m.srtp_audio = None;
                m.srtp_video_tx = None;
                m.srtp_video_rx = None;
                m.remote_tiles.clear();
                m.roster_participants.clear();
                m.pinned_ssrcs.clear();
                m.layout_mode = LayoutMode::Gallery;
                m.video_tx_port = None;
                m.video = None;
                m.screencast = None;
                m.screen_capture = None;
                m.app_sharing_started = false;
                m.rdp_active = false;
                m.audio_endpoint = None;
                m.unread_chat_count = 0;
                m.active_speaker_name = None;
                m.connected_since = None;
                m.prejoin_video = None;
                m.mic_monitor = None;
                m.screen_zoom = 1.0;
                m.rdp_resolution = None;
                m.ptt_active = false;
                m.typing_users.clear();
                m.last_typing_sent = None;
                m.last_media_detail = "Not connected".into();
                if let Some(h) = m.rdp_task.take() {
                    h.abort();
                }
                m.popout_window.take()
            };
            if let Some(w) = popout_to_close {
                w.set_child(None::<&gtk4::Widget>);
                w.destroy();
            }
            video_picture.set_paintable(None::<&gdk::Paintable>);
            gallery_mode_btn.set_active(true);
            rebuild_stage(
                &stage_container,
                &video_picture,
                &local_preview_frame,
                &media,
                &layout_btn,
            );
            local_preview_picture.set_paintable(None::<&gdk::Paintable>);
            local_preview_frame.set_visible(false);
            set_dock_btn_state(&mic_btn, "microphone-disabled-symbolic", "Muted", DockStyle::Danger);
            set_dock_btn_state(&speaker_btn, "audio-volume-high-symbolic", "Audio", DockStyle::Normal);
            set_dock_btn_state(&cam_btn, "camera-disabled-symbolic", "Camera", DockStyle::Danger);
            set_dock_btn_state(&share_btn, "screen-shared-symbolic", "Share", DockStyle::Normal);
            while let Some(child) = participants_list.first_child() {
                participants_list.remove(&child);
            }
            while let Some(child) = chat_list.first_child() {
                chat_list.remove(&child);
            }
            let client = Arc::clone(&client);
            let msis = Arc::clone(&active_video_msis);
            rt.spawn(async move {
                msis.lock().await.clear();
                let mut guard = client.lock().await;
                let _ = guard.leave().await;
            });
        });
    };
    wire_leave(&leave_btn);
    wire_leave(&lobby_cancel_btn);

    // Cleanly disconnect from the meeting if the window is closed or the process receives SIGTERM/SIGINT.
    {
        let client = Arc::clone(&client);
        let rt = Arc::clone(&rt);
        let media = Rc::clone(&media);
        window.connect_close_request(move |_| {
            let popout_to_close = {
                let mut m = media.borrow_mut();
                m.audio = None;
                m.srtp_audio = None;
                m.srtp_video_tx = None;
                m.srtp_video_rx = None;
                m.video = None;
                m.screencast = None;
                m.screen_capture = None;
                if let Some(h) = m.rdp_task.take() {
                    h.abort();
                }
                m.popout_window.take()
            };
            if let Some(w) = popout_to_close {
                w.set_child(None::<&gtk4::Widget>);
                w.destroy();
            }
            let c = Arc::clone(&client);
            let _ = rt.block_on(tokio::time::timeout(
                std::time::Duration::from_secs(2),
                async move {
                    let _ = c.lock().await.leave().await;
                },
            ));
            glib::Propagation::Proceed
        });
    }
    {
        let client = Arc::clone(&client);
        let tx = ui_tx.clone();
        rt.spawn(async move {
            let mut sigterm =
                tokio::signal::unix::signal(tokio::signal::unix::SignalKind::terminate()).ok();
            tokio::select! {
                _ = tokio::signal::ctrl_c() => {}
                _ = async {
                    if let Some(ref mut s) = sigterm {
                        let _ = s.recv().await;
                    } else {
                        std::future::pending::<()>().await;
                    }
                } => {}
            }
            info!("Signal received (SIGINT/SIGTERM) — leaving meeting cleanly...");
            let _ = tokio::time::timeout(
                std::time::Duration::from_secs(2),
                async {
                    let _ = client.lock().await.leave().await;
                },
            )
            .await;
            let _ = tx.send(UiMsg::Quit).await;
        });
    }

    window.present();

    if self_test {
        let probe_btn = probe_btn.clone();
        let join_btn = join_btn.clone();
        let test_video_btn = test_video_btn.clone();
        let mic_btn = mic_btn.clone();
        let chat_buffer_test = chat_buffer.clone();
        let chat_send_btn = chat_send_btn.clone();
        let leave_btn = leave_btn.clone();
        let stack = stack.clone();
        let status_badge = status_badge.clone();
        let join_status = join_status.clone();
        let chat_list = chat_list.clone();
        let video_picture = video_picture.clone();
        let app_handle = app.clone();

        glib::spawn_future_local(async move {
            info!("[self-test] Step 1: Probing meeting link...");
            probe_btn.emit_clicked();
            glib::timeout_future(std::time::Duration::from_millis(400)).await;
            info!("[self-test] Probe status: {}", join_status.text());

            info!("[self-test] Step 2: Joining meeting...");
            join_btn.emit_clicked();

            // Wait up to 4s to transition from Lobby -> Connected
            for _ in 0..40 {
                glib::timeout_future(std::time::Duration::from_millis(100)).await;
                if stack.visible_child_name().as_deref() == Some("meeting") {
                    break;
                }
            }
            info!(
                "[self-test] Active stack page: {:?}, badge: {}",
                stack.visible_child_name(),
                status_badge.text()
            );

            info!("[self-test] Step 3: Starting GStreamer gtk4paintablesink test video...");
            test_video_btn.emit_clicked();
            glib::timeout_future(std::time::Duration::from_millis(500)).await;
            info!(
                "[self-test] Video paintable attached: {}",
                video_picture.paintable().is_some()
            );

            info!("[self-test] Step 4: Toggling PipeWire microphone pipeline...");
            mic_btn.emit_clicked();
            glib::timeout_future(std::time::Duration::from_millis(300)).await;
            info!("[self-test] Mic button label: {}", mic_btn.label().unwrap_or_default());

            info!("[self-test] Step 5: Sending chat message...");
            chat_buffer_test.set_text("Hello from GTK4 self-test!");
            chat_send_btn.emit_clicked();
            glib::timeout_future(std::time::Duration::from_millis(600)).await;

            let mut chat_count = 0;
            let mut child = chat_list.first_child();
            while let Some(w) = child {
                chat_count += 1;
                child = w.next_sibling();
            }
            info!("[self-test] Chat rows rendered in GTK4 ListBox: {chat_count}");

            info!("[self-test] Step 6: Leaving meeting cleanly...");
            leave_btn.emit_clicked();
            glib::timeout_future(std::time::Duration::from_millis(400)).await;
            info!(
                "[self-test] Post-leave stack page: {:?}, badge: {}",
                stack.visible_child_name(),
                status_badge.text()
            );

            app_handle.quit();
        });
    }

    if let Some(dir) = snapshot_dir {
        let window_s = window.clone();
        let stack_s = stack.clone();
        let status_pill_s = status_pill.clone();
        let status_dot_s = status_dot.clone();
        let status_badge_s = status_badge.clone();
        let url_entry_s = url_entry.clone();
        let name_entry_s = name_entry.clone();
        let prejoin_pic_s = prejoin_picture.clone();
        let prejoin_ph_s = prejoin_placeholder.clone();
        let prejoin_cam_s = prejoin_cam_btn.clone();
        let participants_list_s = participants_list.clone();
        let chat_list_s = chat_list.clone();
        let typing_label_s = typing_label.clone();
        let stage_container_s = stage_container.clone();
        let video_picture_s = video_picture.clone();
        let local_preview_picture_s = local_preview_picture.clone();
        let local_preview_frame_s = local_preview_frame.clone();
        let local_preview_pill_s = local_preview_pill.clone();
        let layout_btn_s = layout_btn.clone();
        let gallery_btn_s = gallery_mode_btn.clone();
        let speaker_btn_s = speaker_mode_btn.clone();
        let top_strip_btn_s = top_strip_btn.clone();
        let side_by_side_btn_s = side_by_side_btn.clone();
        let focus_btn_s = focus_mode_btn.clone();
        let show_sidebar_s = show_sidebar_check.clone();
        let sidebar_s = sidebar.clone();
        let sidebar_title_s = sidebar_title.clone();
        let sidebar_stack_s = sidebar_stack.clone();
        let chat_dock_s = sidebar_dock_btn.clone();
        let people_dock_s = people_dock_btn.clone();
        let mic_btn_s = mic_btn.clone();
        let cam_btn_s = cam_btn.clone();
        let media_s = Rc::clone(&media);
        let app_handle = app.clone();

        glib::spawn_future_local(async move {
            let _ = std::fs::create_dir_all(&dir);
            let wait_frame = || glib::timeout_future(std::time::Duration::from_millis(360));

            let tex_anna = load_demo_portrait("anna.jpg", [36, 62, 92], [78, 168, 222]);
            let tex_lukas = load_demo_portrait("lukas.jpg", [48, 72, 58], [108, 204, 152]);
            let tex_marie = load_demo_portrait("marie.jpg", [78, 52, 86], [212, 134, 218]);
            let tex_self = load_demo_portrait("felix.jpg", [58, 60, 74], [244, 182, 92]);
            let tex_screen = make_demo_screen_texture(1280, 720);

            // 1. Join Screen ("Green Room" with active camera preview)
            url_entry_s.set_text("https://meet.contoso.example/alice.smith/ABCD1234");
            name_entry_s.set_text("Felix Wagner");
            prejoin_pic_s.set_paintable(Some(&tex_self));
            prejoin_ph_s.set_visible(false);
            set_dock_btn_state(
                &prejoin_cam_s,
                "camera-web-symbolic",
                "Camera On",
                DockStyle::Normal,
            );
            stack_s.set_visible_child_name("join");
            set_header_status(
                &status_pill_s,
                &status_dot_s,
                &status_badge_s,
                StatusKind::Off,
                "Ready",
                "Not connected to a meeting",
            );
            wait_frame().await;
            if let Err(e) = capture_window_snapshot(&window_s, &dir.join("01_join_screen.png")) {
                error!(error = %e, "Snapshot 01 failed");
            }

            // 2. Lobby Screen
            stack_s.set_visible_child_name("lobby");
            set_header_status(
                &status_pill_s,
                &status_dot_s,
                &status_badge_s,
                StatusKind::Waiting,
                "In Lobby",
                "Waiting for organizer admission",
            );
            wait_frame().await;
            if let Err(e) = capture_window_snapshot(&window_s, &dir.join("02_lobby_screen.png")) {
                error!(error = %e, "Snapshot 02 failed");
            }

            // Populate realistic active meeting data (3 video feeds, 2 audio-only attendees,
            // local camera PiP, participants list, chat messages, and a shared screen slide).
            stack_s.set_visible_child_name("meeting");
            set_header_status(
                &status_pill_s,
                &status_dot_s,
                &status_badge_s,
                StatusKind::Live,
                "14:28",
                "Connected (Live ICE/SRTP Gallery Video)",
            );
            set_dock_btn_state(
                &mic_btn_s,
                "audio-input-microphone-symbolic",
                "Mic",
                DockStyle::Normal,
            );
            set_dock_btn_state(
                &cam_btn_s,
                "camera-web-symbolic",
                "Camera",
                DockStyle::Normal,
            );

            let demo_participants = [
                ("p1", "Anna Weber", "Presenter"),
                ("p2", "Lukas Becker", "Attendee"),
                ("p3", "Marie Hoffmann", "Attendee"),
                ("p4", "Jonas Richter", "Attendee"),
                ("p5", "Clara Neumann", "Guest"),
            ];
            for (_, name, role) in &demo_participants {
                participants_list_s.append(&make_participant_row(name, role));
            }
            chat_list_s.append(&make_system_divider("Anna Weber joined", "09:01"));
            for (sender, text, time, is_self) in [
                (
                    "Anna Weber",
                    "Welcome everyone! Let's review the Q4 architecture roadmap.",
                    "09:02",
                    false,
                ),
                (
                    "Lukas Becker",
                    "Audio and video are crystal clear on Linux 👍",
                    "09:03",
                    false,
                ),
                (
                    "Felix Wagner",
                    "Sharing the architecture diagram shortly:\nhttps://docs.contoso.example/q4-roadmap",
                    "09:04",
                    true,
                ),
            ] {
                chat_list_s.append(&make_chat_bubble(sender, text, time, is_self));
            }
            chat_list_s.append(&make_system_divider("Anna Weber started sharing", "09:05"));
            typing_label_s.set_text("Marie Hoffmann is typing…");
            typing_label_s.set_visible(true);

            local_preview_picture_s.set_paintable(Some(&tex_self));
            local_preview_frame_s.set_visible(true);
            video_picture_s.set_paintable(Some(&tex_screen));

            {
                let mut m = media_s.borrow_mut();
                m.remote_tiles = vec![
                    RemoteTileData {
                        ssrc: 4828,
                        label: "Anna Weber".into(),
                        paintable: tex_anna.upcast(),
                    },
                    RemoteTileData {
                        ssrc: 4928,
                        label: "Lukas Becker".into(),
                        paintable: tex_lukas.upcast(),
                    },
                    RemoteTileData {
                        ssrc: 5028,
                        label: "Marie Hoffmann".into(),
                        paintable: tex_marie.upcast(),
                    },
                ];
                m.roster_participants = demo_participants
                    .iter()
                    .map(|(id, name, _)| ((*id).to_string(), (*name).to_string()))
                    .collect();
                m.rdp_active = false;
                m.active_speaker_name = Some("Anna Weber".into());
                m.layout_mode = LayoutMode::Gallery;
            }

            // 3. Meeting — Gallery View (3 video tiles + 2 audio-only avatar cards + self-view)
            gallery_btn_s.set_active(true);
            sync_drawer_ui(
                &sidebar_s,
                &sidebar_stack_s,
                &sidebar_title_s,
                &chat_dock_s,
                &people_dock_s,
                true,
                "chat",
                demo_participants.len(),
                0,
            );
            rebuild_stage(
                &stage_container_s,
                &video_picture_s,
                &local_preview_frame_s,
                &media_s,
                &layout_btn_s,
            );
            wait_frame().await;
            if let Err(e) = capture_window_snapshot(&window_s, &dir.join("03_meeting_gallery.png")) {
                error!(error = %e, "Snapshot 03 failed");
            }

            // 4. Meeting — Speaker View (Stage + bottom filmstrip)
            media_s.borrow_mut().layout_mode = LayoutMode::Speaker;
            speaker_btn_s.set_active(true);
            rebuild_stage(
                &stage_container_s,
                &video_picture_s,
                &local_preview_frame_s,
                &media_s,
                &layout_btn_s,
            );
            wait_frame().await;
            if let Err(e) = capture_window_snapshot(&window_s, &dir.join("04_meeting_speaker.png")) {
                error!(error = %e, "Snapshot 04 failed");
            }

            // 5. Meeting — Gallery at Top (Webcam Focus, local mic sending -> self PiP + Mic speaking)
            media_s.borrow_mut().layout_mode = LayoutMode::TopStrip;
            top_strip_btn_s.set_active(true);
            set_self_pip_speaking(&local_preview_frame_s, &local_preview_pill_s, true);
            set_dock_btn_state(
                &mic_btn_s,
                "audio-input-microphone-symbolic",
                "Mic",
                DockStyle::Speaking,
            );
            rebuild_stage(
                &stage_container_s,
                &video_picture_s,
                &local_preview_frame_s,
                &media_s,
                &layout_btn_s,
            );
            wait_frame().await;
            if let Err(e) = capture_window_snapshot(&window_s, &dir.join("05_meeting_top_strip.png")) {
                error!(error = %e, "Snapshot 05 failed");
            }
            set_self_pip_speaking(&local_preview_frame_s, &local_preview_pill_s, false);
            set_dock_btn_state(
                &mic_btn_s,
                "audio-input-microphone-symbolic",
                "Mic",
                DockStyle::Normal,
            );

            // 6. Meeting — Side-by-Side (Shared Screen + resizable vertical strip)
            {
                let mut m = media_s.borrow_mut();
                m.rdp_active = true;
                m.layout_mode = LayoutMode::SideBySide;
            }
            side_by_side_btn_s.set_active(true);
            rebuild_stage(
                &stage_container_s,
                &video_picture_s,
                &local_preview_frame_s,
                &media_s,
                &layout_btn_s,
            );
            wait_frame().await;
            if let Err(e) = capture_window_snapshot(&window_s, &dir.join("06_meeting_side_by_side.png")) {
                error!(error = %e, "Snapshot 06 failed");
            }

            // 7. Meeting — Focus View (Full Stage, Sidebar hidden)
            media_s.borrow_mut().layout_mode = LayoutMode::Focus;
            focus_btn_s.set_active(true);
            show_sidebar_s.set_active(false);
            rebuild_stage(
                &stage_container_s,
                &video_picture_s,
                &local_preview_frame_s,
                &media_s,
                &layout_btn_s,
            );
            wait_frame().await;
            if let Err(e) = capture_window_snapshot(&window_s, &dir.join("07_meeting_focus.png")) {
                error!(error = %e, "Snapshot 07 failed");
            }

            // 8. Meeting — People List Drawer (Gallery + People panel open via People button)
            {
                let mut m = media_s.borrow_mut();
                m.rdp_active = false;
                m.layout_mode = LayoutMode::Gallery;
            }
            gallery_btn_s.set_active(true);
            show_sidebar_s.set_active(true);
            sync_drawer_ui(
                &sidebar_s,
                &sidebar_stack_s,
                &sidebar_title_s,
                &chat_dock_s,
                &people_dock_s,
                true,
                "people",
                demo_participants.len(),
                0,
            );
            rebuild_stage(
                &stage_container_s,
                &video_picture_s,
                &local_preview_frame_s,
                &media_s,
                &layout_btn_s,
            );
            wait_frame().await;
            if let Err(e) = capture_window_snapshot(&window_s, &dir.join("08_meeting_people.png")) {
                error!(error = %e, "Snapshot 08 failed");
            }

            info!(dir = %dir.display(), "Captured all 8 UI snapshots");
            app_handle.quit();
        });
    }
}
