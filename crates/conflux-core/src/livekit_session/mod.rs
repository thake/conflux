//! Shared pure-Rust LiveKit + `str0m` DTLS-SRTP media session.
//!
//! Used by both BigBlueButton 3.0+/4.0 (`bbb_backend`) and standalone LiveKit Meet
//! (`livekit_backend`) so both protocols share identical dual-PC WebRTC negotiation,
//! Trickle ICE buffering, and Opus/VP8 media transport.

pub(crate) mod bridge;
mod controls;
mod publish;
mod registry;
mod sdp_helpers;
#[cfg(test)]
mod tests;
pub use registry::LiveKitSessionStateCounts;
use registry::LiveKitTrackRegistry;
use sdp_helpers::*;

use crate::protocol::{CoreError, CoreResult};
use crate::resilience::{MediaHealthDecision, ResilientOutboundPump, evaluate_webrtc_health};
use conflux_livekit::{
    LiveKitClient, LiveKitDataMessage, LiveKitEvent, LiveKitJoinInfo, LiveKitSimulcastLayer,
    LiveKitTarget, LiveKitTrackInfo, LiveKitTrackKind, LiveKitTrackSettings, LiveKitTrackSource,
    LiveKitVideoQuality, decode_livekit_data_packet, encode_livekit_chat_packet,
    encode_livekit_user_packet,
};
use conflux_media::webrtc::{
    WebRtcDirection, WebRtcHandle, WebRtcInboundSample, WebRtcOutboundSample, WebRtcPeer,
    WebRtcSessionConfig, WebRtcVideoCodecPolicy,
};
use conflux_media::{
    AdaptiveBitrateConfig, AdaptiveVideoQuality, SIMULCAST_MASK_ALL, SIMULCAST_MASK_F,
    SIMULCAST_MASK_H, SIMULCAST_MASK_Q, VideoCodec,
};
use std::collections::{HashMap, HashSet};
use std::net::SocketAddr;
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, AtomicU8, AtomicU32, AtomicU64, Ordering};
use tokio::sync::{Mutex, RwLock, broadcast, mpsc};
use tracing::{debug, info, warn};

/// Maximum queued remote trickle ICE candidates retained per PeerConnection before SDP bind.
pub const MAX_PENDING_TRICKLE_CANDIDATES: usize = 128;

/// Remote track subscription strategy for [`LiveKitSession`], making invalid boolean
/// combinations (e.g. `auto_subscribe=true` + `subscribe_remote=false`) unrepresentable.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum LiveKitSubscribeMode {
    /// Server auto-subscribes all remote tracks (`auto_subscribe=1`, standard LiveKit Meet / MatrixRTC).
    Auto,
    /// Explicit per-track `UpdateSubscription` (`auto_subscribe=0`, matching official BBB 4.0).
    Selective,
    /// Headless publisher (`auto_subscribe=0`, zero remote subscriptions, avoiding N×N download load).
    PublishOnly,
}

impl LiveKitSubscribeMode {
    pub(super) fn auto_subscribe(self) -> bool {
        matches!(self, Self::Auto)
    }

    pub(super) fn needs_explicit_subscribe(self) -> bool {
        matches!(self, Self::Selective)
    }
}

/// Cached `(width, height, visible, priority)` receive-side viewport preference for a remote video `mid`.
pub(super) type ViewportSpec = (u32, u32, bool, u32);

#[derive(Debug, Clone)]
struct PublishVideoParams {
    stream_name: String,
    source: LiveKitTrackSource,
    width: u32,
    height: u32,
    bind_addr: SocketAddr,
}

/// Active LiveKit WebRTC media session backed by pure-Rust `conflux-livekit` + `str0m`.
pub struct LiveKitSession {
    pub client: Arc<LiveKitClient>,
    pub join_info: LiveKitJoinInfo,
    can_publish_live: AtomicBool,
    subscriber: Arc<Mutex<Option<WebRtcHandle>>>,
    subscriber_closed: Arc<AtomicBool>,
    sub_fwd_task: Arc<std::sync::Mutex<Option<tokio::task::JoinHandle<()>>>>,
    publisher: Arc<Mutex<Option<WebRtcHandle>>>,
    rebuild_lock: Mutex<()>,
    pub_offer_id: AtomicU32,
    audio_track_sid: Arc<Mutex<Option<String>>>,
    cam_track_sid: Arc<Mutex<Option<String>>>,
    desired_mic_muted: AtomicBool,
    desired_camera_muted: AtomicBool,
    cam_video_mid: Arc<Mutex<Option<String>>>,
    screen_video_track: Arc<Mutex<Option<(LiveKitTrackInfo, String)>>>,
    screen_audio_track: Arc<Mutex<Option<(LiveKitTrackInfo, String)>>>,
    pending_pub_candidates: Arc<Mutex<Vec<String>>>,
    pending_sub_candidates: Arc<Mutex<Vec<String>>>,
    registry: Arc<RwLock<LiveKitTrackRegistry>>,
    inbound_media_tx: broadcast::Sender<WebRtcInboundSample>,
    inbound_data_tx: broadcast::Sender<LiveKitDataMessage>,
    keyframe_requested: Arc<AtomicBool>,
    screen_keyframe_requested: Arc<AtomicBool>,
    quality: Arc<AdaptiveVideoQuality>,
    negotiated_codec_tx: tokio::sync::watch::Sender<VideoCodec>,
    negotiated_simulcast_tx: tokio::sync::watch::Sender<Vec<String>>,
    sfu_subscribed_mask: Arc<AtomicU8>,
    e2ee: Option<conflux_media::SharedFrameCryptor>,
    extra_stun_urls: Vec<String>,
    extra_turn_servers: Vec<conflux_media::TurnServerConfig>,
    outbound_pump: ResilientOutboundPump,
    last_publish_params: Arc<Mutex<Option<PublishVideoParams>>>,
    last_screen_params: Arc<Mutex<Option<(String, u32, u32)>>>,
    last_screen_audio_name: Arc<Mutex<Option<String>>>,
    pub_ice_disc_since: Arc<Mutex<Option<std::time::Instant>>>,
    signal_task: tokio::task::JoinHandle<()>,
}

impl LiveKitSession {
    /// Connects to a LiveKit RTC endpoint in [`LiveKitSubscribeMode::Auto`] mode.
    pub async fn connect(ws_url: &str, token: &str, bind_addr: SocketAddr) -> CoreResult<Self> {
        Self::connect_with_mode(ws_url, token, bind_addr, LiveKitSubscribeMode::Auto).await
    }

    /// Connects to a LiveKit RTC endpoint with an explicit [`LiveKitSubscribeMode`] and starts the
    /// background Subscriber/Trickle ICE loop.
    pub async fn connect_with_mode(
        ws_url: &str,
        token: &str,
        bind_addr: SocketAddr,
        mode: LiveKitSubscribeMode,
    ) -> CoreResult<Self> {
        Self::connect_with_mode_and_ice(ws_url, token, bind_addr, mode, Vec::new(), Vec::new())
            .await
    }

    /// Connects to a LiveKit RTC endpoint with explicit extra STUN URLs and TURN relay configs
    /// (e.g. BBB 4.0 `/bigbluebutton/api/stuns` fallback servers merged with LiveKit `JoinResponse`).
    pub async fn connect_with_mode_and_ice(
        ws_url: &str,
        token: &str,
        bind_addr: SocketAddr,
        mode: LiveKitSubscribeMode,
        extra_stun_urls: Vec<String>,
        extra_turn_servers: Vec<conflux_media::TurnServerConfig>,
    ) -> CoreResult<Self> {
        let (lk_client, join_info, mut rx) =
            LiveKitClient::connect_with_options(ws_url, token, mode.auto_subscribe())
                .await
                .map_err(|e| CoreError::Media(e.to_string()))?;
        let client = Arc::new(lk_client);
        let subscriber: Arc<Mutex<Option<WebRtcHandle>>> = Arc::new(Mutex::new(None));
        let subscriber_closed = Arc::new(AtomicBool::new(false));
        let sub_fwd_task: Arc<std::sync::Mutex<Option<tokio::task::JoinHandle<()>>>> =
            Arc::new(std::sync::Mutex::new(None));
        let publisher: Arc<Mutex<Option<WebRtcHandle>>> = Arc::new(Mutex::new(None));
        let pending_pub_candidates: Arc<Mutex<Vec<String>>> = Arc::new(Mutex::new(Vec::new()));
        let pending_sub_candidates: Arc<Mutex<Vec<String>>> = Arc::new(Mutex::new(Vec::new()));
        let (inbound_media_tx, _) = broadcast::channel::<WebRtcInboundSample>(512);
        let (inbound_data_tx, _) = broadcast::channel::<LiveKitDataMessage>(128);
        let registry: Arc<RwLock<LiveKitTrackRegistry>> =
            Arc::new(RwLock::new(LiveKitTrackRegistry::default()));
        let cam_track_sid: Arc<Mutex<Option<String>>> = Arc::new(Mutex::new(None));
        let sfu_subscribed_mask = Arc::new(AtomicU8::new(SIMULCAST_MASK_ALL));
        let e2ee = conflux_media::global_frame_cryptor(conflux_media::LIVEKIT_E2EE_SALT);
        let e2ee_sub = e2ee.clone();

        let initial_sub_requests = registry.write().await.hydrate_from_join(&join_info, mode);
        for (psid, sids) in initial_sub_requests {
            if let Err(e) = client.update_subscription(&psid, sids.clone(), true).await {
                warn!(
                    participant_sid = %psid,
                    error = %e,
                    "Initial LiveKit selective update_subscription failed; rolling back for retry"
                );
                registry.write().await.rollback_subscribed_tracks(&sids);
            }
        }

        let client_bg = Arc::clone(&client);
        let sub_bg = Arc::clone(&subscriber);
        let sub_closed_bg = Arc::clone(&subscriber_closed);
        let sub_fwd_bg = Arc::clone(&sub_fwd_task);
        let pub_bg = Arc::clone(&publisher);
        let pending_pub_bg = Arc::clone(&pending_pub_candidates);
        let pending_sub_bg = Arc::clone(&pending_sub_candidates);
        let inbound_tx_bg = inbound_media_tx.clone();
        let inbound_data_bg = inbound_data_tx.clone();
        let registry_bg = Arc::clone(&registry);
        let label_version = Arc::new(AtomicU64::new(0));
        let cam_sid_bg = Arc::clone(&cam_track_sid);
        let sfu_mask_bg = Arc::clone(&sfu_subscribed_mask);
        let mut sub_turn_servers: Vec<conflux_media::TurnServerConfig> = join_info
            .ice_servers
            .iter()
            .flat_map(|s| {
                s.urls.iter().filter_map(|u| {
                    conflux_media::TurnServerConfig::parse_ice_url(u, &s.username, &s.credential)
                })
            })
            .collect();
        sub_turn_servers.extend(extra_turn_servers.iter().cloned());
        let mut sub_stun_urls: Vec<String> = join_info
            .ice_servers
            .iter()
            .flat_map(|s| s.urls.iter())
            .filter(|u| {
                let low = u.trim().to_ascii_lowercase();
                low.starts_with("stun:") || low.starts_with("stuns:")
            })
            .cloned()
            .collect();
        sub_stun_urls.extend(extra_stun_urls.iter().cloned());
        let sub_stun_servers = resolve_stun_urls(&sub_stun_urls).await;
        let local_sid_bg = join_info.local_sid.clone();
        let local_identity_bg = join_info.local_identity.clone();
        let signal_task = tokio::spawn(async move {
            loop {
                let ev = match rx.recv().await {
                    Ok(ev) => ev,
                    Err(broadcast::error::RecvError::Lagged(skipped)) => {
                        warn!(skipped, "LiveKit session signal receiver lagged");
                        continue;
                    }
                    Err(broadcast::error::RecvError::Closed) => break,
                };
                match ev {
                    LiveKitEvent::ParticipantUpdated(p) => {
                        let outcome = registry_bg.write().await.apply_participant_updated(
                            &p,
                            &local_sid_bg,
                            &local_identity_bg,
                            mode,
                        );
                        label_version.fetch_add(1, Ordering::Release);
                        for mid in outcome.video_ended {
                            let _ = inbound_tx_bg.send(WebRtcInboundSample::video_ended(mid));
                        }
                        for mid in outcome.audio_ended {
                            let _ = inbound_tx_bg.send(WebRtcInboundSample::audio_ended(mid));
                        }
                        if !outcome.tracks_to_subscribe.is_empty() {
                            let sids = outcome.tracks_to_subscribe;
                            if let Err(e) = client_bg
                                .update_subscription(&p.sid, sids.clone(), true)
                                .await
                            {
                                warn!(
                                    participant_sid = %p.sid,
                                    error = %e,
                                    "LiveKit selective update_subscription failed; rolling back for retry"
                                );
                                registry_bg.write().await.rollback_subscribed_tracks(&sids);
                            }
                        }
                    }
                    LiveKitEvent::ParticipantLeft { sid } => {
                        let (video_ended, audio_ended) =
                            registry_bg.write().await.apply_participant_left(&sid);
                        label_version.fetch_add(1, Ordering::Release);
                        for mid in video_ended {
                            let _ = inbound_tx_bg.send(WebRtcInboundSample::video_ended(mid));
                        }
                        for mid in audio_ended {
                            let _ = inbound_tx_bg.send(WebRtcInboundSample::audio_ended(mid));
                        }
                    }
                    LiveKitEvent::OfferReceived { sdp, id } => {
                        let (parsed_video, inactive_video, parsed_audio, inactive_audio) =
                            parse_livekit_mids(&sdp);
                        let parsed_v_mids: HashSet<String> =
                            parsed_video.iter().map(|(m, _)| m.clone()).collect();
                        let parsed_a_mids: HashSet<String> =
                            parsed_audio.iter().map(|(m, _)| m.clone()).collect();
                        let offer_outcome = registry_bg.write().await.apply_offer_mids(
                            parsed_video,
                            inactive_video,
                            parsed_audio,
                            inactive_audio,
                        );
                        label_version.fetch_add(1, Ordering::Release);
                        for mid in offer_outcome.video_ended {
                            let _ = inbound_tx_bg.send(WebRtcInboundSample::video_ended(mid));
                        }
                        for mid in offer_outcome.audio_ended {
                            let _ = inbound_tx_bg.send(WebRtcInboundSample::audio_ended(mid));
                        }

                        // Attempt in-place reoffer if a Subscriber PC already exists; drop the
                        // subscriber mutex BEFORE any network STUN/TURN offer acceptance so
                        // concurrent trickle ICE candidates and `close()` are never blocked.
                        let mut recreated_sub = false;
                        let reoffer_attempt = {
                            let mut guard = sub_bg.lock().await;
                            if let Some(existing) = guard.as_ref() {
                                match existing.accept_reoffer(&sdp).await {
                                    Ok(ans) => Some(Ok(ans)),
                                    Err(e) => {
                                        warn!(
                                            error = %e,
                                            "LiveKit Subscriber accept_reoffer failed; recreating fresh Subscriber PeerConnection"
                                        );
                                        if let Some(old_fwd) = sub_fwd_bg
                                            .lock()
                                            .unwrap_or_else(|e| e.into_inner())
                                            .take()
                                        {
                                            old_fwd.abort();
                                        }
                                        if let Some(old) = guard.take() {
                                            old.stop();
                                        }
                                        recreated_sub = true;
                                        None
                                    }
                                }
                            } else {
                                None
                            }
                        };
                        if recreated_sub {
                            // Abort the old forwarder BEFORE emitting video_ended/audio_ended so
                            // buffered frames from the previous Subscriber PC cannot resurrect tiles.
                            if let Some(old_fwd) =
                                sub_fwd_bg.lock().unwrap_or_else(|e| e.into_inner()).take()
                            {
                                old_fwd.abort();
                            }
                            let (stale_v, stale_a) = registry_bg
                                .write()
                                .await
                                .prune_stale_after_sub_recreate(&parsed_v_mids, &parsed_a_mids);
                            for mid in stale_v {
                                let _ = inbound_tx_bg.send(WebRtcInboundSample::video_ended(mid));
                            }
                            for mid in stale_a {
                                let _ = inbound_tx_bg.send(WebRtcInboundSample::audio_ended(mid));
                            }
                        }
                        let answer_res = if let Some(res) = reoffer_attempt {
                            res
                        } else {
                            // Network ICE/STUN/TURN negotiation runs with ZERO locks held!
                            match WebRtcPeer::accept_offer_with_ice_and_e2ee(
                                &sdp,
                                bind_addr,
                                false,
                                None,
                                None,
                                &sub_stun_servers,
                                &sub_turn_servers,
                                e2ee_sub.clone(),
                            )
                            .await
                            {
                                Ok((peer, ans)) => {
                                    let mut handle = peer.start();
                                    let mut sub_rx = std::mem::replace(
                                        &mut handle.inbound_rx,
                                        mpsc::channel(1).1,
                                    );
                                    let mut sub_data_rx = std::mem::replace(
                                        &mut handle.inbound_data_rx,
                                        mpsc::channel(1).1,
                                    );
                                    let fwd_tx = inbound_tx_bg.clone();
                                    let fwd_data_tx = inbound_data_bg.clone();
                                    let reg_fwd = Arc::clone(&registry_bg);
                                    let lbl_ver_fwd = Arc::clone(&label_version);
                                    let fwd_handle = tokio::spawn(async move {
                                        // Task-local label cache keyed by `mid` avoids contending
                                        // on `registry_bg.read().await` on every video frame;
                                        // invalidated automatically when `label_version` bumps.
                                        let mut label_cache: HashMap<String, Option<String>> =
                                            HashMap::new();
                                        let mut cached_ver = u64::MAX;
                                        let mut dc_open = true;
                                        loop {
                                            tokio::select! {
                                                maybe_sample = sub_rx.recv() => {
                                                    let Some(mut sample) = maybe_sample else {
                                                        break;
                                                    };
                                                    if sample.kind
                                                        != conflux_media::webrtc::WebRtcMediaKind::Audio
                                                        && sample.label.is_none()
                                                    {
                                                        let ver = lbl_ver_fwd.load(Ordering::Acquire);
                                                        if ver != cached_ver {
                                                            label_cache.clear();
                                                            cached_ver = ver;
                                                        }
                                                        if let Some(lbl_opt) =
                                                            label_cache.get(&sample.mid)
                                                        {
                                                            sample.label = lbl_opt.clone();
                                                        } else {
                                                            let lbl_opt = reg_fwd
                                                                .read()
                                                                .await
                                                                .mid_label(&sample.mid);
                                                            if label_cache.len() >= 256 {
                                                                label_cache.clear();
                                                            }
                                                            label_cache.insert(
                                                                sample.mid.clone(),
                                                                lbl_opt.clone(),
                                                            );
                                                            sample.label = lbl_opt;
                                                        }
                                                    }
                                                    let _ = fwd_tx.send(sample);
                                                }
                                                maybe_dc = sub_data_rx.recv(), if dc_open => {
                                                    match maybe_dc {
                                                        Some(dc) => {
                                                            if let Some(parsed) =
                                                                decode_livekit_data_packet(&dc.data)
                                                            {
                                                                let _ = fwd_data_tx.send(parsed);
                                                            }
                                                        }
                                                        None => dc_open = false,
                                                    }
                                                }
                                            }
                                        }
                                    });
                                    let queued = {
                                        let mut q = pending_sub_bg.lock().await;
                                        std::mem::take(&mut *q)
                                    };
                                    for cand in queued {
                                        let _ = handle.add_remote_candidate(cand).await;
                                    }
                                    let mut guard = sub_bg.lock().await;
                                    if sub_closed_bg.load(Ordering::Acquire) {
                                        drop(guard);
                                        fwd_handle.abort();
                                        handle.stop();
                                        continue;
                                    }
                                    if let Ok(mut slot) = sub_fwd_bg.lock()
                                        && let Some(prev) = slot.replace(fwd_handle)
                                    {
                                        prev.abort();
                                    }
                                    if let Some(prev_sub) = guard.replace(handle) {
                                        prev_sub.stop();
                                    }
                                    Ok(ans)
                                }
                                Err(e) => Err(e),
                            }
                        };
                        match answer_res {
                            Ok(answer_sdp) => {
                                info!(
                                    offer_id = id,
                                    "Sending str0m SDP Answer to LiveKit Subscriber"
                                );
                                if let Err(e) = client_bg.send_answer(&answer_sdp, id).await {
                                    warn!(error = %e, "Failed to send LiveKit Subscriber Answer");
                                } else if !offer_outcome.newly_added_video.is_empty() {
                                    // Snapshot desired viewports under a brief read lock before network I/O.
                                    let settings_batch: Vec<(String, LiveKitTrackSettings)> = {
                                        let reg = registry_bg.read().await;
                                        offer_outcome
                                            .newly_added_video
                                            .into_iter()
                                            .map(|(mid, track_sid)| {
                                                let s = if let Some((w, h, vis, prio)) =
                                                    reg.desired_viewport(&mid)
                                                {
                                                    build_track_settings(track_sid, w, h, vis, prio)
                                                } else {
                                                    build_track_settings(
                                                        track_sid, 1280, 720, true, 0,
                                                    )
                                                };
                                                (mid, s)
                                            })
                                            .collect()
                                    };
                                    for (mid, settings) in settings_batch {
                                        if let Err(e) =
                                            client_bg.update_track_settings(&settings).await
                                        {
                                            debug!(
                                                error = %e,
                                                %mid,
                                                "Initial Adaptive Stream UpdateTrackSettings failed"
                                            );
                                        }
                                    }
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
                        if candidate.is_empty() {
                            continue;
                        }
                        debug!(?target, %candidate, is_final, "Received LiveKit trickle ICE candidate");
                        let (slot, pending) = match target {
                            LiveKitTarget::Subscriber => (&sub_bg, &pending_sub_bg),
                            LiveKitTarget::Publisher => (&pub_bg, &pending_pub_bg),
                        };
                        if let Some(handle) = slot.lock().await.as_ref() {
                            let _ = handle.add_remote_candidate(candidate).await;
                        } else {
                            let mut q = pending.lock().await;
                            if q.len() >= MAX_PENDING_TRICKLE_CANDIDATES {
                                q.remove(0);
                            }
                            q.push(candidate);
                        }
                    }
                    LiveKitEvent::SubscribedQualityUpdated {
                        track_sid,
                        subscribed_qualities,
                    } => {
                        let is_our_cam =
                            cam_sid_bg.lock().await.as_deref() == Some(track_sid.as_str());
                        if is_our_cam && !subscribed_qualities.is_empty() {
                            let mut next_mask = 0u8;
                            for (q, enabled) in &subscribed_qualities {
                                if *enabled {
                                    match q {
                                        LiveKitVideoQuality::Low => next_mask |= SIMULCAST_MASK_Q,
                                        LiveKitVideoQuality::Medium => {
                                            next_mask |= SIMULCAST_MASK_H;
                                        }
                                        LiveKitVideoQuality::High => next_mask |= SIMULCAST_MASK_F,
                                        LiveKitVideoQuality::Off => {}
                                    }
                                }
                            }
                            let prev_mask = sfu_mask_bg.swap(next_mask, Ordering::Relaxed);
                            if prev_mask != next_mask {
                                info!(
                                    %track_sid,
                                    prev_mask,
                                    next_mask,
                                    ?subscribed_qualities,
                                    "LiveKit SubscribedQualityUpdate updated outbound simulcast layer mask"
                                );
                            }
                        }
                    }
                    LiveKitEvent::Reconnected { full_rejoin } => {
                        if full_rejoin {
                            if let Some(old_fwd) =
                                sub_fwd_bg.lock().unwrap_or_else(|e| e.into_inner()).take()
                            {
                                old_fwd.abort();
                            }
                            if let Some(old_sub) = sub_bg.lock().await.take() {
                                old_sub.stop();
                            }
                            pending_sub_bg.lock().await.clear();
                            let (stale_v, stale_a) =
                                registry_bg.write().await.clear_on_full_rejoin();
                            label_version.fetch_add(1, Ordering::Release);
                            for mid in stale_v {
                                let _ = inbound_tx_bg.send(WebRtcInboundSample::video_ended(mid));
                            }
                            for mid in stale_a {
                                let _ = inbound_tx_bg.send(WebRtcInboundSample::audio_ended(mid));
                            }
                        }
                    }
                    LiveKitEvent::Disconnected { reason } => {
                        debug!(%reason, "LiveKit session disconnected");
                        pending_pub_bg.lock().await.clear();
                        pending_sub_bg.lock().await.clear();
                        break;
                    }
                    _ => {}
                }
            }
        });

        let (negotiated_codec_tx, _) = tokio::sync::watch::channel(VideoCodec::Vp8);
        let (negotiated_simulcast_tx, _) = tokio::sync::watch::channel(Vec::new());
        let outbound_pump = ResilientOutboundPump::spawn(None);
        let initial_can_publish = join_info.can_publish;
        Ok(Self {
            client,
            join_info,
            can_publish_live: AtomicBool::new(initial_can_publish),
            subscriber,
            subscriber_closed,
            sub_fwd_task,
            publisher,
            rebuild_lock: Mutex::new(()),
            pub_offer_id: AtomicU32::new(1),
            audio_track_sid: Arc::new(Mutex::new(None)),
            cam_track_sid,
            desired_mic_muted: AtomicBool::new(false),
            desired_camera_muted: AtomicBool::new(false),
            cam_video_mid: Arc::new(Mutex::new(None)),
            screen_video_track: Arc::new(Mutex::new(None)),
            screen_audio_track: Arc::new(Mutex::new(None)),
            pending_pub_candidates,
            pending_sub_candidates,
            registry,
            inbound_media_tx,
            inbound_data_tx,
            keyframe_requested: Arc::new(AtomicBool::new(false)),
            screen_keyframe_requested: Arc::new(AtomicBool::new(false)),
            quality: Arc::new(AdaptiveVideoQuality::new(
                AdaptiveBitrateConfig::webrtc_camera(),
            )),
            negotiated_codec_tx,
            negotiated_simulcast_tx,
            sfu_subscribed_mask,
            e2ee,
            extra_stun_urls,
            extra_turn_servers,
            outbound_pump,
            last_publish_params: Arc::new(Mutex::new(None)),
            last_screen_params: Arc::new(Mutex::new(None)),
            last_screen_audio_name: Arc::new(Mutex::new(None)),
            pub_ice_disc_since: Arc::new(Mutex::new(None)),
            signal_task,
        })
    }

    /// Returns live counts of all internal tracking maps/queues for churn-leak verification.
    pub async fn debug_state_counts(&self) -> LiveKitSessionStateCounts {
        let pending_pub = self.pending_pub_candidates.lock().await.len();
        let pending_sub = self.pending_sub_candidates.lock().await.len();
        self.registry.read().await.counts(pending_pub, pending_sub)
    }
}

impl Drop for LiveKitSession {
    fn drop(&mut self) {
        self.subscriber_closed.store(true, Ordering::Release);
        self.signal_task.abort();
        if let Ok(mut slot) = self.sub_fwd_task.lock()
            && let Some(h) = slot.take()
        {
            h.abort();
        }
    }
}

pub(super) async fn resolve_stun_urls(urls: &[String]) -> Vec<SocketAddr> {
    let mut out = Vec::new();
    for raw in urls {
        let no_query = raw.split('?').next().unwrap_or(raw).trim();
        let host_port = no_query
            .trim_start_matches("stuns:")
            .trim_start_matches("stun:")
            .trim_start_matches("//");
        if host_port.is_empty() {
            continue;
        }
        let (host, port) = if let Some(rest) = host_port.strip_prefix('[') {
            if let Some((h, tail)) = rest.split_once(']') {
                let p = tail
                    .strip_prefix(':')
                    .and_then(|s| s.parse::<u16>().ok())
                    .unwrap_or(3478);
                (h, p)
            } else {
                (host_port, 3478)
            }
        } else if host_port.matches(':').count() == 1 {
            if let Some((h, p_str)) = host_port.rsplit_once(':')
                && let Ok(p) = p_str.parse::<u16>()
            {
                (h, p)
            } else {
                (host_port, 3478)
            }
        } else {
            (host_port, 3478)
        };
        if let Ok(Ok(addrs)) = tokio::time::timeout(
            std::time::Duration::from_millis(800),
            tokio::net::lookup_host((host, port)),
        )
        .await
        {
            for a in addrs {
                if !out.contains(&a) {
                    out.push(a);
                }
            }
        }
    }
    out
}

fn build_track_settings(
    track_sid: String,
    width: u32,
    height: u32,
    visible: bool,
    priority: u32,
) -> LiveKitTrackSettings {
    let disabled = !visible || width == 0 || height == 0;
    let quality = LiveKitVideoQuality::for_viewport(width, height, visible);
    let fps = match quality {
        LiveKitVideoQuality::Off => 0,
        LiveKitVideoQuality::Low => 15,
        LiveKitVideoQuality::Medium => 24,
        LiveKitVideoQuality::High => 30,
    };
    LiveKitTrackSettings {
        track_sids: vec![track_sid],
        disabled,
        width: if disabled { 0 } else { width },
        height: if disabled { 0 } else { height },
        quality,
        fps,
        priority,
    }
}
