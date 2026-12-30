//! Deterministic headless GTK4 UI snapshot generator (`--snapshot-dir <DIR>`).
//! Captures all 19 UI screenshots covering Pre-Join, Save Room, GNOME-style Settings pages
//! (Audio, Background, Shortcuts, Notifications, Meeting Links Help), Lobby, all 5 layouts,
//! Diagnostics HUD + E2EE, Whiteboard/Breakouts, Live Polls, and Minimal + 2nd-Monitor Presenter modes.

use crate::chat::{
    make_chat_bubble, make_participant_row_with_mute, make_system_divider, sync_drawer_ui,
};
use crate::config::parse_tags;
use crate::i18n::tr;
use crate::snapshot_demo::{capture_window_snapshot, load_demo_portrait, make_demo_screen_texture};
use crate::stage::rebuild_stage;
use crate::state::{LayoutMode, MediaState, RemoteTileData};
use crate::theme::{
    DockStyle, StatusKind, set_dock_btn_state, set_header_status, set_self_pip_speaking,
};
use gtk4::glib;
use gtk4::prelude::*;
use gtk4::{
    Application, ApplicationWindow, Box as GtkBox, Button, CheckButton, DropDown, Entry, Label,
    ListBox, MenuButton, Orientation, Overlay, Picture, ProgressBar, Stack, Window,
};
use std::cell::RefCell;
use std::path::PathBuf;
use std::rc::Rc;
use tracing::{error, info};

pub(crate) struct SnapshotWidgets {
    pub(crate) window: ApplicationWindow,
    pub(crate) settings_window: Window,
    pub(crate) settings_stack: Stack,
    pub(crate) bg_office_radio: CheckButton,
    pub(crate) stack: Stack,
    pub(crate) status_pill: GtkBox,
    pub(crate) status_dot: GtkBox,
    pub(crate) status_badge: Label,
    pub(crate) url_entry: Entry,
    pub(crate) name_entry: Entry,
    pub(crate) prejoin_picture: Picture,
    pub(crate) prejoin_placeholder: GtkBox,
    pub(crate) prejoin_cam_btn: Button,
    pub(crate) prejoin_mic_bar: ProgressBar,
    pub(crate) prejoin_bg_dropdown: DropDown,
    pub(crate) host_name_hint: Label,
    pub(crate) save_dlg_win: Window,
    pub(crate) save_dlg_name: Entry,
    pub(crate) save_dlg_url: Entry,
    pub(crate) save_dlg_tags: Entry,
    pub(crate) rebuild_rooms: Rc<dyn Fn()>,
    pub(crate) participants_list: ListBox,
    pub(crate) mod_controls_bar: GtkBox,
    pub(crate) chat_list: ListBox,
    pub(crate) chat_recipient_row: GtkBox,
    pub(crate) typing_label: Label,
    pub(crate) stage_container: GtkBox,
    pub(crate) video_picture: Picture,
    pub(crate) local_preview_picture: Picture,
    pub(crate) local_preview_frame: Overlay,
    pub(crate) layout_btn: MenuButton,
    pub(crate) gallery_mode_btn: CheckButton,
    pub(crate) speaker_mode_btn: CheckButton,
    pub(crate) top_strip_btn: CheckButton,
    pub(crate) side_by_side_btn: CheckButton,
    pub(crate) focus_mode_btn: CheckButton,
    pub(crate) show_sidebar_check: CheckButton,
    pub(crate) sidebar: GtkBox,
    pub(crate) sidebar_title: Label,
    pub(crate) sidebar_stack: Stack,
    pub(crate) chat_dock_btn: Button,
    pub(crate) people_dock_btn: Button,
    pub(crate) mic_btn: Button,
    pub(crate) cam_btn: Button,
    pub(crate) raise_hand_btn: Button,
    pub(crate) reactions_btn: MenuButton,
    pub(crate) presenter_dock_btn: Button,
    pub(crate) whiteboard_draw_bar: GtkBox,
    pub(crate) protocol_badge: Label,
    pub(crate) e2ee_badge: Label,
    pub(crate) diagnostics_hud_check: CheckButton,
    pub(crate) diagnostics_hud_body: Label,
    pub(crate) breakouts_dock_btn: Button,
    pub(crate) breakouts_list: ListBox,
    pub(crate) breakout_setup_box: GtkBox,
    pub(crate) breakout_active_controls_box: GtkBox,
    pub(crate) breakout_extend_btn: Button,
    pub(crate) breakout_broadcast_row: GtkBox,
    pub(crate) breakout_template_dropdown: DropDown,
    pub(crate) breakout_template_name_entry: Entry,
    pub(crate) breakout_template_save_btn: Button,
    pub(crate) breakout_template_duplicate_btn: Button,
    pub(crate) breakout_template_delete_btn: Button,
    pub(crate) breakout_room_count_spin: gtk4::SpinButton,
    pub(crate) breakout_duration_row: GtkBox,
    pub(crate) breakout_duration_spin: gtk4::SpinButton,
    pub(crate) breakout_free_join_check: CheckButton,
    pub(crate) breakout_names_box: GtkBox,
    pub(crate) breakout_names_expander: gtk4::Expander,
    pub(crate) breakout_names_list: ListBox,
    pub(crate) breakout_assign_box: GtkBox,
    pub(crate) breakout_assign_title: Label,
    pub(crate) breakout_auto_assign_btn: Button,
    pub(crate) breakout_clear_assign_btn: Button,
    pub(crate) breakout_assign_list: ListBox,
    pub(crate) breakout_active_banner: GtkBox,
    pub(crate) breakout_active_label: Label,
    pub(crate) polls_dock_btn: Button,
    pub(crate) poll_controls_box: GtkBox,
    pub(crate) poll_question_entry: Entry,
    pub(crate) poll_options_expander: gtk4::Expander,
    pub(crate) poll_add_option_btn: Button,
    pub(crate) poll_custom_options_list: ListBox,
    pub(crate) poll_question_label: Label,
    pub(crate) poll_status_label: Label,
    pub(crate) poll_options_box: GtkBox,
    pub(crate) media: Rc<RefCell<MediaState>>,
    pub(crate) app: Application,
}

pub(crate) fn spawn_snapshot_capture(w: SnapshotWidgets, dir: PathBuf) {
    glib::spawn_future_local(async move {
        let _ = std::fs::create_dir_all(&dir);
        let wait_frame = || glib::timeout_future(std::time::Duration::from_millis(360));

        let tex_anna = load_demo_portrait("anna.jpg", [36, 62, 92], [78, 168, 222]);
        let tex_lukas = load_demo_portrait("lukas.jpg", [48, 72, 58], [108, 204, 152]);
        let tex_marie = load_demo_portrait("marie.jpg", [78, 52, 86], [212, 134, 218]);
        let tex_self = load_demo_portrait("felix.jpg", [58, 60, 74], [244, 182, 92]);
        let tex_screen = make_demo_screen_texture(1280, 720);

        // 1. Join Screen ("Green Room" with active camera preview, Saved & Recent Rooms, Quick Search & per-host name recall)
        {
            let mut m = w.media.borrow_mut();
            m.settings.record_host_display_name(
                "https://bbb.contoso.example/b/weekly-arch",
                "Felix Wagner (Engineering)",
            );
            m.settings.save_room(
                None,
                "Weekly Architecture Standup",
                "https://bbb.contoso.example/b/weekly-arch",
                parse_tags("engineering, daily, bbb"),
            );
            m.settings.save_room(
                None,
                "MatrixRTC Design Sync",
                "matrix://chat.contoso.example/design-sync",
                parse_tags("design, e2ee, matrix"),
            );
            m.settings
                .record_recent_meeting("https://meet.jit.si/friday-coffee-chat");
        }
        (w.rebuild_rooms)();
        w.url_entry
            .set_text("https://bbb.contoso.example/b/weekly-arch");
        w.name_entry.set_text("Felix Wagner (Engineering)");
        w.host_name_hint
            .set_text("Display name recalled for bbb.contoso.example");
        w.host_name_hint.set_visible(true);
        w.prejoin_mic_bar.set_fraction(0.42);
        w.prejoin_bg_dropdown.set_selected(1);
        w.prejoin_picture.set_paintable(Some(&tex_self));
        w.prejoin_placeholder.set_visible(false);
        set_dock_btn_state(
            &w.prejoin_cam_btn,
            "camera-web-symbolic",
            "Camera On",
            DockStyle::Normal,
        );
        w.stack.set_visible_child_name("join");
        set_header_status(
            &w.status_pill,
            &w.status_dot,
            &w.status_badge,
            StatusKind::Off,
            "Ready",
            "Not connected to a meeting",
        );
        wait_frame().await;
        if let Err(e) = capture_window_snapshot(&w.window, &dir.join("01_join_screen.png")) {
            error!(error = %e, "Snapshot 01 failed");
        }

        // 14. Save Conference Room Dialog (custom name + URL + optional tags)
        w.save_dlg_win.set_title(Some(&tr("rooms.dialog_title")));
        w.save_dlg_name.set_text("Frontend Weekly Review");
        w.save_dlg_url
            .set_text("https://meet.jit.si/frontend-weekly");
        w.save_dlg_tags.set_text("frontend, team, jitsi");
        w.save_dlg_win.present();
        wait_frame().await;
        if let Err(e) =
            capture_window_snapshot(&w.save_dlg_win, &dir.join("14_save_room_dialog.png"))
        {
            error!(error = %e, "Snapshot 14 failed");
        }
        w.save_dlg_win.close();

        // 9, 21, 10, 16, 17, 18. GNOME-Settings-style Preferences Dialog pages
        // Disable crossfade duration in snapshot mode so each settings tab renders immediately
        // without mid-transition ghosting, and wait until Xvfb maps the settings window.
        w.settings_stack.set_transition_duration(0);
        w.settings_stack.set_visible_child_name("audio");
        w.settings_window.present();
        for _ in 0..10 {
            wait_frame().await;
            if capture_window_snapshot(&w.settings_window, &dir.join("09_settings_audio_video.png"))
                .is_ok()
            {
                break;
            }
            glib::timeout_future(std::time::Duration::from_millis(80)).await;
        }
        w.settings_stack.set_visible_child_name("video");
        wait_frame().await;
        if let Err(e) =
            capture_window_snapshot(&w.settings_window, &dir.join("21_settings_video_codec.png"))
        {
            error!(error = %e, "Snapshot 21 failed");
        }
        w.settings_stack.set_visible_child_name("background");
        w.bg_office_radio.set_active(true);
        wait_frame().await;
        if let Err(e) =
            capture_window_snapshot(&w.settings_window, &dir.join("10_settings_background.png"))
        {
            error!(error = %e, "Snapshot 10 failed");
        }
        w.settings_stack.set_visible_child_name("shortcuts");
        wait_frame().await;
        if let Err(e) =
            capture_window_snapshot(&w.settings_window, &dir.join("16_settings_shortcuts.png"))
        {
            error!(error = %e, "Snapshot 16 failed");
        }
        w.settings_stack.set_visible_child_name("notifications");
        wait_frame().await;
        if let Err(e) = capture_window_snapshot(
            &w.settings_window,
            &dir.join("17_settings_notifications.png"),
        ) {
            error!(error = %e, "Snapshot 17 failed");
        }
        w.settings_stack.set_visible_child_name("help");
        wait_frame().await;
        if let Err(e) =
            capture_window_snapshot(&w.settings_window, &dir.join("18_settings_help.png"))
        {
            error!(error = %e, "Snapshot 18 failed");
        }
        w.settings_window.close();

        // 2. Lobby Screen
        w.stack.set_visible_child_name("lobby");
        set_header_status(
            &w.status_pill,
            &w.status_dot,
            &w.status_badge,
            StatusKind::Waiting,
            "In Lobby",
            "Waiting for organizer admission",
        );
        wait_frame().await;
        if let Err(e) = capture_window_snapshot(&w.window, &dir.join("02_lobby_screen.png")) {
            error!(error = %e, "Snapshot 02 failed");
        }

        // Populate realistic active meeting data
        w.stack.set_visible_child_name("meeting");
        set_header_status(
            &w.status_pill,
            &w.status_dot,
            &w.status_badge,
            StatusKind::Live,
            "14:28",
            "Connected (Live ICE/SRTP Gallery Video)",
        );
        set_dock_btn_state(
            &w.mic_btn,
            "audio-input-microphone-symbolic",
            "Mic",
            DockStyle::Normal,
        );
        set_dock_btn_state(
            &w.cam_btn,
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
            w.participants_list
                .append(&make_participant_row_with_mute(name, role, false));
        }
        w.chat_list
            .append(&make_system_divider("Anna Weber joined", "09:01"));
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
            w.chat_list
                .append(&make_chat_bubble(sender, text, time, is_self));
        }
        w.chat_list
            .append(&make_system_divider("Anna Weber started sharing", "09:05"));
        w.typing_label.set_text("Marie Hoffmann is typing…");
        w.typing_label.set_visible(true);

        w.local_preview_picture.set_paintable(Some(&tex_self));
        w.local_preview_frame.set_visible(true);
        w.video_picture.set_paintable(Some(&tex_screen));

        {
            let mut m = w.media.borrow_mut();
            m.remote_tiles = vec![
                RemoteTileData {
                    ssrc: 4828,
                    mid: None,
                    label: "Anna Weber".into(),
                    paintable: tex_anna.upcast(),
                },
                RemoteTileData {
                    ssrc: 4928,
                    mid: None,
                    label: "Lukas Becker".into(),
                    paintable: tex_lukas.upcast(),
                },
                RemoteTileData {
                    ssrc: 5028,
                    mid: None,
                    label: "Marie Hoffmann".into(),
                    paintable: tex_marie.upcast(),
                },
            ];
            m.roster_participants = demo_participants
                .iter()
                .map(|(id, name, _)| ((*id).to_string(), (*name).to_string()))
                .collect();
            m.stage_content_active = false;
            m.active_speaker_name = Some("Anna Weber".into());
            m.layout_mode = LayoutMode::Gallery;
        }

        // 3. Meeting — Gallery View
        w.gallery_mode_btn.set_active(true);
        sync_drawer_ui(
            &w.sidebar,
            &w.sidebar_stack,
            &w.sidebar_title,
            &w.chat_dock_btn,
            &w.people_dock_btn,
            true,
            "chat",
            demo_participants.len(),
            0,
        );
        rebuild_stage(
            &w.stage_container,
            &w.video_picture,
            &w.local_preview_frame,
            &w.media,
            &w.layout_btn,
        );
        wait_frame().await;
        if let Err(e) = capture_window_snapshot(&w.window, &dir.join("03_meeting_gallery.png")) {
            error!(error = %e, "Snapshot 03 failed");
        }

        // 4. Meeting — Speaker View
        w.media.borrow_mut().layout_mode = LayoutMode::Speaker;
        w.speaker_mode_btn.set_active(true);
        rebuild_stage(
            &w.stage_container,
            &w.video_picture,
            &w.local_preview_frame,
            &w.media,
            &w.layout_btn,
        );
        wait_frame().await;
        if let Err(e) = capture_window_snapshot(&w.window, &dir.join("04_meeting_speaker.png")) {
            error!(error = %e, "Snapshot 04 failed");
        }

        // 5. Meeting — Gallery at Top
        w.media.borrow_mut().layout_mode = LayoutMode::TopStrip;
        w.top_strip_btn.set_active(true);
        set_self_pip_speaking(&w.local_preview_frame, true);
        set_dock_btn_state(
            &w.mic_btn,
            "audio-input-microphone-symbolic",
            "Mic",
            DockStyle::Speaking,
        );
        rebuild_stage(
            &w.stage_container,
            &w.video_picture,
            &w.local_preview_frame,
            &w.media,
            &w.layout_btn,
        );
        wait_frame().await;
        if let Err(e) = capture_window_snapshot(&w.window, &dir.join("05_meeting_top_strip.png")) {
            error!(error = %e, "Snapshot 05 failed");
        }
        set_self_pip_speaking(&w.local_preview_frame, false);
        set_dock_btn_state(
            &w.mic_btn,
            "audio-input-microphone-symbolic",
            "Mic",
            DockStyle::Normal,
        );

        // 6. Meeting — Side-by-Side
        {
            let mut m = w.media.borrow_mut();
            m.stage_content_active = true;
            m.layout_mode = LayoutMode::SideBySide;
        }
        w.side_by_side_btn.set_active(true);
        rebuild_stage(
            &w.stage_container,
            &w.video_picture,
            &w.local_preview_frame,
            &w.media,
            &w.layout_btn,
        );
        wait_frame().await;
        if let Err(e) = capture_window_snapshot(&w.window, &dir.join("06_meeting_side_by_side.png"))
        {
            error!(error = %e, "Snapshot 06 failed");
        }

        // 7. Meeting — Focus View
        w.media.borrow_mut().layout_mode = LayoutMode::Focus;
        w.focus_mode_btn.set_active(true);
        w.show_sidebar_check.set_active(false);
        rebuild_stage(
            &w.stage_container,
            &w.video_picture,
            &w.local_preview_frame,
            &w.media,
            &w.layout_btn,
        );
        wait_frame().await;
        if let Err(e) = capture_window_snapshot(&w.window, &dir.join("07_meeting_focus.png")) {
            error!(error = %e, "Snapshot 07 failed");
        }

        // 8. Meeting — People List Drawer
        {
            let mut m = w.media.borrow_mut();
            m.stage_content_active = false;
            m.layout_mode = LayoutMode::Gallery;
        }
        w.mod_controls_bar.set_visible(true);
        w.gallery_mode_btn.set_active(true);
        w.show_sidebar_check.set_active(true);
        sync_drawer_ui(
            &w.sidebar,
            &w.sidebar_stack,
            &w.sidebar_title,
            &w.chat_dock_btn,
            &w.people_dock_btn,
            true,
            "people",
            demo_participants.len(),
            0,
        );
        rebuild_stage(
            &w.stage_container,
            &w.video_picture,
            &w.local_preview_frame,
            &w.media,
            &w.layout_btn,
        );
        wait_frame().await;
        if let Err(e) = capture_window_snapshot(&w.window, &dir.join("08_meeting_people.png")) {
            error!(error = %e, "Snapshot 08 failed");
        }

        // 15. Active Meeting — Live Diagnostics HUD + E2EE Padlock Badge
        w.protocol_badge.set_text("MatrixRTC · LiveKit");
        w.protocol_badge.set_visible(true);
        w.e2ee_badge.set_visible(true);
        w.reactions_btn.set_visible(true);
        w.raise_hand_btn.set_visible(true);
        w.chat_recipient_row.set_visible(true);
        w.diagnostics_hud_check.set_active(true);
        w.diagnostics_hud_body.set_text(
            "Codec:     H.264 (vah264enc, GPU) (720p)\nQuality:   High · 1800 kbps · loss 0.0% · 0 adapts\nSimulcast: q/h/f (active: q,h,f)\nMedia:     3 remote video · audio tx 418 / rx 412\nSecurity:  AES-128-GCM · key #0 · tx 1240 / rx 1236 (0 err)",
        );
        sync_drawer_ui(
            &w.sidebar,
            &w.sidebar_stack,
            &w.sidebar_title,
            &w.chat_dock_btn,
            &w.people_dock_btn,
            true,
            "chat",
            demo_participants.len(),
            0,
        );
        rebuild_stage(
            &w.stage_container,
            &w.video_picture,
            &w.local_preview_frame,
            &w.media,
            &w.layout_btn,
        );
        if let Some(wrap) = w.mic_btn.parent().and_then(|p| p.parent()) {
            wrap.set_visible(true);
        }
        wait_frame().await;
        if let Err(e) = capture_window_snapshot(&w.window, &dir.join("15_diagnostics_hud_e2ee.png"))
        {
            error!(error = %e, "Snapshot 15 failed");
        }
        w.diagnostics_hud_check.set_active(false);
        w.e2ee_badge.set_visible(false);
        w.chat_recipient_row.set_visible(false);

        // 11. BigBlueButton — Interactive Presentation & Active Breakouts Drawer (with emojis + moderator controls)
        w.protocol_badge.set_text("BBB v4.0.3 · LiveKit");
        w.protocol_badge.set_visible(true);
        w.raise_hand_btn.set_visible(true);
        w.whiteboard_draw_bar.set_visible(true);
        w.breakouts_dock_btn.set_visible(true);
        w.polls_dock_btn.set_visible(true);
        w.breakout_setup_box.set_visible(false);
        w.breakout_active_controls_box.set_visible(true);
        w.breakout_extend_btn.set_visible(true);
        w.breakout_broadcast_row.set_visible(true);
        w.breakout_assign_box.set_visible(false);
        w.breakouts_list.set_visible(true);
        while let Some(child) = w.breakouts_list.first_child() {
            w.breakouts_list.remove(&child);
        }
        for (rname, pcount, rem_txt) in [
            ("🚀 Design & Architecture", 4, "12:45 left"),
            ("👩‍💻 Media Engine", 3, "12:45 left"),
            ("🎨 Frontend GTK4", 2, "12:45 left"),
            ("🧪 QA & Interop", 1, "12:45 left"),
        ] {
            let row = GtkBox::builder()
                .orientation(Orientation::Horizontal)
                .spacing(8)
                .margin_top(4)
                .margin_bottom(4)
                .margin_start(4)
                .margin_end(4)
                .build();
            let info_col = GtkBox::new(Orientation::Vertical, 2);
            info_col.set_hexpand(true);
            info_col.append(
                &Label::builder()
                    .label(rname)
                    .xalign(0.0)
                    .css_classes(["heading"])
                    .build(),
            );
            let people_lbl = if pcount == 1 {
                format!("1 participant · {rem_txt}")
            } else {
                format!("{pcount} participants · {rem_txt}")
            };
            info_col.append(
                &Label::builder()
                    .label(people_lbl)
                    .xalign(0.0)
                    .css_classes(["dim-label", "chat-time"])
                    .build(),
            );
            row.append(&info_col);
            row.append(&Button::with_label(&tr("breakouts.join")));
            w.breakouts_list.append(&row);
        }
        w.breakout_active_label
            .set_text("🚀 Design & Architecture · 12:45 left");
        w.breakout_active_banner.set_visible(true);
        {
            let mut m = w.media.borrow_mut();
            m.stage_content_active = true;
            m.stage_is_whiteboard = true;
            m.layout_mode = LayoutMode::SideBySide;
        }
        w.sidebar.set_visible(true);
        w.sidebar_stack.set_visible_child_name("breakouts");
        w.sidebar_title.set_text("Breakouts");
        rebuild_stage(
            &w.stage_container,
            &w.video_picture,
            &w.local_preview_frame,
            &w.media,
            &w.layout_btn,
        );
        if let Some(wrap) = w.mic_btn.parent().and_then(|p| p.parent()) {
            wrap.set_visible(true);
        }
        wait_frame().await;
        if let Some(wrap) = w.mic_btn.parent().and_then(|p| p.parent()) {
            wrap.set_visible(true);
        }
        glib::timeout_future(std::time::Duration::from_millis(80)).await;
        if let Err(e) =
            capture_window_snapshot(&w.window, &dir.join("11_bbb_whiteboard_breakouts.png"))
        {
            error!(error = %e, "Snapshot 11 failed");
        }

        // 20. Breakouts Setup Drawer — Saved Templates, Emoji Room Names, Protocol Options & Assign Attendees
        w.breakout_active_banner.set_visible(false);
        w.breakout_active_controls_box.set_visible(false);
        // Set spin/dropdown values before toggling visibility, because `value-changed` calls
        // `sync_breakout_phase_visibility()` which checks `can_breakout_control` (false in snapshot mode).
        w.breakout_room_count_spin.set_value(3.0);
        w.breakout_duration_spin.set_value(25.0);
        w.breakout_template_dropdown
            .set_model(Some(&gtk4::StringList::new(&[
                &tr("breakouts.template_custom"),
                "🚀 Sprint Workshop (3)",
                "🎯 Weekly Retro (4)",
            ])));
        w.breakout_template_dropdown.set_selected(1);
        w.breakout_template_duplicate_btn.set_sensitive(true);
        w.breakout_template_delete_btn.set_sensitive(true);
        w.breakout_template_name_entry
            .set_text("🚀 Sprint Workshop");
        crate::ui_helpers::set_ellipsizing_button_text(
            &w.breakout_template_save_btn,
            &tr("breakouts.template_update"),
        );
        w.breakout_template_save_btn.set_sensitive(true);
        w.breakouts_list.set_visible(false);
        w.breakout_setup_box.set_visible(true);
        w.breakout_duration_row.set_visible(true);
        w.breakout_free_join_check.set_visible(true);
        w.breakout_free_join_check.set_active(true);
        w.breakout_names_box.set_visible(true);
        while let Some(child) = w.breakout_names_list.first_child() {
            w.breakout_names_list.remove(&child);
        }
        for (seq, rname) in [(1, "🚀 Design"), (2, "👩‍💻 Backend"), (3, "🧪 QA")] {
            let row = GtkBox::builder()
                .orientation(Orientation::Horizontal)
                .spacing(6)
                .margin_top(2)
                .margin_bottom(2)
                .build();
            row.append(
                &Label::builder()
                    .label(format!("{seq}."))
                    .width_chars(3)
                    .xalign(1.0)
                    .css_classes(["dim-label", "chat-time"])
                    .build(),
            );
            let e = Entry::builder().text(rname).hexpand(true).build();
            row.append(&e);
            w.breakout_names_list.append(&row);
        }
        w.breakout_names_expander.set_expanded(true);
        w.breakout_assign_box.set_visible(true);
        w.breakout_assign_title
            .set_text(&tr("breakouts.assign_heading"));
        w.breakout_auto_assign_btn.set_visible(true);
        w.breakout_clear_assign_btn.set_visible(true);
        w.breakout_clear_assign_btn.set_sensitive(true);
        while let Some(child) = w.breakout_assign_list.first_child() {
            w.breakout_assign_list.remove(&child);
        }
        let room_opts = [
            tr("breakouts.unassigned"),
            "🚀 Design".to_string(),
            "👩‍💻 Backend".to_string(),
            "🧪 QA".to_string(),
        ];
        let room_refs: Vec<&str> = room_opts.iter().map(String::as_str).collect();
        for (attendee, sel) in [("Anna Weber", 1u32), ("Lukas Meyer", 2), ("Marie Klein", 3)] {
            let row = GtkBox::builder()
                .orientation(Orientation::Horizontal)
                .spacing(6)
                .margin_top(2)
                .margin_bottom(2)
                .build();
            row.append(
                &Label::builder()
                    .label(attendee)
                    .xalign(0.0)
                    .hexpand(true)
                    .ellipsize(gtk4::pango::EllipsizeMode::End)
                    .build(),
            );
            let dd = DropDown::from_strings(&room_refs);
            dd.set_selected(sel);
            row.append(&dd);
            w.breakout_assign_list.append(&row);
        }
        wait_frame().await;
        glib::timeout_future(std::time::Duration::from_millis(80)).await;
        if let Err(e) =
            capture_window_snapshot(&w.window, &dir.join("20_breakouts_templates_setup.png"))
        {
            error!(error = %e, "Snapshot 20 failed");
        }
        w.breakout_setup_box.set_visible(false);
        w.breakout_assign_box.set_visible(false);
        w.breakouts_list.set_visible(true);

        // 12. Live Polls Drawer (active poll tally + multi-choice custom options composer)
        w.breakout_active_banner.set_visible(false);
        w.whiteboard_draw_bar.set_visible(false);
        w.poll_controls_box.set_visible(true);
        w.poll_question_entry.set_text("Next sprint focus?");
        w.poll_options_expander.set_expanded(true);
        w.poll_add_option_btn.emit_clicked();
        {
            let demo_choices = ["🚀 Ship v0.1.0", "🧪 More live interop", "🎨 UI polish"];
            let mut row_opt = w.poll_custom_options_list.first_child();
            let mut idx = 0usize;
            while let Some(row) = row_opt {
                if let Some(bx) = row.first_child() {
                    let mut child = bx.first_child();
                    while let Some(c) = child {
                        if let Ok(entry) = c.clone().downcast::<Entry>() {
                            if idx < demo_choices.len() {
                                entry.set_text(demo_choices[idx]);
                                idx += 1;
                            }
                            break;
                        }
                        child = c.next_sibling();
                    }
                }
                row_opt = row.next_sibling();
            }
        }
        while let Some(child) = w.poll_options_box.first_child() {
            w.poll_options_box.remove(&child);
        }
        w.poll_question_label
            .set_text("Ship Conflux multi-protocol release?");
        w.poll_status_label.set_text("Live · 6 vote(s)");
        for lbl in [
            "Yes — Ready to ship  (5 · 83%)",
            "Needs one more check  (1 · 17%)",
            "No  (0 · 0%)",
        ] {
            w.poll_options_box
                .append(&Button::builder().label(lbl).hexpand(true).build());
        }
        w.sidebar_stack.set_visible_child_name("polls");
        w.sidebar_title.set_text("Polls");
        if let Some(wrap) = w.mic_btn.parent().and_then(|p| p.parent()) {
            wrap.set_visible(true);
        }
        wait_frame().await;
        if let Err(e) = capture_window_snapshot(&w.window, &dir.join("12_bbb_live_polls.png")) {
            glib::timeout_future(std::time::Duration::from_millis(200)).await;
            if let Err(e2) = capture_window_snapshot(&w.window, &dir.join("12_bbb_live_polls.png"))
            {
                error!(error = %e, retry_error = %e2, "Snapshot 12 failed");
            }
        }

        // 13 & 19. Presenter Companion Minimal Mode + Main Window 2nd-Monitor Presenting View
        {
            let pw = w.media.borrow().presenter_window.clone();
            if let Some(pw) = pw {
                {
                    let mut m = w.media.borrow_mut();
                    m.unread_chat_count = 2;
                    m.active_speaker_name = Some("Anna Weber".into());
                    m.record_recent_speakers(&["Anna Weber"]);
                    m.raised_hands.insert("p-anna".into());
                    m.set_active_reaction("p-anna", "Anna Weber", "👏", false);
                }
                w.presenter_dock_btn.set_visible(true);
                crate::stage::rebuild_stage(
                    &w.stage_container,
                    &w.video_picture,
                    &w.local_preview_frame,
                    &w.media,
                    &w.layout_btn,
                );
                pw.show(&w.media);
                wait_frame().await;
                glib::timeout_future(std::time::Duration::from_millis(120)).await;
                if let Err(e) =
                    capture_window_snapshot(pw.window(), &dir.join("13_presenter_companion.png"))
                {
                    error!(error = %e, "Snapshot 13 failed");
                }
                pw.hide();
                wait_frame().await;
                glib::timeout_future(std::time::Duration::from_millis(120)).await;
                if let Err(e) =
                    capture_window_snapshot(&w.window, &dir.join("19_presenter_second_monitor.png"))
                {
                    error!(error = %e, "Snapshot 19 failed");
                }
                w.presenter_dock_btn.set_visible(false);
            }
        }

        info!(dir = %dir.display(), "Captured all 21 UI snapshots");
        w.app.quit();
    });
}
