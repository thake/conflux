//! Jitsi Meet (XMPP/MUC + Jingle + JVB WebRTC) adapter implementing [`MeetingProvider`],
//! [`MeetingBackend`], and [`ModeratorController`].

use crate::protocol::{
    BackendProbeReport, Capabilities, ConferenceChatMessage, ConferenceEvent,
    ConferenceMediaBridge, ConferenceParticipant, ConferenceRole, ConferenceState, CoreError,
    CoreResult, MeetingBackend, MeetingProvider, ModeratorController, ScreenAudioMode,
    WebRtcMediaCommand,
};
use crate::resilience::ResilientOutboundPump;
use async_trait::async_trait;
use conflux_jitsi::{
    JingleSsrc, JingleSsrcGroup, JingleStanza, JitsiClient, JitsiEvent, JitsiMeetingUrl,
    JitsiParticipant, JitsiState, UnifiedPlanRemoteTrack, jingle_to_sdp_offer,
    jingle_to_unified_plan_sdp, sdp_answer_to_jingle_accept,
};
use conflux_media::hwaccel::VideoCodec;
use conflux_media::webrtc::{WebRtcHandle, WebRtcInboundSample, WebRtcMediaKind, WebRtcPeer};
use std::collections::HashMap;
use std::net::{IpAddr, Ipv4Addr, SocketAddr};
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering};
use tokio::sync::{Mutex, broadcast, mpsc};
use tracing::{info, warn};

pub fn jitsi_capabilities(is_moderator: bool) -> Capabilities {
    Capabilities {
        audio: true,
        video: true,
        screenshare: true,
        share_screen_audio: false,
        chat: true,
        private_chat: true,
        typing_indicator: false,
        breakout_rooms: false,
        breakout_control: false,
        presentation_view: false,
        whiteboard_draw: false,
        raise_hand: true,
        reactions: true,
        polls: false,
        moderator_controls: is_moderator,
    }
}

pub struct JitsiProvider;

impl MeetingProvider for JitsiProvider {
    fn protocol_id(&self) -> &'static str {
        "jitsi"
    }

    fn display_name(&self) -> &'static str {
        "Jitsi Meet"
    }

    fn capabilities(&self) -> Capabilities {
        jitsi_capabilities(true)
    }

    fn matches_url(&self, url: &str) -> u8 {
        JitsiMeetingUrl::match_score(url)
    }

    fn create_backend(&self) -> CoreResult<Box<dyn MeetingBackend>> {
        Ok(Box::new(JitsiBackend::new()?))
    }
}

struct JitsiModeratorAdapter {
    client: JitsiClient,
}

#[async_trait]
impl ModeratorController for JitsiModeratorAdapter {
    async fn mute_participant(&self, user_id: &str, muted: bool) -> CoreResult<()> {
        self.client
            .mute_participant(user_id, muted)
            .await
            .map_err(|e| CoreError::Protocol(e.to_string()))
    }

    async fn mute_all(&self, _except_presenters: bool) -> CoreResult<()> {
        let participants = self.client.participants().await;
        for p in participants {
            let _ = self.client.mute_participant(&p.nick, true).await;
        }
        Ok(())
    }

    async fn admit_guest(&self, _user_id: &str, _allow: bool) -> CoreResult<()> {
        Ok(())
    }

    async fn kick_participant(&self, user_id: &str) -> CoreResult<()> {
        self.client
            .kick_participant(user_id)
            .await
            .map_err(|e| CoreError::Protocol(e.to_string()))
    }

    async fn assign_presenter(&self, _user_id: &str) -> CoreResult<()> {
        Ok(())
    }
}

pub struct JitsiBackend {
    client: JitsiClient,
    is_moderator: Arc<AtomicBool>,
    events_tx: broadcast::Sender<ConferenceEvent>,
    bridge_task: tokio::task::JoinHandle<()>,
    media_tasks: Arc<std::sync::Mutex<Vec<tokio::task::JoinHandle<()>>>>,
    active_peer: Arc<Mutex<Option<WebRtcHandle>>>,
}

impl JitsiBackend {
    pub fn new() -> CoreResult<Self> {
        let client = JitsiClient::new().map_err(|e| CoreError::Protocol(e.to_string()))?;
        let mut jrx = client.subscribe();
        let (events_tx, _) = broadcast::channel(256);
        let is_moderator = Arc::new(AtomicBool::new(false));
        let is_mod_bg = Arc::clone(&is_moderator);
        let client_bg = client.clone();
        let tx = events_tx.clone();
        let bridge_task = tokio::spawn(async move {
            loop {
                match jrx.recv().await {
                    Ok(ev) => match ev {
                        JitsiEvent::StateChanged(st) => {
                            let mapped = match st {
                                JitsiState::Connecting => ConferenceState::Connecting,
                                JitsiState::Connected => {
                                    let is_mod = client_bg.is_moderator().await;
                                    is_mod_bg.store(is_mod, Ordering::Relaxed);
                                    let _ = tx.send(ConferenceEvent::CapabilitiesChanged(
                                        jitsi_capabilities(is_mod),
                                    ));
                                    let _ = tx.send(ConferenceEvent::ServerInfo {
                                        detail: "Jitsi Meet · JVB WebRTC".into(),
                                        media_ready: true,
                                    });
                                    ConferenceState::Connected
                                }
                                JitsiState::Left => ConferenceState::Left,
                                JitsiState::Failed(msg) => ConferenceState::Failed(msg),
                            };
                            let _ = tx.send(ConferenceEvent::StateChanged(mapped));
                        }
                        JitsiEvent::ParticipantJoined(p) => {
                            let _ = tx.send(ConferenceEvent::ParticipantJoined(map_participant(p)));
                        }
                        JitsiEvent::ParticipantUpdated(p) => {
                            let _ =
                                tx.send(ConferenceEvent::ParticipantUpdated(map_participant(p)));
                        }
                        JitsiEvent::ParticipantLeft { nick } => {
                            let _ = tx.send(ConferenceEvent::ParticipantLeft { id: nick });
                        }
                        JitsiEvent::ChatReceived(m) => {
                            let _ = tx.send(ConferenceEvent::ChatReceived(ConferenceChatMessage {
                                id: m.id,
                                sender_id: m.sender_nick,
                                sender_name: m.sender_name,
                                text: m.text,
                                timestamp: m.timestamp,
                                is_self: m.is_self,
                                recipient_id: m.recipient_nick,
                                recipient_name: m.recipient_name,
                            }));
                        }
                        JitsiEvent::ReactionReceived {
                            sender_nick,
                            sender_name,
                            emoji,
                        } => {
                            let _ = tx.send(ConferenceEvent::ReactionReceived {
                                participant_id: sender_nick,
                                participant_name: sender_name,
                                emoji,
                            });
                        }
                        JitsiEvent::LocalAudioMuted(muted) => {
                            let _ = tx.send(ConferenceEvent::LocalAudioMuted(muted));
                        }
                        JitsiEvent::Error(e) => {
                            let _ = tx.send(ConferenceEvent::Error(e));
                        }
                        _ => {}
                    },
                    Err(broadcast::error::RecvError::Lagged(skipped)) => {
                        warn!(skipped, "Jitsi backend event bridge lagged");
                    }
                    Err(broadcast::error::RecvError::Closed) => break,
                }
            }
        });
        Ok(Self {
            client,
            is_moderator,
            events_tx,
            bridge_task,
            media_tasks: Arc::new(std::sync::Mutex::new(Vec::new())),
            active_peer: Arc::new(Mutex::new(None)),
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

impl Drop for JitsiBackend {
    fn drop(&mut self) {
        self.bridge_task.abort();
        self.abort_media_tasks();
    }
}

fn map_participant(p: JitsiParticipant) -> ConferenceParticipant {
    ConferenceParticipant {
        id: p.nick,
        display_name: p.display_name,
        role: if p.is_moderator {
            ConferenceRole::Organizer
        } else {
            ConferenceRole::Attendee
        },
        in_lobby: false,
        audio_muted: p.audio_muted,
        video_active: !p.video_muted,
        screen_sharing: false,
        hand_raised: p.hand_raised,
        reaction_emoji: None,
    }
}

struct JingleMediaCtx {
    client: JitsiClient,
    bind_addr: SocketAddr,
    inbound_tx: broadcast::Sender<WebRtcInboundSample>,
    sink_tx: tokio::sync::watch::Sender<
        Option<mpsc::Sender<conflux_media::webrtc::WebRtcOutboundSample>>,
    >,
    active_peer: Arc<Mutex<Option<WebRtcHandle>>>,
    mid_to_owner: Arc<Mutex<HashMap<String, String>>>,
    colibri_task: Arc<Mutex<Option<tokio::task::JoinHandle<()>>>>,
    bridge_keyframe_flag: Arc<AtomicBool>,
}

async fn accept_jingle_offer(ctx: &JingleMediaCtx, offer: &JingleStanza) -> CoreResult<()> {
    let offer_sdp = jingle_to_sdp_offer(offer);
    let content_summary: Vec<String> = offer
        .contents
        .iter()
        .map(|c| {
            format!(
                "{}:{}:ws={}:sctp={:?}",
                c.name,
                c.media,
                c.colibri_ws_url.is_some(),
                c.sctp_port
            )
        })
        .collect();
    info!(
        sid = %offer.sid,
        offer_lines = offer_sdp.lines().count(),
        ?content_summary,
        "Translating Jitsi Jingle offer to Unified Plan SDP"
    );
    let (peer, answer_sdp) = WebRtcPeer::accept_offer(&offer_sdp, ctx.bind_addr)
        .await
        .map_err(|e| CoreError::Media(format!("Jitsi str0m accept_offer failed: {e}")))?;

    let our_jid = ctx.client.local_jid().await;
    let accept_id = format!("accept-{}", uuid::Uuid::new_v4().simple());
    let accept_xml = sdp_answer_to_jingle_accept(&answer_sdp, &accept_id, offer, &our_jid);
    ctx.client
        .send_jingle_xml(accept_xml)
        .await
        .map_err(|e| CoreError::Protocol(e.to_string()))?;

    // If JVB advertised a Colibri WebSocket URL, connect and send ReceiverVideoConstraints
    if let Some(ws_url) = offer
        .contents
        .iter()
        .find_map(|c| c.colibri_ws_url.as_ref())
        .cloned()
    {
        let h = ctx.client.spawn_colibri_ws(ws_url);
        if let Some(old) = ctx.colibri_task.lock().await.replace(h) {
            old.abort();
        }
    }

    let mut handle = peer.start();
    let peer_kf = handle.keyframe_flag();
    let _ = ctx.sink_tx.send(Some(handle.outbound_tx.clone()));
    let mut rx = std::mem::replace(&mut handle.inbound_rx, mpsc::channel(1).1);
    let mut data_rx = std::mem::replace(&mut handle.inbound_data_rx, mpsc::channel(1).1);

    // Also send ReceiverVideoConstraints over the Colibri SCTP DataChannel when SCTP is negotiated
    let constraints_json = serde_json::json!({
        "colibriClass": "ReceiverVideoConstraints",
        "defaultConstraints": { "maxHeight": 720 },
        "lastN": 12
    })
    .to_string()
    .into_bytes();
    let _ = handle.send_data("colibri", false, constraints_json).await;

    let fwd_tx = ctx.inbound_tx.clone();
    let mid_map = Arc::clone(&ctx.mid_to_owner);
    let client_lbl = ctx.client.clone();
    let bridge_kf = Arc::clone(&ctx.bridge_keyframe_flag);
    tokio::spawn(async move {
        let mut kf_iv = tokio::time::interval(std::time::Duration::from_millis(50));
        loop {
            tokio::select! {
                _ = kf_iv.tick() => {
                    if peer_kf.swap(false, Ordering::Relaxed) {
                        bridge_kf.store(true, Ordering::Relaxed);
                    }
                }
                maybe_sample = rx.recv() => {
                    let Some(mut sample) = maybe_sample else {
                        break;
                    };
                    if sample.kind != WebRtcMediaKind::Audio && sample.label.is_none() {
                        let owner = mid_map.lock().await.get(&sample.mid).cloned();
                        let resolved = if let Some(nick) = owner {
                            client_lbl
                                .participants()
                                .await
                                .into_iter()
                                .find(|p| p.nick == nick)
                                .map(|p| p.display_name)
                                .unwrap_or(nick)
                        } else {
                            "Jitsi Participant".to_string()
                        };
                        sample.label = Some(resolved);
                    }
                    let _ = fwd_tx.send(sample);
                }
                maybe_dc = data_rx.recv() => {
                    if maybe_dc.is_none() {
                        break;
                    }
                }
            }
        }
    });

    if let Some(old) = ctx.active_peer.lock().await.replace(handle) {
        old.stop();
    }
    info!(sid = %offer.sid, "Accepted Jitsi Jingle session-initiate and connected str0m WebRTC peer");
    Ok(())
}

async fn apply_jingle_source_add(
    src_add: &JingleStanza,
    base_offer: &Arc<Mutex<Option<JingleStanza>>>,
    remote_tracks: &Arc<Mutex<Vec<UnifiedPlanRemoteTrack>>>,
    mid_to_owner: &Arc<Mutex<HashMap<String, String>>>,
    active_peer: &Arc<Mutex<Option<WebRtcHandle>>>,
) {
    let Some(base) = base_offer.lock().await.clone() else {
        return;
    };
    let mut tracks = remote_tracks.lock().await;
    let mut owner_map = mid_to_owner.lock().await;
    let mut changed = false;

    for content in &src_add.contents {
        if content.ssrcs.is_empty() || (content.media != "audio" && content.media != "video") {
            continue;
        }
        // Group SSRCs belonging to the same participant (`owner` JID resource or `msid`)
        let mut by_key: Vec<(String, Vec<JingleSsrc>)> = Vec::new();
        for s in &content.ssrcs {
            let owner_nick = s
                .owner
                .as_deref()
                .and_then(|o| o.split('/').next_back())
                .filter(|n| !n.is_empty())
                .map(str::to_string)
                .or_else(|| {
                    s.msid
                        .as_deref()
                        .and_then(|m| m.split_whitespace().next())
                        .map(str::to_string)
                })
                .unwrap_or_else(|| format!("ssrc{}", s.ssrc));
            if let Some((_, list)) = by_key.iter_mut().find(|(k, _)| k == &owner_nick) {
                list.push(s.clone());
            } else {
                by_key.push((owner_nick, vec![s.clone()]));
            }
        }

        for (owner_nick, ssrcs) in by_key {
            let sanitized: String = owner_nick
                .chars()
                .filter(|c| c.is_ascii_alphanumeric() || *c == '-' || *c == '_')
                .take(16)
                .collect();
            let mid = format!("r-{}-{sanitized}", &content.media[..1]);
            if tracks.iter().any(|t| t.mid == mid) {
                continue;
            }
            let ssrc_set: std::collections::HashSet<&str> =
                ssrcs.iter().map(|s| s.ssrc.as_str()).collect();
            let groups: Vec<JingleSsrcGroup> = content
                .ssrc_groups
                .iter()
                .filter(|g| g.ssrcs.iter().any(|s| ssrc_set.contains(s.as_str())))
                .cloned()
                .collect();
            owner_map.insert(mid.clone(), owner_nick);
            tracks.push(UnifiedPlanRemoteTrack {
                mid,
                media: content.media.clone(),
                ssrcs,
                ssrc_groups: groups,
            });
            changed = true;
        }
    }

    if !changed {
        return;
    }
    let reoffer_sdp = jingle_to_unified_plan_sdp(&base, &tracks);
    let track_count = tracks.len();
    drop(owner_map);
    drop(tracks);

    if let Some(peer) = active_peer.lock().await.as_ref() {
        match peer.accept_reoffer(reoffer_sdp).await {
            Ok(_) => {
                info!(
                    track_count,
                    "Applied Jitsi Jingle source-add Unified Plan re-offer to str0m"
                );
            }
            Err(e) => {
                warn!(error = %e, "Failed to apply Jitsi Jingle source-add re-offer");
            }
        }
    }
}

#[async_trait]
impl MeetingBackend for JitsiBackend {
    fn protocol_id(&self) -> &'static str {
        "jitsi"
    }

    fn display_name(&self) -> &'static str {
        "Jitsi Meet"
    }

    fn capabilities(&self) -> Capabilities {
        jitsi_capabilities(self.is_moderator.load(Ordering::Relaxed))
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
        Ok(BackendProbeReport {
            protocol_id: "jitsi".into(),
            protocol_name: "Jitsi Meet".into(),
            normalized_url: parsed.redacted_url(),
            server_host: parsed.host,
            summary: format!(
                "Jitsi Meet ({}) | domain={} | muc={} | reachable={}",
                parsed.room, cfg.domain, cfg.muc_domain, cfg.server_reachable
            ),
            capabilities: jitsi_capabilities(true),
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
        Err(CoreError::UnsupportedCapability {
            backend: "jitsi",
            capability: "typing_indicator",
        })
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

    fn moderation(&self) -> Option<Arc<dyn ModeratorController>> {
        Some(Arc::new(JitsiModeratorAdapter {
            client: self.client.clone(),
        }))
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
        if let Some(peer) = self.active_peer.lock().await.take() {
            peer.stop();
        }
        self.client
            .leave()
            .await
            .map_err(|e| CoreError::Protocol(e.to_string()))
    }

    async fn start_webrtc_media(&self) -> CoreResult<Option<ConferenceMediaBridge>> {
        self.abort_media_tasks();
        let bind_addr = SocketAddr::new(IpAddr::V4(Ipv4Addr::UNSPECIFIED), 0);
        let (inbound_tx, inbound_rx) = broadcast::channel::<WebRtcInboundSample>(256);
        let (_speakers_tx, speakers_rx) = broadcast::channel::<Vec<(String, f32)>>(16);
        let (cmd_tx, mut cmd_rx) = mpsc::channel::<WebRtcMediaCommand>(32);
        let (codec_tx, codec_rx) = tokio::sync::watch::channel(VideoCodec::Vp8);
        let (_sim_tx, sim_rx) = tokio::sync::watch::channel(Vec::<String>::new());
        let pump = ResilientOutboundPump::spawn(None);
        let outbound_tx = pump.bridge_tx();
        let sink_tx_j = pump.sink_handle();
        let sink_tx_ctrl = pump.sink_handle();

        let mut jrx = self.client.subscribe();
        let base_offer: Arc<Mutex<Option<JingleStanza>>> = Arc::new(Mutex::new(None));
        let remote_tracks: Arc<Mutex<Vec<UnifiedPlanRemoteTrack>>> =
            Arc::new(Mutex::new(Vec::new()));
        let mid_to_owner: Arc<Mutex<HashMap<String, String>>> =
            Arc::new(Mutex::new(HashMap::new()));
        let colibri_task: Arc<Mutex<Option<tokio::task::JoinHandle<()>>>> =
            Arc::new(Mutex::new(None));
        let keyframe_requested = Arc::new(AtomicBool::new(false));
        let media_ctx = JingleMediaCtx {
            client: self.client.clone(),
            bind_addr,
            inbound_tx: inbound_tx.clone(),
            sink_tx: sink_tx_j,
            active_peer: Arc::clone(&self.active_peer),
            mid_to_owner: Arc::clone(&mid_to_owner),
            colibri_task: Arc::clone(&colibri_task),
            bridge_keyframe_flag: Arc::clone(&keyframe_requested),
        };

        // If Jicofo already sent `session-initiate` before start_webrtc_media was invoked, accept it now!
        if let Some(existing_offer) = self.client.last_jingle_offer().await {
            *base_offer.lock().await = Some(existing_offer.clone());
            if let Err(e) = accept_jingle_offer(&media_ctx, &existing_offer).await {
                warn!(error = %e, "Initial Jitsi Jingle session-initiate accept failed");
            } else {
                for sa in self.client.pending_source_adds().await {
                    apply_jingle_source_add(
                        &sa,
                        &base_offer,
                        &remote_tracks,
                        &mid_to_owner,
                        &media_ctx.active_peer,
                    )
                    .await;
                }
            }
        }

        let jingle_task = tokio::spawn(async move {
            let _codec_keep = codec_tx;
            let _pump_keep = pump;
            while let Ok(ev) = jrx.recv().await {
                match ev {
                    JitsiEvent::JingleOffer(offer) => {
                        *base_offer.lock().await = Some(offer.clone());
                        remote_tracks.lock().await.clear();
                        media_ctx.mid_to_owner.lock().await.clear();
                        if let Err(e) = accept_jingle_offer(&media_ctx, &offer).await {
                            warn!(error = %e, "Jitsi Jingle session-initiate accept failed");
                        }
                    }
                    JitsiEvent::JingleSourceAdd(src_add) => {
                        apply_jingle_source_add(
                            &src_add,
                            &base_offer,
                            &remote_tracks,
                            &media_ctx.mid_to_owner,
                            &media_ctx.active_peer,
                        )
                        .await;
                    }
                    JitsiEvent::JingleTerminated { .. } => {
                        let _ = media_ctx.sink_tx.send(None);
                        if let Some(old) = media_ctx.colibri_task.lock().await.take() {
                            old.abort();
                        }
                        if let Some(old) = media_ctx.active_peer.lock().await.take() {
                            old.stop();
                        }
                    }
                    _ => {}
                }
            }
            if let Some(old) = media_ctx.colibri_task.lock().await.take() {
                old.abort();
            }
        });

        let client_ctrl = self.client.clone();
        let active_peer_ctrl = Arc::clone(&self.active_peer);
        let ctrl_task = tokio::spawn(async move {
            while let Some(cmd) = cmd_rx.recv().await {
                match cmd {
                    WebRtcMediaCommand::SetMicMuted(muted) => {
                        let _ = client_ctrl.set_audio_muted(muted).await;
                    }
                    WebRtcMediaCommand::SetCameraActive { active, .. } => {
                        let _ = client_ctrl.set_video_muted(!active).await;
                    }
                    WebRtcMediaCommand::SetScreenShareActive { active, .. } => {
                        let _ = client_ctrl.set_video_muted(!active).await;
                    }
                    WebRtcMediaCommand::SetRemoteVideoViewport { .. } => {}
                    WebRtcMediaCommand::Close => {
                        let _ = sink_tx_ctrl.send(None);
                        if let Some(old) = active_peer_ctrl.lock().await.take() {
                            old.stop();
                        }
                        break;
                    }
                }
            }
        });

        if let Ok(mut tasks) = self.media_tasks.lock() {
            tasks.push(jingle_task);
            tasks.push(ctrl_task);
        }

        Ok(Some(ConferenceMediaBridge {
            outbound_tx,
            inbound_rx,
            speakers_rx,
            cmd_tx,
            keyframe_requested,
            screen_keyframe_requested: Arc::new(AtomicBool::new(false)),
            quality: Arc::new(conflux_media::AdaptiveVideoQuality::new(
                conflux_media::AdaptiveBitrateConfig::webrtc_camera(),
            )),
            negotiated_video_codec: codec_rx,
            negotiated_simulcast_rids: sim_rx,
            sfu_subscribed_simulcast_mask: Arc::new(std::sync::atomic::AtomicU8::new(
                conflux_media::SIMULCAST_MASK_ALL,
            )),
            screen_audio_mode: ScreenAudioMode::MixIntoMainAudio,
        }))
    }
}
