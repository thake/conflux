//! MatrixRTC / Element Call (MSC4143 + MSC3401 + OpenID `lk-jwt-service` + LiveKit SFU)
//! adapter implementing [`MeetingProvider`] and [`MeetingBackend`].
//!
//! Combines pure-Rust Matrix Client-Server v3 room signaling (`.well-known/matrix/client`
//! `rtc_foci` discovery, `org.matrix.msc3401.call.member` RTC membership, timeline
//! `m.room.message` chat & `m.reaction` emoji reactions, and OpenID token exchange at
//! `lk-jwt-service /sfu/get`) with Conflux's shared [`LiveKitSession`] media engine
//! (resolution-adaptive 2/3-layer simulcast, `SubscribedQualityUpdate` pausing, receive-side
//! Adaptive Stream, dedicated `ScreenShareAudio`, VA-API/NVENC HW accel, and DeepFilterNet3).

use crate::livekit_session::LiveKitSession;
use crate::protocol::{
    BackendProbeReport, Capabilities, ConferenceChatMessage, ConferenceEvent,
    ConferenceMediaBridge, ConferenceParticipant, ConferencePoll, ConferenceRole, ConferenceState,
    CoreError, CoreResult, MeetingBackend, MeetingProvider, ModeratorController, PollController,
    PollOption, ScreenAudioMode, WebRtcMediaCommand,
};
use async_trait::async_trait;
use conflux_livekit::LiveKitEvent;
use conflux_matrix::{
    MatrixCallUrl, MatrixClient, MatrixEvent, MatrixParticipant, MatrixPoll, MatrixState,
};
use std::net::{IpAddr, Ipv4Addr, SocketAddr};
use std::sync::Arc;
use tokio::sync::{Mutex, broadcast, mpsc};
use tracing::{info, warn};

pub fn matrix_capabilities() -> Capabilities {
    Capabilities {
        audio: true,
        video: true,
        screenshare: true,
        share_screen_audio: true,
        chat: true,
        private_chat: false,
        typing_indicator: true,
        breakout_rooms: false,
        breakout_control: false,
        presentation_view: false,
        whiteboard_draw: false,
        raise_hand: true,
        reactions: true,
        polls: true,
        poll_control: true,
        poll_publish: true,
        poll_cancel: true,
        moderator_controls: false,
        assign_presenter: false,
    }
}

struct MatrixPollAdapter {
    client: MatrixClient,
}

#[async_trait]
impl PollController for MatrixPollAdapter {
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

    async fn publish_results(&self, poll_id: &str) -> CoreResult<()> {
        self.client
            .end_poll(poll_id)
            .await
            .map_err(|e| CoreError::Protocol(e.to_string()))
    }

    async fn cancel_poll(&self) -> CoreResult<()> {
        let polls = self.client.polls().await;
        if let Some(active) = polls.into_iter().rev().find(|p| !p.ended) {
            self.client
                .end_poll(&active.id)
                .await
                .map_err(|e| CoreError::Protocol(e.to_string()))?;
        }
        Ok(())
    }
}

struct MatrixModeratorAdapter {
    client: MatrixClient,
}

#[async_trait]
impl ModeratorController for MatrixModeratorAdapter {
    async fn mute_participant(&self, _user_id: &str, _muted: bool) -> CoreResult<()> {
        Err(CoreError::UnsupportedCapability {
            backend: "matrix",
            capability: "mute_participant",
        })
    }

    async fn mute_all(&self, _except_presenters: bool) -> CoreResult<()> {
        Err(CoreError::UnsupportedCapability {
            backend: "matrix",
            capability: "mute_all",
        })
    }

    async fn admit_guest(&self, _user_id: &str, _allow: bool) -> CoreResult<()> {
        Err(CoreError::UnsupportedCapability {
            backend: "matrix",
            capability: "admit_guest",
        })
    }

    async fn kick_participant(&self, user_id: &str) -> CoreResult<()> {
        self.client
            .kick_participant(user_id, "Removed by room moderator")
            .await
            .map_err(|e| CoreError::Protocol(e.to_string()))
    }

    async fn assign_presenter(&self, _user_id: &str) -> CoreResult<()> {
        Err(CoreError::UnsupportedCapability {
            backend: "matrix",
            capability: "assign_presenter",
        })
    }
}

fn map_matrix_poll(p: MatrixPoll) -> ConferencePoll {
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
                id: o.index,
                key: o.label,
                vote_count: o.votes,
            })
            .collect(),
    }
}

pub struct MatrixProvider;

impl MeetingProvider for MatrixProvider {
    fn protocol_id(&self) -> &'static str {
        "matrix"
    }

    fn display_name(&self) -> &'static str {
        "MatrixRTC / Element Call"
    }

    fn capabilities(&self) -> Capabilities {
        matrix_capabilities()
    }

    fn matches_url(&self, url: &str) -> u8 {
        MatrixCallUrl::match_score(url)
    }

    fn create_backend(&self) -> CoreResult<Box<dyn MeetingBackend>> {
        Ok(Box::new(MatrixBackend::new()?))
    }
}

pub struct MatrixBackend {
    client: MatrixClient,
    events_tx: broadcast::Sender<ConferenceEvent>,
    bridge_task: tokio::task::JoinHandle<()>,
    session: Arc<Mutex<Option<Arc<LiveKitSession>>>>,
    media_tasks: Arc<std::sync::Mutex<Vec<tokio::task::JoinHandle<()>>>>,
}

impl MatrixBackend {
    pub fn new() -> CoreResult<Self> {
        let client = MatrixClient::new().map_err(|e| CoreError::Protocol(e.to_string()))?;
        let mut mrx = client.subscribe();
        let (events_tx, _) = broadcast::channel(256);
        let tx = events_tx.clone();
        let bridge_task = tokio::spawn(async move {
            loop {
                match mrx.recv().await {
                    Ok(ev) => match ev {
                        MatrixEvent::StateChanged(st) => {
                            // `MatrixState::Connected` is emitted before `LiveKitSession::connect`
                            // finishes; `MatrixBackend::join` emits `ServerInfo(media_ready=true)`
                            // + `ConferenceState::Connected` only once `self.session` is populated.
                            let mapped = match st {
                                MatrixState::Connecting => Some(ConferenceState::Connecting),
                                MatrixState::Connected => None,
                                MatrixState::Left => Some(ConferenceState::Left),
                                MatrixState::Failed(msg) => Some(ConferenceState::Failed(msg)),
                            };
                            if let Some(m) = mapped {
                                let _ = tx.send(ConferenceEvent::StateChanged(m));
                            }
                        }
                        MatrixEvent::ParticipantJoined(p) => {
                            let _ = tx.send(ConferenceEvent::ParticipantJoined(map_participant(p)));
                        }
                        MatrixEvent::ParticipantUpdated(p) => {
                            let _ =
                                tx.send(ConferenceEvent::ParticipantUpdated(map_participant(p)));
                        }
                        MatrixEvent::ParticipantLeft { user_id } => {
                            let _ = tx.send(ConferenceEvent::ParticipantLeft { id: user_id });
                        }
                        MatrixEvent::ChatReceived(m) => {
                            let _ = tx.send(ConferenceEvent::ChatReceived(ConferenceChatMessage {
                                id: m.id,
                                sender_id: m.sender_id,
                                sender_name: m.sender_name,
                                text: m.text,
                                timestamp: m.timestamp,
                                is_self: m.is_self,
                                recipient_id: None,
                                recipient_name: None,
                            }));
                        }
                        MatrixEvent::TypingStatus {
                            participant_name,
                            is_typing,
                        } => {
                            let _ = tx.send(ConferenceEvent::TypingStatus {
                                participant_name,
                                is_typing,
                            });
                        }
                        MatrixEvent::PollUpdated(poll) => {
                            let _ =
                                tx.send(ConferenceEvent::PollUpdated(poll.map(map_matrix_poll)));
                        }
                        MatrixEvent::ReactionReceived {
                            sender_id,
                            sender_name,
                            emoji,
                        } => {
                            let _ = tx.send(ConferenceEvent::ReactionReceived {
                                participant_id: sender_id,
                                participant_name: sender_name,
                                emoji,
                            });
                        }
                        MatrixEvent::Error(e) => {
                            let _ = tx.send(ConferenceEvent::Error(e));
                        }
                    },
                    Err(broadcast::error::RecvError::Lagged(skipped)) => {
                        warn!(skipped, "Matrix backend event bridge lagged");
                    }
                    Err(broadcast::error::RecvError::Closed) => break,
                }
            }
        });
        Ok(Self {
            client,
            events_tx,
            bridge_task,
            session: Arc::new(Mutex::new(None)),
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
}

impl Drop for MatrixBackend {
    fn drop(&mut self) {
        self.bridge_task.abort();
        self.abort_media_tasks();
    }
}

fn map_participant(p: MatrixParticipant) -> ConferenceParticipant {
    ConferenceParticipant {
        id: p.user_id,
        display_name: p.display_name,
        role: ConferenceRole::Attendee,
        in_lobby: false,
        audio_muted: !p.in_rtc_call,
        video_active: p.in_rtc_call,
        screen_sharing: false,
        hand_raised: p.hand_raised,
        reaction_emoji: None,
    }
}

#[async_trait]
impl MeetingBackend for MatrixBackend {
    fn protocol_id(&self) -> &'static str {
        "matrix"
    }

    fn display_name(&self) -> &'static str {
        "MatrixRTC / Element Call"
    }

    fn capabilities(&self) -> Capabilities {
        matrix_capabilities()
    }

    fn subscribe(&self) -> broadcast::Receiver<ConferenceEvent> {
        self.events_tx.subscribe()
    }

    async fn probe(&self, url: &str) -> CoreResult<BackendProbeReport> {
        let (parsed, cfg) = self
            .client
            .probe(url)
            .await
            .map_err(|e| CoreError::Protocol(e.to_string()))?;
        let focus_info = cfg.livekit_service_url.as_deref().unwrap_or("none");
        Ok(BackendProbeReport {
            protocol_id: "matrix".into(),
            protocol_name: "MatrixRTC / Element Call".into(),
            normalized_url: parsed.redacted_url(),
            server_host: parsed.host,
            summary: format!(
                "MatrixRTC / Element Call ({}) | hs={} | focus={} | reachable={}",
                parsed.room_ref, cfg.homeserver_url, focus_info, cfg.server_reachable
            ),
            capabilities: matrix_capabilities(),
        })
    }

    async fn join(&mut self, url: &str, display_name: &str) -> CoreResult<()> {
        let grant = self
            .client
            .join(url, display_name)
            .await
            .map_err(|e| CoreError::Auth(e.to_string()))?;

        // Connect shared LiveKitSession using the signed SFU JWT obtained via Matrix OpenID -> lk-jwt-service
        let bind_addr = SocketAddr::new(IpAddr::V4(Ipv4Addr::UNSPECIFIED), 0);
        let lk_session = match LiveKitSession::connect(&grant.url, &grant.jwt, bind_addr).await {
            Ok(s) => Arc::new(s),
            Err(e) => {
                // Prevent leaving an active Matrix room + /sync loop behind on LiveKit connect error.
                let _ = self.client.leave().await;
                return Err(e);
            }
        };
        // MatrixRTC `lk-jwt-service` intentionally omits `CanUpdateOwnMetadata` (display names
        // are carried via Matrix `m.room.member`), so do not issue `UpdateParticipantMetadata`.
        if let Some(old) = self.session.lock().await.replace(lk_session) {
            old.close().await;
        }
        let _ = self
            .events_tx
            .send(ConferenceEvent::CapabilitiesChanged(matrix_capabilities()));
        let _ = self.events_tx.send(ConferenceEvent::ServerInfo {
            detail: "MatrixRTC · Element Call (LiveKit SFU)".into(),
            media_ready: true,
        });
        let _ = self
            .events_tx
            .send(ConferenceEvent::StateChanged(ConferenceState::Connected));
        info!(sfu = %grant.url, "MatrixRTC connected to LiveKit SFU via lk-jwt-service grant");
        Ok(())
    }

    async fn send_chat(&self, text: &str) -> CoreResult<()> {
        self.client
            .send_chat(text)
            .await
            .map_err(|e| CoreError::Protocol(e.to_string()))?;
        let _ = self.client.send_typing(false, 0).await;
        Ok(())
    }

    async fn send_typing(&self) -> CoreResult<()> {
        self.client
            .send_typing(true, 10_000)
            .await
            .map_err(|e| CoreError::Protocol(e.to_string()))
    }

    async fn set_raise_hand(&self, raised: bool) -> CoreResult<()> {
        self.client
            .set_raise_hand(raised)
            .await
            .map_err(|e| CoreError::Protocol(e.to_string()))
    }

    fn polls(&self) -> Option<Arc<dyn PollController>> {
        Some(Arc::new(MatrixPollAdapter {
            client: self.client.clone(),
        }))
    }

    fn moderation(&self) -> Option<Arc<dyn ModeratorController>> {
        Some(Arc::new(MatrixModeratorAdapter {
            client: self.client.clone(),
        }))
    }

    async fn send_reaction(&self, emoji: &str) -> CoreResult<()> {
        self.client
            .send_reaction(emoji)
            .await
            .map_err(|e| CoreError::Protocol(e.to_string()))
    }

    async fn participants(&self) -> Vec<ConferenceParticipant> {
        self.client
            .participants()
            .await
            .into_iter()
            .map(map_participant)
            .collect()
    }

    async fn leave(&mut self) -> CoreResult<()> {
        self.abort_media_tasks();
        if let Some(sess) = self.session.lock().await.take() {
            sess.close().await;
        }
        self.client
            .leave()
            .await
            .map_err(|e| CoreError::Protocol(e.to_string()))
    }

    async fn start_webrtc_media(&self) -> CoreResult<Option<ConferenceMediaBridge>> {
        let Some(session) = self.session.lock().await.clone() else {
            return Ok(None);
        };
        self.abort_media_tasks();
        let mut lk_events = session.client.subscribe();
        let mut lk_events_recovery = session.client.subscribe();
        let bind_addr = SocketAddr::new(IpAddr::V4(Ipv4Addr::UNSPECIFIED), 0);
        let (cam_w, cam_h) = conflux_media::camera_resolution_preset().dimensions();
        let _ = session
            .publish_audio_and_video("", cam_w as u32, cam_h as u32, bind_addr)
            .await?;
        let outbound_tx = session.publisher_outbound_tx().await.ok_or_else(|| {
            CoreError::Media("MatrixRTC LiveKit publisher outbound_tx missing".into())
        })?;
        let inbound_rx = session.subscribe_inbound_media();
        let keyframe_requested = session.keyframe_flag();
        let screen_keyframe_requested = session.screen_keyframe_flag();
        let quality = session.quality();
        let negotiated_video_codec = session.negotiated_video_codec_rx();
        let negotiated_simulcast_rids = session.negotiated_simulcast_rids_rx();
        let sfu_subscribed_simulcast_mask = session.sfu_subscribed_mask();
        let (speakers_tx, speakers_rx) = broadcast::channel::<Vec<(String, f32)>>(32);
        let (cmd_tx, mut cmd_rx) = mpsc::channel::<WebRtcMediaCommand>(32);

        let lk_events_tx = self.events_tx.clone();
        let lk_cmd_tx = cmd_tx.downgrade();
        let session_for_ev = Arc::downgrade(&session);
        let speakers_task = tokio::spawn(async move {
            loop {
                match lk_events.recv().await {
                    Ok(LiveKitEvent::SpeakersChanged(s)) => {
                        let resolved = if let Some(sess) = session_for_ev.upgrade() {
                            let mut out = Vec::with_capacity(s.len());
                            for (sid, lvl) in s {
                                let raw = sess.resolve_speaker_key(&sid).await;
                                out.push((normalize_matrix_speaker_key(&raw), lvl));
                            }
                            out
                        } else {
                            s
                        };
                        let _ = speakers_tx.send(resolved);
                    }
                    Ok(LiveKitEvent::TrackMuted { sid, muted }) => {
                        if let Some(sess) = session_for_ev.upgrade() {
                            if sess.is_local_audio_sid(&sid).await {
                                let _ = lk_events_tx.send(ConferenceEvent::LocalAudioMuted(muted));
                            } else if muted && sess.is_local_screen_sid(&sid).await {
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
                    Ok(LiveKitEvent::TrackUnpublished { sid }) => {
                        if let Some(sess) = session_for_ev.upgrade()
                            && sess.is_local_screen_sid(&sid).await
                        {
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
                    Ok(LiveKitEvent::Reconnecting { attempt }) => {
                        let _ = lk_events_tx.send(ConferenceEvent::Error(format!(
                            "Reconnecting MatrixRTC LiveKit (attempt {attempt})…"
                        )));
                    }
                    Ok(LiveKitEvent::Disconnected { reason }) => {
                        let _ = lk_events_tx.send(ConferenceEvent::StateChanged(
                            ConferenceState::Failed(format!(
                                "MatrixRTC LiveKit media disconnected: {reason}"
                            )),
                        ));
                    }
                    Err(broadcast::error::RecvError::Lagged(_)) => continue,
                    Err(broadcast::error::RecvError::Closed) => break,
                    _ => {}
                }
            }
        });

        let session_ctrl = Arc::clone(&session);
        let session_slot_ctrl = Arc::clone(&self.session);
        let events_for_recovery = self.events_tx.clone();
        let ctrl_task = tokio::spawn(async move {
            let mut sharing_active = false;
            let mut sharing_audio_active = false;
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
                                session_ctrl.set_mic_muted(muted).await;
                            }
                            WebRtcMediaCommand::SetCameraActive { active, .. } => {
                                session_ctrl.set_camera_active(active).await;
                            }
                            WebRtcMediaCommand::SetScreenShareActive {
                                active,
                                width,
                                height,
                                has_audio,
                            } => {
                                if active {
                                    if !sharing_active {
                                        match session_ctrl
                                            .publish_screenshare_on_existing_publisher(
                                                "screenshare",
                                                width.max(1280),
                                                height.max(720),
                                            )
                                            .await
                                        {
                                            Ok(_) => sharing_active = true,
                                            Err(e) => {
                                                tracing::warn!(error = %e, "Failed to publish MatrixRTC ScreenShare track");
                                                let _ = events_for_recovery.send(
                                                    ConferenceEvent::ScreenShareFailed {
                                                        reason: e.to_string(),
                                                    },
                                                );
                                            }
                                        }
                                    }
                                    if has_audio {
                                        if !sharing_audio_active
                                            && session_ctrl
                                                .publish_screenshare_audio_on_existing_publisher(
                                                    "screenshare_audio",
                                                )
                                                .await
                                                .is_ok()
                                        {
                                            sharing_audio_active = true;
                                        }
                                    } else if sharing_audio_active {
                                        session_ctrl.stop_screenshare_audio().await;
                                        sharing_audio_active = false;
                                    }
                                } else {
                                    if sharing_active {
                                        session_ctrl.stop_screenshare_video().await;
                                        session_ctrl.mark_screenshare_stopped().await;
                                        sharing_active = false;
                                    }
                                    if sharing_audio_active {
                                        session_ctrl.stop_screenshare_audio().await;
                                        sharing_audio_active = false;
                                    }
                                }
                            }
                            WebRtcMediaCommand::SetRemoteVideoViewport {
                                mid,
                                width,
                                height,
                                visible,
                                priority,
                            } => {
                                let _ = session_ctrl
                                    .set_remote_video_viewport(&mid, width, height, visible, priority)
                                    .await;
                            }
                            WebRtcMediaCommand::Close => {
                                session_ctrl.close().await;
                                *session_slot_ctrl.lock().await = None;
                                break;
                            }
                        }
                    }
                    ev = lk_events_recovery.recv() => {
                        if let Ok(LiveKitEvent::Reconnected { full_rejoin }) = ev {
                            if full_rejoin
                                || session_ctrl
                                    .publisher_needs_recovery_after_ws_reconnect()
                                    .await
                            {
                                let _ = events_for_recovery.send(ConferenceEvent::Error(
                                    "Connection dropped — reconnecting MatrixRTC media…".into(),
                                ));
                                if session_ctrl
                                    .rebuild_publisher_media("MatrixRTC LiveKit WS reconnected")
                                    .await
                                    .is_ok()
                                {
                                    backoff.record_success();
                                    let _ = events_for_recovery.send(
                                        ConferenceEvent::StateChanged(ConferenceState::Connected),
                                    );
                                } else {
                                    backoff.record_failure();
                                }
                            } else {
                                session_ctrl.request_keyframes().await;
                                let _ = events_for_recovery.send(
                                    ConferenceEvent::StateChanged(ConferenceState::Connected),
                                );
                            }
                        }
                    }
                    _ = watchdog.tick() => {
                        if !backoff.is_ready() {
                            continue;
                        }
                        if let crate::resilience::MediaHealthDecision::NeedRebuild { reason } =
                            session_ctrl.publisher_health_decision().await
                        {
                            let _ = events_for_recovery.send(ConferenceEvent::Error(
                                "Connection dropped — reconnecting MatrixRTC media…".into(),
                            ));
                            if session_ctrl.rebuild_publisher_media(reason).await.is_ok() {
                                backoff.record_success();
                                let _ = events_for_recovery.send(ConferenceEvent::StateChanged(
                                    ConferenceState::Connected,
                                ));
                            } else {
                                backoff.record_failure();
                            }
                        }
                    }
                }
            }
        });

        if let Ok(mut tasks) = self.media_tasks.lock() {
            tasks.push(speakers_task);
            tasks.push(ctrl_task);
        }

        Ok(Some(ConferenceMediaBridge {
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
            e2ee: session.e2ee(),
        }))
    }
}

/// Strips the trailing `:DEVICE_ID` suffix that `lk-jwt-service` / Element Call appends to
/// Matrix user IDs (`@localpart:homeserver:DEVICE_ID` -> `@localpart:homeserver`, and
/// port-qualified `@localpart:homeserver:8448:DEVICE_ID` -> `@localpart:homeserver:8448`)
/// so `UiMsg::WebRtcSpeakers` matches Matrix `roster_participants`.
fn normalize_matrix_speaker_key(key: &str) -> String {
    if key.starts_with('@') {
        let parts: Vec<&str> = key.split(':').collect();
        match parts.as_slice() {
            [user, host, port, _device, ..]
                if !port.is_empty() && port.bytes().all(|b| b.is_ascii_digit()) =>
            {
                return format!("{user}:{host}:{port}");
            }
            [user, host, maybe_port_or_device] => {
                if !maybe_port_or_device.is_empty()
                    && maybe_port_or_device.bytes().all(|b| b.is_ascii_digit())
                {
                    return format!("{user}:{host}:{maybe_port_or_device}");
                }
                return format!("{user}:{host}");
            }
            _ => {}
        }
    }
    key.to_string()
}

#[cfg(test)]
mod tests {
    use super::*;
    use conflux_livekit::{LiveKitMockConfig, start_livekit_mock_server};
    use std::time::Duration;

    #[tokio::test]
    async fn matrix_livekit_server_mute_and_screen_unpublish_emit_conference_events() {
        let server = start_livekit_mock_server(
            "127.0.0.1:0".parse().unwrap(),
            LiveKitMockConfig {
                interrupt_screenshare_and_mute_after: Some(Duration::from_millis(80)),
                ..Default::default()
            },
        )
        .await
        .expect("start LiveKit mock server");

        let bind_addr = SocketAddr::new(IpAddr::V4(Ipv4Addr::LOCALHOST), 0);
        let session = LiveKitSession::connect(
            &server.ws_url(),
            "eyJhbGciOiJIUzI1NiJ9.eyJzdWIiOiJtYXRyaXgtdGVzdCJ9.sig",
            bind_addr,
        )
        .await
        .expect("connect LiveKitSession");

        let mut backend = MatrixBackend::new().expect("new MatrixBackend");
        *backend.session.lock().await = Some(Arc::new(session));

        let mut events = backend.subscribe();
        let bridge = backend
            .start_webrtc_media()
            .await
            .expect("start_webrtc_media")
            .expect("MatrixRTC media bridge");

        bridge
            .cmd_tx
            .send(WebRtcMediaCommand::SetScreenShareActive {
                active: true,
                width: 1280,
                height: 720,
                has_audio: false,
            })
            .await
            .unwrap();

        let mut saw_local_mute = false;
        let mut saw_screen_stopped = false;
        let deadline = tokio::time::Instant::now() + Duration::from_secs(2);
        while tokio::time::Instant::now() < deadline && !(saw_local_mute && saw_screen_stopped) {
            if let Ok(Ok(ev)) =
                tokio::time::timeout(Duration::from_millis(120), events.recv()).await
            {
                match ev {
                    ConferenceEvent::LocalAudioMuted(true) => saw_local_mute = true,
                    ConferenceEvent::ScreenShareStopped { .. } => saw_screen_stopped = true,
                    _ => {}
                }
            }
        }
        assert!(
            saw_local_mute,
            "R2.17: MatrixRTC must forward LiveKit TrackMuted(local audio) as ConferenceEvent::LocalAudioMuted(true)"
        );
        assert!(
            saw_screen_stopped,
            "R2.17: MatrixRTC must forward LiveKit TrackUnpublished(local screen) as ConferenceEvent::ScreenShareStopped"
        );

        backend.leave().await.ok();
        server.shutdown();
    }

    #[tokio::test]
    async fn matrix_livekit_disconnected_emits_failure_and_speakers_resolve() {
        let server = start_livekit_mock_server(
            "127.0.0.1:0".parse().unwrap(),
            LiveKitMockConfig {
                server_kick_after: Some(Duration::from_millis(1200)),
                ..Default::default()
            },
        )
        .await
        .expect("start LiveKit mock server");

        let bind_addr = SocketAddr::new(IpAddr::V4(Ipv4Addr::LOCALHOST), 0);
        let session = LiveKitSession::connect(
            &server.ws_url(),
            "eyJhbGciOiJIUzI1NiJ9.eyJzdWIiOiJtYXRyaXgtdGVzdCJ9.sig",
            bind_addr,
        )
        .await
        .expect("connect LiveKitSession");

        let mut backend = MatrixBackend::new().expect("new MatrixBackend");
        *backend.session.lock().await = Some(Arc::new(session));

        let mut events = backend.subscribe();
        let _bridge = backend
            .start_webrtc_media()
            .await
            .expect("start_webrtc_media")
            .expect("MatrixRTC media bridge");

        let mut saw_reconnect_or_fail = false;
        let deadline = tokio::time::Instant::now() + Duration::from_secs(2);
        while tokio::time::Instant::now() < deadline && !saw_reconnect_or_fail {
            if let Ok(Ok(ev)) =
                tokio::time::timeout(Duration::from_millis(120), events.recv()).await
                && matches!(
                    ev,
                    ConferenceEvent::Error(_)
                        | ConferenceEvent::StateChanged(ConferenceState::Failed(_))
                )
            {
                saw_reconnect_or_fail = true;
            }
        }
        assert!(
            saw_reconnect_or_fail,
            "R3.24: MatrixRTC must forward LiveKit Reconnecting/Disconnected as ConferenceEvent::Error or Failed"
        );

        backend.leave().await.ok();
        server.shutdown();
    }

    #[test]
    fn normalizes_element_call_matrix_speaker_device_suffix() {
        assert_eq!(
            normalize_matrix_speaker_key("@alice:matrix.local:DEV123"),
            "@alice:matrix.local"
        );
        assert_eq!(
            normalize_matrix_speaker_key("@alice:matrix.local"),
            "@alice:matrix.local"
        );
        assert_eq!(
            normalize_matrix_speaker_key("@alice:matrix.local:8448:DEV123"),
            "@alice:matrix.local:8448"
        );
        assert_eq!(
            normalize_matrix_speaker_key("@alice:matrix.local:8448"),
            "@alice:matrix.local:8448"
        );
        assert_eq!(normalize_matrix_speaker_key("Alice"), "Alice");
    }
}
