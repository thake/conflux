use crate::i18n::{tr, tr_fmt};
use crate::state::{MediaState, RemoteTileData};
use crate::theme::{avatar_color_class, initials_for};
use gtk4::glib;
use gtk4::prelude::*;
use gtk4::{
    ApplicationWindow, Box as GtkBox, Button, ContentFit, Label, Orientation, Overflow, Overlay,
    Picture, PolicyType, ScrolledWindow, Separator, Window, WindowHandle,
};
use std::cell::{Cell, RefCell};
use std::rc::Rc;

/// Compact Minimal Mode companion window shown while sharing your screen so the presenter
/// can keep watching the active & most-recent speakers and toggle mic/cam/chat/stop without
/// showing the full meeting window on the shared monitor.
///
/// For 2nd-monitor setups, clicking **Full Window** switches straight back to the normal Conflux
/// main window (which already provides native Maximize, all 5 layouts, Chat, People, Polls, etc.),
/// and the main window's **Minimal Mode** dock button toggles back anytime.
pub(crate) struct PresenterWindow {
    window: Window,
    stage_container: glib::WeakRef<GtkBox>,
    mode_btn: Button,
    full_window_btn: Button,
    speaker_only: Cell<bool>,
    tiles_box: GtkBox,
    mic_btn: Button,
    cam_btn: Button,
    screen_audio_btn: Button,
    chat_btn: Button,
    chat_badge: Label,
    rendered_tile_count: Cell<usize>,
}

impl PresenterWindow {
    pub(crate) fn new(
        media: Rc<RefCell<MediaState>>,
        main_window: ApplicationWindow,
        stage_container: &GtkBox,
        main_mic_btn: Button,
        main_cam_btn: Button,
        main_share_btn: Button,
        on_open_chat: impl Fn() + 'static,
    ) -> Rc<Self> {
        let window = Window::builder()
            .title(tr("presenter.window_title"))
            .default_width(256)
            .default_height(482)
            .resizable(true)
            .hide_on_close(true)
            .css_classes(["presenter-window"])
            .build();

        let title_bar = GtkBox::builder()
            .orientation(Orientation::Horizontal)
            .spacing(6)
            .css_classes(["presenter-minibar"])
            .build();
        let live_dot = GtkBox::builder()
            .valign(gtk4::Align::Center)
            .css_classes(["status-dot", "status-dot-live"])
            .build();
        let title_lbl = Label::builder()
            .label(tr("presenter.sharing"))
            .xalign(0.0)
            .hexpand(true)
            .css_classes(["presenter-title"])
            .build();
        let mode_btn = Button::builder()
            .label(tr("presenter.mode_strip"))
            .tooltip_text(tr("presenter.mode_tooltip"))
            .valign(gtk4::Align::Center)
            .focus_on_click(false)
            .css_classes(["presenter-mode-btn"])
            .build();
        let full_window_btn = Button::builder()
            .label(tr("presenter.full_window"))
            .tooltip_text(tr("presenter.full_window_tooltip"))
            .valign(gtk4::Align::Center)
            .focus_on_click(false)
            .css_classes(["presenter-mode-btn"])
            .build();
        let close_btn = Button::builder()
            .icon_name("window-close-symbolic")
            .tooltip_text(tr("presenter.hide_tooltip"))
            .valign(gtk4::Align::Center)
            .focus_on_click(false)
            .css_classes(["presenter-close-btn"])
            .build();
        {
            let win_c = window.downgrade();
            let main_w = main_window.downgrade();
            let media_c = Rc::downgrade(&media);
            close_btn.connect_clicked(move |_| {
                if let (Some(mw), Some(m_rc)) = (main_w.upgrade(), media_c.upgrade()) {
                    restore_main_window_if_hidden(&m_rc, &mw);
                }
                if let Some(w) = win_c.upgrade() {
                    w.set_visible(false);
                }
            });
        }
        title_bar.append(&live_dot);
        title_bar.append(&title_lbl);
        title_bar.append(&full_window_btn);
        title_bar.append(&mode_btn);
        title_bar.append(&close_btn);

        let title_handle = WindowHandle::builder()
            .child(&title_bar)
            .css_classes(["presenter-handle"])
            .build();
        window.set_titlebar(Some(&title_handle));

        let root = GtkBox::builder()
            .orientation(Orientation::Vertical)
            .spacing(0)
            .build();

        let tiles_box = GtkBox::builder()
            .orientation(Orientation::Vertical)
            .spacing(6)
            .margin_top(6)
            .margin_bottom(6)
            .margin_start(6)
            .margin_end(6)
            .hexpand(true)
            .build();
        let scroll = ScrolledWindow::builder()
            .hscrollbar_policy(PolicyType::Never)
            .vscrollbar_policy(PolicyType::Automatic)
            .hexpand(true)
            .vexpand(true)
            .child(&tiles_box)
            .build();

        // Dedicated bottom presenter footer strictly BELOW the video strip (never overlaps video)
        let footer_sep = Separator::builder()
            .orientation(Orientation::Horizontal)
            .css_classes(["presenter-sep"])
            .build();
        let footer = GtkBox::builder()
            .orientation(Orientation::Horizontal)
            .halign(gtk4::Align::Fill)
            .css_classes(["presenter-footer"])
            .build();
        let controls = GtkBox::builder()
            .orientation(Orientation::Horizontal)
            .spacing(6)
            .halign(gtk4::Align::Center)
            .hexpand(true)
            .build();

        let mic_btn = Button::builder()
            .icon_name("microphone-disabled-symbolic")
            .tooltip_text(tr("dock.mic_tooltip"))
            .focus_on_click(false)
            .css_classes(["presenter-ctrl-btn", "dock-btn-danger"])
            .build();
        let cam_btn = Button::builder()
            .icon_name("camera-disabled-symbolic")
            .tooltip_text(tr("dock.camera_tooltip"))
            .focus_on_click(false)
            .css_classes(["presenter-ctrl-btn", "dock-btn-danger"])
            .build();
        let screen_audio_btn = Button::builder()
            .icon_name("audio-volume-high-symbolic")
            .tooltip_text(tr("presenter.screen_audio_tooltip"))
            .focus_on_click(false)
            .css_classes(["presenter-ctrl-btn"])
            .build();

        let chat_inner = GtkBox::builder()
            .orientation(Orientation::Horizontal)
            .spacing(4)
            .halign(gtk4::Align::Center)
            .build();
        let chat_icon = gtk4::Image::from_icon_name("chat-message-new-symbolic");
        let chat_badge = Label::builder()
            .label("")
            .visible(false)
            .css_classes(["presenter-chat-badge"])
            .build();
        chat_inner.append(&chat_icon);
        chat_inner.append(&chat_badge);
        let chat_btn = Button::builder()
            .child(&chat_inner)
            .tooltip_text(tr("presenter.open_chat_tooltip"))
            .focus_on_click(false)
            .css_classes(["presenter-ctrl-btn"])
            .build();

        let stop_inner = GtkBox::builder()
            .orientation(Orientation::Horizontal)
            .spacing(4)
            .halign(gtk4::Align::Center)
            .build();
        stop_inner.append(&gtk4::Image::from_icon_name("media-playback-stop-symbolic"));
        stop_inner.append(&Label::new(Some(&tr("presenter.stop"))));
        let stop_share_btn = Button::builder()
            .child(&stop_inner)
            .tooltip_text(tr("presenter.stop_tooltip"))
            .focus_on_click(false)
            .css_classes(["presenter-stop-btn"])
            .build();

        controls.append(&mic_btn);
        controls.append(&cam_btn);
        controls.append(&screen_audio_btn);
        controls.append(&chat_btn);
        controls.append(&stop_share_btn);
        footer.append(&controls);

        root.append(&scroll);
        root.append(&footer_sep);
        root.append(&footer);
        window.set_child(Some(&root));

        let pw = Rc::new(Self {
            window,
            stage_container: stage_container.downgrade(),
            mode_btn,
            full_window_btn,
            speaker_only: Cell::new(false),
            tiles_box,
            mic_btn,
            cam_btn,
            screen_audio_btn,
            chat_btn,
            chat_badge,
            rendered_tile_count: Cell::new(0),
        });

        // Wire compact controls to main meeting controls using weak references so
        // button clicked closures never form strong `PresenterWindow <-> Button` GObject cycles.
        {
            let mic_main = main_mic_btn.downgrade();
            let pw_c = Rc::downgrade(&pw);
            let media_c = Rc::downgrade(&media);
            pw.mic_btn.connect_clicked(move |_| {
                if let Some(btn) = mic_main.upgrade() {
                    btn.emit_clicked();
                }
                if let (Some(p), Some(media_rc)) = (pw_c.upgrade(), media_c.upgrade()) {
                    let m = media_rc.borrow();
                    p.sync_control_states(&m);
                }
            });
        }
        {
            let cam_main = main_cam_btn.downgrade();
            let pw_c = Rc::downgrade(&pw);
            let media_c = Rc::downgrade(&media);
            pw.cam_btn.connect_clicked(move |_| {
                if let Some(btn) = cam_main.upgrade() {
                    btn.emit_clicked();
                }
                if let (Some(p), Some(media_rc)) = (pw_c.upgrade(), media_c.upgrade()) {
                    let m = media_rc.borrow();
                    p.sync_control_states(&m);
                }
            });
        }
        {
            let pw_c = Rc::downgrade(&pw);
            let media_c = Rc::downgrade(&media);
            pw.screen_audio_btn.connect_clicked(move |_| {
                if let (Some(p), Some(media_rc)) = (pw_c.upgrade(), media_c.upgrade()) {
                    let mut m = media_rc.borrow_mut();
                    m.toggle_screen_audio();
                    p.sync_control_states(&m);
                }
            });
        }
        {
            let pw_c = Rc::downgrade(&pw);
            let main_win_weak = main_window.downgrade();
            let media_c = Rc::downgrade(&media);
            pw.chat_btn.connect_clicked(move |_| {
                on_open_chat();
                if let Some(main_win) = main_win_weak.upgrade() {
                    if let Some(m_rc) = media_c.upgrade() {
                        restore_and_present_main_window(&m_rc, &main_win);
                    } else {
                        main_win.set_visible(true);
                        main_win.present();
                    }
                }
                if let Some(p) = pw_c.upgrade() {
                    p.hide();
                }
            });
        }
        {
            let share_main = main_share_btn.downgrade();
            stop_share_btn.connect_clicked(move |_| {
                if let Some(btn) = share_main.upgrade() {
                    btn.emit_clicked();
                }
            });
        }
        {
            let pw_c = Rc::downgrade(&pw);
            let media_c = Rc::downgrade(&media);
            pw.mode_btn.connect_clicked(move |_| {
                if let (Some(p), Some(media_rc)) = (pw_c.upgrade(), media_c.upgrade()) {
                    {
                        let m = media_rc.borrow();
                        p.set_speaker_only(!p.speaker_only.get(), &m);
                    }
                    p.sync_viewports(&media_rc);
                }
            });
        }
        {
            let pw_c = Rc::downgrade(&pw);
            let main_win_weak = main_window.downgrade();
            let media_c = Rc::downgrade(&media);
            pw.full_window_btn.connect_clicked(move |_| {
                if let Some(main_win) = main_win_weak.upgrade() {
                    if let Some(m_rc) = media_c.upgrade() {
                        restore_and_present_main_window(&m_rc, &main_win);
                    } else {
                        main_win.set_visible(true);
                        main_win.present();
                    }
                }
                if let Some(p) = pw_c.upgrade() {
                    p.hide();
                }
            });
        }
        {
            // Restore main window if the user dismisses Minimal Mode via Alt+F4 / WM close so
            // they are never stranded with zero visible windows while `main_window_hold_guard`
            // keeps Conflux running in the background.
            let main_win_weak = main_window.downgrade();
            let media_c = Rc::downgrade(&media);
            pw.window.connect_close_request(move |_| {
                if let (Some(mw), Some(m_rc)) = (main_win_weak.upgrade(), media_c.upgrade()) {
                    restore_main_window_if_hidden(&m_rc, &mw);
                }
                glib::Propagation::Proceed
            });
        }
        {
            let pw_h = Rc::downgrade(&pw);
            let media_h = Rc::downgrade(&media);
            pw.window.connect_hide(move |_| {
                if let Some(p) = pw_h.upgrade() {
                    p.clear_tiles();
                    if let Some(m_rc) = media_h.upgrade() {
                        p.sync_viewports(&m_rc);
                    }
                }
            });
        }

        pw
    }

    pub(crate) fn window(&self) -> &Window {
        &self.window
    }

    #[cfg(any(debug_assertions, feature = "test-harness"))]
    pub(crate) fn full_window_btn(&self) -> &Button {
        &self.full_window_btn
    }

    #[cfg(any(debug_assertions, feature = "test-harness"))]
    pub(crate) fn chat_btn(&self) -> &Button {
        &self.chat_btn
    }

    pub(crate) fn set_chat_visible(&self, visible: bool) {
        self.chat_btn.set_visible(visible);
    }

    pub(crate) fn is_visible(&self) -> bool {
        self.window.is_visible()
    }

    #[cfg(any(debug_assertions, feature = "test-harness"))]
    pub(crate) fn tile_count(&self) -> usize {
        self.rendered_tile_count.get()
    }

    #[cfg(any(debug_assertions, feature = "test-harness"))]
    pub(crate) fn tiles_box(&self) -> &GtkBox {
        &self.tiles_box
    }

    pub(crate) fn is_speaker_only(&self) -> bool {
        self.speaker_only.get()
    }

    pub(crate) fn set_speaker_only(&self, speaker_only: bool, m: &MediaState) {
        self.speaker_only.set(speaker_only);
        self.mode_btn.set_label(&tr(if speaker_only {
            "presenter.mode_speaker"
        } else {
            "presenter.mode_strip"
        }));
        self.window
            .set_default_size(256, if speaker_only { 218 } else { 482 });
        self.refresh(m);
    }

    pub(crate) fn sync_viewports(&self, media: &Rc<RefCell<MediaState>>) {
        if let Some(stage) = self.stage_container.upgrade() {
            crate::stage::sync_remote_video_viewports(&stage, media);
        }
    }

    pub(crate) fn show(&self, media: &Rc<RefCell<MediaState>>) {
        {
            let m = media.borrow();
            self.refresh(&m);
        }
        // Present AFTER releasing `MediaState` borrow so synchronous GDK focus-change signals
        // (`window.connect_is_active_notify`) can borrow `media.borrow_mut()` safely (`C1`).
        self.window.present();
        self.sync_viewports(media);
    }

    pub(crate) fn clear_tiles(&self) {
        while let Some(child) = self.tiles_box.first_child() {
            self.tiles_box.remove(&child);
        }
        self.rendered_tile_count.set(0);
    }

    pub(crate) fn hide(&self) {
        self.clear_tiles();
        self.window.set_visible(false);
    }

    pub(crate) fn destroy(&self) {
        self.window.set_hide_on_close(false);
        self.window.destroy();
    }

    pub(crate) fn sync_control_states(&self, m: &MediaState) {
        let mic_muted = if let Some(ref w) = m.webrtc_mic {
            w.is_muted()
        } else if let Some(ref a) = m.srtp_audio {
            a.is_muted()
        } else {
            true
        };
        self.mic_btn.set_icon_name(if mic_muted {
            "microphone-disabled-symbolic"
        } else {
            "audio-input-microphone-symbolic"
        });
        if mic_muted {
            self.mic_btn.add_css_class("dock-btn-danger");
        } else {
            self.mic_btn.remove_css_class("dock-btn-danger");
        }

        let cam_on = m.webrtc_video_tx.is_some() || m.srtp_video_tx.is_some() || m.video.is_some();
        self.cam_btn.set_icon_name(if cam_on {
            "camera-web-symbolic"
        } else {
            "camera-disabled-symbolic"
        });
        if cam_on {
            self.cam_btn.remove_css_class("dock-btn-danger");
        } else {
            self.cam_btn.add_css_class("dock-btn-danger");
        }

        let sa_on = m.screen_audio_active;
        self.screen_audio_btn.set_icon_name(if sa_on {
            "audio-volume-high-symbolic"
        } else {
            "audio-volume-muted-symbolic"
        });
        if sa_on {
            self.screen_audio_btn.remove_css_class("dock-btn-danger");
        } else {
            self.screen_audio_btn.add_css_class("dock-btn-danger");
        }

        if m.unread_chat_count > 0 {
            self.chat_badge.set_text(&m.unread_chat_count.to_string());
            self.chat_badge.set_visible(true);
            self.chat_btn.add_css_class("dock-btn-unread");
        } else {
            self.chat_badge.set_text("");
            self.chat_badge.set_visible(false);
            self.chat_btn.remove_css_class("dock-btn-unread");
        }
    }

    /// Rebuilds the compact participant video strip from live `MediaState` paintables
    /// (zero extra video decoding), prioritized by active speaker then most recent speakers.
    pub(crate) fn refresh(&self, m: &MediaState) {
        self.sync_control_states(m);

        while let Some(child) = self.tiles_box.first_child() {
            self.tiles_box.remove(&child);
        }

        // Pure speaker-prioritized strip selection (unit-tested independently of GTK).
        let cam_labels: Vec<(usize, &str)> = m
            .remote_tiles
            .iter()
            .enumerate()
            .filter(|(_, t)| !crate::state::is_screen_share_tile(t.ssrc, &t.label))
            .map(|(i, t)| (i, t.label.as_str()))
            .collect();
        let roster_names: Vec<&str> = m
            .roster_participants
            .iter()
            .map(|(_, name)| name.as_str())
            .collect();
        let speaker_only = self.speaker_only.get();
        let strip_plan = select_presenter_strip(
            &cam_labels,
            &roster_names,
            m.active_speaker_name.as_deref(),
            &m.recent_speakers,
            speaker_only,
        );

        let is_speaking_name = |name: &str| -> bool {
            m.active_speaker_name
                .as_deref()
                .is_some_and(|s| s.eq_ignore_ascii_case(name))
        };
        let raised_names = m.raised_hand_display_names();
        let is_hand_raised =
            |name: &str| -> bool { raised_names.iter().any(|n| n.eq_ignore_ascii_case(name)) };

        let mut count = 0usize;
        for tile_idx in &strip_plan.video_indices {
            let tile = &m.remote_tiles[*tile_idx];
            let card = make_presenter_video_card(
                tile,
                is_speaking_name(&tile.label),
                is_hand_raised(&tile.label),
                speaker_only,
            );
            self.tiles_box.append(&card);
            count += 1;
        }

        if let Some(ref avatar_name) = strip_plan.primary_avatar {
            self.tiles_box.append(&make_presenter_avatar_card(
                avatar_name,
                is_speaking_name(avatar_name),
                is_hand_raised(avatar_name),
            ));
            count += 1;
        }
        for name in &strip_plan.audio_chips {
            self.tiles_box.append(&make_presenter_audio_chip(
                name,
                is_speaking_name(name),
                is_hand_raised(name),
            ));
            count += 1;
        }

        if strip_plan.extra_cameras > 0 {
            let more_lbl = Label::builder()
                .label(tr_fmt(
                    "presenter.more_on_camera",
                    &[("count", &strip_plan.extra_cameras.to_string())],
                ))
                .halign(gtk4::Align::Center)
                .css_classes(["dim-label", "chat-time"])
                .build();
            self.tiles_box.append(&more_lbl);
        }

        if count == 0 {
            let empty = Label::builder()
                .label(tr("presenter.waiting"))
                .halign(gtk4::Align::Center)
                .valign(gtk4::Align::Center)
                .vexpand(true)
                .css_classes(["dim-label", "preview-hint"])
                .build();
            self.tiles_box.append(&empty);
        }

        self.rendered_tile_count.set(count);
    }
}

fn make_presenter_hand_badge() -> Label {
    Label::builder()
        .label("✋")
        .halign(gtk4::Align::Start)
        .valign(gtk4::Align::Start)
        .margin_start(6)
        .margin_top(6)
        .css_classes(["hand-badge"])
        .build()
}

fn make_presenter_video_card(
    tile: &RemoteTileData,
    is_speaking: bool,
    hand_raised: bool,
    speaker_only: bool,
) -> Overlay {
    let pic = Picture::for_paintable(&tile.paintable);
    pic.set_can_shrink(true);
    pic.set_content_fit(ContentFit::Cover);
    pic.set_hexpand(true);
    pic.set_vexpand(speaker_only);
    pic.set_size_request(236, if speaker_only { 132 } else { 116 });

    let pill = Label::builder()
        .label(&tile.label)
        .halign(gtk4::Align::Start)
        .valign(gtk4::Align::End)
        .margin_start(4)
        .margin_bottom(4)
        .ellipsize(gtk4::pango::EllipsizeMode::End)
        .max_width_chars(20)
        .css_classes(["name-pill"])
        .build();

    let card = Overlay::builder()
        .hexpand(true)
        .vexpand(speaker_only)
        .overflow(Overflow::Hidden)
        .css_classes(if is_speaking {
            &["video-tile", "video-tile-speaking"][..]
        } else {
            &["video-tile"][..]
        })
        .build();
    card.set_child(Some(&pic));
    card.add_overlay(&pill);
    card.set_measure_overlay(&pill, false);
    if hand_raised {
        let hand = make_presenter_hand_badge();
        card.add_overlay(&hand);
        card.set_measure_overlay(&hand, false);
    }
    card
}

fn make_presenter_avatar_card(name: &str, is_speaking: bool, hand_raised: bool) -> Overlay {
    let center = GtkBox::builder()
        .orientation(Orientation::Vertical)
        .halign(gtk4::Align::Fill)
        .valign(gtk4::Align::Fill)
        .height_request(118)
        .width_request(236)
        .hexpand(true)
        .build();
    let avatar = Label::builder()
        .label(initials_for(name))
        .halign(gtk4::Align::Center)
        .valign(gtk4::Align::Center)
        .hexpand(true)
        .vexpand(true)
        .css_classes(["avatar-circle", avatar_color_class(name)])
        .build();
    center.append(&avatar);

    let pill = Label::builder()
        .label(name)
        .halign(gtk4::Align::Start)
        .valign(gtk4::Align::End)
        .margin_start(4)
        .margin_bottom(4)
        .ellipsize(gtk4::pango::EllipsizeMode::End)
        .max_width_chars(24)
        .css_classes(["name-pill"])
        .build();

    let card = Overlay::builder()
        .hexpand(true)
        .overflow(Overflow::Hidden)
        .css_classes(if is_speaking {
            &["video-tile", "video-tile-speaking"][..]
        } else {
            &["video-tile"][..]
        })
        .build();
    card.set_child(Some(&center));
    card.add_overlay(&pill);
    card.set_measure_overlay(&pill, false);
    if hand_raised {
        let hand = make_presenter_hand_badge();
        card.add_overlay(&hand);
        card.set_measure_overlay(&hand, false);
    }
    card
}

fn make_presenter_audio_chip(name: &str, is_speaking: bool, hand_raised: bool) -> GtkBox {
    let chip = GtkBox::builder()
        .orientation(Orientation::Horizontal)
        .spacing(8)
        .hexpand(true)
        .css_classes(if is_speaking {
            &["audio-chip", "audio-chip-speaking"][..]
        } else {
            &["audio-chip"][..]
        })
        .build();
    let avatar = Label::builder()
        .label(initials_for(name))
        .halign(gtk4::Align::Center)
        .valign(gtk4::Align::Center)
        .css_classes(["avatar-mini", avatar_color_class(name)])
        .build();
    let lbl = Label::builder()
        .label(name)
        .ellipsize(gtk4::pango::EllipsizeMode::End)
        .css_classes(["audio-chip-name"])
        .build();
    chip.append(&avatar);
    chip.append(&lbl);
    if hand_raised {
        chip.append(
            &Label::builder()
                .label("✋")
                .css_classes(["hand-chip-badge"])
                .build(),
        );
    }
    chip
}

/// Convenience helper for hiding/refreshing any active presenter window on the main thread.
pub(crate) fn refresh_presenter_window(media: &Rc<RefCell<MediaState>>) {
    let pw = media.borrow().presenter_window.clone();
    if let Some(pw) = pw
        && pw.is_visible()
    {
        let m = media.borrow();
        pw.refresh(&m);
    }
}

/// Restores `main_window` if it was hidden for Minimal Presenter Mode, strictly releasing the
/// `RefCell<MediaState>` borrow BEFORE invoking GTK window presentation so synchronous GDK
/// focus/visibility signals never trigger a `RefCell` re-entrancy panic.
pub(crate) fn restore_main_window_if_hidden(
    media: &Rc<RefCell<MediaState>>,
    main_window: &gtk4::ApplicationWindow,
) {
    let (was_hidden, pw) = {
        let mut m = media.borrow_mut();
        (m.take_restore_main_window(), m.presenter_window.clone())
    };
    if was_hidden {
        main_window.set_visible(true);
        main_window.present();
        if let Some(pw) = pw {
            pw.sync_viewports(media);
        }
    }
}

/// Clears any hidden-for-share state and unconditionally presents `main_window` once, after
/// dropping the `RefCell<MediaState>` borrow.
pub(crate) fn restore_and_present_main_window(
    media: &Rc<RefCell<MediaState>>,
    main_window: &gtk4::ApplicationWindow,
) {
    let pw = {
        let mut m = media.borrow_mut();
        let _ = m.take_restore_main_window();
        m.presenter_window.clone()
    };
    main_window.set_visible(true);
    main_window.present();
    if let Some(pw) = pw {
        pw.sync_viewports(media);
    }
}

/// Single entry point for switching from the full main window into Minimal Presenter Mode:
/// holds `app.hold()`, marks `main_window_hidden_for_share`, drops the borrow, hides `main_window`,
/// and shows the Presenter Companion window (either deferred via idle or immediately).
pub(crate) fn enter_minimal_presenter_mode(
    media: &Rc<RefCell<MediaState>>,
    app: &gtk4::Application,
    main_window: &gtk4::ApplicationWindow,
    deferred: bool,
) {
    let pw = {
        let mut m = media.borrow_mut();
        let Some(pw) = m.presenter_window.clone() else {
            return;
        };
        m.main_window_hold_guard = Some(app.hold());
        m.main_window_hidden_for_share = true;
        pw
    };
    main_window.set_visible(false);
    if deferred {
        show_presenter_window_deferred(media, true);
    } else {
        pw.show(media);
    }
}

/// Pure speaker-prioritized strip selection result for [`PresenterWindow::refresh`].
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) struct PresenterStripPlan {
    pub(crate) video_indices: Vec<usize>,
    pub(crate) primary_avatar: Option<String>,
    pub(crate) audio_chips: Vec<String>,
    pub(crate) extra_cameras: usize,
}

/// Pure ranking & capping logic selecting which remote camera tiles and audio-only participants
/// appear in the Minimal Presenter window (`active speaker > recent speakers > others`).
pub(crate) fn select_presenter_strip(
    cam_labels: &[(usize, &str)],
    roster_names: &[&str],
    active_speaker: Option<&str>,
    recent_speakers: &std::collections::VecDeque<String>,
    speaker_only: bool,
) -> PresenterStripPlan {
    let speaker_rank = |name: &str| -> (u8, usize) {
        if active_speaker.is_some_and(|s| s.eq_ignore_ascii_case(name)) {
            (0, 0)
        } else if let Some(idx) = recent_speakers
            .iter()
            .position(|r| r.eq_ignore_ascii_case(name))
        {
            (1, idx)
        } else {
            (2, usize::MAX)
        }
    };

    let mut ranked_cams: Vec<(usize, &str)> = cam_labels.to_vec();
    ranked_cams.sort_by_key(|&(_, lbl)| speaker_rank(lbl));
    let max_video_tiles = if speaker_only { 1 } else { 4 };
    let video_indices: Vec<usize> = ranked_cams
        .iter()
        .take(max_video_tiles)
        .map(|&(idx, _)| idx)
        .collect();
    let extra_cameras = ranked_cams.len().saturating_sub(max_video_tiles);

    let mut audio_only: Vec<&str> = roster_names
        .iter()
        .copied()
        .filter(|name| {
            !ranked_cams
                .iter()
                .any(|(_, lbl)| lbl.eq_ignore_ascii_case(name))
        })
        .collect();
    audio_only.sort_by_key(|name| speaker_rank(name));

    let (primary_avatar, audio_chips) = if video_indices.is_empty() && !audio_only.is_empty() {
        let primary = Some(audio_only[0].to_string());
        let chips = if speaker_only {
            Vec::new()
        } else {
            audio_only
                .iter()
                .skip(1)
                .take(3)
                .map(|s| (*s).to_string())
                .collect()
        };
        (primary, chips)
    } else if !speaker_only && !audio_only.is_empty() {
        (
            None,
            audio_only
                .iter()
                .take(3)
                .map(|s| (*s).to_string())
                .collect(),
        )
    } else {
        (None, Vec::new())
    };

    PresenterStripPlan {
        video_indices,
        primary_avatar,
        audio_chips,
        extra_cameras,
    }
}

/// Ensures the Presenter Companion window opens cleanly (when enabled in settings) after
/// the current borrow of `MediaState` is released.
pub(crate) fn show_presenter_window_deferred(media: &Rc<RefCell<MediaState>>, force: bool) {
    let media_c = Rc::clone(media);
    glib::idle_add_local_once(move || {
        let (pw, allow) = {
            let m = media_c.borrow();
            let still_sharing = m.webrtc_screen_tx.is_some()
                || m.screen_capture.is_some()
                || m.screencast.is_some()
                || m.vbss_video_tx.is_some()
                || m.fake_screen_sharing;
            (
                m.presenter_window.clone(),
                still_sharing && (force || m.settings.presenter_window_on_share),
            )
        };
        if allow && let Some(pw) = pw {
            pw.show(&media_c);
        }
    });
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::collections::VecDeque;

    #[test]
    fn presenter_strip_prioritizes_active_then_recent_speakers_and_caps_count() {
        let cams = vec![
            (0, "Alice"),
            (1, "Bob"),
            (2, "Cara"),
            (3, "Dan"),
            (4, "Eve"),
        ];
        let roster = vec!["Alice", "Bob", "Cara", "Dan", "Eve", "AudioOnly"];
        let recent = VecDeque::from(vec!["Dan".to_string(), "Bob".to_string()]);

        let strip = select_presenter_strip(&cams, &roster, Some("Eve"), &recent, false);
        assert_eq!(strip.video_indices, vec![4, 3, 1, 0]);
        assert_eq!(strip.extra_cameras, 1);
        assert_eq!(strip.primary_avatar, None);
        assert_eq!(strip.audio_chips, vec!["AudioOnly".to_string()]);

        let speaker_only = select_presenter_strip(&cams, &roster, Some("Eve"), &recent, true);
        assert_eq!(speaker_only.video_indices, vec![4]);
        assert_eq!(speaker_only.extra_cameras, 4);
        assert!(speaker_only.audio_chips.is_empty());
    }
}
