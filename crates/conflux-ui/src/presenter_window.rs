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
                if let Some(w) = win_c.upgrade() {
                    w.set_visible(false);
                }
                if let (Some(mw), Some(m_rc)) = (main_w.upgrade(), media_c.upgrade()) {
                    m_rc.borrow_mut().restore_main_window_if_hidden(&mw);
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
            let main_win_weak = main_window.downgrade();
            let media_c = Rc::downgrade(&media);
            pw.chat_btn.connect_clicked(move |_| {
                on_open_chat();
                if let Some(main_win) = main_win_weak.upgrade() {
                    if let Some(m_rc) = media_c.upgrade() {
                        m_rc.borrow_mut().restore_main_window_if_hidden(&main_win);
                    }
                    main_win.set_visible(true);
                    main_win.present();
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
                    let next = !p.speaker_only.get();
                    p.speaker_only.set(next);
                    p.mode_btn.set_label(&tr(if next {
                        "presenter.mode_speaker"
                    } else {
                        "presenter.mode_strip"
                    }));
                    p.window.set_default_size(256, if next { 218 } else { 482 });
                    let m = media_rc.borrow();
                    p.refresh(&m);
                }
            });
        }
        {
            let pw_c = Rc::downgrade(&pw);
            let main_win_weak = main_window.downgrade();
            let media_c = Rc::downgrade(&media);
            pw.full_window_btn.connect_clicked(move |_| {
                if let Some(p) = pw_c.upgrade() {
                    p.hide();
                }
                if let Some(main_win) = main_win_weak.upgrade() {
                    if let Some(m_rc) = media_c.upgrade() {
                        m_rc.borrow_mut().restore_main_window_if_hidden(&main_win);
                    }
                    main_win.set_visible(true);
                    main_win.present();
                }
            });
        }
        {
            let pw_h = Rc::downgrade(&pw);
            pw.window.connect_hide(move |_| {
                if let Some(p) = pw_h.upgrade() {
                    p.clear_tiles();
                }
            });
        }

        pw
    }

    pub(crate) fn window(&self) -> &Window {
        &self.window
    }

    pub(crate) fn full_window_btn(&self) -> &Button {
        &self.full_window_btn
    }

    pub(crate) fn chat_btn(&self) -> &Button {
        &self.chat_btn
    }

    pub(crate) fn set_chat_visible(&self, visible: bool) {
        self.chat_btn.set_visible(visible);
    }

    pub(crate) fn is_visible(&self) -> bool {
        self.window.is_visible()
    }

    pub(crate) fn tile_count(&self) -> usize {
        self.rendered_tile_count.get()
    }

    pub(crate) fn tiles_box(&self) -> &GtkBox {
        &self.tiles_box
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

    pub(crate) fn show(&self, media: &Rc<RefCell<MediaState>>) {
        {
            let m = media.borrow();
            self.refresh(&m);
        }
        // Present AFTER releasing `MediaState` borrow so synchronous GDK focus-change signals
        // (`window.connect_is_active_notify`) can borrow `media.borrow_mut()` safely (`C1`).
        self.window.present();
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

        // Exclude synthetic/remote screen-share tiles so the presenter sees people's cameras
        let mut cam_tiles: Vec<RemoteTileData> = m
            .remote_tiles
            .iter()
            .filter(|t| !crate::state::is_screen_share_tile(t.ssrc, &t.label))
            .cloned()
            .collect();

        let is_speaking_name = |name: &str| -> bool {
            m.active_speaker_name
                .as_deref()
                .is_some_and(|s| s.eq_ignore_ascii_case(name))
        };
        let raised_names = m.raised_hand_display_names();
        let is_hand_raised =
            |name: &str| -> bool { raised_names.iter().any(|n| n.eq_ignore_ascii_case(name)) };
        // Rank: (0 = currently speaking, 1 = recent speaker by MRU position, 2 = silent)
        let speaker_rank = |name: &str| -> (u8, usize) {
            if is_speaking_name(name) {
                (0, 0)
            } else if let Some(idx) = m
                .recent_speakers
                .iter()
                .position(|r| r.eq_ignore_ascii_case(name))
            {
                (1, idx)
            } else {
                (2, usize::MAX)
            }
        };

        cam_tiles.sort_by_key(|t| speaker_rank(&t.label));

        let speaker_only = self.speaker_only.get();
        let max_video_tiles = if speaker_only { 1 } else { 4 };
        let mut count = 0usize;

        // Audio-only roster participants (deduplicated case-insensitively, ranked by recent speakers)
        let mut audio_only: Vec<String> = m
            .roster_participants
            .iter()
            .filter(|(_, name)| !cam_tiles.iter().any(|t| t.label.eq_ignore_ascii_case(name)))
            .map(|(_, name)| name.clone())
            .collect();
        audio_only.sort_by_key(|n| speaker_rank(n));

        for tile in cam_tiles.iter().take(max_video_tiles) {
            let is_speaking = is_speaking_name(&tile.label);
            let hand_raised = is_hand_raised(&tile.label);
            let card = make_presenter_video_card(tile, is_speaking, hand_raised, speaker_only);
            self.tiles_box.append(&card);
            count += 1;
        }

        if count == 0 && !audio_only.is_empty() {
            let first = &audio_only[0];
            self.tiles_box.append(&make_presenter_avatar_card(
                first,
                is_speaking_name(first),
                is_hand_raised(first),
            ));
            count += 1;
            if !speaker_only {
                for name in audio_only.iter().skip(1).take(3) {
                    self.tiles_box.append(&make_presenter_audio_chip(
                        name,
                        is_speaking_name(name),
                        is_hand_raised(name),
                    ));
                    count += 1;
                }
            }
        } else if !speaker_only && !audio_only.is_empty() {
            for name in audio_only.iter().take(3) {
                self.tiles_box.append(&make_presenter_audio_chip(
                    name,
                    is_speaking_name(name),
                    is_hand_raised(name),
                ));
                count += 1;
            }
        }

        if cam_tiles.len() > max_video_tiles {
            let extra = cam_tiles.len() - max_video_tiles;
            let more_lbl = Label::builder()
                .label(tr_fmt(
                    "presenter.more_on_camera",
                    &[("count", &extra.to_string())],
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
