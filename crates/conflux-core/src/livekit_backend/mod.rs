//! Standalone LiveKit Meet protocol adapter implementing [`MeetingProvider`] and [`MeetingBackend`].
//!
//! Enables Conflux to join any standalone LiveKit server (`livekit://`, `wss://.../rtc?access_token=...`,
//! `https://meet.livekit.io/rooms/...?token=...`, or self-hosted LiveKit) using 100% pure-Rust
//! `livekit-protocol` + `str0m` WebRTC + GStreamer audio/video pipelines.

use crate::livekit_session::LiveKitSession;
use crate::protocol::{
    BackendProbeReport, Capabilities, ConferenceEvent, ConferenceMediaBridge,
    ConferenceParticipant, ConferenceRole, ConferenceState, CoreError, CoreResult, MeetingBackend,
    MeetingProvider, ScreenAudioMode, WebRtcMediaCommand,
};
use async_trait::async_trait;
use conflux_livekit::{
    LiveKitEvent, LiveKitMeetingUrl, LiveKitParticipant, LiveKitTrackKind, LiveKitTrackSource,
};
use std::collections::HashMap;
use std::net::{IpAddr, Ipv4Addr, SocketAddr};
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering};
use tokio::sync::{Mutex, broadcast, mpsc};

pub fn livekit_capabilities() -> Capabilities {
    Capabilities {
        audio: true,
        video: true,
        screenshare: true,
        share_screen_audio: true,
        chat: true,
        private_chat: true,
        typing_indicator: false,
        breakout_rooms: false,
        breakout_control: false,
        presentation_view: false,
        whiteboard_draw: false,
        raise_hand: false,
        reactions: true,
        polls: false,
        poll_control: false,
        poll_publish: false,
        poll_cancel: false,
        moderator_controls: false,
        assign_presenter: false,
    }
}

pub struct LiveKitProvider;

impl MeetingProvider for LiveKitProvider {
    fn protocol_id(&self) -> &'static str {
        "livekit"
    }

    fn display_name(&self) -> &'static str {
        "LiveKit Meet"
    }

    fn capabilities(&self) -> Capabilities {
        livekit_capabilities()
    }

    fn matches_url(&self, url: &str) -> u8 {
        LiveKitMeetingUrl::match_score(url)
    }

    fn create_backend(&self) -> CoreResult<Box<dyn MeetingBackend>> {
        Ok(Box::new(LiveKitBackend::new()))
    }
}

pub struct LiveKitBackend {
    session: Arc<Mutex<Option<Arc<LiveKitSession>>>>,
    participants: Arc<Mutex<HashMap<String, ConferenceParticipant>>>,
    sid_to_identity: Arc<Mutex<HashMap<String, String>>>,
    events_tx: broadcast::Sender<ConferenceEvent>,
    event_task: Option<tokio::task::JoinHandle<()>>,
    media_tasks: Arc<std::sync::Mutex<Vec<tokio::task::JoinHandle<()>>>>,
    media_active: Arc<AtomicBool>,
}

impl Default for LiveKitBackend {
    fn default() -> Self {
        Self::new()
    }
}

impl LiveKitBackend {
    pub fn new() -> Self {
        let (events_tx, _) = broadcast::channel(256);
        Self {
            session: Arc::new(Mutex::new(None)),
            participants: Arc::new(Mutex::new(HashMap::new())),
            sid_to_identity: Arc::new(Mutex::new(HashMap::new())),
            events_tx,
            event_task: None,
            media_tasks: Arc::new(std::sync::Mutex::new(Vec::new())),
            media_active: Arc::new(AtomicBool::new(false)),
        }
    }

    fn abort_media_tasks(&self) {
        self.media_active.store(false, Ordering::Relaxed);
        if let Ok(mut tasks) = self.media_tasks.lock() {
            for t in tasks.drain(..) {
                t.abort();
            }
        }
    }
}

impl Drop for LiveKitBackend {
    fn drop(&mut self) {
        if let Some(h) = self.event_task.take() {
            h.abort();
        }
        self.abort_media_tasks();
    }
}

fn map_lk_participant(p: &LiveKitParticipant) -> ConferenceParticipant {
    let audio_muted = p
        .tracks
        .iter()
        .find(|t| t.kind == LiveKitTrackKind::Audio)
        .map(|t| t.muted)
        .unwrap_or(true);
    let video_active = p.tracks.iter().any(|t| {
        t.kind == LiveKitTrackKind::Video && t.source == LiveKitTrackSource::Camera && !t.muted
    });
    let screen_sharing = p
        .tracks
        .iter()
        .any(|t| t.source == LiveKitTrackSource::ScreenShare && !t.muted);
    let display_name = if !p.name.trim().is_empty() {
        p.name.clone()
    } else if !p.identity.trim().is_empty() {
        p.identity.clone()
    } else {
        p.sid.clone()
    };
    ConferenceParticipant {
        id: p.sid.clone(),
        display_name,
        role: ConferenceRole::Attendee,
        in_lobby: false,
        audio_muted,
        video_active,
        screen_sharing,
        hand_raised: false,
        reaction_emoji: None,
    }
}

#[async_trait]
impl MeetingBackend for LiveKitBackend {
    fn protocol_id(&self) -> &'static str {
        "livekit"
    }

    fn display_name(&self) -> &'static str {
        "LiveKit Meet"
    }

    fn capabilities(&self) -> Capabilities {
        livekit_capabilities()
    }

    fn subscribe(&self) -> broadcast::Receiver<ConferenceEvent> {
        self.events_tx.subscribe()
    }

    async fn probe(&self, url: &str) -> CoreResult<BackendProbeReport> {
        let parsed =
            LiveKitMeetingUrl::parse(url).map_err(|e| CoreError::Protocol(e.to_string()))?;
        let room_part = parsed.room_name.as_deref().unwrap_or("(from token)");
        let summary = format!(
            "LiveKit Meet {} | room={} | token={}",
            parsed.host,
            room_part,
            parsed.token.is_some()
        );
        Ok(BackendProbeReport {
            protocol_id: "livekit".into(),
            protocol_name: "LiveKit Meet".into(),
            normalized_url: crate::protocol::redact_url_secrets(&parsed.ws_base_url),
            server_host: parsed.host,
            summary,
            capabilities: livekit_capabilities(),
        })
    }

    async fn join(&mut self, url: &str, display_name: &str) -> CoreResult<()> {
        let parsed =
            LiveKitMeetingUrl::parse(url).map_err(|e| CoreError::Protocol(e.to_string()))?;
        let token = parsed.token.ok_or_else(|| {
            CoreError::Auth(
                "LiveKit URL requires an access token (?token=<jwt> or ?access_token=<jwt>)".into(),
            )
        })?;

        let _ = self
            .events_tx
            .send(ConferenceEvent::StateChanged(ConferenceState::Connecting));

        let bind_addr = SocketAddr::new(IpAddr::V4(Ipv4Addr::UNSPECIFIED), 0);
        let session =
            Arc::new(LiveKitSession::connect(&parsed.ws_base_url, &token, bind_addr).await?);

        if session.join_info.can_update_own_metadata
            && !display_name.trim().is_empty()
            && display_name.trim() != session.join_info.local_name.trim()
        {
            let _ = session.client.update_name(display_name.trim()).await;
        }

        {
            let mut roster = self.participants.lock().await;
            roster.clear();
            for p in &session.join_info.other_participants {
                let mapped = map_lk_participant(p);
                roster.insert(p.sid.clone(), mapped.clone());
                let _ = self
                    .events_tx
                    .send(ConferenceEvent::ParticipantJoined(mapped));
            }
        }

        let ver = if session.join_info.server_version.is_empty() {
            "LiveKit".to_string()
        } else {
            format!("LiveKit {}", session.join_info.server_version)
        };
        let room = if !session.join_info.room_name.is_empty() {
            session.join_info.room_name.clone()
        } else {
            parsed.room_name.unwrap_or_else(|| parsed.host.clone())
        };

        let mut lk_rx = session.client.subscribe();
        let mut lk_data_rx = session.subscribe_data();
        let tx = self.events_tx.clone();
        let roster_bg = Arc::clone(&self.participants);
        let sid_to_ident_bg = Arc::clone(&self.sid_to_identity);
        let media_active_bg = Arc::clone(&self.media_active);
        media_active_bg.store(false, Ordering::Relaxed);
        {
            let mut s2i = sid_to_ident_bg.lock().await;
            s2i.clear();
            for p in &session.join_info.other_participants {
                s2i.insert(p.sid.clone(), p.identity.clone());
            }
        }
        let identity_names: Arc<Mutex<HashMap<String, String>>> = Arc::new(Mutex::new({
            let mut m = HashMap::new();
            for p in &session.join_info.other_participants {
                let name = if p.name.trim().is_empty() {
                    p.identity.clone()
                } else {
                    p.name.clone()
                };
                m.insert(p.identity.clone(), name);
            }
            m
        }));
        let local_sid_bg = session.join_info.local_sid.clone();
        let local_identity_bg = session.join_info.local_identity.clone();
        if let Some(old) = self.event_task.take() {
            old.abort();
        }
        self.event_task = Some(tokio::spawn(async move {
            loop {
                tokio::select! {
                    res = lk_rx.recv() => {
                        let ev = match res {
                            Ok(ev) => ev,
                            Err(broadcast::error::RecvError::Lagged(skipped)) => {
                                tracing::warn!(skipped, "LiveKit backend event receiver lagged");
                                continue;
                            }
                            Err(broadcast::error::RecvError::Closed) => break,
                        };
                        match ev {
                            LiveKitEvent::ParticipantUpdated(p) => {
                                if (!local_sid_bg.is_empty() && p.sid == local_sid_bg)
                                    || (!local_identity_bg.is_empty() && p.identity == local_identity_bg)
                                {
                                    continue;
                                }
                                let mapped = map_lk_participant(&p);
                                sid_to_ident_bg
                                    .lock()
                                    .await
                                    .insert(p.sid.clone(), p.identity.clone());
                                identity_names
                                    .lock()
                                    .await
                                    .insert(p.identity.clone(), mapped.display_name.clone());
                                let is_new = roster_bg
                                    .lock()
                                    .await
                                    .insert(p.sid.clone(), mapped.clone())
                                    .is_none();
                                if is_new {
                                    let _ = tx.send(ConferenceEvent::ParticipantJoined(mapped));
                                } else {
                                    let _ = tx.send(ConferenceEvent::ParticipantUpdated(mapped));
                                }
                            }
                            LiveKitEvent::ParticipantLeft { sid } => {
                                roster_bg.lock().await.remove(&sid);
                                let left_ident = {
                                    let mut s2i = sid_to_ident_bg.lock().await;
                                    let removed = s2i.remove(&sid);
                                    removed.filter(|ident| !s2i.values().any(|v| v == ident))
                                };
                                if let Some(ident) = left_ident {
                                    identity_names.lock().await.remove(&ident);
                                }
                                let _ = tx.send(ConferenceEvent::ParticipantLeft { id: sid });
                            }
                            LiveKitEvent::Reconnecting { attempt } => {
                                let _ = tx.send(ConferenceEvent::Error(format!(
                                    "Reconnecting LiveKit (attempt {attempt})…"
                                )));
                            }
                            LiveKitEvent::Reconnected { .. } => {
                                // When media is active, `cmd_task` owns emitting `Connected` only
                                // once `rebuild_publisher_media()` succeeds (or UDP stayed healthy).
                                if !media_active_bg.load(Ordering::Relaxed) {
                                    let _ = tx.send(ConferenceEvent::StateChanged(
                                        ConferenceState::Connected,
                                    ));
                                }
                            }
                            LiveKitEvent::Disconnected { reason } => {
                                let clean = reason.trim().is_empty()
                                    || reason.eq_ignore_ascii_case("client_initiated")
                                    || reason.eq_ignore_ascii_case("left");
                                if clean {
                                    let _ = tx
                                        .send(ConferenceEvent::StateChanged(ConferenceState::Left));
                                } else {
                                    let _ = tx.send(ConferenceEvent::StateChanged(
                                        ConferenceState::Failed(format!(
                                            "Disconnected from LiveKit room: {reason}"
                                        )),
                                    ));
                                }
                                break;
                            }
                            _ => {}
                        }
                    }
                    data_res = lk_data_rx.recv() => {
                        match data_res {
                            Ok(conflux_livekit::LiveKitDataMessage::Chat {
                                id,
                                sender_identity,
                                timestamp_ms,
                                text,
                            }) => {
                                if !local_identity_bg.is_empty()
                                    && sender_identity == local_identity_bg
                                {
                                    continue;
                                }
                                let sender_name = identity_names
                                    .lock()
                                    .await
                                    .get(&sender_identity)
                                    .cloned()
                                    .filter(|s| !s.trim().is_empty())
                                    .unwrap_or_else(|| {
                                        if sender_identity.is_empty() {
                                            "Participant".to_string()
                                        } else {
                                            sender_identity.clone()
                                        }
                                    });
                                let ts = chrono::DateTime::from_timestamp_millis(timestamp_ms)
                                    .unwrap_or_else(chrono::Utc::now);
                                let _ = tx.send(ConferenceEvent::ChatReceived(
                                    crate::protocol::ConferenceChatMessage {
                                        id,
                                        sender_id: sender_identity,
                                        sender_name,
                                        text,
                                        timestamp: ts,
                                        is_self: false,
                                        recipient_id: None,
                                        recipient_name: None,
                                    },
                                ));
                            }
                            Ok(conflux_livekit::LiveKitDataMessage::User {
                                sender_identity,
                                topic,
                                payload,
                            }) => {
                                if !local_identity_bg.is_empty()
                                    && sender_identity == local_identity_bg
                                {
                                    continue;
                                }
                                let sender_name = identity_names
                                    .lock()
                                    .await
                                    .get(&sender_identity)
                                    .cloned()
                                    .filter(|s| !s.trim().is_empty())
                                    .unwrap_or_else(|| {
                                        if sender_identity.is_empty() {
                                            "Participant".to_string()
                                        } else {
                                            sender_identity.clone()
                                        }
                                    });
                                match topic.as_deref() {
                                    Some("lk.chat.dm") => {
                                        if let Ok(v) =
                                            serde_json::from_slice::<serde_json::Value>(&payload)
                                            && let Some(msg) =
                                                v.get("message").and_then(serde_json::Value::as_str)
                                        {
                                            let id = v
                                                .get("id")
                                                .and_then(serde_json::Value::as_str)
                                                .unwrap_or("")
                                                .to_string();
                                            let ts = v
                                                .get("timestamp")
                                                .and_then(serde_json::Value::as_i64)
                                                .and_then(chrono::DateTime::from_timestamp_millis)
                                                .unwrap_or_else(chrono::Utc::now);
                                            let _ = tx.send(ConferenceEvent::ChatReceived(
                                                crate::protocol::ConferenceChatMessage {
                                                    id,
                                                    sender_id: sender_identity,
                                                    sender_name,
                                                    text: msg.to_string(),
                                                    timestamp: ts,
                                                    is_self: false,
                                                    recipient_id: Some(local_identity_bg.clone()),
                                                    recipient_name: Some("You".to_string()),
                                                },
                                            ));
                                        }
                                    }
                                    Some("lk.reaction") => {
                                        if let Ok(v) =
                                            serde_json::from_slice::<serde_json::Value>(&payload)
                                            && let Some(emoji) =
                                                v.get("emoji").and_then(serde_json::Value::as_str)
                                            && !emoji.trim().is_empty()
                                        {
                                            let _ = tx.send(ConferenceEvent::ReactionReceived {
                                                participant_id: sender_identity,
                                                participant_name: sender_name,
                                                emoji: emoji.trim().to_string(),
                                            });
                                        }
                                    }
                                    _ => {}
                                }
                            }
                            Err(broadcast::error::RecvError::Lagged(skipped)) => {
                                tracing::warn!(skipped, "LiveKit data-channel receiver lagged");
                            }
                            Err(broadcast::error::RecvError::Closed) => break,
                        }
                    }
                }
            }
        }));

        *self.session.lock().await = Some(session);

        let _ = self
            .events_tx
            .send(ConferenceEvent::StateChanged(ConferenceState::Connected));
        let _ = self.events_tx.send(ConferenceEvent::ServerInfo {
            detail: format!("{ver} · Room: {room}"),
            media_ready: true,
        });
        Ok(())
    }

    async fn send_chat(&self, text: &str) -> CoreResult<()> {
        let trimmed = text.trim();
        if trimmed.is_empty() {
            return Ok(());
        }
        let session = self
            .session
            .lock()
            .await
            .clone()
            .ok_or_else(|| CoreError::Media("Not connected to a LiveKit room".into()))?;
        let id = session.send_chat_message(trimmed).await?;
        let self_name = if !session.join_info.local_name.trim().is_empty() {
            session.join_info.local_name.clone()
        } else if !session.join_info.local_identity.trim().is_empty() {
            session.join_info.local_identity.clone()
        } else {
            "You".to_string()
        };
        let _ = self.events_tx.send(ConferenceEvent::ChatReceived(
            crate::protocol::ConferenceChatMessage {
                id,
                sender_id: session.join_info.local_identity.clone(),
                sender_name: self_name,
                text: trimmed.to_string(),
                timestamp: chrono::Utc::now(),
                is_self: true,
                recipient_id: None,
                recipient_name: None,
            },
        ));
        Ok(())
    }

    async fn send_private_chat(&self, recipient_id: &str, text: &str) -> CoreResult<()> {
        let trimmed = text.trim();
        if trimmed.is_empty() {
            return Ok(());
        }
        let session = self
            .session
            .lock()
            .await
            .clone()
            .ok_or_else(|| CoreError::Media("Not connected to a LiveKit room".into()))?;
        // Resolve participant SID -> LiveKit identity so `destination_identities` routes accurately.
        let (dest_identity, recipient_name) = {
            let roster = self.participants.lock().await;
            let s2i = self.sid_to_identity.lock().await;
            if let Some(p) = roster.get(recipient_id) {
                let ident = s2i.get(&p.id).cloned().unwrap_or_else(|| p.id.clone());
                (ident, p.display_name.clone())
            } else {
                return Err(CoreError::Protocol(
                    "Participant has left the room — private message not sent".into(),
                ));
            }
        };
        let id = uuid::Uuid::new_v4().to_string();
        let now_ms = chrono::Utc::now().timestamp_millis();
        let payload = serde_json::json!({
            "id": id,
            "timestamp": now_ms,
            "message": trimmed,
        })
        .to_string()
        .into_bytes();
        session
            .send_user_data("lk.chat.dm", payload, vec![dest_identity.clone()])
            .await?;
        let self_name = if !session.join_info.local_name.trim().is_empty() {
            session.join_info.local_name.clone()
        } else {
            "You".to_string()
        };
        let _ = self.events_tx.send(ConferenceEvent::ChatReceived(
            crate::protocol::ConferenceChatMessage {
                id,
                sender_id: session.join_info.local_identity.clone(),
                sender_name: self_name,
                text: trimmed.to_string(),
                timestamp: chrono::Utc::now(),
                is_self: true,
                recipient_id: Some(dest_identity),
                recipient_name: Some(recipient_name),
            },
        ));
        Ok(())
    }

    async fn send_reaction(&self, emoji: &str) -> CoreResult<()> {
        let trimmed = emoji.trim();
        if trimmed.is_empty() {
            return Ok(());
        }
        let session = self
            .session
            .lock()
            .await
            .clone()
            .ok_or_else(|| CoreError::Media("Not connected to a LiveKit room".into()))?;
        let payload = serde_json::json!({ "emoji": trimmed })
            .to_string()
            .into_bytes();
        session
            .send_user_data("lk.reaction", payload, Vec::new())
            .await?;
        let self_name = if !session.join_info.local_name.trim().is_empty() {
            session.join_info.local_name.clone()
        } else {
            "You".to_string()
        };
        let _ = self.events_tx.send(ConferenceEvent::ReactionReceived {
            participant_id: session.join_info.local_identity.clone(),
            participant_name: self_name,
            emoji: trimmed.to_string(),
        });
        Ok(())
    }

    async fn send_typing(&self) -> CoreResult<()> {
        Err(CoreError::UnsupportedCapability {
            backend: "livekit",
            capability: "typing_indicator",
        })
    }

    async fn participants(&self) -> Vec<ConferenceParticipant> {
        self.participants.lock().await.values().cloned().collect()
    }

    async fn leave(&mut self) -> CoreResult<()> {
        if let Some(h) = self.event_task.take() {
            h.abort();
        }
        self.abort_media_tasks();
        self.participants.lock().await.clear();
        if let Some(sess) = self.session.lock().await.take() {
            sess.close().await;
        }
        let _ = self
            .events_tx
            .send(ConferenceEvent::StateChanged(ConferenceState::Left));
        Ok(())
    }

    async fn start_webrtc_media(&self) -> CoreResult<Option<ConferenceMediaBridge>> {
        let Some(session) = self.session.lock().await.clone() else {
            return Ok(None);
        };
        self.abort_media_tasks();
        let mut lk_events = session.client.subscribe();
        let mut lk_health_events = session.client.subscribe();
        let bind_addr = SocketAddr::new(IpAddr::V4(Ipv4Addr::UNSPECIFIED), 0);
        let (cam_w, cam_h) = conflux_media::camera_resolution_preset().dimensions();
        let _ = session
            .publish_audio_and_video("", cam_w as u32, cam_h as u32, bind_addr)
            .await?;
        let outbound_tx = session
            .publisher_outbound_tx()
            .await
            .ok_or_else(|| CoreError::Media("LiveKit publisher outbound_tx missing".into()))?;
        let inbound_rx = session.subscribe_inbound_media();
        let keyframe_requested = session.keyframe_flag();
        let screen_keyframe_requested = session.screen_keyframe_flag();
        let quality = session.quality();
        let negotiated_video_codec = session.negotiated_video_codec_rx();
        let negotiated_simulcast_rids = session.negotiated_simulcast_rids_rx();
        let sfu_subscribed_simulcast_mask = session.sfu_subscribed_mask();
        let e2ee = session.e2ee();
        let (speakers_tx, speakers_rx) = broadcast::channel::<Vec<(String, f32)>>(32);
        let (cmd_tx, mut cmd_rx) = mpsc::channel::<WebRtcMediaCommand>(32);

        let lk_events_tx = self.events_tx.clone();
        let lk_cmd_tx = cmd_tx.downgrade();
        let session_for_ev = Arc::downgrade(&session);
        let speakers_task = tokio::spawn(async move {
            loop {
                match lk_events.recv().await {
                    Ok(LiveKitEvent::SpeakersChanged(s)) => {
                        let _ = speakers_tx.send(s);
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
                    Ok(_) => {}
                    Err(broadcast::error::RecvError::Lagged(skipped)) => {
                        tracing::warn!(skipped, "LiveKit speakers receiver lagged");
                    }
                    Err(broadcast::error::RecvError::Closed) => break,
                }
            }
        });

        let mut sharing_active = false;
        let mut sharing_audio_active = false;
        let events_for_recovery = self.events_tx.clone();
        self.media_active.store(true, Ordering::Relaxed);
        let media_active_ctrl = Arc::clone(&self.media_active);
        let cmd_task = tokio::spawn(async move {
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
                            }
                            WebRtcMediaCommand::SetCameraActive { active, .. } => {
                                session.set_camera_active(active).await;
                            }
                            WebRtcMediaCommand::SetScreenShareActive {
                                active,
                                width,
                                height,
                                has_audio,
                            } => {
                                if active {
                                    if !sharing_active {
                                        match session
                                            .publish_screenshare_on_existing_publisher(
                                                "screenshare",
                                                width.max(1280),
                                                height.max(720),
                                            )
                                            .await
                                        {
                                            Ok(_) => sharing_active = true,
                                            Err(e) => {
                                                tracing::warn!(error = %e, "Failed to publish LiveKit ScreenShare track");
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
                                            && session
                                                .publish_screenshare_audio_on_existing_publisher(
                                                    "screenshare_audio",
                                                )
                                                .await
                                                .is_ok()
                                        {
                                            sharing_audio_active = true;
                                        }
                                    } else if sharing_audio_active {
                                        session.stop_screenshare_audio().await;
                                        sharing_audio_active = false;
                                    }
                                } else {
                                    if sharing_active {
                                        session.stop_screenshare_video().await;
                                        session.mark_screenshare_stopped().await;
                                        sharing_active = false;
                                    }
                                    if sharing_audio_active {
                                        session.stop_screenshare_audio().await;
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
                                let _ = session
                                    .set_remote_video_viewport(
                                        &mid, width, height, visible, priority,
                                    )
                                    .await;
                            }
                            WebRtcMediaCommand::Close => {
                                media_active_ctrl.store(false, Ordering::Relaxed);
                                break;
                            }
                        }
                    }
                    ev_res = lk_health_events.recv() => {
                        if let Ok(LiveKitEvent::Reconnected { full_rejoin }) = ev_res {
                            if full_rejoin || session.publisher_needs_recovery_after_ws_reconnect().await {
                                let _ = events_for_recovery.send(ConferenceEvent::Error(
                                    "Connection dropped — reconnecting LiveKit media…".into(),
                                ));
                                if session.rebuild_publisher_media("LiveKit WS reconnected").await.is_ok() {
                                    backoff.record_success();
                                    let _ = events_for_recovery.send(ConferenceEvent::StateChanged(ConferenceState::Connected));
                                } else {
                                    backoff.record_failure();
                                }
                            } else {
                                session.request_keyframes().await;
                                let _ = events_for_recovery
                                    .send(ConferenceEvent::StateChanged(ConferenceState::Connected));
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
                            let _ = events_for_recovery.send(ConferenceEvent::Error(
                                "Connection dropped — reconnecting LiveKit media…".into(),
                            ));
                            if session.rebuild_publisher_media(reason).await.is_ok() {
                                backoff.record_success();
                                let _ = events_for_recovery.send(ConferenceEvent::StateChanged(ConferenceState::Connected));
                            } else {
                                backoff.record_failure();
                            }
                        }
                    }
                }
            }
            session.close().await;
        });

        if let Ok(mut tasks) = self.media_tasks.lock() {
            tasks.push(speakers_task);
            tasks.push(cmd_task);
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
            e2ee,
        }))
    }
}

#[cfg(test)]
mod tests;
