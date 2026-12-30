//! Standalone LiveKit Meet protocol adapter implementing [`MeetingProvider`] and [`MeetingBackend`].
//!
//! Enables Conflux to join any standalone LiveKit server (`livekit://`, `wss://.../rtc?access_token=...`,
//! `https://meet.livekit.io/rooms/...?token=...`, or self-hosted LiveKit) using 100% pure-Rust
//! `livekit-protocol` + `str0m` WebRTC + GStreamer audio/video pipelines.

use crate::session::LiveKitSession;
use crate::{
    LiveKitEvent, LiveKitMeetingUrl, LiveKitParticipant, LiveKitTrackKind, LiveKitTrackSource,
};
use async_trait::async_trait;
use conflux_core::protocol::{
    BackendProbeReport, Capabilities, ConferenceEvent, ConferenceParticipant, ConferenceRole,
    ConferenceState, CoreError, CoreResult, MeetingBackend, MeetingProvider,
};
use std::collections::HashMap;
use std::net::{IpAddr, Ipv4Addr, SocketAddr};
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering};
use tokio::sync::{Mutex, broadcast};

pub fn livekit_capabilities() -> Capabilities {
    livekit_capabilities_for_permissions(true, true)
}

pub fn livekit_capabilities_for_permissions(
    can_publish: bool,
    can_publish_data: bool,
) -> Capabilities {
    Capabilities {
        audio: can_publish,
        video: can_publish,
        screenshare: can_publish,
        share_screen_audio: can_publish,
        chat: can_publish && can_publish_data,
        private_chat: can_publish && can_publish_data,
        typing_indicator: false,
        breakout_rooms: false,
        breakout_control: false,
        breakout_duration: false,
        breakout_free_join: false,
        breakout_broadcast: false,
        presentation_view: false,
        whiteboard_draw: false,
        raise_hand: false,
        reactions: false,
        reaction_palette: conflux_core::protocol::ReactionPalette::None,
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

    fn owns_custom_scheme(&self, raw_url: &str) -> bool {
        let lower = raw_url.trim().to_ascii_lowercase();
        lower.starts_with("livekit://")
            || lower.starts_with("livekit+wss://")
            || lower.starts_with("livekit+ws://")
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
    local_display_name: Arc<std::sync::Mutex<String>>,
    caps: Arc<std::sync::Mutex<Capabilities>>,
    events_tx: broadcast::Sender<ConferenceEvent>,
    event_task: Option<tokio::task::JoinHandle<()>>,
    media_tasks: Arc<std::sync::Mutex<Vec<tokio::task::JoinHandle<()>>>>,
    media_active: Arc<AtomicBool>,
    publish_only: AtomicBool,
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
            local_display_name: Arc::new(std::sync::Mutex::new(String::new())),
            caps: Arc::new(std::sync::Mutex::new(livekit_capabilities())),
            events_tx,
            event_task: None,
            media_tasks: Arc::new(std::sync::Mutex::new(Vec::new())),
            media_active: Arc::new(AtomicBool::new(false)),
            publish_only: AtomicBool::new(false),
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

    fn resolved_local_display_name(&self, session: &LiveKitSession) -> String {
        self.local_display_name
            .lock()
            .ok()
            .filter(|s| !s.trim().is_empty())
            .map(|s| s.clone())
            .unwrap_or_else(|| {
                if !session.join_info.local_name.trim().is_empty() {
                    session.join_info.local_name.clone()
                } else if !session.join_info.local_identity.trim().is_empty() {
                    session.join_info.local_identity.clone()
                } else {
                    "You".to_string()
                }
            })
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
    // Prefer Microphone over ScreenShareAudio so desktop audio never masks a muted microphone.
    let audio_muted = p
        .tracks
        .iter()
        .find(|t| t.kind == LiveKitTrackKind::Audio && t.source == LiveKitTrackSource::Microphone)
        .or_else(|| {
            p.tracks.iter().find(|t| {
                t.kind == LiveKitTrackKind::Audio
                    && t.source != LiveKitTrackSource::ScreenShareAudio
            })
        })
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
        self.caps
            .lock()
            .map(|g| *g)
            .unwrap_or_else(|_| livekit_capabilities())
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
            normalized_url: conflux_core::protocol::redact_url_secrets(&parsed.ws_base_url),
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
        let sub_mode = if self.publish_only.load(Ordering::Relaxed) {
            crate::session::LiveKitSubscribeMode::PublishOnly
        } else {
            crate::session::LiveKitSubscribeMode::Auto
        };
        let session = Arc::new(
            LiveKitSession::connect_with_mode(&parsed.ws_base_url, &token, bind_addr, sub_mode)
                .await?,
        );
        // Subscribe IMMEDIATELY before awaiting `update_name` so early ParticipantUpdated /
        // ParticipantLeft / Disconnected events are never lost (`AGENTS.md` subscription ordering).
        let mut lk_rx = session.client.subscribe();
        let mut lk_data_rx = session.subscribe_data();

        let mut effective_name = session.join_info.local_name.trim().to_string();
        if session.join_info.can_update_own_metadata
            && !display_name.trim().is_empty()
            && display_name.trim() != effective_name
            && session
                .client
                .update_name(display_name.trim())
                .await
                .is_ok()
        {
            effective_name = display_name.trim().to_string();
        }
        if effective_name.is_empty() {
            effective_name = if !session.join_info.local_identity.trim().is_empty() {
                session.join_info.local_identity.clone()
            } else {
                "You".to_string()
            };
        }
        if let Ok(mut g) = self.local_display_name.lock() {
            *g = effective_name;
        }
        let resolved_caps = livekit_capabilities_for_permissions(
            session.join_info.can_publish,
            session.join_info.can_publish_data,
        );
        if let Ok(mut g) = self.caps.lock() {
            *g = resolved_caps;
        }
        let _ = self
            .events_tx
            .send(ConferenceEvent::CapabilitiesChanged(resolved_caps));
        let self_id = if !session.join_info.local_sid.is_empty() {
            session.join_info.local_sid.clone()
        } else {
            session.join_info.local_identity.clone()
        };
        if !self_id.is_empty() {
            let _ = self
                .events_tx
                .send(ConferenceEvent::SelfParticipantId(self_id));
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

        let tx = self.events_tx.clone();
        let roster_bg = Arc::clone(&self.participants);
        let sid_to_ident_bg = Arc::clone(&self.sid_to_identity);
        let caps_bg = Arc::clone(&self.caps);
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
        let session_bg = Arc::clone(&session);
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
                                    let cap_change = if p.can_publish.is_some()
                                        || p.can_publish_data.is_some()
                                    {
                                        caps_bg.lock().ok().and_then(|mut g| {
                                            let was_pub = g.audio;
                                            let can_pub = p.can_publish.unwrap_or(g.audio);
                                            let can_data = p.can_publish_data.unwrap_or(g.chat);
                                            let next = livekit_capabilities_for_permissions(
                                                can_pub, can_data,
                                            );
                                            if *g != next {
                                                *g = next;
                                                let promote_pub = !was_pub
                                                    && can_pub
                                                    && media_active_bg.load(Ordering::Relaxed);
                                                Some((next, promote_pub))
                                            } else {
                                                None
                                            }
                                        })
                                    } else {
                                        None
                                    };
                                    if let Some((next, promote_pub)) = cap_change {
                                        session_bg.set_can_publish(next.audio);
                                        if promote_pub
                                            && session_bg.publisher_outbound_tx().await.is_none()
                                        {
                                            let (cam_w, cam_h) =
                                                conflux_rtc::camera_resolution_preset()
                                                    .dimensions();
                                            let bind_addr = SocketAddr::new(
                                                IpAddr::V4(Ipv4Addr::UNSPECIFIED),
                                                0,
                                            );
                                            if let Err(e) = session_bg
                                                .publish_audio_and_video(
                                                    "",
                                                    cam_w as u32,
                                                    cam_h as u32,
                                                    bind_addr,
                                                )
                                                .await
                                            {
                                                tracing::warn!(
                                                    error = %e,
                                                    "Failed to lazily open LiveKit publisher on mid-call can_publish promotion"
                                                );
                                            }
                                        }
                                        let _ = tx.send(ConferenceEvent::CapabilitiesChanged(next));
                                    }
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
                                let clean = crate::session::bridge::is_clean_disconnect_reason(&reason);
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
                            Ok(crate::LiveKitDataMessage::Chat {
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
                                let ts = jiff::Timestamp::from_millisecond(timestamp_ms)
                                    .unwrap_or_else(|_| jiff::Timestamp::now());
                                let _ = tx.send(ConferenceEvent::ChatReceived(
                                    conflux_core::protocol::ConferenceChatMessage {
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
                            Ok(crate::LiveKitDataMessage::User {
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
                                                .and_then(|ms| {
                                                    jiff::Timestamp::from_millisecond(ms).ok()
                                                })
                                                .unwrap_or_else(jiff::Timestamp::now);
                                            let _ = tx.send(ConferenceEvent::ChatReceived(
                                                conflux_core::protocol::ConferenceChatMessage {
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
                                            let participant_id = {
                                                let s2i = sid_to_ident_bg.lock().await;
                                                s2i.iter()
                                                    .find_map(|(sid, ident)| {
                                                        (ident == &sender_identity)
                                                            .then(|| sid.clone())
                                                    })
                                                    .unwrap_or(sender_identity)
                                            };
                                            let _ = tx.send(ConferenceEvent::ReactionReceived {
                                                participant_id,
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
            compact_badge: Some("LiveKit Meet".into()),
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
        let self_name = self.resolved_local_display_name(&session);
        let _ = self.events_tx.send(ConferenceEvent::ChatReceived(
            conflux_core::protocol::ConferenceChatMessage {
                id,
                sender_id: session.join_info.local_identity.clone(),
                sender_name: self_name,
                text: trimmed.to_string(),
                timestamp: jiff::Timestamp::now(),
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
        let now_ms = jiff::Timestamp::now().as_millisecond();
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
        let self_name = self.resolved_local_display_name(&session);
        let _ = self.events_tx.send(ConferenceEvent::ChatReceived(
            conflux_core::protocol::ConferenceChatMessage {
                id,
                sender_id: session.join_info.local_identity.clone(),
                sender_name: self_name,
                text: trimmed.to_string(),
                timestamp: jiff::Timestamp::now(),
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
        let self_name = self.resolved_local_display_name(&session);
        let self_id = if !session.join_info.local_sid.is_empty() {
            session.join_info.local_sid.clone()
        } else {
            session.join_info.local_identity.clone()
        };
        let _ = self.events_tx.send(ConferenceEvent::ReactionReceived {
            participant_id: self_id,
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
        self.sid_to_identity.lock().await.clear();
        if let Some(sess) = self.session.lock().await.take() {
            sess.close().await;
        }
        let _ = self
            .events_tx
            .send(ConferenceEvent::StateChanged(ConferenceState::Left));
        Ok(())
    }

    fn set_webrtc_media_mode(&self, mode: conflux_core::protocol::WebRtcMediaMode) {
        self.publish_only.store(
            mode == conflux_core::protocol::WebRtcMediaMode::PublishOnly,
            Ordering::Relaxed,
        );
    }

    async fn start_webrtc_media_with_mode(
        &self,
        _mode: conflux_core::protocol::WebRtcMediaMode,
    ) -> CoreResult<conflux_core::protocol::WebRtcBridgeStatus> {
        let Some(session) = self.session.lock().await.clone() else {
            return Ok(conflux_core::protocol::WebRtcBridgeStatus::PendingMetadata);
        };
        self.abort_media_tasks();
        let lk_events = session.client.subscribe();
        let bind_addr = SocketAddr::new(IpAddr::V4(Ipv4Addr::UNSPECIFIED), 0);
        let can_pub_now = self
            .caps
            .lock()
            .map(|c| c.audio)
            .unwrap_or(session.join_info.can_publish);
        if can_pub_now {
            let (cam_w, cam_h) = conflux_rtc::camera_resolution_preset().dimensions();
            let _ = session
                .publish_audio_and_video("", cam_w as u32, cam_h as u32, bind_addr)
                .await?;
        }

        self.media_active.store(true, Ordering::Relaxed);
        struct StandaloneLiveKitHooks {
            media_active: Arc<AtomicBool>,
            session_slot: Arc<Mutex<Option<Arc<LiveKitSession>>>>,
        }
        #[async_trait]
        impl crate::session::bridge::LiveKitBridgeHooks for StandaloneLiveKitHooks {
            fn label(&self) -> &'static str {
                "LiveKit"
            }
            fn forward_lifecycle_events(&self) -> bool {
                // `LiveKitBackend::join`'s `event_task` already owns Reconnecting/Disconnected.
                false
            }
            async fn on_bridge_closed(&self) {
                self.media_active.store(false, Ordering::Relaxed);
                *self.session_slot.lock().await = None;
            }
        }

        let (bridge, handles) = crate::session::bridge::spawn_livekit_media_bridge(
            crate::session::bridge::LiveKitBridgeConfig {
                session,
                lk_events,
                events_tx: self.events_tx.clone(),
                hooks: StandaloneLiveKitHooks {
                    media_active: Arc::clone(&self.media_active),
                    session_slot: Arc::clone(&self.session),
                },
            },
        )
        .await?;

        if let Ok(mut tasks) = self.media_tasks.lock() {
            tasks.extend(handles);
        }
        Ok(conflux_core::protocol::WebRtcBridgeStatus::Ready(bridge))
    }
}

#[cfg(test)]
mod tests;
