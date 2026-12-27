use crate::chat::sync_drawer_ui;
#[allow(unused_imports)]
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
#[allow(unused_imports)]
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

mod header;
mod session_helpers;
mod test_handles;

pub(crate) use header::{HeaderWidgets, format_shortcut_hint};
pub(crate) use session_helpers::{
    abort_and_clear_session_slots, can_commit_breakout_transition, cleanup_failed_join_forwarder,
};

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

    pub(crate) sfb_client: Arc<std::sync::Mutex<Option<Arc<tokio::sync::RwLock<MeetingClient>>>>>,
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
    pub(crate) probe_gen: Arc<AtomicU64>,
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
    pub(crate) breakout_gen: Arc<AtomicU64>,
    pub(crate) session_sm: RefCell<SessionMachine>,
    pub(crate) latest_presentation: Rc<RefCell<Option<conflux_core::PresentationSlide>>>,
    pub(crate) presentation_render_pending: Rc<Cell<bool>>,
    pub(crate) auto_prejoin_mic: bool,
}

impl AppContext {
    pub(crate) fn active_sfb_client(&self) -> Option<Arc<tokio::sync::RwLock<MeetingClient>>> {
        self.sfb_client.lock().ok().and_then(|g| g.clone())
    }

    pub(crate) fn set_sfb_client(&self, client: Option<Arc<tokio::sync::RwLock<MeetingClient>>>) {
        if let Ok(mut g) = self.sfb_client.lock() {
            *g = client;
        }
    }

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

    pub(crate) fn sync_drawer(&self, open: bool, page: &str, count: usize, unread: usize) {
        sync_drawer_ui(
            &self.meeting.sidebar,
            &self.meeting.sidebar_stack,
            &self.meeting.sidebar_title,
            &self.meeting.sidebar_dock_btn,
            &self.meeting.people_dock_btn,
            open,
            page,
            count,
            unread,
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
        if let Some(ref pw) = self.media.borrow().presenter_window {
            pw.set_chat_visible(caps.chat);
        }
        let active_tab = self
            .meeting
            .sidebar_stack
            .visible_child_name()
            .map(|s| s.to_string());
        let tab_revoked = matches!(
            (
                active_tab.as_deref(),
                caps.chat,
                caps.breakout_rooms,
                caps.polls
            ),
            (Some("chat"), false, _, _)
                | (Some("breakouts"), _, false, _)
                | (Some("polls"), _, _, false)
        );
        if tab_revoked {
            let (count, unread) = {
                let m = self.media.borrow();
                (m.roster_participants.len(), m.unread_chat_count)
            };
            self.sync_drawer(
                self.header.show_sidebar_check.is_active(),
                "people",
                count,
                unread,
            );
            set_dock_btn_state(
                &self.meeting.breakouts_dock_btn,
                "view-grid-symbolic",
                &tr("dock.rooms"),
                DockStyle::Normal,
            );
            set_dock_btn_state(
                &self.meeting.polls_dock_btn,
                "view-list-symbolic",
                &tr("dock.polls"),
                DockStyle::Normal,
            );
        }
        self.meeting
            .chat_recipient_row
            .set_visible(caps.private_chat);
        if !caps.private_chat {
            let roster = self.media.borrow().roster_participants.clone();
            sync_chat_recipient_dropdown(
                &self.meeting.chat_recipient_dropdown,
                &self.chat_recipients,
                &roster,
                false,
            );
            self.meeting.chat_recipient_dropdown.set_selected(0);
        }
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
            let _ = self.stop_local_screen_share();
        }
        self.meeting.share_btn.set_visible(caps.screenshare);
        if !caps.reactions {
            self.meeting.reactions_btn.popdown();
        }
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
        if !caps.raise_hand {
            *self.raised_state.borrow_mut() = false;
            set_dock_btn_state(
                &self.meeting.raise_hand_btn,
                "conflux-hand-symbolic",
                &tr("dock.raise_hand"),
                DockStyle::Normal,
            );
        }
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
            m.mic_monitor = None;
            m.settings_test_video = None;
            m.srtp_audio = None;
            m.srtp_video_tx = None;
            m.srtp_video_rx = None;
            m.video_tx_port = None;
            m.audio_endpoint = None;
            m.local_audio_ssrc = None;
            m.local_video_ssrc = None;
            m.sdp_version = 0;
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
            m.webrtc_screen_quality = None;
            m.recent_speakers.clear();
            m.restore_main_window_if_hidden(&self.window);
            m.webrtc_simulcast_rids.clear();
            m.webrtc_video_codec = conflux_media::VideoCodec::Vp8;
            m.webrtc_echo_probe = None;
            m.webrtc_screen_audio_mode = conflux_core::ScreenAudioMode::DedicatedTrack;
            m.stop_screen_audio();
            m.webrtc_speaker_dev_tx = None;
            m.webrtc_speaker_muted.store(false, Ordering::Relaxed);
            m.webrtc_audio_rx_packets.store(0, Ordering::Relaxed);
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
            super::vbss::clear_vbss_state(&mut m, &self.rt);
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
        self.meeting.local_preview_hand_badge.set_visible(false);
        self.meeting.local_preview_frame.set_visible(false);
        self.meeting.typing_label.set_visible(false);
        self.meeting.typing_label.set_text("");
        self.prejoin
            .prejoin_mic_test_btn
            .set_label(&tr("prejoin.mic_test"));
        self.prejoin.prejoin_mic_bar.set_fraction(0.0);
        self.settings
            .test_mic_btn
            .set_label(&tr("settings.test_mic"));
        self.settings.mic_level_bar.set_fraction(0.0);
        self.settings
            .test_video_preview
            .set_paintable(None::<&gdk::Paintable>);
        self.settings.test_video_preview.set_visible(false);
        self.settings
            .test_video_btn
            .set_label(&tr("settings.test_video"));
        set_dock_btn_state(
            &self.meeting.mic_btn,
            "microphone-disabled-symbolic",
            &tr("dock.muted"),
            DockStyle::Danger,
        );
        set_dock_btn_state(
            &self.meeting.speaker_btn,
            "audio-volume-high-symbolic",
            &tr("dock.audio"),
            DockStyle::Normal,
        );
        set_dock_btn_state(
            &self.meeting.cam_btn,
            "camera-disabled-symbolic",
            &tr("dock.camera"),
            DockStyle::Danger,
        );
        set_dock_btn_state(
            &self.meeting.share_btn,
            "screen-shared-symbolic",
            &tr("dock.share"),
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
        self.reaction_toast_gen
            .set(self.reaction_toast_gen.get().wrapping_add(1));
        self.meeting.reaction_toast_label.set_visible(false);
        self.meeting.reaction_toast_label.set_text("");
        self.meeting.poll_question_entry.set_text("");
        self.meeting.breakout_broadcast_entry.set_text("");
        *self.raised_state.borrow_mut() = false;
        self.meeting.local_preview_hand_badge.set_visible(false);
        set_dock_btn_state(
            &self.meeting.raise_hand_btn,
            "conflux-hand-symbolic",
            &tr("dock.raise_hand"),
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
        self.set_sfb_client(None);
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
        });
    }

    /// User-initiated leave (Leave Meeting button or Lobby Cancel button).
    /// Reuses `teardown_media` + `cleanup_session_on_exit` so widget resets never drift.
    pub(crate) fn leave_session(&self) {
        self.probe_gen.fetch_add(1, Ordering::SeqCst);
        let _ = self.drive_session(SessionInput::LeaveRequested);
        crate::prejoin_view::clear_join_status(&self.prejoin.join_status);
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
        self.ensure_prejoin_mic_monitor();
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
        });
        if let Ok(mut g) = self.pending_leave_task.lock() {
            *g = Some(leave_handle);
        }
    }

    /// Starts the always-on Pre-Join microphone level monitor whenever on the `"join"` screen.
    pub(crate) fn ensure_prejoin_mic_monitor(&self) {
        if !self.auto_prejoin_mic
            || self.stack.visible_child_name().as_deref() != Some("join")
            || std::env::var("CONFLUX_NO_AUTO_MIC_MONITOR").is_ok()
        {
            return;
        }
        let mut m = self.media.borrow_mut();
        if m.mic_monitor.is_some() {
            return;
        }
        if let Ok(mon) = conflux_media::MicLevelMonitor::new_with_dsp(
            m.selected_mic.as_deref(),
            Arc::clone(&m.audio_dsp),
        ) {
            m.mic_monitor = Some(mon);
        }
    }

    /// Single source of truth for stopping an active local screen share across ALL protocols
    /// (WebRTC, SfB VbSS, SfB Legacy RDP) — invoked from the dock Share button, Minimal Mode Stop,
    /// capability revocation, and external GNOME/Wayland PipeWire termination.
    pub(crate) fn stop_local_screen_share(&self) -> bool {
        let (was_sharing, was_webrtc, cleared_rdp, pw_to_hide) = {
            let mut m = self.media.borrow_mut();
            let active = m.screencast.is_some()
                || m.screen_capture.is_some()
                || m.vbss_video_tx.is_some()
                || m.webrtc_screen_tx.is_some()
                || m.fake_screen_sharing;
            if !active {
                m.restore_main_window_if_hidden(&self.window);
                return false;
            }
            if let Some(h) = m.rdp_task.take() {
                h.abort();
            }
            crate::app::vbss::clear_vbss_state(&mut m, &self.rt);
            let was_webrtc = m.webrtc_cmd_tx.is_some();
            m.stop_screen_audio();
            if was_webrtc {
                m.webrtc_screen_tx = None;
                m.webrtc_screen_quality = None;
                if let Some(ref cmd_tx) = m.webrtc_cmd_tx {
                    let _ =
                        cmd_tx.try_send(conflux_core::WebRtcMediaCommand::SetScreenShareActive {
                            active: false,
                            width: 0,
                            height: 0,
                            has_audio: false,
                        });
                }
            }
            m.screen_capture = None;
            m.screencast = None;
            m.fake_screen_sharing = false;
            let cleared_rdp = if !m.stage_is_whiteboard && m.rdp_active {
                m.rdp_active = false;
                m.screen_popped_out = false;
                m.rdp_resolution = None;
                m.screen_zoom = 1.0;
                true
            } else {
                false
            };
            m.restore_main_window_if_hidden(&self.window);
            (true, was_webrtc, cleared_rdp, m.presenter_window.clone())
        };
        if cleared_rdp {
            self.meeting
                .video_picture
                .set_paintable(None::<&gdk::Paintable>);
            self.header.popout_screen_check.set_active(false);
            crate::stage::sync_popout_window(
                &self.meeting.stage_container,
                &self.meeting.video_picture,
                &self.meeting.local_preview_frame,
                &self.media,
                &self.header.layout_btn,
                &self.header.popout_screen_check,
            );
        }
        if let Some(pw) = pw_to_hide {
            pw.hide();
        }
        self.meeting.presenter_dock_btn.set_visible(false);
        set_dock_btn_state(
            &self.meeting.share_btn,
            "screen-shared-symbolic",
            &tr("dock.share"),
            DockStyle::Normal,
        );
        self.header
            .status_pill
            .set_tooltip_text(Some("Connected to meeting"));
        if !was_webrtc && let Some(client) = self.active_sfb_client() {
            let offer_slot = Arc::clone(&self.app_sharing_offer);
            self.rt.spawn(async move {
                *offer_slot.lock().await = None;
                if let Err(e) = client.read().await.stop_application_sharing().await {
                    tracing::error!(error = %e, "Stop RDP screen sharing failed");
                }
            });
        }
        was_sharing
    }

    /// Applies multi-monitor & auto-hide behavior when starting a local screen share:
    /// - Full-monitor share on the same monitor as Conflux (or single-monitor): hides `main_window`
    ///   (holding the GTK Application alive) so Conflux is not captured, and opens Minimal Mode.
    /// - Full-monitor share while Conflux is already on a different monitor: keeps the full main
    ///   window visible as the 2nd-monitor view (with the Minimal Mode dock toggle ready).
    /// - Window share: keeps `main_window` visible and respects `presenter_window_on_share`.
    pub(crate) fn apply_share_started_window_mode(
        &self,
        is_monitor: bool,
        shared_pos: Option<(i32, i32)>,
        shared_size: Option<(i32, i32)>,
    ) {
        let on_shared_monitor = is_window_on_shared_monitor(&self.window, shared_pos, shared_size);
        if is_monitor && on_shared_monitor {
            {
                let mut m = self.media.borrow_mut();
                m.main_window_hold_guard = Some(self.app.hold());
                m.main_window_hidden_for_share = true;
            }
            self.window.set_visible(false);
            crate::presenter_window::show_presenter_window_deferred(&self.media, true);
        } else if !is_monitor {
            crate::presenter_window::show_presenter_window_deferred(&self.media, false);
        }
    }
}

fn is_window_on_shared_monitor(
    window: &gtk4::ApplicationWindow,
    shared_pos: Option<(i32, i32)>,
    shared_size: Option<(i32, i32)>,
) -> bool {
    let Some(display) = gdk::Display::default() else {
        return true;
    };
    let monitors = display.monitors();
    if monitors.n_items() < 2 {
        return true;
    }
    let Some(surface) = window.surface() else {
        return true;
    };
    let Some(win_mon) = display.monitor_at_surface(&surface) else {
        return true;
    };
    let wg = win_mon.geometry();
    if let Some((px, py)) = shared_pos {
        let (sw, sh) = shared_size.unwrap_or((1, 1));
        let cx = px + sw / 2;
        let cy = py + sh / 2;
        return cx >= wg.x()
            && cx < wg.x() + wg.width()
            && cy >= wg.y()
            && cy < wg.y() + wg.height();
    }
    true
}
