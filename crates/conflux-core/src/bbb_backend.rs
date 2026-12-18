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
    BbbBreakoutRoom, BbbClient, BbbCreateBreakoutRoomsRequest, BbbEvent, BbbLiveKitClient,
    BbbMeetingUrl, BbbPresentationSlide, BbbRole, BbbSfuClient, BbbState, BbbWhiteboardShapeKind,
    LiveKitEvent, LiveKitJoinInfo, LiveKitTarget, LiveKitTrackInfo, LiveKitTrackKind,
    LiveKitTrackSource, SfuMediaType, SfuRole,
};
use conflux_media::webrtc::{WebRtcDirection, WebRtcHandle, WebRtcPeer, WebRtcSessionConfig};
use std::net::SocketAddr;
use std::sync::Arc;
use tokio::sync::{broadcast, Mutex};
use tracing::{debug, info, warn};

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

/// Active LiveKit WebRTC media session backed by pure-Rust `livekit-protocol` + `str0m`.
pub struct LiveKitSession {
    pub client: Arc<BbbLiveKitClient>,
    pub join_info: LiveKitJoinInfo,
    subscriber: Arc<Mutex<Option<WebRtcHandle>>>,
    publisher: Arc<Mutex<Option<WebRtcHandle>>>,
    signal_task: tokio::task::JoinHandle<()>,
}

impl LiveKitSession {
    /// Returns whether the Subscriber `str0m` DTLS-SRTP PeerConnection has negotiated and connected.
    pub async fn subscriber_connected(&self) -> bool {
        self.subscriber
            .lock()
            .await
            .as_ref()
            .is_some_and(WebRtcHandle::is_connected)
    }

    /// Returns whether the Subscriber `str0m` PeerConnection has been initialized from a LiveKit Offer.
    pub async fn has_subscriber(&self) -> bool {
        self.subscriber.lock().await.is_some()
    }

    /// Publishes a local audio/video/screenshare track via LiveKit's Publisher PeerConnection.
    pub async fn publish_track(
        &self,
        name: &str,
        kind: LiveKitTrackKind,
        source: LiveKitTrackSource,
        width: u32,
        height: u32,
        bind_addr: SocketAddr,
    ) -> CoreResult<LiveKitTrackInfo> {
        let cid = uuid::Uuid::new_v4().to_string();
        let mut events = self.client.subscribe();
        let track_info = self
            .client
            .add_track(&cid, name, kind, source, width, height)
            .await
            .map_err(|e| CoreError::Media(e.to_string()))?;

        let (mut peer, offer_sdp) = WebRtcPeer::new_offerer(WebRtcSessionConfig {
            audio: kind == LiveKitTrackKind::Audio,
            video: kind == LiveKitTrackKind::Video,
            direction: WebRtcDirection::SendOnly,
            bind_addr,
        })
        .await
        .map_err(|e| CoreError::Media(e.to_string()))?;

        self.client
            .send_offer(&offer_sdp, 1)
            .await
            .map_err(|e| CoreError::Media(e.to_string()))?;

        let answer_sdp = tokio::time::timeout(std::time::Duration::from_secs(10), async {
            while let Ok(ev) = events.recv().await {
                if let LiveKitEvent::AnswerReceived { sdp, .. } = ev {
                    return Ok(sdp);
                }
            }
            Err(CoreError::Media(
                "LiveKit closed before sending Publisher SDP Answer".into(),
            ))
        })
        .await
        .map_err(|_| CoreError::Media("Timed out waiting for LiveKit Publisher SDP Answer".into()))??;

        peer.apply_answer(&answer_sdp)
            .map_err(|e| CoreError::Media(e.to_string()))?;
        *self.publisher.lock().await = Some(peer.start());
        Ok(track_info)
    }

    pub async fn close(self) {
        self.signal_task.abort();
        let _ = self.client.leave().await;
    }
}

impl Drop for LiveKitSession {
    fn drop(&mut self) {
        self.signal_task.abort();
    }
}

/// Active media transport automatically selected for a BigBlueButton 3.0 or 4.0 room.
pub enum BbbMediaTransport {
    LiveKit(LiveKitSession),
    Sfu {
        client: BbbSfuClient,
        peer: WebRtcHandle,
    },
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

    /// Connects to BigBlueButton's LiveKit RTC server (BBB 4.0 default or LiveKit-enabled BBB 3.0)
    /// using pure-Rust `livekit-protocol` signaling + `str0m` DTLS-SRTP media peers.
    pub async fn connect_livekit(&self, bind_addr: SocketAddr) -> CoreResult<LiveKitSession> {
        let (ws_url, token, _room_name) = self
            .client
            .livekit_connection_info()
            .await
            .map_err(|e| CoreError::Protocol(e.to_string()))?;
        let (lk_client, join_info) = BbbLiveKitClient::connect(&ws_url, &token)
            .await
            .map_err(|e| CoreError::Media(e.to_string()))?;
        let client = Arc::new(lk_client);
        let subscriber: Arc<Mutex<Option<WebRtcHandle>>> = Arc::new(Mutex::new(None));
        let publisher: Arc<Mutex<Option<WebRtcHandle>>> = Arc::new(Mutex::new(None));

        let mut rx = client.subscribe();
        let client_bg = Arc::clone(&client);
        let sub_bg = Arc::clone(&subscriber);
        let pub_bg = Arc::clone(&publisher);
        let signal_task = tokio::spawn(async move {
            while let Ok(ev) = rx.recv().await {
                match ev {
                    LiveKitEvent::OfferReceived { sdp, id } => {
                        let mut guard = sub_bg.lock().await;
                        let answer_res = if let Some(existing) = guard.as_ref() {
                            existing.accept_reoffer(&sdp).await
                        } else {
                            match WebRtcPeer::accept_offer(&sdp, bind_addr).await {
                                Ok((peer, ans)) => {
                                    *guard = Some(peer.start());
                                    Ok(ans)
                                }
                                Err(e) => Err(e),
                            }
                        };
                        drop(guard);
                        match answer_res {
                            Ok(answer_sdp) => {
                                info!(offer_id = id, "Sending str0m SDP Answer to LiveKit Subscriber");
                                if let Err(e) = client_bg.send_answer(&answer_sdp, id).await {
                                    warn!(error = %e, "Failed to send LiveKit Subscriber Answer");
                                }
                            }
                            Err(e) => {
                                warn!(error = %e, "str0m failed to answer LiveKit Subscriber Offer");
                            }
                        }
                    }
                    LiveKitEvent::TrickleReceived {
                        target,
                        candidate,
                        is_final,
                        ..
                    } => {
                        if candidate.is_empty() || is_final {
                            continue;
                        }
                        let slot = match target {
                            LiveKitTarget::Subscriber => &sub_bg,
                            LiveKitTarget::Publisher => &pub_bg,
                        };
                        if let Some(handle) = slot.lock().await.as_ref() {
                            let _ = handle.add_remote_candidate(candidate).await;
                        }
                    }
                    LiveKitEvent::Disconnected { reason } => {
                        debug!(%reason, "LiveKit session disconnected");
                        break;
                    }
                    _ => {}
                }
            }
        });

        Ok(LiveKitSession {
            client,
            join_info,
            subscriber,
            publisher,
            signal_task,
        })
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
            return Ok(BbbMediaTransport::LiveKit(session));
        }
        let (client, peer) = self
            .connect_webrtc_stream(SfuMediaType::Audio, SfuRole::SendRecv, None)
            .await?;
        Ok(BbbMediaTransport::Sfu { client, peer })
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
            ConferenceEvent::ServerInfo {
                detail: format!("{} · Media: {}", version.label(), media_str),
            }
        }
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

#[cfg(test)]
mod tests {
    use super::*;
    use conflux_bbb::{start_bbb_mock_server, BbbMockConfig, BbbMockServerMode};
    use std::net::{IpAddr, Ipv4Addr};
    use std::time::Duration;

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
            },
        )
        .await
        .unwrap();
        let mut backend4 = BbbBackend::new().unwrap();
        let mut ev4 = backend4.subscribe();
        backend4.join(&v4.greenlight_url(), "Tester").await.unwrap();
        let deadline = tokio::time::Instant::now() + Duration::from_secs(4);
        while tokio::time::Instant::now() < deadline {
            if let Ok(Ok(ConferenceEvent::ServerInfo { detail })) =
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
}
