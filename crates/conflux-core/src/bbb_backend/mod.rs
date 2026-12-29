//! BigBlueButton 3.0+ adapter implementing [`MeetingProvider`], [`MeetingBackend`],
//! [`BreakoutController`], and [`PresentationViewer`].

use crate::livekit_session::LiveKitSession;
use crate::protocol::{
    BackendProbeReport, BreakoutController, BreakoutJoinTarget, BreakoutParticipant, BreakoutRoom,
    Capabilities, ConferenceChatMessage, ConferenceEvent, ConferenceMediaBridge,
    ConferenceParticipant, ConferencePoll, ConferenceRole, ConferenceState, CoreError, CoreResult,
    CreateBreakoutRoomsRequest, MeetingBackend, MeetingProvider, ModeratorController,
    PollController, PollOption, PresentationController, PresentationSlide, PresentationViewer,
    ScreenAudioMode, WebRtcBridgeStatus, WebRtcMediaCommand, WebRtcMediaMode, WhiteboardColor,
    WhiteboardController, WhiteboardShape, WhiteboardShapeKind,
};
use async_trait::async_trait;
use conflux_bbb::{
    BbbBreakoutRoom, BbbClient, BbbColor, BbbCreateBreakoutRoomsRequest, BbbEvent, BbbMeetingUrl,
    BbbPoll, BbbPresentationSlide, BbbRole, BbbSfuClient, BbbState, BbbWhiteboardShape,
    BbbWhiteboardShapeKind, SfuEvent, SfuMediaType, SfuRole, SfuScreenshareParams,
};
use conflux_media::webrtc::{
    WebRtcDirection, WebRtcHandle, WebRtcInboundSample, WebRtcMediaKind, WebRtcOutboundSample,
    WebRtcPeer, WebRtcSessionConfig,
};
use std::collections::{HashMap, HashSet};
use std::net::SocketAddr;
use std::sync::Arc;
use tokio::sync::{broadcast, mpsc};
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
        breakout_duration: is_moderator,
        breakout_free_join: is_moderator,
        breakout_broadcast: is_moderator,
        presentation_view: true,
        whiteboard_draw: is_presenter,
        raise_hand: true,
        reactions: true,
        reaction_palette: crate::protocol::ReactionPalette::Bbb,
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
    media_cmd_tx: Arc<std::sync::Mutex<Option<mpsc::Sender<WebRtcMediaCommand>>>>,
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
            media_cmd_tx: Arc::new(std::sync::Mutex::new(None)),
        })
    }

    pub(super) fn register_media_cmd_tx(&self, tx: &mpsc::Sender<WebRtcMediaCommand>) {
        if let Ok(mut slot) = self.media_cmd_tx.lock() {
            *slot = Some(tx.clone());
        }
    }

    fn abort_media_tasks(&self) {
        if let Ok(mut slot) = self.media_cmd_tx.lock() {
            *slot = None;
        }
        if let Ok(mut tasks) = self.media_tasks.lock() {
            for t in tasks.drain(..) {
                t.abort();
            }
        }
    }

    /// Sends `WebRtcMediaCommand::Close` to the active media controller and waits briefly for
    /// graceful `stop_media` + `camera_broadcast_stop` cleanup before force-aborting stragglers.
    async fn stop_media_gracefully(&self) {
        let tx = self.media_cmd_tx.lock().ok().and_then(|mut s| s.take());
        if let Some(tx) = tx {
            let _ = tx.try_send(WebRtcMediaCommand::Close);
            let deadline = tokio::time::Instant::now() + std::time::Duration::from_millis(150);
            while tokio::time::Instant::now() < deadline {
                let all_done = self
                    .media_tasks
                    .lock()
                    .map(|tasks| tasks.iter().all(|t| t.is_finished()))
                    .unwrap_or(true);
                if all_done {
                    break;
                }
                tokio::time::sleep(std::time::Duration::from_millis(15)).await;
            }
        }
        self.abort_media_tasks();
    }

    pub fn inner(&self) -> &BbbClient {
        &self.client
    }

    /// Connects to BigBlueButton's LiveKit RTC server (BBB 4.0 default or LiveKit-enabled BBB 3.0)
    /// using pure-Rust `livekit-protocol` signaling + `str0m` DTLS-SRTP media peers.
    pub async fn connect_livekit(&self, bind_addr: SocketAddr) -> CoreResult<LiveKitSession> {
        self.connect_livekit_inner(bind_addr, WebRtcMediaMode::FullDuplex)
            .await
    }

    pub(super) async fn connect_livekit_inner(
        &self,
        bind_addr: SocketAddr,
        mode: WebRtcMediaMode,
    ) -> CoreResult<LiveKitSession> {
        let (ws_url, token, _room_name) = self
            .client
            .livekit_connection_info()
            .await
            .map_err(|e| CoreError::Protocol(e.to_string()))?;
        // Match official BBB 4.0 HTML5 pre-connect reachability & STUN/TURN bootstrap sequence.
        let (_, _) = tokio::join!(
            self.client.probe_livekit_http(),
            self.client.fetch_turn_servers()
        );
        let sub_mode = match mode {
            WebRtcMediaMode::PublishOnly => {
                crate::livekit_session::LiveKitSubscribeMode::PublishOnly
            }
            WebRtcMediaMode::FullDuplex => crate::livekit_session::LiveKitSubscribeMode::Selective,
        };
        LiveKitSession::connect_with_mode(&ws_url, &token, bind_addr, sub_mode).await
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
        BbbEvent::CameraStreamsUpdated(_)
        | BbbEvent::CameraQualityPolicyUpdated(_)
        | BbbEvent::SelfCameraPrivilegeUpdated { .. }
        | BbbEvent::ActiveSpeakersChanged(_) => {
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

    async fn move_participant(&self, user_id: &str, target_room_id: &str) -> CoreResult<()> {
        self.client
            .move_breakout_room_user(user_id, target_room_id)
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

struct BbbPresentationControllerAdapter {
    client: BbbClient,
}

#[async_trait]
impl PresentationController for BbbPresentationControllerAdapter {
    async fn set_slide_page(&self, page_num: u32) -> CoreResult<()> {
        self.client
            .set_presentation_page(page_num)
            .await
            .map_err(|e| CoreError::Protocol(e.to_string()))
    }

    async fn upload_presentation(&self, filename: String, data: Vec<u8>) -> CoreResult<()> {
        self.client
            .upload_presentation(&filename, &data)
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
        self.stop_media_gracefully().await;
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

    fn presentation_controller(&self) -> Option<Arc<dyn PresentationController>> {
        Some(Arc::new(BbbPresentationControllerAdapter {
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

    async fn start_webrtc_media_with_mode(
        &self,
        mode: WebRtcMediaMode,
    ) -> CoreResult<WebRtcBridgeStatus> {
        self.stop_media_gracefully().await;
        let bind_addr =
            std::net::SocketAddr::new(std::net::IpAddr::V4(std::net::Ipv4Addr::UNSPECIFIED), 0);
        if self.client.livekit_connection_info().await.is_ok() {
            return self
                .start_livekit_media_bridge(bind_addr, mode)
                .await
                .map(WebRtcBridgeStatus::Ready);
        }
        if self.client.media_bridges().await.uses_sfu() {
            return self
                .start_sfu_media_bridge(bind_addr, mode)
                .await
                .map(WebRtcBridgeStatus::Ready);
        }
        Ok(WebRtcBridgeStatus::PendingMetadata)
    }
}

mod livekit_media;
mod sfu_media;
#[cfg(test)]
mod tests;

#[cfg(test)]
use sfu_media::sanitize_sfu_sdp;
