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
use tokio::sync::{Mutex, broadcast, mpsc};

pub fn livekit_capabilities() -> Capabilities {
    Capabilities {
        audio: true,
        video: true,
        screenshare: true,
        share_screen_audio: true,
        chat: false,
        typing_indicator: false,
        breakout_rooms: false,
        breakout_control: false,
        presentation_view: false,
        raise_hand: false,
        polls: false,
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
    events_tx: broadcast::Sender<ConferenceEvent>,
    event_task: Option<tokio::task::JoinHandle<()>>,
    media_tasks: Arc<std::sync::Mutex<Vec<tokio::task::JoinHandle<()>>>>,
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
            events_tx,
            event_task: None,
            media_tasks: Arc::new(std::sync::Mutex::new(Vec::new())),
        }
    }

    fn abort_media_tasks(&self) {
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
            normalized_url: parsed.ws_base_url,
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

        if !display_name.trim().is_empty() {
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
        let tx = self.events_tx.clone();
        let roster_bg = Arc::clone(&self.participants);
        if let Some(old) = self.event_task.take() {
            old.abort();
        }
        self.event_task = Some(tokio::spawn(async move {
            loop {
                let ev = match lk_rx.recv().await {
                    Ok(ev) => ev,
                    Err(broadcast::error::RecvError::Lagged(skipped)) => {
                        tracing::warn!(skipped, "LiveKit backend event receiver lagged");
                        continue;
                    }
                    Err(broadcast::error::RecvError::Closed) => break,
                };
                match ev {
                    LiveKitEvent::ParticipantUpdated(p) => {
                        let mapped = map_lk_participant(&p);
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
                        let _ = tx.send(ConferenceEvent::ParticipantLeft { id: sid });
                    }
                    LiveKitEvent::Reconnecting { attempt } => {
                        let _ = tx.send(ConferenceEvent::Error(format!(
                            "Reconnecting LiveKit (attempt {attempt})…"
                        )));
                    }
                    LiveKitEvent::Reconnected => {
                        let _ = tx.send(ConferenceEvent::StateChanged(ConferenceState::Connected));
                    }
                    LiveKitEvent::Disconnected { .. } => {
                        let _ = tx.send(ConferenceEvent::StateChanged(ConferenceState::Left));
                        break;
                    }
                    _ => {}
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

    async fn send_chat(&self, _text: &str) -> CoreResult<()> {
        Err(CoreError::UnsupportedCapability {
            backend: "livekit",
            capability: "chat",
        })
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
        let bind_addr = SocketAddr::new(IpAddr::V4(Ipv4Addr::UNSPECIFIED), 0);
        let (audio_track, video_track) = session
            .publish_audio_and_video("camera", 640, 480, bind_addr)
            .await?;
        let outbound_tx = session
            .publisher_outbound_tx()
            .await
            .ok_or_else(|| CoreError::Media("LiveKit publisher outbound_tx missing".into()))?;
        let inbound_rx = session.subscribe_inbound_media();
        let keyframe_requested = session.keyframe_flag();
        let quality = session.quality();
        let negotiated_video_codec = session.negotiated_video_codec_rx();
        let (speakers_tx, speakers_rx) = broadcast::channel::<Vec<(String, f32)>>(32);
        let mut lk_events = session.client.subscribe();
        let speakers_task = tokio::spawn(async move {
            loop {
                match lk_events.recv().await {
                    Ok(LiveKitEvent::SpeakersChanged(s)) => {
                        let _ = speakers_tx.send(s);
                    }
                    Ok(_) => {}
                    Err(broadcast::error::RecvError::Lagged(skipped)) => {
                        tracing::warn!(skipped, "LiveKit speakers receiver lagged");
                    }
                    Err(broadcast::error::RecvError::Closed) => break,
                }
            }
        });

        let (cmd_tx, mut cmd_rx) = mpsc::channel::<WebRtcMediaCommand>(32);
        let audio_sid = audio_track.sid;
        let video_sid = video_track.sid;
        let mut screen_sid: Option<String> = None;
        let mut screen_audio_sid: Option<String> = None;
        let mut lk_health_events = session.client.subscribe();
        let events_for_recovery = self.events_tx.clone();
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
                                let _ = session.client.mute_track(&audio_sid, muted).await;
                            }
                            WebRtcMediaCommand::SetCameraActive { active, .. } => {
                                let _ = session.client.mute_track(&video_sid, !active).await;
                            }
                            WebRtcMediaCommand::SetScreenShareActive {
                                active,
                                width,
                                height,
                                has_audio,
                            } => {
                                if active {
                                    if screen_sid.is_none()
                                        && let Ok(new_screen) = session
                                            .publish_screenshare_on_existing_publisher(
                                                "screenshare",
                                                width.max(1280),
                                                height.max(720),
                                            )
                                            .await
                                    {
                                        screen_sid = Some(new_screen.sid);
                                    }
                                    if has_audio {
                                        if screen_audio_sid.is_none()
                                            && let Ok(new_sa) = session
                                                .publish_screenshare_audio_on_existing_publisher(
                                                    "screenshare_audio",
                                                )
                                                .await
                                        {
                                            screen_audio_sid = Some(new_sa.sid);
                                        }
                                    } else if let Some(sa_sid) = screen_audio_sid.take() {
                                        session.stop_screenshare_audio().await;
                                        let _ = session.client.mute_track(&sa_sid, true).await;
                                    }
                                } else {
                                    if let Some(sid) = screen_sid.take() {
                                        session.mark_screenshare_stopped().await;
                                        let _ = session.client.mute_track(&sid, true).await;
                                    }
                                    if let Some(sa_sid) = screen_audio_sid.take() {
                                        session.stop_screenshare_audio().await;
                                        let _ = session.client.mute_track(&sa_sid, true).await;
                                    }
                                }
                            }
                            WebRtcMediaCommand::Close => {
                                session.close().await;
                                break;
                            }
                        }
                    }
                    ev_res = lk_health_events.recv() => {
                        if let Ok(LiveKitEvent::Reconnected) = ev_res {
                            if session.publisher_needs_recovery_after_ws_reconnect().await {
                                let _ = events_for_recovery.send(ConferenceEvent::Error(
                                    "Connection dropped — reconnecting LiveKit media…".into(),
                                ));
                                if session.rebuild_publisher_media("LiveKit WS reconnected while media was disrupted").await.is_ok() {
                                    backoff.record_success();
                                    let _ = events_for_recovery.send(ConferenceEvent::StateChanged(ConferenceState::Connected));
                                } else {
                                    backoff.record_failure();
                                }
                            } else {
                                session.request_keyframes().await;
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
            quality,
            negotiated_video_codec,
            screen_audio_mode: ScreenAudioMode::DedicatedTrack,
        }))
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::default_registry;
    use conflux_livekit::{LiveKitMockConfig, start_livekit_mock_server};
    use std::time::Duration;

    #[tokio::test]
    async fn standalone_livekit_provider_detect_probe_join_media_and_leave() {
        let server =
            start_livekit_mock_server("127.0.0.1:0".parse().unwrap(), LiveKitMockConfig::default())
                .await
                .expect("start standalone LiveKit mock server");

        let url = server.meeting_url("eyJhbGciOiJIUzI1NiJ9.eyJzdWIiOiJ0ZXN0In0.sig");
        let reg = default_registry();
        let provider = reg.detect(&url).expect("LiveKitProvider should detect URL");
        assert_eq!(provider.protocol_id(), "livekit");
        assert_eq!(provider.display_name(), "LiveKit Meet");

        let mut backend = provider.create_backend().unwrap();
        let report = backend.probe(&url).await.expect("probe LiveKit URL");
        assert_eq!(report.protocol_id, "livekit");
        assert!(report.summary.contains("conflux-livekit-room"));
        assert!(report.capabilities.audio && report.capabilities.video);
        assert!(!report.capabilities.breakout_rooms && !report.capabilities.polls);

        let mut events = backend.subscribe();
        backend
            .join(&url, "Felix Wagner")
            .await
            .expect("join standalone LiveKit room");

        let mut saw_connected = false;
        let mut saw_remote = false;
        let mut saw_media_ready = false;
        let deadline = tokio::time::Instant::now() + Duration::from_secs(3);
        while tokio::time::Instant::now() < deadline
            && !(saw_connected && saw_remote && saw_media_ready)
        {
            if let Ok(Ok(ev)) =
                tokio::time::timeout(Duration::from_millis(200), events.recv()).await
            {
                match ev {
                    ConferenceEvent::StateChanged(ConferenceState::Connected) => {
                        saw_connected = true;
                    }
                    ConferenceEvent::ParticipantJoined(p) if p.display_name == "Ada Lovelace" => {
                        saw_remote = true;
                    }
                    ConferenceEvent::ServerInfo {
                        detail,
                        media_ready: true,
                    } if detail.contains("conflux-livekit-room") => {
                        saw_media_ready = true;
                    }
                    _ => {}
                }
            }
        }
        assert!(saw_connected, "Expected Connected state");
        assert!(
            saw_remote,
            "Expected initial remote participant Ada Lovelace"
        );
        assert!(saw_media_ready, "Expected ServerInfo with media_ready=true");

        let bridge = backend
            .start_webrtc_media()
            .await
            .expect("start standalone LiveKit WebRTC media bridge")
            .expect("LiveKit backend should return ConferenceMediaBridge");
        bridge
            .cmd_tx
            .send(WebRtcMediaCommand::SetMicMuted(false))
            .await
            .unwrap();
        bridge
            .cmd_tx
            .send(WebRtcMediaCommand::SetCameraActive {
                active: true,
                width: 640,
                height: 480,
            })
            .await
            .unwrap();
        assert!(backend.capabilities().share_screen_audio);
        assert_eq!(bridge.screen_audio_mode, ScreenAudioMode::DedicatedTrack);
        bridge
            .cmd_tx
            .send(WebRtcMediaCommand::SetScreenShareActive {
                active: true,
                width: 1280,
                height: 720,
                has_audio: true,
            })
            .await
            .unwrap();
        tokio::time::sleep(Duration::from_millis(250)).await;
        bridge
            .cmd_tx
            .send(WebRtcMediaCommand::SetScreenShareActive {
                active: false,
                width: 0,
                height: 0,
                has_audio: false,
            })
            .await
            .unwrap();
        tokio::time::sleep(Duration::from_millis(100)).await;

        backend.leave().await.expect("leave LiveKit room");
        server.shutdown();
    }
}
