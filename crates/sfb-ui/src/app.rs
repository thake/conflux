use crate::config::UserSettings;
use gtk4::gdk;
use gtk4::gio;
use gtk4::glib;
use gtk4::prelude::*;
use gtk4::{
    Application, ApplicationWindow, Box as GtkBox, Button, CheckButton, ContentFit, CssProvider,
    DropDown, EmojiChooser, Entry, EventControllerKey, EventControllerMotion, GestureClick, Grid,
    HeaderBar, Image, Label, ListBox, MenuButton, Orientation, Overflow, Overlay, Paned, Picture,
    Popover, ProgressBar, ScrolledWindow, Separator, Spinner, Stack, StackTransitionType,
    StringList, TextView, Window, WrapMode,
};
use sfb_media::{
    build_ms_rtp_vsr_rtcp, play_notification_chime, play_test_chime, request_wayland_screencast,
    spawn_rdp_sharer, spawn_rdp_viewer, AudioPipeline, MicLevelMonitor, MultiStreamVideoReceiver,
    RdpFrame, RemoteVideoStream, ScreenCaptureSource, ScreenCastSession, SrtpAudioTransport,
    SrtpEndpointConfig, SrtpRtcpBridge, SrtpVideoSender, VideoPipeline, VideoSource,
    MS_RTP_VSR_SOURCE_ANY,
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

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum LayoutMode {
    Gallery,
    Speaker,
    TopStrip,
    SideBySide,
    Focus,
}

impl LayoutMode {
    fn label(self) -> &'static str {
        match self {
            LayoutMode::Gallery => "View: Gallery",
            LayoutMode::Speaker => "View: Speaker",
            LayoutMode::TopStrip => "View: Top Strip",
            LayoutMode::SideBySide => "View: Side-by-Side",
            LayoutMode::Focus => "View: Focus",
        }
    }

    fn as_key(self) -> &'static str {
        match self {
            LayoutMode::Gallery => "gallery",
            LayoutMode::Speaker => "speaker",
            LayoutMode::TopStrip => "top_strip",
            LayoutMode::SideBySide => "side_by_side",
            LayoutMode::Focus => "focus",
        }
    }

    fn from_key(key: &str) -> Self {
        match key {
            "speaker" => LayoutMode::Speaker,
            "top_strip" => LayoutMode::TopStrip,
            "side_by_side" => LayoutMode::SideBySide,
            "focus" => LayoutMode::Focus,
            _ => LayoutMode::Gallery,
        }
    }
}

#[derive(Clone)]
struct RemoteTileData {
    ssrc: u32,
    label: String,
    paintable: gdk::Paintable,
}

#[derive(Debug)]
enum UiMsg {
    ProbeResult(Result<String, String>),
    JoinError(String),
    Meeting(MeetingEvent),
    MediaStatus(String),
    SrtpAudioReady {
        local_rx_port: u16,
        remote_tx_port: u16,
        remote_key: [u8; 30],
    },
    SrtpVideoReady {
        local_rx_port: u16,
        remote_tx_port: u16,
        remote_key: [u8; 30],
        payload_type: u8,
    },
    ScreenCastReady(Result<ScreenCastSession, String>),
    GalleryStreamAdded(RemoteVideoStream),
    RdpScreenFrame(RdpFrame),
    RdpScreenStopped,
    Quit,
}

struct MediaState {
    audio: Option<AudioPipeline>,
    srtp_audio: Option<SrtpAudioTransport>,
    srtp_video_rx: Option<MultiStreamVideoReceiver>,
    remote_tiles: Vec<RemoteTileData>,
    roster_participants: Vec<(String, String)>,
    layout_mode: LayoutMode,
    pinned_ssrcs: Vec<u32>,
    hide_self_view: bool,
    hide_non_video: bool,
    screen_popped_out: bool,
    popout_window: Option<Window>,
    srtp_video_tx: Option<SrtpVideoSender>,
    video_tx_port: Option<u16>,
    video_payload_type: u32,
    sdp_version: u32,
    av_started: bool,
    app_sharing_started: bool,
    rdp_active: bool,
    rdp_task: Option<tokio::task::JoinHandle<()>>,
    local_audio_port: u16,
    local_srtp_key: SrtpKeyMaterial,
    local_video_srtp_key: SrtpKeyMaterial,
    video: Option<VideoPipeline>,
    screencast: Option<ScreenCastSession>,
    screen_capture: Option<ScreenCaptureSource>,
    selected_mic: Option<String>,
    selected_speaker: Option<String>,
    selected_camera: Option<String>,
    audio_endpoint: Option<(u16, u16, [u8; 30])>,
    prejoin_join_muted: bool,
    prejoin_cam_wanted: bool,
    unread_chat_count: usize,
    active_speaker_name: Option<String>,
    connected_since: Option<std::time::Instant>,
    prejoin_video: Option<VideoPipeline>,
    mic_monitor: Option<MicLevelMonitor>,
    screen_zoom: f64,
    rdp_resolution: Option<(u32, u32)>,
    ptt_active: bool,
    typing_users: HashMap<String, std::time::Instant>,
    last_typing_sent: Option<std::time::Instant>,
    last_media_detail: String,
    settings: UserSettings,
    persist_settings: bool,
}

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

fn capture_window_snapshot(
    window: &ApplicationWindow,
    path: &std::path::Path,
) -> Result<(), String> {
    let w = window.width().max(1180);
    let h = window.height().max(740);
    let paintable = gtk4::WidgetPaintable::new(Some(window));
    let mut node = None;
    for _ in 0..3 {
        let snapshot = gtk4::Snapshot::new();
        paintable.snapshot(&snapshot, w as f64, h as f64);
        if let Some(n) = snapshot.to_node() {
            node = Some(n);
            break;
        }
    }
    let node = node.ok_or_else(|| "WidgetPaintable produced empty RenderNode".to_string())?;
    let renderer = window
        .renderer()
        .ok_or_else(|| "ApplicationWindow has no active GSK renderer".to_string())?;
    let bounds = gtk4::graphene::Rect::new(0.0, 0.0, w as f32, h as f32);
    let texture = renderer.render_texture(&node, Some(&bounds));
    texture
        .save_to_png(path)
        .map_err(|e| format!("save_to_png failed: {e}"))?;
    Ok(())
}

/// Loads an AI-generated demo portrait from `crates/sfb-ui/assets/demo/<filename>`
/// for deterministic UI snapshots, falling back to a synthetic silhouette if missing.
fn load_demo_portrait(filename: &str, fallback_bg: [u8; 3], fallback_accent: [u8; 3]) -> gdk::Texture {
    let manifest_path = std::path::PathBuf::from(env!("CARGO_MANIFEST_DIR"))
        .join("assets/demo")
        .join(filename);
    if let Ok(tex) = gdk::Texture::from_filename(&manifest_path) {
        return tex;
    }
    make_demo_video_texture(640, 360, fallback_bg, fallback_accent).upcast()
}

/// Generates a synthetic webcam-like portrait silhouette texture for deterministic UI snapshots.
fn make_demo_video_texture(width: u32, height: u32, bg: [u8; 3], accent: [u8; 3]) -> gdk::MemoryTexture {
    let mut rgba = vec![0u8; (width * height * 4) as usize];
    let cx = width as f32 * 0.5;
    let head_cy = height as f32 * 0.38;
    let head_r = height as f32 * 0.16;
    let body_cy = height as f32 * 0.92;
    let body_rx = width as f32 * 0.24;
    let body_ry = height as f32 * 0.36;

    for y in 0..height {
        let fy = y as f32 / height as f32;
        for x in 0..width {
            let dx = x as f32 - cx;
            let dy_h = y as f32 - head_cy;
            let in_head = (dx * dx + dy_h * dy_h) <= (head_r * head_r);
            let dy_b = y as f32 - body_cy;
            let in_body = (dx * dx) / (body_rx * body_rx) + (dy_b * dy_b) / (body_ry * body_ry) <= 1.0;

            let idx = ((y * width + x) * 4) as usize;
            if in_head || in_body {
                rgba[idx] = accent[0];
                rgba[idx + 1] = accent[1];
                rgba[idx + 2] = accent[2];
                rgba[idx + 3] = 255;
            } else {
                // Subtle vertical gradient background
                let shade = 0.78 + 0.35 * (1.0 - fy);
                rgba[idx] = ((bg[0] as f32 * shade).min(255.0)) as u8;
                rgba[idx + 1] = ((bg[1] as f32 * shade).min(255.0)) as u8;
                rgba[idx + 2] = ((bg[2] as f32 * shade).min(255.0)) as u8;
                rgba[idx + 3] = 255;
            }
        }
    }
    let bytes = glib::Bytes::from_owned(rgba);
    gdk::MemoryTexture::new(
        width as i32,
        height as i32,
        gdk::MemoryFormat::R8g8b8a8,
        &bytes,
        (width * 4) as usize,
    )
}

/// Generates a synthetic presentation slide texture for Side-by-Side & Focus snapshots.
fn make_demo_screen_texture(width: u32, height: u32) -> gdk::MemoryTexture {
    let mut rgba = vec![0u8; (width * height * 4) as usize];
    for y in 0..height {
        for x in 0..width {
            let idx = ((y * width + x) * 4) as usize;
            let color = if y < 88 {
                [28u8, 45, 74] // slide header bar
            } else if x > 80 && x < 540 && y > 150 && y < 600 {
                // left card
                if y < 210 { [52, 118, 198] } else { [242, 245, 250] }
            } else if x > 600 && x < 1200 && y > 150 && y < 600 {
                // right chart area with bars
                if (x > 660 && x < 740 && y > 360 && y < 560)
                    || (x > 790 && x < 870 && y > 280 && y < 560)
                    || (x > 920 && x < 1000 && y > 220 && y < 560)
                    || (x > 1050 && x < 1130 && y > 190 && y < 560)
                {
                    [58, 166, 134]
                } else {
                    [246, 248, 252]
                }
            } else {
                [228, 234, 242] // slide canvas
            };
            rgba[idx] = color[0];
            rgba[idx + 1] = color[1];
            rgba[idx + 2] = color[2];
            rgba[idx + 3] = 255;
        }
    }
    let bytes = glib::Bytes::from_owned(rgba);
    gdk::MemoryTexture::new(
        width as i32,
        height as i32,
        gdk::MemoryFormat::R8g8b8a8,
        &bytes,
        (width * 4) as usize,
    )
}

#[derive(Clone, Copy, PartialEq, Eq)]
enum DockStyle {
    Normal,
    Speaking,
    Danger,
    Active,
    Unread,
    Leave,
}

#[derive(Clone, Copy, PartialEq, Eq)]
enum StatusKind {
    Off,
    Waiting,
    Live,
}

fn load_app_css() {
    let provider = CssProvider::new();
    provider.load_from_string(
        r#"
        .meeting-stage {
            background-color: #18181b;
            border-radius: 12px;
        }
        .video-tile {
            background-color: #24262b;
            border-radius: 12px;
            border: 1px solid rgba(255, 255, 255, 0.08);
        }
        .video-tile-pinned {
            border: 2px solid #3b82f6;
        }
        .video-tile-speaking {
            border: 2px solid #22c55e;
            box-shadow: 0 0 0 1px rgba(34, 197, 94, 0.40);
        }
        .name-pill {
            background-color: rgba(15, 17, 21, 0.74);
            color: #f4f4f5;
            border-radius: 6px;
            padding: 3px 9px;
            font-size: 12px;
            font-weight: 600;
        }
        .pin-badge {
            background-color: rgba(15, 17, 21, 0.74);
            color: #e4e4e7;
            border-radius: 999px;
            padding: 3px 9px;
            font-size: 11px;
            font-weight: 600;
        }
        .pin-badge-active {
            background-color: rgba(37, 99, 235, 0.92);
            color: #ffffff;
        }
        .zoom-pill {
            background-color: rgba(15, 17, 21, 0.72);
            border-radius: 999px;
            padding: 2px 6px;
            border: 1px solid rgba(255, 255, 255, 0.14);
        }
        .zoom-btn {
            background-image: none;
            background-color: transparent;
            color: #f4f4f5;
            border: none;
            border-radius: 999px;
            min-width: 24px;
            min-height: 24px;
            padding: 0 6px;
            font-size: 12px;
            font-weight: 600;
            box-shadow: none;
        }
        .zoom-btn:hover {
            background-color: rgba(255, 255, 255, 0.16);
        }
        .avatar-circle {
            border-radius: 999px;
            min-width: 64px;
            min-height: 64px;
            color: #ffffff;
            font-size: 22px;
            font-weight: 700;
        }
        .avatar-mini {
            border-radius: 999px;
            min-width: 30px;
            min-height: 30px;
            color: #ffffff;
            font-size: 11px;
            font-weight: 700;
        }
        .audio-chip {
            background-color: #24262b;
            border-radius: 999px;
            padding: 5px 12px 5px 6px;
            border: 1px solid rgba(255, 255, 255, 0.10);
        }
        .audio-chip-speaking {
            border: 2px solid #22c55e;
            box-shadow: 0 0 0 1px rgba(34, 197, 94, 0.40);
        }
        .audio-chip-name {
            color: #f4f4f5;
            font-size: 12px;
            font-weight: 600;
        }
        .avatar-c0 { background-color: #4f46e5; }
        .avatar-c1 { background-color: #059669; }
        .avatar-c2 { background-color: #d97706; }
        .avatar-c3 { background-color: #db2777; }
        .avatar-c4 { background-color: #0891b2; }
        .avatar-c5 { background-color: #7c3aed; }
        .stage-placeholder {
            color: #a1a1aa;
            font-size: 14px;
        }
        .self-pip {
            background-color: #111215;
            border-radius: 10px;
            border: 1px solid rgba(255, 255, 255, 0.22);
            box-shadow: 0 6px 20px rgba(0, 0, 0, 0.50);
        }
        .self-pip-speaking {
            border: 2px solid #22c55e;
            box-shadow: 0 0 0 1px rgba(34, 197, 94, 0.45), 0 6px 20px rgba(0, 0, 0, 0.50);
        }
        .pip-close-btn {
            background-image: none;
            background-color: rgba(15, 17, 21, 0.78);
            color: #f4f4f5;
            border-radius: 999px;
            min-width: 24px;
            min-height: 24px;
            padding: 0;
            border: 1px solid rgba(255, 255, 255, 0.16);
        }
        .pip-close-btn:hover {
            background-color: rgba(220, 38, 38, 0.88);
        }
        .control-dock {
            background-color: transparent;
            border: none;
            box-shadow: none;
            padding: 4px 6px;
        }
        .control-dock separator {
            background-color: rgba(255, 255, 255, 0.18);
            margin: 6px 2px;
        }
        .dock-btn {
            background-image: none;
            background-color: rgba(24, 26, 32, 0.66);
            color: #f4f4f5;
            border-radius: 999px;
            min-height: 36px;
            padding: 0 12px;
            border: 1px solid rgba(255, 255, 255, 0.16);
            font-size: 13px;
            font-weight: 500;
            box-shadow: 0 4px 14px rgba(0, 0, 0, 0.35);
        }
        .dock-btn:hover {
            background-color: rgba(48, 52, 64, 0.86);
        }
        .dock-btn:focus {
            outline: none;
        }
        .dock-btn:focus-visible {
            outline: 2px solid rgba(255, 255, 255, 0.45);
            outline-offset: 2px;
        }
        .dock-btn-danger {
            background-color: rgba(220, 38, 38, 0.84);
            border-color: rgba(255, 255, 255, 0.18);
            color: #ffffff;
        }
        .dock-btn-speaking {
            background-color: rgba(22, 163, 74, 0.80);
            border-color: #4ade80;
            color: #ffffff;
            box-shadow: 0 0 14px rgba(34, 197, 94, 0.55);
        }
        .dock-btn-speaking:hover {
            background-color: rgba(22, 163, 74, 0.92);
        }
        .dock-btn-danger:hover {
            background-color: rgba(239, 68, 68, 0.94);
        }
        .dock-btn-active {
            background-color: rgba(37, 99, 235, 0.84);
            border-color: rgba(255, 255, 255, 0.20);
            color: #ffffff;
        }
        .dock-btn-active:hover {
            background-color: rgba(59, 130, 246, 0.94);
        }
        .dock-btn-unread {
            background-color: rgba(217, 119, 6, 0.88);
            border-color: rgba(255, 255, 255, 0.20);
            color: #ffffff;
            font-weight: 600;
        }
        .dock-btn-unread:hover {
            background-color: rgba(245, 158, 11, 0.96);
        }
        .dock-leave {
            background-color: rgba(220, 38, 38, 0.88);
            border-color: rgba(255, 255, 255, 0.18);
            color: #ffffff;
            font-weight: 600;
            padding: 0 16px;
        }
        .dock-leave:hover {
            background-color: rgba(185, 28, 28, 0.96);
        }
        .status-pill {
            padding: 3px 10px;
            border-radius: 999px;
            background-color: rgba(128, 128, 128, 0.14);
        }
        .status-dot {
            min-width: 8px;
            min-height: 8px;
            border-radius: 999px;
        }
        .status-dot-live { background-color: #22c55e; }
        .status-dot-wait { background-color: #f59e0b; }
        .status-dot-off  { background-color: #9ca3af; }
        .status-label {
            font-size: 12px;
            font-weight: 600;
        }
        .preview-card {
            background-color: #18181b;
            border-radius: 14px;
            border: 1px solid rgba(255, 255, 255, 0.10);
        }
        .preview-hint {
            color: #a1a1aa;
            font-size: 13px;
        }
        .join-card {
            padding: 24px;
            border-radius: 14px;
            background-color: rgba(128, 128, 128, 0.06);
            border: 1px solid rgba(128, 128, 128, 0.18);
        }
        .chat-bubble-remote {
            background-color: rgba(128, 128, 128, 0.12);
            border-radius: 10px;
            padding: 8px 10px;
            margin: 3px 4px;
        }
        .chat-bubble-self {
            background-color: rgba(37, 99, 235, 0.15);
            border-radius: 10px;
            padding: 8px 10px;
            margin: 3px 4px;
        }
        .chat-sender {
            font-weight: 700;
            font-size: 12px;
        }
        .chat-time {
            font-size: 11px;
            opacity: 0.65;
        }
        .chat-input-box {
            border-radius: 8px;
            border: 1px solid rgba(128, 128, 128, 0.35);
            background-color: @theme_base_color;
        }
        .chat-placeholder {
            font-size: 12px;
        }
        .typing-indicator {
            font-size: 11px;
            font-style: italic;
        }
        .system-divider-lbl {
            font-size: 11px;
            opacity: 0.68;
            padding: 2px 8px;
        }
        label link {
            color: #2563eb;
            text-decoration: underline;
        }
        label link:hover {
            color: #1d4ed8;
        }
        .participant-row {
            padding: 6px 8px;
        }
        "#,
    );
    if let Some(display) = gdk::Display::default() {
        gtk4::style_context_add_provider_for_display(
            &display,
            &provider,
            gtk4::STYLE_PROVIDER_PRIORITY_APPLICATION,
        );
    }
}

fn make_dock_button(icon_name: &str, label: &str, tooltip: &str, style: DockStyle) -> Button {
    let btn = Button::builder()
        .tooltip_text(tooltip)
        .focus_on_click(false)
        .build();
    set_dock_btn_state(&btn, icon_name, label, style);
    btn
}

fn set_self_pip_speaking(pip: &Overlay, pill: &Label, speaking: bool) {
    pill.set_text(if speaking { "● You" } else { "You" });
    pip.set_css_classes(if speaking {
        &["self-pip", "self-pip-speaking"][..]
    } else {
        &["self-pip"][..]
    });
}

fn set_dock_btn_state(btn: &Button, icon_name: &str, label: &str, style: DockStyle) {
    let content = GtkBox::builder()
        .orientation(Orientation::Horizontal)
        .spacing(6)
        .halign(gtk4::Align::Center)
        .valign(gtk4::Align::Center)
        .build();
    let img = Image::from_icon_name(icon_name);
    let lbl = Label::new(Some(label));
    content.append(&img);
    content.append(&lbl);
    btn.set_child(Some(&content));
    btn.set_css_classes(match style {
        DockStyle::Normal => &["dock-btn"],
        DockStyle::Speaking => &["dock-btn", "dock-btn-speaking"],
        DockStyle::Danger => &["dock-btn", "dock-btn-danger"],
        DockStyle::Active => &["dock-btn", "dock-btn-active"],
        DockStyle::Unread => &["dock-btn", "dock-btn-unread"],
        DockStyle::Leave => &["dock-btn", "dock-leave"],
    });
}

#[allow(clippy::too_many_arguments)]
fn sync_drawer_ui(
    sidebar: &GtkBox,
    sidebar_stack: &Stack,
    sidebar_title: &Label,
    chat_dock_btn: &Button,
    people_dock_btn: &Button,
    open: bool,
    tab: &str,
    participant_count: usize,
    unread: usize,
) {
    sidebar.set_visible(open);
    sidebar_stack.set_visible_child_name(tab);
    if tab == "people" {
        if participant_count > 0 {
            sidebar_title.set_text(&format!("People ({participant_count})"));
        } else {
            sidebar_title.set_text("People");
        }
    } else {
        sidebar_title.set_text("Meeting Chat");
    }

    let people_label = if participant_count > 0 {
        format!("People ({participant_count})")
    } else {
        "People".to_string()
    };
    set_dock_btn_state(
        people_dock_btn,
        "system-users-symbolic",
        &people_label,
        if open && tab == "people" {
            DockStyle::Active
        } else {
            DockStyle::Normal
        },
    );

    if unread > 0 {
        set_dock_btn_state(
            chat_dock_btn,
            "chat-message-new-symbolic",
            &format!("Chat ({unread})"),
            DockStyle::Unread,
        );
    } else {
        set_dock_btn_state(
            chat_dock_btn,
            "chat-message-new-symbolic",
            "Chat",
            if open && tab == "chat" {
                DockStyle::Active
            } else {
                DockStyle::Normal
            },
        );
    }
}

/// Hot-switches the active SRTP audio pipeline to the newly chosen PipeWire mic/speaker
/// without dropping the call or losing mute state.
fn hot_switch_audio_devices(m: &mut MediaState) {
    let Some((local_rx_port, remote_tx_port, remote_key)) = m.audio_endpoint else {
        return;
    };
    let Some(old) = m.srtp_audio.take() else {
        return;
    };
    let mic_muted = old.is_muted();
    let spk_muted = old.is_speaker_muted();
    drop(old);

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
            transport.set_muted(mic_muted);
            transport.set_speaker_muted(spk_muted);
            if let Err(e) = transport.start() {
                error!(error = %e, "Failed to restart SRTP audio on new device");
            } else {
                info!(
                    mic = ?m.selected_mic,
                    speaker = ?m.selected_speaker,
                    "Hot-switched SRTP audio device mid-call"
                );
                m.srtp_audio = Some(transport);
            }
        }
        Err(e) => error!(error = %e, "Failed to re-init SRTP audio on new device"),
    }
}

/// Hot-switches the active live webcam sender to the newly chosen V4L2/PipeWire camera mid-call.
fn hot_switch_camera_device(
    m: &mut MediaState,
    local_preview_picture: &Picture,
    local_preview_frame: &Overlay,
) {
    let Some(v_tx_port) = m.video_tx_port else {
        return;
    };
    if m.srtp_video_tx.is_none() {
        return;
    }
    m.srtp_video_tx = None;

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
                local_preview_frame.set_visible(!m.hide_self_view);
            }
            if let Err(e) = tx.start() {
                error!(error = %e, "Failed to restart SRTP webcam on new camera");
                local_preview_picture.set_paintable(None::<&gdk::Paintable>);
                local_preview_frame.set_visible(false);
            } else {
                info!(camera = ?m.selected_camera, "Hot-switched live webcam mid-call");
                m.srtp_video_tx = Some(tx);
            }
        }
        Err(e) => error!(error = %e, "Failed to open newly selected camera"),
    }
}

fn set_header_status(
    pill: &GtkBox,
    dot: &GtkBox,
    label: &Label,
    kind: StatusKind,
    text: &str,
    tooltip: &str,
) {
    label.set_text(text);
    pill.set_tooltip_text(Some(tooltip));
    dot.set_css_classes(match kind {
        StatusKind::Live => &["status-dot", "status-dot-live"],
        StatusKind::Waiting => &["status-dot", "status-dot-wait"],
        StatusKind::Off => &["status-dot", "status-dot-off"],
    });
}

fn avatar_color_class(name: &str) -> &'static str {
    let hash: usize = name
        .bytes()
        .fold(0usize, |acc, b| acc.wrapping_mul(31).wrapping_add(b as usize));
    match hash % 6 {
        0 => "avatar-c0",
        1 => "avatar-c1",
        2 => "avatar-c2",
        3 => "avatar-c3",
        4 => "avatar-c4",
        _ => "avatar-c5",
    }
}

fn make_participant_row(name: &str, role: &str) -> GtkBox {
    let row = GtkBox::builder()
        .orientation(Orientation::Horizontal)
        .spacing(10)
        .css_classes(["participant-row"])
        .build();
    let avatar = Label::builder()
        .label(&initials_for(name))
        .halign(gtk4::Align::Center)
        .valign(gtk4::Align::Center)
        .css_classes(["avatar-mini", avatar_color_class(name)])
        .build();
    let info_col = GtkBox::builder()
        .orientation(Orientation::Vertical)
        .spacing(1)
        .valign(gtk4::Align::Center)
        .hexpand(true)
        .build();
    let name_lbl = Label::builder()
        .label(name)
        .xalign(0.0)
        .css_classes(["chat-sender"])
        .build();
    let role_lbl = Label::builder()
        .label(role)
        .xalign(0.0)
        .css_classes(["dim-label", "chat-time"])
        .build();
    info_col.append(&name_lbl);
    info_col.append(&role_lbl);
    row.append(&avatar);
    row.append(&info_col);
    row
}

/// Converts plain chat text into safe Pango markup with auto-detected clickable
/// URLs and email addresses using the `linkify` crate.
fn linkify_pango_markup(text: &str) -> String {
    let mut finder = linkify::LinkFinder::new();
    finder.kinds(&[linkify::LinkKind::Url, linkify::LinkKind::Email]);
    let mut out = String::with_capacity(text.len() + 32);
    for span in finder.spans(text) {
        let raw = span.as_str();
        let escaped = glib::markup_escape_text(raw);
        match span.kind() {
            Some(linkify::LinkKind::Url) => {
                out.push_str(&format!("<a href=\"{escaped}\">{escaped}</a>"));
            }
            Some(linkify::LinkKind::Email) => {
                out.push_str(&format!("<a href=\"mailto:{escaped}\">{escaped}</a>"));
            }
            None => out.push_str(&escaped),
            _ => out.push_str(&escaped),
        }
    }
    out
}

fn update_typing_label(lbl: &Label, typing_users: &HashMap<String, std::time::Instant>) {
    if typing_users.is_empty() {
        lbl.set_visible(false);
        lbl.set_text("");
        return;
    }
    let mut names: Vec<&str> = typing_users.keys().map(String::as_str).collect();
    names.sort_unstable();
    let text = match names.len() {
        1 => format!("{} is typing…", names[0]),
        2 => format!("{} and {} are typing…", names[0], names[1]),
        _ => format!("{}, {} and others are typing…", names[0], names[1]),
    };
    lbl.set_text(&text);
    lbl.set_visible(true);
}

fn make_system_divider(text: &str, time_str: &str) -> GtkBox {
    let row = GtkBox::builder()
        .orientation(Orientation::Horizontal)
        .spacing(6)
        .margin_top(4)
        .margin_bottom(4)
        .margin_start(6)
        .margin_end(6)
        .valign(gtk4::Align::Center)
        .build();
    let left = Separator::builder()
        .orientation(Orientation::Horizontal)
        .hexpand(true)
        .valign(gtk4::Align::Center)
        .build();
    let lbl = Label::builder()
        .label(&format!("{text} · {time_str}"))
        .css_classes(["dim-label", "system-divider-lbl"])
        .build();
    let right = Separator::builder()
        .orientation(Orientation::Horizontal)
        .hexpand(true)
        .valign(gtk4::Align::Center)
        .build();
    row.append(&left);
    row.append(&lbl);
    row.append(&right);
    row
}

fn make_chat_bubble(sender: &str, text: &str, time_str: &str, is_self: bool) -> GtkBox {
    let bubble = GtkBox::builder()
        .orientation(Orientation::Vertical)
        .spacing(3)
        .css_classes([if is_self {
            "chat-bubble-self"
        } else {
            "chat-bubble-remote"
        }])
        .build();
    let hdr = GtkBox::builder()
        .orientation(Orientation::Horizontal)
        .spacing(6)
        .build();
    let sender_lbl = Label::builder()
        .label(if is_self { "You" } else { sender })
        .xalign(0.0)
        .hexpand(true)
        .css_classes(["chat-sender"])
        .build();
    let time_lbl = Label::builder()
        .label(time_str)
        .css_classes(["chat-time"])
        .build();
    hdr.append(&sender_lbl);
    hdr.append(&time_lbl);
    let body = Label::builder()
        .label(&linkify_pango_markup(text))
        .use_markup(true)
        .selectable(true)
        .wrap(true)
        .wrap_mode(gtk4::pango::WrapMode::WordChar)
        .xalign(0.0)
        .build();
    bubble.append(&hdr);
    bubble.append(&body);
    bubble
}

fn detach_picture(screen_picture: &Picture) {
    if let Some(parent) = screen_picture.parent() {
        if let Ok(ov) = parent.clone().downcast::<Overlay>() {
            ov.set_child(None::<&gtk4::Widget>);
        } else if let Ok(win) = parent.clone().downcast::<Window>() {
            win.set_child(None::<&gtk4::Widget>);
        } else if let Ok(sw) = parent.clone().downcast::<ScrolledWindow>() {
            sw.set_child(None::<&gtk4::Widget>);
        } else if let Ok(bx) = parent.clone().downcast::<GtkBox>() {
            bx.remove(screen_picture);
        }
    }
}

/// Opens or closes the secondary Dual-Monitor pop-out window for the shared screen,
/// then rebuilds the main stage so video tiles reclaim the full stage when popped out.
fn sync_popout_window(
    stage_container: &GtkBox,
    screen_picture: &Picture,
    local_preview_frame: &Overlay,
    media: &Rc<RefCell<MediaState>>,
    layout_btn: &MenuButton,
    popout_check: &CheckButton,
) {
    let (should_popout, existing_win) = {
        let mut m = media.borrow_mut();
        let want = m.screen_popped_out && m.rdp_active;
        let existing = if !want { m.popout_window.take() } else { None };
        (want, existing)
    };

    if let Some(w) = existing_win {
        w.set_child(None::<&gtk4::Widget>);
        w.destroy();
    }

    if should_popout {
        let needs_window = media.borrow().popout_window.is_none();
        if needs_window {
            detach_picture(screen_picture);
            let pop = Window::builder()
                .title("Shared Screen — Skype for Business")
                .default_width(1024)
                .default_height(640)
                .child(screen_picture)
                .build();
            let media_c = Rc::clone(media);
            let stage_c = stage_container.clone();
            let screen_p = screen_picture.clone();
            let pip_c = local_preview_frame.clone();
            let layout_b = layout_btn.clone();
            let check_c = popout_check.clone();
            pop.connect_close_request(move |w| {
                w.set_child(None::<&gtk4::Widget>);
                {
                    let mut m = media_c.borrow_mut();
                    m.popout_window = None;
                    m.screen_popped_out = false;
                }
                check_c.set_active(false);
                rebuild_stage(&stage_c, &screen_p, &pip_c, &media_c, &layout_b);
                glib::Propagation::Proceed
            });
            pop.present();
            media.borrow_mut().popout_window = Some(pop);
        }
    }

    rebuild_stage(
        stage_container,
        screen_picture,
        local_preview_frame,
        media,
        layout_btn,
    );
}

fn initials_for(name: &str) -> String {
    let mut chars = String::new();
    for part in name.split_whitespace().take(2) {
        if let Some(c) = part.chars().next() {
            chars.push(c.to_ascii_uppercase());
        }
    }
    if chars.is_empty() {
        "?".to_string()
    } else {
        chars
    }
}

/// Compact pill chip for audio-only (camera-off) participants so they stay visible
/// without stealing space from active video feeds.
fn make_compact_audio_chip(name: &str, is_speaking: bool) -> GtkBox {
    let chip = GtkBox::builder()
        .orientation(Orientation::Horizontal)
        .spacing(8)
        .valign(gtk4::Align::Center)
        .css_classes(if is_speaking {
            &["audio-chip", "audio-chip-speaking"][..]
        } else {
            &["audio-chip"][..]
        })
        .build();
    let avatar = Label::builder()
        .label(&initials_for(name))
        .halign(gtk4::Align::Center)
        .valign(gtk4::Align::Center)
        .css_classes(["avatar-mini", avatar_color_class(name)])
        .build();
    let lbl_text = if is_speaking {
        format!("● {name}")
    } else {
        name.to_string()
    };
    let lbl = Label::builder()
        .label(&lbl_text)
        .css_classes(["audio-chip-name"])
        .build();
    chip.append(&avatar);
    chip.append(&lbl);
    chip
}

fn make_avatar_tile(name: &str, is_speaking: bool) -> Overlay {
    let center = GtkBox::builder()
        .orientation(Orientation::Vertical)
        .spacing(8)
        .halign(gtk4::Align::Center)
        .valign(gtk4::Align::Center)
        .hexpand(true)
        .vexpand(true)
        .build();
    let badge = Label::builder()
        .label(&initials_for(name))
        .halign(gtk4::Align::Center)
        .valign(gtk4::Align::Center)
        .css_classes(["avatar-circle", avatar_color_class(name)])
        .build();
    center.append(&badge);

    let pill_text = if is_speaking {
        format!("● {name}")
    } else {
        name.to_string()
    };
    let pill = Label::builder()
        .label(&pill_text)
        .halign(gtk4::Align::Start)
        .valign(gtk4::Align::End)
        .margin_start(10)
        .margin_bottom(10)
        .css_classes(["name-pill"])
        .build();

    let card = Overlay::builder()
        .hexpand(true)
        .vexpand(true)
        .overflow(Overflow::Hidden)
        .css_classes(if is_speaking {
            &["video-tile", "video-tile-speaking"][..]
        } else {
            &["video-tile"][..]
        })
        .build();
    card.set_child(Some(&center));
    card.add_overlay(&pill);
    card
}

fn make_screen_card(
    screen_picture: &Picture,
    label: &str,
    stage_container: &GtkBox,
    local_preview_frame: &Overlay,
    media: &Rc<RefCell<MediaState>>,
    layout_btn: &MenuButton,
) -> Overlay {
    let zoom = media.borrow().screen_zoom;
    let pill = Label::builder()
        .label(label)
        .halign(gtk4::Align::Start)
        .valign(gtk4::Align::End)
        .margin_start(10)
        .margin_bottom(10)
        .css_classes(["name-pill"])
        .build();

    let zoom_bar = GtkBox::builder()
        .orientation(Orientation::Horizontal)
        .spacing(2)
        .halign(gtk4::Align::Start)
        .valign(gtk4::Align::Start)
        .margin_start(10)
        .margin_top(10)
        .css_classes(["zoom-pill"])
        .build();
    let zoom_out_btn = Button::builder()
        .label("−")
        .tooltip_text("Zoom out")
        .focus_on_click(false)
        .css_classes(["zoom-btn"])
        .build();
    let zoom_lbl_text = if (zoom - 1.0).abs() < 0.05 {
        "Fit".to_string()
    } else {
        format!("{}%", (zoom * 100.0).round() as i32)
    };
    let zoom_reset_btn = Button::builder()
        .label(&zoom_lbl_text)
        .tooltip_text("Reset zoom to Fit")
        .focus_on_click(false)
        .css_classes(["zoom-btn"])
        .build();
    let zoom_in_btn = Button::builder()
        .label("+")
        .tooltip_text("Zoom in")
        .focus_on_click(false)
        .css_classes(["zoom-btn"])
        .build();
    zoom_bar.append(&zoom_out_btn);
    zoom_bar.append(&zoom_reset_btn);
    zoom_bar.append(&zoom_in_btn);

    let wire_zoom = |btn: &Button, delta: Option<f64>| {
        let media = Rc::clone(media);
        let stage_c = stage_container.clone();
        let screen_p = screen_picture.clone();
        let pip_c = local_preview_frame.clone();
        let layout_b = layout_btn.clone();
        btn.connect_clicked(move |_| {
            {
                let mut m = media.borrow_mut();
                m.screen_zoom = match delta {
                    Some(d) => (m.screen_zoom + d).clamp(1.0, 3.0),
                    None => 1.0,
                };
            }
            rebuild_stage(&stage_c, &screen_p, &pip_c, &media, &layout_b);
        });
    };
    wire_zoom(&zoom_out_btn, Some(-0.5));
    wire_zoom(&zoom_reset_btn, None);
    wire_zoom(&zoom_in_btn, Some(0.5));

    let card = Overlay::builder()
        .hexpand(true)
        .vexpand(true)
        .overflow(Overflow::Hidden)
        .css_classes(["video-tile"])
        .build();
    if zoom > 1.05 {
        let (base_w, base_h) = media.borrow().rdp_resolution.unwrap_or((1280, 720));
        screen_picture.set_width_request(((base_w as f64) * zoom * 0.85) as i32);
        screen_picture.set_height_request(((base_h as f64) * zoom * 0.85) as i32);
        let scroller = ScrolledWindow::builder()
            .hexpand(true)
            .vexpand(true)
            .child(screen_picture)
            .build();
        card.set_child(Some(&scroller));
    } else {
        screen_picture.set_width_request(-1);
        screen_picture.set_height_request(-1);
        card.set_child(Some(screen_picture));
    }
    card.add_overlay(&pill);
    card.add_overlay(&zoom_bar);
    card
}

fn position_self_pip(pip: &Overlay, mode: LayoutMode, has_strip: bool) {
    match mode {
        LayoutMode::Speaker if has_strip => {
            pip.set_halign(gtk4::Align::End);
            pip.set_valign(gtk4::Align::End);
            pip.set_margin_start(0);
            pip.set_margin_end(16);
            pip.set_margin_bottom(152);
        }
        LayoutMode::SideBySide if has_strip => {
            // Place PiP at bottom-left above the floating dock so it never obscures the dock or right strip
            pip.set_halign(gtk4::Align::Start);
            pip.set_valign(gtk4::Align::End);
            pip.set_margin_start(16);
            pip.set_margin_end(0);
            pip.set_margin_bottom(72);
        }
        _ => {
            // Sit cleanly above the bottom-center floating dock
            pip.set_halign(gtk4::Align::End);
            pip.set_valign(gtk4::Align::End);
            pip.set_margin_start(0);
            pip.set_margin_end(16);
            pip.set_margin_bottom(72);
        }
    }
}

/// Rebuilds the meeting stage container for the active [`LayoutMode`]
/// (`Gallery`, `Speaker`, `TopStrip`, `SideBySide`, or `Focus`), supporting
/// balanced multi-column Grid layout, multi-pin spotlight (up to 4 participants),
/// colored audio-only avatar cards, resizable Side-by-Side split, hover pin badge,
/// smart non-occluding self-view PiP positioning, and dual-monitor pop-out screen sharing.
fn rebuild_stage(
    stage_container: &GtkBox,
    screen_picture: &Picture,
    local_preview_frame: &Overlay,
    media: &Rc<RefCell<MediaState>>,
    layout_btn: &MenuButton,
) {
    let (mode, pinned, rdp_inline, tiles, audio_only_names, active_speaker) = {
        let m = media.borrow();
        let rdp_inline = m.rdp_active && m.popout_window.is_none();
        let audio_only: Vec<String> = if m.hide_non_video {
            Vec::new()
        } else {
            m.roster_participants
                .iter()
                .filter(|(_, name)| {
                    !m.remote_tiles
                        .iter()
                        .any(|t| t.label.eq_ignore_ascii_case(name))
                })
                .map(|(_, name)| name.clone())
                .collect()
        };
        (
            m.layout_mode,
            m.pinned_ssrcs.clone(),
            rdp_inline,
            m.remote_tiles.clone(),
            audio_only,
            m.active_speaker_name.clone(),
        )
    };
    let is_speaking_name = |name: &str| -> bool {
        active_speaker
            .as_deref()
            .is_some_and(|s| s.eq_ignore_ascii_case(name))
    };

    // Only detach screen_picture if it is not currently hosted in the pop-out window
    if rdp_inline || media.borrow().popout_window.is_none() {
        detach_picture(screen_picture);
    }
    while let Some(child) = stage_container.first_child() {
        stage_container.remove(&child);
    }

    layout_btn.set_label(mode.label());

    let make_tile = |t: &RemoteTileData, is_pinned: bool, strip_size: Option<(i32, i32)>| -> Overlay {
        let is_speaking = is_speaking_name(&t.label);
        let pic = Picture::builder()
            .paintable(&t.paintable)
            .hexpand(true)
            .vexpand(true)
            .can_shrink(true)
            .content_fit(ContentFit::Contain)
            .build();
        let pill_label = if is_speaking {
            format!("● {}", t.label)
        } else {
            t.label.clone()
        };
        let pill = Label::builder()
            .label(&pill_label)
            .halign(gtk4::Align::Start)
            .valign(gtk4::Align::End)
            .margin_start(10)
            .margin_bottom(10)
            .css_classes(["name-pill"])
            .build();
        let pin_badge = Label::builder()
            .label(if is_pinned { "Pinned" } else { "Pin" })
            .halign(gtk4::Align::End)
            .valign(gtk4::Align::Start)
            .margin_end(10)
            .margin_top(10)
            .visible(is_pinned)
            .css_classes(if is_pinned {
                &["pin-badge", "pin-badge-active"][..]
            } else {
                &["pin-badge"][..]
            })
            .build();

        let mut tile_classes = vec!["video-tile"];
        if is_speaking {
            tile_classes.push("video-tile-speaking");
        } else if is_pinned {
            tile_classes.push("video-tile-pinned");
        }
        let card = Overlay::builder()
            .hexpand(strip_size.is_none())
            .vexpand(strip_size.is_none())
            .overflow(Overflow::Hidden)
            .tooltip_text(if is_pinned {
                "Click to unpin"
            } else {
                "Click to pin to spotlight"
            })
            .css_classes(tile_classes)
            .build();
        if let Some((w, h)) = strip_size {
            card.set_width_request(w);
            card.set_height_request(h);
        }
        card.set_child(Some(&pic));
        card.add_overlay(&pill);
        card.add_overlay(&pin_badge);

        // Reveal subtle "Pin" badge on pointer hover
        if !is_pinned {
            let motion = EventControllerMotion::new();
            let badge_enter = pin_badge.clone();
            motion.connect_enter(move |_, _, _| badge_enter.set_visible(true));
            let badge_leave = pin_badge.clone();
            motion.connect_leave(move |_| badge_leave.set_visible(false));
            card.add_controller(motion);
        }

        // Click any participant tile to toggle multi-pin (up to 4 pinned spotlight tiles)
        let click = GestureClick::new();
        let ssrc = t.ssrc;
        let media = Rc::clone(media);
        let stage_c = stage_container.clone();
        let screen_p = screen_picture.clone();
        let pip_c = local_preview_frame.clone();
        let layout_b = layout_btn.clone();
        click.connect_released(move |_, _, _, _| {
            {
                let mut m = media.borrow_mut();
                if let Some(pos) = m.pinned_ssrcs.iter().position(|&s| s == ssrc) {
                    m.pinned_ssrcs.remove(pos);
                } else {
                    if m.pinned_ssrcs.len() >= 4 {
                        m.pinned_ssrcs.remove(0);
                    }
                    m.pinned_ssrcs.push(ssrc);
                    if m.layout_mode == LayoutMode::Gallery {
                        m.layout_mode = LayoutMode::Speaker;
                    }
                }
            }
            rebuild_stage(&stage_c, &screen_p, &pip_c, &media, &layout_b);
        });
        card.add_controller(click);
        card
    };

    let empty_placeholder = || {
        Label::builder()
            .label("Waiting for participant video...")
            .hexpand(true)
            .vexpand(true)
            .halign(gtk4::Align::Center)
            .valign(gtk4::Align::Center)
            .css_classes(["stage-placeholder"])
            .build()
    };

    // Build main stage widget (either Shared Screen, 1-4 Multi-Pinned tiles, or first active tile)
    // and return the remaining tiles for the filmstrip.
    let build_spotlight = |tiles: &[RemoteTileData]| -> Option<(gtk4::Widget, Vec<RemoteTileData>)> {
        let pinned_tiles: Vec<RemoteTileData> = pinned
            .iter()
            .filter_map(|&ssrc| tiles.iter().find(|t| t.ssrc == ssrc).cloned())
            .collect();

        if rdp_inline && pinned_tiles.is_empty() {
            return Some((
                make_screen_card(
                    screen_picture,
                    "Shared Screen",
                    stage_container,
                    local_preview_frame,
                    media,
                    layout_btn,
                )
                .upcast(),
                tiles.to_vec(),
            ));
        }

        if !pinned_tiles.is_empty() {
            let strip: Vec<RemoteTileData> = tiles
                .iter()
                .filter(|t| !pinned.contains(&t.ssrc))
                .cloned()
                .collect();
            if pinned_tiles.len() == 1 {
                let main = &pinned_tiles[0];
                return Some((make_tile(main, true, None).upcast(), strip));
            }
            let multi_box = GtkBox::builder()
                .orientation(Orientation::Horizontal)
                .spacing(10)
                .homogeneous(true)
                .hexpand(true)
                .vexpand(true)
                .build();
            for pt in &pinned_tiles {
                multi_box.append(&make_tile(pt, true, None));
            }
            return Some((multi_box.upcast(), strip));
        }

        if let Some(first) = tiles.first() {
            let strip: Vec<RemoteTileData> = tiles[1..].to_vec();
            return Some((make_tile(first, false, None).upcast(), strip));
        }
        None
    };

    let build_horizontal_strip =
        |strip_tiles: &[RemoteTileData], avatars: &[String]| -> Option<ScrolledWindow> {
            if strip_tiles.is_empty() && avatars.is_empty() {
                return None;
            }
            const MAX_STRIP_AVATARS: usize = 6;
            let has_video_tiles = !strip_tiles.is_empty();
            let strip = GtkBox::builder()
                .orientation(Orientation::Horizontal)
                .spacing(10)
                .valign(gtk4::Align::Center)
                .height_request(if has_video_tiles { 118 } else { 44 })
                .build();
            for t in strip_tiles {
                strip.append(&make_tile(t, pinned.contains(&t.ssrc), Some((196, 114))));
            }
            if has_video_tiles && !avatars.is_empty() {
                // Pack audio-only chips 2-per-column vertically so they fit inside the video
                // thumbnail height with zero wasted vertical space and half the width.
                let mut chip_widgets: Vec<gtk4::Widget> = avatars
                    .iter()
                    .take(MAX_STRIP_AVATARS)
                    .map(|name| make_compact_audio_chip(name, is_speaking_name(name)).upcast())
                    .collect();
                if avatars.len() > MAX_STRIP_AVATARS {
                    let extra = avatars.len() - MAX_STRIP_AVATARS;
                    chip_widgets.push(
                        Label::builder()
                            .label(&format!("+{extra} others"))
                            .css_classes(["audio-chip", "audio-chip-name"])
                            .build()
                            .upcast(),
                    );
                }
                for pair in chip_widgets.chunks(2) {
                    let col = GtkBox::builder()
                        .orientation(Orientation::Vertical)
                        .spacing(6)
                        .valign(gtk4::Align::Center)
                        .build();
                    for w in pair {
                        col.append(w);
                    }
                    strip.append(&col);
                }
            } else {
                for name in avatars.iter().take(MAX_STRIP_AVATARS) {
                    let chip = make_compact_audio_chip(name, is_speaking_name(name));
                    chip.set_hexpand(false);
                    chip.set_vexpand(false);
                    strip.append(&chip);
                }
                if avatars.len() > MAX_STRIP_AVATARS {
                    let extra = avatars.len() - MAX_STRIP_AVATARS;
                    strip.append(
                        &Label::builder()
                            .label(&format!("+{extra} others"))
                            .css_classes(["audio-chip", "audio-chip-name"])
                            .build(),
                    );
                }
            }
            Some(
                ScrolledWindow::builder()
                    .hexpand(true)
                    .vexpand(false)
                    .hscrollbar_policy(gtk4::PolicyType::Automatic)
                    .vscrollbar_policy(gtk4::PolicyType::Never)
                    .height_request(if has_video_tiles { 124 } else { 48 })
                    .child(&strip)
                    .build(),
            )
        };

    let has_anything = rdp_inline || !tiles.is_empty() || !audio_only_names.is_empty();

    match mode {
        LayoutMode::Gallery => {
            position_self_pip(local_preview_frame, mode, false);
            if !has_anything {
                stage_container.append(&empty_placeholder());
                return;
            }
            let mut video_items: Vec<gtk4::Widget> = Vec::new();
            if rdp_inline {
                video_items.push(
                    make_screen_card(
                        screen_picture,
                        "Shared Screen",
                        stage_container,
                        local_preview_frame,
                        media,
                        layout_btn,
                    )
                    .upcast(),
                );
            }
            for t in &tiles {
                video_items.push(make_tile(t, pinned.contains(&t.ssrc), None).upcast());
            }

            // If nobody has video on, render full avatar tiles; otherwise give video tiles
            // the entire primary grid and place camera-off attendees in a compact bottom chip row.
            if video_items.is_empty() {
                let items: Vec<gtk4::Widget> = audio_only_names
                    .iter()
                    .map(|name| make_avatar_tile(name, is_speaking_name(name)).upcast())
                    .collect();
                let cols: i32 = match items.len() {
                    0 | 1 => 1,
                    2..=4 => 2,
                    _ => 3,
                };
                let grid = Grid::builder()
                    .row_homogeneous(true)
                    .column_homogeneous(true)
                    .row_spacing(10)
                    .column_spacing(10)
                    .margin_top(10)
                    .margin_bottom(10)
                    .margin_start(10)
                    .margin_end(10)
                    .hexpand(true)
                    .vexpand(true)
                    .build();
                for (idx, widget) in items.into_iter().enumerate() {
                    grid.attach(&widget, (idx as i32) % cols, (idx as i32) / cols, 1, 1);
                }
                stage_container.append(&grid);
            } else {
                let vbox = GtkBox::builder()
                    .orientation(Orientation::Vertical)
                    .spacing(8)
                    .margin_top(10)
                    .margin_bottom(10)
                    .margin_start(10)
                    .margin_end(10)
                    .hexpand(true)
                    .vexpand(true)
                    .build();
                let cols: i32 = match video_items.len() {
                    0 | 1 => 1,
                    2..=4 => 2,
                    _ => 3,
                };
                let grid = Grid::builder()
                    .row_homogeneous(true)
                    .column_homogeneous(true)
                    .row_spacing(10)
                    .column_spacing(10)
                    .hexpand(true)
                    .vexpand(true)
                    .build();
                for (idx, widget) in video_items.into_iter().enumerate() {
                    grid.attach(&widget, (idx as i32) % cols, (idx as i32) / cols, 1, 1);
                }
                vbox.append(&grid);

                if !audio_only_names.is_empty() {
                    const MAX_VISIBLE_CHIPS: usize = 5;
                    let chip_row = GtkBox::builder()
                        .orientation(Orientation::Horizontal)
                        .spacing(8)
                        .halign(gtk4::Align::Start)
                        .margin_bottom(52)
                        .build();
                    for name in audio_only_names.iter().take(MAX_VISIBLE_CHIPS) {
                        chip_row.append(&make_compact_audio_chip(name, is_speaking_name(name)));
                    }
                    if audio_only_names.len() > MAX_VISIBLE_CHIPS {
                        let extra = audio_only_names.len() - MAX_VISIBLE_CHIPS;
                        let overflow = Label::builder()
                            .label(&format!("+{extra} others"))
                            .css_classes(["audio-chip", "audio-chip-name"])
                            .build();
                        chip_row.append(&overflow);
                    }
                    let chip_scroll = ScrolledWindow::builder()
                        .hexpand(true)
                        .vexpand(false)
                        .hscrollbar_policy(gtk4::PolicyType::Automatic)
                        .vscrollbar_policy(gtk4::PolicyType::Never)
                        .child(&chip_row)
                        .build();
                    vbox.append(&chip_scroll);
                }
                stage_container.append(&vbox);
            }
        }
        LayoutMode::Speaker => {
            if !has_anything {
                position_self_pip(local_preview_frame, mode, false);
                stage_container.append(&empty_placeholder());
                return;
            }
            let vbox = GtkBox::builder()
                .orientation(Orientation::Vertical)
                .spacing(10)
                .margin_top(10)
                .margin_bottom(10)
                .margin_start(10)
                .margin_end(10)
                .hexpand(true)
                .vexpand(true)
                .build();
            let mut has_strip = false;
            if let Some((main_widget, strip_tiles)) = build_spotlight(&tiles) {
                vbox.append(&main_widget);
                if let Some(strip) = build_horizontal_strip(&strip_tiles, &audio_only_names) {
                    has_strip = true;
                    vbox.append(&strip);
                }
            } else if let Some(first_name) = audio_only_names.first() {
                vbox.append(&make_avatar_tile(first_name, is_speaking_name(first_name)));
                if let Some(strip) = build_horizontal_strip(&[], &audio_only_names[1..]) {
                    has_strip = true;
                    vbox.append(&strip);
                }
            }
            position_self_pip(local_preview_frame, mode, has_strip);
            stage_container.append(&vbox);
        }
        LayoutMode::TopStrip => {
            position_self_pip(local_preview_frame, mode, false);
            if !has_anything {
                stage_container.append(&empty_placeholder());
                return;
            }
            let vbox = GtkBox::builder()
                .orientation(Orientation::Vertical)
                .spacing(10)
                .margin_top(10)
                .margin_bottom(10)
                .margin_start(10)
                .margin_end(10)
                .hexpand(true)
                .vexpand(true)
                .build();
            if let Some((main_widget, strip_tiles)) = build_spotlight(&tiles) {
                if let Some(strip) = build_horizontal_strip(&strip_tiles, &audio_only_names) {
                    vbox.append(&strip);
                }
                vbox.append(&main_widget);
            } else if let Some(first_name) = audio_only_names.first() {
                if let Some(strip) = build_horizontal_strip(&[], &audio_only_names[1..]) {
                    vbox.append(&strip);
                }
                vbox.append(&make_avatar_tile(first_name, is_speaking_name(first_name)));
            }
            stage_container.append(&vbox);
        }
        LayoutMode::SideBySide => {
            if !has_anything {
                position_self_pip(local_preview_frame, mode, false);
                stage_container.append(&empty_placeholder());
                return;
            }
            let (main_widget, strip_tiles, remaining_avatars): (
                gtk4::Widget,
                Vec<RemoteTileData>,
                Vec<String>,
            ) = if let Some((w, st)) = build_spotlight(&tiles) {
                (w, st, audio_only_names)
            } else {
                let first = audio_only_names
                    .first()
                    .cloned()
                    .unwrap_or_else(|| "Participant".into());
                let rest = if audio_only_names.len() > 1 {
                    audio_only_names[1..].to_vec()
                } else {
                    Vec::new()
                };
                (make_avatar_tile(&first, is_speaking_name(&first)).upcast(), Vec::new(), rest)
            };

            if strip_tiles.is_empty() && remaining_avatars.is_empty() {
                position_self_pip(local_preview_frame, mode, false);
                main_widget.set_margin_top(10);
                main_widget.set_margin_bottom(10);
                main_widget.set_margin_start(10);
                main_widget.set_margin_end(10);
                stage_container.append(&main_widget);
                return;
            }

            position_self_pip(local_preview_frame, mode, true);

            let strip = GtkBox::builder()
                .orientation(Orientation::Vertical)
                .spacing(10)
                .margin_start(6)
                .build();
            for t in &strip_tiles {
                strip.append(&make_tile(t, pinned.contains(&t.ssrc), Some((196, 118))));
            }
            for name in &remaining_avatars {
                let chip = make_compact_audio_chip(name, is_speaking_name(name));
                chip.set_vexpand(false);
                strip.append(&chip);
            }
            let scroll = ScrolledWindow::builder()
                .hexpand(false)
                .vexpand(true)
                .width_request(214)
                .child(&strip)
                .build();

            let split = Paned::builder()
                .orientation(Orientation::Horizontal)
                .hexpand(true)
                .vexpand(true)
                .wide_handle(true)
                .resize_start_child(true)
                .resize_end_child(false)
                .shrink_start_child(true)
                .shrink_end_child(true)
                .margin_top(10)
                .margin_bottom(10)
                .margin_start(10)
                .margin_end(10)
                .start_child(&main_widget)
                .end_child(&scroll)
                .build();
            stage_container.append(&split);
        }
        LayoutMode::Focus => {
            position_self_pip(local_preview_frame, mode, false);
            if let Some((main_widget, _)) = build_spotlight(&tiles) {
                main_widget.set_margin_top(10);
                main_widget.set_margin_bottom(10);
                main_widget.set_margin_start(10);
                main_widget.set_margin_end(10);
                stage_container.append(&main_widget);
            } else if let Some(first_name) = audio_only_names.first() {
                let av = make_avatar_tile(first_name, is_speaking_name(first_name));
                av.set_margin_top(10);
                av.set_margin_bottom(10);
                av.set_margin_start(10);
                av.set_margin_end(10);
                stage_container.append(&av);
            } else {
                stage_container.append(&empty_placeholder());
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn linkifies_urls_and_escapes_html_safely() {
        let input = "Check <script> & https://docs.example.com/q4?a=1&b=2.";
        let out = linkify_pango_markup(input);
        assert!(out.contains("&lt;script&gt; &amp; "));
        assert!(out.contains(
            "<a href=\"https://docs.example.com/q4?a=1&amp;b=2\">https://docs.example.com/q4?a=1&amp;b=2</a>."
        ));
    }

    #[test]
    fn linkifies_balanced_parens_emails_multiline_and_blocks_pango_injection() {
        let input = "See https://en.wikipedia.org/wiki/Rust_(programming_language)!\n\
                     Contact alice@example.com or <span foreground=\"red\">fake</span>.";
        let out = linkify_pango_markup(input);
        assert!(out.contains(
            "<a href=\"https://en.wikipedia.org/wiki/Rust_(programming_language)\">https://en.wikipedia.org/wiki/Rust_(programming_language)</a>!"
        ));
        assert!(out.contains("<a href=\"mailto:alice@example.com\">alice@example.com</a>"));
        assert!(out.contains("&lt;span foreground=&quot;red&quot;&gt;fake&lt;/span&gt;"));
    }
}
