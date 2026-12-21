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
    ConferenceMediaBridge, ConferenceParticipant, ConferenceRole, ConferenceState, CoreError,
    CoreResult, MeetingBackend, MeetingProvider, ScreenAudioMode, WebRtcMediaCommand,
};
use async_trait::async_trait;
use conflux_livekit::LiveKitEvent;
use conflux_matrix::{MatrixCallUrl, MatrixClient, MatrixEvent, MatrixParticipant, MatrixState};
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
        typing_indicator: false,
        breakout_rooms: false,
        breakout_control: false,
        presentation_view: false,
        whiteboard_draw: false,
        raise_hand: false,
        reactions: true,
        polls: false,
        moderator_controls: false,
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
        hand_raised: false,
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
        if !display_name.trim().is_empty() {
            let _ = lk_session.client.update_name(display_name.trim()).await;
        }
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
            .map_err(|e| CoreError::Protocol(e.to_string()))
    }

    async fn send_typing(&self) -> CoreResult<()> {
        Err(CoreError::UnsupportedCapability {
            backend: "matrix",
            capability: "typing_indicator",
        })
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
        let bind_addr = SocketAddr::new(IpAddr::V4(Ipv4Addr::UNSPECIFIED), 0);
        let (cam_w, cam_h) = conflux_media::camera_resolution_preset().dimensions();
        let _ = session
            .publish_audio_and_video("camera", cam_w as u32, cam_h as u32, bind_addr)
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

        let mut lk_events = session.client.subscribe();
        let speakers_task = tokio::spawn(async move {
            loop {
                match lk_events.recv().await {
                    Ok(LiveKitEvent::SpeakersChanged(s)) => {
                        let _ = speakers_tx.send(s);
                    }
                    Err(broadcast::error::RecvError::Lagged(_)) => continue,
                    Err(broadcast::error::RecvError::Closed) => break,
                    _ => {}
                }
            }
        });

        let session_ctrl = Arc::clone(&session);
        let session_slot_ctrl = Arc::clone(&self.session);
        let ctrl_task = tokio::spawn(async move {
            let mut sharing_active = false;
            let mut sharing_audio_active = false;
            while let Some(cmd) = cmd_rx.recv().await {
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
                            if !sharing_active
                                && session_ctrl
                                    .publish_screenshare_on_existing_publisher(
                                        "screenshare",
                                        width.max(1280),
                                        height.max(720),
                                    )
                                    .await
                                    .is_ok()
                            {
                                sharing_active = true;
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
        }))
    }
}
