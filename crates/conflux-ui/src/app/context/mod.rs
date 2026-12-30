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
#[cfg(any(debug_assertions, feature = "test-harness"))]
use crate::snapshots::SnapshotWidgets;
use crate::stage::rebuild_stage;
use crate::state::{LayoutMode, MediaState, UiMsg};
#[cfg(any(debug_assertions, feature = "test-harness"))]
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

pub(crate) type BreakoutCapsSnapshot = (bool, bool, bool, bool, bool);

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
mod media_lifecycle;
mod session_helpers;
#[cfg(any(debug_assertions, feature = "test-harness"))]
mod test_handles;

pub(crate) use header::{HeaderWidgets, format_shortcut_hint};
pub(crate) use session_helpers::{
    abort_and_clear_session_slots, can_commit_breakout_transition, cleanup_failed_join_forwarder,
    repark_or_leave, validate_breakout_join_url,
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
    pub(crate) active_breakout_rooms: Rc<RefCell<Vec<conflux_core::BreakoutRoom>>>,
    pub(crate) breakout_plan: Rc<RefCell<super::breakout_assign::BreakoutAssignmentPlan>>,
    pub(crate) breakout_room_names: Rc<RefCell<Vec<String>>>,
    pub(crate) breakout_template_ids: Rc<RefCell<Vec<String>>>,
    pub(crate) programmatic_breakout_tpl: Rc<Cell<bool>>,
    pub(crate) active_polls: Arc<Mutex<Option<Arc<dyn PollController>>>>,
    pub(crate) current_poll_id: Rc<RefCell<Option<String>>>,
    pub(crate) chat_recipients: ChatRecipientList,
    pub(crate) can_moderate: Rc<Cell<bool>>,
    pub(crate) can_assign_presenter: Rc<Cell<bool>>,
    pub(crate) can_whiteboard_draw: Rc<Cell<bool>>,
    pub(crate) can_breakout_control: Rc<Cell<bool>>,
    pub(crate) can_breakout_duration: Rc<Cell<bool>>,
    pub(crate) can_breakout_free_join: Rc<Cell<bool>>,
    pub(crate) can_breakout_broadcast: Rc<Cell<bool>>,
    /// Main-room breakout capability snapshot preserved while inside a breakout room so promoted
    /// breakout presenters gain whiteboard/polls/screenshare without losing main-room breakout UI.
    pub(crate) main_room_breakout_caps: Rc<Cell<BreakoutCapsSnapshot>>,
    pub(crate) main_room_self_participant_id: Rc<RefCell<Option<String>>>,
    pub(crate) can_audio: Rc<Cell<bool>>,
    pub(crate) can_video: Rc<Cell<bool>>,
    pub(crate) can_screenshare: Rc<Cell<bool>>,
    pub(crate) main_session_scope: Rc<RefCell<Option<(String, String)>>>,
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
    pub(crate) av_act_task: Arc<std::sync::Mutex<Option<tokio::task::JoinHandle<()>>>>,
    pub(crate) as_init_task: Arc<std::sync::Mutex<Option<tokio::task::JoinHandle<()>>>>,
    pub(crate) pending_leave_task: Arc<std::sync::Mutex<Option<tokio::task::JoinHandle<()>>>>,
    pub(crate) webrtc_start_task: Arc<std::sync::Mutex<Option<tokio::task::JoinHandle<()>>>>,
    pub(crate) webrtc_start_gen: Arc<AtomicU64>,
    pub(crate) screencast_gen: Arc<AtomicU64>,
    pub(crate) portal_session_gen: Arc<AtomicU64>,
    pub(crate) vbss_gen: Arc<AtomicU64>,
    pub(crate) screencast_request_in_flight: Rc<Cell<Option<(u64, u64)>>>,
    pub(crate) session_gen: Arc<AtomicU64>,
    pub(crate) breakout_gen: Arc<AtomicU64>,
    pub(crate) session_sm: RefCell<SessionMachine>,
    pub(crate) latest_presentation: Rc<RefCell<Option<conflux_core::PresentationSlide>>>,
    pub(crate) presentation_render_pending: Rc<Cell<bool>>,
    pub(crate) auto_prejoin_mic: bool,
    pub(crate) device_hotplug_watcher: RefCell<Option<conflux_media::DeviceHotplugWatcher>>,
    pub(crate) programmatic_bg_sync: Rc<Cell<bool>>,
    pub(crate) active_conference_url: Rc<RefCell<Option<String>>>,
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

    /// Single source of truth for Breakouts sidebar phase visibility (Setup vs. Active Rooms)
    /// and protocol-specific moderator controls (duration, free-join, extend, broadcast).
    pub(crate) fn sync_breakout_phase_visibility(&self) {
        let can_ctrl = self.can_breakout_control.get();
        let rooms_empty = self.active_breakout_rooms.borrow().is_empty();
        let show_setup = can_ctrl && rooms_empty;
        let show_active = can_ctrl && !rooms_empty;

        self.meeting.breakout_setup_box.set_visible(show_setup);
        self.meeting
            .breakout_duration_row
            .set_visible(show_setup && self.can_breakout_duration.get());
        self.meeting
            .breakout_free_join_check
            .set_visible(show_setup && self.can_breakout_free_join.get());
        self.meeting.breakout_names_box.set_visible(show_setup);

        self.meeting
            .breakout_active_controls_box
            .set_visible(show_active);
        self.meeting
            .breakout_extend_btn
            .set_visible(show_active && self.can_breakout_duration.get());
        self.meeting
            .breakout_broadcast_row
            .set_visible(show_active && self.can_breakout_broadcast.get());

        // Hide the "No active breakout rooms" placeholder during moderator setup so the setup
        // form and Assign Attendees list stay clean; viewers and active rooms always see the list.
        self.meeting
            .breakouts_list
            .set_visible(!can_ctrl || !rooms_empty);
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
                (m.participant_meta.len(), m.unread_chat_count)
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
            let poll_unread = caps.polls && self.media.borrow().has_unread_poll;
            let (poll_lbl, poll_style) = if poll_unread {
                (format!("{} •", tr("dock.polls")), DockStyle::Unread)
            } else {
                (tr("dock.polls"), DockStyle::Normal)
            };
            set_dock_btn_state(
                &self.meeting.polls_dock_btn,
                "view-list-symbolic",
                &poll_lbl,
                poll_style,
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
        self.meeting
            .pres_more_upload_btn
            .set_visible(caps.whiteboard_draw);
        if !caps.whiteboard_draw {
            self.meeting.wb_draw_toggle_btn.set_active(false);
        }
        self.sync_whiteboard_toolbar_visibility();
        self.can_audio.set(caps.audio);
        self.can_video.set(caps.video);
        self.media.borrow_mut().can_audio = caps.audio;
        self.meeting.mic_btn.set_visible(caps.audio);
        self.meeting.cam_btn.set_visible(caps.video);
        if let Some(ref pw) = self.media.borrow().presenter_window {
            pw.set_audio_visible(caps.audio);
            pw.set_video_visible(caps.video);
        }
        if !caps.audio {
            {
                let mut m = self.media.borrow_mut();
                m.ptt_active = false;
                if let Some(wmic) = m.webrtc_mic.as_ref() {
                    wmic.set_muted(true);
                }
                if let Some(srtp) = m.srtp_audio.as_mut() {
                    srtp.set_muted(true);
                }
                m.webrtc_mic_wanted_muted = true;
                m.sync_webrtc_server_mic_mute();
                m.stop_screen_audio_async(&self.rt);
                if let Some(ref pw) = m.presenter_window {
                    pw.sync_control_states(&m);
                }
            }
            set_dock_btn_state(
                &self.meeting.mic_btn,
                "microphone-disabled-symbolic",
                &tr("dock.muted"),
                DockStyle::Danger,
            );
        }
        if !caps.video {
            let old_cam = {
                let mut m = self.media.borrow_mut();
                m.prejoin_cam_wanted = false;
                let wtx = m.webrtc_video_tx.take();
                if wtx.is_some()
                    && let Some(ref cmd_tx) = m.webrtc_cmd_tx
                {
                    let _ = cmd_tx.try_send(conflux_core::WebRtcMediaCommand::SetCameraActive {
                        active: false,
                        width: 640,
                        height: 480,
                    });
                }
                let stx = m.srtp_video_tx.take();
                let vid = m.video.take();
                if let Some(ref pw) = m.presenter_window {
                    pw.sync_control_states(&m);
                }
                (wtx, stx, vid)
            };
            if old_cam.0.is_some() || old_cam.1.is_some() || old_cam.2.is_some() {
                self.rt.spawn_blocking(move || drop(old_cam));
                self.meeting
                    .local_preview_picture
                    .set_paintable(None::<&gdk::Paintable>);
                self.meeting.local_preview_frame.set_visible(false);
            }
            set_dock_btn_state(
                &self.meeting.cam_btn,
                "camera-disabled-symbolic",
                &tr("dock.camera"),
                DockStyle::Danger,
            );
        }
        self.can_screenshare.set(caps.screenshare);
        if !caps.screenshare {
            let _ = self.stop_local_screen_share();
        }
        self.meeting.share_btn.set_visible(caps.screenshare);
        let reaction_emojis = caps.reaction_emojis();
        if reaction_emojis.is_empty() {
            self.meeting.reactions_btn.popdown();
            self.meeting.reactions_btn.set_visible(false);
            self.rebuild_reaction_buttons(&[]);
        } else {
            self.rebuild_reaction_buttons(reaction_emojis);
            self.meeting.reactions_btn.set_visible(true);
        }
        self.header
            .hide_whiteboard_check
            .set_visible(caps.presentation_view);
        self.meeting
            .breakouts_dock_btn
            .set_visible(caps.breakout_rooms);
        self.can_breakout_control.set(caps.breakout_control);
        self.can_breakout_duration.set(caps.breakout_duration);
        self.can_breakout_free_join.set(caps.breakout_free_join);
        self.can_breakout_broadcast.set(caps.breakout_broadcast);
        if !self.in_breakout_mode.load(Ordering::SeqCst) {
            self.main_room_breakout_caps.set((
                caps.breakout_rooms,
                caps.breakout_control,
                caps.breakout_duration,
                caps.breakout_free_join,
                caps.breakout_broadcast,
            ));
        }
        self.sync_breakout_phase_visibility();
        self.meeting.polls_dock_btn.set_visible(caps.polls);
        if !caps.polls {
            self.media.borrow_mut().has_unread_poll = false;
            self.meeting.more_btn.remove_css_class("dock-btn-unread");
        }
        self.meeting
            .poll_controls_box
            .set_visible(caps.polls && caps.poll_control);
        self.meeting.poll_publish_btn.set_visible(caps.poll_publish);
        self.meeting.poll_cancel_btn.set_visible(caps.poll_cancel);
        if !caps.raise_hand {
            *self.raised_state.borrow_mut() = false;
            self.meeting.local_preview_hand_badge.set_visible(false);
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
            let (local_name, self_pid, muted_set, meta_snap) = {
                let m = self.media.borrow();
                let n = m.local_display_name.trim();
                let ln = if n.is_empty() {
                    self.prejoin.name_entry.text().trim().to_string()
                } else {
                    n.to_string()
                };
                (
                    ln,
                    m.self_participant_id.clone(),
                    m.muted_participants.clone(),
                    m.participant_meta.clone(),
                )
            };
            let mut child = self.meeting.participants_list.first_child();
            while let Some(w) = child {
                let next = w.next_sibling();
                let pid = w.widget_name().to_string();
                if let Some((dname, status_lbl, in_lobby)) = meta_snap.get(&pid)
                    && let Ok(lbr) = w.clone().downcast::<gtk4::ListBoxRow>()
                {
                    let is_muted = muted_set.contains(&pid);
                    let is_self_row = self_pid.as_deref().map_or_else(
                        || dname.trim().eq_ignore_ascii_case(&local_name),
                        |sid| sid == pid.as_str(),
                    );
                    let rw =
                        crate::chat::make_participant_row_with_mute(dname, status_lbl, is_muted);
                    if caps.moderator_controls && !is_self_row {
                        attach_moderator_menu(
                            &rw,
                            &pid,
                            *in_lobby,
                            is_muted,
                            caps.assign_presenter,
                            &self.active_backend,
                            &self.rt,
                            &self.ui_tx,
                            &self.session_gen,
                        );
                    }
                    lbr.set_child(Some(&rw));
                }
                child = next;
            }
        }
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
        self.meeting.local_preview_reaction_badge.set_visible(false);
        self.meeting.local_preview_reaction_badge.set_text("");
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
        self.can_audio.set(true);
        self.can_video.set(true);
        {
            let mut m = self.media.borrow_mut();
            m.can_audio = true;
            m.voted_poll_option = None;
        }
        *self.main_room_self_participant_id.borrow_mut() = None;
        self.meeting.mic_btn.set_visible(true);
        self.meeting.cam_btn.set_visible(true);
        if let Some(ref pw) = self.media.borrow().presenter_window {
            pw.set_audio_visible(true);
            pw.set_video_visible(true);
        }
        self.meeting.pres_more_upload_btn.set_visible(false);
        self.meeting.participants_search.set_text("");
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
        self.meeting.more_btn.remove_css_class("dock-btn-unread");
        self.meeting.chat_new_msgs_btn.set_visible(false);
        self.main_room_breakout_caps
            .set((false, false, false, false, false));
        self.header.show_sidebar_check.set_active(false);
        self.meeting.wb_draw_toggle_btn.set_active(false);
        self.meeting.whiteboard_draw_bar.set_visible(false);
        *self.active_conference_url.borrow_mut() = None;
        let prejoin_url = self.prejoin.url_entry.text().to_string();
        let _ = crate::app::background_rules::apply_for_context(
            self,
            Some(prejoin_url.as_str()),
            None,
            false,
        );
        *self.active_slide_for_draw.borrow_mut() = None;
        self.can_moderate.set(false);
        self.can_assign_presenter.set(false);
        self.can_whiteboard_draw.set(false);
        self.can_breakout_control.set(false);
        self.can_breakout_duration.set(false);
        self.can_breakout_free_join.set(false);
        self.meeting.breakout_duration_row.set_visible(false);
        self.meeting.breakout_free_join_check.set_visible(false);
        self.meeting.breakout_free_join_check.set_active(true);
        self.meeting.breakout_names_box.set_visible(false);
        self.meeting.breakout_template_name_entry.set_text("");
        self.breakout_room_names.borrow_mut().clear();
        self.can_screenshare.set(true);
        *self.main_session_scope.borrow_mut() = None;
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
            m.stage_page = 0;
            m.breakout_active_name = None;
            m.breakout_active_deadline = None;
            m.raised_hands.clear();
            m.muted_participants.clear();
            m.active_reactions.clear();
            m.participant_meta.clear();
            m.self_participant_id = None;
            m.has_unread_poll = false;
            m.unread_chat_count = 0;
            m.first_unread_chat_row = None;
            m.stage_pointer_pressed = false;
            m.strip_drag_pending = false;
            m.pip_drag_active = false;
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
            LayoutMode::StripLeft => self.header.strip_left_btn.set_active(true),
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
        while let Some(child) = self.meeting.breakout_assign_list.first_child() {
            self.meeting.breakout_assign_list.remove(&child);
        }
        self.active_breakout_rooms.borrow_mut().clear();
        self.breakout_plan.borrow_mut().clear();
        self.breakout_room_names.borrow_mut().clear();
        self.can_breakout_control.set(false);
        self.can_breakout_duration.set(false);
        self.can_breakout_free_join.set(false);
        self.can_breakout_broadcast.set(false);
        self.programmatic_breakout_tpl.set(true);
        self.meeting.breakout_template_dropdown.set_selected(0);
        self.meeting
            .breakout_template_duplicate_btn
            .set_sensitive(false);
        self.meeting
            .breakout_template_delete_btn
            .set_sensitive(false);
        self.meeting.breakout_clear_assign_btn.set_visible(false);
        self.meeting.breakout_clear_assign_btn.set_sensitive(false);
        self.meeting.poll_options_expander.set_expanded(false);
        let mut pchild = self.meeting.poll_custom_options_list.first_child();
        let mut pidx = 0usize;
        while let Some(w) = pchild {
            let next = w.next_sibling();
            if pidx >= 2 {
                self.meeting.poll_custom_options_list.remove(&w);
            } else if let Some(lbr) = w.downcast_ref::<gtk4::ListBoxRow>()
                && let Some(hbox) = lbr.child().and_downcast::<GtkBox>()
                && let Some(e) = hbox.first_child().and_downcast::<gtk4::Entry>()
            {
                e.set_text("");
            }
            pidx += 1;
            pchild = next;
        }
        super::polls_composer::sync_poll_composer_ui(self);
        self.meeting
            .poll_start_yn_btn
            .set_label(&tr("polls.start_yn"));
        self.meeting.breakout_template_name_entry.set_text("");
        self.meeting
            .breakout_template_save_btn
            .set_label(&tr("breakouts.template_save"));
        self.meeting.breakout_template_save_btn.set_sensitive(false);
        self.programmatic_breakout_tpl.set(false);
        let (def_rooms, def_mins) = {
            let s = &self.media.borrow().settings;
            (
                s.breakout_default_rooms.clamp(1, 24),
                s.breakout_default_minutes.min(1440),
            )
        };
        self.meeting
            .breakout_room_count_spin
            .set_value(f64::from(def_rooms));
        self.meeting
            .breakout_duration_spin
            .set_value(f64::from(def_mins));
        self.meeting.breakout_free_join_check.set_active(true);
        self.meeting.breakout_names_expander.set_expanded(false);
        while let Some(child) = self.meeting.breakout_names_list.first_child() {
            self.meeting.breakout_names_list.remove(&child);
        }
        self.meeting.breakout_assign_box.set_visible(false);
        self.sync_breakout_phase_visibility();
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
        let av_act_slot = Arc::clone(&self.av_act_task);
        let as_init_slot = Arc::clone(&self.as_init_task);
        let msis_slot = Arc::clone(&self.active_video_msis);
        let labels_slot = Arc::clone(&self.slot_labels);
        self.rt.spawn(async move {
            if !abort_and_clear_session_slots(
                &gen_ref,
                expected_gen,
                &in_br_slot,
                &av_neg_slot,
                &av_act_slot,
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
        let av_act_slot = Arc::clone(&self.av_act_task);
        let as_init_slot = Arc::clone(&self.as_init_task);
        if let Ok(mut g) = av_neg_slot.lock()
            && let Some(h) = g.take()
        {
            h.abort();
        }
        if let Ok(mut g) = av_act_slot.lock()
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
            if let Ok(mut g) = av_act_slot.lock()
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
            let taken_nice = nice_slot.lock().await.take();
            if let Some(nice) = taken_nice {
                let _ = tokio::task::spawn_blocking(move || drop(nice)).await;
            }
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

    /// Programmatically syncs the View menu layout radio button without persisting
    /// `settings.default_layout` or closing unrelated popovers.
    pub(crate) fn sync_layout_radio(&self, mode: LayoutMode) {
        self.programmatic_layout.set(true);
        match mode {
            LayoutMode::Gallery => self.header.gallery_mode_btn.set_active(true),
            LayoutMode::Speaker => self.header.speaker_mode_btn.set_active(true),
            LayoutMode::TopStrip => self.header.top_strip_btn.set_active(true),
            LayoutMode::StripLeft => self.header.strip_left_btn.set_active(true),
            LayoutMode::SideBySide => self.header.side_by_side_btn.set_active(true),
            LayoutMode::Focus => self.header.focus_mode_btn.set_active(true),
        }
        self.programmatic_layout.set(false);
    }
}
