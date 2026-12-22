//! Shared pure-Rust LiveKit + `str0m` DTLS-SRTP media session.
//!
//! Used by both BigBlueButton 3.0+/4.0 (`bbb_backend`) and standalone LiveKit Meet
//! (`livekit_backend`) so both protocols share identical dual-PC WebRTC negotiation,
//! Trickle ICE buffering, and Opus/VP8 media transport.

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
use std::sync::atomic::{AtomicBool, AtomicU8, AtomicU32, Ordering};
use tokio::sync::{Mutex, RwLock, broadcast, mpsc};
use tracing::{debug, info, warn};

/// Maximum queued remote trickle ICE candidates retained per PeerConnection before SDP bind.
pub const MAX_PENDING_TRICKLE_CANDIDATES: usize = 128;

/// Cached `(width, height, visible, priority)` receive-side viewport preference for a remote video `mid`.
type ViewportSpec = (u32, u32, bool, u32);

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
    subscriber: Arc<Mutex<Option<WebRtcHandle>>>,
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
    track_labels: Arc<RwLock<HashMap<String, String>>>,
    participant_labels: Arc<RwLock<HashMap<String, String>>>,
    mid_labels: Arc<RwLock<HashMap<String, String>>>,
    track_to_mid: Arc<Mutex<HashMap<String, String>>>,
    mid_to_track_sid: Arc<Mutex<HashMap<String, String>>>,
    desired_viewports: Arc<Mutex<HashMap<String, ViewportSpec>>>,
    participant_video_tracks: Arc<Mutex<HashMap<String, HashSet<String>>>>,
    participant_audio_tracks: Arc<Mutex<HashMap<String, HashSet<String>>>>,
    inbound_media_tx: broadcast::Sender<WebRtcInboundSample>,
    inbound_data_tx: broadcast::Sender<LiveKitDataMessage>,
    keyframe_requested: Arc<AtomicBool>,
    screen_keyframe_requested: Arc<AtomicBool>,
    quality: Arc<AdaptiveVideoQuality>,
    negotiated_codec_tx: tokio::sync::watch::Sender<VideoCodec>,
    negotiated_simulcast_tx: tokio::sync::watch::Sender<Vec<String>>,
    sfu_subscribed_mask: Arc<AtomicU8>,
    e2ee: Option<conflux_media::SharedFrameCryptor>,
    outbound_pump: ResilientOutboundPump,
    last_publish_params: Arc<Mutex<Option<PublishVideoParams>>>,
    last_screen_params: Arc<Mutex<Option<(String, u32, u32)>>>,
    last_screen_audio_name: Arc<Mutex<Option<String>>>,
    pub_ice_disc_since: Arc<Mutex<Option<std::time::Instant>>>,
    signal_task: tokio::task::JoinHandle<()>,
}

impl LiveKitSession {
    /// Connects to a LiveKit RTC endpoint with `auto_subscribe = true` and starts the background
    /// Subscriber/Trickle ICE loop.
    pub async fn connect(ws_url: &str, token: &str, bind_addr: SocketAddr) -> CoreResult<Self> {
        Self::connect_with_options(ws_url, token, bind_addr, true).await
    }

    /// Connects to a LiveKit RTC endpoint with explicit `auto_subscribe` control (`false` matches
    /// official BBB 4.0 selective track subscription via `UpdateSubscription`) and starts the
    /// background Subscriber/Trickle ICE loop.
    pub async fn connect_with_options(
        ws_url: &str,
        token: &str,
        bind_addr: SocketAddr,
        auto_subscribe: bool,
    ) -> CoreResult<Self> {
        let (lk_client, join_info, mut rx) =
            LiveKitClient::connect_with_options(ws_url, token, auto_subscribe)
                .await
                .map_err(|e| CoreError::Media(e.to_string()))?;
        let client = Arc::new(lk_client);
        let subscriber: Arc<Mutex<Option<WebRtcHandle>>> = Arc::new(Mutex::new(None));
        let sub_fwd_task: Arc<std::sync::Mutex<Option<tokio::task::JoinHandle<()>>>> =
            Arc::new(std::sync::Mutex::new(None));
        let publisher: Arc<Mutex<Option<WebRtcHandle>>> = Arc::new(Mutex::new(None));
        let pending_pub_candidates: Arc<Mutex<Vec<String>>> = Arc::new(Mutex::new(Vec::new()));
        let pending_sub_candidates: Arc<Mutex<Vec<String>>> = Arc::new(Mutex::new(Vec::new()));
        let (inbound_media_tx, _) = broadcast::channel::<WebRtcInboundSample>(512);
        let (inbound_data_tx, _) = broadcast::channel::<LiveKitDataMessage>(128);
        let track_labels: Arc<RwLock<HashMap<String, String>>> =
            Arc::new(RwLock::new(HashMap::new()));
        let participant_labels: Arc<RwLock<HashMap<String, String>>> =
            Arc::new(RwLock::new(HashMap::new()));
        let mid_labels: Arc<RwLock<HashMap<String, String>>> =
            Arc::new(RwLock::new(HashMap::new()));
        let track_to_mid: Arc<Mutex<HashMap<String, String>>> =
            Arc::new(Mutex::new(HashMap::new()));
        let mid_to_track_sid: Arc<Mutex<HashMap<String, String>>> =
            Arc::new(Mutex::new(HashMap::new()));
        let desired_viewports: Arc<Mutex<HashMap<String, ViewportSpec>>> =
            Arc::new(Mutex::new(HashMap::new()));
        let participant_video_tracks: Arc<Mutex<HashMap<String, HashSet<String>>>> =
            Arc::new(Mutex::new(HashMap::new()));
        let participant_audio_tracks: Arc<Mutex<HashMap<String, HashSet<String>>>> =
            Arc::new(Mutex::new(HashMap::new()));
        let cam_track_sid: Arc<Mutex<Option<String>>> = Arc::new(Mutex::new(None));
        let sfu_subscribed_mask = Arc::new(AtomicU8::new(SIMULCAST_MASK_ALL));
        let e2ee = conflux_media::global_frame_cryptor(conflux_media::LIVEKIT_E2EE_SALT);
        let e2ee_sub = e2ee.clone();
        let muted_video_mids: Arc<Mutex<HashSet<String>>> = Arc::new(Mutex::new(HashSet::new()));
        let active_video_mids: Arc<Mutex<HashSet<String>>> = Arc::new(Mutex::new(HashSet::new()));
        let active_audio_mids: Arc<Mutex<HashSet<String>>> = Arc::new(Mutex::new(HashSet::new()));
        let mut initial_sub_requests: Vec<(String, Vec<String>)> = Vec::new();
        let subscribed_remote_tracks: Arc<Mutex<HashSet<String>>> =
            Arc::new(Mutex::new(HashSet::new()));
        {
            let mut tl = track_labels.write().await;
            let mut pl = participant_labels.write().await;
            let mut pvt = participant_video_tracks.lock().await;
            let mut pat = participant_audio_tracks.lock().await;
            let mut sub_set = subscribed_remote_tracks.lock().await;
            for p in &join_info.other_participants {
                let display_lbl = effective_participant_label(&p.name, &p.identity, &p.sid);
                pl.insert(p.sid.clone(), display_lbl.clone());
                let v_entry = pvt.entry(p.sid.clone()).or_default();
                let a_entry = pat.entry(p.sid.clone()).or_default();
                let mut to_sub = Vec::new();
                for t in &p.tracks {
                    let lbl = if t.source == LiveKitTrackSource::ScreenShare {
                        format!("{display_lbl} (Screen Share)")
                    } else {
                        display_lbl.clone()
                    };
                    tl.insert(t.sid.clone(), lbl);
                    match t.kind {
                        LiveKitTrackKind::Video => {
                            v_entry.insert(t.sid.clone());
                        }
                        LiveKitTrackKind::Audio => {
                            a_entry.insert(t.sid.clone());
                        }
                        _ => {}
                    }
                    if !auto_subscribe && !t.sid.is_empty() && sub_set.insert(t.sid.clone()) {
                        to_sub.push(t.sid.clone());
                    }
                }
                if !to_sub.is_empty() {
                    initial_sub_requests.push((p.sid.clone(), to_sub));
                }
            }
        }
        for (psid, sids) in initial_sub_requests {
            let _ = client.update_subscription(&psid, sids, true).await;
        }

        let client_bg = Arc::clone(&client);
        let sub_bg = Arc::clone(&subscriber);
        let sub_fwd_bg = Arc::clone(&sub_fwd_task);
        let pub_bg = Arc::clone(&publisher);
        let pending_pub_bg = Arc::clone(&pending_pub_candidates);
        let pending_sub_bg = Arc::clone(&pending_sub_candidates);
        let inbound_tx_bg = inbound_media_tx.clone();
        let inbound_data_bg = inbound_data_tx.clone();
        let track_labels_bg = Arc::clone(&track_labels);
        let participant_labels_bg = Arc::clone(&participant_labels);
        let mid_labels_bg = Arc::clone(&mid_labels);
        let track_to_mid_bg = Arc::clone(&track_to_mid);
        let mid_to_track_bg = Arc::clone(&mid_to_track_sid);
        let desired_vp_bg = Arc::clone(&desired_viewports);
        let pvt_bg = Arc::clone(&participant_video_tracks);
        let pat_bg = Arc::clone(&participant_audio_tracks);
        let cam_sid_bg = Arc::clone(&cam_track_sid);
        let sfu_mask_bg = Arc::clone(&sfu_subscribed_mask);
        let muted_mids_bg = Arc::clone(&muted_video_mids);
        let active_mids_bg = Arc::clone(&active_video_mids);
        let active_audio_bg = Arc::clone(&active_audio_mids);
        let sub_tracks_bg = Arc::clone(&subscribed_remote_tracks);
        let local_sid_bg = join_info.local_sid.clone();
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
                        let mut video_ended_to_emit: Vec<String> = Vec::new();
                        let mut audio_ended_to_emit: Vec<String> = Vec::new();
                        let mut newly_published_remote: Vec<String> = Vec::new();
                        let is_remote = p.sid != local_sid_bg;
                        {
                            let mut tl = track_labels_bg.write().await;
                            let mut pl = participant_labels_bg.write().await;
                            let mut ml = mid_labels_bg.write().await;
                            let mut t2m = track_to_mid_bg.lock().await;
                            let mut m2t = mid_to_track_bg.lock().await;
                            let mut dvp = desired_vp_bg.lock().await;
                            let mut pvt = pvt_bg.lock().await;
                            let mut pat = pat_bg.lock().await;
                            let mut muted_mids = muted_mids_bg.lock().await;
                            let mut active_v = active_mids_bg.lock().await;
                            let mut active_a = active_audio_bg.lock().await;
                            let mut sub_set = sub_tracks_bg.lock().await;
                            let mut current_video_sids = HashSet::new();
                            let mut current_audio_sids = HashSet::new();
                            let display_lbl =
                                effective_participant_label(&p.name, &p.identity, &p.sid);
                            pl.insert(p.sid.clone(), display_lbl.clone());
                            for t in &p.tracks {
                                let lbl = if t.source == LiveKitTrackSource::ScreenShare {
                                    format!("{display_lbl} (Screen Share)")
                                } else {
                                    display_lbl.clone()
                                };
                                tl.insert(t.sid.clone(), lbl.clone());
                                if let Some(mid) = t2m.get(&t.sid) {
                                    ml.insert(mid.clone(), lbl);
                                }
                                if !auto_subscribe
                                    && is_remote
                                    && !t.sid.is_empty()
                                    && sub_set.insert(t.sid.clone())
                                {
                                    newly_published_remote.push(t.sid.clone());
                                }
                                match t.kind {
                                    LiveKitTrackKind::Video => {
                                        current_video_sids.insert(t.sid.clone());
                                        if let Some(mid) = t2m.get(&t.sid) {
                                            if t.muted {
                                                if muted_mids.insert(mid.clone()) {
                                                    video_ended_to_emit.push(mid.clone());
                                                }
                                            } else {
                                                muted_mids.remove(mid);
                                            }
                                        }
                                    }
                                    LiveKitTrackKind::Audio => {
                                        current_audio_sids.insert(t.sid.clone());
                                    }
                                    _ => {}
                                }
                            }
                            if let Some(prev_sids) =
                                pvt.insert(p.sid.clone(), current_video_sids.clone())
                            {
                                for removed_sid in prev_sids.difference(&current_video_sids) {
                                    sub_set.remove(removed_sid);
                                    tl.remove(removed_sid);
                                    if let Some(mid) = t2m.remove(removed_sid) {
                                        active_v.remove(&mid);
                                        m2t.remove(&mid);
                                        dvp.remove(&mid);
                                        ml.remove(&mid);
                                        muted_mids.remove(&mid);
                                        video_ended_to_emit.push(mid);
                                    }
                                }
                            }
                            if let Some(prev_audio_sids) =
                                pat.insert(p.sid.clone(), current_audio_sids.clone())
                            {
                                for removed_sid in prev_audio_sids.difference(&current_audio_sids) {
                                    sub_set.remove(removed_sid);
                                    tl.remove(removed_sid);
                                    if let Some(mid) = t2m.remove(removed_sid) {
                                        active_a.remove(&mid);
                                        m2t.remove(&mid);
                                        ml.remove(&mid);
                                        audio_ended_to_emit.push(mid);
                                    }
                                }
                            }
                        }
                        for mid in video_ended_to_emit {
                            let _ = inbound_tx_bg.send(WebRtcInboundSample::video_ended(mid));
                        }
                        for mid in audio_ended_to_emit {
                            let _ = inbound_tx_bg.send(WebRtcInboundSample::audio_ended(mid));
                        }
                        if !newly_published_remote.is_empty() {
                            let _ = client_bg
                                .update_subscription(&p.sid, newly_published_remote, true)
                                .await;
                        }
                    }
                    LiveKitEvent::ParticipantLeft { sid } => {
                        let mut video_ended_to_emit: Vec<String> = Vec::new();
                        let mut audio_ended_to_emit: Vec<String> = Vec::new();
                        {
                            let mut tl = track_labels_bg.write().await;
                            let mut ml = mid_labels_bg.write().await;
                            let mut t2m = track_to_mid_bg.lock().await;
                            let mut m2t = mid_to_track_bg.lock().await;
                            let mut dvp = desired_vp_bg.lock().await;
                            let mut pvt = pvt_bg.lock().await;
                            let mut pat = pat_bg.lock().await;
                            let mut muted_mids = muted_mids_bg.lock().await;
                            let mut active_v = active_mids_bg.lock().await;
                            let mut active_a = active_audio_bg.lock().await;
                            let mut sub_set = sub_tracks_bg.lock().await;
                            if let Some(sids) = pvt.remove(&sid) {
                                for track_sid in sids {
                                    sub_set.remove(&track_sid);
                                    tl.remove(&track_sid);
                                    if let Some(mid) = t2m.remove(&track_sid) {
                                        active_v.remove(&mid);
                                        m2t.remove(&mid);
                                        dvp.remove(&mid);
                                        ml.remove(&mid);
                                        muted_mids.remove(&mid);
                                        video_ended_to_emit.push(mid);
                                    }
                                }
                            }
                            if let Some(audio_sids) = pat.remove(&sid) {
                                for track_sid in audio_sids {
                                    sub_set.remove(&track_sid);
                                    tl.remove(&track_sid);
                                    if let Some(mid) = t2m.remove(&track_sid) {
                                        active_a.remove(&mid);
                                        m2t.remove(&mid);
                                        ml.remove(&mid);
                                        audio_ended_to_emit.push(mid);
                                    }
                                }
                            }
                        }
                        for mid in video_ended_to_emit {
                            let _ = inbound_tx_bg.send(WebRtcInboundSample::video_ended(mid));
                        }
                        for mid in audio_ended_to_emit {
                            let _ = inbound_tx_bg.send(WebRtcInboundSample::audio_ended(mid));
                        }
                    }
                    LiveKitEvent::OfferReceived { sdp, id } => {
                        // Parse active & inactive video AND audio mids from LiveKit's Subscriber SDP offer
                        let (parsed_video, inactive_video, parsed_audio, inactive_audio) =
                            parse_livekit_mids(&sdp);
                        let parsed_v_mids: std::collections::HashSet<String> =
                            parsed_video.iter().map(|(m, _)| m.clone()).collect();
                        let parsed_a_mids: std::collections::HashSet<String> =
                            parsed_audio.iter().map(|(m, _)| m.clone()).collect();
                        let mut newly_added_tracks: Vec<(String, String)> = Vec::new();
                        {
                            let tl = track_labels_bg.read().await;
                            let mut ml = mid_labels_bg.write().await;
                            let mut t2m = track_to_mid_bg.lock().await;
                            let mut m2t = mid_to_track_bg.lock().await;
                            let mut dvp = desired_vp_bg.lock().await;
                            let mut muted_mids = muted_mids_bg.lock().await;
                            let mut active_v = active_mids_bg.lock().await;
                            let mut active_a = active_audio_bg.lock().await;
                            for (mid, track_id) in parsed_video {
                                // If an existing mid is reassigned to a different track_id, emit
                                // `video_ended` first so the UI recreates the tile with the new label.
                                if let Some(prev_tid) = m2t.get(&mid)
                                    && prev_tid != &track_id
                                    && active_v.contains(&mid)
                                {
                                    ml.remove(&mid);
                                    dvp.remove(&mid);
                                    muted_mids.remove(&mid);
                                    let _ = inbound_tx_bg
                                        .send(WebRtcInboundSample::video_ended(mid.clone()));
                                }
                                let is_new = active_v.insert(mid.clone());
                                t2m.insert(track_id.clone(), mid.clone());
                                m2t.insert(mid.clone(), track_id.clone());
                                if is_new {
                                    newly_added_tracks.push((mid.clone(), track_id.clone()));
                                }
                                if let Some(lbl) = tl.get(&track_id) {
                                    ml.insert(mid, lbl.clone());
                                }
                            }
                            for (mid, track_id) in parsed_audio {
                                if let Some(prev_tid) = m2t.get(&mid)
                                    && prev_tid != &track_id
                                    && active_a.contains(&mid)
                                {
                                    ml.remove(&mid);
                                    let _ = inbound_tx_bg
                                        .send(WebRtcInboundSample::audio_ended(mid.clone()));
                                }
                                active_a.insert(mid.clone());
                                t2m.insert(track_id.clone(), mid.clone());
                                m2t.insert(mid.clone(), track_id.clone());
                                if let Some(lbl) = tl.get(&track_id) {
                                    ml.insert(mid, lbl.clone());
                                }
                            }
                            for ended_mid in inactive_video {
                                if active_v.remove(&ended_mid) {
                                    ml.remove(&ended_mid);
                                    m2t.remove(&ended_mid);
                                    dvp.remove(&ended_mid);
                                    muted_mids.remove(&ended_mid);
                                    t2m.retain(|_, m| m != &ended_mid);
                                    let _ = inbound_tx_bg
                                        .send(WebRtcInboundSample::video_ended(ended_mid));
                                }
                            }
                            for ended_mid in inactive_audio {
                                if active_a.remove(&ended_mid) {
                                    ml.remove(&ended_mid);
                                    m2t.remove(&ended_mid);
                                    t2m.retain(|_, m| m != &ended_mid);
                                    let _ = inbound_tx_bg
                                        .send(WebRtcInboundSample::audio_ended(ended_mid));
                                }
                            }
                        }

                        let mut guard = sub_bg.lock().await;
                        let mut recreated_sub = false;
                        let reoffer_attempt = if let Some(existing) = guard.as_ref() {
                            match existing.accept_reoffer(&sdp).await {
                                Ok(ans) => Some(Ok(ans)),
                                Err(e) => {
                                    warn!(
                                        error = %e,
                                        "LiveKit Subscriber accept_reoffer failed; recreating fresh Subscriber PeerConnection"
                                    );
                                    if let Some(old) = guard.take() {
                                        old.stop();
                                    }
                                    recreated_sub = true;
                                    None
                                }
                            }
                        } else {
                            None
                        };
                        if recreated_sub {
                            // Emit ended tombstones for any stale mids absent from the fresh Subscriber offer.
                            let mut ml = mid_labels_bg.write().await;
                            let mut t2m = track_to_mid_bg.lock().await;
                            let mut m2t = mid_to_track_bg.lock().await;
                            let mut dvp = desired_vp_bg.lock().await;
                            let mut muted_mids = muted_mids_bg.lock().await;
                            let mut active_v = active_mids_bg.lock().await;
                            let mut active_a = active_audio_bg.lock().await;
                            let stale_v: Vec<String> = active_v
                                .iter()
                                .filter(|m| !parsed_v_mids.contains(*m))
                                .cloned()
                                .collect();
                            for mid in stale_v {
                                active_v.remove(&mid);
                                ml.remove(&mid);
                                m2t.remove(&mid);
                                dvp.remove(&mid);
                                muted_mids.remove(&mid);
                                t2m.retain(|_, m| m != &mid);
                                let _ = inbound_tx_bg.send(WebRtcInboundSample::video_ended(mid));
                            }
                            let stale_a: Vec<String> = active_a
                                .iter()
                                .filter(|m| !parsed_a_mids.contains(*m))
                                .cloned()
                                .collect();
                            for mid in stale_a {
                                active_a.remove(&mid);
                                ml.remove(&mid);
                                m2t.remove(&mid);
                                t2m.retain(|_, m| m != &mid);
                                let _ = inbound_tx_bg.send(WebRtcInboundSample::audio_ended(mid));
                            }
                        }
                        let answer_res = if let Some(res) = reoffer_attempt {
                            res
                        } else {
                            match WebRtcPeer::accept_offer_with_ice_and_e2ee(
                                &sdp,
                                bind_addr,
                                false,
                                None,
                                None,
                                &[],
                                &[],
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
                                    let ml_fwd = Arc::clone(&mid_labels_bg);
                                    let fwd_handle = tokio::spawn(async move {
                                        loop {
                                            tokio::select! {
                                                maybe_sample = sub_rx.recv() => {
                                                    let Some(mut sample) = maybe_sample else {
                                                        break;
                                                    };
                                                    if sample.kind
                                                        != conflux_media::webrtc::WebRtcMediaKind::Audio
                                                        && sample.label.is_none()
                                                        && let Some(lbl) =
                                                            ml_fwd.read().await.get(&sample.mid)
                                                    {
                                                        sample.label = Some(lbl.clone());
                                                    }
                                                    let _ = fwd_tx.send(sample);
                                                }
                                                maybe_dc = sub_data_rx.recv() => {
                                                    if let Some(dc) = maybe_dc
                                                        && let Some(parsed) =
                                                            decode_livekit_data_packet(&dc.data)
                                                    {
                                                        let _ = fwd_data_tx.send(parsed);
                                                    }
                                                }
                                            }
                                        }
                                    });
                                    if let Ok(mut slot) = sub_fwd_bg.lock()
                                        && let Some(prev) = slot.replace(fwd_handle)
                                    {
                                        prev.abort();
                                    }
                                    let queued = {
                                        let mut q = pending_sub_bg.lock().await;
                                        std::mem::take(&mut *q)
                                    };
                                    for cand in queued {
                                        let _ = handle.add_remote_candidate(cand).await;
                                    }
                                    *guard = Some(handle);
                                    Ok(ans)
                                }
                                Err(e) => Err(e),
                            }
                        };
                        drop(guard);
                        match answer_res {
                            Ok(answer_sdp) => {
                                info!(
                                    offer_id = id,
                                    "Sending str0m SDP Answer to LiveKit Subscriber"
                                );
                                if let Err(e) = client_bg.send_answer(&answer_sdp, id).await {
                                    warn!(error = %e, "Failed to send LiveKit Subscriber Answer");
                                } else if !newly_added_tracks.is_empty() {
                                    // With `adaptive_stream=1`, LiveKit starts subscribed video tracks
                                    // waiting for initial viewport dimensions. Send any UI-reported
                                    // viewport immediately, or default to unpaused 1280x720 HIGH until
                                    // the UI layout narrows individual tiles (e.g. filmstrip thumbnails).
                                    let dvp = desired_vp_bg.lock().await.clone();
                                    for (mid, track_sid) in newly_added_tracks {
                                        let settings =
                                            if let Some(&(w, h, vis, prio)) = dvp.get(&mid) {
                                                build_track_settings(track_sid, w, h, vis, prio)
                                            } else {
                                                build_track_settings(track_sid, 1280, 720, true, 0)
                                            };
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
                            if let Some(old_sub) = sub_bg.lock().await.take() {
                                old_sub.stop();
                            }
                            pending_sub_bg.lock().await.clear();
                            let stale_v: Vec<String> =
                                active_mids_bg.lock().await.drain().collect();
                            let stale_a: Vec<String> =
                                active_audio_bg.lock().await.drain().collect();
                            mid_labels_bg.write().await.clear();
                            track_to_mid_bg.lock().await.clear();
                            mid_to_track_bg.lock().await.clear();
                            desired_vp_bg.lock().await.clear();
                            muted_mids_bg.lock().await.clear();
                            sub_tracks_bg.lock().await.clear();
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
        Ok(Self {
            client,
            join_info,
            subscriber,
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
            track_labels,
            participant_labels,
            mid_labels,
            track_to_mid,
            mid_to_track_sid,
            desired_viewports,
            participant_video_tracks,
            participant_audio_tracks,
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
            outbound_pump,
            last_publish_params: Arc::new(Mutex::new(None)),
            last_screen_params: Arc::new(Mutex::new(None)),
            last_screen_audio_name: Arc::new(Mutex::new(None)),
            pub_ice_disc_since: Arc::new(Mutex::new(None)),
            signal_task,
        })
    }
}

impl Drop for LiveKitSession {
    fn drop(&mut self) {
        self.signal_task.abort();
        if let Ok(mut slot) = self.sub_fwd_task.lock()
            && let Some(h) = slot.take()
        {
            h.abort();
        }
    }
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

/// Snapshot of internal map sizes for memory-leak / churn regression testing.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct LiveKitSessionStateCounts {
    pub track_labels: usize,
    pub mid_labels: usize,
    pub track_to_mid: usize,
    pub mid_to_track_sid: usize,
    pub desired_viewports: usize,
    pub participant_video_tracks: usize,
    pub participant_audio_tracks: usize,
    pub pending_pub_candidates: usize,
    pub pending_sub_candidates: usize,
}

impl LiveKitSession {
    /// Returns live counts of all internal tracking maps/queues for churn-leak verification.
    pub async fn debug_state_counts(&self) -> LiveKitSessionStateCounts {
        LiveKitSessionStateCounts {
            track_labels: self.track_labels.read().await.len(),
            mid_labels: self.mid_labels.read().await.len(),
            track_to_mid: self.track_to_mid.lock().await.len(),
            mid_to_track_sid: self.mid_to_track_sid.lock().await.len(),
            desired_viewports: self.desired_viewports.lock().await.len(),
            participant_video_tracks: self.participant_video_tracks.lock().await.len(),
            participant_audio_tracks: self.participant_audio_tracks.lock().await.len(),
            pending_pub_candidates: self.pending_pub_candidates.lock().await.len(),
            pending_sub_candidates: self.pending_sub_candidates.lock().await.len(),
        }
    }
}

/// Parses active `(mid, track_sid)` pairs and `a=inactive` `mid`s for BOTH video and audio
/// m-lines from a LiveKit Subscriber SDP offer.
#[allow(clippy::type_complexity)]
fn parse_livekit_mids(
    sdp: &str,
) -> (
    Vec<(String, String)>,
    Vec<String>,
    Vec<(String, String)>,
    Vec<String>,
) {
    let mut active_video = Vec::new();
    let mut inactive_video = Vec::new();
    let mut active_audio = Vec::new();
    let mut inactive_audio = Vec::new();
    #[derive(Clone, Copy, PartialEq, Eq)]
    enum SectionKind {
        None,
        Video,
        Audio,
    }
    let mut section = SectionKind::None;
    let mut cur_mid: Option<String> = None;
    let mut cur_track: Option<String> = None;
    let mut cur_inactive = false;

    let flush = |section: SectionKind,
                 cur_mid: &mut Option<String>,
                 cur_track: &mut Option<String>,
                 cur_inactive: &mut bool,
                 active_video: &mut Vec<(String, String)>,
                 inactive_video: &mut Vec<String>,
                 active_audio: &mut Vec<(String, String)>,
                 inactive_audio: &mut Vec<String>| {
        if let Some(mid) = cur_mid.take() {
            match section {
                SectionKind::Video => {
                    if *cur_inactive {
                        inactive_video.push(mid);
                    } else if let Some(tid) = cur_track.take() {
                        active_video.push((mid, tid));
                    }
                }
                SectionKind::Audio => {
                    if *cur_inactive {
                        inactive_audio.push(mid);
                    } else if let Some(tid) = cur_track.take() {
                        active_audio.push((mid, tid));
                    }
                }
                SectionKind::None => {}
            }
        }
        *cur_mid = None;
        *cur_track = None;
        *cur_inactive = false;
    };

    for raw in sdp.lines() {
        let line = raw.trim();
        if line.starts_with("m=") {
            flush(
                section,
                &mut cur_mid,
                &mut cur_track,
                &mut cur_inactive,
                &mut active_video,
                &mut inactive_video,
                &mut active_audio,
                &mut inactive_audio,
            );
            section = if line.starts_with("m=video ") {
                SectionKind::Video
            } else if line.starts_with("m=audio ") {
                SectionKind::Audio
            } else {
                SectionKind::None
            };
        } else if section != SectionKind::None {
            if let Some(m) = line.strip_prefix("a=mid:") {
                cur_mid = Some(m.trim().to_string());
            } else if let Some(msid) = line.strip_prefix("a=msid:") {
                if let Some(tid) = msid.split_whitespace().nth(1) {
                    cur_track = Some(tid.to_string());
                }
            } else if line == "a=inactive" {
                cur_inactive = true;
            }
        }
    }
    flush(
        section,
        &mut cur_mid,
        &mut cur_track,
        &mut cur_inactive,
        &mut active_video,
        &mut inactive_video,
        &mut active_audio,
        &mut inactive_audio,
    );
    (active_video, inactive_video, active_audio, inactive_audio)
}

fn effective_participant_label(name: &str, identity: &str, sid: &str) -> String {
    let n = name.trim();
    if !n.is_empty() {
        return n.to_string();
    }
    let id = identity.trim();
    if !id.is_empty() {
        return id.to_string();
    }
    sid.to_string()
}

mod controls;
mod publish;
#[cfg(test)]
mod tests;
