//! MatrixRTC / Element Call (MSC4143 + MSC3401 + OpenID `lk-jwt-service` + LiveKit SFU)
//! adapter implementing [`MeetingProvider`] and [`MeetingBackend`].
//!
//! Combines pure-Rust Matrix Client-Server v3 room signaling (`.well-known/matrix/client`
//! `rtc_foci` discovery, `org.matrix.msc3401.call.member` RTC membership, timeline
//! `m.room.message` chat & `m.reaction` emoji reactions, and OpenID token exchange at
//! `lk-jwt-service /sfu/get`) with Conflux's shared [`LiveKitSession`] media engine
//! (resolution-adaptive 2/3-layer simulcast, `SubscribedQualityUpdate` pausing, receive-side
//! Adaptive Stream, dedicated `ScreenShareAudio`, VA-API/NVENC HW accel, and DeepFilterNet3).

use crate::{MatrixCallUrl, MatrixClient, MatrixEvent, MatrixParticipant, MatrixPoll, MatrixState};
use async_trait::async_trait;
use conflux_core::protocol::{
    BackendProbeReport, Capabilities, ConferenceChatMessage, ConferenceEvent,
    ConferenceParticipant, ConferencePoll, ConferenceRole, ConferenceState, CoreError, CoreResult,
    MeetingBackend, MeetingProvider, ModeratorController, PollController, PollOption,
};
use conflux_livekit::session::LiveKitSession;
use std::net::{IpAddr, Ipv4Addr, SocketAddr};
use std::sync::Arc;
use tokio::sync::{Mutex, broadcast};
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
        breakout_duration: false,
        breakout_free_join: false,
        breakout_broadcast: false,
        presentation_view: false,
        whiteboard_draw: false,
        raise_hand: true,
        reactions: true,
        reaction_palette: conflux_core::protocol::ReactionPalette::ElementCall,
        polls: true,
        poll_control: true,
        poll_publish: false,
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

    fn owns_custom_scheme(&self, raw_url: &str) -> bool {
        let lower = raw_url.trim().to_ascii_lowercase();
        lower.starts_with("matrix://") || lower.starts_with("element://")
    }

    fn matches_url(&self, url: &str) -> u8 {
        MatrixCallUrl::match_score(url)
    }

    fn url_requests_e2ee(&self, raw_url: &str) -> bool {
        conflux_common::has_generic_e2ee_url_flag(raw_url)
            || raw_url
                .to_ascii_lowercase()
                .contains("perparticipante2ee=true")
    }

    fn create_backend(&self) -> CoreResult<Box<dyn MeetingBackend>> {
        Ok(Box::new(MatrixBackend::new()?))
    }
}

/// LiveKit-authoritative per-user media track state cached across Matrix `/sync` updates so
/// MSC3401 membership refreshes never clobber live mic/camera/screenshare badges.
type MatrixLkMediaMap =
    Arc<std::sync::Mutex<std::collections::HashMap<String, (bool, bool, bool)>>>;
type MatrixLkSidMap = Arc<std::sync::Mutex<std::collections::HashMap<String, String>>>;

pub struct MatrixBackend {
    client: MatrixClient,
    events_tx: broadcast::Sender<ConferenceEvent>,
    bridge_task: tokio::task::JoinHandle<()>,
    session: Arc<Mutex<Option<Arc<LiveKitSession>>>>,
    lk_media_state: MatrixLkMediaMap,
    lk_sid_to_user: MatrixLkSidMap,
    media_tasks: Arc<std::sync::Mutex<Vec<tokio::task::JoinHandle<()>>>>,
    publish_only: std::sync::atomic::AtomicBool,
}

impl MatrixBackend {
    pub fn new() -> CoreResult<Self> {
        let client = MatrixClient::new().map_err(|e| CoreError::Protocol(e.to_string()))?;
        let mut mrx = client.subscribe();
        let (events_tx, _) = broadcast::channel(256);
        let lk_media_state: MatrixLkMediaMap =
            Arc::new(std::sync::Mutex::new(std::collections::HashMap::new()));
        let lk_media_bg = Arc::clone(&lk_media_state);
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
                        MatrixEvent::SelfUserId(uid) => {
                            let _ = tx.send(ConferenceEvent::SelfParticipantId(uid));
                        }
                        MatrixEvent::ParticipantJoined(p) => {
                            let _ = tx.send(ConferenceEvent::ParticipantJoined(
                                map_participant_with_lk(p, &lk_media_bg),
                            ));
                        }
                        MatrixEvent::ParticipantUpdated(p) => {
                            let _ = tx.send(ConferenceEvent::ParticipantUpdated(
                                map_participant_with_lk(p, &lk_media_bg),
                            ));
                        }
                        MatrixEvent::ParticipantLeft { user_id } => {
                            if let Ok(mut m) = lk_media_bg.lock() {
                                m.remove(&user_id);
                            }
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
            lk_media_state,
            lk_sid_to_user: Arc::new(std::sync::Mutex::new(std::collections::HashMap::new())),
            media_tasks: Arc::new(std::sync::Mutex::new(Vec::new())),
            publish_only: std::sync::atomic::AtomicBool::new(false),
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

fn extract_lk_media_state(p: &conflux_livekit::LiveKitParticipant) -> (bool, bool, bool) {
    // Prefer Microphone track over ScreenShareAudio so desktop audio never masks a muted mic.
    let audio_muted = p
        .tracks
        .iter()
        .find(|t| {
            t.kind == conflux_livekit::LiveKitTrackKind::Audio
                && t.source == conflux_livekit::LiveKitTrackSource::Microphone
        })
        .or_else(|| {
            p.tracks.iter().find(|t| {
                t.kind == conflux_livekit::LiveKitTrackKind::Audio
                    && t.source != conflux_livekit::LiveKitTrackSource::ScreenShareAudio
            })
        })
        .map(|t| t.muted)
        .unwrap_or(true);
    let video_active = p.tracks.iter().any(|t| {
        t.kind == conflux_livekit::LiveKitTrackKind::Video
            && t.source == conflux_livekit::LiveKitTrackSource::Camera
            && !t.muted
    });
    let screen_sharing = p
        .tracks
        .iter()
        .any(|t| t.source == conflux_livekit::LiveKitTrackSource::ScreenShare && !t.muted);
    (audio_muted, video_active, screen_sharing)
}

fn map_participant_with_lk(
    p: MatrixParticipant,
    lk_media_state: &MatrixLkMediaMap,
) -> ConferenceParticipant {
    let cached = lk_media_state
        .lock()
        .ok()
        .and_then(|m| m.get(&p.user_id).copied());
    let (audio_muted, video_active, screen_sharing) =
        cached.unwrap_or((!p.in_rtc_call, p.in_rtc_call, false));
    ConferenceParticipant {
        id: p.user_id,
        display_name: p.display_name,
        role: ConferenceRole::Attendee,
        in_lobby: false,
        audio_muted,
        video_active,
        screen_sharing,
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
        let sub_mode = if self.publish_only.load(std::sync::atomic::Ordering::Relaxed) {
            conflux_livekit::session::LiveKitSubscribeMode::PublishOnly
        } else {
            conflux_livekit::session::LiveKitSubscribeMode::Auto
        };
        let lk_session =
            match LiveKitSession::connect_with_mode(&grant.url, &grant.jwt, bind_addr, sub_mode)
                .await
            {
                Ok(s) => Arc::new(s),
                Err(e) => {
                    // Prevent leaving an active Matrix room + /sync loop behind on LiveKit connect error.
                    let _ = self.client.leave().await;
                    return Err(e);
                }
            };
        // MatrixRTC `lk-jwt-service` intentionally omits `CanUpdateOwnMetadata` (display names
        // are carried via Matrix `m.room.member`), so do not issue `UpdateParticipantMetadata`.
        // Immediately hydrate LiveKit-authoritative media flags for already-present participants
        // and push `ParticipantUpdated` so the UI never displays stale `/sync` fallback badges.
        let self_uid = self.client.user_id().await;
        let mut hydrated_updates: Vec<(String, String, bool, bool, bool)> = Vec::new();
        {
            if let Ok(mut cache) = self.lk_media_state.lock()
                && let Ok(mut sids) = self.lk_sid_to_user.lock()
            {
                cache.clear();
                sids.clear();
                for p in &lk_session.join_info.other_participants {
                    let uid = normalize_matrix_speaker_key(&p.identity);
                    if !uid.is_empty() && (self_uid.is_empty() || uid != self_uid) {
                        let state = extract_lk_media_state(p);
                        cache.insert(uid.clone(), state);
                        if !p.sid.is_empty() {
                            sids.insert(p.sid.clone(), uid.clone());
                        }
                        hydrated_updates.push((uid, p.name.clone(), state.0, state.1, state.2));
                    }
                }
            }
        }
        if let Some(old) = self.session.lock().await.replace(lk_session) {
            old.close().await;
        }
        let _ = self
            .events_tx
            .send(ConferenceEvent::CapabilitiesChanged(matrix_capabilities()));
        let _ = self.events_tx.send(ConferenceEvent::ServerInfo {
            detail: "MatrixRTC · Element Call (LiveKit SFU)".into(),
            compact_badge: Some("MatrixRTC · LiveKit".into()),
            media_ready: true,
        });
        let _ = self
            .events_tx
            .send(ConferenceEvent::StateChanged(ConferenceState::Connected));
        if !hydrated_updates.is_empty() {
            let roster = self.client.participants().await;
            for (uid, lk_name, audio_muted, video_active, screen_sharing) in hydrated_updates {
                let existing = roster.iter().find(|mp| mp.user_id == uid);
                let display_name = existing
                    .map(|mp| mp.display_name.clone())
                    .filter(|s| !s.trim().is_empty())
                    .or_else(|| (!lk_name.trim().is_empty()).then_some(lk_name))
                    .unwrap_or_else(|| uid.clone());
                let hand_raised = existing.is_some_and(|mp| mp.hand_raised);
                let _ = self.events_tx.send(ConferenceEvent::ParticipantUpdated(
                    ConferenceParticipant {
                        id: uid,
                        display_name,
                        role: ConferenceRole::Attendee,
                        in_lobby: false,
                        audio_muted,
                        video_active,
                        screen_sharing,
                        hand_raised,
                        reaction_emoji: None,
                    },
                ));
            }
        }
        info!(
            sfu = %conflux_core::protocol::redact_url_secrets(&grant.url),
            "MatrixRTC connected to LiveKit SFU via lk-jwt-service grant"
        );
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
            .map(|p| map_participant_with_lk(p, &self.lk_media_state))
            .collect()
    }

    async fn leave(&mut self) -> CoreResult<()> {
        self.abort_media_tasks();
        if let Ok(mut m) = self.lk_media_state.lock() {
            m.clear();
        }
        if let Ok(mut s) = self.lk_sid_to_user.lock() {
            s.clear();
        }
        if let Some(sess) = self.session.lock().await.take() {
            sess.close().await;
        }
        self.client
            .leave()
            .await
            .map_err(|e| CoreError::Protocol(e.to_string()))
    }

    fn set_webrtc_media_mode(&self, mode: conflux_core::protocol::WebRtcMediaMode) {
        self.publish_only.store(
            mode == conflux_core::protocol::WebRtcMediaMode::PublishOnly,
            std::sync::atomic::Ordering::Relaxed,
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
        let self_user_id = self.client.user_id().await;
        // Populate any missing entries from `join_info` without overwriting newer state.
        if let Ok(mut cache) = self.lk_media_state.lock()
            && let Ok(mut sids) = self.lk_sid_to_user.lock()
        {
            for p in &session.join_info.other_participants {
                let uid = normalize_matrix_speaker_key(&p.identity);
                if !uid.is_empty() && (self_user_id.is_empty() || uid != self_user_id) {
                    cache
                        .entry(uid.clone())
                        .or_insert_with(|| extract_lk_media_state(p));
                    if !p.sid.is_empty() {
                        sids.entry(p.sid.clone()).or_insert(uid);
                    }
                }
            }
        }
        let (cam_w, cam_h) = conflux_rtc::camera_resolution_preset().dimensions();
        let _ = session
            .publish_audio_and_video("", cam_w as u32, cam_h as u32, bind_addr)
            .await?;

        let local_sid = session.join_info.local_sid.clone();
        let local_identity = session.join_info.local_identity.clone();

        struct MatrixLiveKitHooks {
            client: MatrixClient,
            session_slot: Arc<Mutex<Option<Arc<LiveKitSession>>>>,
            lk_media_state: MatrixLkMediaMap,
            lk_sid_to_user: MatrixLkSidMap,
            local_sid: String,
            local_identity: String,
            self_user_id: String,
        }
        #[async_trait]
        impl conflux_livekit::session::bridge::LiveKitBridgeHooks for MatrixLiveKitHooks {
            fn label(&self) -> &'static str {
                "MatrixRTC LiveKit"
            }
            fn normalize_speaker_key(&self, raw: String) -> String {
                normalize_matrix_speaker_key(&raw)
            }
            fn screenshare_fps(&self) -> u32 {
                // Official Element Call (`src/livekit/options.ts`): `ScreenSharePresets.h1080fps30.encoding`.
                30
            }
            fn disconnect_is_fatal(&self) -> bool {
                true
            }
            async fn on_remote_participant_updated(
                &self,
                p: &conflux_livekit::LiveKitParticipant,
                events_tx: &broadcast::Sender<ConferenceEvent>,
            ) {
                if (!self.local_sid.is_empty() && p.sid == self.local_sid)
                    || (!self.local_identity.is_empty() && p.identity == self.local_identity)
                {
                    return;
                }
                let user_id = normalize_matrix_speaker_key(&p.identity);
                if user_id.is_empty()
                    || (!self.self_user_id.is_empty() && user_id == self.self_user_id)
                {
                    return;
                }
                let (audio_muted, video_active, screen_sharing) = extract_lk_media_state(p);
                if let Ok(mut cache) = self.lk_media_state.lock() {
                    cache.insert(user_id.clone(), (audio_muted, video_active, screen_sharing));
                }
                if !p.sid.is_empty()
                    && let Ok(mut sids) = self.lk_sid_to_user.lock()
                {
                    sids.insert(p.sid.clone(), user_id.clone());
                }
                let roster = self.client.participants().await;
                let existing = roster.into_iter().find(|mp| mp.user_id == user_id);
                let display_name = existing
                    .as_ref()
                    .map(|mp| mp.display_name.clone())
                    .filter(|s| !s.trim().is_empty())
                    .or_else(|| (!p.name.trim().is_empty()).then(|| p.name.clone()))
                    .unwrap_or_else(|| user_id.clone());
                let hand_raised = existing.as_ref().is_some_and(|mp| mp.hand_raised);
                let _ =
                    events_tx.send(ConferenceEvent::ParticipantUpdated(ConferenceParticipant {
                        id: user_id,
                        display_name,
                        role: ConferenceRole::Attendee,
                        in_lobby: false,
                        audio_muted,
                        video_active,
                        screen_sharing,
                        hand_raised,
                        reaction_emoji: None,
                    }));
            }
            async fn on_remote_participant_left(
                &self,
                sid: &str,
                events_tx: &broadcast::Sender<ConferenceEvent>,
            ) {
                if !self.local_sid.is_empty() && sid == self.local_sid {
                    return;
                }
                let removed_uid = self.lk_sid_to_user.lock().ok().and_then(|mut sids| {
                    let uid = sids.remove(sid)?;
                    let still_present = sids.values().any(|u| u == &uid);
                    (!still_present).then_some(uid)
                });
                let Some(user_id) = removed_uid else {
                    return;
                };
                if let Ok(mut cache) = self.lk_media_state.lock() {
                    cache.remove(&user_id);
                }
                let roster = self.client.participants().await;
                if let Some(existing) = roster.into_iter().find(|mp| mp.user_id == user_id) {
                    let _ = events_tx.send(ConferenceEvent::ParticipantUpdated(
                        ConferenceParticipant {
                            id: user_id,
                            display_name: existing.display_name,
                            role: ConferenceRole::Attendee,
                            in_lobby: false,
                            audio_muted: true,
                            video_active: false,
                            screen_sharing: false,
                            hand_raised: existing.hand_raised,
                            reaction_emoji: None,
                        },
                    ));
                }
            }
            async fn on_bridge_closed(&self) {
                if let Ok(mut cache) = self.lk_media_state.lock() {
                    cache.clear();
                }
                if let Ok(mut sids) = self.lk_sid_to_user.lock() {
                    sids.clear();
                }
                *self.session_slot.lock().await = None;
            }
        }

        let (bridge, handles) = conflux_livekit::session::bridge::spawn_livekit_media_bridge(
            conflux_livekit::session::bridge::LiveKitBridgeConfig {
                session,
                lk_events,
                events_tx: self.events_tx.clone(),
                hooks: MatrixLiveKitHooks {
                    client: self.client.clone(),
                    session_slot: Arc::clone(&self.session),
                    lk_media_state: Arc::clone(&self.lk_media_state),
                    lk_sid_to_user: Arc::clone(&self.lk_sid_to_user),
                    local_sid,
                    local_identity,
                    self_user_id,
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
    use conflux_core::WebRtcMediaCommand;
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
