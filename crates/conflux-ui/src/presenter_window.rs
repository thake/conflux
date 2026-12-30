use crate::i18n::tr;
use crate::presenter_strip::{make_presenter_audio_chip, select_presenter_strip_page};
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
/// can keep watching active speakers and toggle mic/cam/chat/stop.
pub(crate) struct PresenterWindow {
    window: Window,
    title_lbl: Label,
    stage_container: glib::WeakRef<GtkBox>,
    mode_btn: Button,
    full_window_btn: Button,
    speaker_only: Cell<bool>,
    current_page: Cell<usize>,
    total_pages: Cell<usize>,
    pager_box: GtkBox,
    prev_page_btn: Button,
    page_lbl: Label,
    next_page_btn: Button,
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
        let (pw_w, pw_h) = crate::desktop_env::clamp_window_size_to_monitor(268, 628, 240, 420);
        let window = Window::builder()
            .title(tr("presenter.window_title"))
            .default_width(pw_w)
            .default_height(pw_h)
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
            .tooltip_text(tr("presenter.hide_tooltip"))
            .valign(gtk4::Align::Center)
            .focus_on_click(false)
            .css_classes(["presenter-close-btn"])
            .build();
        crate::icons::set_button_portable_icon(&close_btn, "window-close-symbolic");
        close_btn.update_property(&[gtk4::accessible::Property::Label(&tr(
            "presenter.hide_tooltip",
        ))]);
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
        let close_on_left = gtk4::Settings::default()
            .and_then(|s| s.gtk_decoration_layout())
            .is_some_and(|layout| {
                layout
                    .split(':')
                    .next()
                    .is_some_and(|left| left.contains("close"))
            });
        if close_on_left {
            title_bar.append(&close_btn);
        }
        title_bar.append(&live_dot);
        title_bar.append(&title_lbl);
        title_bar.append(&full_window_btn);
        title_bar.append(&mode_btn);
        if !close_on_left {
            title_bar.append(&close_btn);
        }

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

        let make_ctrl = |icon: &str, tip_key: &str, classes: &[&str]| {
            let tip = tr(tip_key);
            let b = Button::builder()
                .tooltip_text(&tip)
                .focus_on_click(false)
                .css_classes(classes)
                .build();
            crate::icons::set_button_portable_icon(&b, icon);
            b.update_property(&[gtk4::accessible::Property::Label(&tip)]);
            b
        };
        let mic_btn = make_ctrl(
            "microphone-disabled-symbolic",
            "dock.mic_tooltip",
            &["presenter-ctrl-btn", "dock-btn-danger"],
        );
        let cam_btn = make_ctrl(
            "camera-disabled-symbolic",
            "dock.camera_tooltip",
            &["presenter-ctrl-btn", "dock-btn-danger"],
        );
        let screen_audio_btn = make_ctrl(
            "audio-volume-high-symbolic",
            "presenter.screen_audio_tooltip",
            &["presenter-ctrl-btn"],
        );
        let chat_inner = GtkBox::builder()
            .orientation(Orientation::Horizontal)
            .spacing(4)
            .halign(gtk4::Align::Center)
            .build();
        let chat_icon =
            crate::icons::make_portable_icon_image_sized("chat-message-new-symbolic", 16);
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
        chat_btn.update_property(&[gtk4::accessible::Property::Label(&tr(
            "presenter.open_chat_tooltip",
        ))]);

        let stop_inner = GtkBox::builder()
            .orientation(Orientation::Horizontal)
            .spacing(4)
            .halign(gtk4::Align::Center)
            .build();
        stop_inner.append(&crate::icons::make_portable_icon_image_sized(
            "media-playback-stop-symbolic",
            16,
        ));
        stop_inner.append(&Label::new(Some(&tr("presenter.stop"))));
        let stop_share_btn = Button::builder()
            .child(&stop_inner)
            .tooltip_text(tr("presenter.stop_tooltip"))
            .focus_on_click(false)
            .css_classes(["presenter-stop-btn"])
            .build();

        let pager_box = GtkBox::builder()
            .orientation(Orientation::Horizontal)
            .spacing(4)
            .halign(gtk4::Align::Center)
            .margin_top(2)
            .margin_bottom(4)
            .visible(false)
            .css_classes(["stage-pager", "stage-pager-compact"])
            .build();
        let prev_tip = tr("stage.prev_page");
        let prev_page_btn = Button::builder()
            .tooltip_text(&prev_tip)
            .sensitive(false)
            .focus_on_click(false)
            .css_classes(["stage-pager-btn"])
            .build();
        crate::icons::set_button_portable_icon(&prev_page_btn, "go-previous-symbolic");
        prev_page_btn.update_property(&[gtk4::accessible::Property::Label(&prev_tip)]);
        let page_lbl = Label::builder()
            .label("1 / 1")
            .css_classes(["stage-pager-label"])
            .build();
        let next_tip = tr("stage.next_page");
        let next_page_btn = Button::builder()
            .tooltip_text(&next_tip)
            .sensitive(false)
            .focus_on_click(false)
            .css_classes(["stage-pager-btn"])
            .build();
        crate::icons::set_button_portable_icon(&next_page_btn, "go-next-symbolic");
        next_page_btn.update_property(&[gtk4::accessible::Property::Label(&next_tip)]);
        pager_box.append(&prev_page_btn);
        pager_box.append(&page_lbl);
        pager_box.append(&next_page_btn);

        controls.append(&mic_btn);
        controls.append(&cam_btn);
        controls.append(&screen_audio_btn);
        controls.append(&chat_btn);
        controls.append(&stop_share_btn);
        footer.append(&controls);

        root.append(&scroll);
        root.append(&pager_box);
        root.append(&footer_sep);
        root.append(&footer);
        window.set_child(Some(&root));

        let pw = Rc::new(Self {
            window,
            title_lbl,
            stage_container: stage_container.downgrade(),
            mode_btn,
            full_window_btn,
            speaker_only: Cell::new(false),
            current_page: Cell::new(0),
            total_pages: Cell::new(1),
            pager_box,
            prev_page_btn,
            page_lbl,
            next_page_btn,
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
                    if !p.screen_audio_btn.is_visible() {
                        return;
                    }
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
                // Restore & present the main window BEFORE opening/scrolling Chat so
                // `chat_scroll` is mapped and measurable when `scroll_chat_on_open` runs.
                if let Some(main_win) = main_win_weak.upgrade() {
                    if let Some(m_rc) = media_c.upgrade() {
                        restore_and_present_main_window(&m_rc, &main_win);
                    } else {
                        main_win.set_visible(true);
                        main_win.present();
                    }
                }
                on_open_chat();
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
                        p.current_page.set(0);
                        p.set_speaker_only(!p.speaker_only.get(), &m);
                    }
                    p.sync_viewports(&media_rc);
                }
            });
        }
        {
            let pw_c = Rc::downgrade(&pw);
            let media_c = Rc::downgrade(&media);
            pw.prev_page_btn.connect_clicked(move |_| {
                if let (Some(p), Some(media_rc)) = (pw_c.upgrade(), media_c.upgrade()) {
                    p.current_page.set(p.current_page.get().saturating_sub(1));
                    {
                        let m = media_rc.borrow();
                        p.refresh(&m);
                    }
                    p.sync_viewports(&media_rc);
                }
            });
        }
        {
            let pw_c = Rc::downgrade(&pw);
            let media_c = Rc::downgrade(&media);
            pw.next_page_btn.connect_clicked(move |_| {
                if let (Some(p), Some(media_rc)) = (pw_c.upgrade(), media_c.upgrade()) {
                    let max_idx = p.total_pages.get().saturating_sub(1);
                    p.current_page.set((p.current_page.get() + 1).min(max_idx));
                    {
                        let m = media_rc.borrow();
                        p.refresh(&m);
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

    pub(crate) fn current_page(&self) -> usize {
        self.current_page.get()
    }

    #[cfg(any(debug_assertions, feature = "test-harness"))]
    pub(crate) fn full_window_btn(&self) -> &Button {
        &self.full_window_btn
    }

    #[cfg(any(debug_assertions, feature = "test-harness"))]
    pub(crate) fn chat_btn(&self) -> &Button {
        &self.chat_btn
    }

    #[cfg(any(debug_assertions, feature = "test-harness"))]
    pub(crate) fn next_page_btn(&self) -> &Button {
        &self.next_page_btn
    }

    #[cfg(any(debug_assertions, feature = "test-harness"))]
    pub(crate) fn page_label_text(&self) -> String {
        self.page_lbl.text().to_string()
    }

    pub(crate) fn set_chat_visible(&self, visible: bool) {
        self.chat_btn.set_visible(visible);
    }

    pub(crate) fn set_audio_visible(&self, visible: bool) {
        self.mic_btn.set_visible(visible);
        self.screen_audio_btn.set_visible(visible);
    }

    pub(crate) fn set_video_visible(&self, visible: bool) {
        self.cam_btn.set_visible(visible);
    }

    pub(crate) fn set_status_notice(&self, text: &str) {
        self.title_lbl.set_tooltip_text(Some(text));
        self.window.set_title(Some(text));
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
        let (pw, ph) = crate::desktop_env::clamp_window_size_to_monitor(
            268,
            if speaker_only { 264 } else { 628 },
            220,
            220,
        );
        self.window.set_default_size(pw, ph);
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
        self.title_lbl.set_tooltip_text(None);
        self.window.set_title(Some(&tr("presenter.window_title")));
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
        crate::icons::set_button_portable_icon(
            &self.mic_btn,
            if mic_muted {
                "microphone-disabled-symbolic"
            } else {
                "audio-input-microphone-symbolic"
            },
        );
        if mic_muted {
            self.mic_btn.add_css_class("dock-btn-danger");
        } else {
            self.mic_btn.remove_css_class("dock-btn-danger");
        }

        let cam_on = m.webrtc_video_tx.is_some() || m.srtp_video_tx.is_some() || m.video.is_some();
        crate::icons::set_button_portable_icon(
            &self.cam_btn,
            if cam_on {
                "camera-web-symbolic"
            } else {
                "camera-disabled-symbolic"
            },
        );
        if cam_on {
            self.cam_btn.remove_css_class("dock-btn-danger");
        } else {
            self.cam_btn.add_css_class("dock-btn-danger");
        }

        let sa_on = m.screen_audio_active;
        crate::icons::set_button_portable_icon(
            &self.screen_audio_btn,
            if sa_on {
                "audio-volume-high-symbolic"
            } else {
                "audio-volume-muted-symbolic"
            },
        );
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
        let strip_plan = select_presenter_strip_page(
            &cam_labels,
            &roster_names,
            m.active_speaker_name.as_deref(),
            &m.recent_speakers,
            speaker_only,
            self.current_page.get(),
            m.settings.max_videos_per_page as usize,
        );
        self.current_page.set(strip_plan.clamped_page);
        self.total_pages.set(strip_plan.total_pages);
        self.page_lbl.set_text(&format!(
            "{} / {}",
            strip_plan.clamped_page + 1,
            strip_plan.total_pages
        ));
        self.prev_page_btn
            .set_sensitive(strip_plan.clamped_page > 0);
        self.next_page_btn
            .set_sensitive(strip_plan.clamped_page + 1 < strip_plan.total_pages);
        self.pager_box.set_visible(strip_plan.total_pages > 1);

        let is_speaking_name = |name: &str| -> bool {
            m.active_speaker_name
                .as_deref()
                .is_some_and(|s| s.eq_ignore_ascii_case(name))
        };
        let raised_names = m.raised_hand_display_names();
        let muted_names = m.muted_display_names();
        let active_reactions = m.active_reaction_map();
        let is_hand_raised =
            |name: &str| -> bool { raised_names.iter().any(|n| n.eq_ignore_ascii_case(name)) };
        let is_muted_name =
            |name: &str| -> bool { muted_names.iter().any(|n| n.eq_ignore_ascii_case(name)) };
        let reaction_for = |name: &str| -> Option<&str> {
            active_reactions
                .get(&name.trim().to_ascii_lowercase())
                .map(String::as_str)
        };

        let mut count = 0usize;
        for tile_idx in &strip_plan.video_indices {
            let tile = &m.remote_tiles[*tile_idx];
            let card = make_presenter_video_card(
                tile,
                is_speaking_name(&tile.label),
                is_muted_name(&tile.label),
                is_hand_raised(&tile.label),
                reaction_for(&tile.label),
                speaker_only,
            );
            self.tiles_box.append(&card);
            count += 1;
        }

        if let Some(ref avatar_name) = strip_plan.primary_avatar {
            self.tiles_box.append(&make_presenter_avatar_card(
                avatar_name,
                is_speaking_name(avatar_name),
                is_muted_name(avatar_name),
                is_hand_raised(avatar_name),
                reaction_for(avatar_name),
            ));
            count += 1;
        }
        for name in &strip_plan.audio_chips {
            self.tiles_box.append(&make_presenter_audio_chip(
                name,
                is_speaking_name(name),
                is_muted_name(name),
                is_hand_raised(name),
                reaction_for(name),
            ));
            count += 1;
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

fn make_presenter_video_card(
    tile: &RemoteTileData,
    is_speaking: bool,
    is_muted: bool,
    hand_raised: bool,
    reaction_emoji: Option<&str>,
    speaker_only: bool,
) -> Overlay {
    let pic = Picture::for_paintable(&tile.paintable);
    pic.set_can_shrink(true);
    pic.set_content_fit(ContentFit::Cover);
    pic.set_hexpand(true);
    pic.set_vexpand(speaker_only);
    pic.set_size_request(236, if speaker_only { 132 } else { 116 });

    let pill =
        crate::stage::tile::make_name_pill(&tile.label, is_muted && !is_speaking, 4, Some(20));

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
    if let Some(badges) = crate::stage::make_status_badges(hand_raised, reaction_emoji, false) {
        card.add_overlay(&badges);
        card.set_measure_overlay(&badges, false);
    }
    card
}

fn make_presenter_avatar_card(
    name: &str,
    is_speaking: bool,
    is_muted: bool,
    hand_raised: bool,
    reaction_emoji: Option<&str>,
) -> Overlay {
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

    let pill = crate::stage::tile::make_name_pill(name, is_muted && !is_speaking, 4, Some(24));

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
    if let Some(badges) = crate::stage::make_status_badges(hand_raised, reaction_emoji, false) {
        card.add_overlay(&badges);
        card.set_measure_overlay(&badges, false);
    }
    card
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
        m.share_placement_gen = m.share_placement_gen.wrapping_add(1);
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
