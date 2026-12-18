//! BigBlueButton 3.0+ adapter implementing [`MeetingProvider`], [`MeetingBackend`],
//! [`BreakoutController`], and [`PresentationViewer`].

use crate::protocol::{
    BackendProbeReport, BreakoutController, BreakoutJoinTarget, BreakoutParticipant, BreakoutRoom,
    Capabilities, ConferenceChatMessage, ConferenceEvent, ConferenceParticipant, ConferenceRole,
    ConferenceState, CoreError, CoreResult, CreateBreakoutRoomsRequest, MeetingBackend,
    MeetingProvider, PresentationSlide, PresentationViewer, WhiteboardColor, WhiteboardShape,
    WhiteboardShapeKind,
};
use async_trait::async_trait;
use conflux_bbb::{
    BbbBreakoutRoom, BbbClient, BbbCreateBreakoutRoomsRequest, BbbEvent, BbbMeetingUrl,
    BbbPresentationSlide, BbbRole, BbbSfuClient, BbbState, BbbWhiteboardShapeKind, SfuMediaType,
    SfuRole,
};
use conflux_media::webrtc::{WebRtcDirection, WebRtcHandle, WebRtcPeer, WebRtcSessionConfig};
use std::sync::Arc;
use tokio::sync::broadcast;

pub fn bbb_capabilities(is_moderator: bool) -> Capabilities {
    Capabilities {
        audio: true,
        video: true,
        screenshare: true,
        chat: true,
        typing_indicator: true,
        breakout_rooms: true,
        breakout_control: is_moderator,
        presentation_view: true,
        raise_hand: true,
        polls: true,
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
    events_tx: broadcast::Sender<ConferenceEvent>,
    bridge_task: tokio::task::JoinHandle<()>,
}

impl BbbBackend {
    pub fn new() -> CoreResult<Self> {
        let client = BbbClient::new().map_err(|e| CoreError::Protocol(e.to_string()))?;
        let mut bbb_rx = client.subscribe();
        let (events_tx, _) = broadcast::channel(256);
        let tx = events_tx.clone();
        let bridge_task = tokio::spawn(async move {
            while let Ok(ev) = bbb_rx.recv().await {
                let _ = tx.send(map_bbb_event(ev));
            }
        });
        Ok(Self {
            client,
            events_tx,
            bridge_task,
        })
    }

    pub fn inner(&self) -> &BbbClient {
        &self.client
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
        let sfu = BbbSfuClient::connect(&ws_sfu_url, &token)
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

fn map_bbb_event(ev: BbbEvent) -> ConferenceEvent {
    match ev {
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
        }),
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
        BbbEvent::BreakoutRoomsUpdated(rooms) => {
            ConferenceEvent::BreakoutRoomsUpdated(rooms.into_iter().map(map_breakout_room).collect())
        }
        BbbEvent::BreakoutRoomJoined { room_id, room_name } => {
            ConferenceEvent::BreakoutRoomJoined { room_id, room_name }
        }
        BbbEvent::BreakoutRoomLeft => ConferenceEvent::BreakoutRoomLeft,
        BbbEvent::PresentationUpdated(sl) => ConferenceEvent::PresentationUpdated(map_slide(sl)),
        BbbEvent::PresentationCleared => ConferenceEvent::PresentationCleared,
        BbbEvent::Error(e) => ConferenceEvent::Error(e),
    }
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

#[async_trait]
impl MeetingBackend for BbbBackend {
    fn protocol_id(&self) -> &'static str {
        "bbb"
    }

    fn display_name(&self) -> &'static str {
        "BigBlueButton 3.0+"
    }

    fn capabilities(&self) -> Capabilities {
        bbb_capabilities(true)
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
        let summary = format!(
            "BigBlueButton 3.0+ {} | reachable={} | token={}",
            info.url.host,
            info.server_reachable,
            info.resolved_session_token.is_some()
        );
        Ok(BackendProbeReport {
            protocol_id: "bbb".into(),
            protocol_name: "BigBlueButton 3.0+".into(),
            normalized_url: info.url.raw,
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

    async fn send_typing(&self) -> CoreResult<()> {
        self.client
            .send_typing()
            .await
            .map_err(|e| CoreError::Protocol(e.to_string()))
    }

    async fn leave(&mut self) -> CoreResult<()> {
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
}
