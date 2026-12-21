//! Jitsi Meet (XMPP/MUC + Jingle + JVB WebRTC) adapter implementing [`MeetingProvider`],
//! [`MeetingBackend`], and [`ModeratorController`].

use crate::protocol::{
    BackendProbeReport, BreakoutController, BreakoutJoinTarget, BreakoutParticipant, BreakoutRoom,
    Capabilities, ConferenceChatMessage, ConferenceEvent, ConferenceMediaBridge,
    ConferenceParticipant, ConferencePoll, ConferenceRole, ConferenceState, CoreError, CoreResult,
    CreateBreakoutRoomsRequest, MeetingBackend, MeetingProvider, ModeratorController,
    PollController, PollOption, ScreenAudioMode, WebRtcMediaCommand,
};
use crate::resilience::ResilientOutboundPump;
use async_trait::async_trait;
use conflux_jitsi::{
    JITSI_LOCAL_SCREEN_MID, JingleSsrc, JingleSsrcGroup, JingleStanza, JitsiBreakoutRoom,
    JitsiClient, JitsiEvent, JitsiMeetingUrl, JitsiParticipant, JitsiPoll, JitsiState,
    UnifiedPlanRemoteTrack, build_colibri_receiver_constraints, build_jingle_source_stanza,
    extract_sdp_section_ssrcs, jingle_to_unified_plan_sdp_full, parse_colibri_sender_constraints,
    sdp_answer_to_jingle_accept,
};
use conflux_media::hwaccel::VideoCodec;
use conflux_media::webrtc::{WebRtcHandle, WebRtcInboundSample, WebRtcMediaKind, WebRtcPeer};
use conflux_media::{
    AdaptiveBitrateConfig, AdaptiveVideoQuality, SIMULCAST_MASK_ALL, SIMULCAST_MASK_F,
    SIMULCAST_MASK_H, SIMULCAST_MASK_Q,
};
use std::collections::HashMap;
use std::net::{IpAddr, Ipv4Addr, SocketAddr};
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, AtomicU8, Ordering};
use tokio::sync::{Mutex, broadcast, mpsc};
use tracing::{info, warn};

pub fn jitsi_capabilities(is_moderator: bool) -> Capabilities {
    Capabilities {
        audio: true,
        video: true,
        screenshare: true,
        share_screen_audio: true,
        chat: true,
        private_chat: true,
        typing_indicator: false,
        breakout_rooms: true,
        breakout_control: is_moderator,
        presentation_view: false,
        whiteboard_draw: false,
        raise_hand: true,
        reactions: true,
        polls: true,
        poll_control: true,
        poll_publish: false,
        poll_cancel: false,
        moderator_controls: is_moderator,
        assign_presenter: false,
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

    async fn mute_all(&self, except_presenters: bool) -> CoreResult<()> {
        let local_nick = self.client.local_nick().await;
        let participants = self.client.participants().await;
        let mut first_err: Option<CoreError> = None;
        for p in participants {
            if p.nick == local_nick || (except_presenters && p.is_moderator) {
                continue;
            }
            if let Err(e) = self.client.mute_participant(&p.nick, true).await
                && first_err.is_none()
            {
                first_err = Some(CoreError::Protocol(e.to_string()));
            }
        }
        if let Some(err) = first_err {
            return Err(err);
        }
        Ok(())
    }

    async fn admit_guest(&self, user_id: &str, allow: bool) -> CoreResult<()> {
        self.client
            .admit_lobby_guest(user_id, allow)
            .await
            .map_err(|e| CoreError::Protocol(e.to_string()))
    }

    async fn kick_participant(&self, user_id: &str) -> CoreResult<()> {
        self.client
            .kick_participant(user_id)
            .await
            .map_err(|e| CoreError::Protocol(e.to_string()))
    }

    async fn assign_presenter(&self, _user_id: &str) -> CoreResult<()> {
        Err(CoreError::UnsupportedCapability {
            backend: "jitsi",
            capability: "assign_presenter",
        })
    }
}

struct JitsiPollAdapter {
    client: JitsiClient,
}

#[async_trait]
impl PollController for JitsiPollAdapter {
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

    async fn publish_results(&self, _poll_id: &str) -> CoreResult<()> {
        // Jitsi MUC JSON polls broadcast live tallies continuously as each vote arrives.
        Ok(())
    }

    async fn cancel_poll(&self) -> CoreResult<()> {
        Err(CoreError::UnsupportedCapability {
            backend: "jitsi",
            capability: "cancel_poll",
        })
    }
}

struct JitsiBreakoutAdapter {
    client: JitsiClient,
}

#[async_trait]
impl BreakoutController for JitsiBreakoutAdapter {
    async fn list_rooms(&self) -> CoreResult<Vec<BreakoutRoom>> {
        Ok(self
            .client
            .breakout_rooms()
            .await
            .into_iter()
            .filter(|r| !r.is_main)
            .enumerate()
            .map(|(i, r)| map_jitsi_breakout(i as u32 + 1, r))
            .collect())
    }

    async fn create_rooms(&self, req: CreateBreakoutRoomsRequest) -> CoreResult<()> {
        let count = req.room_count.clamp(1, 20);
        for i in 0..count {
            let name = req
                .room_names
                .get(i as usize)
                .cloned()
                .unwrap_or_else(|| format!("Breakout Room {}", i + 1));
            self.client
                .create_breakout_room(&name)
                .await
                .map_err(|e| CoreError::Protocol(e.to_string()))?;
        }
        Ok(())
    }

    async fn join_room(&self, room_id: &str) -> CoreResult<BreakoutJoinTarget> {
        let rooms = self.client.breakout_rooms().await;
        let room = rooms
            .iter()
            .find(|r| r.id == room_id || r.jid == room_id)
            .ok_or_else(|| {
                CoreError::Protocol(format!("Jitsi breakout room '{room_id}' not found"))
            })?;
        let join_url = self
            .client
            .breakout_room_join_url(room_id)
            .await
            .ok_or_else(|| CoreError::Protocol("Unable to build Jitsi breakout join URL".into()))?;
        Ok(BreakoutJoinTarget {
            room_id: room.id.clone(),
            room_name: room.name.clone(),
            join_url,
        })
    }

    async fn leave_room(&self) -> CoreResult<()> {
        Ok(())
    }

    async fn close_all_rooms(&self) -> CoreResult<()> {
        let mut first_err: Option<CoreError> = None;
        for r in self.client.breakout_rooms().await {
            if !r.is_main
                && let Err(e) = self.client.remove_breakout_room(&r.jid).await
                && first_err.is_none()
            {
                first_err = Some(CoreError::Protocol(e.to_string()));
            }
        }
        if let Some(err) = first_err {
            return Err(err);
        }
        Ok(())
    }

    async fn extend_rooms(&self, _extra_minutes: u32) -> CoreResult<()> {
        Err(CoreError::UnsupportedCapability {
            backend: "jitsi",
            capability: "extend_rooms",
        })
    }

    async fn send_broadcast_message(&self, message: &str) -> CoreResult<()> {
        self.client
            .send_chat(message)
            .await
            .map_err(|e| CoreError::Protocol(e.to_string()))
    }
}

fn map_jitsi_poll(p: JitsiPoll) -> ConferencePoll {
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
                id: o.id,
                key: o.label,
                vote_count: o.votes,
            })
            .collect(),
    }
}

fn map_jitsi_breakout(seq: u32, r: JitsiBreakoutRoom) -> BreakoutRoom {
    BreakoutRoom {
        id: r.id,
        name: r.name,
        sequence: seq,
        duration_secs: 0,
        remaining_secs: None,
        is_free_join: true,
        join_url: None,
        participants: r
            .participants
            .into_iter()
            .map(|(uid, dname)| BreakoutParticipant {
                user_id: uid,
                display_name: dname,
            })
            .collect(),
    }
}

struct AbortOnDrop(tokio::task::JoinHandle<()>);

impl Drop for AbortOnDrop {
    fn drop(&mut self) {
        self.0.abort();
    }
}

struct JitsiActivePeer {
    handle: WebRtcHandle,
    fwd_task: tokio::task::JoinHandle<()>,
}

impl Drop for JitsiActivePeer {
    fn drop(&mut self) {
        self.fwd_task.abort();
        self.handle.stop();
    }
}

pub struct JitsiBackend {
    client: JitsiClient,
    is_moderator: Arc<AtomicBool>,
    events_tx: broadcast::Sender<ConferenceEvent>,
    bridge_task: tokio::task::JoinHandle<()>,
    media_tasks: Arc<std::sync::Mutex<Vec<tokio::task::JoinHandle<()>>>>,
    active_peer: Arc<Mutex<Option<JitsiActivePeer>>>,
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
                                JitsiState::InLobby => ConferenceState::InLobby,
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
                                JitsiState::Denied(reason) => ConferenceState::Denied { reason },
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
                        JitsiEvent::RoleChanged { is_moderator } => {
                            is_mod_bg.store(is_moderator, Ordering::Relaxed);
                            let _ = tx.send(ConferenceEvent::CapabilitiesChanged(
                                jitsi_capabilities(is_moderator),
                            ));
                        }
                        JitsiEvent::PollUpdated(poll) => {
                            let _ = tx.send(ConferenceEvent::PollUpdated(poll.map(map_jitsi_poll)));
                        }
                        JitsiEvent::BreakoutRoomsUpdated(rooms) => {
                            let mapped = rooms
                                .into_iter()
                                .filter(|r| !r.is_main)
                                .enumerate()
                                .map(|(i, r)| map_jitsi_breakout(i as u32 + 1, r))
                                .collect();
                            let _ = tx.send(ConferenceEvent::BreakoutRoomsUpdated(mapped));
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
    active_peer: Arc<Mutex<Option<JitsiActivePeer>>>,
    mid_to_owner: Arc<Mutex<HashMap<String, String>>>,
    colibri_tx: Arc<Mutex<Option<mpsc::Sender<String>>>>,
    colibri_task: Arc<Mutex<Option<AbortOnDrop>>>,
    bridge_keyframe_flag: Arc<AtomicBool>,
    bridge_screen_keyframe_flag: Arc<AtomicBool>,
    quality: Arc<AdaptiveVideoQuality>,
    sfu_subscribed_mask: Arc<AtomicU8>,
    codec_tx: tokio::sync::watch::Sender<VideoCodec>,
    sim_tx: tokio::sync::watch::Sender<Vec<String>>,
    simulcast_rids: Vec<&'static str>,
    e2ee: Option<conflux_media::SharedFrameCryptor>,
}

/// Applies a JVB Colibri `SenderVideoConstraints` `idealHeight` cap to both
/// `AdaptiveVideoQuality` (dynamic single-layer height + bitrate) and the simulcast layer mask.
pub(crate) fn apply_jitsi_sender_video_constraints(
    ideal_height: u32,
    quality: &AdaptiveVideoQuality,
    sfu_mask: &AtomicU8,
) {
    let (mask, cap_bps) = if ideal_height == 0 {
        (SIMULCAST_MASK_Q, 150_000)
    } else if ideal_height <= 240 {
        (SIMULCAST_MASK_Q, 220_000)
    } else if ideal_height <= 480 {
        (SIMULCAST_MASK_Q | SIMULCAST_MASK_H, 600_000)
    } else {
        (SIMULCAST_MASK_Q | SIMULCAST_MASK_H | SIMULCAST_MASK_F, 0)
    };
    sfu_mask.store(mask, Ordering::Relaxed);
    quality.set_external_cap_bps(cap_bps);
    let max_h = if ideal_height == 0 {
        180
    } else if ideal_height >= 1080 {
        0
    } else {
        ideal_height
    };
    quality.set_external_max_height(max_h);
    info!(
        ideal_height,
        mask,
        cap_kbps = cap_bps / 1000,
        max_height = max_h,
        "Applied Jitsi Colibri SenderVideoConstraints"
    );
}

async fn accept_jingle_offer(
    ctx: &JingleMediaCtx,
    offer: &JingleStanza,
    local_screen: Option<bool>,
) -> CoreResult<()> {
    let offer_sdp = jingle_to_unified_plan_sdp_full(offer, &[], &ctx.simulcast_rids, local_screen);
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
        simulcast_rids = ?ctx.simulcast_rids,
        ?content_summary,
        "Translating Jitsi Jingle offer to Unified Plan SDP (TWCC BWE + Simulcast)"
    );
    // Resolve STUN servers from Jitsi `/config.js` so NATted users gather `typ srflx` candidates
    let mut stun_addrs: Vec<SocketAddr> = Vec::new();
    for raw in ctx.client.stun_urls().await {
        let host_port = raw
            .trim_start_matches("stuns:")
            .trim_start_matches("stun:")
            .trim_start_matches("//");
        let target = if host_port.contains(':') {
            host_port.to_string()
        } else {
            format!("{host_port}:3478")
        };
        if let Ok(Ok(addrs)) = tokio::time::timeout(
            std::time::Duration::from_millis(800),
            tokio::net::lookup_host(&target),
        )
        .await
        {
            for a in addrs {
                if a.is_ipv4() && !stun_addrs.contains(&a) {
                    stun_addrs.push(a);
                }
            }
        }
    }
    let (peer, answer_sdp) = WebRtcPeer::accept_offer_with_ice_and_e2ee(
        &offer_sdp,
        ctx.bind_addr,
        true,
        Some(Arc::clone(&ctx.quality)),
        Some(Arc::clone(&ctx.sfu_subscribed_mask)),
        &stun_addrs,
        &[],
        ctx.e2ee.clone(),
    )
    .await
    .map_err(|e| CoreError::Media(format!("Jitsi str0m accept_offer failed: {e}")))?;

    let our_jid = ctx.client.local_jid().await;
    let accept_id = format!("accept-{}", uuid::Uuid::new_v4().simple());
    let accept_xml = sdp_answer_to_jingle_accept(&answer_sdp, &accept_id, offer, &our_jid);
    ctx.client
        .send_jingle_xml(accept_xml)
        .await
        .map_err(|e| CoreError::Protocol(e.to_string()))?;

    // If JVB advertised a Colibri WebSocket URL, connect and wire dynamic Receiver/Sender constraints
    let has_colibri_ws = if let Some(ws_url) = offer
        .contents
        .iter()
        .find_map(|c| c.colibri_ws_url.as_ref())
        .cloned()
    {
        let (ws_tx, h) = ctx.client.spawn_colibri_ws(ws_url);
        *ctx.colibri_tx.lock().await = Some(ws_tx);
        *ctx.colibri_task.lock().await = Some(AbortOnDrop(h));
        true
    } else {
        false
    };

    let mut handle = peer.start();
    let peer_kf = handle.keyframe_flag();
    let peer_screen_kf = handle.screen_keyframe_flag();
    let mut peer_codec_rx = handle.subscribe_video_codec();
    let mut peer_sim_rx = handle.subscribe_simulcast_rids();
    let _ = ctx.codec_tx.send(*peer_codec_rx.borrow());
    let _ = ctx.sim_tx.send(peer_sim_rx.borrow().clone());
    let _ = ctx.sink_tx.send(Some(handle.outbound_tx.clone()));
    let mut rx = std::mem::replace(&mut handle.inbound_rx, mpsc::channel(1).1);
    let mut data_rx = std::mem::replace(&mut handle.inbound_data_rx, mpsc::channel(1).1);

    // Send initial ReceiverVideoConstraints over Colibri SCTP DataChannel when Colibri WS is absent
    if !has_colibri_ws {
        let constraints_json = build_colibri_receiver_constraints(&[], 720, 12)
            .to_string()
            .into_bytes();
        let _ = handle.send_data("colibri", false, constraints_json).await;
    }

    let fwd_tx = ctx.inbound_tx.clone();
    let mid_map = Arc::clone(&ctx.mid_to_owner);
    let client_lbl = ctx.client.clone();
    let bridge_kf = Arc::clone(&ctx.bridge_keyframe_flag);
    let bridge_screen_kf = Arc::clone(&ctx.bridge_screen_keyframe_flag);
    let quality_dc = Arc::clone(&ctx.quality);
    let mask_dc = Arc::clone(&ctx.sfu_subscribed_mask);
    let codec_tx_bg = ctx.codec_tx.clone();
    let sim_tx_bg = ctx.sim_tx.clone();
    let fwd_task = tokio::spawn(async move {
        let mut kf_iv = tokio::time::interval(std::time::Duration::from_millis(50));
        loop {
            tokio::select! {
                _ = kf_iv.tick() => {
                    if peer_kf.swap(false, Ordering::Relaxed) {
                        bridge_kf.store(true, Ordering::Relaxed);
                    }
                    if peer_screen_kf.swap(false, Ordering::Relaxed) {
                        bridge_screen_kf.store(true, Ordering::Relaxed);
                    }
                }
                Ok(()) = peer_codec_rx.changed() => {
                    let _ = codec_tx_bg.send(*peer_codec_rx.borrow_and_update());
                }
                Ok(()) = peer_sim_rx.changed() => {
                    let _ = sim_tx_bg.send(peer_sim_rx.borrow_and_update().clone());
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
                    let Some(dc) = maybe_dc else {
                        break;
                    };
                    if let Ok(txt) = std::str::from_utf8(&dc.data)
                        && let Some(ideal_h) = parse_colibri_sender_constraints(txt)
                    {
                        apply_jitsi_sender_video_constraints(ideal_h, &quality_dc, &mask_dc);
                    }
                }
            }
        }
    });

    // Replacing old `JitsiActivePeer` aborts its `fwd_task` and stops its `WebRtcHandle` via `Drop`.
    *ctx.active_peer.lock().await = Some(JitsiActivePeer { handle, fwd_task });
    info!(sid = %offer.sid, "Accepted Jitsi Jingle session-initiate with TWCC BWE + Simulcast");
    Ok(())
}

async fn apply_jingle_source_add(
    src_add: &JingleStanza,
    base_offer: &Arc<Mutex<Option<JingleStanza>>>,
    remote_tracks: &Arc<Mutex<Vec<UnifiedPlanRemoteTrack>>>,
    mid_to_owner: &Arc<Mutex<HashMap<String, String>>>,
    active_peer: &Arc<Mutex<Option<JitsiActivePeer>>>,
    simulcast_rids: &[&str],
    local_screen: Option<bool>,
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
        // Group SSRCs belonging to the same stream (`(owner_nick, msid_stream)` so a single
        // participant's camera AND simultaneous screenshare produce distinct Unified Plan mids!).
        let mut by_key: Vec<((String, String), Vec<JingleSsrc>)> = Vec::new();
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
            let stream_key = s
                .msid
                .as_deref()
                .and_then(|m| {
                    m.split_whitespace()
                        .nth(1)
                        .or_else(|| m.split_whitespace().next())
                })
                .unwrap_or("")
                .to_string();
            let key = (owner_nick, stream_key);
            if let Some((_, list)) = by_key.iter_mut().find(|(k, _)| k == &key) {
                list.push(s.clone());
            } else {
                by_key.push((key, vec![s.clone()]));
            }
        }

        for ((owner_nick, _stream_key), ssrcs) in by_key {
            let primary_ssrc = ssrcs.first().map(|s| s.ssrc.as_str()).unwrap_or("0");
            let sanitized: String = owner_nick
                .chars()
                .filter(|c| c.is_ascii_alphanumeric() || *c == '-' || *c == '_')
                .take(12)
                .collect();
            let mid = format!("r-{}-{sanitized}-{primary_ssrc}", &content.media[..1]);
            if tracks.iter().any(|t| t.mid == mid && t.active) {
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
            // Reuse an inactive m-section slot of the same media type if available so SDP size
            // stays bounded across long meetings with high participant/camera churn!
            if let Some(reusable) = tracks
                .iter_mut()
                .find(|t| !t.active && t.media == content.media)
            {
                owner_map.insert(reusable.mid.clone(), owner_nick);
                reusable.ssrcs = ssrcs;
                reusable.ssrc_groups = groups;
                reusable.active = true;
            } else {
                owner_map.insert(mid.clone(), owner_nick);
                tracks.push(UnifiedPlanRemoteTrack {
                    mid,
                    media: content.media.clone(),
                    ssrcs,
                    ssrc_groups: groups,
                    active: true,
                });
            }
            changed = true;
        }
    }

    if !changed {
        return;
    }
    let reoffer_sdp = jingle_to_unified_plan_sdp_full(&base, &tracks, simulcast_rids, local_screen);
    let track_count = tracks.iter().filter(|t| t.active).count();
    drop(owner_map);
    drop(tracks);

    if let Some(peer) = active_peer.lock().await.as_ref() {
        match peer.handle.accept_reoffer(reoffer_sdp).await {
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

#[allow(clippy::too_many_arguments)]
async fn apply_jingle_source_remove(
    src_rem: &JingleStanza,
    base_offer: &Arc<Mutex<Option<JingleStanza>>>,
    remote_tracks: &Arc<Mutex<Vec<UnifiedPlanRemoteTrack>>>,
    mid_to_owner: &Arc<Mutex<HashMap<String, String>>>,
    inbound_tx: &broadcast::Sender<WebRtcInboundSample>,
    active_peer: &Arc<Mutex<Option<JitsiActivePeer>>>,
    simulcast_rids: &[&str],
    local_screen: Option<bool>,
) {
    let removed_ssrcs: std::collections::HashSet<&str> = src_rem
        .contents
        .iter()
        .flat_map(|c| c.ssrcs.iter().map(|s| s.ssrc.as_str()))
        .collect();
    if removed_ssrcs.is_empty() {
        return;
    }
    let Some(base) = base_offer.lock().await.clone() else {
        return;
    };
    let mut tracks = remote_tracks.lock().await;
    let mut owner_map = mid_to_owner.lock().await;
    let mut deactivated: Vec<(String, String)> = Vec::new();
    for t in tracks.iter_mut() {
        if t.active
            && t.ssrcs
                .iter()
                .any(|s| removed_ssrcs.contains(s.ssrc.as_str()))
        {
            t.active = false;
            t.ssrcs.clear();
            t.ssrc_groups.clear();
            owner_map.remove(&t.mid);
            deactivated.push((t.mid.clone(), t.media.clone()));
        }
    }
    if deactivated.is_empty() {
        return;
    }
    let reoffer_sdp = jingle_to_unified_plan_sdp_full(&base, &tracks, simulcast_rids, local_screen);
    drop(owner_map);
    drop(tracks);

    for (mid, media) in &deactivated {
        if media == "video" {
            let _ = inbound_tx.send(WebRtcInboundSample::video_ended(mid.clone()));
        } else if media == "audio" {
            let _ = inbound_tx.send(WebRtcInboundSample::audio_ended(mid.clone()));
        }
    }
    if let Some(peer) = active_peer.lock().await.as_ref()
        && let Err(e) = peer.handle.accept_reoffer(reoffer_sdp).await
    {
        warn!(error = %e, "Failed to apply Jitsi Jingle source-remove inactive re-offer");
    }
}

#[allow(clippy::too_many_arguments)]
async fn deactivate_tracks_for_participant(
    nick: &str,
    base_offer: &Arc<Mutex<Option<JingleStanza>>>,
    remote_tracks: &Arc<Mutex<Vec<UnifiedPlanRemoteTrack>>>,
    mid_to_owner: &Arc<Mutex<HashMap<String, String>>>,
    inbound_tx: &broadcast::Sender<WebRtcInboundSample>,
    active_peer: &Arc<Mutex<Option<JitsiActivePeer>>>,
    simulcast_rids: &[&str],
    local_screen: Option<bool>,
) {
    let mut owner_map = mid_to_owner.lock().await;
    let gone_mids: std::collections::HashSet<String> = owner_map
        .iter()
        .filter(|(_, owner)| owner.as_str() == nick)
        .map(|(m, _)| m.clone())
        .collect();
    if gone_mids.is_empty() {
        return;
    }
    for m in &gone_mids {
        owner_map.remove(m);
    }
    let mut tracks = remote_tracks.lock().await;
    let mut ended_video_mids = Vec::new();
    let mut ended_audio_mids = Vec::new();
    for t in tracks.iter_mut() {
        if t.active && gone_mids.contains(&t.mid) {
            t.active = false;
            t.ssrcs.clear();
            t.ssrc_groups.clear();
            if t.media == "video" {
                ended_video_mids.push(t.mid.clone());
            } else if t.media == "audio" {
                ended_audio_mids.push(t.mid.clone());
            }
        }
    }
    let reoffer_sdp =
        base_offer.lock().await.as_ref().map(|base| {
            jingle_to_unified_plan_sdp_full(base, &tracks, simulcast_rids, local_screen)
        });
    drop(tracks);
    drop(owner_map);

    for mid in ended_video_mids {
        let _ = inbound_tx.send(WebRtcInboundSample::video_ended(mid));
    }
    for mid in ended_audio_mids {
        let _ = inbound_tx.send(WebRtcInboundSample::audio_ended(mid));
    }
    if let Some(sdp) = reoffer_sdp
        && let Some(peer) = active_peer.lock().await.as_ref()
    {
        let _ = peer.handle.accept_reoffer(sdp).await;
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
        if self.is_moderator.load(Ordering::Relaxed) {
            Some(Arc::new(JitsiModeratorAdapter {
                client: self.client.clone(),
            }))
        } else {
            None
        }
    }

    fn polls(&self) -> Option<Arc<dyn PollController>> {
        Some(Arc::new(JitsiPollAdapter {
            client: self.client.clone(),
        }))
    }

    fn breakouts(&self) -> Option<Arc<dyn BreakoutController>> {
        Some(Arc::new(JitsiBreakoutAdapter {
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
        // Dropping `JitsiActivePeer` aborts its `fwd_task` and stops its `WebRtcHandle`.
        let _ = self.active_peer.lock().await.take();
        self.client
            .leave()
            .await
            .map_err(|e| CoreError::Protocol(e.to_string()))
    }

    async fn start_webrtc_media(&self) -> CoreResult<Option<ConferenceMediaBridge>> {
        self.abort_media_tasks();
        let _ = self.active_peer.lock().await.take();
        let bind_addr = SocketAddr::new(IpAddr::V4(Ipv4Addr::UNSPECIFIED), 0);
        let (inbound_tx, inbound_rx) = broadcast::channel::<WebRtcInboundSample>(256);
        let (_speakers_tx, speakers_rx) = broadcast::channel::<Vec<(String, f32)>>(16);
        let (cmd_tx, mut cmd_rx) = mpsc::channel::<WebRtcMediaCommand>(32);
        let (codec_tx, codec_rx) = tokio::sync::watch::channel(VideoCodec::Vp8);
        let (sim_tx, sim_rx) = tokio::sync::watch::channel(Vec::<String>::new());
        let (close_tx, mut close_rx) = tokio::sync::oneshot::channel::<()>();
        let pump = ResilientOutboundPump::spawn(None);
        let outbound_tx = pump.bridge_tx();
        let sink_tx_j = pump.sink_handle();
        let sink_tx_ctrl = pump.sink_handle();

        let mut jrx = self.client.subscribe();
        let base_offer: Arc<Mutex<Option<JingleStanza>>> = Arc::new(Mutex::new(None));
        let base_offer_ctrl = Arc::clone(&base_offer);
        let remote_tracks: Arc<Mutex<Vec<UnifiedPlanRemoteTrack>>> =
            Arc::new(Mutex::new(Vec::new()));
        let remote_tracks_ctrl = Arc::clone(&remote_tracks);
        // Tracks secondary local outbound screen share slot (`None` = not yet created,
        // `Some((active, ssrcs, groups))` = created & bound to `JITSI_LOCAL_SCREEN_MID`).
        type LocalScreenSlot = Option<(bool, Vec<JingleSsrc>, Vec<JingleSsrcGroup>)>;
        let local_screen_slot: Arc<Mutex<LocalScreenSlot>> = Arc::new(Mutex::new(None));
        let local_screen_ctrl = Arc::clone(&local_screen_slot);
        let mid_to_owner: Arc<Mutex<HashMap<String, String>>> =
            Arc::new(Mutex::new(HashMap::new()));
        let mid_to_owner_ctrl = Arc::clone(&mid_to_owner);
        let colibri_tx: Arc<Mutex<Option<mpsc::Sender<String>>>> = Arc::new(Mutex::new(None));
        let colibri_tx_ctrl = Arc::clone(&colibri_tx);
        let colibri_task: Arc<Mutex<Option<AbortOnDrop>>> = Arc::new(Mutex::new(None));
        let colibri_task_ctrl = Arc::clone(&colibri_task);
        let keyframe_requested = Arc::new(AtomicBool::new(false));
        let screen_keyframe_requested = Arc::new(AtomicBool::new(false));
        let quality = Arc::new(AdaptiveVideoQuality::new(
            AdaptiveBitrateConfig::webrtc_camera(),
        ));
        let sfu_subscribed_simulcast_mask = Arc::new(AtomicU8::new(SIMULCAST_MASK_ALL));
        // Enable resolution-adaptive Jitsi 2/3-layer simulcast (`q`/`f` for SD, `q`/`h`/`f` for HD)
        let (_, preset_h) = conflux_media::camera_resolution_preset().dimensions();
        let simulcast_rids: Vec<&'static str> = if preset_h >= 720 {
            vec!["q", "h", "f"]
        } else {
            vec!["q", "f"]
        };
        let simulcast_rids_ctrl = simulcast_rids.clone();
        let e2ee = conflux_media::global_frame_cryptor(conflux_media::JITSI_E2EE_SALT);
        let media_ctx = JingleMediaCtx {
            client: self.client.clone(),
            bind_addr,
            inbound_tx: inbound_tx.clone(),
            sink_tx: sink_tx_j,
            active_peer: Arc::clone(&self.active_peer),
            mid_to_owner: Arc::clone(&mid_to_owner),
            colibri_tx: Arc::clone(&colibri_tx),
            colibri_task: Arc::clone(&colibri_task),
            bridge_keyframe_flag: Arc::clone(&keyframe_requested),
            bridge_screen_keyframe_flag: Arc::clone(&screen_keyframe_requested),
            quality: Arc::clone(&quality),
            sfu_subscribed_mask: Arc::clone(&sfu_subscribed_simulcast_mask),
            codec_tx,
            sim_tx,
            simulcast_rids,
            e2ee: e2ee.clone(),
        };

        // Pre-allocate `JITSI_LOCAL_SCREEN_MID` as `a=inactive` from the very first offer so its
        // RFC 8829 m-line index stays fixed even after remote `source-add` tracks are appended.
        if let Some(existing_offer) = self.client.last_jingle_offer().await {
            *base_offer.lock().await = Some(existing_offer.clone());
            if let Err(e) = accept_jingle_offer(&media_ctx, &existing_offer, Some(false)).await {
                warn!(error = %e, "Initial Jitsi Jingle session-initiate accept failed");
            } else {
                for sa in self.client.pending_source_adds().await {
                    apply_jingle_source_add(
                        &sa,
                        &base_offer,
                        &remote_tracks,
                        &mid_to_owner,
                        &media_ctx.active_peer,
                        &media_ctx.simulcast_rids,
                        Some(false),
                    )
                    .await;
                }
            }
        }

        let jingle_task = tokio::spawn(async move {
            let _pump_keep = pump;
            loop {
                let ev = tokio::select! {
                    _ = &mut close_rx => break,
                    res = jrx.recv() => match res {
                        Ok(ev) => ev,
                        Err(broadcast::error::RecvError::Lagged(_)) => continue,
                        Err(broadcast::error::RecvError::Closed) => break,
                    },
                };
                match ev {
                    JitsiEvent::JingleOffer(offer) => {
                        *base_offer.lock().await = Some(offer.clone());
                        {
                            let mut tracks = remote_tracks.lock().await;
                            for t in tracks.drain(..) {
                                if t.active {
                                    if t.media == "video" {
                                        let _ = media_ctx
                                            .inbound_tx
                                            .send(WebRtcInboundSample::video_ended(t.mid));
                                    } else if t.media == "audio" {
                                        let _ = media_ctx
                                            .inbound_tx
                                            .send(WebRtcInboundSample::audio_ended(t.mid));
                                    }
                                }
                            }
                        }
                        *local_screen_slot.lock().await = None;
                        media_ctx.mid_to_owner.lock().await.clear();
                        if let Err(e) = accept_jingle_offer(&media_ctx, &offer, Some(false)).await {
                            warn!(error = %e, "Jitsi Jingle session-initiate accept failed");
                        }
                    }
                    JitsiEvent::JingleSourceAdd(src_add) => {
                        let ls = Some(
                            local_screen_slot
                                .lock()
                                .await
                                .as_ref()
                                .is_some_and(|(a, _, _)| *a),
                        );
                        apply_jingle_source_add(
                            &src_add,
                            &base_offer,
                            &remote_tracks,
                            &media_ctx.mid_to_owner,
                            &media_ctx.active_peer,
                            &media_ctx.simulcast_rids,
                            ls,
                        )
                        .await;
                    }
                    JitsiEvent::JingleSourceRemove(src_rem) => {
                        let ls = Some(
                            local_screen_slot
                                .lock()
                                .await
                                .as_ref()
                                .is_some_and(|(a, _, _)| *a),
                        );
                        apply_jingle_source_remove(
                            &src_rem,
                            &base_offer,
                            &remote_tracks,
                            &media_ctx.mid_to_owner,
                            &media_ctx.inbound_tx,
                            &media_ctx.active_peer,
                            &media_ctx.simulcast_rids,
                            ls,
                        )
                        .await;
                    }
                    JitsiEvent::ParticipantLeft { nick } => {
                        let ls = Some(
                            local_screen_slot
                                .lock()
                                .await
                                .as_ref()
                                .is_some_and(|(a, _, _)| *a),
                        );
                        deactivate_tracks_for_participant(
                            &nick,
                            &base_offer,
                            &remote_tracks,
                            &media_ctx.mid_to_owner,
                            &media_ctx.inbound_tx,
                            &media_ctx.active_peer,
                            &media_ctx.simulcast_rids,
                            ls,
                        )
                        .await;
                    }
                    JitsiEvent::SenderVideoConstraints { ideal_height } => {
                        apply_jitsi_sender_video_constraints(
                            ideal_height,
                            &media_ctx.quality,
                            &media_ctx.sfu_subscribed_mask,
                        );
                    }
                    JitsiEvent::JingleTerminated { .. } => {
                        let _ = media_ctx.sink_tx.send(None);
                        *media_ctx.colibri_tx.lock().await = None;
                        let _ = media_ctx.colibri_task.lock().await.take();
                        let _ = media_ctx.active_peer.lock().await.take();
                        {
                            let mut tracks = remote_tracks.lock().await;
                            for t in tracks.drain(..) {
                                if t.active {
                                    if t.media == "video" {
                                        let _ = media_ctx
                                            .inbound_tx
                                            .send(WebRtcInboundSample::video_ended(t.mid));
                                    } else if t.media == "audio" {
                                        let _ = media_ctx
                                            .inbound_tx
                                            .send(WebRtcInboundSample::audio_ended(t.mid));
                                    }
                                }
                            }
                        }
                        media_ctx.mid_to_owner.lock().await.clear();
                    }
                    _ => {}
                }
            }
            *media_ctx.colibri_tx.lock().await = None;
            let _ = media_ctx.colibri_task.lock().await.take();
        });

        let client_ctrl = self.client.clone();
        let active_peer_ctrl = Arc::clone(&self.active_peer);
        let ctrl_task = tokio::spawn(async move {
            let mut close_tx = Some(close_tx);
            let mut viewports_by_mid: HashMap<String, (u32, bool, u8)> = HashMap::new();
            let mut cam_active = false;
            let mut screen_active = false;
            while let Some(cmd) = cmd_rx.recv().await {
                match cmd {
                    WebRtcMediaCommand::SetMicMuted(muted) => {
                        let _ = client_ctrl.set_audio_muted(muted).await;
                    }
                    WebRtcMediaCommand::SetCameraActive { active, .. } => {
                        cam_active = active;
                        let _ = client_ctrl
                            .set_video_muted(!(cam_active || screen_active))
                            .await;
                    }
                    WebRtcMediaCommand::SetScreenShareActive { active, .. } => {
                        screen_active = active;
                        let _ = client_ctrl
                            .set_video_muted(!(cam_active || screen_active))
                            .await;
                        let base_opt = base_offer_ctrl.lock().await.clone();
                        if let Some(base) = base_opt {
                            if active {
                                let tracks_snap = remote_tracks_ctrl.lock().await.clone();
                                let reoffer_sdp = jingle_to_unified_plan_sdp_full(
                                    &base,
                                    &tracks_snap,
                                    &simulcast_rids_ctrl,
                                    Some(true),
                                );
                                let ans_res =
                                    if let Some(peer) = active_peer_ctrl.lock().await.as_ref() {
                                        peer.handle.accept_reoffer(reoffer_sdp).await
                                    } else {
                                        Err(conflux_media::MediaError::Pipeline(
                                            "No active Jitsi WebRTC peer".into(),
                                        ))
                                    };
                                match ans_res {
                                    Ok(ans_sdp) => {
                                        let (ssrcs, groups) = extract_sdp_section_ssrcs(
                                            &ans_sdp,
                                            JITSI_LOCAL_SCREEN_MID,
                                        );
                                        if !ssrcs.is_empty() {
                                            let our_jid = client_ctrl.local_jid().await;
                                            let ep_id = base
                                                .to
                                                .rsplit('/')
                                                .next()
                                                .filter(|s| !s.is_empty())
                                                .unwrap_or("local");
                                            let source_name = format!("{ep_id}-v1");
                                            let iq_id = format!(
                                                "src-add-{}",
                                                uuid::Uuid::new_v4().simple()
                                            );
                                            let msid = format!("conflux-screen-{ep_id} screen0");
                                            let xml = build_jingle_source_stanza(
                                                "source-add",
                                                &iq_id,
                                                &base,
                                                &our_jid,
                                                &ssrcs,
                                                &groups,
                                                Some(&msid),
                                                Some(&source_name),
                                                Some("desktop"),
                                            );
                                            *local_screen_ctrl.lock().await =
                                                Some((true, ssrcs.clone(), groups));
                                            if let Err(e) = client_ctrl.send_jingle_xml(xml).await {
                                                warn!(
                                                    error = %e,
                                                    "Failed to send Jitsi screen share source-add IQ"
                                                );
                                            } else {
                                                info!(
                                                    ssrc_count = ssrcs.len(),
                                                    "Advertised simultaneous Jitsi screen share track via Jingle source-add"
                                                );
                                            }
                                        }
                                    }
                                    Err(e) => {
                                        warn!(
                                            error = %e,
                                            "Failed to negotiate secondary Jitsi screen share m-section"
                                        );
                                    }
                                }
                            } else {
                                let prev = {
                                    let mut guard = local_screen_ctrl.lock().await;
                                    match guard.take() {
                                        Some((true, ssrcs, groups)) => {
                                            *guard = Some((false, Vec::new(), Vec::new()));
                                            Some((ssrcs, groups))
                                        }
                                        other => {
                                            *guard = other;
                                            None
                                        }
                                    }
                                };
                                if let Some((ssrcs, groups)) = prev {
                                    let our_jid = client_ctrl.local_jid().await;
                                    let ep_id = base
                                        .to
                                        .rsplit('/')
                                        .next()
                                        .filter(|s| !s.is_empty())
                                        .unwrap_or("local");
                                    let source_name = format!("{ep_id}-v1");
                                    let iq_id =
                                        format!("src-rem-{}", uuid::Uuid::new_v4().simple());
                                    let msid = format!("conflux-screen-{ep_id} screen0");
                                    let xml = build_jingle_source_stanza(
                                        "source-remove",
                                        &iq_id,
                                        &base,
                                        &our_jid,
                                        &ssrcs,
                                        &groups,
                                        Some(&msid),
                                        Some(&source_name),
                                        Some("desktop"),
                                    );
                                    let _ = client_ctrl.send_jingle_xml(xml).await;
                                    let tracks_snap = remote_tracks_ctrl.lock().await.clone();
                                    let reoffer_sdp = jingle_to_unified_plan_sdp_full(
                                        &base,
                                        &tracks_snap,
                                        &simulcast_rids_ctrl,
                                        Some(false),
                                    );
                                    if let Some(peer) = active_peer_ctrl.lock().await.as_ref() {
                                        let _ = peer.handle.accept_reoffer(reoffer_sdp).await;
                                    }
                                    info!(
                                        "Stopped Jitsi screen share via Jingle source-remove (webcam kept active)"
                                    );
                                }
                            }
                        }
                    }
                    WebRtcMediaCommand::SetRemoteVideoViewport {
                        mid,
                        height,
                        visible,
                        priority,
                        ..
                    } => {
                        let owner_map = mid_to_owner_ctrl.lock().await;
                        // Prune viewports for departed mids so the map stays bounded
                        if !owner_map.is_empty() {
                            viewports_by_mid.retain(|m, _| owner_map.contains_key(m));
                        }
                        if owner_map.is_empty() || owner_map.contains_key(&mid) {
                            viewports_by_mid
                                .insert(mid, (height, visible, priority.min(255) as u8));
                        }
                        let entries: Vec<(String, u32, bool, u8)> = viewports_by_mid
                            .iter()
                            .map(|(m, &(h, vis, prio))| {
                                let nick = owner_map.get(m).cloned().unwrap_or_else(|| m.clone());
                                (nick, h, vis, prio)
                            })
                            .collect();
                        drop(owner_map);
                        let msg_str =
                            build_colibri_receiver_constraints(&entries, 720, 12).to_string();
                        let sent_over_ws =
                            if let Some(ws_tx) = colibri_tx_ctrl.lock().await.as_ref() {
                                let _ = ws_tx.try_send(msg_str.clone());
                                true
                            } else {
                                false
                            };
                        if !sent_over_ws && let Some(peer) = active_peer_ctrl.lock().await.as_ref()
                        {
                            let _ = peer
                                .handle
                                .send_data("colibri", false, msg_str.into_bytes())
                                .await;
                        }
                    }
                    WebRtcMediaCommand::Close => {
                        let _ = sink_tx_ctrl.send(None);
                        *colibri_tx_ctrl.lock().await = None;
                        let _ = colibri_task_ctrl.lock().await.take();
                        let _ = active_peer_ctrl.lock().await.take();
                        if let Some(tx) = close_tx.take() {
                            let _ = tx.send(());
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
            screen_keyframe_requested,
            quality,
            negotiated_video_codec: codec_rx,
            negotiated_simulcast_rids: sim_rx,
            sfu_subscribed_simulcast_mask,
            screen_audio_mode: ScreenAudioMode::MixIntoMainAudio,
            e2ee,
        }))
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn jitsi_sender_video_constraints_drive_simulcast_mask_cap_and_height() {
        let quality = AdaptiveVideoQuality::new(AdaptiveBitrateConfig::webrtc_camera());
        let mask = AtomicU8::new(SIMULCAST_MASK_ALL);

        apply_jitsi_sender_video_constraints(180, &quality, &mask);
        assert_eq!(mask.load(Ordering::Relaxed), SIMULCAST_MASK_Q);
        assert_eq!(quality.external_max_height(), 180);

        apply_jitsi_sender_video_constraints(360, &quality, &mask);
        assert_eq!(
            mask.load(Ordering::Relaxed),
            SIMULCAST_MASK_Q | SIMULCAST_MASK_H
        );
        assert_eq!(quality.external_max_height(), 360);

        apply_jitsi_sender_video_constraints(720, &quality, &mask);
        assert_eq!(mask.load(Ordering::Relaxed), SIMULCAST_MASK_ALL);
        assert_eq!(quality.external_max_height(), 720);

        apply_jitsi_sender_video_constraints(1080, &quality, &mask);
        assert_eq!(mask.load(Ordering::Relaxed), SIMULCAST_MASK_ALL);
        assert_eq!(quality.external_max_height(), 0);

        apply_jitsi_sender_video_constraints(0, &quality, &mask);
        assert_eq!(mask.load(Ordering::Relaxed), SIMULCAST_MASK_Q);
        assert_eq!(quality.external_max_height(), 180);
    }

    #[tokio::test]
    async fn jitsi_source_add_remove_churn_reuses_slots_and_prevents_leaks() {
        let base = conflux_jitsi::parse_jingle_iq(
            r#"<iq id="i1" from="r@muc.meet.jitsi/focus" to="me@meet.jitsi/1" type="set" xmlns="jabber:client">
              <jingle action="session-initiate" initiator="r@muc.meet.jitsi/focus" sid="s1" xmlns="urn:xmpp:jingle:1">
                <group semantics="BUNDLE" xmlns="urn:xmpp:jingle:apps:grouping:0"><content name="video"/></group>
                <content creator="initiator" name="video" senders="both">
                  <description media="video" xmlns="urn:xmpp:jingle:apps:rtp:1">
                    <payload-type id="100" name="VP8" clockrate="90000"/>
                    <rtcp-mux/>
                  </description>
                  <transport ufrag="u" pwd="p123456789012345678901" xmlns="urn:xmpp:jingle:transports:ice-udp:1">
                    <fingerprint hash="sha-256" setup="actpass" xmlns="urn:xmpp:jingle:apps:dtls:0">AA:BB</fingerprint>
                  </transport>
                </content>
              </jingle>
            </iq>"#,
        )
        .unwrap();
        let base_offer = Arc::new(Mutex::new(Some(base)));
        let remote_tracks: Arc<Mutex<Vec<UnifiedPlanRemoteTrack>>> =
            Arc::new(Mutex::new(Vec::new()));
        let mid_to_owner: Arc<Mutex<HashMap<String, String>>> =
            Arc::new(Mutex::new(HashMap::new()));
        let active_peer: Arc<Mutex<Option<JitsiActivePeer>>> = Arc::new(Mutex::new(None));
        let (inbound_tx, mut inbound_rx) = broadcast::channel(128);

        // Simulate 50 sequential join -> remove cycles; inactive slots must be reused (bounded SDP)
        // and `mid_to_owner` must drain to 0 with 50 `video_ended` tombstones emitted.
        for i in 0..50u32 {
            let ssrc = 10_000 + i;
            let add_xml = format!(
                r#"<iq id="a{i}" from="r@muc.meet.jitsi/focus" to="me@meet.jitsi/1" type="set" xmlns="jabber:client">
                  <jingle action="source-add" initiator="r@muc.meet.jitsi/focus" sid="s1" xmlns="urn:xmpp:jingle:1">
                    <content creator="initiator" name="video" senders="both">
                      <description media="video" xmlns="urn:xmpp:jingle:apps:rtp:1">
                        <source ssrc="{ssrc}" xmlns="urn:xmpp:jingle:apps:rtp:ssma:0">
                          <parameter name="cname" value="c{i}"/>
                          <parameter name="msid" value="s{i} t{i}"/>
                          <ssrc-info owner="r@muc.meet.jitsi/peer{i}" xmlns="http://jitsi.org/jitmeet"/>
                        </source>
                      </description>
                    </content>
                  </jingle>
                </iq>"#
            );
            let add = conflux_jitsi::parse_jingle_iq(&add_xml).unwrap();
            apply_jingle_source_add(
                &add,
                &base_offer,
                &remote_tracks,
                &mid_to_owner,
                &active_peer,
                &["q", "h", "f"],
                None,
            )
            .await;

            let rem_xml = add_xml.replace("action=\"source-add\"", "action=\"source-remove\"");
            let rem = conflux_jitsi::parse_jingle_iq(&rem_xml).unwrap();
            apply_jingle_source_remove(
                &rem,
                &base_offer,
                &remote_tracks,
                &mid_to_owner,
                &inbound_tx,
                &active_peer,
                &["q", "h", "f"],
                None,
            )
            .await;
        }

        assert_eq!(mid_to_owner.lock().await.len(), 0);
        let tracks = remote_tracks.lock().await;
        assert_eq!(
            tracks.len(),
            1,
            "50 churn cycles must reuse 1 m-section slot"
        );
        assert!(!tracks[0].active);
        drop(tracks);

        let mut ended_count = 0usize;
        while let Ok(sample) = inbound_rx.try_recv() {
            if sample.ended {
                ended_count += 1;
            }
        }
        assert_eq!(ended_count, 50);

        // Also verify same participant's camera + simultaneous screenshare get 2 distinct active tracks!
        let dual_xml = r#"<iq id="dual" from="r@muc.meet.jitsi/focus" to="me@meet.jitsi/1" type="set" xmlns="jabber:client">
          <jingle action="source-add" initiator="r@muc.meet.jitsi/focus" sid="s1" xmlns="urn:xmpp:jingle:1">
            <content creator="initiator" name="video" senders="both">
              <description media="video" xmlns="urn:xmpp:jingle:apps:rtp:1">
                <source ssrc="5001" xmlns="urn:xmpp:jingle:apps:rtp:ssma:0">
                  <parameter name="msid" value="alice cam0"/>
                  <ssrc-info owner="r@muc.meet.jitsi/alice" xmlns="http://jitsi.org/jitmeet"/>
                </source>
                <source ssrc="5002" xmlns="urn:xmpp:jingle:apps:rtp:ssma:0">
                  <parameter name="msid" value="alice screen0"/>
                  <ssrc-info owner="r@muc.meet.jitsi/alice" xmlns="http://jitsi.org/jitmeet"/>
                </source>
              </description>
            </content>
          </jingle>
        </iq>"#;
        let dual = conflux_jitsi::parse_jingle_iq(dual_xml).unwrap();
        apply_jingle_source_add(
            &dual,
            &base_offer,
            &remote_tracks,
            &mid_to_owner,
            &active_peer,
            &["q", "h", "f"],
            None,
        )
        .await;
        assert_eq!(
            remote_tracks
                .lock()
                .await
                .iter()
                .filter(|t| t.active)
                .count(),
            2,
            "Simultaneous camera + screenshare from the same Jitsi participant must both be active"
        );
    }

    #[test]
    fn jitsi_live_poll_is_not_marked_published() {
        let live = JitsiPoll {
            id: "p1".into(),
            question: "Lunch?".into(),
            options: vec![conflux_jitsi::JitsiPollOption {
                id: 0,
                label: "Pizza".into(),
                votes: 1,
            }],
            voters: HashMap::new(),
            ended: false,
        };
        let mapped = map_jitsi_poll(live);
        assert!(
            !mapped.published,
            "R2.12: live Jitsi poll (ended=false) must not show as 'Results published'"
        );
    }

    #[tokio::test]
    async fn jitsi_mute_all_respects_except_presenters_and_surfaces_disconnect_errors() {
        use futures_util::{SinkExt, StreamExt};
        use tokio::io::{AsyncReadExt, AsyncWriteExt};
        use tokio_tungstenite::tungstenite::Message as WsMsg;

        let muted_targets: Arc<Mutex<Vec<String>>> = Arc::new(Mutex::new(Vec::new()));
        let muted_bg = Arc::clone(&muted_targets);
        let (close_ws_tx, close_ws_rx) = tokio::sync::oneshot::channel::<()>();
        let close_rx_holder = Arc::new(Mutex::new(Some(close_ws_rx)));

        // Minimal mock Jitsi HTTP config.js + XMPP WebSocket server on a single TCP port
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let port = listener.local_addr().unwrap().port();
        let server = tokio::spawn(async move {
            loop {
                let Ok((mut stream, _)) = listener.accept().await else {
                    break;
                };
                let mut peek = [0u8; 512];
                let n = stream.peek(&mut peek).await.unwrap_or(0);
                let head = String::from_utf8_lossy(&peek[..n]);
                if head.contains("Upgrade: websocket") || head.contains("upgrade: websocket") {
                    let muted_c = Arc::clone(&muted_bg);
                    let close_holder = Arc::clone(&close_rx_holder);
                    tokio::spawn(async move {
                        let Ok(mut ws) = tokio_tungstenite::accept_hdr_async(
                            stream,
                            |_req: &tokio_tungstenite::tungstenite::handshake::server::Request,
                             mut resp: tokio_tungstenite::tungstenite::handshake::server::Response| {
                                resp.headers_mut().insert(
                                    "Sec-WebSocket-Protocol",
                                    tokio_tungstenite::tungstenite::http::HeaderValue::from_static("xmpp"),
                                );
                                Ok(resp)
                            },
                        )
                        .await
                        else {
                            return;
                        };
                        let mut close_rx = close_holder.lock().await.take();
                        let mut open_count = 0u32;
                        loop {
                            let next_msg = if let Some(ref mut rx) = close_rx {
                                tokio::select! {
                                    _ = rx => {
                                        let _ = ws.close(None).await;
                                        break;
                                    }
                                    m = ws.next() => m,
                                }
                            } else {
                                ws.next().await
                            };
                            let Some(Ok(WsMsg::Text(txt))) = next_msg else {
                                break;
                            };
                            let s = txt.as_str();
                            if s.starts_with("<open") {
                                open_count += 1;
                                let _ = ws
                                    .send(WsMsg::Text(
                                        "<open xmlns='urn:ietf:params:xml:ns:xmpp-framing' from='meet.jitsi' id='s1' version='1.0'/>".into(),
                                    ))
                                    .await;
                                let _ = ws
                                    .send(WsMsg::Text(
                                        if open_count == 1 {
                                            "<features xmlns='http://etherx.jabber.org/streams'><mechanisms xmlns='urn:ietf:params:xml:ns:xmpp-sasl'><mechanism>ANONYMOUS</mechanism></mechanisms></features>".into()
                                        } else {
                                            "<features xmlns='http://etherx.jabber.org/streams'><bind xmlns='urn:ietf:params:xml:ns:xmpp-bind'/></features>".into()
                                        },
                                    ))
                                    .await;
                            } else if s.starts_with("<auth") {
                                let _ = ws
                                    .send(WsMsg::Text(
                                        "<success xmlns='urn:ietf:params:xml:ns:xmpp-sasl'/>"
                                            .into(),
                                    ))
                                    .await;
                            } else if s.contains("id='bind-1'") {
                                let _ = ws
                                    .send(WsMsg::Text(
                                        "<iq id='bind-1' type='result' xmlns='jabber:client'><bind xmlns='urn:ietf:params:xml:ns:xmpp-bind'><jid>me@meet.jitsi/1</jid></bind></iq>".into(),
                                    ))
                                    .await;
                            } else if s.contains("id='conf-1'") {
                                let _ = ws
                                    .send(WsMsg::Text(
                                        "<iq id='conf-1' type='result' xmlns='jabber:client'/>"
                                            .into(),
                                    ))
                                    .await;
                            } else if s.starts_with("<presence") {
                                // Send self moderator presence, remote moderator, remote attendee, and a breakout room
                                let stanzas = [
                                    "<presence from='r84@conference.meet.jitsi/local' xmlns='jabber:client'><x xmlns='http://jabber.org/protocol/muc#user'><item affiliation='owner' role='moderator'/><status code='110'/></x></presence>",
                                    "<presence from='r84@conference.meet.jitsi/comod' xmlns='jabber:client'><nick xmlns='http://jabber.org/protocol/nick'>CoMod</nick><x xmlns='http://jabber.org/protocol/muc#user'><item affiliation='owner' role='moderator'/></x></presence>",
                                    "<presence from='r84@conference.meet.jitsi/guest1' xmlns='jabber:client'><nick xmlns='http://jabber.org/protocol/nick'>Guest One</nick><x xmlns='http://jabber.org/protocol/muc#user'><item affiliation='none' role='participant'/></x></presence>",
                                    "<message from='r84@conference.meet.jitsi' type='groupchat' xmlns='jabber:client'><json-message xmlns='http://jitsi.org/jitmeet'>{\"type\":\"breakout-rooms\",\"event\":\"update\",\"rooms\":{\"br1@breakout.meet.jitsi\":{\"id\":\"br1\",\"name\":\"Room 1\",\"isMainRoom\":false,\"participants\":{}}}}</json-message></message>",
                                ];
                                for st in stanzas {
                                    let _ = ws.send(WsMsg::Text(st.into())).await;
                                }
                            } else if s.contains("<mute xmlns='http://jitsi.org/protocol/audio'>")
                                && let Some(to_start) = s.find("to='")
                            {
                                let rest = &s[to_start + 4..];
                                if let Some(to_end) = rest.find('\'') {
                                    muted_c.lock().await.push(rest[..to_end].to_string());
                                }
                            }
                        }
                    });
                } else {
                    tokio::spawn(async move {
                        let mut buf = [0u8; 4096];
                        let _ = stream.read(&mut buf).await;
                        let body = format!(
                            "var config = {{ hosts: {{ domain: 'meet.jitsi', muc: 'conference.meet.jitsi' }}, websocket: 'ws://127.0.0.1:{port}/xmpp-websocket' }};"
                        );
                        let resp = format!(
                            "HTTP/1.1 200 OK\r\nContent-Type: application/javascript\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{}",
                            body.len(),
                            body
                        );
                        let _ = stream.write_all(resp.as_bytes()).await;
                    });
                }
            }
        });

        let client = JitsiClient::new().unwrap();
        client
            .join(&format!("http://127.0.0.1:{port}/r84"), "Host")
            .await
            .expect("join mock jitsi");

        // Wait until remote moderator, attendee, and breakout room are registered
        let deadline = tokio::time::Instant::now() + std::time::Duration::from_secs(3);
        while tokio::time::Instant::now() < deadline {
            if client.participants().await.len() >= 2 && !client.breakout_rooms().await.is_empty() {
                break;
            }
            tokio::time::sleep(std::time::Duration::from_millis(30)).await;
        }
        assert!(client.participants().await.len() >= 2);

        let mod_adapter = JitsiModeratorAdapter {
            client: client.clone(),
        };
        let br_adapter = JitsiBreakoutAdapter {
            client: client.clone(),
        };

        // 1. Connected mute_all(except_presenters=true) must mute guest1 but NOT comod!
        mod_adapter
            .mute_all(true)
            .await
            .expect("connected mute_all(true)");
        tokio::time::sleep(std::time::Duration::from_millis(120)).await;
        let muted = muted_targets.lock().await.clone();
        assert!(
            muted.iter().any(|t| t.ends_with("/guest1")),
            "expected guest1 to be muted, got {muted:?}"
        );
        assert!(
            !muted.iter().any(|t| t.ends_with("/comod")),
            "R8.4: JitsiModeratorAdapter::mute_all(true) must skip co-moderators (got {muted:?})"
        );

        // 2. Disconnect WS -> both mute_all(true) and close_all_rooms() must return Err(...)!
        let _ = close_ws_tx.send(());
        tokio::time::sleep(std::time::Duration::from_millis(180)).await;

        assert!(
            mod_adapter.mute_all(true).await.is_err(),
            "R8.4: JitsiModeratorAdapter::mute_all must return Err when XMPP WS is disconnected"
        );
        assert!(
            br_adapter.close_all_rooms().await.is_err(),
            "R8.4: JitsiBreakoutAdapter::close_all_rooms must return Err when XMPP WS is disconnected"
        );

        server.abort();
    }

    #[tokio::test]
    async fn jitsi_jingle_terminated_emits_video_ended_for_active_tracks() {
        use futures_util::{SinkExt, StreamExt};
        use std::time::Duration;
        use tokio::io::{AsyncReadExt, AsyncWriteExt};
        use tokio_tungstenite::tungstenite::Message as WsMsg;

        let (term_tx, term_rx) = tokio::sync::oneshot::channel::<()>();
        let term_holder = Arc::new(Mutex::new(Some(term_rx)));

        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let port = listener.local_addr().unwrap().port();
        let server = tokio::spawn(async move {
            loop {
                let Ok((mut stream, _)) = listener.accept().await else {
                    break;
                };
                let mut peek = [0u8; 512];
                let n = stream.peek(&mut peek).await.unwrap_or(0);
                let head = String::from_utf8_lossy(&peek[..n]);
                if head.contains("Upgrade: websocket") || head.contains("upgrade: websocket") {
                    let th = Arc::clone(&term_holder);
                    tokio::spawn(async move {
                        let Ok(mut ws) = tokio_tungstenite::accept_hdr_async(
                            stream,
                            |_req: &tokio_tungstenite::tungstenite::handshake::server::Request,
                             mut resp: tokio_tungstenite::tungstenite::handshake::server::Response| {
                                resp.headers_mut().insert(
                                    "Sec-WebSocket-Protocol",
                                    tokio_tungstenite::tungstenite::http::HeaderValue::from_static("xmpp"),
                                );
                                Ok(resp)
                            },
                        )
                        .await
                        else {
                            return;
                        };
                        let mut term_rx = th.lock().await.take();
                        let mut open_count = 0u32;
                        loop {
                            let next_msg = if let Some(ref mut rx) = term_rx {
                                tokio::select! {
                                    _ = rx => {
                                        let _ = ws.send(WsMsg::Text(
                                            "<iq id='term-1' from='r113@conference.meet.jitsi/focus' to='me@meet.jitsi/1' type='set' xmlns='jabber:client'><jingle action='session-terminate' sid='s113' xmlns='urn:xmpp:jingle:1'/></iq>".into()
                                        )).await;
                                        term_rx = None;
                                        continue;
                                    }
                                    m = ws.next() => m,
                                }
                            } else {
                                ws.next().await
                            };
                            let Some(Ok(WsMsg::Text(txt))) = next_msg else {
                                break;
                            };
                            let s = txt.as_str();
                            if s.starts_with("<open") {
                                open_count += 1;
                                let _ = ws
                                    .send(WsMsg::Text(
                                        "<open xmlns='urn:ietf:params:xml:ns:xmpp-framing' from='meet.jitsi' id='s1' version='1.0'/>".into(),
                                    ))
                                    .await;
                                let _ = ws
                                    .send(WsMsg::Text(
                                        if open_count == 1 {
                                            "<features xmlns='http://etherx.jabber.org/streams'><mechanisms xmlns='urn:ietf:params:xml:ns:xmpp-sasl'><mechanism>ANONYMOUS</mechanism></mechanisms></features>".into()
                                        } else {
                                            "<features xmlns='http://etherx.jabber.org/streams'><bind xmlns='urn:ietf:params:xml:ns:xmpp-bind'/></features>".into()
                                        },
                                    ))
                                    .await;
                            } else if s.starts_with("<auth") {
                                let _ = ws
                                    .send(WsMsg::Text(
                                        "<success xmlns='urn:ietf:params:xml:ns:xmpp-sasl'/>"
                                            .into(),
                                    ))
                                    .await;
                            } else if s.contains("id='bind-1'") {
                                let _ = ws
                                    .send(WsMsg::Text(
                                        "<iq id='bind-1' type='result' xmlns='jabber:client'><bind xmlns='urn:ietf:params:xml:ns:xmpp-bind'><jid>me@meet.jitsi/1</jid></bind></iq>".into(),
                                    ))
                                    .await;
                            } else if s.contains("id='conf-1'") {
                                let _ = ws
                                    .send(WsMsg::Text(
                                        "<iq id='conf-1' type='result' xmlns='jabber:client'/>"
                                            .into(),
                                    ))
                                    .await;
                            } else if s.starts_with("<presence") {
                                let stanzas = [
                                    "<presence from='r113@conference.meet.jitsi/local' xmlns='jabber:client'><x xmlns='http://jabber.org/protocol/muc#user'><item affiliation='none' role='participant'/><status code='110'/></x></presence>",
                                    "<presence from='r113@conference.meet.jitsi/alice' xmlns='jabber:client'><nick xmlns='http://jabber.org/protocol/nick'>Alice</nick><x xmlns='http://jabber.org/protocol/muc#user'><item affiliation='none' role='participant'/></x></presence>",
                                    // Initial Jingle offer + source-add for Alice's camera
                                    "<iq id='j1' from='r113@conference.meet.jitsi/focus' to='me@meet.jitsi/1' type='set' xmlns='jabber:client'>\
                                      <jingle action='session-initiate' initiator='r113@conference.meet.jitsi/focus' sid='s113' xmlns='urn:xmpp:jingle:1'>\
                                        <group semantics='BUNDLE' xmlns='urn:xmpp:jingle:apps:grouping:0'><content name='audio'/><content name='video'/></group>\
                                        <content creator='initiator' name='audio' senders='both'>\
                                          <description media='audio' xmlns='urn:xmpp:jingle:apps:rtp:1'><payload-type id='111' name='opus' clockrate='48000' channels='2'/><rtcp-mux/></description>\
                                          <transport ufrag='u113' pwd='p113password1234567890' xmlns='urn:xmpp:jingle:transports:ice-udp:1'>\
                                            <fingerprint hash='sha-256' setup='actpass' xmlns='urn:xmpp:jingle:apps:dtls:0'>00:11:22:33:44:55:66:77:88:99:AA:BB:CC:DD:EE:FF:00:11:22:33:44:55:66:77:88:99:AA:BB:CC:DD:EE:FF</fingerprint>\
                                            <candidate component='1' foundation='1' generation='0' id='c1' ip='127.0.0.1' port='12345' priority='2130706431' protocol='udp' type='host'/>\
                                          </transport>\
                                        </content>\
                                        <content creator='initiator' name='video' senders='both'>\
                                          <description media='video' xmlns='urn:xmpp:jingle:apps:rtp:1'><payload-type id='96' name='VP8' clockrate='90000'/><rtcp-mux/></description>\
                                          <transport ufrag='u113' pwd='p113password1234567890' xmlns='urn:xmpp:jingle:transports:ice-udp:1'>\
                                            <fingerprint hash='sha-256' setup='actpass' xmlns='urn:xmpp:jingle:apps:dtls:0'>00:11:22:33:44:55:66:77:88:99:AA:BB:CC:DD:EE:FF:00:11:22:33:44:55:66:77:88:99:AA:BB:CC:DD:EE:FF</fingerprint>\
                                            <candidate component='1' foundation='1' generation='0' id='c2' ip='127.0.0.1' port='12345' priority='2130706431' protocol='udp' type='host'/>\
                                          </transport>\
                                        </content>\
                                      </jingle>\
                                    </iq>",
                                    "<iq id='sa1' from='r113@conference.meet.jitsi/focus' to='me@meet.jitsi/1' type='set' xmlns='jabber:client'>\
                                      <jingle action='source-add' initiator='r113@conference.meet.jitsi/focus' sid='s113' xmlns='urn:xmpp:jingle:1'>\
                                        <content creator='initiator' name='video' senders='both'>\
                                          <description media='video' xmlns='urn:xmpp:jingle:apps:rtp:1'>\
                                            <source ssrc='5001' xmlns='urn:xmpp:jingle:apps:rtp:ssma:0'>\
                                              <parameter name='msid' value='alice cam0'/>\
                                              <ssrc-info owner='r113@conference.meet.jitsi/alice' xmlns='http://jitsi.org/jitmeet'/>\
                                            </source>\
                                          </description>\
                                        </content>\
                                      </jingle>\
                                    </iq>",
                                ];
                                for st in stanzas {
                                    let _ = ws.send(WsMsg::Text(st.into())).await;
                                }
                            }
                        }
                    });
                } else {
                    tokio::spawn(async move {
                        let mut buf = [0u8; 4096];
                        let _ = stream.read(&mut buf).await;
                        let body = format!(
                            "var config = {{ hosts: {{ domain: 'meet.jitsi', muc: 'conference.meet.jitsi' }}, websocket: 'ws://127.0.0.1:{port}/xmpp-websocket' }};"
                        );
                        let resp = format!(
                            "HTTP/1.1 200 OK\r\nContent-Type: application/javascript\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{}",
                            body.len(),
                            body
                        );
                        let _ = stream.write_all(resp.as_bytes()).await;
                    });
                }
            }
        });

        let mut backend = JitsiBackend::new().expect("new JitsiBackend");
        backend
            .join(&format!("http://127.0.0.1:{port}/r113"), "Viewer")
            .await
            .expect("join mock jitsi");
        let mut bridge = backend
            .start_webrtc_media()
            .await
            .expect("start_webrtc_media")
            .expect("Jitsi media bridge");

        // Allow Jingle session-initiate + source-add to register Alice's video track
        tokio::time::sleep(Duration::from_millis(250)).await;
        // Now send Jingle session-terminate (e.g. P2P<->JVB transition or bridge failover)
        let _ = term_tx.send(());

        let mut saw_ended = false;
        let deadline = tokio::time::Instant::now() + Duration::from_secs(2);
        while tokio::time::Instant::now() < deadline {
            if let Ok(Ok(sample)) =
                tokio::time::timeout(Duration::from_millis(120), bridge.inbound_rx.recv()).await
                && sample.ended
                && sample.mid.contains("5001")
            {
                saw_ended = true;
                break;
            }
        }
        assert!(
            saw_ended,
            "R11.3: Jitsi JingleTerminated must emit video_ended for previously active remote tracks"
        );

        let _ = backend.leave().await;
        server.abort();
    }

    #[tokio::test]
    async fn jitsi_self_presence_echo_on_mute_does_not_emit_duplicate_connected() {
        use futures_util::{SinkExt, StreamExt};
        use std::time::Duration;
        use tokio::io::{AsyncReadExt, AsyncWriteExt};
        use tokio_tungstenite::tungstenite::Message as WsMsg;

        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let port = listener.local_addr().unwrap().port();
        let server = tokio::spawn(async move {
            loop {
                let Ok((mut stream, _)) = listener.accept().await else {
                    break;
                };
                let mut peek = [0u8; 512];
                let n = stream.peek(&mut peek).await.unwrap_or(0);
                let head = String::from_utf8_lossy(&peek[..n]);
                if head.contains("Upgrade: websocket") || head.contains("upgrade: websocket") {
                    tokio::spawn(async move {
                        let Ok(mut ws) = tokio_tungstenite::accept_hdr_async(
                            stream,
                            |_req: &tokio_tungstenite::tungstenite::handshake::server::Request,
                             mut resp: tokio_tungstenite::tungstenite::handshake::server::Response| {
                                resp.headers_mut().insert(
                                    "Sec-WebSocket-Protocol",
                                    tokio_tungstenite::tungstenite::http::HeaderValue::from_static("xmpp"),
                                );
                                Ok(resp)
                            },
                        )
                        .await
                        else {
                            return;
                        };
                        let mut open_count = 0u32;
                        while let Some(Ok(WsMsg::Text(txt))) = ws.next().await {
                            let s = txt.as_str();
                            if s.starts_with("<open") {
                                open_count += 1;
                                let _ = ws
                                    .send(WsMsg::Text(
                                        "<open xmlns='urn:ietf:params:xml:ns:xmpp-framing' from='meet.jitsi' id='s1' version='1.0'/>".into(),
                                    ))
                                    .await;
                                let _ = ws
                                    .send(WsMsg::Text(
                                        if open_count == 1 {
                                            "<features xmlns='http://etherx.jabber.org/streams'><mechanisms xmlns='urn:ietf:params:xml:ns:xmpp-sasl'><mechanism>ANONYMOUS</mechanism></mechanisms></features>".into()
                                        } else {
                                            "<features xmlns='http://etherx.jabber.org/streams'><bind xmlns='urn:ietf:params:xml:ns:xmpp-bind'/></features>".into()
                                        },
                                    ))
                                    .await;
                            } else if s.starts_with("<auth") {
                                let _ = ws
                                    .send(WsMsg::Text(
                                        "<success xmlns='urn:ietf:params:xml:ns:xmpp-sasl'/>"
                                            .into(),
                                    ))
                                    .await;
                            } else if s.contains("id='bind-1'") {
                                let _ = ws
                                    .send(WsMsg::Text(
                                        "<iq id='bind-1' type='result' xmlns='jabber:client'><bind xmlns='urn:ietf:params:xml:ns:xmpp-bind'><jid>me@meet.jitsi/1</jid></bind></iq>".into(),
                                    ))
                                    .await;
                            } else if s.contains("id='conf-1'") {
                                let _ = ws
                                    .send(WsMsg::Text(
                                        "<iq id='conf-1' type='result' xmlns='jabber:client'/>"
                                            .into(),
                                    ))
                                    .await;
                            } else if s.starts_with("<presence") {
                                // Echo self MUC presence on every client presence update (standard XEP-0045)
                                let to_attr = s
                                    .find("to='")
                                    .and_then(|i| s[i + 4..].split('\'').next())
                                    .unwrap_or("r133@conference.meet.jitsi/local");
                                let echo = format!(
                                    "<presence from='{to_attr}' xmlns='jabber:client'><x xmlns='http://jabber.org/protocol/muc#user'><item affiliation='none' role='participant'/><status code='110'/></x></presence>"
                                );
                                let _ = ws.send(WsMsg::Text(echo.into())).await;
                            }
                        }
                    });
                } else {
                    tokio::spawn(async move {
                        let mut buf = [0u8; 4096];
                        let _ = stream.read(&mut buf).await;
                        let body = format!(
                            "var config = {{ hosts: {{ domain: 'meet.jitsi', muc: 'conference.meet.jitsi' }}, websocket: 'ws://127.0.0.1:{port}/xmpp-websocket' }};"
                        );
                        let resp = format!(
                            "HTTP/1.1 200 OK\r\nContent-Type: application/javascript\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{}",
                            body.len(),
                            body
                        );
                        let _ = stream.write_all(resp.as_bytes()).await;
                    });
                }
            }
        });

        let client = JitsiClient::new().unwrap();
        let mut events = client.subscribe();
        client
            .join(&format!("http://127.0.0.1:{port}/r133"), "Tester")
            .await
            .expect("join mock jitsi");

        // Consume initial Connected
        let mut initial_connected = false;
        let deadline = tokio::time::Instant::now() + Duration::from_secs(2);
        while tokio::time::Instant::now() < deadline && !initial_connected {
            if let Ok(Ok(JitsiEvent::StateChanged(conflux_jitsi::JitsiState::Connected))) =
                tokio::time::timeout(Duration::from_millis(120), events.recv()).await
            {
                initial_connected = true;
            }
        }
        assert!(initial_connected, "expected initial JitsiState::Connected");

        // Now toggle mute & raise hand -> Prosody echoes self-presence, must NOT emit duplicate Connected!
        client.set_audio_muted(false).await.unwrap();
        client.set_raise_hand(true).await.unwrap();
        let mut spurious_connected = 0usize;
        let wait_until = tokio::time::Instant::now() + Duration::from_millis(300);
        while tokio::time::Instant::now() < wait_until {
            if let Ok(Ok(JitsiEvent::StateChanged(conflux_jitsi::JitsiState::Connected))) =
                tokio::time::timeout(Duration::from_millis(60), events.recv()).await
            {
                spurious_connected += 1;
            }
        }
        assert_eq!(
            spurious_connected, 0,
            "R13.3: Jitsi self-presence echo on mute/hand-raise must not emit spurious duplicate JitsiState::Connected"
        );

        let _ = client.leave().await;
        server.abort();
    }

    #[tokio::test]
    async fn jitsi_source_remove_and_participant_left_emit_audio_ended() {
        let base_xml = r#"<iq id="init" from="r@muc.meet.jitsi/focus" to="me@meet.jitsi/1" type="set" xmlns="jabber:client">
          <jingle action="session-initiate" initiator="r@muc.meet.jitsi/focus" sid="s1" xmlns="urn:xmpp:jingle:1">
            <content creator="initiator" name="audio" senders="both">
              <description media="audio" xmlns="urn:xmpp:jingle:apps:rtp:1"><payload-type id="111" name="opus" clockrate="48000" channels="2"/><rtcp-mux/></description>
              <transport ufrag="u1" pwd="p1" xmlns="urn:xmpp:jingle:transports:ice-udp:1"/>
            </content>
            <content creator="initiator" name="video" senders="both">
              <description media="video" xmlns="urn:xmpp:jingle:apps:rtp:1"><payload-type id="96" name="VP8" clockrate="90000"/><rtcp-mux/></description>
              <transport ufrag="u1" pwd="p1" xmlns="urn:xmpp:jingle:transports:ice-udp:1"/>
            </content>
          </jingle>
        </iq>"#;
        let base_offer = Arc::new(Mutex::new(Some(
            conflux_jitsi::parse_jingle_iq(base_xml).unwrap(),
        )));
        let remote_tracks: Arc<Mutex<Vec<UnifiedPlanRemoteTrack>>> =
            Arc::new(Mutex::new(Vec::new()));
        let mid_to_owner: Arc<Mutex<HashMap<String, String>>> =
            Arc::new(Mutex::new(HashMap::new()));
        let active_peer: Arc<Mutex<Option<JitsiActivePeer>>> = Arc::new(Mutex::new(None));
        let (inbound_tx, mut inbound_rx) = broadcast::channel(32);

        let add_xml = r#"<iq id="add1" from="r@muc.meet.jitsi/focus" to="me@meet.jitsi/1" type="set" xmlns="jabber:client">
          <jingle action="source-add" initiator="r@muc.meet.jitsi/focus" sid="s1" xmlns="urn:xmpp:jingle:1">
            <content creator="initiator" name="audio" senders="both">
              <description media="audio" xmlns="urn:xmpp:jingle:apps:rtp:1">
                <source ssrc="6001" xmlns="urn:xmpp:jingle:apps:rtp:ssma:0">
                  <parameter name="msid" value="alice a0"/>
                  <ssrc-info owner="r@muc.meet.jitsi/alice" xmlns="http://jitsi.org/jitmeet"/>
                </source>
                <source ssrc="6002" xmlns="urn:xmpp:jingle:apps:rtp:ssma:0">
                  <parameter name="msid" value="bob a0"/>
                  <ssrc-info owner="r@muc.meet.jitsi/bob" xmlns="http://jitsi.org/jitmeet"/>
                </source>
              </description>
            </content>
          </jingle>
        </iq>"#;
        let add = conflux_jitsi::parse_jingle_iq(add_xml).unwrap();
        apply_jingle_source_add(
            &add,
            &base_offer,
            &remote_tracks,
            &mid_to_owner,
            &active_peer,
            &["q", "f"],
            None,
        )
        .await;

        let rem_xml = r#"<iq id="rem1" from="r@muc.meet.jitsi/focus" to="me@meet.jitsi/1" type="set" xmlns="jabber:client">
          <jingle action="source-remove" initiator="r@muc.meet.jitsi/focus" sid="s1" xmlns="urn:xmpp:jingle:1">
            <content creator="initiator" name="audio" senders="both">
              <description media="audio" xmlns="urn:xmpp:jingle:apps:rtp:1">
                <source ssrc="6001" xmlns="urn:xmpp:jingle:apps:rtp:ssma:0"/>
              </description>
            </content>
          </jingle>
        </iq>"#;
        let rem = conflux_jitsi::parse_jingle_iq(rem_xml).unwrap();
        apply_jingle_source_remove(
            &rem,
            &base_offer,
            &remote_tracks,
            &mid_to_owner,
            &inbound_tx,
            &active_peer,
            &["q", "f"],
            None,
        )
        .await;
        deactivate_tracks_for_participant(
            "bob",
            &base_offer,
            &remote_tracks,
            &mid_to_owner,
            &inbound_tx,
            &active_peer,
            &["q", "f"],
            None,
        )
        .await;

        let mut ended_audio = Vec::new();
        while let Ok(sample) = inbound_rx.try_recv() {
            if sample.ended && sample.kind == WebRtcMediaKind::Audio {
                ended_audio.push(sample.mid);
            }
        }
        assert_eq!(
            ended_audio.len(),
            2,
            "R13.4: apply_jingle_source_remove & deactivate_tracks_for_participant must emit audio_ended for deactivated audio tracks (got {ended_audio:?})"
        );
    }

    #[tokio::test]
    async fn jitsi_new_poll_muc_echo_preserves_cast_votes() {
        use futures_util::{SinkExt, StreamExt};
        use std::time::Duration;
        use tokio::io::{AsyncReadExt, AsyncWriteExt};
        use tokio_tungstenite::tungstenite::Message as WsMsg;

        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let port = listener.local_addr().unwrap().port();
        let server = tokio::spawn(async move {
            loop {
                let Ok((mut stream, _)) = listener.accept().await else {
                    break;
                };
                let mut peek = [0u8; 512];
                let n = stream.peek(&mut peek).await.unwrap_or(0);
                let head = String::from_utf8_lossy(&peek[..n]);
                if head.contains("Upgrade: websocket") || head.contains("upgrade: websocket") {
                    tokio::spawn(async move {
                        let Ok(mut ws) = tokio_tungstenite::accept_hdr_async(
                            stream,
                            |_req: &tokio_tungstenite::tungstenite::handshake::server::Request,
                             mut resp: tokio_tungstenite::tungstenite::handshake::server::Response| {
                                resp.headers_mut().insert(
                                    "Sec-WebSocket-Protocol",
                                    tokio_tungstenite::tungstenite::http::HeaderValue::from_static("xmpp"),
                                );
                                Ok(resp)
                            },
                        )
                        .await
                        else {
                            return;
                        };
                        let mut open_count = 0u32;
                        let mut pending_new_poll: Option<String> = None;
                        while let Some(Ok(WsMsg::Text(txt))) = ws.next().await {
                            let s = txt.as_str();
                            if s.starts_with("<open") {
                                open_count += 1;
                                let _ = ws
                                    .send(WsMsg::Text(
                                        "<open xmlns='urn:ietf:params:xml:ns:xmpp-framing' from='meet.jitsi' id='s1' version='1.0'/>".into(),
                                    ))
                                    .await;
                                let _ = ws
                                    .send(WsMsg::Text(
                                        if open_count == 1 {
                                            "<features xmlns='http://etherx.jabber.org/streams'><mechanisms xmlns='urn:ietf:params:xml:ns:xmpp-sasl'><mechanism>ANONYMOUS</mechanism></mechanisms></features>".into()
                                        } else {
                                            "<features xmlns='http://etherx.jabber.org/streams'><bind xmlns='urn:ietf:params:xml:ns:xmpp-bind'/></features>".into()
                                        },
                                    ))
                                    .await;
                            } else if s.starts_with("<auth") {
                                let _ = ws
                                    .send(WsMsg::Text(
                                        "<success xmlns='urn:ietf:params:xml:ns:xmpp-sasl'/>"
                                            .into(),
                                    ))
                                    .await;
                            } else if s.contains("id='bind-1'") {
                                let _ = ws
                                    .send(WsMsg::Text(
                                        "<iq id='bind-1' type='result' xmlns='jabber:client'><bind xmlns='urn:ietf:params:xml:ns:xmpp-bind'><jid>me@meet.jitsi/1</jid></bind></iq>".into(),
                                    ))
                                    .await;
                            } else if s.contains("id='conf-1'") {
                                let _ = ws
                                    .send(WsMsg::Text(
                                        "<iq id='conf-1' type='result' xmlns='jabber:client'/>"
                                            .into(),
                                    ))
                                    .await;
                            } else if s.starts_with("<presence") {
                                let _ = ws
                                    .send(WsMsg::Text(
                                        "<presence from='r152@conference.meet.jitsi/local' xmlns='jabber:client'><x xmlns='http://jabber.org/protocol/muc#user'><item affiliation='owner' role='moderator'/><status code='110'/></x></presence>".into(),
                                    ))
                                    .await;
                            } else if s.contains("new-poll") {
                                // Hold the MUC echo until after the client votes (simulating network RTT)
                                let echo = s.replace(
                                    "to='r152@conference.meet.jitsi'",
                                    "from='r152@conference.meet.jitsi/local'",
                                );
                                pending_new_poll = Some(echo);
                            } else if s.contains("answer-poll") {
                                // Deliver the delayed MUC echo of `new-poll` AFTER the vote!
                                if let Some(echo) = pending_new_poll.take() {
                                    let _ = ws.send(WsMsg::Text(echo.into())).await;
                                }
                            }
                        }
                    });
                } else {
                    tokio::spawn(async move {
                        let mut buf = [0u8; 4096];
                        let _ = stream.read(&mut buf).await;
                        let body = format!(
                            "var config = {{ hosts: {{ domain: 'meet.jitsi', muc: 'conference.meet.jitsi' }}, websocket: 'ws://127.0.0.1:{port}/xmpp-websocket' }};"
                        );
                        let resp = format!(
                            "HTTP/1.1 200 OK\r\nContent-Type: application/javascript\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{}",
                            body.len(),
                            body
                        );
                        let _ = stream.write_all(resp.as_bytes()).await;
                    });
                }
            }
        });

        let client = JitsiClient::new().unwrap();
        client
            .join(&format!("http://127.0.0.1:{port}/r152"), "Host")
            .await
            .expect("join mock jitsi");
        tokio::time::sleep(Duration::from_millis(120)).await;

        let poll = client
            .create_poll("Lunch?", &["Pizza".into(), "Sushi".into()])
            .await
            .expect("create_poll");
        client.vote_poll(&poll.id, &[0]).await.expect("vote_poll");
        tokio::time::sleep(Duration::from_millis(180)).await;

        let active = client.active_poll().await.expect("active poll");
        assert_eq!(
            active.options[0].votes, 1,
            "R15.2: Jitsi MUC echo of new-poll must not wipe cast votes (poll={active:?})"
        );

        let _ = client.leave().await;
        server.abort();
    }

    #[tokio::test]
    async fn jitsi_pre_muc_drop_emits_failed_and_clean_leave_does_not_emit_failed() {
        use futures_util::{SinkExt, StreamExt};
        use std::time::Duration;
        use tokio::io::{AsyncReadExt, AsyncWriteExt};
        use tokio_tungstenite::tungstenite::Message as WsMsg;

        // Part A: WS drops immediately upon `<open/>` BEFORE MUC join -> must emit JitsiState::Failed (not Left)
        let listener_a = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let port_a = listener_a.local_addr().unwrap().port();
        let server_a = tokio::spawn(async move {
            loop {
                let Ok((mut stream, _)) = listener_a.accept().await else {
                    break;
                };
                let mut peek = [0u8; 512];
                let n = stream.peek(&mut peek).await.unwrap_or(0);
                let head = String::from_utf8_lossy(&peek[..n]);
                if head.contains("Upgrade: websocket") || head.contains("upgrade: websocket") {
                    tokio::spawn(async move {
                        let Ok(mut ws) = tokio_tungstenite::accept_hdr_async(
                            stream,
                            |_req: &tokio_tungstenite::tungstenite::handshake::server::Request,
                             mut resp: tokio_tungstenite::tungstenite::handshake::server::Response| {
                                resp.headers_mut().insert(
                                    "Sec-WebSocket-Protocol",
                                    tokio_tungstenite::tungstenite::http::HeaderValue::from_static("xmpp"),
                                );
                                Ok(resp)
                            },
                        )
                        .await
                        else {
                            return;
                        };
                        let _ = ws.next().await; // read <open/>
                        let _ = ws.close(None).await;
                    });
                } else {
                    tokio::spawn(async move {
                        let mut buf = [0u8; 4096];
                        let _ = stream.read(&mut buf).await;
                        let body = format!(
                            "var config = {{ hosts: {{ domain: 'meet.jitsi', muc: 'conference.meet.jitsi' }}, websocket: 'ws://127.0.0.1:{port_a}/xmpp-websocket' }};"
                        );
                        let resp = format!(
                            "HTTP/1.1 200 OK\r\nContent-Type: application/javascript\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{}",
                            body.len(),
                            body
                        );
                        let _ = stream.write_all(resp.as_bytes()).await;
                    });
                }
            }
        });

        let client_a = JitsiClient::new().unwrap();
        let mut rx_a = client_a.subscribe();
        client_a
            .join(&format!("http://127.0.0.1:{port_a}/r173a"), "Tester")
            .await
            .expect("join mock jitsi A");
        let mut saw_failed_a = false;
        let mut saw_left_a = false;
        let deadline_a = tokio::time::Instant::now() + Duration::from_millis(800);
        while tokio::time::Instant::now() < deadline_a {
            if let Ok(Ok(conflux_jitsi::JitsiEvent::StateChanged(st))) =
                tokio::time::timeout(Duration::from_millis(80), rx_a.recv()).await
            {
                match st {
                    conflux_jitsi::JitsiState::Failed(_) => saw_failed_a = true,
                    conflux_jitsi::JitsiState::Left => saw_left_a = true,
                    _ => {}
                }
            }
        }
        server_a.abort();
        assert!(
            saw_failed_a && !saw_left_a,
            "R17.3a: Jitsi pre-MUC WS disconnect must emit Failed (not silent Left); failed={saw_failed_a}, left={saw_left_a}"
        );

        // Part B: Compliant XMPP server closes WS immediately on `<close/>` during clean leave() -> must NOT emit Failed
        let listener_b = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let port_b = listener_b.local_addr().unwrap().port();
        let server_b = tokio::spawn(async move {
            loop {
                let Ok((mut stream, _)) = listener_b.accept().await else {
                    break;
                };
                let mut peek = [0u8; 512];
                let n = stream.peek(&mut peek).await.unwrap_or(0);
                let head = String::from_utf8_lossy(&peek[..n]);
                if head.contains("Upgrade: websocket") || head.contains("upgrade: websocket") {
                    tokio::spawn(async move {
                        let Ok(mut ws) = tokio_tungstenite::accept_hdr_async(
                            stream,
                            |_req: &tokio_tungstenite::tungstenite::handshake::server::Request,
                             mut resp: tokio_tungstenite::tungstenite::handshake::server::Response| {
                                resp.headers_mut().insert(
                                    "Sec-WebSocket-Protocol",
                                    tokio_tungstenite::tungstenite::http::HeaderValue::from_static("xmpp"),
                                );
                                Ok(resp)
                            },
                        )
                        .await
                        else {
                            return;
                        };
                        let mut open_count = 0u32;
                        while let Some(Ok(WsMsg::Text(txt))) = ws.next().await {
                            let s = txt.as_str();
                            if s.starts_with("<open") {
                                open_count += 1;
                                let _ = ws
                                    .send(WsMsg::Text(
                                        "<open xmlns='urn:ietf:params:xml:ns:xmpp-framing' from='meet.jitsi' id='s1' version='1.0'/>".into(),
                                    ))
                                    .await;
                                let _ = ws
                                    .send(WsMsg::Text(
                                        if open_count == 1 {
                                            "<features xmlns='http://etherx.jabber.org/streams'><mechanisms xmlns='urn:ietf:params:xml:ns:xmpp-sasl'><mechanism>ANONYMOUS</mechanism></mechanisms></features>".into()
                                        } else {
                                            "<features xmlns='http://etherx.jabber.org/streams'><bind xmlns='urn:ietf:params:xml:ns:xmpp-bind'/></features>".into()
                                        },
                                    ))
                                    .await;
                            } else if s.starts_with("<auth") {
                                let _ = ws
                                    .send(WsMsg::Text(
                                        "<success xmlns='urn:ietf:params:xml:ns:xmpp-sasl'/>"
                                            .into(),
                                    ))
                                    .await;
                            } else if s.contains("id='bind-1'") {
                                let _ = ws
                                    .send(WsMsg::Text(
                                        "<iq id='bind-1' type='result' xmlns='jabber:client'><bind xmlns='urn:ietf:params:xml:ns:xmpp-bind'><jid>me@meet.jitsi/1</jid></bind></iq>".into(),
                                    ))
                                    .await;
                            } else if s.contains("id='conf-1'") {
                                let _ = ws
                                    .send(WsMsg::Text(
                                        "<iq id='conf-1' type='result' xmlns='jabber:client'/>"
                                            .into(),
                                    ))
                                    .await;
                            } else if s.starts_with("<presence") && !s.contains("unavailable") {
                                let to_attr = s
                                    .find("to='")
                                    .and_then(|i| s[i + 4..].split('\'').next())
                                    .unwrap_or("r173b@conference.meet.jitsi/local");
                                let echo = format!(
                                    "<presence from='{to_attr}' xmlns='jabber:client'><x xmlns='http://jabber.org/protocol/muc#user'><item affiliation='member' role='participant'/><status code='110'/></x></presence>"
                                );
                                let _ = ws.send(WsMsg::Text(echo.into())).await;
                            } else if s.starts_with("<close") {
                                // Compliant XMPP server closes WS immediately on <close/>
                                let _ = ws.close(None).await;
                                break;
                            }
                        }
                    });
                } else {
                    tokio::spawn(async move {
                        let mut buf = [0u8; 4096];
                        let _ = stream.read(&mut buf).await;
                        let body = format!(
                            "var config = {{ hosts: {{ domain: 'meet.jitsi', muc: 'conference.meet.jitsi' }}, websocket: 'ws://127.0.0.1:{port_b}/xmpp-websocket' }};"
                        );
                        let resp = format!(
                            "HTTP/1.1 200 OK\r\nContent-Type: application/javascript\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{}",
                            body.len(),
                            body
                        );
                        let _ = stream.write_all(resp.as_bytes()).await;
                    });
                }
            }
        });

        let client_b = JitsiClient::new().unwrap();
        let mut rx_b = client_b.subscribe();
        client_b
            .join(&format!("http://127.0.0.1:{port_b}/r173b"), "Tester")
            .await
            .expect("join mock jitsi B");
        // Wait for Connected
        let deadline_c = tokio::time::Instant::now() + Duration::from_millis(800);
        let mut connected_b = false;
        while tokio::time::Instant::now() < deadline_c && !connected_b {
            if let Ok(Ok(conflux_jitsi::JitsiEvent::StateChanged(
                conflux_jitsi::JitsiState::Connected,
            ))) = tokio::time::timeout(Duration::from_millis(80), rx_b.recv()).await
            {
                connected_b = true;
            }
        }
        assert!(connected_b, "expected mock Jitsi B to reach Connected");

        client_b.leave().await.expect("clean leave");
        let mut saw_spurious_failed = false;
        let deadline_b = tokio::time::Instant::now() + Duration::from_millis(300);
        while tokio::time::Instant::now() < deadline_b {
            if let Ok(Ok(conflux_jitsi::JitsiEvent::StateChanged(
                conflux_jitsi::JitsiState::Failed(_),
            ))) = tokio::time::timeout(Duration::from_millis(50), rx_b.recv()).await
            {
                saw_spurious_failed = true;
            }
        }
        server_b.abort();
        assert!(
            !saw_spurious_failed,
            "R17.3b: clean JitsiClient::leave() must NOT emit spurious JitsiState::Failed when server closes WS promptly on <close/>"
        );
    }
}
