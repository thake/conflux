//! Jitsi Meet (XMPP/MUC + Jingle + JVB WebRTC) adapter implementing [`MeetingProvider`],
//! [`MeetingBackend`], and [`ModeratorController`].

use crate::{
    JITSI_LOCAL_SCREEN_MID, JingleSsrc, JingleSsrcGroup, JingleStanza, JitsiBreakoutRoom,
    JitsiClient, JitsiEvent, JitsiMeetingUrl, JitsiParticipant, JitsiPoll, JitsiState,
    UnifiedPlanRemoteTrack, build_colibri_receiver_constraints, build_jingle_source_stanza,
    extract_sdp_section_ssrcs, jingle_to_unified_plan_sdp_full, parse_colibri_dominant_speaker,
    parse_colibri_sender_constraints, sdp_answer_to_jingle_accept,
};
use async_trait::async_trait;
use conflux_core::protocol::{
    BackendProbeReport, BreakoutController, BreakoutJoinTarget, BreakoutParticipant, BreakoutRoom,
    Capabilities, ConferenceChatMessage, ConferenceEvent, ConferenceMediaBridge,
    ConferenceParticipant, ConferencePoll, ConferenceRole, ConferenceState, CoreError, CoreResult,
    CreateBreakoutRoomsRequest, MeetingBackend, MeetingProvider, ModeratorController,
    PollController, PollOption, ScreenAudioMode, WebRtcMediaCommand,
};
use conflux_core::resilience::ResilientOutboundPump;
use conflux_rtc::VideoCodec;
use conflux_rtc::webrtc::{WebRtcHandle, WebRtcInboundSample, WebRtcMediaKind, WebRtcPeer};
use conflux_rtc::{
    AdaptiveBitrateConfig, AdaptiveVideoQuality, SIMULCAST_MASK_ALL, SIMULCAST_MASK_F,
    SIMULCAST_MASK_H, SIMULCAST_MASK_Q,
};
use std::collections::HashMap;
use std::net::{IpAddr, Ipv4Addr, SocketAddr};
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, AtomicU8, Ordering};
use tokio::sync::{Mutex, broadcast, mpsc};
use tracing::{info, warn};

pub fn jitsi_capabilities(is_moderator: bool) -> Capabilities {
    Capabilities {
        audio: true,
        video: true,
        screenshare: true,
        share_screen_audio: true,
        chat: true,
        private_chat: true,
        typing_indicator: false,
        breakout_rooms: true,
        breakout_control: is_moderator,
        breakout_duration: false,
        breakout_free_join: false,
        breakout_broadcast: false,
        presentation_view: false,
        whiteboard_draw: false,
        raise_hand: true,
        reactions: true,
        reaction_palette: conflux_core::protocol::ReactionPalette::Jitsi,
        polls: true,
        poll_control: true,
        poll_publish: false,
        poll_cancel: false,
        moderator_controls: is_moderator,
        assign_presenter: false,
    }
}

pub struct JitsiProvider;

impl MeetingProvider for JitsiProvider {
    fn protocol_id(&self) -> &'static str {
        "jitsi"
    }

    fn display_name(&self) -> &'static str {
        "Jitsi Meet"
    }

    fn capabilities(&self) -> Capabilities {
        jitsi_capabilities(true)
    }

    fn owns_custom_scheme(&self, raw_url: &str) -> bool {
        let lower = raw_url.trim().to_ascii_lowercase();
        lower.starts_with("jitsi://") || lower.starts_with("org.jitsi.meet://")
    }

    fn matches_url(&self, url: &str) -> u8 {
        JitsiMeetingUrl::match_score(url)
    }

    fn url_requests_e2ee(&self, raw_url: &str) -> bool {
        let lower = raw_url.to_ascii_lowercase();
        conflux_common::has_generic_e2ee_url_flag(raw_url)
            || (lower.contains("config.e2ee")
                && !lower.contains("config.e2ee=false")
                && !lower.contains("config.e2ee=0")
                && !lower.contains("config.e2eeenabled=false")
                && !lower.contains("config.e2eeenabled=0")
                && !lower.contains("config.e2ee.enabled=false")
                && !lower.contains("config.e2ee.enabled=0"))
    }

    fn error_requests_passcode(&self, err: &str) -> bool {
        err.to_ascii_lowercase().contains("room password")
    }

    fn create_backend(&self) -> CoreResult<Box<dyn MeetingBackend>> {
        Ok(Box::new(JitsiBackend::new()?))
    }
}

struct JitsiModeratorAdapter {
    client: JitsiClient,
}

#[async_trait]
impl ModeratorController for JitsiModeratorAdapter {
    async fn mute_participant(&self, user_id: &str, muted: bool) -> CoreResult<()> {
        self.client
            .mute_participant(user_id, muted)
            .await
            .map_err(|e| CoreError::Protocol(e.to_string()))
    }

    async fn mute_all(&self, except_presenters: bool) -> CoreResult<()> {
        let local_nick = self.client.local_nick().await;
        let participants = self.client.participants().await;
        let mut first_err: Option<CoreError> = None;
        for p in participants {
            if p.nick == local_nick || (except_presenters && p.is_moderator) {
                continue;
            }
            if let Err(e) = self.client.mute_participant(&p.nick, true).await
                && first_err.is_none()
            {
                first_err = Some(CoreError::Protocol(e.to_string()));
            }
        }
        if let Some(err) = first_err {
            return Err(err);
        }
        Ok(())
    }

    async fn admit_guest(&self, user_id: &str, allow: bool) -> CoreResult<()> {
        self.client
            .admit_lobby_guest(user_id, allow)
            .await
            .map_err(|e| CoreError::Protocol(e.to_string()))
    }

    async fn kick_participant(&self, user_id: &str) -> CoreResult<()> {
        self.client
            .kick_participant(user_id)
            .await
            .map_err(|e| CoreError::Protocol(e.to_string()))
    }

    async fn assign_presenter(&self, _user_id: &str) -> CoreResult<()> {
        Err(CoreError::UnsupportedCapability {
            backend: "jitsi",
            capability: "assign_presenter",
        })
    }
}

struct JitsiPollAdapter {
    client: JitsiClient,
}

#[async_trait]
impl PollController for JitsiPollAdapter {
    async fn create_poll(&self, question: &str, options: Vec<String>) -> CoreResult<()> {
        self.client
            .create_poll(question, &options)
            .await
            .map(|_| ())
            .map_err(|e| CoreError::Protocol(e.to_string()))
    }

    async fn vote(&self, poll_id: &str, option_ids: Vec<u32>) -> CoreResult<()> {
        self.client
            .vote_poll(poll_id, &option_ids)
            .await
            .map_err(|e| CoreError::Protocol(e.to_string()))
    }

    async fn publish_results(&self, _poll_id: &str) -> CoreResult<()> {
        // Jitsi MUC JSON polls broadcast live tallies continuously as each vote arrives.
        Ok(())
    }

    async fn cancel_poll(&self) -> CoreResult<()> {
        Err(CoreError::UnsupportedCapability {
            backend: "jitsi",
            capability: "cancel_poll",
        })
    }
}

struct JitsiBreakoutAdapter {
    client: JitsiClient,
}

#[async_trait]
impl BreakoutController for JitsiBreakoutAdapter {
    async fn list_rooms(&self) -> CoreResult<Vec<BreakoutRoom>> {
        Ok(self
            .client
            .breakout_rooms()
            .await
            .into_iter()
            .filter(|r| !r.is_main)
            .enumerate()
            .map(|(i, r)| map_jitsi_breakout(i as u32 + 1, r))
            .collect())
    }

    async fn create_rooms(&self, req: CreateBreakoutRoomsRequest) -> CoreResult<()> {
        let count = req.room_count.clamp(1, 24);
        let mut requested_names = Vec::with_capacity(count as usize);
        let mut rx = (!req.assignments.is_empty()).then(|| self.client.subscribe());
        for i in 0..count {
            let name = req
                .room_names
                .get(i as usize)
                .map(|s| s.trim())
                .filter(|s| !s.is_empty())
                .map(str::to_string)
                .unwrap_or_else(|| format!("Breakout Room {}", i + 1));
            self.client
                .create_breakout_room(&name)
                .await
                .map_err(|e| CoreError::Protocol(e.to_string()))?;
            requested_names.push(name);
        }
        if !req.assignments.is_empty() {
            // Wait briefly for Prosody `mod_muc_breakout_rooms` (~300ms broadcast interval) to
            // advertise the newly created breakout room JIDs before routing assignments.
            let mut rooms = self.client.breakout_rooms().await;
            let has_all = |rs: &[JitsiBreakoutRoom]| {
                requested_names
                    .iter()
                    .all(|n| rs.iter().any(|r| !r.is_main && r.name == *n))
            };
            if !has_all(&rooms)
                && let Some(ref mut ev_rx) = rx
            {
                let deadline = tokio::time::Instant::now() + std::time::Duration::from_millis(2500);
                while tokio::time::Instant::now() < deadline {
                    let rem = deadline.saturating_duration_since(tokio::time::Instant::now());
                    match tokio::time::timeout(rem, ev_rx.recv()).await {
                        Ok(Ok(JitsiEvent::BreakoutRoomsUpdated(updated))) => {
                            rooms = updated;
                            if has_all(&rooms) {
                                break;
                            }
                        }
                        Ok(Err(broadcast::error::RecvError::Closed)) | Err(_) => break,
                        _ => {}
                    }
                }
            }
            let non_main: Vec<&JitsiBreakoutRoom> = rooms.iter().filter(|r| !r.is_main).collect();
            for (seq, uid) in &req.assignments {
                let target_name = requested_names.get(seq.saturating_sub(1) as usize);
                let target_room = target_name
                    .and_then(|n| non_main.iter().find(|r| r.name == *n))
                    .or_else(|| non_main.get(seq.saturating_sub(1) as usize));
                if let Some(room) = target_room {
                    self.client
                        .move_participant_to_breakout_room(uid, &room.jid)
                        .await
                        .map_err(|e| CoreError::Protocol(e.to_string()))?;
                }
            }
        }
        Ok(())
    }

    async fn join_room(&self, room_id: &str) -> CoreResult<BreakoutJoinTarget> {
        let rooms = self.client.breakout_rooms().await;
        let room = rooms
            .iter()
            .find(|r| r.id == room_id || r.jid == room_id)
            .ok_or_else(|| {
                CoreError::Protocol(format!("Jitsi breakout room '{room_id}' not found"))
            })?;
        let join_url = self
            .client
            .breakout_room_join_url(room_id)
            .await
            .ok_or_else(|| CoreError::Protocol("Unable to build Jitsi breakout join URL".into()))?;
        Ok(BreakoutJoinTarget {
            room_id: room.id.clone(),
            room_name: room.name.clone(),
            join_url,
        })
    }

    async fn leave_room(&self) -> CoreResult<()> {
        Ok(())
    }

    async fn close_all_rooms(&self) -> CoreResult<()> {
        let mut first_err: Option<CoreError> = None;
        for r in self.client.breakout_rooms().await {
            if !r.is_main
                && let Err(e) = self.client.remove_breakout_room(&r.jid).await
                && first_err.is_none()
            {
                first_err = Some(CoreError::Protocol(e.to_string()));
            }
        }
        if let Some(err) = first_err {
            return Err(err);
        }
        Ok(())
    }

    async fn extend_rooms(&self, _extra_minutes: u32) -> CoreResult<()> {
        Err(CoreError::UnsupportedCapability {
            backend: "jitsi",
            capability: "extend_rooms",
        })
    }

    async fn send_broadcast_message(&self, message: &str) -> CoreResult<()> {
        self.client
            .send_chat(message)
            .await
            .map_err(|e| CoreError::Protocol(e.to_string()))
    }

    async fn move_participant(&self, user_id: &str, target_room_id: &str) -> CoreResult<()> {
        self.client
            .move_participant_to_breakout_room(user_id, target_room_id)
            .await
            .map_err(|e| CoreError::Protocol(e.to_string()))
    }
}

fn map_jitsi_poll(p: JitsiPoll) -> ConferencePoll {
    ConferencePoll {
        id: p.id,
        question: p.question,
        multiple_response: false,
        ended: p.ended,
        published: p.ended,
        options: p
            .options
            .into_iter()
            .map(|o| PollOption {
                id: o.id,
                key: o.label,
                vote_count: o.votes,
            })
            .collect(),
    }
}

fn map_jitsi_breakout(seq: u32, r: JitsiBreakoutRoom) -> BreakoutRoom {
    BreakoutRoom {
        id: r.id,
        name: r.name,
        sequence: seq,
        duration_secs: 0,
        remaining_secs: None,
        is_free_join: true,
        join_url: None,
        participants: r
            .participants
            .into_iter()
            .map(|(uid, dname)| BreakoutParticipant {
                user_id: uid,
                display_name: dname,
            })
            .collect(),
    }
}

struct AbortOnDrop(tokio::task::JoinHandle<()>);

impl Drop for AbortOnDrop {
    fn drop(&mut self) {
        self.0.abort();
    }
}

struct JitsiActivePeer {
    handle: WebRtcHandle,
    fwd_task: tokio::task::JoinHandle<()>,
}

impl Drop for JitsiActivePeer {
    fn drop(&mut self) {
        self.fwd_task.abort();
        self.handle.stop();
    }
}

pub struct JitsiBackend {
    client: JitsiClient,
    is_moderator: Arc<AtomicBool>,
    events_tx: broadcast::Sender<ConferenceEvent>,
    bridge_task: tokio::task::JoinHandle<()>,
    media_tasks: Arc<std::sync::Mutex<Vec<tokio::task::JoinHandle<()>>>>,
    active_peer: Arc<Mutex<Option<JitsiActivePeer>>>,
}

impl JitsiBackend {
    pub fn inner(&self) -> &JitsiClient {
        &self.client
    }

    pub fn new() -> CoreResult<Self> {
        let client = JitsiClient::new().map_err(|e| CoreError::Protocol(e.to_string()))?;
        let mut jrx = client.subscribe();
        let (events_tx, _) = broadcast::channel(256);
        let is_moderator = Arc::new(AtomicBool::new(false));
        let is_mod_bg = Arc::clone(&is_moderator);
        let client_bg = client.clone();
        let tx = events_tx.clone();
        let bridge_task = tokio::spawn(async move {
            loop {
                match jrx.recv().await {
                    Ok(ev) => match ev {
                        JitsiEvent::StateChanged(st) => {
                            let mapped = match st {
                                JitsiState::Connecting => ConferenceState::Connecting,
                                JitsiState::Reconnecting => {
                                    let _ = tx.send(ConferenceEvent::Error(
                                        "Reconnecting Jitsi Meet…".into(),
                                    ));
                                    continue;
                                }
                                JitsiState::InLobby => ConferenceState::InLobby,
                                JitsiState::Connected => {
                                    let is_mod = client_bg.is_moderator().await;
                                    is_mod_bg.store(is_mod, Ordering::Relaxed);
                                    let _ = tx.send(ConferenceEvent::CapabilitiesChanged(
                                        jitsi_capabilities(is_mod),
                                    ));
                                    let _ = tx.send(ConferenceEvent::ServerInfo {
                                        detail: "Jitsi Meet · JVB WebRTC".into(),
                                        compact_badge: Some("Jitsi Meet · JVB WebRTC".into()),
                                        media_ready: true,
                                    });
                                    ConferenceState::Connected
                                }
                                JitsiState::Denied(reason) => ConferenceState::Denied { reason },
                                JitsiState::Left => ConferenceState::Left,
                                JitsiState::Failed(msg) => ConferenceState::Failed(msg),
                            };
                            let _ = tx.send(ConferenceEvent::StateChanged(mapped));
                        }
                        JitsiEvent::SelfNick(nick) => {
                            let _ = tx.send(ConferenceEvent::SelfParticipantId(nick));
                        }
                        JitsiEvent::ParticipantJoined(p) => {
                            let _ = tx.send(ConferenceEvent::ParticipantJoined(map_participant(p)));
                        }
                        JitsiEvent::ParticipantUpdated(p) => {
                            let _ =
                                tx.send(ConferenceEvent::ParticipantUpdated(map_participant(p)));
                        }
                        JitsiEvent::ParticipantLeft { nick } => {
                            let _ = tx.send(ConferenceEvent::ParticipantLeft { id: nick });
                        }
                        JitsiEvent::ChatReceived(m) => {
                            let _ = tx.send(ConferenceEvent::ChatReceived(ConferenceChatMessage {
                                id: m.id,
                                sender_id: m.sender_nick,
                                sender_name: m.sender_name,
                                text: m.text,
                                timestamp: m.timestamp,
                                is_self: m.is_self,
                                recipient_id: m.recipient_nick,
                                recipient_name: m.recipient_name,
                            }));
                        }
                        JitsiEvent::ReactionReceived {
                            sender_nick,
                            sender_name,
                            emoji,
                        } => {
                            let _ = tx.send(ConferenceEvent::ReactionReceived {
                                participant_id: sender_nick,
                                participant_name: sender_name,
                                emoji,
                            });
                        }
                        JitsiEvent::LocalAudioMuted(muted) => {
                            let _ = tx.send(ConferenceEvent::LocalAudioMuted(muted));
                        }
                        JitsiEvent::RoleChanged { is_moderator } => {
                            is_mod_bg.store(is_moderator, Ordering::Relaxed);
                            let _ = tx.send(ConferenceEvent::CapabilitiesChanged(
                                jitsi_capabilities(is_moderator),
                            ));
                        }
                        JitsiEvent::PollUpdated(poll) => {
                            let _ = tx.send(ConferenceEvent::PollUpdated(poll.map(map_jitsi_poll)));
                        }
                        JitsiEvent::BreakoutRoomsUpdated(rooms) => {
                            let mapped = rooms
                                .into_iter()
                                .filter(|r| !r.is_main)
                                .enumerate()
                                .map(|(i, r)| map_jitsi_breakout(i as u32 + 1, r))
                                .collect();
                            let _ = tx.send(ConferenceEvent::BreakoutRoomsUpdated(mapped));
                        }
                        JitsiEvent::BreakoutMoveRequested {
                            room_id,
                            room_name,
                            join_url,
                        } => {
                            let _ = tx.send(ConferenceEvent::BreakoutRoomMoveRequested {
                                room_id,
                                room_name,
                                join_url,
                            });
                        }
                        JitsiEvent::Error(e) => {
                            let _ = tx.send(ConferenceEvent::Error(e));
                        }
                        _ => {}
                    },
                    Err(broadcast::error::RecvError::Lagged(skipped)) => {
                        warn!(skipped, "Jitsi backend event bridge lagged");
                    }
                    Err(broadcast::error::RecvError::Closed) => break,
                }
            }
        });
        Ok(Self {
            client,
            is_moderator,
            events_tx,
            bridge_task,
            media_tasks: Arc::new(std::sync::Mutex::new(Vec::new())),
            active_peer: Arc::new(Mutex::new(None)),
        })
    }

    fn abort_media_tasks(&self) {
        if let Ok(mut tasks) = self.media_tasks.lock() {
            for t in tasks.drain(..) {
                t.abort();
            }
        }
    }
}

impl Drop for JitsiBackend {
    fn drop(&mut self) {
        self.bridge_task.abort();
        self.abort_media_tasks();
    }
}

fn map_participant(p: JitsiParticipant) -> ConferenceParticipant {
    ConferenceParticipant {
        id: p.nick,
        display_name: p.display_name,
        role: if p.is_moderator {
            ConferenceRole::Organizer
        } else {
            ConferenceRole::Attendee
        },
        in_lobby: p.in_lobby,
        audio_muted: p.audio_muted,
        video_active: !p.video_muted,
        screen_sharing: false,
        hand_raised: p.hand_raised,
        reaction_emoji: None,
    }
}

mod backend_impl;
mod jingle_media;
#[cfg(test)]
mod mock_server;
#[cfg(test)]
mod tests;

use jingle_media::{
    JingleMediaCtx, accept_jingle_offer, apply_jingle_source_add, apply_jingle_source_remove,
    apply_jitsi_sender_video_constraints, deactivate_tracks_for_participant,
    emit_jitsi_dominant_speaker, merge_jingle_sources_into_tracks,
    partition_jingle_session_initiate,
};
