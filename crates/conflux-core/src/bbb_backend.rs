//! BigBlueButton 3.0+ adapter implementing [`MeetingProvider`], [`MeetingBackend`],
//! [`BreakoutController`], and [`PresentationViewer`].

use crate::livekit_session::LiveKitSession;
use crate::protocol::{
    BackendProbeReport, BreakoutController, BreakoutJoinTarget, BreakoutParticipant, BreakoutRoom,
    Capabilities, ConferenceChatMessage, ConferenceEvent, ConferenceMediaBridge,
    ConferenceParticipant, ConferencePoll, ConferenceRole, ConferenceState, CoreError, CoreResult,
    CreateBreakoutRoomsRequest, MeetingBackend, MeetingProvider, ModeratorController,
    PollController, PollOption, PresentationSlide, PresentationViewer, ScreenAudioMode,
    WebRtcMediaCommand, WhiteboardColor, WhiteboardController, WhiteboardShape,
    WhiteboardShapeKind,
};
use async_trait::async_trait;
use conflux_bbb::{
    BbbBreakoutRoom, BbbClient, BbbColor, BbbCreateBreakoutRoomsRequest, BbbEvent, BbbMeetingUrl,
    BbbPoll, BbbPresentationSlide, BbbRole, BbbSfuClient, BbbState, BbbWhiteboardShape,
    BbbWhiteboardShapeKind, LiveKitEvent, SfuEvent, SfuMediaType, SfuRole, SfuScreenshareParams,
};
use conflux_media::webrtc::{
    WebRtcDirection, WebRtcHandle, WebRtcInboundSample, WebRtcMediaKind, WebRtcOutboundSample,
    WebRtcPeer, WebRtcSessionConfig,
};
use std::collections::{HashMap, HashSet};
use std::net::SocketAddr;
use std::sync::Arc;
use tokio::sync::{Mutex, broadcast, mpsc};
use tracing::{info, warn};

pub use crate::livekit_session::LiveKitSession as BbbLiveKitSession;

pub fn bbb_capabilities(is_moderator: bool) -> Capabilities {
    bbb_capabilities_for_roles(is_moderator, is_moderator)
}

pub fn bbb_capabilities_for_roles(is_moderator: bool, is_presenter: bool) -> Capabilities {
    Capabilities {
        audio: true,
        video: true,
        screenshare: is_moderator || is_presenter,
        share_screen_audio: true,
        chat: true,
        private_chat: true,
        typing_indicator: true,
        breakout_rooms: true,
        breakout_control: is_moderator,
        presentation_view: true,
        whiteboard_draw: is_presenter,
        raise_hand: true,
        reactions: true,
        polls: true,
        poll_control: is_moderator || is_presenter,
        poll_publish: is_moderator || is_presenter,
        poll_cancel: is_moderator || is_presenter,
        moderator_controls: is_moderator,
        assign_presenter: is_moderator,
    }
}

pub struct BbbProvider;

impl MeetingProvider for BbbProvider {
    fn protocol_id(&self) -> &'static str {
        "bbb"
    }

    fn display_name(&self) -> &'static str {
        "BigBlueButton 3.0+"
    }

    fn capabilities(&self) -> Capabilities {
        bbb_capabilities(true)
    }

    fn matches_url(&self, url: &str) -> u8 {
        BbbMeetingUrl::match_score(url)
    }

    fn create_backend(&self) -> CoreResult<Box<dyn MeetingBackend>> {
        Ok(Box::new(BbbBackend::new()?))
    }
}

pub struct BbbBackend {
    client: BbbClient,
    is_moderator: Arc<std::sync::atomic::AtomicBool>,
    is_presenter: Arc<std::sync::atomic::AtomicBool>,
    events_tx: broadcast::Sender<ConferenceEvent>,
    bridge_task: tokio::task::JoinHandle<()>,
    media_tasks: Arc<std::sync::Mutex<Vec<tokio::task::JoinHandle<()>>>>,
}

/// Active media transport automatically selected for a BigBlueButton 3.0 or 4.0 room.
pub enum BbbMediaTransport {
    LiveKit(Box<LiveKitSession>),
    Sfu {
        client: BbbSfuClient,
        peer: Box<WebRtcHandle>,
    },
}

impl BbbBackend {
    pub fn new() -> CoreResult<Self> {
        let client = BbbClient::new().map_err(|e| CoreError::Protocol(e.to_string()))?;
        let mut bbb_rx = client.subscribe();
        let (events_tx, _) = broadcast::channel(256);
        let is_moderator = Arc::new(std::sync::atomic::AtomicBool::new(false));
        let is_presenter = Arc::new(std::sync::atomic::AtomicBool::new(false));
        let is_mod_bg = Arc::clone(&is_moderator);
        let is_pres_bg = Arc::clone(&is_presenter);
        let tx = events_tx.clone();
        let bridge_task = tokio::spawn(async move {
            loop {
                match bbb_rx.recv().await {
                    Ok(ev) => {
                        if let BbbEvent::SelfRoleUpdated {
                            is_moderator: m,
                            is_presenter: p,
                        } = &ev
                        {
                            is_mod_bg.store(*m, std::sync::atomic::Ordering::Relaxed);
                            is_pres_bg.store(*p, std::sync::atomic::Ordering::Relaxed);
                        }
                        if let Some(mapped) = map_bbb_event(ev) {
                            let _ = tx.send(mapped);
                        }
                    }
                    Err(broadcast::error::RecvError::Lagged(skipped)) => {
                        warn!(skipped, "BBB backend event bridge lagged");
                    }
                    Err(broadcast::error::RecvError::Closed) => break,
                }
            }
        });
        Ok(Self {
            client,
            is_moderator,
            is_presenter,
            events_tx,
            bridge_task,
            media_tasks: Arc::new(std::sync::Mutex::new(Vec::new())),
        })
    }

    fn abort_media_tasks(&self) {
        if let Ok(mut tasks) = self.media_tasks.lock() {
            for t in tasks.drain(..) {
                t.abort();
            }
        }
    }

    pub fn inner(&self) -> &BbbClient {
        &self.client
    }

    /// Connects to BigBlueButton's LiveKit RTC server (BBB 4.0 default or LiveKit-enabled BBB 3.0)
    /// using pure-Rust `livekit-protocol` signaling + `str0m` DTLS-SRTP media peers.
    pub async fn connect_livekit(&self, bind_addr: SocketAddr) -> CoreResult<LiveKitSession> {
        let (ws_url, token, _room_name) = self
            .client
            .livekit_connection_info()
            .await
            .map_err(|e| CoreError::Protocol(e.to_string()))?;
        LiveKitSession::connect(&ws_url, &token, bind_addr).await
    }

    /// Automatically chooses LiveKit (BBB 4.0 / LiveKit-enabled BBB 3.0) or `bbb-webrtc-sfu`
    /// (classic BBB 3.0) based on the meeting's advertised media bridges & LiveKit token.
    pub async fn connect_preferred_media(
        &self,
        bind_addr: SocketAddr,
    ) -> CoreResult<BbbMediaTransport> {
        let bridges = self.client.media_bridges().await;
        if bridges.uses_livekit() || self.client.livekit_connection_info().await.is_ok() {
            let session = self.connect_livekit(bind_addr).await?;
            return Ok(BbbMediaTransport::LiveKit(Box::new(session)));
        }
        let (client, peer) = self
            .connect_webrtc_stream(SfuMediaType::Audio, SfuRole::SendRecv, None)
            .await?;
        Ok(BbbMediaTransport::Sfu {
            client,
            peer: Box::new(peer),
        })
    }

    /// Negotiates a standard WebRTC DTLS-SRTP media stream (audio, webcam, or screenshare)
    /// against BigBlueButton 3.0's `/bbb-webrtc-sfu` using pure-Rust `str0m`.
    pub async fn connect_webrtc_stream(
        &self,
        media_type: SfuMediaType,
        role: SfuRole,
        camera_id: Option<&str>,
    ) -> CoreResult<(BbbSfuClient, WebRtcHandle)> {
        let (ws_sfu_url, token) = self
            .client
            .sfu_connection_info()
            .await
            .map_err(|e| CoreError::Protocol(e.to_string()))?;
        let cookie = self.client.sfu_cookie().await;
        let turn_servers: Vec<conflux_media::TurnServerConfig> = self
            .client
            .fetch_turn_servers()
            .await
            .into_iter()
            .filter_map(|(url, user, pass)| {
                conflux_media::TurnServerConfig::parse_ice_url(&url, &user, &pass)
            })
            .collect();
        let sfu = BbbSfuClient::connect_with_cookie(&ws_sfu_url, &token, cookie.as_deref())
            .await
            .map_err(|e| CoreError::Media(e.to_string()))?;

        let (audio, video, direction) = match (media_type, role) {
            (SfuMediaType::Audio, SfuRole::Recv) => (true, false, WebRtcDirection::RecvOnly),
            (SfuMediaType::Audio, _) => (true, false, WebRtcDirection::SendRecv),
            (SfuMediaType::Video | SfuMediaType::Screenshare, SfuRole::Share | SfuRole::Send) => {
                (false, true, WebRtcDirection::SendOnly)
            }
            (SfuMediaType::Video | SfuMediaType::Screenshare, _) => {
                (false, true, WebRtcDirection::RecvOnly)
            }
        };

        let (mut peer, offer_sdp) = WebRtcPeer::new_offerer(WebRtcSessionConfig {
            audio,
            video,
            direction,
            turn_servers,
            ..Default::default()
        })
        .await
        .map_err(|e| CoreError::Media(e.to_string()))?;

        let answer_sdp = sfu
            .start_media(media_type, role, camera_id, &offer_sdp)
            .await
            .map_err(|e| CoreError::Media(e.to_string()))?;

        peer.apply_answer(&answer_sdp)
            .map_err(|e| CoreError::Media(e.to_string()))?;

        Ok((sfu, peer.start()))
    }
}

impl Drop for BbbBackend {
    fn drop(&mut self) {
        self.bridge_task.abort();
        self.abort_media_tasks();
    }
}

fn map_breakout_room(r: BbbBreakoutRoom) -> BreakoutRoom {
    BreakoutRoom {
        id: r.id,
        name: r.name,
        sequence: r.sequence,
        duration_secs: r.duration_secs,
        remaining_secs: r.remaining_secs,
        is_free_join: r.is_free_join,
        join_url: r.join_url,
        participants: r
            .participants
            .into_iter()
            .map(|p| BreakoutParticipant {
                user_id: p.user_id,
                display_name: p.display_name,
            })
            .collect(),
    }
}

fn map_slide(s: BbbPresentationSlide) -> PresentationSlide {
    PresentationSlide {
        presentation_id: s.presentation_id,
        page_id: s.page_id,
        presentation_name: s.presentation_name,
        page_num: s.page_num,
        total_pages: s.total_pages,
        image_url: s.image_url,
        image_bytes: s.image_bytes,
        width: s.width,
        height: s.height,
        annotations: s
            .annotations
            .into_iter()
            .map(|a| WhiteboardShape {
                id: a.id,
                color: WhiteboardColor {
                    r: a.color.r,
                    g: a.color.g,
                    b: a.color.b,
                    a: a.color.a,
                },
                stroke_width: a.stroke_width,
                kind: match a.kind {
                    BbbWhiteboardShapeKind::Line { x1, y1, x2, y2 } => {
                        WhiteboardShapeKind::Line { x1, y1, x2, y2 }
                    }
                    BbbWhiteboardShapeKind::Rectangle { x, y, w, h } => {
                        WhiteboardShapeKind::Rectangle { x, y, w, h }
                    }
                    BbbWhiteboardShapeKind::Ellipse { cx, cy, rx, ry } => {
                        WhiteboardShapeKind::Ellipse { cx, cy, rx, ry }
                    }
                    BbbWhiteboardShapeKind::Polyline { points } => {
                        WhiteboardShapeKind::Polyline { points }
                    }
                    BbbWhiteboardShapeKind::Text { x, y, text } => {
                        WhiteboardShapeKind::Text { x, y, text }
                    }
                },
            })
            .collect(),
    }
}

fn map_poll(p: BbbPoll) -> ConferencePoll {
    ConferencePoll {
        id: p.id,
        question: p.question,
        multiple_response: p.multiple_response,
        ended: p.ended,
        published: p.published,
        options: p
            .options
            .into_iter()
            .map(|o| PollOption {
                id: o.id,
                key: o.key,
                vote_count: o.vote_count,
            })
            .collect(),
    }
}

fn map_bbb_event(ev: BbbEvent) -> Option<ConferenceEvent> {
    Some(match ev {
        BbbEvent::StateChanged(s) => ConferenceEvent::StateChanged(match s {
            BbbState::Idle => ConferenceState::Idle,
            BbbState::Connecting => ConferenceState::Connecting,
            BbbState::InLobby => ConferenceState::InLobby,
            BbbState::Connected => ConferenceState::Connected,
            BbbState::Denied { reason } => ConferenceState::Denied { reason },
            BbbState::Left => ConferenceState::Left,
            BbbState::Failed(msg) => ConferenceState::Failed(msg),
        }),
        BbbEvent::ParticipantJoined(p) => {
            ConferenceEvent::ParticipantJoined(ConferenceParticipant {
                id: p.id,
                display_name: p.display_name,
                role: match p.role {
                    BbbRole::Moderator => ConferenceRole::Organizer,
                    BbbRole::Presenter => ConferenceRole::Presenter,
                    BbbRole::Viewer => ConferenceRole::Attendee,
                },
                in_lobby: false,
                audio_muted: p.audio_muted,
                video_active: p.video_active,
                screen_sharing: false,
                hand_raised: p.hand_raised,
                reaction_emoji: p.reaction_emoji,
            })
        }
        BbbEvent::ParticipantUpdated(p) => {
            ConferenceEvent::ParticipantUpdated(ConferenceParticipant {
                id: p.id,
                display_name: p.display_name,
                role: match p.role {
                    BbbRole::Moderator => ConferenceRole::Organizer,
                    BbbRole::Presenter => ConferenceRole::Presenter,
                    BbbRole::Viewer => ConferenceRole::Attendee,
                },
                in_lobby: false,
                audio_muted: p.audio_muted,
                video_active: p.video_active,
                screen_sharing: false,
                hand_raised: p.hand_raised,
                reaction_emoji: p.reaction_emoji,
            })
        }
        BbbEvent::ParticipantLeft { id } => ConferenceEvent::ParticipantLeft { id },
        BbbEvent::ChatReceived(m) => ConferenceEvent::ChatReceived(ConferenceChatMessage {
            id: m.id,
            sender_id: m.sender_id,
            sender_name: m.sender_name,
            text: m.text,
            timestamp: m.timestamp,
            is_self: m.is_self,
            recipient_id: m.recipient_id,
            recipient_name: m.recipient_name,
        }),
        BbbEvent::ReactionReceived {
            participant_id,
            participant_name,
            emoji,
        } => ConferenceEvent::ReactionReceived {
            participant_id,
            participant_name,
            emoji,
        },
        BbbEvent::TypingStatus {
            participant_name,
            is_typing,
        } => ConferenceEvent::TypingStatus {
            participant_name,
            is_typing,
        },
        BbbEvent::ScreenShareStarted {
            presenter_id,
            presenter_name,
        } => ConferenceEvent::ScreenShareStarted {
            presenter_id,
            presenter_name,
        },
        BbbEvent::ScreenShareStopped { presenter_id } => {
            ConferenceEvent::ScreenShareStopped { presenter_id }
        }
        BbbEvent::BreakoutRoomsUpdated(rooms) => ConferenceEvent::BreakoutRoomsUpdated(
            rooms.into_iter().map(map_breakout_room).collect(),
        ),
        BbbEvent::BreakoutRoomJoined { room_id, room_name } => {
            ConferenceEvent::BreakoutRoomJoined { room_id, room_name }
        }
        BbbEvent::BreakoutRoomLeft => ConferenceEvent::BreakoutRoomLeft,
        BbbEvent::PresentationUpdated(sl) => ConferenceEvent::PresentationUpdated(map_slide(sl)),
        BbbEvent::PresentationCleared => ConferenceEvent::PresentationCleared,
        BbbEvent::PollUpdated(poll) => ConferenceEvent::PollUpdated(poll.map(map_poll)),
        BbbEvent::CameraStreamsUpdated(_) | BbbEvent::CameraQualityPolicyUpdated(_) => {
            return None;
        }
        BbbEvent::SelfRoleUpdated {
            is_moderator,
            is_presenter,
        } => ConferenceEvent::CapabilitiesChanged(bbb_capabilities_for_roles(
            is_moderator,
            is_presenter,
        )),
        BbbEvent::SelfForceMuted(muted) => ConferenceEvent::LocalAudioMuted(muted),
        BbbEvent::ServerInfo {
            version,
            bridges,
            livekit_ready,
            ..
        } => {
            let media_str = if livekit_ready {
                format!("{} (LiveKit ready)", bridges.summary())
            } else {
                bridges.summary()
            };
            let sfu_ready = bridges.uses_sfu();
            ConferenceEvent::ServerInfo {
                detail: format!("{} · Media: {}", version.label(), media_str),
                media_ready: livekit_ready || sfu_ready,
            }
        }
        BbbEvent::Error(e) => ConferenceEvent::Error(e),
    })
}

struct BbbBreakoutAdapter {
    client: BbbClient,
}

#[async_trait]
impl BreakoutController for BbbBreakoutAdapter {
    async fn list_rooms(&self) -> CoreResult<Vec<BreakoutRoom>> {
        let rooms = self
            .client
            .list_breakout_rooms()
            .await
            .map_err(|e| CoreError::Protocol(e.to_string()))?;
        Ok(rooms.into_iter().map(map_breakout_room).collect())
    }

    async fn create_rooms(&self, req: CreateBreakoutRoomsRequest) -> CoreResult<()> {
        self.client
            .create_breakout_rooms(BbbCreateBreakoutRoomsRequest {
                room_count: req.room_count,
                duration_minutes: req.duration_minutes,
                free_join: req.free_join,
                record: req.record,
                room_names: req.room_names,
                assignments: req.assignments,
            })
            .await
            .map_err(|e| CoreError::Protocol(e.to_string()))
    }

    async fn join_room(&self, room_id: &str) -> CoreResult<BreakoutJoinTarget> {
        let (room_name, join_url) = self
            .client
            .join_breakout_room(room_id)
            .await
            .map_err(|e| CoreError::Protocol(e.to_string()))?;
        Ok(BreakoutJoinTarget {
            room_id: room_id.to_string(),
            room_name,
            join_url,
        })
    }

    async fn leave_room(&self) -> CoreResult<()> {
        self.client
            .leave_breakout_room()
            .await
            .map_err(|e| CoreError::Protocol(e.to_string()))
    }

    async fn close_all_rooms(&self) -> CoreResult<()> {
        self.client
            .close_all_breakout_rooms()
            .await
            .map_err(|e| CoreError::Protocol(e.to_string()))
    }

    async fn extend_rooms(&self, extra_minutes: u32) -> CoreResult<()> {
        self.client
            .extend_breakout_rooms(extra_minutes)
            .await
            .map_err(|e| CoreError::Protocol(e.to_string()))
    }

    async fn send_broadcast_message(&self, message: &str) -> CoreResult<()> {
        self.client
            .send_breakout_broadcast(message)
            .await
            .map_err(|e| CoreError::Protocol(e.to_string()))
    }
}

struct BbbPresentationAdapter {
    client: BbbClient,
}

#[async_trait]
impl PresentationViewer for BbbPresentationAdapter {
    async fn current_slide(&self) -> CoreResult<Option<PresentationSlide>> {
        Ok(self.client.current_slide().await.map(map_slide))
    }
}

struct BbbPollAdapter {
    client: BbbClient,
}

#[async_trait]
impl PollController for BbbPollAdapter {
    async fn create_poll(&self, question: &str, options: Vec<String>) -> CoreResult<()> {
        self.client
            .create_poll(question, options)
            .await
            .map_err(|e| CoreError::Protocol(e.to_string()))
    }

    async fn vote(&self, poll_id: &str, option_ids: Vec<u32>) -> CoreResult<()> {
        self.client
            .vote_poll(poll_id, option_ids)
            .await
            .map_err(|e| CoreError::Protocol(e.to_string()))
    }

    async fn publish_results(&self, poll_id: &str) -> CoreResult<()> {
        self.client
            .publish_poll_results(poll_id)
            .await
            .map_err(|e| CoreError::Protocol(e.to_string()))
    }

    async fn cancel_poll(&self) -> CoreResult<()> {
        self.client
            .cancel_poll()
            .await
            .map_err(|e| CoreError::Protocol(e.to_string()))
    }
}

struct BbbWhiteboardAdapter {
    client: BbbClient,
}

#[async_trait]
impl WhiteboardController for BbbWhiteboardAdapter {
    async fn submit_annotation(&self, page_id: &str, shape: WhiteboardShape) -> CoreResult<()> {
        let bbb_shape = BbbWhiteboardShape {
            id: shape.id,
            color: BbbColor {
                r: shape.color.r,
                g: shape.color.g,
                b: shape.color.b,
                a: shape.color.a,
            },
            stroke_width: shape.stroke_width,
            kind: match shape.kind {
                WhiteboardShapeKind::Line { x1, y1, x2, y2 } => {
                    BbbWhiteboardShapeKind::Line { x1, y1, x2, y2 }
                }
                WhiteboardShapeKind::Rectangle { x, y, w, h } => {
                    BbbWhiteboardShapeKind::Rectangle { x, y, w, h }
                }
                WhiteboardShapeKind::Ellipse { cx, cy, rx, ry } => {
                    BbbWhiteboardShapeKind::Ellipse { cx, cy, rx, ry }
                }
                WhiteboardShapeKind::Polyline { points } => {
                    BbbWhiteboardShapeKind::Polyline { points }
                }
                WhiteboardShapeKind::Text { x, y, text } => {
                    BbbWhiteboardShapeKind::Text { x, y, text }
                }
            },
        };
        self.client
            .submit_whiteboard_annotation(page_id, &bbb_shape)
            .await
            .map_err(|e| CoreError::Protocol(e.to_string()))
    }

    async fn delete_annotations(
        &self,
        page_id: &str,
        annotation_ids: Vec<String>,
    ) -> CoreResult<()> {
        self.client
            .delete_whiteboard_annotations(page_id, annotation_ids)
            .await
            .map_err(|e| CoreError::Protocol(e.to_string()))
    }
}

struct BbbModeratorAdapter {
    client: BbbClient,
}

#[async_trait]
impl ModeratorController for BbbModeratorAdapter {
    async fn mute_participant(&self, user_id: &str, muted: bool) -> CoreResult<()> {
        self.client
            .mute_participant(user_id, muted)
            .await
            .map_err(|e| CoreError::Protocol(e.to_string()))
    }

    async fn mute_all(&self, except_presenters: bool) -> CoreResult<()> {
        self.client
            .mute_all(except_presenters)
            .await
            .map_err(|e| CoreError::Protocol(e.to_string()))
    }

    async fn admit_guest(&self, user_id: &str, allow: bool) -> CoreResult<()> {
        self.client
            .admit_guest(user_id, allow)
            .await
            .map_err(|e| CoreError::Protocol(e.to_string()))
    }

    async fn kick_participant(&self, user_id: &str) -> CoreResult<()> {
        self.client
            .kick_participant(user_id, false)
            .await
            .map_err(|e| CoreError::Protocol(e.to_string()))
    }

    async fn assign_presenter(&self, user_id: &str) -> CoreResult<()> {
        self.client
            .set_presenter(user_id)
            .await
            .map_err(|e| CoreError::Protocol(e.to_string()))
    }
}

#[async_trait]
impl MeetingBackend for BbbBackend {
    fn protocol_id(&self) -> &'static str {
        "bbb"
    }

    fn display_name(&self) -> &'static str {
        "BigBlueButton 3.0+"
    }

    fn capabilities(&self) -> Capabilities {
        bbb_capabilities_for_roles(
            self.is_moderator.load(std::sync::atomic::Ordering::Relaxed),
            self.is_presenter.load(std::sync::atomic::Ordering::Relaxed),
        )
    }

    fn subscribe(&self) -> broadcast::Receiver<ConferenceEvent> {
        self.events_tx.subscribe()
    }

    async fn probe(&self, url: &str) -> CoreResult<BackendProbeReport> {
        let info = self
            .client
            .probe(url)
            .await
            .map_err(|e| CoreError::Protocol(e.to_string()))?;
        let ver_label = info.server_version.label();
        let summary = format!(
            "{} {} | reachable={} | token={}",
            ver_label,
            info.url.host,
            info.server_reachable,
            info.resolved_session_token.is_some()
        );
        Ok(BackendProbeReport {
            protocol_id: "bbb".into(),
            protocol_name: ver_label,
            normalized_url: info.url.redacted_url(),
            server_host: info.url.host,
            summary,
            capabilities: bbb_capabilities(true),
        })
    }

    async fn join(&mut self, url: &str, display_name: &str) -> CoreResult<()> {
        self.client
            .join(url, display_name)
            .await
            .map_err(|e| CoreError::Auth(e.to_string()))
    }

    async fn send_chat(&self, text: &str) -> CoreResult<()> {
        self.client
            .send_chat(text)
            .await
            .map_err(|e| CoreError::Protocol(e.to_string()))
    }

    async fn send_private_chat(&self, recipient_id: &str, text: &str) -> CoreResult<()> {
        self.client
            .send_private_chat(recipient_id, text)
            .await
            .map_err(|e| CoreError::Protocol(e.to_string()))
    }

    async fn send_typing(&self) -> CoreResult<()> {
        self.client
            .send_typing()
            .await
            .map_err(|e| CoreError::Protocol(e.to_string()))
    }

    async fn leave(&mut self) -> CoreResult<()> {
        self.abort_media_tasks();
        self.client
            .leave()
            .await
            .map_err(|e| CoreError::Protocol(e.to_string()))
    }

    async fn set_raise_hand(&self, raised: bool) -> CoreResult<()> {
        self.client
            .set_raise_hand(raised)
            .await
            .map_err(|e| CoreError::Protocol(e.to_string()))
    }

    async fn send_reaction(&self, emoji: &str) -> CoreResult<()> {
        self.client
            .send_reaction(emoji)
            .await
            .map_err(|e| CoreError::Protocol(e.to_string()))
    }

    fn breakouts(&self) -> Option<Arc<dyn BreakoutController>> {
        Some(Arc::new(BbbBreakoutAdapter {
            client: self.client.clone(),
        }))
    }

    fn presentation(&self) -> Option<Arc<dyn PresentationViewer>> {
        Some(Arc::new(BbbPresentationAdapter {
            client: self.client.clone(),
        }))
    }

    fn whiteboard(&self) -> Option<Arc<dyn WhiteboardController>> {
        Some(Arc::new(BbbWhiteboardAdapter {
            client: self.client.clone(),
        }))
    }

    fn moderation(&self) -> Option<Arc<dyn ModeratorController>> {
        if self.is_moderator.load(std::sync::atomic::Ordering::Relaxed) {
            Some(Arc::new(BbbModeratorAdapter {
                client: self.client.clone(),
            }))
        } else {
            None
        }
    }

    fn polls(&self) -> Option<Arc<dyn PollController>> {
        Some(Arc::new(BbbPollAdapter {
            client: self.client.clone(),
        }))
    }

    async fn participants(&self) -> Vec<ConferenceParticipant> {
        self.client
            .participants()
            .await
            .into_iter()
            .map(|p| ConferenceParticipant {
                id: p.id,
                display_name: p.display_name,
                role: match p.role {
                    BbbRole::Moderator => ConferenceRole::Organizer,
                    BbbRole::Presenter => ConferenceRole::Presenter,
                    BbbRole::Viewer => ConferenceRole::Attendee,
                },
                in_lobby: false,
                audio_muted: p.audio_muted,
                video_active: p.video_active,
                screen_sharing: false,
                hand_raised: p.hand_raised,
                reaction_emoji: p.reaction_emoji,
            })
            .collect()
    }

    async fn start_webrtc_media(&self) -> CoreResult<Option<ConferenceMediaBridge>> {
        self.abort_media_tasks();
        let bind_addr =
            std::net::SocketAddr::new(std::net::IpAddr::V4(std::net::Ipv4Addr::UNSPECIFIED), 0);
        if self.client.livekit_connection_info().await.is_ok() {
            return self.start_livekit_media_bridge(bind_addr).await.map(Some);
        }
        if self.client.media_bridges().await.uses_sfu() {
            return self.start_sfu_media_bridge(bind_addr).await.map(Some);
        }
        Ok(None)
    }
}

impl BbbBackend {
    async fn start_livekit_media_bridge(
        &self,
        bind_addr: SocketAddr,
    ) -> CoreResult<ConferenceMediaBridge> {
        let session = self.connect_livekit(bind_addr).await?;
        let mut lk_events = session.client.subscribe();
        let self_uid = self
            .client
            .self_user_id()
            .await
            .unwrap_or_else(|| "conflux".into());
        let cam_stream_name = format!("{self_uid}_conflux_cam_1");
        let screen_stream_name = format!("{self_uid}_conflux_screen_1");
        let (cam_w, cam_h) = conflux_media::camera_resolution_preset().dimensions();
        let _ = session
            .publish_audio_and_video(&cam_stream_name, cam_w as u32, cam_h as u32, bind_addr)
            .await?;
        let outbound_tx = session
            .publisher_outbound_tx()
            .await
            .ok_or_else(|| CoreError::Media("LiveKit publisher outbound_tx missing".into()))?;
        let inbound_rx = session.subscribe_inbound_media();
        let (cmd_tx, mut cmd_rx) = mpsc::channel::<WebRtcMediaCommand>(32);
        let bbb_client = self.client.clone();

        let session = Arc::new(session);
        let keyframe_requested = session.keyframe_flag();
        let screen_keyframe_requested = session.screen_keyframe_flag();
        let quality = session.quality();
        let negotiated_video_codec = session.negotiated_video_codec_rx();
        let negotiated_simulcast_rids = session.negotiated_simulcast_rids_rx();
        let sfu_subscribed_simulcast_mask = session.sfu_subscribed_mask();
        let e2ee = session.e2ee();
        let (speakers_tx, speakers_rx) = broadcast::channel::<Vec<(String, f32)>>(32);
        let lk_events_tx = self.events_tx.clone();
        // Weak refs break any cycle if ConferenceMediaBridge is dropped without Close
        let lk_cmd_tx = cmd_tx.downgrade();
        let session_for_lk = Arc::downgrade(&session);
        let lk_ev_task = tokio::spawn(async move {
            loop {
                let ev = match lk_events.recv().await {
                    Ok(ev) => ev,
                    Err(broadcast::error::RecvError::Lagged(skipped)) => {
                        warn!(skipped, "BBB 4.0 LiveKit event receiver lagged");
                        continue;
                    }
                    Err(broadcast::error::RecvError::Closed) => break,
                };
                match ev {
                    LiveKitEvent::SpeakersChanged(s) => {
                        let resolved = if let Some(sess) = session_for_lk.upgrade() {
                            let mut out = Vec::with_capacity(s.len());
                            for (sid, lvl) in s {
                                out.push((sess.resolve_speaker_key(&sid).await, lvl));
                            }
                            out
                        } else {
                            s
                        };
                        let _ = speakers_tx.send(resolved);
                    }
                    LiveKitEvent::TrackMuted { sid, muted } => {
                        if let Some(sess) = session_for_lk.upgrade() {
                            if sess.is_local_audio_sid(&sid).await {
                                let _ = lk_events_tx.send(ConferenceEvent::LocalAudioMuted(muted));
                            } else if muted && sess.is_local_screen_sid(&sid).await {
                                warn!(%sid, "BBB 4.0 LiveKit server muted active screen share track");
                                if let Some(tx) = lk_cmd_tx.upgrade() {
                                    let _ = tx
                                        .send(WebRtcMediaCommand::SetScreenShareActive {
                                            active: false,
                                            width: 0,
                                            height: 0,
                                            has_audio: false,
                                        })
                                        .await;
                                }
                                let _ = lk_events_tx.send(ConferenceEvent::ScreenShareStopped {
                                    presenter_id: String::new(),
                                });
                            }
                        }
                    }
                    LiveKitEvent::TrackUnpublished { sid } => {
                        if let Some(sess) = session_for_lk.upgrade()
                            && sess.is_local_screen_sid(&sid).await
                        {
                            warn!(%sid, "BBB 4.0 LiveKit server unpublished active screen share track");
                            sess.clear_cached_screenshare().await;
                            if let Some(tx) = lk_cmd_tx.upgrade() {
                                let _ = tx
                                    .send(WebRtcMediaCommand::SetScreenShareActive {
                                        active: false,
                                        width: 0,
                                        height: 0,
                                        has_audio: false,
                                    })
                                    .await;
                            }
                            let _ = lk_events_tx.send(ConferenceEvent::ScreenShareStopped {
                                presenter_id: String::new(),
                            });
                        }
                    }
                    LiveKitEvent::Reconnecting { attempt } => {
                        let _ = lk_events_tx.send(ConferenceEvent::Error(format!(
                            "Reconnecting LiveKit (attempt {attempt})…"
                        )));
                    }
                    LiveKitEvent::Reconnected { full_rejoin } => {
                        if let Some(sess) = session_for_lk.upgrade() {
                            if full_rejoin
                                || sess.publisher_needs_recovery_after_ws_reconnect().await
                            {
                                let _ = lk_events_tx.send(ConferenceEvent::Error(
                                    "Connection dropped — reconnecting LiveKit media…".into(),
                                ));
                                match sess
                                    .rebuild_publisher_media("BBB 4.0 LiveKit WS reconnected")
                                    .await
                                {
                                    Ok(_) => {
                                        let _ = lk_events_tx.send(ConferenceEvent::StateChanged(
                                            ConferenceState::Connected,
                                        ));
                                    }
                                    Err(e) => {
                                        warn!(
                                            error = %e,
                                            "BBB 4.0 LiveKit publisher rebuild failed; watchdog will retry"
                                        );
                                        let _ = lk_events_tx.send(ConferenceEvent::Error(format!(
                                            "Reconnecting LiveKit media failed ({e}) — retrying…"
                                        )));
                                    }
                                }
                            } else {
                                sess.request_keyframes().await;
                                let _ = lk_events_tx.send(ConferenceEvent::StateChanged(
                                    ConferenceState::Connected,
                                ));
                            }
                        } else {
                            let _ = lk_events_tx
                                .send(ConferenceEvent::StateChanged(ConferenceState::Connected));
                        }
                    }
                    LiveKitEvent::Disconnected { reason } => {
                        let _ = lk_events_tx.send(ConferenceEvent::Error(format!(
                            "LiveKit media disconnected: {reason}"
                        )));
                    }
                    _ => {}
                }
            }
        });

        let events_for_lk_watchdog = self.events_tx.clone();
        let lk_cmd_task = tokio::spawn(async move {
            let mut cam_announced = false;
            let mut screen_announced = false;
            let mut screen_audio_announced = false;
            let mut backoff = crate::resilience::ReconnectBackoff::new(1, 6);
            let mut watchdog = tokio::time::interval(std::time::Duration::from_secs(2));
            watchdog.set_missed_tick_behavior(tokio::time::MissedTickBehavior::Delay);
            watchdog.tick().await;
            loop {
                tokio::select! {
                    maybe_cmd = cmd_rx.recv() => {
                        let Some(cmd) = maybe_cmd else {
                            break;
                        };
                        match cmd {
                            WebRtcMediaCommand::SetMicMuted(muted) => {
                                session.set_mic_muted(muted).await;
                                let _ = bbb_client.set_audio_muted(muted).await;
                            }
                            WebRtcMediaCommand::SetCameraActive { active, .. } => {
                                session.set_camera_active(active).await;
                                if active && !cam_announced {
                                    let _ = bbb_client
                                        .camera_broadcast_start(&cam_stream_name, "camera", false)
                                        .await;
                                    cam_announced = true;
                                } else if !active && cam_announced {
                                    let _ = bbb_client
                                        .camera_broadcast_stop(&cam_stream_name)
                                        .await;
                                    cam_announced = false;
                                }
                            }
                            WebRtcMediaCommand::SetScreenShareActive {
                                active,
                                width,
                                height,
                                has_audio,
                            } => {
                                if active && !screen_announced {
                                    if bbb_client.is_moderator().await && !bbb_client.is_presenter().await {
                                        let _ = bbb_client.set_presenter(&self_uid).await;
                                        // Allow akka-bbb-apps to apply presenter rights before LiveKit's
                                        // `track_published` webhook triggers `getScreenBroadcastPermission`.
                                        tokio::time::sleep(std::time::Duration::from_millis(250)).await;
                                    }
                                    match session
                                        .publish_screenshare_on_existing_publisher(
                                            &screen_stream_name,
                                            width.max(1280),
                                            height.max(720),
                                        )
                                        .await
                                    {
                                        Ok(_) => {
                                            let mut published_audio = false;
                                            if has_audio {
                                                let sa_name = format!("{screen_stream_name}_audio");
                                                match session
                                                    .publish_screenshare_audio_on_existing_publisher(
                                                        &sa_name,
                                                    )
                                                    .await
                                                {
                                                    Ok(_) => {
                                                        screen_audio_announced = true;
                                                        published_audio = true;
                                                    }
                                                    Err(e) => {
                                                        warn!(
                                                            error = %e,
                                                            "Failed to publish BBB 4.0 LiveKit ScreenShareAudio track; continuing video-only"
                                                        );
                                                    }
                                                }
                                            }
                                            // BBB 4.0 `LiveKitBbbManager._handleScreenShareTrackPublished`
                                            // automatically announces the `SCREEN_SHARE` LiveKit track to
                                            // `akka-bbb-apps` via `ScreenshareRTMPBroadcastStartedEvent2x`;
                                            // calling `cameraBroadcastStart` would create a bogus extra camera tile.
                                            screen_announced = true;
                                            info!(
                                                %screen_stream_name,
                                                has_audio = published_audio,
                                                "Started BBB 4.0 LiveKit ScreenShare track"
                                            );
                                        }
                                        Err(e) => {
                                            warn!(error = %e, "Failed to publish dedicated LiveKit ScreenShare track");
                                        }
                                    }
                                } else if active && screen_announced {
                                    if has_audio && !screen_audio_announced {
                                        let sa_name = format!("{screen_stream_name}_audio");
                                        if session
                                            .publish_screenshare_audio_on_existing_publisher(&sa_name)
                                            .await
                                            .is_ok()
                                        {
                                            screen_audio_announced = true;
                                        }
                                    } else if !has_audio && screen_audio_announced {
                                        session.stop_screenshare_audio().await;
                                        screen_audio_announced = false;
                                    }
                                } else if !active && screen_announced {
                                    session.stop_screenshare_video().await;
                                    session.mark_screenshare_stopped().await;
                                    session.stop_screenshare_audio().await;
                                    screen_announced = false;
                                    screen_audio_announced = false;
                                }
                            }
                            WebRtcMediaCommand::SetRemoteVideoViewport {
                                mid,
                                width,
                                height,
                                visible,
                                priority,
                            } => {
                                let _ = session
                                    .set_remote_video_viewport(
                                        &mid, width, height, visible, priority,
                                    )
                                    .await;
                            }
                            WebRtcMediaCommand::Close => {
                                break;
                            }
                        }
                    }
                    _ = watchdog.tick() => {
                        if !backoff.is_ready() {
                            continue;
                        }
                        if let crate::resilience::MediaHealthDecision::NeedRebuild { reason } =
                            session.publisher_health_decision().await
                        {
                            let _ = events_for_lk_watchdog.send(ConferenceEvent::Error(
                                "Connection dropped — reconnecting LiveKit media…".into(),
                            ));
                            if session.rebuild_publisher_media(reason).await.is_ok() {
                                backoff.record_success();
                                let _ = events_for_lk_watchdog
                                    .send(ConferenceEvent::StateChanged(ConferenceState::Connected));
                            } else {
                                backoff.record_failure();
                            }
                        }
                    }
                }
            }
            if screen_announced {
                let _ = bbb_client.camera_broadcast_stop(&screen_stream_name).await;
            }
            if cam_announced {
                let _ = bbb_client.camera_broadcast_stop(&cam_stream_name).await;
            }
            session.close().await;
        });

        if let Ok(mut tasks) = self.media_tasks.lock() {
            tasks.retain(|h| !h.is_finished());
            tasks.push(lk_ev_task);
            tasks.push(lk_cmd_task);
        }

        Ok(ConferenceMediaBridge {
            outbound_tx,
            inbound_rx,
            speakers_rx,
            cmd_tx,
            keyframe_requested,
            screen_keyframe_requested,
            quality,
            negotiated_video_codec,
            negotiated_simulcast_rids,
            sfu_subscribed_simulcast_mask,
            screen_audio_mode: ScreenAudioMode::DedicatedTrack,
            e2ee,
        })
    }

    /// Connects full-duplex audio + on-demand webcam + remote webcam viewer streams over
    /// classic BigBlueButton 3.0's `/bbb-webrtc-sfu` (mediasoup) WebSocket signaling.
    async fn start_sfu_media_bridge(
        &self,
        bind_addr: SocketAddr,
    ) -> CoreResult<ConferenceMediaBridge> {
        let (ws_sfu_url, token) = self
            .client
            .sfu_connection_info()
            .await
            .map_err(|e| CoreError::Protocol(e.to_string()))?;
        let cookie = self.client.sfu_cookie().await;
        let turn_servers: Vec<conflux_media::TurnServerConfig> = self
            .client
            .fetch_turn_servers()
            .await
            .into_iter()
            .filter_map(|(url, user, pass)| {
                conflux_media::TurnServerConfig::parse_ice_url(&url, &user, &pass)
            })
            .collect();
        let turn_servers_for_sfu = turn_servers.clone();

        // Connect audio SFU with one retry (e.g. immediately after returning from a breakout room);
        // keep video/screenshare bridge operational even if audio reconnect hits a transient error.
        let mut audio_pair: Option<(BbbSfuClient, WebRtcHandle)> = None;
        for attempt in 1..=2u8 {
            match BbbSfuClient::connect_with_cookie(&ws_sfu_url, &token, cookie.as_deref()).await {
                Ok(audio_sfu) => {
                    let peer_res = match audio_sfu
                        .start_audio_server_offered(SfuRole::SendRecv, true)
                        .await
                    {
                        Ok(server_offer_sdp) => {
                            let clean_offer = sanitize_sfu_sdp(&server_offer_sdp, "0");
                            match WebRtcPeer::accept_offer(&clean_offer, bind_addr).await {
                                Ok((peer, answer_sdp)) => {
                                    match audio_sfu
                                        .send_audio_subscriber_answer(
                                            SfuRole::SendRecv,
                                            &answer_sdp,
                                        )
                                        .await
                                    {
                                        Ok(_) => {
                                            info!(
                                                "Connected classic BBB 3.0 bbb-webrtc-sfu fullaudio (server-offered sendrecv)"
                                            );
                                            Ok(peer.start())
                                        }
                                        Err(e) => Err(e.to_string()),
                                    }
                                }
                                Err(e) => Err(e.to_string()),
                            }
                        }
                        Err(server_err) => {
                            warn!(error = %server_err, attempt, "Server-offered SFU audio failed, falling back to client-offered sendrecv");
                            match WebRtcPeer::new_offerer(WebRtcSessionConfig {
                                audio: true,
                                video: false,
                                direction: WebRtcDirection::SendRecv,
                                bind_addr,
                                opus_vp8_only: true,
                                verify_fingerprint: true,
                                turn_servers: turn_servers.clone(),
                                ..Default::default()
                            })
                            .await
                            {
                                Ok((mut peer, offer_sdp)) => {
                                    match audio_sfu
                                        .start_media(
                                            SfuMediaType::Audio,
                                            SfuRole::SendRecv,
                                            None,
                                            &offer_sdp,
                                        )
                                        .await
                                    {
                                        Ok(answer_sdp) => {
                                            let clean_ans = sanitize_sfu_sdp(
                                                &answer_sdp,
                                                peer.audio_mid_str().as_deref().unwrap_or("0"),
                                            );
                                            match peer.apply_answer(&clean_ans) {
                                                Ok(()) => Ok(peer.start()),
                                                Err(e) => Err(e.to_string()),
                                            }
                                        }
                                        Err(e) => Err(e.to_string()),
                                    }
                                }
                                Err(e) => Err(e.to_string()),
                            }
                        }
                    };
                    match peer_res {
                        Ok(peer) => {
                            audio_pair = Some((audio_sfu, peer));
                            break;
                        }
                        Err(err_msg) => {
                            warn!(error = %err_msg, attempt, "BBB 3.0 SFU audio handshake failed");
                            audio_sfu.close();
                        }
                    }
                }
                Err(e) => {
                    warn!(error = %e, attempt, "BBB 3.0 SFU audio WS connect failed");
                }
            }
            if attempt < 2 {
                tokio::time::sleep(std::time::Duration::from_millis(300)).await;
            }
        }
        if audio_pair.is_none() {
            warn!(
                "Continuing BBB 3.0 SFU bridge with video/screenshare active (audio unavailable)"
            );
        }

        let (outbound_tx, mut outbound_rx) = mpsc::channel::<WebRtcOutboundSample>(128);
        let (inbound_tx, inbound_rx) = broadcast::channel::<WebRtcInboundSample>(512);
        let (_speakers_tx, speakers_rx) = broadcast::channel::<Vec<(String, f32)>>(16);
        let (cmd_tx, mut cmd_rx) = mpsc::channel::<WebRtcMediaCommand>(32);
        let (codec_tx, negotiated_video_codec) =
            tokio::sync::watch::channel(conflux_media::VideoCodec::Vp8);

        // Forward inbound SFU audio samples into the shared ConferenceMediaBridge
        let (audio_sfu_opt, audio_peer_opt) = match audio_pair {
            Some((sfu, peer)) => (Some(sfu), Some(peer)),
            None => (None, None),
        };
        let mut audio_peer_opt = audio_peer_opt;
        let audio_rx_task = if let Some(ref mut audio_peer) = audio_peer_opt {
            let mut audio_in_rx = std::mem::replace(&mut audio_peer.inbound_rx, mpsc::channel(1).1);
            let inbound_tx_audio = inbound_tx.clone();
            Some(tokio::spawn(async move {
                while let Some(sample) = audio_in_rx.recv().await {
                    let _ = inbound_tx_audio.send(sample);
                }
            }))
        } else {
            None
        };

        let (audio_out_tx, mut audio_out_rx) =
            tokio::sync::watch::channel::<Option<mpsc::Sender<WebRtcOutboundSample>>>(
                audio_peer_opt.as_ref().map(|p| p.outbound_tx.clone()),
            );
        let (cam_out_tx, mut cam_out_rx) =
            tokio::sync::watch::channel::<Option<mpsc::Sender<WebRtcOutboundSample>>>(None);
        let (screen_out_tx, mut screen_out_rx) =
            tokio::sync::watch::channel::<Option<mpsc::Sender<WebRtcOutboundSample>>>(None);
        let (screen_has_audio_tx, mut screen_has_audio_rx) = tokio::sync::watch::channel(false);

        // Lock-free outbound demuxer (zero mutex locks per frame, hot-swappable on SFU rebuild!)
        let outbound_router_task = tokio::spawn(async move {
            let mut active_audio_tx = audio_out_rx.borrow().clone();
            let mut active_cam_tx = cam_out_rx.borrow().clone();
            let mut active_screen_tx = screen_out_rx.borrow().clone();
            let mut active_screen_audio = *screen_has_audio_rx.borrow();
            loop {
                tokio::select! {
                    biased;
                    changed = audio_out_rx.changed() => {
                        if changed.is_ok() {
                            active_audio_tx = audio_out_rx.borrow_and_update().clone();
                        }
                    }
                    changed = cam_out_rx.changed() => {
                        if changed.is_ok() {
                            active_cam_tx = cam_out_rx.borrow_and_update().clone();
                        }
                    }
                    changed = screen_out_rx.changed() => {
                        if changed.is_ok() {
                            active_screen_tx = screen_out_rx.borrow_and_update().clone();
                        }
                    }
                    changed = screen_has_audio_rx.changed() => {
                        if changed.is_ok() {
                            active_screen_audio = *screen_has_audio_rx.borrow_and_update();
                        }
                    }
                    maybe_sample = outbound_rx.recv() => {
                        let Some(sample) = maybe_sample else {
                            break;
                        };
                        match sample.kind {
                            WebRtcMediaKind::Audio => {
                                if let Some(ref atx) = active_audio_tx {
                                    let _ = atx.try_send(sample);
                                }
                            }
                            WebRtcMediaKind::ScreenAudio => {
                                if active_screen_audio
                                    && let Some(ref stx) = active_screen_tx
                                {
                                    let _ = stx.try_send(sample);
                                }
                            }
                            WebRtcMediaKind::Video => {
                                if let Some(ref vtx) = active_cam_tx {
                                    let _ = vtx.try_send(sample);
                                }
                            }
                            WebRtcMediaKind::ScreenVideo => {
                                if let Some(ref stx) = active_screen_tx {
                                    let _ = stx.try_send(sample);
                                }
                            }
                        }
                    }
                }
            }
        });

        // Subscribe to remote BBB 3.0 camera streams (`user_camera`) AND remote screenshares (`screenshare`)
        let self_uid = self
            .client
            .self_user_id()
            .await
            .unwrap_or_else(|| "conflux".into());
        let mut bbb_events = self.client.subscribe();
        let bbb_client_view = self.client.clone();
        let ws_sfu_view = ws_sfu_url.clone();
        let tok_view = token.clone();
        let cookie_view = cookie.clone();
        let self_uid_view = self_uid.clone();
        let inbound_tx_cam = inbound_tx.clone();
        let local_sharing_screen = Arc::new(std::sync::atomic::AtomicBool::new(false));
        let local_sharing_view = Arc::clone(&local_sharing_screen);
        let sfu_closed = Arc::new(std::sync::atomic::AtomicBool::new(false));
        let quality = Arc::new(conflux_media::AdaptiveVideoQuality::new(
            conflux_media::AdaptiveBitrateConfig::webrtc_camera(),
        ));
        let quality_for_cam_policy = Arc::clone(&quality);
        let (viewport_vis_tx, mut viewport_vis_rx) = mpsc::channel::<(String, bool)>(64);
        let sfu_closed_view = Arc::clone(&sfu_closed);
        let remote_cam_handles: Arc<
            std::sync::Mutex<HashMap<String, (BbbSfuClient, WebRtcHandle)>>,
        > = Arc::new(std::sync::Mutex::new(HashMap::new()));
        let remote_cams_bg = Arc::clone(&remote_cam_handles);
        let remote_screen_handle: Arc<std::sync::Mutex<Option<(BbbSfuClient, WebRtcHandle)>>> =
            Arc::new(std::sync::Mutex::new(None));
        let remote_screen_bg = Arc::clone(&remote_screen_handle);
        let remote_cam_task = tokio::spawn(async move {
            // Seed with already-active remote cameras & screenshare so late-starting media bridges
            // never miss streams that were started before we joined!
            let mut initial_events: Vec<BbbEvent> = Vec::new();
            let existing_cams = bbb_client_view.active_camera_streams().await;
            if !existing_cams.is_empty() {
                initial_events.push(BbbEvent::CameraStreamsUpdated(existing_cams));
            }
            if bbb_client_view.has_active_screenshare().await {
                initial_events.push(BbbEvent::ScreenShareStarted {
                    presenter_id: "presenter".into(),
                    presenter_name: "Presenter".into(),
                });
            }
            let connecting_cams: Arc<Mutex<HashSet<String>>> = Arc::new(Mutex::new(HashSet::new()));
            let shared_wanted_ids: Arc<std::sync::Mutex<HashSet<String>>> =
                Arc::new(std::sync::Mutex::new(HashSet::new()));
            let mut latest_streams: Vec<(String, String, String)> = Vec::new();
            let mut prev_active_ids: HashSet<String> = HashSet::new();
            let mut hidden_mids: HashSet<String> = HashSet::new();
            let mut cam_policy = bbb_client_view.camera_quality_policy().await;
            let mut is_privileged = bbb_client_view.is_presenter().await;
            let mut last_threshold_change: Option<tokio::time::Instant> = None;
            let mut initial_iter = initial_events.into_iter();
            loop {
                let mut reconcile_cameras = false;
                let ev_opt: Option<BbbEvent> = if let Some(seed_ev) = initial_iter.next() {
                    Some(seed_ev)
                } else {
                    tokio::select! {
                        res = bbb_events.recv() => match res {
                            Ok(ev) => Some(ev),
                            Err(broadcast::error::RecvError::Lagged(skipped)) => {
                                warn!(skipped, "BBB 3.0 SFU remote-viewer event receiver lagged");
                                continue;
                            }
                            Err(broadcast::error::RecvError::Closed) => break,
                        },
                        maybe_vis = viewport_vis_rx.recv() => {
                            if let Some((mid, visible)) = maybe_vis {
                                let changed = if visible {
                                    hidden_mids.remove(&mid)
                                } else {
                                    hidden_mids.insert(mid)
                                };
                                if changed {
                                    reconcile_cameras = true;
                                }
                            }
                            None
                        }
                    }
                };
                if let Some(ev) = ev_opt {
                    match ev {
                        BbbEvent::ScreenShareStarted { .. } => {
                            if local_sharing_view.load(std::sync::atomic::Ordering::Relaxed)
                                || remote_screen_bg.lock().is_ok_and(|g| g.is_some())
                            {
                                continue;
                            }
                            let Some((meeting_id, voice_conf, user_id, user_name)) =
                                bbb_client_view.screenshare_context().await
                            else {
                                warn!(
                                    "Skipping BBB 3.0 SFU screenshare viewer: missing meeting/voiceBridge context"
                                );
                                continue;
                            };
                            let Ok(sfu) = BbbSfuClient::connect_with_cookie(
                                &ws_sfu_view,
                                &tok_view,
                                cookie_view.as_deref(),
                            )
                            .await
                            else {
                                continue;
                            };
                            let remote_has_audio =
                                bbb_client_view.active_screenshare_has_audio().await;
                            let params = SfuScreenshareParams {
                                internal_meeting_id: &meeting_id,
                                voice_bridge: &voice_conf,
                                user_name: &user_name,
                                caller_name: &user_id,
                                has_audio: remote_has_audio,
                                content_type: "screenshare",
                                bitrate: 1500,
                                width: 0,
                                height: 0,
                            };
                            match sfu.start_screenshare_viewer(&params).await {
                                Ok(offer_sdp) => {
                                    let clean_offer = sanitize_sfu_sdp(&offer_sdp, "0");
                                    match WebRtcPeer::accept_offer(&clean_offer, bind_addr).await {
                                        Ok((peer, ans_sdp)) => {
                                            if sfu
                                                .send_screenshare_subscriber_answer(
                                                    &voice_conf,
                                                    &user_id,
                                                    &ans_sdp,
                                                )
                                                .await
                                                .is_ok()
                                            {
                                                let mut handle = peer.start();
                                                let mut ss_rx = std::mem::replace(
                                                    &mut handle.inbound_rx,
                                                    mpsc::channel(1).1,
                                                );
                                                let fwd = inbound_tx_cam.clone();
                                                tokio::spawn(async move {
                                                    while let Some(mut sample) = ss_rx.recv().await
                                                    {
                                                        if sample.kind == WebRtcMediaKind::Audio {
                                                            sample.mid =
                                                                "screenshare-audio".to_string();
                                                        } else {
                                                            sample.mid = "screenshare".to_string();
                                                            sample.label =
                                                                Some("Screen Share".to_string());
                                                        }
                                                        let _ = fwd.send(sample);
                                                    }
                                                });
                                                info!(
                                                    has_audio = remote_has_audio,
                                                    "Subscribed to remote BBB 3.0 SFU screen share"
                                                );
                                                if sfu_closed_view
                                                    .load(std::sync::atomic::Ordering::Relaxed)
                                                {
                                                    handle.stop();
                                                    sfu.close();
                                                } else if let Ok(mut g) = remote_screen_bg.lock() {
                                                    *g = Some((sfu, handle));
                                                }
                                            } else {
                                                sfu.close();
                                            }
                                        }
                                        Err(e) => {
                                            warn!(error = %e, "BBB 3.0 SFU screenshare accept_offer failed");
                                            sfu.close();
                                        }
                                    }
                                }
                                Err(e) => {
                                    warn!(error = %e, "BBB 3.0 SFU screenshare viewer start failed");
                                    sfu.close();
                                }
                            }
                        }
                        BbbEvent::ScreenShareStopped { .. } => {
                            let taken = remote_screen_bg.lock().ok().and_then(|mut g| g.take());
                            if let Some((sfu, peer)) = taken {
                                peer.stop();
                                sfu.close();
                                let _ = inbound_tx_cam
                                    .send(WebRtcInboundSample::video_ended("screenshare"));
                                let _ = inbound_tx_cam
                                    .send(WebRtcInboundSample::audio_ended("screenshare-audio"));
                                info!("Stopped remote BBB 3.0 SFU screen share viewer");
                            }
                        }
                        BbbEvent::CameraQualityPolicyUpdated(pol) => {
                            cam_policy = pol;
                            reconcile_cameras = true;
                        }
                        BbbEvent::SelfRoleUpdated { is_presenter, .. } => {
                            if is_privileged != is_presenter {
                                is_privileged = is_presenter;
                                reconcile_cameras = true;
                            }
                        }
                        BbbEvent::CameraStreamsUpdated(streams) => {
                            latest_streams = streams;
                            reconcile_cameras = true;
                        }
                        _ => {}
                    }
                }
                if reconcile_cameras {
                    // 1. Outbound BBB 3.0 `cameraQualityThresholds` bitrate + resolution step-down / restore
                    //    (debounced by `cam_policy.debounce_ms` to avoid resolution thrashing).
                    let cap_bps = cam_policy
                        .resolve_bitrate_cap_bps(latest_streams.len(), is_privileged)
                        .unwrap_or(0);
                    let max_h = cam_policy
                        .resolve_max_height(latest_streams.len(), is_privileged)
                        .unwrap_or(0);
                    let debounce_ok = last_threshold_change.is_none_or(|t| {
                        t.elapsed() >= std::time::Duration::from_millis(cam_policy.debounce_ms)
                    });
                    if (cap_bps != quality_for_cam_policy.external_cap_bps()
                        || max_h != quality_for_cam_policy.external_max_height())
                        && debounce_ok
                    {
                        last_threshold_change = Some(tokio::time::Instant::now());
                        let applied = quality_for_cam_policy.set_external_cap_bps(cap_bps);
                        let applied_h = quality_for_cam_policy.set_external_max_height(max_h);
                        info!(
                            active_cameras = latest_streams.len(),
                            cap_kbps = cap_bps / 1000,
                            applied_kbps = applied / 1000,
                            max_height = applied_h,
                            is_privileged,
                            "BBB 3.0 cameraQualityThresholds updated outbound bitrate & resolution cap"
                        );
                    }

                    // 2. Inbound BBB 3.0 webcam pagination & Focus-mode visibility subscription
                    let all_active_ids: HashSet<String> =
                        latest_streams.iter().map(|(s, _, _)| s.clone()).collect();
                    // Prune departed cameras from `hidden_mids` so it never grows unboundedly,
                    // and emit `video_ended` for any remote camera that stopped while paused
                    // off-screen (already absent from `remote_cams_bg`) so no frozen zombie tile
                    // lingers on stage.
                    for gone in prev_active_ids.difference(&all_active_ids) {
                        hidden_mids.remove(gone);
                        let is_self_cam = *gone == self_uid_view
                            || gone.starts_with(&format!("{self_uid_view}_"));
                        if !is_self_cam
                            && !remote_cams_bg.lock().is_ok_and(|m| m.contains_key(gone))
                        {
                            let _ =
                                inbound_tx_cam.send(WebRtcInboundSample::video_ended(gone.clone()));
                        }
                    }
                    prev_active_ids = all_active_ids.clone();
                    let max_subs = if cam_policy.pagination_enabled {
                        cam_policy.max_visible_webcams.max(1)
                    } else {
                        usize::MAX
                    };
                    let mut wanted_streams: Vec<(String, String, String)> = Vec::new();
                    for (stream_id, user_id, user_name) in &latest_streams {
                        if *user_id == self_uid_view
                            || *stream_id == self_uid_view
                            || stream_id.starts_with(&format!("{self_uid_view}_"))
                        {
                            continue;
                        }
                        if hidden_mids.contains(stream_id) {
                            continue;
                        }
                        if wanted_streams.len() >= max_subs {
                            break;
                        }
                        wanted_streams.push((
                            stream_id.clone(),
                            user_id.clone(),
                            user_name.clone(),
                        ));
                    }
                    let wanted_ids: HashSet<String> =
                        wanted_streams.iter().map(|(s, _, _)| s.clone()).collect();
                    if let Ok(mut sw) = shared_wanted_ids.lock() {
                        *sw = wanted_ids.clone();
                    }

                    if let Ok(mut map) = remote_cams_bg.lock() {
                        let drop_ids: Vec<String> = map
                            .keys()
                            .filter(|k| !wanted_ids.contains(*k))
                            .cloned()
                            .collect();
                        for sid in drop_ids {
                            if let Some((sfu, peer)) = map.remove(&sid) {
                                peer.stop();
                                sfu.close();
                                // Only emit `video_ended` if the remote user actually stopped
                                // their camera; when merely paused by pagination/Focus-mode,
                                // preserve the tile slot so returning restores smoothly.
                                if !all_active_ids.contains(&sid) {
                                    let _ =
                                        inbound_tx_cam.send(WebRtcInboundSample::video_ended(sid));
                                } else {
                                    info!(%sid, "Paused off-screen BBB 3.0 SFU webcam viewer");
                                }
                            }
                        }
                    }
                    for (stream_id, _user_id, user_name) in wanted_streams {
                        if remote_cams_bg
                            .lock()
                            .is_ok_and(|m| m.contains_key(&stream_id))
                            || !connecting_cams.lock().await.insert(stream_id.clone())
                        {
                            continue;
                        }
                        // Spawn per-camera SFU subscription so slow WS/SDP handshakes never stall bbb_events
                        let ws_sfu_c = ws_sfu_view.clone();
                        let tok_c = tok_view.clone();
                        let cookie_c = cookie_view.clone();
                        let inbound_c = inbound_tx_cam.clone();
                        let cams_c = Arc::clone(&remote_cams_bg);
                        let conn_c = Arc::clone(&connecting_cams);
                        let closed_c = Arc::clone(&sfu_closed_view);
                        let wanted_c = Arc::clone(&shared_wanted_ids);
                        tokio::spawn(async move {
                            let res: Option<(BbbSfuClient, WebRtcHandle)> = async {
                                let sfu = BbbSfuClient::connect_with_cookie(
                                    &ws_sfu_c,
                                    &tok_c,
                                    cookie_c.as_deref(),
                                )
                                .await
                                .ok()?;
                                let Ok(offer_sdp) = sfu.start_video_viewer(&stream_id).await else {
                                    sfu.close();
                                    return None;
                                };
                                let clean_offer = sanitize_sfu_sdp(&offer_sdp, "0");
                                let Ok((peer, ans_sdp)) =
                                    WebRtcPeer::accept_offer(&clean_offer, bind_addr).await
                                else {
                                    sfu.close();
                                    return None;
                                };
                                if sfu
                                    .send_video_subscriber_answer(&stream_id, &ans_sdp)
                                    .await
                                    .is_err()
                                {
                                    sfu.close();
                                    return None;
                                }
                                let mut handle = peer.start();
                                let mut cam_rx =
                                    std::mem::replace(&mut handle.inbound_rx, mpsc::channel(1).1);
                                let sid_tag = stream_id.clone();
                                let label_tag = if user_name.trim().is_empty() {
                                    "Participant".to_string()
                                } else {
                                    user_name
                                };
                                tokio::spawn(async move {
                                    while let Some(mut sample) = cam_rx.recv().await {
                                        sample.mid = sid_tag.clone();
                                        sample.label = Some(label_tag.clone());
                                        let _ = inbound_c.send(sample);
                                    }
                                });
                                Some((sfu, handle))
                            }
                            .await;
                            conn_c.lock().await.remove(&stream_id);
                            if let Some((sfu, handle)) = res {
                                // Check `closed_c` AND `wanted_c` while holding `cams_c` so a camera
                                // that departed/hid mid-handshake can never leak a zombie viewer.
                                let keep = if let Ok(mut m) = cams_c.lock() {
                                    let still_wanted =
                                        wanted_c.lock().is_ok_and(|w| w.contains(&stream_id));
                                    if closed_c.load(std::sync::atomic::Ordering::Relaxed)
                                        || !still_wanted
                                    {
                                        false
                                    } else {
                                        info!(%stream_id, "Subscribed to remote BBB 3.0 SFU webcam");
                                        m.insert(stream_id, (sfu, handle));
                                        return;
                                    }
                                } else {
                                    false
                                };
                                if !keep {
                                    handle.stop();
                                    sfu.close();
                                }
                            }
                        });
                    }
                }
            }
        });

        // Control command loop: mic mute, outbound camera share/stop, outbound screenshare send/stop, clean close
        let bbb_client = self.client.clone();
        let events_tx_sfu = self.events_tx.clone();
        // WeakSender breaks the cmd_tx <-> cmd_rx cycle if ConferenceMediaBridge is dropped without Close
        let cmd_tx_self = cmd_tx.downgrade();
        let audio_sfu_events_tx = self.events_tx.clone();
        let audio_sfu_ws_dropped =
            Arc::new(std::sync::atomic::AtomicBool::new(audio_sfu_opt.is_none()));
        if audio_sfu_opt.is_none() {
            let _ = audio_sfu_events_tx.send(ConferenceEvent::Error(
                "BBB audio connection failed — reconnecting…".into(),
            ));
        }
        let audio_sfu_ws_dropped_watch = Arc::clone(&audio_sfu_ws_dropped);
        let audio_sfu_watch = audio_sfu_opt.as_ref().map(|audio_sfu| {
            let mut audio_sfu_ev = audio_sfu.subscribe();
            tokio::spawn(async move {
                loop {
                    let ev = match audio_sfu_ev.recv().await {
                        Ok(ev) => ev,
                        Err(broadcast::error::RecvError::Lagged(skipped)) => {
                            warn!(skipped, "BBB 3.0 SFU audio event receiver lagged");
                            continue;
                        }
                        Err(broadcast::error::RecvError::Closed) => break,
                    };
                    match ev {
                        SfuEvent::Disconnected { reason } => {
                            warn!(%reason, "BBB 3.0 SFU audio WebSocket interrupted — scheduling reconnect");
                            audio_sfu_ws_dropped_watch
                                .store(true, std::sync::atomic::Ordering::Relaxed);
                            let _ = audio_sfu_events_tx.send(ConferenceEvent::Error(format!(
                                "BBB audio stream interrupted — reconnecting… ({reason})"
                            )));
                            break;
                        }
                        SfuEvent::Error { code, reason } => {
                            warn!(code, %reason, "BBB 3.0 SFU audio error");
                            let _ = audio_sfu_events_tx.send(ConferenceEvent::Error(format!(
                                "BBB audio error ({code}): {reason}"
                            )));
                        }
                        _ => {}
                    }
                }
            })
        });
        static CAM_STREAM_COUNTER: std::sync::atomic::AtomicU64 =
            std::sync::atomic::AtomicU64::new(1);
        let keyframe_requested = Arc::new(std::sync::atomic::AtomicBool::new(false));
        let keyframe_for_sfu = Arc::clone(&keyframe_requested);
        let screen_keyframe_requested = Arc::new(std::sync::atomic::AtomicBool::new(false));
        let screen_keyframe_for_sfu = Arc::clone(&screen_keyframe_requested);
        let quality_for_sfu = Arc::clone(&quality);
        let sfu_self_cmd_tx = cmd_tx.downgrade();
        let sfu_watchdog_events_tx = self.events_tx.clone();
        let sfu_ctrl_task = tokio::spawn(async move {
            // RAII drop guard guarantees that even if `sfu_ctrl_task` is aborted immediately by
            // `BbbBackend::leave()` or `Drop` (before reaching the post-loop cleanup block),
            // every child task is aborted and every SFU WebSocket + `str0m` peer is closed.
            struct SfuAbortGuard {
                sfu_closed: Arc<std::sync::atomic::AtomicBool>,
                fixed_tasks: Vec<tokio::task::JoinHandle<()>>,
                cam_announce_task: Option<tokio::task::JoinHandle<()>>,
                screen_watch_task: Option<tokio::task::JoinHandle<()>>,
                audio_sfu_opt: Option<BbbSfuClient>,
                audio_peer_opt: Option<WebRtcHandle>,
                audio_rx_task: Option<tokio::task::JoinHandle<()>>,
                audio_sfu_watch: Option<tokio::task::JoinHandle<()>>,
                active_cam_sfu: Option<(String, BbbSfuClient, WebRtcHandle)>,
                active_screen_sfu: Option<(BbbSfuClient, WebRtcHandle)>,
                remote_cam_handles:
                    Arc<std::sync::Mutex<HashMap<String, (BbbSfuClient, WebRtcHandle)>>>,
                remote_screen_handle: Arc<std::sync::Mutex<Option<(BbbSfuClient, WebRtcHandle)>>>,
            }
            impl Drop for SfuAbortGuard {
                fn drop(&mut self) {
                    self.sfu_closed
                        .store(true, std::sync::atomic::Ordering::Relaxed);
                    for t in self.fixed_tasks.drain(..) {
                        t.abort();
                    }
                    if let Some(h) = self.cam_announce_task.take() {
                        h.abort();
                    }
                    if let Some(h) = self.screen_watch_task.take() {
                        h.abort();
                    }
                    if let Some(h) = self.audio_rx_task.take() {
                        h.abort();
                    }
                    if let Some(h) = self.audio_sfu_watch.take() {
                        h.abort();
                    }
                    if let Some((sfu, handle)) = self.active_screen_sfu.take() {
                        handle.stop();
                        sfu.close();
                    }
                    if let Some((_, sfu, handle)) = self.active_cam_sfu.take() {
                        handle.stop();
                        sfu.close();
                    }
                    if let Ok(mut g) = self.remote_screen_handle.lock()
                        && let Some((sfu, peer)) = g.take()
                    {
                        peer.stop();
                        sfu.close();
                    }
                    if let Ok(mut map) = self.remote_cam_handles.lock() {
                        for (_, (sfu, peer)) in map.drain() {
                            peer.stop();
                            sfu.close();
                        }
                    }
                    if let Some(peer) = self.audio_peer_opt.take() {
                        peer.stop();
                    }
                    if let Some(sfu) = self.audio_sfu_opt.take() {
                        sfu.close();
                    }
                }
            }
            let fixed_tasks = vec![outbound_router_task, remote_cam_task];
            let mut guard = SfuAbortGuard {
                sfu_closed: Arc::clone(&sfu_closed),
                fixed_tasks,
                cam_announce_task: None,
                screen_watch_task: None,
                audio_sfu_opt,
                audio_peer_opt,
                audio_rx_task,
                audio_sfu_watch,
                active_cam_sfu: None,
                active_screen_sfu: None,
                remote_cam_handles: Arc::clone(&remote_cam_handles),
                remote_screen_handle: Arc::clone(&remote_screen_handle),
            };
            let mut want_cam = false;
            let mut want_screen = false;
            let mut audio_ice_disc_since: Option<std::time::Instant> = None;
            let mut cam_ice_disc_since: Option<std::time::Instant> = None;
            let mut screen_ice_disc_since: Option<std::time::Instant> = None;
            let inbound_tx_audio_reconn = inbound_tx.clone();
            let mut last_screen_dims: (u32, u32) = (1280, 720);
            let mut last_screen_has_audio = false;
            let mut sfu_backoff = crate::resilience::ReconnectBackoff::new(1, 6);
            let mut sfu_watchdog = tokio::time::interval(std::time::Duration::from_secs(2));
            sfu_watchdog.set_missed_tick_behavior(tokio::time::MissedTickBehavior::Delay);
            sfu_watchdog.tick().await;
            loop {
                let cmd = tokio::select! {
                    maybe_cmd = cmd_rx.recv() => {
                        match maybe_cmd {
                            Some(c) => c,
                            None => break,
                        }
                    }
                    _ = sfu_watchdog.tick() => {
                        if !sfu_backoff.is_ready() {
                            continue;
                        }
                        let audio_ws_dead =
                            audio_sfu_ws_dropped.load(std::sync::atomic::Ordering::Relaxed);
                        let audio_ice_dead = guard.audio_peer_opt.as_ref().is_some_and(|h| {
                            matches!(
                                crate::resilience::evaluate_webrtc_health(
                                    h,
                                    &mut audio_ice_disc_since,
                                    std::time::Duration::from_secs(4),
                                    std::time::Duration::from_secs(10),
                                ),
                                crate::resilience::MediaHealthDecision::NeedRebuild { .. }
                            )
                        });
                        if audio_ws_dead || audio_ice_dead {
                            warn!(
                                audio_ws_dead,
                                audio_ice_dead,
                                "BBB 3.0 SFU audio unhealthy — rebuilding audio SFU in-place"
                            );
                            let _ = sfu_watchdog_events_tx.send(ConferenceEvent::Error(
                                "Connection dropped — reconnecting BBB audio…".into(),
                            ));
                            let _ = audio_out_tx.send(None);
                            if let Some(h) = guard.audio_rx_task.take() {
                                h.abort();
                            }
                            if let Some(h) = guard.audio_sfu_watch.take() {
                                h.abort();
                            }
                            if let Some(old_p) = guard.audio_peer_opt.take() {
                                old_p.stop();
                            }
                            if let Some(old_s) = guard.audio_sfu_opt.take() {
                                old_s.close();
                            }
                            audio_ice_disc_since = None;
                            audio_sfu_ws_dropped
                                .store(false, std::sync::atomic::Ordering::Relaxed);
                            if let Ok(new_sfu) = BbbSfuClient::connect_with_cookie(
                                &ws_sfu_url,
                                &token,
                                cookie.as_deref(),
                            )
                            .await
                            {
                                let rebuilt = match new_sfu
                                    .start_audio_server_offered(SfuRole::SendRecv, true)
                                    .await
                                {
                                    Ok(server_offer_sdp) => {
                                        let clean_offer = sanitize_sfu_sdp(&server_offer_sdp, "0");
                                        match WebRtcPeer::accept_offer(&clean_offer, bind_addr).await
                                        {
                                            Ok((peer, answer_sdp))
                                                if new_sfu
                                                    .send_audio_subscriber_answer(
                                                        SfuRole::SendRecv,
                                                        &answer_sdp,
                                                    )
                                                    .await
                                                    .is_ok() =>
                                            {
                                                Some(peer.start())
                                            }
                                            _ => None,
                                        }
                                    }
                                    Err(_) => None,
                                };
                                if let Some(mut new_peer) = rebuilt {
                                    let _ = audio_out_tx.send(Some(new_peer.outbound_tx.clone()));
                                    let mut new_in_rx = std::mem::replace(
                                        &mut new_peer.inbound_rx,
                                        mpsc::channel(1).1,
                                    );
                                    let fwd_tx = inbound_tx_audio_reconn.clone();
                                    guard.audio_rx_task = Some(tokio::spawn(async move {
                                        while let Some(sample) = new_in_rx.recv().await {
                                            let _ = fwd_tx.send(sample);
                                        }
                                    }));
                                    let mut watch_rx = new_sfu.subscribe();
                                    let drop_flag = Arc::clone(&audio_sfu_ws_dropped);
                                    let ev_tx = sfu_watchdog_events_tx.clone();
                                    guard.audio_sfu_watch = Some(tokio::spawn(async move {
                                        while let Ok(ev) = watch_rx.recv().await {
                                            if let SfuEvent::Disconnected { reason } = ev {
                                                drop_flag.store(
                                                    true,
                                                    std::sync::atomic::Ordering::Relaxed,
                                                );
                                                let _ = ev_tx.send(ConferenceEvent::Error(format!(
                                                    "BBB audio stream interrupted — reconnecting… ({reason})"
                                                )));
                                                break;
                                            }
                                        }
                                    }));
                                    guard.audio_peer_opt = Some(new_peer);
                                    guard.audio_sfu_opt = Some(new_sfu);
                                    sfu_backoff.record_success();
                                    let _ = sfu_watchdog_events_tx.send(
                                        ConferenceEvent::StateChanged(ConferenceState::Connected),
                                    );
                                    info!("Reconnected BBB 3.0 SFU audio in-place");
                                } else {
                                    new_sfu.close();
                                    audio_sfu_ws_dropped
                                        .store(true, std::sync::atomic::Ordering::Relaxed);
                                    sfu_backoff.record_failure();
                                }
                            } else {
                                audio_sfu_ws_dropped
                                    .store(true, std::sync::atomic::Ordering::Relaxed);
                                sfu_backoff.record_failure();
                            }
                        }
                        let cam_dead = guard.active_cam_sfu.as_ref().is_some_and(|(_, _, h)| {
                            matches!(
                                crate::resilience::evaluate_webrtc_health(
                                    h,
                                    &mut cam_ice_disc_since,
                                    std::time::Duration::from_secs(4),
                                    std::time::Duration::from_secs(10),
                                ),
                                crate::resilience::MediaHealthDecision::NeedRebuild { .. }
                            )
                        });
                        if cam_dead || (want_cam && guard.active_cam_sfu.is_none()) {
                            if cam_dead {
                                warn!("BBB 3.0 SFU camera ICE disconnected — rebuilding camera SFU in-place");
                                let _ = sfu_watchdog_events_tx.send(ConferenceEvent::Error(
                                    "Connection dropped — reconnecting BBB camera…".into(),
                                ));
                                if let Some((old_name, old_sfu, old_h)) = guard.active_cam_sfu.take() {
                                    let _ = cam_out_tx.send(None);
                                    old_h.stop();
                                    old_sfu.close();
                                    let _ = bbb_client.camera_broadcast_stop(&old_name).await;
                                }
                                cam_ice_disc_since = None;
                            }
                            sfu_backoff.record_failure();
                            let (cam_w, cam_h) = conflux_media::camera_resolution_preset().dimensions();
                            if let Some(tx) = sfu_self_cmd_tx.upgrade() {
                                let _ = tx.try_send(WebRtcMediaCommand::SetCameraActive {
                                    active: true,
                                    width: cam_w as u32,
                                    height: cam_h as u32,
                                });
                            }
                        }
                        let ss_dead = guard.active_screen_sfu.as_ref().is_some_and(|(_, h)| {
                            matches!(
                                crate::resilience::evaluate_webrtc_health(
                                    h,
                                    &mut screen_ice_disc_since,
                                    std::time::Duration::from_secs(4),
                                    std::time::Duration::from_secs(10),
                                ),
                                crate::resilience::MediaHealthDecision::NeedRebuild { .. }
                            )
                        });
                        if ss_dead || (want_screen && guard.active_screen_sfu.is_none()) {
                            if ss_dead {
                                warn!("BBB 3.0 SFU screen share ICE disconnected — rebuilding screen share SFU in-place");
                                let _ = sfu_watchdog_events_tx.send(ConferenceEvent::Error(
                                    "Connection dropped — reconnecting BBB screen share…".into(),
                                ));
                                if let Some((old_sfu, old_h)) = guard.active_screen_sfu.take() {
                                    let _ = screen_out_tx.send(None);
                                    old_h.stop();
                                    old_sfu.close();
                                }
                                screen_ice_disc_since = None;
                            }
                            sfu_backoff.record_failure();
                            if let Some(tx) = sfu_self_cmd_tx.upgrade() {
                                let _ = tx.try_send(WebRtcMediaCommand::SetScreenShareActive {
                                    active: true,
                                    width: last_screen_dims.0,
                                    height: last_screen_dims.1,
                                    has_audio: last_screen_has_audio,
                                });
                            }
                        }
                        continue;
                    }
                };
                match cmd {
                    WebRtcMediaCommand::SetMicMuted(muted) => {
                        let _ = bbb_client.set_audio_muted(muted).await;
                    }
                    WebRtcMediaCommand::SetCameraActive { active, .. } => {
                        want_cam = active;
                        if active {
                            if let Some((_, _, ref handle)) = guard.active_cam_sfu {
                                let _ = cam_out_tx.send(Some(handle.outbound_tx.clone()));
                                continue;
                            }
                            let cam_seq = CAM_STREAM_COUNTER
                                .fetch_add(1, std::sync::atomic::Ordering::Relaxed);
                            let cam_stream_name = format!("{self_uid}_conflux_cam{cam_seq}");
                            match BbbSfuClient::connect_with_cookie(
                                &ws_sfu_url,
                                &token,
                                cookie.as_deref(),
                            )
                            .await
                            {
                                Ok(cam_sfu) => {
                                    match WebRtcPeer::new_offerer(WebRtcSessionConfig {
                                        audio: false,
                                        video: true,
                                        direction: WebRtcDirection::SendOnly,
                                        bind_addr,
                                        opus_vp8_only: false,
                                        video_codec_policy:
                                            conflux_media::webrtc::WebRtcVideoCodecPolicy::Auto,
                                        // mediasoup `bbb-webrtc-sfu` video answers advertise
                                        // `a=fingerprint:sha-384`, which `str0m` 0.26 cannot hash.
                                        verify_fingerprint: false,
                                        keyframe_flag: Some(Arc::clone(&keyframe_for_sfu)),
                                        quality: Some(Arc::clone(&quality_for_sfu)),
                                        turn_servers: turn_servers_for_sfu.clone(),
                                        ..Default::default()
                                    })
                                    .await
                                    {
                                        Ok((mut peer, offer_sdp)) => {
                                            match cam_sfu
                                                .start_media(
                                                    SfuMediaType::Video,
                                                    SfuRole::Share,
                                                    Some(&cam_stream_name),
                                                    &offer_sdp,
                                                )
                                                .await
                                            {
                                                Ok(ans_sdp) => {
                                                    let normalized_ans = sanitize_sfu_sdp(
                                                        &ans_sdp,
                                                        peer.video_mid_str()
                                                            .as_deref()
                                                            .unwrap_or("0"),
                                                    );
                                                    match peer.apply_answer(&normalized_ans) {
                                                        Ok(_) => {
                                                            let _ = codec_tx.send(
                                                                peer.negotiated_video_codec(),
                                                            );
                                                            let handle = peer.start();
                                                            let _ = cam_out_tx.send(Some(
                                                                handle.outbound_tx.clone(),
                                                            ));
                                                            sfu_backoff.record_success();
                                                            let _ = events_tx_sfu.send(
                                                                ConferenceEvent::StateChanged(
                                                                    ConferenceState::Connected,
                                                                ),
                                                            );
                                                            let cam_connected =
                                                                handle.connected_flag();
                                                            let cam_tx_frames =
                                                                handle.tx_video_counter();
                                                            // Wait for `bbb-webrtc-sfu` `playStart` (media FLOWING) before
                                                            // announcing `cameraBroadcastStart` via GraphQL, matching official
                                                            // BBB 3.0 `VideoProvider.handlePlayStart` so viewers subscribe to a
                                                            // live flowing producer instead of a not-yet-connected peer.
                                                            let mut cam_ev = cam_sfu.subscribe();
                                                            let bbb_ann = bbb_client.clone();
                                                            let stream_ann =
                                                                cam_stream_name.clone();
                                                            if let Some(prev) =
                                                                guard.cam_announce_task.take()
                                                            {
                                                                prev.abort();
                                                            }
                                                            guard.cam_announce_task = Some(
                                                                tokio::spawn(async move {
                                                                    let got_play_start = tokio::time::timeout(
                                                                    std::time::Duration::from_secs(4),
                                                                    async {
                                                                        loop {
                                                                            let ev = match cam_ev.recv().await {
                                                                                Ok(ev) => ev,
                                                                                Err(broadcast::error::RecvError::Lagged(skipped)) => {
                                                                                    warn!(skipped, "BBB 3.0 SFU camera playStart receiver lagged");
                                                                                    continue;
                                                                                }
                                                                                Err(broadcast::error::RecvError::Closed) => return false,
                                                                            };
                                                                            match ev {
                                                                                SfuEvent::PlayStart { .. } => {
                                                                                    return true;
                                                                                }
                                                                                SfuEvent::Error { code, reason } => {
                                                                                    warn!(code, %reason, "BBB 3.0 SFU camera error while waiting for playStart");
                                                                                    return false;
                                                                                }
                                                                                SfuEvent::Disconnected { reason } => {
                                                                                    warn!(%reason, "BBB 3.0 SFU camera WS closed while waiting for playStart");
                                                                                    return false;
                                                                                }
                                                                                _ => {}
                                                                            }
                                                                        }
                                                                    },
                                                                )
                                                                .await
                                                                .unwrap_or(false);
                                                                    info!(
                                                                        %stream_ann,
                                                                        got_play_start,
                                                                        dtls_connected = cam_connected.load(std::sync::atomic::Ordering::Relaxed),
                                                                        tx_video_frames = cam_tx_frames.load(std::sync::atomic::Ordering::Relaxed),
                                                                        "Announcing BBB 3.0 cameraBroadcastStart"
                                                                    );
                                                                    match bbb_ann
                                                                        .camera_broadcast_start(
                                                                            &stream_ann,
                                                                            "camera",
                                                                            false,
                                                                        )
                                                                        .await
                                                                    {
                                                                        Ok(_) => {
                                                                            info!(%stream_ann, "BBB 3.0 cameraBroadcastStart acknowledged");
                                                                        }
                                                                        Err(e) => {
                                                                            warn!(error = %e, %stream_ann, "BBB 3.0 cameraBroadcastStart failed");
                                                                        }
                                                                    }
                                                                    // Monitor subsequent SFU events & log 3s video tx health
                                                                    let health_fut = tokio::time::sleep(std::time::Duration::from_secs(3));
                                                                    tokio::pin!(health_fut);
                                                                    let mut health_logged = false;
                                                                    loop {
                                                                        tokio::select! {
                                                                            _ = &mut health_fut, if !health_logged => {
                                                                                health_logged = true;
                                                                                info!(
                                                                                    %stream_ann,
                                                                                    dtls_connected = cam_connected.load(std::sync::atomic::Ordering::Relaxed),
                                                                                    tx_video_frames = cam_tx_frames.load(std::sync::atomic::Ordering::Relaxed),
                                                                                    "BBB 3.0 SFU outbound camera 3s health check"
                                                                                );
                                                                            }
                                                                            res = cam_ev.recv() => {
                                                                                match res {
                                                                                    Ok(SfuEvent::PlayStop { .. }) => {
                                                                                        warn!(%stream_ann, "BBB 3.0 SFU camera received playStop from server");
                                                                                        break;
                                                                                    }
                                                                                    Ok(SfuEvent::Error { code, reason }) => {
                                                                                        warn!(code, %reason, %stream_ann, "BBB 3.0 SFU camera runtime error");
                                                                                    }
                                                                                    Ok(SfuEvent::Disconnected { reason }) => {
                                                                                        warn!(%reason, %stream_ann, "BBB 3.0 SFU camera WebSocket disconnected");
                                                                                        break;
                                                                                    }
                                                                                    Err(broadcast::error::RecvError::Lagged(skipped)) => {
                                                                                        warn!(skipped, %stream_ann, "BBB 3.0 SFU camera health receiver lagged");
                                                                                    }
                                                                                    Err(broadcast::error::RecvError::Closed) => break,
                                                                                    _ => {}
                                                                                }
                                                                            }
                                                                        }
                                                                    }
                                                                }),
                                                            );
                                                            info!(
                                                                %cam_stream_name,
                                                                "Started BBB 3.0 SFU webcam publish (awaiting playStart)"
                                                            );
                                                            guard.active_cam_sfu = Some((
                                                                cam_stream_name,
                                                                cam_sfu,
                                                                handle,
                                                            ));
                                                        }
                                                        Err(e) => {
                                                            warn!(
                                                                error = %e,
                                                                ans_sdp = %crate::protocol::redact_sdp(&normalized_ans),
                                                                "BBB 3.0 SFU camera apply_answer failed"
                                                            );
                                                            cam_sfu.close();
                                                        }
                                                    }
                                                }
                                                Err(e) => {
                                                    warn!(error = %e, "BBB 3.0 SFU camera start failed");
                                                    cam_sfu.close();
                                                }
                                            }
                                        }
                                        Err(e) => {
                                            warn!(error = %e, "WebRtcPeer camera offer failed");
                                            cam_sfu.close();
                                        }
                                    }
                                }
                                Err(e) => warn!(error = %e, "BBB 3.0 SFU camera WS connect failed"),
                            }
                        } else if !active
                            && let Some((active_cam_name, cam_sfu, handle)) =
                                guard.active_cam_sfu.take()
                        {
                            if let Some(h) = guard.cam_announce_task.take() {
                                h.abort();
                            }
                            let _ = cam_out_tx.send(None);
                            cam_ice_disc_since = None;
                            handle.stop();
                            let _ = cam_sfu
                                .stop_media(
                                    SfuMediaType::Video,
                                    SfuRole::Share,
                                    Some(&active_cam_name),
                                )
                                .await;
                            cam_sfu.close();
                            let _ = bbb_client.camera_broadcast_stop(&active_cam_name).await;
                        }
                    }
                    WebRtcMediaCommand::SetScreenShareActive {
                        active,
                        width,
                        height,
                        has_audio,
                    } => {
                        want_screen = active;
                        if active && guard.active_screen_sfu.is_none() {
                            last_screen_dims = (width.max(640), height.max(360));
                            last_screen_has_audio = has_audio;
                            // BBB 3.0 SFU uses independent mediasoup producers for webcam (`active_cam_sfu`)
                            // and screenshare (`active_screen_sfu`), so keep any active webcam running
                            // concurrently alongside the screen share.
                            if bbb_client.is_moderator().await && !bbb_client.is_presenter().await {
                                let _ = bbb_client.set_presenter(&self_uid).await;
                                // Give akka-bbb-apps a brief moment to apply presenter rights before SFU auth check
                                tokio::time::sleep(std::time::Duration::from_millis(250)).await;
                            }
                            let Some((meeting_id, voice_conf, user_id, user_name)) =
                                bbb_client.screenshare_context().await
                            else {
                                warn!(
                                    "Cannot start BBB 3.0 SFU screen share: missing meetingId/voiceConf"
                                );
                                continue;
                            };
                            // Try native `hasAudio: true` (dual m=audio + m=video) first when requested;
                            // if a BBB 3.0 server rejects screen audio, fall back transparently to video-only.
                            let attempts: &[bool] =
                                if has_audio { &[true, false] } else { &[false] };
                            for &try_audio in attempts {
                                let Ok(ss_sfu) = BbbSfuClient::connect_with_cookie(
                                    &ws_sfu_url,
                                    &token,
                                    cookie.as_deref(),
                                )
                                .await
                                else {
                                    warn!("BBB 3.0 SFU screen share WS connect failed");
                                    break;
                                };
                                let Ok((mut peer, offer_sdp)) =
                                    WebRtcPeer::new_offerer(WebRtcSessionConfig {
                                        audio: false,
                                        screen_audio: try_audio,
                                        video: false,
                                        screen_video: true,
                                        direction: WebRtcDirection::SendOnly,
                                        bind_addr,
                                        opus_vp8_only: false,
                                        video_codec_policy:
                                            conflux_media::webrtc::WebRtcVideoCodecPolicy::Auto,
                                        verify_fingerprint: false,
                                        screen_keyframe_flag: Some(Arc::clone(
                                            &screen_keyframe_for_sfu,
                                        )),
                                        quality: Some(Arc::clone(&quality_for_sfu)),
                                        turn_servers: turn_servers_for_sfu.clone(),
                                        ..Default::default()
                                    })
                                    .await
                                else {
                                    warn!("WebRtcPeer screen share offer failed");
                                    ss_sfu.close();
                                    break;
                                };
                                let params = SfuScreenshareParams {
                                    internal_meeting_id: &meeting_id,
                                    voice_bridge: &voice_conf,
                                    user_name: &user_name,
                                    caller_name: &user_id,
                                    has_audio: try_audio,
                                    content_type: "screenshare",
                                    bitrate: 1500,
                                    width,
                                    height,
                                };
                                match ss_sfu.start_screenshare_sender(&params, &offer_sdp).await {
                                    Ok(ans_sdp) => {
                                        let first_mid = if try_audio {
                                            peer.screen_audio_mid_str()
                                                .or_else(|| peer.screen_video_mid_str())
                                        } else {
                                            peer.screen_video_mid_str()
                                        };
                                        let normalized_ans = sanitize_sfu_sdp(
                                            &ans_sdp,
                                            first_mid.as_deref().unwrap_or("0"),
                                        );
                                        match peer.apply_answer(&normalized_ans) {
                                            Ok(_) => {
                                                let _ =
                                                    codec_tx.send(peer.negotiated_video_codec());
                                                let handle = peer.start();
                                                let _ = screen_has_audio_tx.send(try_audio);
                                                let _ = screen_out_tx
                                                    .send(Some(handle.outbound_tx.clone()));
                                                sfu_backoff.record_success();
                                                let _ = events_tx_sfu.send(
                                                    ConferenceEvent::StateChanged(
                                                        ConferenceState::Connected,
                                                    ),
                                                );
                                                local_sharing_screen.store(
                                                    true,
                                                    std::sync::atomic::Ordering::Relaxed,
                                                );
                                                let ss_connected = handle.connected_flag();
                                                let ss_tx_frames = handle.tx_video_counter();
                                                let mut ss_ev = ss_sfu.subscribe();
                                                let ss_cmd_tx = cmd_tx_self.clone();
                                                let ss_events_tx = events_tx_sfu.clone();
                                                let ss_uid = self_uid.clone();
                                                if let Some(prev) = guard.screen_watch_task.take() {
                                                    prev.abort();
                                                }
                                                guard.screen_watch_task = Some(tokio::spawn(
                                                    async move {
                                                        let health_fut = tokio::time::sleep(
                                                            std::time::Duration::from_secs(3),
                                                        );
                                                        tokio::pin!(health_fut);
                                                        let mut health_logged = false;
                                                        loop {
                                                            tokio::select! {
                                                                _ = &mut health_fut, if !health_logged => {
                                                                    health_logged = true;
                                                                    info!(
                                                                        dtls_connected = ss_connected.load(std::sync::atomic::Ordering::Relaxed),
                                                                        tx_video_frames = ss_tx_frames.load(std::sync::atomic::Ordering::Relaxed),
                                                                        has_audio = try_audio,
                                                                        "BBB 3.0 SFU outbound screen share 3s health check"
                                                                    );
                                                                }
                                                                res = ss_ev.recv() => {
                                                                    match res {
                                                                        Ok(SfuEvent::StopSharing { .. })
                                                                        | Ok(SfuEvent::PlayStop { .. })
                                                                        | Ok(SfuEvent::Disconnected { .. }) => {
                                                                            warn!("BBB 3.0 SFU outbound screen share interrupted by server");
                                                                            if let Some(tx) = ss_cmd_tx.upgrade() {
                                                                                let _ = tx
                                                                                    .send(WebRtcMediaCommand::SetScreenShareActive {
                                                                                        active: false,
                                                                                        width: 0,
                                                                                        height: 0,
                                                                                        has_audio: false,
                                                                                    })
                                                                                    .await;
                                                                            }
                                                                            let _ = ss_events_tx.send(
                                                                                ConferenceEvent::ScreenShareStopped {
                                                                                    presenter_id: ss_uid,
                                                                                },
                                                                            );
                                                                            break;
                                                                        }
                                                                        Ok(SfuEvent::Error { code, reason }) => {
                                                                            warn!(code, %reason, "BBB 3.0 SFU outbound screen share error");
                                                                        }
                                                                        Err(broadcast::error::RecvError::Lagged(skipped)) => {
                                                                            warn!(skipped, "BBB 3.0 SFU screen share watcher lagged");
                                                                        }
                                                                        Err(broadcast::error::RecvError::Closed) => break,
                                                                        _ => {}
                                                                    }
                                                                }
                                                            }
                                                        }
                                                    },
                                                ));
                                                guard.active_screen_sfu = Some((ss_sfu, handle));
                                                info!(
                                                    has_audio = try_audio,
                                                    "Started BBB 3.0 SFU outbound screen share"
                                                );
                                                break;
                                            }
                                            Err(e) => {
                                                warn!(
                                                    error = %e,
                                                    has_audio = try_audio,
                                                    "BBB 3.0 SFU screen share apply_answer failed"
                                                );
                                                ss_sfu.close();
                                            }
                                        }
                                    }
                                    Err(e) => {
                                        warn!(
                                            error = %e,
                                            has_audio = try_audio,
                                            "BBB 3.0 SFU screen share start failed"
                                        );
                                        ss_sfu.close();
                                    }
                                }
                            }
                        } else if !active
                            && let Some((ss_sfu, handle)) = guard.active_screen_sfu.take()
                        {
                            if let Some(h) = guard.screen_watch_task.take() {
                                h.abort();
                            }
                            local_sharing_screen.store(false, std::sync::atomic::Ordering::Relaxed);
                            let _ = screen_has_audio_tx.send(false);
                            let _ = screen_out_tx.send(None);
                            screen_ice_disc_since = None;
                            handle.stop();
                            let _ = ss_sfu
                                .stop_media(SfuMediaType::Screenshare, SfuRole::Send, None)
                                .await;
                            ss_sfu.close();
                            info!("Stopped BBB 3.0 SFU outbound screen share");
                        }
                    }
                    WebRtcMediaCommand::SetRemoteVideoViewport { mid, visible, .. } => {
                        let _ = viewport_vis_tx.try_send((mid, visible));
                    }
                    WebRtcMediaCommand::Close => {
                        break;
                    }
                }
            }
            // Unified post-loop teardown so explicit `Close` / dropped `cmd_tx` send graceful
            // `stop_media` before `guard` drops (and abrupt aborts still run `SfuAbortGuard::drop`).
            guard
                .sfu_closed
                .store(true, std::sync::atomic::Ordering::Relaxed);
            for h in guard.fixed_tasks.drain(..) {
                h.abort();
            }
            if let Some(h) = guard.cam_announce_task.take() {
                h.abort();
            }
            if let Some(h) = guard.screen_watch_task.take() {
                h.abort();
            }
            if let Some((ss_sfu, handle)) = guard.active_screen_sfu.take() {
                local_sharing_screen.store(false, std::sync::atomic::Ordering::Relaxed);
                let _ = screen_out_tx.send(None);
                handle.stop();
                let _ = ss_sfu
                    .stop_media(SfuMediaType::Screenshare, SfuRole::Send, None)
                    .await;
                ss_sfu.close();
            }
            if let Some((active_cam_name, cam_sfu, handle)) = guard.active_cam_sfu.take() {
                let _ = cam_out_tx.send(None);
                handle.stop();
                let _ = cam_sfu
                    .stop_media(SfuMediaType::Video, SfuRole::Share, Some(&active_cam_name))
                    .await;
                cam_sfu.close();
                let _ = bbb_client.camera_broadcast_stop(&active_cam_name).await;
            }
            let taken_screen = guard
                .remote_screen_handle
                .lock()
                .ok()
                .and_then(|mut g| g.take());
            if let Some((sfu, peer)) = taken_screen {
                peer.stop();
                let _ = sfu
                    .stop_media(SfuMediaType::Screenshare, SfuRole::Recv, None)
                    .await;
                sfu.close();
            }
            let drained_cams: Vec<(String, (BbbSfuClient, WebRtcHandle))> = guard
                .remote_cam_handles
                .lock()
                .map(|mut m| m.drain().collect())
                .unwrap_or_default();
            for (stream, (sfu, peer)) in drained_cams {
                peer.stop();
                let _ = sfu
                    .stop_media(SfuMediaType::Video, SfuRole::Viewer, Some(&stream))
                    .await;
                sfu.close();
            }
            if let Some(audio_peer) = guard.audio_peer_opt.take() {
                audio_peer.stop();
            }
            if let Some(audio_sfu) = guard.audio_sfu_opt.take() {
                let _ = audio_sfu
                    .stop_media(SfuMediaType::Audio, SfuRole::SendRecv, None)
                    .await;
                audio_sfu.close();
            }
        });

        if let Ok(mut tasks) = self.media_tasks.lock() {
            tasks.retain(|h| !h.is_finished());
            tasks.push(sfu_ctrl_task);
        }

        let (_, negotiated_simulcast_rids) = tokio::sync::watch::channel(Vec::new());
        let sfu_subscribed_simulcast_mask = Arc::new(std::sync::atomic::AtomicU8::new(
            conflux_media::SIMULCAST_MASK_ALL,
        ));
        Ok(ConferenceMediaBridge {
            outbound_tx,
            inbound_rx,
            speakers_rx,
            cmd_tx,
            keyframe_requested,
            screen_keyframe_requested,
            quality,
            negotiated_video_codec,
            negotiated_simulcast_rids,
            sfu_subscribed_simulcast_mask,
            screen_audio_mode: ScreenAudioMode::DedicatedTrack,
            e2ee: None,
        })
    }
}

/// Sanitizes `bbb-webrtc-sfu` / mediasoup SDP offers & answers for `str0m`'s strict parser:
/// - Keeps at most one `b=` bandwidth line per `m=` section (`str0m` uses `optional(bandwidth_line())`,
///   while mediasoup emits both `b=TIAS:...` and `b=AS:...`).
/// - Trims trailing whitespace (mediasoup emits `a=rtcp-fb:96 nack ` and `a=rtcp-fb:96 transport-cc `).
/// - Drops empty `a=fmtp:<pt>` lines with no parameters (mediasoup emits `a=fmtp:96 ` for VP8).
/// - Injects `a=mid:` if an `m=` section lacks one.
fn sanitize_sfu_sdp(answer_sdp: &str, expected_mid: &str) -> String {
    let mut out = String::with_capacity(answer_sdp.len() + 32);
    let mut in_media = false;
    let mut section_has_mid = false;
    let mut section_has_bw = false;
    let mut section_idx = 0usize;

    let flush_missing_mid = |out: &mut String, idx: usize, expected: &str| {
        let mid = if idx == 0 {
            expected.to_string()
        } else {
            idx.to_string()
        };
        out.push_str(&format!("a=mid:{mid}\r\n"));
    };

    for raw_line in answer_sdp.lines() {
        let line = raw_line.trim_end();
        if line.is_empty() {
            continue;
        }
        // Drop empty `a=fmtp:<pt>` lines that have no parameter string after the payload type
        if let Some(rest) = line.strip_prefix("a=fmtp:")
            && !rest.contains(' ')
        {
            continue;
        }
        if line.starts_with("m=") {
            if in_media && !section_has_mid {
                flush_missing_mid(&mut out, section_idx, expected_mid);
            }
            if in_media {
                section_idx += 1;
            }
            in_media = true;
            section_has_mid = false;
            section_has_bw = false;
        } else if in_media && line.starts_with("b=") {
            if section_has_bw {
                continue;
            }
            section_has_bw = true;
        } else if in_media && line.starts_with("a=mid:") {
            section_has_mid = true;
        }
        out.push_str(line);
        out.push_str("\r\n");
    }
    if in_media && !section_has_mid {
        flush_missing_mid(&mut out, section_idx, expected_mid);
    }
    out
}

#[cfg(test)]
mod tests {
    use super::*;
    use conflux_bbb::{
        BbbMockConfig, BbbMockServerMode, LiveKitTrackKind, LiveKitTrackSource,
        start_bbb_mock_server,
    };
    use std::net::{IpAddr, Ipv4Addr};
    use std::time::Duration;

    #[test]
    fn sanitizes_mediasoup_sfu_video_sdp_for_str0m() {
        let raw = "v=0\r\n\
            o=mediasoup-client 10000 1 IN IP4 0.0.0.0\r\n\
            s=-\r\n\
            t=0 0\r\n\
            a=ice-lite\r\n\
            a=fingerprint:sha-256 00:11:22:33:44:55:66:77:88:99:AA:BB:CC:DD:EE:FF:00:11:22:33:44:55:66:77:88:99:AA:BB:CC:DD:EE:FF\r\n\
            a=group:BUNDLE tMt\r\n\
            m=video 7 UDP/TLS/RTP/SAVPF 96\r\n\
            c=IN IP4 127.0.0.1\r\n\
            b=TIAS:300000\r\n\
            b=AS:300\r\n\
            a=rtpmap:96 VP8/90000\r\n\
            a=fmtp:96 \r\n\
            a=rtcp-fb:96 transport-cc \r\n\
            a=rtcp-fb:96 nack \r\n\
            a=setup:active\r\n\
            a=mid:tMt\r\n\
            a=recvonly\r\n\
            a=ice-ufrag:ufrag123\r\n\
            a=ice-pwd:password12345678901234\r\n\
            a=rtcp-mux\r\n";
        let clean = sanitize_sfu_sdp(raw, "0");
        assert_eq!(clean.matches("b=").count(), 1);
        assert!(!clean.contains("a=fmtp:96"));
        assert!(clean.contains("a=mid:tMt"));
        assert!(clean.contains("a=rtcp-fb:96 nack\r\n"));
    }

    #[tokio::test]
    async fn preferred_media_selects_livekit_on_bbb4_and_sfu_on_bbb3() {
        let loopback = SocketAddr::new(IpAddr::V4(Ipv4Addr::LOCALHOST), 0);

        // 1. BBB 4.0 -> LiveKit + str0m Publisher SDP Offer/Answer
        let v4 = start_bbb_mock_server(
            loopback,
            BbbMockConfig {
                lobby_delay: Duration::from_millis(20),
                deny_lobby: false,
                moderator: true,
                include_initial_slide: false,
                mode: BbbMockServerMode::V4LiveKit,
                ..Default::default()
            },
        )
        .await
        .unwrap();
        let mut backend4 = BbbBackend::new().unwrap();
        let mut ev4 = backend4.subscribe();
        backend4.join(&v4.greenlight_url(), "Tester").await.unwrap();
        let deadline = tokio::time::Instant::now() + Duration::from_secs(4);
        while tokio::time::Instant::now() < deadline {
            if let Ok(Ok(ConferenceEvent::ServerInfo { detail, .. })) =
                tokio::time::timeout(Duration::from_millis(200), ev4.recv()).await
                && detail.contains("LiveKit ready")
            {
                break;
            }
        }
        let transport4 = backend4
            .connect_preferred_media(loopback)
            .await
            .expect("connect BBB 4.0 preferred media");
        match transport4 {
            BbbMediaTransport::LiveKit(session) => {
                assert_eq!(session.join_info.room_name, "demo-room-lk");
                let pub_track = session
                    .publish_track(
                        "microphone",
                        LiveKitTrackKind::Audio,
                        LiveKitTrackSource::Microphone,
                        0,
                        0,
                        loopback,
                    )
                    .await
                    .expect("publish audio track via str0m + LiveKit");
                assert!(!pub_track.sid.is_empty());
                session.close().await;
            }
            BbbMediaTransport::Sfu { .. } => panic!("Expected LiveKit transport on BBB 4.0"),
        }
        backend4.leave().await.unwrap();
        v4.shutdown();

        // 2. BBB 3.0 SFU -> bbb-webrtc-sfu + str0m
        let v3 = start_bbb_mock_server(
            loopback,
            BbbMockConfig {
                lobby_delay: Duration::from_millis(20),
                deny_lobby: false,
                moderator: true,
                include_initial_slide: false,
                mode: BbbMockServerMode::V3Sfu,
                ..Default::default()
            },
        )
        .await
        .unwrap();
        let mut backend3 = BbbBackend::new().unwrap();
        let mut ev3 = backend3.subscribe();
        backend3.join(&v3.greenlight_url(), "Tester").await.unwrap();
        let deadline = tokio::time::Instant::now() + Duration::from_secs(4);
        while tokio::time::Instant::now() < deadline {
            if let Ok(Ok(ConferenceEvent::StateChanged(ConferenceState::Connected))) =
                tokio::time::timeout(Duration::from_millis(200), ev3.recv()).await
            {
                break;
            }
        }
        let transport3 = backend3
            .connect_preferred_media(loopback)
            .await
            .expect("connect BBB 3.0 SFU preferred media");
        match transport3 {
            BbbMediaTransport::Sfu { client, peer } => {
                peer.stop();
                client.close();
            }
            BbbMediaTransport::LiveKit(_) => panic!("Expected SFU transport on BBB 3.0 SFU"),
        }
        backend3.leave().await.unwrap();
        v3.shutdown();
    }

    #[tokio::test]
    async fn sfu_media_bridge_reconnects_after_breakout_return_and_activates_camera_and_screenshare()
     {
        conflux_media::init().expect("GStreamer init");
        let loopback = SocketAddr::new(IpAddr::V4(Ipv4Addr::LOCALHOST), 0);
        let v3 = start_bbb_mock_server(
            loopback,
            BbbMockConfig {
                lobby_delay: Duration::from_millis(20),
                deny_lobby: false,
                moderator: true,
                include_initial_slide: false,
                mode: BbbMockServerMode::V3Sfu,
                ..Default::default()
            },
        )
        .await
        .unwrap();
        let mut backend = BbbBackend::new().unwrap();
        let mut ev = backend.subscribe();
        backend.join(&v3.greenlight_url(), "Tester").await.unwrap();
        let deadline = tokio::time::Instant::now() + Duration::from_secs(4);
        while tokio::time::Instant::now() < deadline {
            if let Ok(Ok(ConferenceEvent::ServerInfo {
                media_ready: true, ..
            })) = tokio::time::timeout(Duration::from_millis(200), ev.recv()).await
            {
                break;
            }
        }

        // First bridge (main room initial join), then close (simulating entering a breakout room)
        let bridge1 = backend
            .start_webrtc_media()
            .await
            .expect("initial start_webrtc_media")
            .expect("SFU bridge 1");
        let _ = bridge1.cmd_tx.send(WebRtcMediaCommand::Close).await;
        tokio::time::sleep(Duration::from_millis(120)).await;

        // Second bridge (simulating returning to Lobby / main room from breakout)
        let bridge2 = backend
            .start_webrtc_media()
            .await
            .expect("reconnected start_webrtc_media after breakout return")
            .expect("SFU bridge 2");
        let sender = conflux_media::WebRtcVideoSender::start(
            conflux_media::VideoSource::TestPattern,
            bridge2.outbound_tx.clone(),
            None,
            None,
            640,
            480,
            20,
        )
        .expect("start WebRtcVideoSender after breakout return");
        sender.set_keyframe_flag(Arc::clone(&bridge2.keyframe_requested));

        bridge2
            .cmd_tx
            .send(WebRtcMediaCommand::SetCameraActive {
                active: true,
                width: 640,
                height: 480,
            })
            .await
            .unwrap();
        tokio::time::sleep(Duration::from_millis(450)).await;
        assert!(
            sender.sent_frame_count() >= 3,
            "Webcam sender must produce VP8 frames after breakout return"
        );
        bridge2
            .cmd_tx
            .send(WebRtcMediaCommand::SetCameraActive {
                active: false,
                width: 640,
                height: 480,
            })
            .await
            .unwrap();

        // Also exercise SFU outbound screenshare start + stop with explicit vw/vh + has_audio
        bridge2
            .cmd_tx
            .send(WebRtcMediaCommand::SetScreenShareActive {
                active: true,
                width: 1280,
                height: 720,
                has_audio: true,
            })
            .await
            .unwrap();
        tokio::time::sleep(Duration::from_millis(400)).await;
        bridge2
            .cmd_tx
            .send(WebRtcMediaCommand::SetScreenShareActive {
                active: false,
                width: 0,
                height: 0,
                has_audio: false,
            })
            .await
            .unwrap();
        let _ = bridge2.cmd_tx.send(WebRtcMediaCommand::Close).await;
        drop(sender);
        backend.leave().await.unwrap();
        v3.shutdown();
    }

    #[tokio::test]
    async fn bbb3_paused_remote_camera_emits_video_ended_when_remote_stops() {
        let loopback = SocketAddr::new(IpAddr::V4(Ipv4Addr::LOCALHOST), 0);
        let v3 = start_bbb_mock_server(
            loopback,
            BbbMockConfig {
                lobby_delay: Duration::from_millis(20),
                deny_lobby: false,
                moderator: true,
                include_initial_slide: false,
                mode: BbbMockServerMode::V3Sfu,
                stop_remote_camera_after: Some(Duration::from_millis(600)),
                ..Default::default()
            },
        )
        .await
        .unwrap();
        let mut backend = BbbBackend::new().unwrap();
        let mut ev = backend.subscribe();
        backend.join(&v3.greenlight_url(), "Tester").await.unwrap();
        let deadline = tokio::time::Instant::now() + Duration::from_secs(4);
        while tokio::time::Instant::now() < deadline {
            if let Ok(Ok(ConferenceEvent::ServerInfo {
                media_ready: true, ..
            })) = tokio::time::timeout(Duration::from_millis(200), ev.recv()).await
            {
                break;
            }
        }

        let mut bridge = backend
            .start_webrtc_media()
            .await
            .expect("start_webrtc_media")
            .expect("BBB 3.0 SFU bridge");

        // Wait briefly for initial `cam-1` subscription, then pause it via Focus mode viewport
        tokio::time::sleep(Duration::from_millis(180)).await;
        bridge
            .cmd_tx
            .send(WebRtcMediaCommand::SetRemoteVideoViewport {
                mid: "cam-1".into(),
                width: 0,
                height: 0,
                visible: false,
                priority: 0,
            })
            .await
            .unwrap();

        // Wait for `stop_remote_camera_after` (600ms) to stop `cam-1` while it is paused off-screen
        let mut saw_ended = false;
        let rx_deadline = tokio::time::Instant::now() + Duration::from_secs(2);
        while tokio::time::Instant::now() < rx_deadline {
            if let Ok(Ok(sample)) =
                tokio::time::timeout(Duration::from_millis(120), bridge.inbound_rx.recv()).await
                && sample.mid == "cam-1"
                && sample.ended
            {
                saw_ended = true;
                break;
            }
        }
        assert!(
            saw_ended,
            "R10.1: BBB 3.0 SFU must emit video_ended('cam-1') when a paused remote camera stops"
        );

        let _ = bridge.cmd_tx.send(WebRtcMediaCommand::Close).await;
        backend.leave().await.unwrap();
        v3.shutdown();
    }
}
