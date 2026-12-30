//! Ephemeral per-meeting UI state with structural **reset-by-drop** semantics and pure
//! dock/badge projection helpers.
//!
//! All state that belongs strictly to an active conference (roster, pending participant popover
//! swaps, polls, remote tiles, pins, unread chat, whiteboard/screen-share flags, typing/reactions)
//! lives inside [`ActiveMeetingState`]. Leaving a call, entering the Waiting Room / Lobby, or
//! switching breakout rooms resets the entire struct atomically via [`ActiveMeetingState::reset`],
//! making stale cross-session state leaks structurally impossible.

use super::{BreakoutTimerEntry, LayoutMode, RemoteTileData};
use std::collections::{HashMap, HashSet, VecDeque};

/// Pure projection of dock unread badges derived from [`ActiveMeetingState`] + capabilities.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) struct MeetingDockProjection {
    pub(crate) lobby_guest_count: usize,
    pub(crate) people_unread: bool,
    pub(crate) polls_unread: bool,
    pub(crate) more_unread: bool,
}

/// Ephemeral per-meeting state owned inside [`super::MediaState`] and atomically reset on
/// Lobby entry, Breakout transitions, and call exit.
pub(crate) struct ActiveMeetingState {
    pub(crate) remote_tiles: Vec<RemoteTileData>,
    pub(crate) roster_participants: Vec<(String, String)>,
    pub(crate) participant_meta: HashMap<String, (String, String, bool)>,
    pub(crate) pending_participant_row_swaps: HashMap<String, gtk4::Box>,
    pub(crate) self_participant_id: Option<String>,
    pub(crate) can_audio: bool,
    pub(crate) has_unread_poll: bool,
    pub(crate) voted_poll_options: Option<(String, Vec<u32>)>,
    /// Layout active before a remote screen share automatically switched Gallery -> Speaker,
    /// restored cleanly once all remote screen shares end (unless the user manually switched).
    pub(crate) layout_before_auto_screenshare: Option<LayoutMode>,
    pub(crate) stage_page: usize,
    pub(crate) pinned_ssrcs: Vec<u32>,
    pub(crate) screen_popped_out: bool,
    pub(crate) stage_content_active: bool,
    pub(crate) fake_screen_sharing: bool,
    pub(crate) unread_chat_count: usize,
    /// Weak reference to the oldest unread `ListBoxRow` appended while Chat was hidden/unmapped.
    pub(crate) first_unread_chat_row: Option<gtk4::glib::WeakRef<gtk4::Widget>>,
    pub(crate) active_speaker_name: Option<String>,
    /// Most-recently-active speakers (MRU front, bounded) so Minimal Presenter Mode keeps recent
    /// speakers visible even between speech bursts.
    pub(crate) recent_speakers: VecDeque<String>,
    pub(crate) connected_since: Option<std::time::Instant>,
    pub(crate) screen_zoom: f64,
    pub(crate) stage_content_resolution: Option<(u32, u32)>,
    pub(crate) ptt_active: bool,
    pub(crate) typing_users: HashMap<String, std::time::Instant>,
    pub(crate) raised_hands: HashSet<String>,
    pub(crate) muted_participants: HashSet<String>,
    /// Active participant reaction badges displayed in the top-left corner of video/avatar tiles.
    /// Keyed by participant ID (or `"name:<lowercased>"` fallback); value is `(display_name, emoji,
    /// expires_at, from_roster)`.
    pub(crate) active_reactions: HashMap<String, (String, String, std::time::Instant, bool)>,
    pub(crate) last_viewport_reports: HashMap<String, (u32, u32, bool, u32)>,
    /// True while a mouse button or touch is currently held down on the stage container.
    pub(crate) stage_pointer_pressed: bool,
    /// True while a filmstrip Paned drag/settle is active (suppresses 1s polling rebuild races).
    pub(crate) strip_drag_pending: bool,
    /// True while the user is actively dragging the Self-View PiP overlay across the stage.
    pub(crate) pip_drag_active: bool,
    pub(crate) stage_is_whiteboard: bool,
    pub(crate) breakout_timers: Vec<BreakoutTimerEntry>,
    pub(crate) breakout_active_name: Option<String>,
    pub(crate) breakout_active_deadline: Option<std::time::Instant>,
    /// True while signaling or media is actively reconnecting (pauses timer overwrites & notification spam).
    pub(crate) is_reconnecting: bool,
    /// Preserves a server-sent disconnect reason (e.g., CMS `removedByHost`) across an immediate `Left`.
    pub(crate) last_disconnect_error: Option<String>,
    /// Prevents repeating the E2EE passphrase-mismatch banner every second.
    pub(crate) e2ee_mismatch_warned: bool,
    pub(crate) last_typing_sent: Option<std::time::Instant>,
    pub(crate) self_speaking_active: bool,
    pub(crate) last_media_detail: String,
    pub(crate) raised_state: bool,
    pub(crate) active_breakout_rooms: Vec<conflux_core::BreakoutRoom>,
    pub(crate) breakout_plan: crate::app::breakout_assign::BreakoutAssignmentPlan,
    pub(crate) breakout_room_names: Vec<String>,
    pub(crate) current_poll_id: Option<String>,
    pub(crate) active_slide_for_draw: Option<conflux_core::PresentationSlide>,
    pub(crate) latest_presentation: Option<conflux_core::PresentationSlide>,
    pub(crate) presentation_render_pending: bool,
    pub(crate) wb_color_idx: usize,
}

impl Default for ActiveMeetingState {
    fn default() -> Self {
        Self {
            remote_tiles: Vec::new(),
            roster_participants: Vec::new(),
            participant_meta: HashMap::new(),
            pending_participant_row_swaps: HashMap::new(),
            self_participant_id: None,
            can_audio: true,
            has_unread_poll: false,
            voted_poll_options: None,
            layout_before_auto_screenshare: None,
            stage_page: 0,
            pinned_ssrcs: Vec::new(),
            screen_popped_out: false,
            stage_content_active: false,
            fake_screen_sharing: false,
            unread_chat_count: 0,
            first_unread_chat_row: None,
            active_speaker_name: None,
            recent_speakers: VecDeque::new(),
            connected_since: None,
            screen_zoom: 1.0,
            stage_content_resolution: None,
            ptt_active: false,
            typing_users: HashMap::new(),
            raised_hands: HashSet::new(),
            muted_participants: HashSet::new(),
            active_reactions: HashMap::new(),
            last_viewport_reports: HashMap::new(),
            stage_pointer_pressed: false,
            strip_drag_pending: false,
            pip_drag_active: false,
            stage_is_whiteboard: false,
            breakout_timers: Vec::new(),
            breakout_active_name: None,
            breakout_active_deadline: None,
            is_reconnecting: false,
            last_disconnect_error: None,
            e2ee_mismatch_warned: false,
            last_typing_sent: None,
            self_speaking_active: false,
            last_media_detail: "Not connected".into(),
            raised_state: false,
            active_breakout_rooms: Vec::new(),
            breakout_plan: crate::app::breakout_assign::BreakoutAssignmentPlan::default(),
            breakout_room_names: Vec::new(),
            current_poll_id: None,
            active_slide_for_draw: None,
            latest_presentation: None,
            presentation_render_pending: false,
            wb_color_idx: 0,
        }
    }
}

impl ActiveMeetingState {
    /// Atomically drops and resets every ephemeral per-meeting field to its clean initial state.
    pub(crate) fn reset(&mut self) {
        *self = Self::default();
    }

    /// Computes dock unread badge projections purely from current meeting state + moderator flag.
    pub(crate) fn dock_projection(&self, can_moderate: bool) -> MeetingDockProjection {
        let lobby_guest_count = self
            .participant_meta
            .values()
            .filter(|(_, _, in_lobby)| *in_lobby)
            .count();
        let people_unread = can_moderate && lobby_guest_count > 0;
        let polls_unread = self.has_unread_poll;
        MeetingDockProjection {
            lobby_guest_count,
            people_unread,
            polls_unread,
            more_unread: people_unread || polls_unread,
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn active_meeting_state_reset_clears_all_ephemeral_fields_atomically() {
        let mut s = ActiveMeetingState::default();
        s.roster_participants.push(("p1".into(), "Alice".into()));
        s.participant_meta
            .insert("p1".into(), ("Alice".into(), "Attendee".into(), true));
        s.self_participant_id = Some("self-1".into());
        s.can_audio = false;
        s.has_unread_poll = true;
        s.voted_poll_options = Some(("poll-1".into(), vec![0, 1]));
        s.layout_before_auto_screenshare = Some(LayoutMode::Gallery);
        s.stage_page = 3;
        s.pinned_ssrcs.push(42);
        s.screen_popped_out = true;
        s.stage_content_active = true;
        s.fake_screen_sharing = true;
        s.unread_chat_count = 7;
        s.active_speaker_name = Some("Alice".into());
        s.recent_speakers.push_back("Alice".into());
        s.connected_since = Some(std::time::Instant::now());
        s.screen_zoom = 2.5;
        s.stage_content_resolution = Some((1920, 1080));
        s.ptt_active = true;
        s.typing_users
            .insert("Alice".into(), std::time::Instant::now());
        s.raised_hands.insert("p1".into());
        s.muted_participants.insert("p1".into());
        s.active_reactions.insert(
            "p1".into(),
            ("Alice".into(), "👍".into(), std::time::Instant::now(), true),
        );
        s.last_viewport_reports
            .insert("0".into(), (640, 360, true, 1));
        s.stage_pointer_pressed = true;
        s.strip_drag_pending = true;
        s.pip_drag_active = true;
        s.stage_is_whiteboard = true;
        s.breakout_active_name = Some("Room 1".into());
        s.breakout_active_deadline = Some(std::time::Instant::now());
        s.is_reconnecting = true;
        s.last_disconnect_error = Some("kicked".into());
        s.e2ee_mismatch_warned = true;
        s.last_typing_sent = Some(std::time::Instant::now());
        s.self_speaking_active = true;
        s.last_media_detail = "LiveKit SFU".into();
        s.raised_state = true;
        s.active_breakout_rooms.push(conflux_core::BreakoutRoom {
            id: "br-1".into(),
            name: "Room 1".into(),
            sequence: 1,
            duration_secs: 300,
            remaining_secs: Some(300),
            is_free_join: true,
            join_url: None,
            participants: Vec::new(),
        });
        s.breakout_plan.set("p1", Some(1));
        s.breakout_room_names.push("Alpha".into());
        s.current_poll_id = Some("poll-1".into());
        s.active_slide_for_draw = Some(conflux_core::PresentationSlide {
            presentation_id: "pr-1".into(),
            page_id: "pg-1".into(),
            presentation_name: "Deck".into(),
            page_num: 1,
            total_pages: 1,
            image_url: None,
            image_bytes: None,
            width: 800.0,
            height: 600.0,
            annotations: Vec::new(),
        });
        s.latest_presentation = s.active_slide_for_draw.clone();
        s.presentation_render_pending = true;
        s.wb_color_idx = 2;

        let proj_before = s.dock_projection(true);
        assert_eq!(proj_before.lobby_guest_count, 1);
        assert!(proj_before.people_unread);
        assert!(proj_before.polls_unread);
        assert!(proj_before.more_unread);

        s.reset();

        assert!(s.roster_participants.is_empty());
        assert!(s.participant_meta.is_empty());
        assert!(s.pending_participant_row_swaps.is_empty());
        assert_eq!(s.self_participant_id, None);
        assert!(s.can_audio);
        assert!(!s.has_unread_poll);
        assert_eq!(s.voted_poll_options, None);
        assert_eq!(s.layout_before_auto_screenshare, None);
        assert_eq!(s.stage_page, 0);
        assert!(s.pinned_ssrcs.is_empty());
        assert!(!s.screen_popped_out);
        assert!(!s.stage_content_active);
        assert!(!s.fake_screen_sharing);
        assert_eq!(s.unread_chat_count, 0);
        assert_eq!(s.active_speaker_name, None);
        assert!(s.recent_speakers.is_empty());
        assert_eq!(s.connected_since, None);
        assert!((s.screen_zoom - 1.0).abs() < f64::EPSILON);
        assert_eq!(s.stage_content_resolution, None);
        assert!(!s.ptt_active);
        assert!(s.typing_users.is_empty());
        assert!(s.raised_hands.is_empty());
        assert!(s.muted_participants.is_empty());
        assert!(s.active_reactions.is_empty());
        assert!(s.last_viewport_reports.is_empty());
        assert!(!s.stage_pointer_pressed);
        assert!(!s.strip_drag_pending);
        assert!(!s.pip_drag_active);
        assert!(!s.stage_is_whiteboard);
        assert_eq!(s.breakout_active_name, None);
        assert_eq!(s.breakout_active_deadline, None);
        assert!(!s.is_reconnecting);
        assert_eq!(s.last_disconnect_error, None);
        assert!(!s.e2ee_mismatch_warned);
        assert_eq!(s.last_typing_sent, None);
        assert!(!s.self_speaking_active);
        assert_eq!(s.last_media_detail, "Not connected");
        assert!(!s.raised_state);
        assert!(s.active_breakout_rooms.is_empty());
        assert!(s.breakout_plan.is_empty());
        assert!(s.breakout_room_names.is_empty());
        assert_eq!(s.current_poll_id, None);
        assert!(s.active_slide_for_draw.is_none());
        assert!(s.latest_presentation.is_none());
        assert!(!s.presentation_render_pending);
        assert_eq!(s.wb_color_idx, 0);

        let proj_after = s.dock_projection(true);
        assert_eq!(proj_after.lobby_guest_count, 0);
        assert!(!proj_after.people_unread);
        assert!(!proj_after.polls_unread);
        assert!(!proj_after.more_unread);
    }

    #[test]
    fn dock_projection_hides_lobby_badge_for_non_moderators_while_keeping_poll_badge() {
        let mut s = ActiveMeetingState::default();
        s.participant_meta
            .insert("g1".into(), ("Guest".into(), "Guest".into(), true));
        s.has_unread_poll = true;

        let non_mod = s.dock_projection(false);
        assert_eq!(non_mod.lobby_guest_count, 1);
        assert!(!non_mod.people_unread);
        assert!(non_mod.polls_unread);
        assert!(non_mod.more_unread);

        s.has_unread_poll = false;
        assert!(!s.dock_projection(false).more_unread);
        assert!(s.dock_projection(true).more_unread);
    }
}
