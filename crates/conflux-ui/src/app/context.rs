use crate::chat::sync_drawer_ui;
use crate::config::{ShortcutSettings, UserSettings};
use crate::i18n::tr;
use crate::meeting_view::MeetingView;
use crate::prejoin_view::{LobbyView, PassphraseMode, PreJoinView, SaveRoomDialog};
use crate::presentation::clear_slide_pixbuf_cache;
use crate::session_machine::{SessionEffect, SessionInput, SessionMachine};
use crate::settings_dialog::SettingsDialog;
use crate::shortcuts::ShortcutAction;
use crate::snapshots::SnapshotWidgets;
use crate::stage::rebuild_stage;
use crate::state::{LayoutMode, MediaState, UiMsg};
use crate::test_harness::TestHarnessHandles;
use crate::theme::{AppearanceMode, DockStyle, StatusKind, set_dock_btn_state, set_header_status};
use crate::ui_helpers::{ChatRecipientList, attach_moderator_menu, sync_chat_recipient_dropdown};
use conflux_core::{BreakoutController, MeetingBackend, PollController};
use conflux_sfb::{AppSharingOffer, MeetingClient, NiceIceSession, SrtpKeyMaterial};
use gtk4::gdk;
use gtk4::glib;
use gtk4::prelude::*;
use gtk4::{
    Application, ApplicationWindow, Box as GtkBox, Button, CheckButton, HeaderBar, Label,
    MenuButton, Orientation, Popover, Separator, Stack,
};
use std::cell::{Cell, RefCell};
use std::collections::HashMap;
use std::rc::Rc;
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use tokio::sync::Mutex;

pub(crate) type SharerFrameSlot = Arc<
    Mutex<
        Option<(
            tokio::sync::mpsc::Receiver<conflux_media::RdpFrame>,
            u16,
            u16,
        )>,
    >,
>;

pub(crate) fn format_shortcut_hint(sc: &ShortcutSettings) -> String {
    format!(
        "Shortcuts: {} Mic · {} Cam · {} Push-to-Talk · {} Fullscreen",
        if sc.toggle_mic.is_empty() {
            "—"
        } else {
            &sc.toggle_mic
        },
        if sc.toggle_camera.is_empty() {
            "—"
        } else {
            &sc.toggle_camera
        },
        if sc.push_to_talk.is_empty() {
            "—"
        } else {
            &sc.push_to_talk
        },
        if sc.toggle_fullscreen.is_empty() {
            "—"
        } else {
            &sc.toggle_fullscreen
        },
    )
}

pub(crate) struct HeaderWidgets {
    pub(crate) devices_btn: Button,
    pub(crate) layout_popover: Popover,
    pub(crate) layout_btn: MenuButton,
    pub(crate) gallery_mode_btn: CheckButton,
    pub(crate) speaker_mode_btn: CheckButton,
    pub(crate) top_strip_btn: CheckButton,
    pub(crate) side_by_side_btn: CheckButton,
    pub(crate) focus_mode_btn: CheckButton,
    pub(crate) hide_self_check: CheckButton,
    pub(crate) hide_non_video_check: CheckButton,
    pub(crate) hide_whiteboard_check: CheckButton,
    pub(crate) show_sidebar_check: CheckButton,
    pub(crate) popout_screen_check: CheckButton,
    pub(crate) fullscreen_check: CheckButton,
    pub(crate) diagnostics_hud_check: CheckButton,
    pub(crate) unpin_btn: Button,
    pub(crate) stats_popover: Popover,
    pub(crate) stats_conn_lbl: Label,
    pub(crate) stats_audio_lbl: Label,
    pub(crate) stats_video_lbl: Label,
    pub(crate) stats_screen_lbl: Label,
    pub(crate) stats_e2ee_lbl: Label,
    pub(crate) stats_keys_lbl: Label,
    pub(crate) status_pill: GtkBox,
    pub(crate) status_dot: GtkBox,
    pub(crate) status_badge: Label,
    pub(crate) protocol_badge: Label,
    pub(crate) e2ee_badge: Label,
}

impl HeaderWidgets {
    pub(crate) fn new(
        header: &HeaderBar,
        loaded_settings: &UserSettings,
        settings_window: &gtk4::Window,
    ) -> Self {
        let devices_btn = Button::builder()
            .icon_name("preferences-system-symbolic")
            .tooltip_text(tr("settings.tooltip"))
            .build();
        devices_btn.update_property(&[gtk4::accessible::Property::Label(&tr("settings.title"))]);
        {
            let sw = settings_window.clone();
            devices_btn.connect_clicked(move |_| {
                sw.present();
            });
        }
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
        let gallery_mode_btn = CheckButton::with_label(&tr("view.opt_gallery"));
        gallery_mode_btn.set_active(true);
        let speaker_mode_btn = CheckButton::builder()
            .label(tr("view.opt_speaker"))
            .group(&gallery_mode_btn)
            .build();
        let top_strip_btn = CheckButton::builder()
            .label(tr("view.opt_top_strip"))
            .group(&gallery_mode_btn)
            .build();
        let side_by_side_btn = CheckButton::builder()
            .label(tr("view.opt_side_by_side"))
            .group(&gallery_mode_btn)
            .build();
        let focus_mode_btn = CheckButton::builder()
            .label(tr("view.opt_focus"))
            .group(&gallery_mode_btn)
            .build();
        let hide_self_check = CheckButton::with_label(&tr("view.hide_self"));
        let hide_non_video_check = CheckButton::with_label(&tr("view.hide_non_video"));
        let hide_whiteboard_check = CheckButton::with_label(&tr("view.hide_whiteboard"));
        let show_sidebar_check = CheckButton::builder()
            .label(tr("view.show_sidebar"))
            .active(true)
            .build();
        let popout_screen_check = CheckButton::with_label(&tr("view.popout_screen"));
        let fullscreen_check = CheckButton::with_label(&tr("view.fullscreen"));
        let diagnostics_hud_check = CheckButton::with_label(&tr("view.diagnostics_hud"));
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
        layout_box.append(&hide_whiteboard_check);
        layout_box.append(&show_sidebar_check);
        layout_box.append(&popout_screen_check);
        layout_box.append(&fullscreen_check);
        layout_box.append(&diagnostics_hud_check);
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
        let stats_audio_lbl = Label::builder().label("Audio: Idle").xalign(0.0).build();
        let stats_video_lbl = Label::builder()
            .label("Video: 0 remote streams")
            .xalign(0.0)
            .build();
        let stats_screen_lbl = Label::builder()
            .label("Screen Share: Inactive")
            .xalign(0.0)
            .build();
        let stats_e2ee_lbl = Label::builder()
            .label(format!("Encryption: {}", tr("hud.e2ee_off")))
            .xalign(0.0)
            .build();
        let stats_keys_lbl = Label::builder()
            .label(format_shortcut_hint(&loaded_settings.shortcuts))
            .css_classes(["dim-label", "chat-time"])
            .xalign(0.0)
            .wrap(true)
            .build();
        stats_box.append(&stats_heading);
        stats_box.append(&stats_conn_lbl);
        stats_box.append(&stats_audio_lbl);
        stats_box.append(&stats_video_lbl);
        stats_box.append(&stats_screen_lbl);
        stats_box.append(&stats_e2ee_lbl);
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
        let protocol_badge = Label::builder()
            .label("")
            .valign(gtk4::Align::Center)
            .visible(false)
            .css_classes(["protocol-badge"])
            .build();
        let e2ee_badge = Label::builder()
            .label(format!("🔒 {}", tr("hud.e2ee_on")))
            .valign(gtk4::Align::Center)
            .visible(false)
            .css_classes(["e2ee-badge"])
            .tooltip_text(tr("prejoin.e2ee_active_hint"))
            .build();
        header.pack_end(&status_menu_btn);
        header.pack_end(&protocol_badge);
        header.pack_end(&e2ee_badge);

        Self {
            devices_btn,
            layout_popover,
            layout_btn,
            gallery_mode_btn,
            speaker_mode_btn,
            top_strip_btn,
            side_by_side_btn,
            focus_mode_btn,
            hide_self_check,
            hide_non_video_check,
            hide_whiteboard_check,
            show_sidebar_check,
            popout_screen_check,
            fullscreen_check,
            diagnostics_hud_check,
            unpin_btn,
            stats_popover,
            stats_conn_lbl,
            stats_audio_lbl,
            stats_video_lbl,
            stats_screen_lbl,
            stats_e2ee_lbl,
            stats_keys_lbl,
            status_pill,
            status_dot,
            status_badge,
            protocol_badge,
            e2ee_badge,
        }
    }
}

/// Shared UI & session context passed as `Rc<AppContext>` across all `app/*` sub-modules.
///
/// Centralizes GTK widgets, protocol backends, generation counters, and lifecycle teardown
/// so event handlers, dock actions, and test harnesses never duplicate teardown logic or
/// clone dozens of loose local variables.
pub(crate) struct AppContext {
    pub(crate) app: Application,
    pub(crate) window: ApplicationWindow,
    pub(crate) stack: Stack,
    pub(crate) rt: Arc<tokio::runtime::Runtime>,
    pub(crate) ui_tx: async_channel::Sender<UiMsg>,
    pub(crate) media: Rc<RefCell<MediaState>>,

    pub(crate) header: HeaderWidgets,
    pub(crate) settings: SettingsDialog,
    pub(crate) prejoin: PreJoinView,
    pub(crate) save_room: SaveRoomDialog,
    pub(crate) lobby: LobbyView,
    pub(crate) meeting: MeetingView,

    pub(crate) active_appearance: Rc<RefCell<AppearanceMode>>,
    pub(crate) active_passphrase_mode: Rc<Cell<PassphraseMode>>,
    pub(crate) join_in_flight: Rc<Cell<bool>>,
    pub(crate) editing_room_id: Rc<RefCell<Option<String>>>,
    pub(crate) capturing_shortcut: Rc<RefCell<Option<ShortcutAction>>>,
    pub(crate) rebuild_rooms_fn: RefCell<Option<Rc<dyn Fn()>>>,

    pub(crate) client: Arc<Mutex<MeetingClient>>,
    pub(crate) active_backend: Arc<Mutex<Option<Box<dyn MeetingBackend>>>>,
    pub(crate) parked_main_backend: Arc<Mutex<Option<Box<dyn MeetingBackend>>>>,
    pub(crate) in_breakout_mode: Arc<AtomicBool>,
    pub(crate) main_event_task: Arc<Mutex<Option<tokio::task::JoinHandle<()>>>>,
    pub(crate) breakout_event_task: Arc<Mutex<Option<tokio::task::JoinHandle<()>>>>,
    pub(crate) raised_state: Rc<RefCell<bool>>,
    pub(crate) programmatic_layout: Rc<Cell<bool>>,
    pub(crate) active_breakouts: Arc<Mutex<Option<Arc<dyn BreakoutController>>>>,
    pub(crate) active_polls: Arc<Mutex<Option<Arc<dyn PollController>>>>,
    pub(crate) current_poll_id: Rc<RefCell<Option<String>>>,
    pub(crate) chat_recipients: ChatRecipientList,
    pub(crate) can_moderate: Rc<Cell<bool>>,
    pub(crate) can_assign_presenter: Rc<Cell<bool>>,
    pub(crate) can_whiteboard_draw: Rc<Cell<bool>>,
    pub(crate) active_slide_for_draw: Rc<RefCell<Option<conflux_core::PresentationSlide>>>,
    pub(crate) wb_color_idx: Rc<Cell<usize>>,
    pub(crate) reaction_toast_gen: Rc<Cell<u64>>,
    pub(crate) nice_ice: Arc<Mutex<Option<NiceIceSession>>>,
    pub(crate) app_sharing_offer: Arc<Mutex<Option<AppSharingOffer>>>,
    pub(crate) sharer_frame_rx: SharerFrameSlot,
    pub(crate) active_video_msis: Arc<Mutex<HashMap<u32, String>>>,
    pub(crate) slot_labels: Arc<Mutex<HashMap<u32, String>>>,
    pub(crate) vsr_task: Arc<Mutex<Option<tokio::task::JoinHandle<()>>>>,
    pub(crate) av_neg_task: Arc<std::sync::Mutex<Option<tokio::task::JoinHandle<()>>>>,
    pub(crate) as_init_task: Arc<std::sync::Mutex<Option<tokio::task::JoinHandle<()>>>>,
    pub(crate) pending_leave_task: Arc<std::sync::Mutex<Option<tokio::task::JoinHandle<()>>>>,
    pub(crate) webrtc_start_task: Arc<std::sync::Mutex<Option<tokio::task::JoinHandle<()>>>>,
    pub(crate) webrtc_start_gen: Arc<AtomicU64>,
    pub(crate) session_gen: Arc<AtomicU64>,
    pub(crate) sfb_active_gen: Arc<AtomicU64>,
    pub(crate) breakout_gen: Arc<AtomicU64>,
    pub(crate) session_sm: RefCell<SessionMachine>,
    pub(crate) latest_presentation: Rc<RefCell<Option<conflux_core::PresentationSlide>>>,
    pub(crate) presentation_render_pending: Rc<Cell<bool>>,
}

impl AppContext {
    pub(crate) fn drive_session(&self, input: SessionInput) -> Vec<SessionEffect> {
        let mut sm = self.session_sm.borrow_mut();
        sm.sync_generations(
            self.session_gen.load(Ordering::SeqCst),
            self.webrtc_start_gen.load(Ordering::SeqCst),
            self.breakout_gen.load(Ordering::SeqCst),
        );
        sm.reduce(input)
    }

    pub(crate) fn rebuild_stage(&self) {
        rebuild_stage(
            &self.meeting.stage_container,
            &self.meeting.video_picture,
            &self.meeting.local_preview_frame,
            &self.media,
            &self.header.layout_btn,
        );
    }

    pub(crate) fn sync_drawer(&self, open: bool, page: &str, unread: usize, count: usize) {
        sync_drawer_ui(
            &self.meeting.sidebar,
            &self.meeting.sidebar_stack,
            &self.meeting.sidebar_title,
            &self.meeting.sidebar_dock_btn,
            &self.meeting.people_dock_btn,
            open,
            page,
            unread,
            count,
        );
    }

    pub(crate) fn rebuild_rooms(&self) {
        if let Some(f) = self.rebuild_rooms_fn.borrow().as_ref().cloned() {
            f();
        }
    }

    pub(crate) fn show_toast(&self, msg: &str, secs: u32) {
        let toast_gen = self.reaction_toast_gen.get().wrapping_add(1);
        self.reaction_toast_gen.set(toast_gen);
        self.meeting.reaction_toast_label.set_text(msg);
        self.meeting.reaction_toast_label.set_visible(true);
        let toast_w = self.meeting.reaction_toast_label.downgrade();
        let gen_ref = Rc::clone(&self.reaction_toast_gen);
        glib::timeout_add_seconds_local_once(secs, move || {
            if gen_ref.get() == toast_gen
                && let Some(lbl) = toast_w.upgrade()
            {
                lbl.set_visible(false);
            }
        });
    }

    /// Single source of truth for applying protocol `Capabilities` to dock buttons,
    /// whiteboard controls, moderator menus, and active local screenshare revocation.
    pub(crate) fn apply_capabilities(
        &self,
        caps: &conflux_core::Capabilities,
        hide_breakout_banner_if_disabled: bool,
    ) {
        self.meeting.sidebar_dock_btn.set_visible(caps.chat);
        if !caps.chat && self.meeting.sidebar_stack.visible_child_name().as_deref() == Some("chat")
        {
            self.meeting.sidebar_stack.set_visible_child_name("people");
            self.meeting.sidebar_title.set_text(&format!(
                "Participants ({})",
                self.media.borrow().roster_participants.len()
            ));
        }
        self.meeting
            .chat_recipient_row
            .set_visible(caps.private_chat);
        self.meeting
            .mod_controls_bar
            .set_visible(caps.moderator_controls);
        let mod_changed = self.can_moderate.replace(caps.moderator_controls)
            != caps.moderator_controls
            || self.can_assign_presenter.replace(caps.assign_presenter) != caps.assign_presenter;
        self.can_whiteboard_draw.set(caps.whiteboard_draw);
        if !caps.whiteboard_draw {
            self.meeting.wb_draw_toggle_btn.set_active(false);
        }
        let (wb_hidden, popped) = {
            let m = self.media.borrow();
            (m.hide_whiteboard, m.screen_popped_out)
        };
        self.meeting.whiteboard_draw_bar.set_visible(
            caps.whiteboard_draw
                && !wb_hidden
                && !popped
                && self.active_slide_for_draw.borrow().is_some(),
        );
        if !caps.screenshare {
            let (stopped_local, cmd_tx_opt, pw_to_hide) = {
                let mut m = self.media.borrow_mut();
                let was_sc = m.screencast.take().is_some();
                let was_vtx = m.webrtc_screen_tx.take().is_some();
                let was_cap = m.screen_capture.take().is_some();
                let was_fake = std::mem::replace(&mut m.fake_screen_sharing, false);
                let was_sharing = was_sc || was_vtx || was_cap || was_fake;
                if was_sharing {
                    m.stop_screen_audio();
                    if was_cap && let Some(h) = m.rdp_task.take() {
                        h.abort();
                    }
                }
                (
                    was_sharing,
                    m.webrtc_cmd_tx.clone(),
                    m.presenter_window.clone(),
                )
            };
            if stopped_local {
                if let Some(cmd_tx) = cmd_tx_opt {
                    let _ =
                        cmd_tx.try_send(conflux_core::WebRtcMediaCommand::SetScreenShareActive {
                            active: false,
                            width: 0,
                            height: 0,
                            has_audio: false,
                        });
                }
                if let Some(pw) = pw_to_hide {
                    pw.hide();
                }
                self.meeting.presenter_dock_btn.set_visible(false);
                set_dock_btn_state(
                    &self.meeting.share_btn,
                    "video-display-symbolic",
                    "Share Screen",
                    DockStyle::Normal,
                );
            }
        }
        self.meeting.share_btn.set_visible(caps.screenshare);
        self.meeting.reactions_btn.set_visible(caps.reactions);
        self.header
            .hide_whiteboard_check
            .set_visible(caps.presentation_view);
        self.meeting
            .breakouts_dock_btn
            .set_visible(caps.breakout_rooms);
        self.meeting
            .breakout_controls_box
            .set_visible(caps.breakout_control);
        self.meeting.polls_dock_btn.set_visible(caps.polls);
        self.meeting
            .poll_controls_box
            .set_visible(caps.polls && caps.poll_control);
        self.meeting.poll_publish_btn.set_visible(caps.poll_publish);
        self.meeting.poll_cancel_btn.set_visible(caps.poll_cancel);
        self.meeting.raise_hand_btn.set_visible(caps.raise_hand);
        if hide_breakout_banner_if_disabled && !caps.breakout_rooms {
            self.meeting.breakout_active_banner.set_visible(false);
        }
        if mod_changed {
            let local_name = {
                let m = self.media.borrow();
                let n = m.local_display_name.trim();
                if n.is_empty() {
                    self.prejoin.name_entry.text().trim().to_string()
                } else {
                    n.to_string()
                }
            };
            let meta_snap = self.media.borrow().participant_meta.clone();
            let mut child = self.meeting.participants_list.first_child();
            while let Some(w) = child {
                let next = w.next_sibling();
                let pid = w.widget_name().to_string();
                if let Some((dname, status_lbl, in_lobby)) = meta_snap.get(&pid)
                    && let Ok(lbr) = w.clone().downcast::<gtk4::ListBoxRow>()
                {
                    let rw = crate::chat::make_participant_row(dname, status_lbl);
                    if caps.moderator_controls && !dname.trim().eq_ignore_ascii_case(&local_name) {
                        attach_moderator_menu(
                            &rw,
                            &pid,
                            *in_lobby,
                            caps.assign_presenter,
                            &self.active_backend,
                            &self.rt,
                            &self.ui_tx,
                        );
                    }
                    lbr.set_child(Some(&rw));
                }
                child = next;
            }
        }
    }

    /// Single source of truth for tearing down live audio, video, screen share, popout,
    /// presenter companion, and screen-sleep inhibition.
    pub(crate) fn teardown_media(&self) {
        let (popout_to_close, pw_to_hide) = {
            self.webrtc_start_gen.fetch_add(1, Ordering::SeqCst);
            if let Ok(mut g) = self.webrtc_start_task.lock()
                && let Some(h) = g.take()
            {
                h.abort();
            }
            let mut m = self.media.borrow_mut();
            m.release_call_inhibit(&self.app);
            m.audio = None;
            m.srtp_audio = None;
            m.srtp_video_tx = None;
            m.srtp_video_rx = None;
            m.video_tx_port = None;
            m.audio_endpoint = None;
            m.sdp_version = 1;
            m.local_srtp_key = SrtpKeyMaterial::generate();
            m.local_video_srtp_key = SrtpKeyMaterial::generate();
            m.remote_tiles.clear();
            m.roster_participants.clear();
            m.participant_meta.clear();
            m.self_participant_id = None;
            m.pinned_ssrcs.clear();
            m.last_viewport_reports.clear();
            m.raised_hands.clear();
            m.video = None;
            m.prejoin_video = None;
            m.mic_monitor = None;
            m.screencast = None;
            m.screen_capture = None;
            m.rdp_active = false;
            m.stage_is_whiteboard = false;
            m.rdp_resolution = None;
            m.screen_zoom = 1.0;
            m.screen_popped_out = false;
            m.fake_screen_sharing = false;
            m.av_started = false;
            m.app_sharing_started = false;
            m.connected_since = None;
            m.breakout_timers.clear();
            m.typing_users.clear();
            m.unread_chat_count = 0;
            m.active_speaker_name = None;
            m.ptt_active = false;
            m.prejoin_cam_wanted = false;
            if let Some(cmd_tx) = m.webrtc_cmd_tx.take() {
                let _ = cmd_tx.try_send(conflux_core::WebRtcMediaCommand::Close);
            }
            m.webrtc_outbound_tx = None;
            m.webrtc_keyframe_flag = None;
            m.webrtc_screen_keyframe_flag = None;
            m.webrtc_quality = None;
            m.webrtc_sfu_subscribed_mask = None;
            m.webrtc_e2ee = None;
            m.srtp_video_quality = None;
            m.webrtc_mic = None;
            m.webrtc_video_tx = None;
            m.webrtc_screen_tx = None;
            m.webrtc_simulcast_rids.clear();
            m.webrtc_video_codec = conflux_media::VideoCodec::Vp8;
            m.webrtc_echo_probe = None;
            m.webrtc_screen_audio_mode = conflux_core::ScreenAudioMode::DedicatedTrack;
            m.stop_screen_audio();
            m.webrtc_speaker_dev_tx = None;
            m.webrtc_speaker_muted.store(false, Ordering::Relaxed);
            m.webrtc_media_started = false;
            m.webrtc_media_pending = false;
            if let Some(h) = m.webrtc_rx_task.take() {
                h.abort();
            }
            if let Some(h) = m.webrtc_speakers_task.take() {
                h.abort();
            }
            if let Some(h) = m.rdp_task.take() {
                h.abort();
            }
            (m.popout_window.take(), m.presenter_window.clone())
        };
        if let Some(pw) = pw_to_hide {
            pw.hide();
        }
        self.meeting.presenter_dock_btn.set_visible(false);
        if let Some(w) = popout_to_close {
            w.set_child(None::<&gtk4::Widget>);
            w.destroy();
        }
        self.meeting
            .video_picture
            .set_paintable(None::<&gdk::Paintable>);
        clear_slide_pixbuf_cache();
        self.meeting
            .local_preview_picture
            .set_paintable(None::<&gdk::Paintable>);
        self.meeting.local_preview_frame.set_visible(false);
        self.meeting.typing_label.set_visible(false);
        self.meeting.typing_label.set_text("");
        set_dock_btn_state(
            &self.meeting.mic_btn,
            "microphone-disabled-symbolic",
            "Muted",
            DockStyle::Danger,
        );
        set_dock_btn_state(
            &self.meeting.speaker_btn,
            "audio-volume-high-symbolic",
            "Audio",
            DockStyle::Normal,
        );
        set_dock_btn_state(
            &self.meeting.cam_btn,
            "camera-disabled-symbolic",
            "Camera",
            DockStyle::Danger,
        );
        set_dock_btn_state(
            &self.meeting.share_btn,
            "screen-shared-symbolic",
            "Share",
            DockStyle::Normal,
        );
        self.rebuild_stage();
    }

    /// Single source of truth for resetting meeting widgets, clearing coupled session
    /// flags, advancing generation counters, and optionally disconnecting active backends.
    pub(crate) fn cleanup_session_on_exit(
        &self,
        disconnect_backends: bool,
        clear_passphrase: bool,
    ) {
        self.join_in_flight.set(false);
        self.prejoin.join_btn.set_sensitive(true);
        self.prejoin.join_btn.set_label(&tr("prejoin.join_now"));
        *self.raised_state.borrow_mut() = false;
        set_dock_btn_state(
            &self.meeting.raise_hand_btn,
            "conflux-hand-symbolic",
            "Raise Hand",
            DockStyle::Normal,
        );
        self.header.protocol_badge.set_visible(false);
        self.header.protocol_badge.set_text("");
        self.header.e2ee_badge.set_visible(false);
        self.header
            .e2ee_badge
            .set_text(&format!("🔒 {}", tr("hud.e2ee_on")));
        self.header
            .e2ee_badge
            .set_tooltip_text(Some(&tr("prejoin.e2ee_active_hint")));
        self.prejoin
            .prejoin_picture
            .set_paintable(None::<&gdk::Paintable>);
        self.prejoin.prejoin_placeholder.set_visible(true);
        set_dock_btn_state(
            &self.prejoin.prejoin_cam_btn,
            "camera-disabled-symbolic",
            &tr("prejoin.camera_off"),
            DockStyle::Danger,
        );
        self.prejoin
            .prejoin_mic_test_btn
            .set_label(&tr("prejoin.mic_test"));
        self.prejoin.prejoin_mic_bar.set_fraction(0.0);
        self.settings
            .test_mic_btn
            .set_label(&tr("settings.test_mic"));
        self.settings.mic_level_bar.set_fraction(0.0);
        self.header.diagnostics_hud_check.set_active(false);
        self.header.fullscreen_check.set_active(false);
        self.header.popout_screen_check.set_active(false);
        *self.current_poll_id.borrow_mut() = None;
        self.meeting.poll_publish_btn.set_sensitive(false);
        self.meeting.poll_publish_btn.set_visible(true);
        self.meeting.poll_cancel_btn.set_sensitive(false);
        self.meeting.poll_cancel_btn.set_visible(true);
        self.meeting.share_btn.set_visible(true);
        self.meeting.chat_buffer.set_text("");
        self.meeting
            .poll_question_label
            .set_text(&tr("polls.no_active"));
        self.meeting
            .poll_status_label
            .set_text(&tr("polls.waiting_hint"));
        while let Some(child) = self.meeting.poll_options_box.first_child() {
            self.meeting.poll_options_box.remove(&child);
        }
        set_dock_btn_state(
            &self.meeting.polls_dock_btn,
            "view-list-symbolic",
            &tr("dock.polls"),
            DockStyle::Normal,
        );
        self.meeting.breakouts_dock_btn.remove_css_class("active");
        self.meeting.polls_dock_btn.remove_css_class("active");
        self.header.show_sidebar_check.set_active(false);
        self.meeting.wb_draw_toggle_btn.set_active(false);
        self.meeting.whiteboard_draw_bar.set_visible(false);
        *self.active_slide_for_draw.borrow_mut() = None;
        self.can_moderate.set(false);
        self.can_assign_presenter.set(false);
        self.can_whiteboard_draw.set(false);
        sync_chat_recipient_dropdown(
            &self.meeting.chat_recipient_dropdown,
            &self.chat_recipients,
            &[],
            false,
        );
        if clear_passphrase {
            conflux_media::set_global_e2ee_passphrase(None);
            self.prejoin.e2ee_entry.set_text("");
        }
        self.sfb_active_gen.store(0, Ordering::SeqCst);
        self.breakout_gen.fetch_add(1, Ordering::SeqCst);
        let restored_layout = {
            let mut m = self.media.borrow_mut();
            m.is_reconnecting = false;
            m.e2ee_mismatch_warned = false;
            m.settings_test_video = None;
            m.prejoin_join_muted = m.settings.join_muted;
            m.layout_mode = LayoutMode::from_key(&m.settings.default_layout);
            m.breakout_active_name = None;
            m.breakout_active_deadline = None;
            m.raised_hands.clear();
            m.participant_meta.clear();
            m.self_participant_id = None;
            m.has_unread_poll = false;
            m.layout_mode
        };
        self.settings
            .test_video_preview
            .set_paintable(None::<&gdk::Paintable>);
        self.settings.test_video_preview.set_visible(false);
        self.settings
            .test_video_btn
            .set_label(&tr("settings.test_video"));
        self.programmatic_layout.set(true);
        match restored_layout {
            LayoutMode::Gallery => self.header.gallery_mode_btn.set_active(true),
            LayoutMode::Speaker => self.header.speaker_mode_btn.set_active(true),
            LayoutMode::TopStrip => self.header.top_strip_btn.set_active(true),
            LayoutMode::SideBySide => self.header.side_by_side_btn.set_active(true),
            LayoutMode::Focus => self.header.focus_mode_btn.set_active(true),
        }
        self.programmatic_layout.set(false);
        self.header.layout_btn.set_label(&restored_layout.label());
        self.sync_drawer(false, "chat", 0, 0);
        while let Some(child) = self.meeting.participants_list.first_child() {
            self.meeting.participants_list.remove(&child);
        }
        while let Some(child) = self.meeting.chat_list.first_child() {
            self.meeting.chat_list.remove(&child);
        }
        while let Some(child) = self.meeting.breakouts_list.first_child() {
            self.meeting.breakouts_list.remove(&child);
        }
        let expected_gen = self.session_gen.fetch_add(1, Ordering::SeqCst) + 1;
        if !disconnect_backends {
            return;
        }
        let gen_ref = Arc::clone(&self.session_gen);
        let active_slot = Arc::clone(&self.active_backend);
        let parked_slot = Arc::clone(&self.parked_main_backend);
        let br_slot = Arc::clone(&self.active_breakouts);
        let polls_slot = Arc::clone(&self.active_polls);
        let br_task_slot = Arc::clone(&self.breakout_event_task);
        let main_task_slot = Arc::clone(&self.main_event_task);
        self.in_breakout_mode.store(false, Ordering::SeqCst);
        let in_br_slot = Arc::clone(&self.in_breakout_mode);
        let nice_slot = Arc::clone(&self.nice_ice);
        let offer_slot = Arc::clone(&self.app_sharing_offer);
        let vsr_slot = Arc::clone(&self.vsr_task);
        let av_neg_slot = Arc::clone(&self.av_neg_task);
        let as_init_slot = Arc::clone(&self.as_init_task);
        let msis_slot = Arc::clone(&self.active_video_msis);
        let labels_slot = Arc::clone(&self.slot_labels);
        let client_slot = Arc::clone(&self.client);
        self.rt.spawn(async move {
            if !abort_and_clear_session_slots(
                &gen_ref,
                expected_gen,
                &in_br_slot,
                &av_neg_slot,
                &as_init_slot,
                &br_task_slot,
                &main_task_slot,
                &vsr_slot,
                &nice_slot,
                &offer_slot,
                &msis_slot,
                &labels_slot,
                &br_slot,
                &polls_slot,
            )
            .await
            {
                return;
            }
            let act_to_leave = {
                let mut guard = active_slot.lock().await;
                if gen_ref.load(Ordering::SeqCst) == expected_gen {
                    guard.take()
                } else {
                    None
                }
            };
            if let Some(mut act) = act_to_leave {
                let _ = act.leave().await;
            }
            let main_to_leave = {
                let mut guard = parked_slot.lock().await;
                if gen_ref.load(Ordering::SeqCst) == expected_gen {
                    guard.take()
                } else {
                    None
                }
            };
            if let Some(mut main_b) = main_to_leave {
                let _ = main_b.leave().await;
            }
            let mut client_guard = client_slot.lock().await;
            if gen_ref.load(Ordering::SeqCst) == expected_gen {
                let _ = client_guard.leave().await;
            }
        });
    }

    /// User-initiated leave (Leave Meeting button or Lobby Cancel button).
    /// Reuses `teardown_media` + `cleanup_session_on_exit` so widget resets never drift.
    pub(crate) fn leave_session(&self) {
        let _ = self.drive_session(SessionInput::LeaveRequested);
        self.prejoin.join_status.set_visible(false);
        self.prejoin.join_status.set_text("");
        self.meeting.breakout_active_banner.set_visible(false);
        *self.latest_presentation.borrow_mut() = None;
        self.teardown_media();
        self.cleanup_session_on_exit(false, true);
        {
            let mut m = self.media.borrow_mut();
            m.last_disconnect_error = None;
            m.last_typing_sent = None;
            m.last_media_detail = "Not connected".into();
        }
        self.stack.set_visible_child_name("join");
        self.header.layout_btn.set_visible(false);
        self.rebuild_rooms();
        set_header_status(
            &self.header.status_pill,
            &self.header.status_dot,
            &self.header.status_badge,
            StatusKind::Off,
            "Ready",
            "Left meeting",
        );
        self.rebuild_stage();

        // Spawn backend disconnect tracked in `pending_leave_task` so an immediate Join
        // can await the old session's leave() before reconnecting.
        let client = Arc::clone(&self.client);
        let backend_slot = Arc::clone(&self.active_backend);
        let parked_slot = Arc::clone(&self.parked_main_backend);
        self.in_breakout_mode.store(false, Ordering::SeqCst);
        let in_br_slot = Arc::clone(&self.in_breakout_mode);
        let main_task_slot = Arc::clone(&self.main_event_task);
        let br_task_slot = Arc::clone(&self.breakout_event_task);
        let breakouts_slot = Arc::clone(&self.active_breakouts);
        let polls_slot = Arc::clone(&self.active_polls);
        let msis = Arc::clone(&self.active_video_msis);
        let nice_slot = Arc::clone(&self.nice_ice);
        let offer_slot = Arc::clone(&self.app_sharing_offer);
        let labels_slot = Arc::clone(&self.slot_labels);
        let vsr_slot = Arc::clone(&self.vsr_task);
        let av_neg_slot = Arc::clone(&self.av_neg_task);
        let as_init_slot = Arc::clone(&self.as_init_task);
        if let Ok(mut g) = av_neg_slot.lock()
            && let Some(h) = g.take()
        {
            h.abort();
        }
        if let Ok(mut g) = as_init_slot.lock()
            && let Some(h) = g.take()
        {
            h.abort();
        }
        let leave_handle = self.rt.spawn(async move {
            in_br_slot.store(false, Ordering::SeqCst);
            if let Ok(mut g) = av_neg_slot.lock()
                && let Some(h) = g.take()
            {
                h.abort();
            }
            if let Some(h) = br_task_slot.lock().await.take() {
                h.abort();
            }
            if let Some(h) = main_task_slot.lock().await.take() {
                h.abort();
            }
            if let Some(h) = vsr_slot.lock().await.take() {
                h.abort();
            }
            *nice_slot.lock().await = None;
            *offer_slot.lock().await = None;
            labels_slot.lock().await.clear();
            msis.lock().await.clear();
            *breakouts_slot.lock().await = None;
            *polls_slot.lock().await = None;
            if let Some(mut b) = backend_slot.lock().await.take() {
                let _ = b.leave().await;
            }
            if let Some(mut main_b) = parked_slot.lock().await.take() {
                let _ = main_b.leave().await;
            }
            let mut guard = client.lock().await;
            let _ = guard.leave().await;
        });
        if let Ok(mut g) = self.pending_leave_task.lock() {
            *g = Some(leave_handle);
        }
    }

    pub(crate) fn to_test_harness_handles(&self) -> TestHarnessHandles {
        let rebuild_rooms = self
            .rebuild_rooms_fn
            .borrow()
            .as_ref()
            .cloned()
            .unwrap_or_else(|| Rc::new(|| {}));
        TestHarnessHandles {
            active_backend: Arc::clone(&self.active_backend),
            active_breakouts: Arc::clone(&self.active_breakouts),
            active_slide_for_draw: Rc::clone(&self.active_slide_for_draw),
            aec_check: self.settings.aec_check.clone(),
            agc_check: self.settings.agc_check.clone(),
            app: self.app.clone(),
            appearance_dropdown: self.settings.appearance_dropdown.clone(),
            bg_off_radio: self.settings.bg_off_radio.clone(),
            bg_office_radio: self.settings.bg_office_radio.clone(),
            bg_soft_radio: self.settings.bg_soft_radio.clone(),
            bg_strong_radio: self.settings.bg_strong_radio.clone(),
            breakout_active_banner: self.meeting.breakout_active_banner.clone(),
            breakout_active_label: self.meeting.breakout_active_label.clone(),
            breakout_broadcast_btn: self.meeting.breakout_broadcast_btn.clone(),
            breakout_broadcast_entry: self.meeting.breakout_broadcast_entry.clone(),
            breakout_close_all_btn: self.meeting.breakout_close_all_btn.clone(),
            breakout_create_btn: self.meeting.breakout_create_btn.clone(),
            breakout_leave_btn: self.meeting.breakout_leave_btn.clone(),
            breakout_room_count_spin: self.meeting.breakout_room_count_spin.clone(),
            breakouts_dock_btn: self.meeting.breakouts_dock_btn.clone(),
            breakouts_list: self.meeting.breakouts_list.clone(),
            cam_btn: self.meeting.cam_btn.clone(),
            capturing_shortcut: Rc::clone(&self.capturing_shortcut),
            chat_buffer: self.meeting.chat_buffer.clone(),
            chat_list: self.meeting.chat_list.clone(),
            chat_recipient_dropdown: self.meeting.chat_recipient_dropdown.clone(),
            chat_recipients: Rc::clone(&self.chat_recipients),
            chat_send_btn: self.meeting.chat_send_btn.clone(),
            controls_wrap: self.meeting.controls_wrap.clone(),
            devices_btn: self.header.devices_btn.clone(),
            diagnostics_hud: self.meeting.diagnostics_hud.clone(),
            diagnostics_hud_check: self.header.diagnostics_hud_check.clone(),
            diagnostics_hud_close_btn: self.meeting.diagnostics_hud_close_btn.clone(),
            e2ee_active_hint: self.prejoin.e2ee_active_hint.clone(),
            e2ee_badge: self.header.e2ee_badge.clone(),
            e2ee_entry: self.prejoin.e2ee_entry.clone(),
            editing_room_id: Rc::clone(&self.editing_room_id),
            first_shortcut_btn: self
                .settings
                .shortcut_buttons
                .first()
                .map(|(_, b)| b.clone()),
            focus_mode_btn: self.header.focus_mode_btn.clone(),
            fullscreen_check: self.header.fullscreen_check.clone(),
            fullscreen_overlay_btn: self.meeting.fullscreen_overlay_btn.clone(),
            gallery_mode_btn: self.header.gallery_mode_btn.clone(),
            hide_self_check: self.header.hide_self_check.clone(),
            hide_whiteboard_check: self.header.hide_whiteboard_check.clone(),
            host_name_hint: self.prejoin.host_name_hint.clone(),
            hw_accel_check: self.settings.hw_accel_check.clone(),
            in_breakout_mode: Arc::clone(&self.in_breakout_mode),
            join_btn: self.prejoin.join_btn.clone(),
            join_in_flight: Rc::clone(&self.join_in_flight),
            join_status: self.prejoin.join_status.clone(),
            lang_dropdown: self.settings.lang_dropdown.clone(),
            lang_restart_hint: self.settings.lang_restart_hint.clone(),
            layout_btn: self.header.layout_btn.clone(),
            leave_btn: self.meeting.leave_btn.clone(),
            link_help_btn: self.prejoin.link_help_btn.clone(),
            lobby_label: self.lobby.lobby_label.clone(),
            local_preview_frame: self.meeting.local_preview_frame.clone(),
            local_preview_picture: self.meeting.local_preview_picture.clone(),
            media: Rc::clone(&self.media),
            mic_btn: self.meeting.mic_btn.clone(),
            mic_level_bar: self.settings.mic_level_bar.clone(),
            name_entry: self.prejoin.name_entry.clone(),
            notif_chat_check: self.settings.notif_chat_check.clone(),
            notif_hand_check: self.settings.notif_hand_check.clone(),
            notif_unfocused_check: self.settings.notif_unfocused_check.clone(),
            ns_dropdown: self.settings.ns_dropdown.clone(),
            parked_main_backend: Arc::clone(&self.parked_main_backend),
            participants_list: self.meeting.participants_list.clone(),
            passphrase_box: self.prejoin.passphrase_box.clone(),
            passphrase_label: self.prejoin.passphrase_label.clone(),
            people_dock_btn: self.meeting.people_dock_btn.clone(),
            poll_cancel_btn: self.meeting.poll_cancel_btn.clone(),
            poll_controls_box: self.meeting.poll_controls_box.clone(),
            poll_options_box: self.meeting.poll_options_box.clone(),
            poll_publish_btn: self.meeting.poll_publish_btn.clone(),
            poll_question_entry: self.meeting.poll_question_entry.clone(),
            poll_start_yn_btn: self.meeting.poll_start_yn_btn.clone(),
            poll_status_label: self.meeting.poll_status_label.clone(),
            polls_dock_btn: self.meeting.polls_dock_btn.clone(),
            popout_screen_check: self.header.popout_screen_check.clone(),
            prejoin_bg_dropdown: self.prejoin.prejoin_bg_dropdown.clone(),
            prejoin_cam_btn: self.prejoin.prejoin_cam_btn.clone(),
            prejoin_mic_bar: self.prejoin.prejoin_mic_bar.clone(),
            prejoin_mic_btn: self.prejoin.prejoin_mic_btn.clone(),
            prejoin_mic_test_btn: self.prejoin.prejoin_mic_test_btn.clone(),
            prejoin_picture: self.prejoin.prejoin_picture.clone(),
            prejoin_placeholder: self.prejoin.prejoin_placeholder.clone(),
            presenter_dock_btn: self.meeting.presenter_dock_btn.clone(),
            probe_btn: self.prejoin.probe_btn.clone(),
            protocol_badge: self.header.protocol_badge.clone(),
            raise_hand_btn: self.meeting.raise_hand_btn.clone(),
            raised_state: Rc::clone(&self.raised_state),
            reaction_toast_label: self.meeting.reaction_toast_label.clone(),
            reactions_btn: self.meeting.reactions_btn.clone(),
            rebuild_rooms,
            rooms_list: self.prejoin.rooms_list.clone(),
            rooms_search_entry: self.prejoin.rooms_search_entry.clone(),
            rt: Arc::clone(&self.rt),
            save_room_btn: self.prejoin.save_room_btn.clone(),
            save_room_dialog_cancel_btn: self.save_room.cancel_btn.clone(),
            save_room_dialog_name_entry: self.save_room.name_entry.clone(),
            save_room_dialog_save_btn: self.save_room.save_btn.clone(),
            save_room_dialog_tags_entry: self.save_room.tags_entry.clone(),
            save_room_dialog_url_entry: self.save_room.url_entry.clone(),
            save_room_dialog_window: self.save_room.window.clone(),
            session_gen: Arc::clone(&self.session_gen),
            settings_br_duration_spin: self.settings.settings_br_duration_spin.clone(),
            settings_br_rooms_spin: self.settings.settings_br_rooms_spin.clone(),
            settings_stack: self.settings.stack.clone(),
            settings_window: self.settings.window.clone(),
            share_btn: self.meeting.share_btn.clone(),
            share_screen_audio_check: self.settings.share_screen_audio_check.clone(),
            shortcuts_reset_btn: self.settings.shortcuts_reset_btn.clone(),
            show_sidebar_check: self.header.show_sidebar_check.clone(),
            side_by_side_btn: self.header.side_by_side_btn.clone(),
            sidebar: self.meeting.sidebar.clone(),
            sidebar_close_btn: self.meeting.sidebar_close_btn.clone(),
            sidebar_dock_btn: self.meeting.sidebar_dock_btn.clone(),
            sidebar_stack: self.meeting.sidebar_stack.clone(),
            simulcast_check: self.settings.simulcast_check.clone(),
            speaker_btn: self.meeting.speaker_btn.clone(),
            speaker_mode_btn: self.header.speaker_mode_btn.clone(),
            stack: self.stack.clone(),
            stage_container: self.meeting.stage_container.clone(),
            stats_keys_lbl: self.header.stats_keys_lbl.clone(),
            stats_popover: self.header.stats_popover.clone(),
            stats_screen_lbl: self.header.stats_screen_lbl.clone(),
            status_badge: self.header.status_badge.clone(),
            status_pill: self.header.status_pill.clone(),
            test_mic_btn: self.settings.test_mic_btn.clone(),
            test_video_btn: self.settings.test_video_btn.clone(),
            test_video_preview: self.settings.test_video_preview.clone(),
            top_strip_btn: self.header.top_strip_btn.clone(),
            typing_label: self.meeting.typing_label.clone(),
            ui_tx: self.ui_tx.clone(),
            url_entry: self.prejoin.url_entry.clone(),
            video_picture: self.meeting.video_picture.clone(),
            wb_draw_toggle_btn: self.meeting.wb_draw_toggle_btn.clone(),
            webrtc_start_gen: Arc::clone(&self.webrtc_start_gen),
            whiteboard_draw_bar: self.meeting.whiteboard_draw_bar.clone(),
            window: self.window.clone(),
        }
    }

    pub(crate) fn to_snapshot_widgets(&self) -> SnapshotWidgets {
        let rebuild_rooms = self
            .rebuild_rooms_fn
            .borrow()
            .as_ref()
            .cloned()
            .unwrap_or_else(|| Rc::new(|| {}));
        SnapshotWidgets {
            window: self.window.clone(),
            settings_window: self.settings.window.clone(),
            settings_stack: self.settings.stack.clone(),
            bg_office_radio: self.settings.bg_office_radio.clone(),
            stack: self.stack.clone(),
            status_pill: self.header.status_pill.clone(),
            status_dot: self.header.status_dot.clone(),
            status_badge: self.header.status_badge.clone(),
            url_entry: self.prejoin.url_entry.clone(),
            name_entry: self.prejoin.name_entry.clone(),
            prejoin_picture: self.prejoin.prejoin_picture.clone(),
            prejoin_placeholder: self.prejoin.prejoin_placeholder.clone(),
            prejoin_cam_btn: self.prejoin.prejoin_cam_btn.clone(),
            prejoin_mic_bar: self.prejoin.prejoin_mic_bar.clone(),
            prejoin_bg_dropdown: self.prejoin.prejoin_bg_dropdown.clone(),
            host_name_hint: self.prejoin.host_name_hint.clone(),
            save_dlg_win: self.save_room.window.clone(),
            save_dlg_name: self.save_room.name_entry.clone(),
            save_dlg_url: self.save_room.url_entry.clone(),
            save_dlg_tags: self.save_room.tags_entry.clone(),
            rebuild_rooms,
            participants_list: self.meeting.participants_list.clone(),
            mod_controls_bar: self.meeting.mod_controls_bar.clone(),
            chat_list: self.meeting.chat_list.clone(),
            chat_recipient_row: self.meeting.chat_recipient_row.clone(),
            typing_label: self.meeting.typing_label.clone(),
            stage_container: self.meeting.stage_container.clone(),
            video_picture: self.meeting.video_picture.clone(),
            local_preview_picture: self.meeting.local_preview_picture.clone(),
            local_preview_frame: self.meeting.local_preview_frame.clone(),
            layout_btn: self.header.layout_btn.clone(),
            gallery_mode_btn: self.header.gallery_mode_btn.clone(),
            speaker_mode_btn: self.header.speaker_mode_btn.clone(),
            top_strip_btn: self.header.top_strip_btn.clone(),
            side_by_side_btn: self.header.side_by_side_btn.clone(),
            focus_mode_btn: self.header.focus_mode_btn.clone(),
            show_sidebar_check: self.header.show_sidebar_check.clone(),
            sidebar: self.meeting.sidebar.clone(),
            sidebar_title: self.meeting.sidebar_title.clone(),
            sidebar_stack: self.meeting.sidebar_stack.clone(),
            chat_dock_btn: self.meeting.sidebar_dock_btn.clone(),
            people_dock_btn: self.meeting.people_dock_btn.clone(),
            mic_btn: self.meeting.mic_btn.clone(),
            cam_btn: self.meeting.cam_btn.clone(),
            raise_hand_btn: self.meeting.raise_hand_btn.clone(),
            reactions_btn: self.meeting.reactions_btn.clone(),
            whiteboard_draw_bar: self.meeting.whiteboard_draw_bar.clone(),
            protocol_badge: self.header.protocol_badge.clone(),
            e2ee_badge: self.header.e2ee_badge.clone(),
            diagnostics_hud_check: self.header.diagnostics_hud_check.clone(),
            diagnostics_hud_body: self.meeting.diagnostics_hud_body.clone(),
            breakouts_dock_btn: self.meeting.breakouts_dock_btn.clone(),
            breakouts_list: self.meeting.breakouts_list.clone(),
            breakout_active_banner: self.meeting.breakout_active_banner.clone(),
            breakout_active_label: self.meeting.breakout_active_label.clone(),
            polls_dock_btn: self.meeting.polls_dock_btn.clone(),
            poll_controls_box: self.meeting.poll_controls_box.clone(),
            poll_question_label: self.meeting.poll_question_label.clone(),
            poll_status_label: self.meeting.poll_status_label.clone(),
            poll_options_box: self.meeting.poll_options_box.clone(),
            media: Rc::clone(&self.media),
            app: self.app.clone(),
        }
    }
}

pub(crate) async fn cleanup_failed_join_forwarder(
    fwd_abort: &tokio::task::AbortHandle,
    main_task_slot: &tokio::sync::Mutex<Option<tokio::task::JoinHandle<()>>>,
    session_gen: &AtomicU64,
    my_gen: u64,
) {
    fwd_abort.abort();
    let mut slot = main_task_slot.lock().await;
    if session_gen.load(Ordering::SeqCst) == my_gen
        && let Some(h) = slot.take()
    {
        h.abort();
    }
}

pub(crate) fn should_forward_sfb_event(
    sfb_active_gen: &AtomicU64,
    session_gen: &AtomicU64,
) -> bool {
    let active = sfb_active_gen.load(Ordering::SeqCst);
    active != 0 && active == session_gen.load(Ordering::SeqCst)
}

pub(crate) fn can_commit_breakout_transition(
    session_gen: &AtomicU64,
    expected_session_gen: u64,
    breakout_gen: &AtomicU64,
    expected_breakout_gen: u64,
) -> bool {
    session_gen.load(Ordering::SeqCst) == expected_session_gen
        && breakout_gen.load(Ordering::SeqCst) == expected_breakout_gen
}

#[allow(clippy::too_many_arguments)]
pub(crate) async fn abort_and_clear_session_slots(
    gen_ref: &AtomicU64,
    expected_gen: u64,
    in_br_slot: &AtomicBool,
    av_neg_slot: &std::sync::Mutex<Option<tokio::task::JoinHandle<()>>>,
    as_init_slot: &std::sync::Mutex<Option<tokio::task::JoinHandle<()>>>,
    br_task_slot: &tokio::sync::Mutex<Option<tokio::task::JoinHandle<()>>>,
    main_task_slot: &tokio::sync::Mutex<Option<tokio::task::JoinHandle<()>>>,
    vsr_slot: &tokio::sync::Mutex<Option<tokio::task::JoinHandle<()>>>,
    nice_slot: &tokio::sync::Mutex<Option<NiceIceSession>>,
    offer_slot: &tokio::sync::Mutex<Option<conflux_sfb::AppSharingOffer>>,
    msis_slot: &tokio::sync::Mutex<HashMap<u32, String>>,
    labels_slot: &tokio::sync::Mutex<HashMap<u32, String>>,
    br_slot: &tokio::sync::Mutex<Option<Arc<dyn BreakoutController>>>,
    polls_slot: &tokio::sync::Mutex<Option<Arc<dyn PollController>>>,
) -> bool {
    let still_owner = || gen_ref.load(Ordering::SeqCst) == expected_gen;
    if !still_owner() {
        return false;
    }
    in_br_slot.store(false, Ordering::SeqCst);
    if let Ok(mut g) = av_neg_slot.lock() {
        if !still_owner() {
            return false;
        }
        if let Some(h) = g.take() {
            h.abort();
        }
    }
    if let Ok(mut g) = as_init_slot.lock() {
        if !still_owner() {
            return false;
        }
        if let Some(h) = g.take() {
            h.abort();
        }
    }
    {
        let mut g = br_task_slot.lock().await;
        if !still_owner() {
            return false;
        }
        if let Some(h) = g.take() {
            h.abort();
        }
    }
    {
        let mut g = main_task_slot.lock().await;
        if !still_owner() {
            return false;
        }
        if let Some(h) = g.take() {
            h.abort();
        }
    }
    {
        let mut g = vsr_slot.lock().await;
        if !still_owner() {
            return false;
        }
        if let Some(h) = g.take() {
            h.abort();
        }
    }
    {
        let mut g = nice_slot.lock().await;
        if !still_owner() {
            return false;
        }
        *g = None;
    }
    {
        let mut g = offer_slot.lock().await;
        if !still_owner() {
            return false;
        }
        *g = None;
    }
    {
        let mut g = msis_slot.lock().await;
        if !still_owner() {
            return false;
        }
        g.clear();
    }
    {
        let mut g = labels_slot.lock().await;
        if !still_owner() {
            return false;
        }
        g.clear();
    }
    {
        let mut g = br_slot.lock().await;
        if !still_owner() {
            return false;
        }
        *g = None;
    }
    {
        let mut g = polls_slot.lock().await;
        if !still_owner() {
            return false;
        }
        *g = None;
    }
    still_owner()
}

pub(crate) fn disarm_sfb_if_owner(sfb_active_gen: &AtomicU64, my_gen: u64) {
    let _ = sfb_active_gen.compare_exchange(my_gen, 0, Ordering::SeqCst, Ordering::SeqCst);
}

#[cfg(test)]
mod r18_tests {
    use super::{
        abort_and_clear_session_slots, can_commit_breakout_transition,
        cleanup_failed_join_forwarder, disarm_sfb_if_owner, should_forward_sfb_event,
    };
    use std::collections::HashMap;
    use std::sync::Arc;
    use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};

    #[tokio::test]
    async fn r18_3_stale_join_error_cleanup_must_not_abort_newer_forwarder() {
        let session_gen = AtomicU64::new(1);
        let main_task_slot: tokio::sync::Mutex<Option<tokio::task::JoinHandle<()>>> =
            tokio::sync::Mutex::new(None);

        let fwd1 = tokio::spawn(std::future::pending::<()>());
        let fwd1_abort = fwd1.abort_handle();
        *main_task_slot.lock().await = Some(fwd1);

        session_gen.store(2, Ordering::SeqCst);
        let fwd2 = tokio::spawn(std::future::pending::<()>());
        let fwd2_abort = fwd2.abort_handle();
        if let Some(prev) = main_task_slot.lock().await.replace(fwd2) {
            prev.abort();
        }

        cleanup_failed_join_forwarder(&fwd1_abort, &main_task_slot, &session_gen, 1).await;
        tokio::task::yield_now().await;

        let slot = main_task_slot.lock().await;
        let still_present = slot.is_some();
        let still_alive = slot.as_ref().is_some_and(|h| !h.is_finished());
        drop(slot);
        fwd2_abort.abort();

        assert!(
            still_present && still_alive,
            "R18.3: stale Join #1 error cleanup stole/aborted Join #2's active forwarder (present={still_present}, alive={still_alive})"
        );
    }

    #[test]
    fn r19_2_sfb_forwarder_drops_stale_events_after_leave_or_new_join() {
        let session_gen = AtomicU64::new(2);
        let sfb_active_gen = AtomicU64::new(0);
        assert!(
            !should_forward_sfb_event(&sfb_active_gen, &session_gen),
            "R19.2b: SfB forwarder must drop events when no SfB session is active (sfb_active_gen=0)"
        );
        sfb_active_gen.store(1, Ordering::SeqCst);
        assert!(
            !should_forward_sfb_event(&sfb_active_gen, &session_gen),
            "R19.2b: SfB forwarder must drop stale events from superseded SfB generation (1 != 2)"
        );
        sfb_active_gen.store(2, Ordering::SeqCst);
        assert!(
            should_forward_sfb_event(&sfb_active_gen, &session_gen),
            "R19.2b: SfB forwarder must allow events for active SfB generation (2 == 2)"
        );
    }

    #[test]
    fn r19_3_stale_breakout_join_must_not_commit_after_return_to_main_room() {
        let session_gen = AtomicU64::new(1);
        let breakout_gen = AtomicU64::new(1);
        assert!(can_commit_breakout_transition(
            &session_gen,
            1,
            &breakout_gen,
            1
        ));
        breakout_gen.fetch_add(1, Ordering::SeqCst);
        assert!(
            !can_commit_breakout_transition(&session_gen, 1, &breakout_gen, 1),
            "R19.3: abandoned SwitchToBreakoutRoom(br_gen=1) must NOT commit over ReturnToMainRoom(br_gen=2)"
        );
    }

    #[test]
    fn r20_3_superseded_sfb_disarm_must_not_zero_newer_session() {
        let session_gen = AtomicU64::new(2);
        let sfb_active_gen = AtomicU64::new(2);
        disarm_sfb_if_owner(&sfb_active_gen, 1);
        assert!(
            should_forward_sfb_event(&sfb_active_gen, &session_gen),
            "R20.3: superseded Session #1 disarming sfb_active_gen must NOT zero Session #2's active generation"
        );
        disarm_sfb_if_owner(&sfb_active_gen, 2);
        assert!(
            !should_forward_sfb_event(&sfb_active_gen, &session_gen),
            "R20.3: owning Session #2 disarming sfb_active_gen must clear it"
        );
    }

    #[tokio::test]
    async fn r21_3_cleanup_session_on_exit_must_not_abort_newer_session_slots() {
        let session_gen = Arc::new(AtomicU64::new(1));
        let in_br = Arc::new(AtomicBool::new(false));
        let av_neg = Arc::new(std::sync::Mutex::new(None));
        let as_init = Arc::new(std::sync::Mutex::new(None));
        let br_task = Arc::new(tokio::sync::Mutex::new(None));
        let main_task = Arc::new(tokio::sync::Mutex::new(None));
        let vsr_task = Arc::new(tokio::sync::Mutex::new(None));
        let nice_slot = Arc::new(tokio::sync::Mutex::new(None));
        let offer_slot = Arc::new(tokio::sync::Mutex::new(None));
        let msis_slot = Arc::new(tokio::sync::Mutex::new(HashMap::new()));
        let labels_slot = Arc::new(tokio::sync::Mutex::new(HashMap::new()));
        let br_slot = Arc::new(tokio::sync::Mutex::new(None));
        let polls_slot = Arc::new(tokio::sync::Mutex::new(None));

        let hold_br = br_task.lock().await;
        let cleanup_fut = tokio::spawn({
            let gen_c = Arc::clone(&session_gen);
            let in_br_c = Arc::clone(&in_br);
            let av_c = Arc::clone(&av_neg);
            let as_c = Arc::clone(&as_init);
            let br_t_c = Arc::clone(&br_task);
            let main_t_c = Arc::clone(&main_task);
            let vsr_c = Arc::clone(&vsr_task);
            let nice_c = Arc::clone(&nice_slot);
            let offer_c = Arc::clone(&offer_slot);
            let msis_c = Arc::clone(&msis_slot);
            let labels_c = Arc::clone(&labels_slot);
            let br_s_c = Arc::clone(&br_slot);
            let polls_c = Arc::clone(&polls_slot);
            async move {
                abort_and_clear_session_slots(
                    &gen_c, 1, &in_br_c, &av_c, &as_c, &br_t_c, &main_t_c, &vsr_c, &nice_c,
                    &offer_c, &msis_c, &labels_c, &br_s_c, &polls_c,
                )
                .await
            }
        });
        tokio::task::yield_now().await;

        session_gen.store(2, Ordering::SeqCst);
        let fwd2 = tokio::spawn(std::future::pending::<()>());
        let fwd2_abort = fwd2.abort_handle();
        *main_task.lock().await = Some(fwd2);

        drop(hold_br);
        let _ = cleanup_fut.await;
        tokio::task::yield_now().await;

        let slot = main_task.lock().await;
        let still_present = slot.is_some();
        let still_alive = slot.as_ref().is_some_and(|h| !h.is_finished());
        drop(slot);
        fwd2_abort.abort();

        assert!(
            still_present && still_alive,
            "R21.3: delayed cleanup_session_on_exit aborted Session #2's main_task forwarder (present={still_present}, alive={still_alive})"
        );
    }
}
