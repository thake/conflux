#![allow(unused_imports)]
use super::context::{
    AppContext, can_commit_breakout_transition, cleanup_failed_join_forwarder, format_shortcut_hint,
};
use crate::chat::{
    MAX_CHAT_ROWS, append_chat_row_capped, make_chat_bubble, make_system_divider, sync_drawer_ui,
    update_typing_label,
};
use crate::config::{
    NotificationSettings, UserSettings, extract_host_key, parse_tags, redact_url_secrets,
    suggest_room_name,
};
use crate::i18n::{tr, tr_fmt};
use crate::prejoin_view::{
    PassphraseMode, RoomListAction, append_passcode_to_url, detect_url_passphrase_mode,
    error_requests_passcode, extract_url_e2ee_secret, normalize_meeting_url,
    refresh_recent_meetings_popover, refresh_rooms_list,
};
use crate::presentation::{clear_slide_pixbuf_cache, render_presentation_slide_texture};
use crate::registry::default_registry;
use crate::shortcuts::{
    ShortcutAction, assign_binding_resolving_conflicts, format_binding, matches_binding,
    matches_key_only,
};
use crate::stage::{rebuild_stage, sync_popout_window};
use crate::state::{
    BreakoutTimerEntry, LayoutMode, UiMsg, format_breakout_countdown,
    hot_switch_audio_devices_selective, hot_switch_camera_device,
};
use crate::theme::{
    DockStyle, StatusKind, apply_appearance, set_dock_btn_state, set_header_status,
    set_self_pip_speaking,
};
use crate::ui_helpers::{
    DEPARTED_RECIPIENT_SENTINEL, attach_moderator_menu, dispatch_notification,
    format_compact_protocol_badge, format_participant_status_label, sync_chat_recipient_dropdown,
};
use conflux_core::{ConferenceEvent, ConferenceState, CreateBreakoutRoomsRequest};
use conflux_media::{
    AudioPipeline, BackgroundEffect, BackgroundPreset, MicLevelMonitor, NotificationSound,
    VideoPipeline, VideoSource, WebRtcAudioPlayer, WebRtcMicSender, WebRtcVideoDecoderTile,
    WebRtcVideoSender, play_sound_cue, play_test_chime, request_wayland_screencast,
};
use conflux_sfb::{AppSharingRole, MeetingEvent, MeetingState, NiceIceSession, SrtpKeyMaterial};
use conflux_sfb::{
    SharerFrameSource, activate_av_bridges, renegotiate_av_video_rw, run_appsharing_session,
    start_av_negotiation_rw,
};
use conflux_sfb_media::{
    MultiStreamVideoReceiver, RdpFrame, RemoteVideoStream, ScreenCaptureSource, SrtpAudioTransport,
    SrtpEndpointConfig, SrtpVideoSender,
};
use gtk4::gdk;
use gtk4::gio;
use gtk4::glib;
use gtk4::prelude::*;
use gtk4::{Box as GtkBox, Button, CheckButton, EventControllerKey, Label, Orientation};
use std::cell::RefCell;
use std::rc::Rc;
use std::sync::Arc;
use tracing::{error, info};

pub(crate) mod collaboration;
mod participants_media;
mod screen_share;
mod sfb_media;
mod state_changed;

pub(crate) fn handle_conference_event(ctx: &Rc<AppContext>, ev: ConferenceEvent) {
    match ev {
        ConferenceEvent::StateChanged(st) => state_changed::handle_state_changed(ctx, st),
        ConferenceEvent::ChatReceived(_)
        | ConferenceEvent::ReactionReceived { .. }
        | ConferenceEvent::TypingStatus { .. }
        | ConferenceEvent::PresentationUpdated(_)
        | ConferenceEvent::PresentationCleared
        | ConferenceEvent::BreakoutRoomsUpdated(_)
        | ConferenceEvent::BreakoutRoomJoined { .. }
        | ConferenceEvent::BreakoutRoomLeft
        | ConferenceEvent::BreakoutRoomMoveRequested { .. }
        | ConferenceEvent::PollUpdated(_)
        | ConferenceEvent::CapabilitiesChanged(_) => {
            collaboration::handle_collaboration(ctx, ev);
        }
        other => {
            let is_participant_updated = matches!(other, ConferenceEvent::ParticipantUpdated(_));
            let is_roster_ev = matches!(
                other,
                ConferenceEvent::ParticipantJoined(_)
                    | ConferenceEvent::ParticipantUpdated(_)
                    | ConferenceEvent::ParticipantLeft { .. }
                    | ConferenceEvent::SelfParticipantId(_)
            );
            let prev_roster = if is_participant_updated && ctx.can_breakout_control.get() {
                Some(ctx.media.borrow().roster_participants.clone())
            } else {
                None
            };
            participants_media::handle_participants_media(ctx, other);
            if is_roster_ev && ctx.can_breakout_control.get() {
                let roster_changed =
                    prev_roster.is_none_or(|prev| prev != ctx.media.borrow().roster_participants);
                if roster_changed {
                    super::breakout_assign::rebuild_breakout_assignment_panel(ctx);
                }
            }
        }
    }
}
