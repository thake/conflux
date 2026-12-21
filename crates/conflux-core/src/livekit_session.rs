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
    /// Connects to a LiveKit RTC endpoint and starts the background Subscriber/Trickle ICE loop.
    pub async fn connect(ws_url: &str, token: &str, bind_addr: SocketAddr) -> CoreResult<Self> {
        let (lk_client, join_info, mut rx) = LiveKitClient::connect_with_events(ws_url, token)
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
        {
            let mut tl = track_labels.write().await;
            let mut pl = participant_labels.write().await;
            let mut pvt = participant_video_tracks.lock().await;
            let mut pat = participant_audio_tracks.lock().await;
            for p in &join_info.other_participants {
                let display_lbl = effective_participant_label(&p.name, &p.identity, &p.sid);
                pl.insert(p.sid.clone(), display_lbl.clone());
                let v_entry = pvt.entry(p.sid.clone()).or_default();
                let a_entry = pat.entry(p.sid.clone()).or_default();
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
                }
            }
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
                            if let Some(sids) = pvt.remove(&sid) {
                                for track_sid in sids {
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

    /// Resolves a LiveKit participant SID (from `SpeakersChanged`) to the display name or identity
    /// so UI active-speaker highlighting matches BBB 4.0 and MatrixRTC roster entries.
    pub async fn resolve_speaker_key(&self, sid: &str) -> String {
        self.participant_labels
            .read()
            .await
            .get(sid)
            .cloned()
            .unwrap_or_else(|| sid.to_string())
    }

    /// Evaluates the Publisher PeerConnection's ICE/UDP health using the shared protocol-independent
    /// watchdog so LiveKit & BBB 4.0 recover from ICE drops / UDP blackouts automatically.
    pub async fn publisher_health_decision(&self) -> MediaHealthDecision {
        let pub_guard = self.publisher.lock().await;
        let Some(handle) = pub_guard.as_ref() else {
            drop(pub_guard);
            if self.last_publish_params.lock().await.is_some() {
                return MediaHealthDecision::NeedRebuild {
                    reason: "LiveKit publisher offline after previous reconnect failure",
                };
            }
            return MediaHealthDecision::Healthy;
        };
        let mut since = self.pub_ice_disc_since.lock().await;
        evaluate_webrtc_health(
            handle,
            &mut since,
            std::time::Duration::from_secs(4),
            std::time::Duration::from_secs(10),
        )
    }

    /// Returns `true` when the Publisher PC is currently disconnected or silent (>4 s) after WS reconnect.
    pub async fn publisher_needs_recovery_after_ws_reconnect(&self) -> bool {
        let guard = self.publisher.lock().await;
        match guard.as_ref() {
            None => self.last_publish_params.lock().await.is_some(),
            Some(h) => h.is_ice_disconnected() || (h.is_connected() && h.idle_rx_ms() >= 4_000),
        }
    }

    /// Subscribes to decoded LiveKit WebRTC DataChannel messages (chat & user packets).
    pub fn subscribe_data(&self) -> broadcast::Receiver<LiveKitDataMessage> {
        self.inbound_data_tx.subscribe()
    }

    /// Publishes a standard LiveKit room chat message over the Publisher `_reliable` DataChannel.
    pub async fn send_chat_message(&self, text: &str) -> CoreResult<String> {
        let id = uuid::Uuid::new_v4().to_string();
        let now_ms = chrono::Utc::now().timestamp_millis();
        let payload = encode_livekit_chat_packet(&id, now_ms, text, &self.join_info.local_identity);
        let pub_guard = self.publisher.lock().await;
        let Some(handle) = pub_guard.as_ref() else {
            return Err(CoreError::Media(
                "LiveKit publisher not active — join media before sending data-channel chat".into(),
            ));
        };
        handle
            .send_data("_reliable", true, payload)
            .await
            .map_err(|e| CoreError::Media(e.to_string()))?;
        Ok(id)
    }

    /// Publishes an application `UserPacket` over the Publisher `_reliable` DataChannel
    /// (used for LiveKit reactions and custom structured messages).
    pub async fn send_user_data(
        &self,
        topic: &str,
        payload: Vec<u8>,
        destination_identities: Vec<String>,
    ) -> CoreResult<()> {
        let encoded = encode_livekit_user_packet(
            topic,
            payload,
            &self.join_info.local_identity,
            destination_identities,
        );
        let pub_guard = self.publisher.lock().await;
        let Some(handle) = pub_guard.as_ref() else {
            return Err(CoreError::Media("LiveKit publisher not active".into()));
        };
        handle
            .send_data("_reliable", true, encoded)
            .await
            .map_err(|e| CoreError::Media(e.to_string()))
    }

    /// Requests fresh keyframes from remote LiveKit subscribers and triggers local encoder IDRs.
    pub async fn request_keyframes(&self) {
        if let Some(sub) = self.subscriber.lock().await.as_ref() {
            sub.request_remote_keyframes().await;
        }
        self.keyframe_requested.store(true, Ordering::Relaxed);
        self.screen_keyframe_requested
            .store(true, Ordering::Relaxed);
    }

    /// Updates the desired microphone mute state and forwards `mute_track` to the current dynamic
    /// LiveKit `audio_track.sid` (automatically re-applied across in-place publisher rebuilds).
    pub async fn set_mic_muted(&self, muted: bool) {
        self.desired_mic_muted.store(muted, Ordering::Relaxed);
        if let Some(sid) = self.audio_track_sid.lock().await.clone() {
            let _ = self.client.mute_track(&sid, muted).await;
        }
    }

    /// Updates the desired camera active state and forwards `mute_track` to the current dynamic
    /// LiveKit `video_track.sid` (automatically re-applied across in-place publisher rebuilds).
    pub async fn set_camera_active(&self, active: bool) {
        self.desired_camera_muted.store(!active, Ordering::Relaxed);
        if active {
            // Reset any SFU all-paused mask left over from the muted period so freshly unmuted
            // camera frames + IDR keyframes reach LiveKit immediately and trigger fresh
            // `SubscribedQualityUpdate` layer selection.
            self.sfu_subscribed_mask
                .store(SIMULCAST_MASK_ALL, Ordering::Relaxed);
            self.keyframe_requested.store(true, Ordering::Relaxed);
        }
        if let Some(sid) = self.cam_track_sid.lock().await.clone() {
            let _ = self.client.mute_track(&sid, !active).await;
        }
    }

    /// Sends receive-side Adaptive Stream / simulcast layer preferences (`UpdateTrackSettings`)
    /// for the subscribed remote video track mapped to `mid`. Deduplicates identical viewport
    /// reports so layout rebuilds without dimension changes never spam signaling.
    pub async fn set_remote_video_viewport(
        &self,
        mid: &str,
        width: u32,
        height: u32,
        visible: bool,
        priority: u32,
    ) -> CoreResult<bool> {
        let key = (width, height, visible, priority);
        {
            let mut dvp = self.desired_viewports.lock().await;
            if dvp.get(mid).copied() == Some(key) {
                return Ok(false);
            }
            dvp.insert(mid.to_string(), key);
        }
        let track_sid = self.mid_to_track_sid.lock().await.get(mid).cloned();
        let Some(track_sid) = track_sid else {
            return Ok(false);
        };
        let settings = build_track_settings(track_sid.clone(), width, height, visible, priority);
        debug!(
            %mid,
            %track_sid,
            width = settings.width,
            height = settings.height,
            disabled = settings.disabled,
            quality = ?settings.quality,
            priority = settings.priority,
            "Sending LiveKit receive-side simulcast UpdateTrackSettings"
        );
        self.client
            .update_track_settings(&settings)
            .await
            .map_err(|e| CoreError::Media(e.to_string()))?;
        Ok(true)
    }

    /// Returns `true` if `sid` matches our currently active local microphone track SID.
    pub async fn is_local_audio_sid(&self, sid: &str) -> bool {
        self.audio_track_sid.lock().await.as_deref() == Some(sid)
    }

    /// Returns `true` if `sid` matches our currently active local screen-share video track SID.
    pub async fn is_local_screen_sid(&self, sid: &str) -> bool {
        self.screen_video_track
            .lock()
            .await
            .as_ref()
            .is_some_and(|(info, _)| info.sid == sid)
    }

    /// Transparently rebuilds the LiveKit Publisher PeerConnection in-place without disrupting
    /// the UI's outbound channel, automatically restoring active camera + screen share tracks
    /// and re-applying current mic/camera mute states (`C3`).
    pub async fn rebuild_publisher_media(&self, reason: &str) -> CoreResult<bool> {
        let _rebuild_guard = self.rebuild_lock.lock().await;
        let Some(params) = self.last_publish_params.lock().await.clone() else {
            return Ok(false);
        };
        let screen_restore = self.last_screen_params.lock().await.clone();
        let screen_audio_restore = self.last_screen_audio_name.lock().await.clone();
        warn!(
            reason,
            restore_screenshare = screen_restore.is_some(),
            restore_screen_audio = screen_audio_restore.is_some(),
            "Rebuilding LiveKit Publisher WebRTC media session in-place"
        );
        self.outbound_pump.swap_sink(None);
        if let Some(old) = self.publisher.lock().await.take() {
            old.stop();
        }
        *self.screen_video_track.lock().await = None;
        *self.screen_audio_track.lock().await = None;
        *self.pub_ice_disc_since.lock().await = None;

        self.publish_audio_and_video_with_source(
            &params.stream_name,
            params.source,
            params.width,
            params.height,
            params.bind_addr,
        )
        .await?;
        if let Some((ss_name, sw, sh)) = screen_restore
            && let Err(e) = self
                .publish_screenshare_on_existing_publisher(&ss_name, sw, sh)
                .await
        {
            warn!(error = %e, "LiveKit screen share restore after media rebuild failed");
        }
        if let Some(sa_name) = screen_audio_restore
            && let Err(e) = self
                .publish_screenshare_audio_on_existing_publisher(&sa_name)
                .await
        {
            warn!(error = %e, "LiveKit screen-share audio restore after media rebuild failed");
        }
        self.request_keyframes().await;
        info!(reason, "LiveKit Publisher WebRTC media rebuilt in-place");
        Ok(true)
    }

    /// Subscribes to live updates of the SDP-negotiated outbound video codec on the Publisher PC.
    pub fn negotiated_video_codec_rx(&self) -> tokio::sync::watch::Receiver<VideoCodec> {
        self.negotiated_codec_tx.subscribe()
    }

    /// Subscribes to live updates of SDP-negotiated outbound simulcast RIDs (`["q", "h", "f"]`).
    pub fn negotiated_simulcast_rids_rx(&self) -> tokio::sync::watch::Receiver<Vec<String>> {
        self.negotiated_simulcast_tx.subscribe()
    }

    /// Returns the shared RTCP PLI/FIR keyframe request flag wired to the Publisher camera transceiver.
    pub fn keyframe_flag(&self) -> Arc<AtomicBool> {
        Arc::clone(&self.keyframe_requested)
    }

    /// Returns the dedicated RTCP PLI/FIR keyframe request flag wired to the Publisher screen-share transceiver.
    pub fn screen_keyframe_flag(&self) -> Arc<AtomicBool> {
        Arc::clone(&self.screen_keyframe_requested)
    }

    /// Returns the shared adaptive outbound video bitrate controller driven by `str0m` BWE.
    pub fn quality(&self) -> Arc<AdaptiveVideoQuality> {
        Arc::clone(&self.quality)
    }

    /// Lock-free bitmask of outbound simulcast spatial layers currently requested by LiveKit
    /// (`SubscribedQualityUpdate`), shared directly with `WebRtcVideoSender`.
    pub fn sfu_subscribed_mask(&self) -> Arc<AtomicU8> {
        Arc::clone(&self.sfu_subscribed_mask)
    }

    /// Optional active SFrame/LiveKit AES-128-GCM End-to-End Encryption cryptor.
    pub fn e2ee(&self) -> Option<conflux_media::SharedFrameCryptor> {
        self.e2ee.clone()
    }

    /// Subscribes to decrypted inbound audio/video frames arriving on the LiveKit Subscriber PC.
    pub fn subscribe_inbound_media(&self) -> broadcast::Receiver<WebRtcInboundSample> {
        self.inbound_media_tx.subscribe()
    }

    /// Returns whether the Subscriber `str0m` DTLS-SRTP PeerConnection has negotiated and connected.
    pub async fn subscriber_connected(&self) -> bool {
        self.subscriber
            .lock()
            .await
            .as_ref()
            .is_some_and(WebRtcHandle::is_connected)
    }

    /// Returns whether the Subscriber `str0m` PeerConnection has been initialized from a LiveKit Offer.
    pub async fn has_subscriber(&self) -> bool {
        self.subscriber.lock().await.is_some()
    }

    /// Returns `(connected, rx_audio_samples, rx_video_samples)` for the Subscriber PeerConnection.
    pub async fn subscriber_stats(&self) -> (bool, u64, u64) {
        self.subscriber
            .lock()
            .await
            .as_ref()
            .map(|h| (h.is_connected(), h.rx_audio_count(), h.rx_video_count()))
            .unwrap_or((false, 0, 0))
    }

    /// Returns `(connected, tx_audio_samples, tx_video_samples)` for the Publisher PeerConnection.
    pub async fn publisher_stats(&self) -> (bool, u64, u64) {
        self.publisher
            .lock()
            .await
            .as_ref()
            .map(|h| (h.is_connected(), h.tx_audio_count(), h.tx_video_count()))
            .unwrap_or((false, 0, 0))
    }

    /// Returns a permanent lock-free outbound channel bridged via [`ResilientOutboundPump`]
    /// so Publisher PeerConnection rebuilds never disrupt local GStreamer pipelines.
    pub async fn publisher_outbound_tx(&self) -> Option<mpsc::Sender<WebRtcOutboundSample>> {
        if self.publisher.lock().await.is_some() {
            Some(self.outbound_pump.bridge_tx())
        } else {
            None
        }
    }

    /// Publishes BOTH a Microphone Opus audio track AND a Camera VP8 video track on one
    /// LiveKit Publisher `str0m` PeerConnection, exchanging SDP Offer/Answer + Trickle ICE.
    pub async fn publish_audio_and_video(
        &self,
        camera_stream_name: &str,
        width: u32,
        height: u32,
        bind_addr: SocketAddr,
    ) -> CoreResult<(LiveKitTrackInfo, LiveKitTrackInfo)> {
        self.publish_audio_and_video_with_source(
            camera_stream_name,
            LiveKitTrackSource::Camera,
            width,
            height,
            bind_addr,
        )
        .await
    }

    /// Publishes a Microphone Opus audio track alongside a VP8 video track with an explicit
    /// LiveKit [`LiveKitTrackSource`] (`Camera` or `ScreenShare`).
    pub async fn publish_audio_and_video_with_source(
        &self,
        video_stream_name: &str,
        video_source: LiveKitTrackSource,
        width: u32,
        height: u32,
        bind_addr: SocketAddr,
    ) -> CoreResult<(LiveKitTrackInfo, LiveKitTrackInfo)> {
        let audio_cid = format!("conflux-mic-{}", uuid::Uuid::new_v4());
        let video_prefix = if video_source == LiveKitTrackSource::ScreenShare {
            "conflux-screen"
        } else {
            "conflux-cam"
        };
        let video_cid = format!("{video_prefix}-{}", uuid::Uuid::new_v4());
        let mut events = self.client.subscribe();

        let audio_track = self
            .client
            .add_track(
                &audio_cid,
                "microphone",
                LiveKitTrackKind::Audio,
                LiveKitTrackSource::Microphone,
                0,
                0,
            )
            .await
            .map_err(|e| CoreError::Media(e.to_string()))?;

        let want_simulcast = video_source == LiveKitTrackSource::Camera
            && !conflux_media::is_simulcast_env_disabled();
        let lk_sim_layers: Vec<LiveKitSimulcastLayer> = if want_simulcast {
            conflux_media::SimulcastLayerSpec::default_webcam_layers(
                width.max(320) as i32,
                height.max(240) as i32,
                20,
            )
            .into_iter()
            .map(|s| LiveKitSimulcastLayer {
                rid: s.rid,
                width: s.width as u32,
                height: s.height as u32,
                bitrate: s.max_bitrate_bps,
            })
            .collect()
        } else {
            Vec::new()
        };
        let simulcast_rids: Vec<String> = lk_sim_layers.iter().map(|l| l.rid.clone()).collect();

        let video_track = self
            .client
            .add_track_with_simulcast(
                &video_cid,
                video_stream_name,
                LiveKitTrackKind::Video,
                video_source,
                width,
                height,
                &lk_sim_layers,
            )
            .await
            .map_err(|e| CoreError::Media(e.to_string()))?;

        let turn_servers: Vec<conflux_media::TurnServerConfig> = self
            .join_info
            .ice_servers
            .iter()
            .flat_map(|s| {
                s.urls.iter().filter_map(|u| {
                    conflux_media::TurnServerConfig::parse_ice_url(u, &s.username, &s.credential)
                })
            })
            .collect();

        let (mut peer, offer_sdp) = WebRtcPeer::new_offerer(WebRtcSessionConfig {
            audio: true,
            screen_audio: false,
            video: true,
            screen_video: false,
            screen_video_direction: None,
            direction: WebRtcDirection::SendOnly,
            bind_addr,
            audio_stream_id: Some("conflux-av-stream".into()),
            audio_track_id: Some(audio_cid.clone()),
            video_stream_id: Some("conflux-av-stream".into()),
            video_track_id: Some(video_cid.clone()),
            opus_vp8_only: false,
            video_codec_policy: WebRtcVideoCodecPolicy::Auto,
            simulcast_rids,
            verify_fingerprint: true,
            keyframe_flag: Some(Arc::clone(&self.keyframe_requested)),
            screen_keyframe_flag: Some(Arc::clone(&self.screen_keyframe_requested)),
            enable_bwe: true,
            extended_vp8_descriptor: true,
            quality: Some(Arc::clone(&self.quality)),
            sfu_subscribed_mask: Some(Arc::clone(&self.sfu_subscribed_mask)),
            stun_servers: Vec::new(),
            turn_servers,
            data_channels: vec!["_reliable".to_string()],
            e2ee: self.e2ee.clone(),
        })
        .await
        .map_err(|e| CoreError::Media(e.to_string()))?;

        let mut mid_to_track = HashMap::new();
        if let Some(m) = peer.audio_mid_str() {
            mid_to_track.insert(m, audio_cid);
        }
        let cam_mid = peer.video_mid_str();
        if let Some(m) = cam_mid.clone() {
            mid_to_track.insert(m, video_cid);
        }

        let offer_id = self.pub_offer_id.fetch_add(1, Ordering::Relaxed);
        self.client
            .send_offer_with_mids(&offer_sdp, offer_id, mid_to_track)
            .await
            .map_err(|e| CoreError::Media(e.to_string()))?;

        let answer_sdp = tokio::time::timeout(std::time::Duration::from_secs(10), async {
            loop {
                match events.recv().await {
                    Ok(LiveKitEvent::AnswerReceived { sdp, id }) if id == 0 || id == offer_id => {
                        return Ok(sdp);
                    }
                    Ok(_) => {}
                    Err(broadcast::error::RecvError::Lagged(skipped)) => {
                        warn!(skipped, "LiveKit Publisher Answer receiver lagged");
                    }
                    Err(broadcast::error::RecvError::Closed) => {
                        return Err(CoreError::Media(
                            "LiveKit closed before sending Publisher SDP Answer".into(),
                        ));
                    }
                }
            }
        })
        .await
        .map_err(|_| {
            CoreError::Media("Timed out waiting for LiveKit Publisher SDP Answer".into())
        })??;

        peer.apply_answer(&answer_sdp)
            .map_err(|e| CoreError::Media(e.to_string()))?;
        self.negotiated_codec_tx
            .send_replace(peer.negotiated_video_codec());
        let negotiated_rids = peer.negotiated_simulcast_rids();
        if !negotiated_rids.is_empty() {
            info!(
                rids = ?negotiated_rids,
                codec = peer.negotiated_video_codec().as_str(),
                "LiveKit negotiated multi-layer simulcast video"
            );
        }
        self.negotiated_simulcast_tx.send_replace(negotiated_rids);
        let handle = peer.start();
        let next_sink = handle.outbound_tx.clone();
        let mut pub_guard = self.publisher.lock().await;
        let queued: Vec<String> = {
            let mut q = self.pending_pub_candidates.lock().await;
            std::mem::take(&mut *q)
        };
        for cand in queued {
            debug!(%cand, "Applying queued Publisher trickle ICE candidate");
            let _ = handle.add_remote_candidate(cand).await;
        }
        *pub_guard = Some(handle);
        drop(pub_guard);
        self.outbound_pump.swap_sink(Some(next_sink));
        *self.last_publish_params.lock().await = Some(PublishVideoParams {
            stream_name: video_stream_name.to_string(),
            source: video_source,
            width,
            height,
            bind_addr,
        });
        *self.audio_track_sid.lock().await = Some(audio_track.sid.clone());
        if video_source == LiveKitTrackSource::Camera {
            *self.cam_video_mid.lock().await = cam_mid;
            *self.cam_track_sid.lock().await = Some(video_track.sid.clone());
            // Start each fresh camera track with all spatial layers enabled until LiveKit sends
            // a `SubscribedQualityUpdate` for the new `track_sid`.
            self.sfu_subscribed_mask
                .store(SIMULCAST_MASK_ALL, Ordering::Relaxed);
        }
        // Re-apply user's desired mic/camera mute states onto the newly minted track SIDs (`C3`)!
        if self.desired_mic_muted.load(Ordering::Relaxed) {
            let _ = self.client.mute_track(&audio_track.sid, true).await;
        }
        if video_source == LiveKitTrackSource::Camera
            && self.desired_camera_muted.load(Ordering::Relaxed)
        {
            let _ = self.client.mute_track(&video_track.sid, true).await;
        }
        Ok((audio_track, video_track))
    }

    /// Renegotiates a dedicated LiveKit `TrackSource::ScreenShare` track on the **existing**
    /// connected Publisher PeerConnection (or reuses the already-published screenshare transceiver
    /// if toggled back on) so ICE/DTLS and audio remain completely uninterrupted.
    pub async fn publish_screenshare_on_existing_publisher(
        &self,
        stream_name: &str,
        width: u32,
        height: u32,
    ) -> CoreResult<LiveKitTrackInfo> {
        *self.last_screen_params.lock().await = Some((stream_name.to_string(), width, height));
        if let Some((existing_info, _existing_mid)) = self.screen_video_track.lock().await.clone() {
            let _ = self.client.mute_track(&existing_info.sid, false).await;
            return Ok(existing_info);
        }

        let video_cid = format!("conflux-screen-{}", uuid::Uuid::new_v4());
        let mut events = self.client.subscribe();

        let video_track = self
            .client
            .add_track(
                &video_cid,
                stream_name,
                LiveKitTrackKind::Video,
                LiveKitTrackSource::ScreenShare,
                width,
                height,
            )
            .await
            .map_err(|e| CoreError::Media(e.to_string()))?;

        let (new_mid, offer_sdp) = {
            let pub_guard = self.publisher.lock().await;
            let handle = pub_guard
                .as_ref()
                .ok_or_else(|| CoreError::Media("No active LiveKit Publisher PC".into()))?;
            handle
                .add_video_track("conflux-screen-stream", &video_cid)
                .await
                .map_err(|e| CoreError::Media(e.to_string()))?
        };

        let mut mid_to_track = HashMap::new();
        mid_to_track.insert(new_mid.clone(), video_cid);
        let offer_id = self.pub_offer_id.fetch_add(1, Ordering::Relaxed);
        self.client
            .send_offer_with_mids(&offer_sdp, offer_id, mid_to_track)
            .await
            .map_err(|e| CoreError::Media(e.to_string()))?;

        let answer_sdp = tokio::time::timeout(std::time::Duration::from_secs(10), async {
            loop {
                match events.recv().await {
                    Ok(LiveKitEvent::AnswerReceived { sdp, id }) if id == 0 || id == offer_id => {
                        return Ok(sdp);
                    }
                    Ok(_) => {}
                    Err(broadcast::error::RecvError::Lagged(skipped)) => {
                        warn!(skipped, "LiveKit ScreenShare Answer receiver lagged");
                    }
                    Err(broadcast::error::RecvError::Closed) => {
                        return Err(CoreError::Media(
                            "LiveKit closed before answering ScreenShare re-offer".into(),
                        ));
                    }
                }
            }
        })
        .await
        .map_err(|_| {
            CoreError::Media("Timed out waiting for LiveKit ScreenShare Answer".into())
        })??;

        let pub_guard = self.publisher.lock().await;
        if let Some(handle) = pub_guard.as_ref() {
            handle
                .apply_reoffer_answer(&answer_sdp)
                .await
                .map_err(|e| CoreError::Media(e.to_string()))?;
        }
        *self.screen_video_track.lock().await = Some((video_track.clone(), new_mid));
        Ok(video_track)
    }

    /// Renegotiates a dedicated LiveKit `TrackSource::ScreenShareAudio` Opus track on the
    /// **existing** connected Publisher PeerConnection (or unmutes the cached track when
    /// screen sharing resumes) so mic audio, camera, and screen video stay uninterrupted.
    pub async fn publish_screenshare_audio_on_existing_publisher(
        &self,
        stream_name: &str,
    ) -> CoreResult<LiveKitTrackInfo> {
        *self.last_screen_audio_name.lock().await = Some(stream_name.to_string());
        if let Some((existing_info, _existing_mid)) = self.screen_audio_track.lock().await.clone() {
            let _ = self.client.mute_track(&existing_info.sid, false).await;
            return Ok(existing_info);
        }

        let audio_cid = format!("conflux-screen-audio-{}", uuid::Uuid::new_v4());
        let mut events = self.client.subscribe();

        let audio_track = self
            .client
            .add_track(
                &audio_cid,
                stream_name,
                LiveKitTrackKind::Audio,
                LiveKitTrackSource::ScreenShareAudio,
                0,
                0,
            )
            .await
            .map_err(|e| CoreError::Media(e.to_string()))?;

        let (new_mid, offer_sdp) = {
            let pub_guard = self.publisher.lock().await;
            let handle = pub_guard
                .as_ref()
                .ok_or_else(|| CoreError::Media("No active LiveKit Publisher PC".into()))?;
            handle
                .add_audio_track("conflux-screen-stream", &audio_cid)
                .await
                .map_err(|e| CoreError::Media(e.to_string()))?
        };

        let mut mid_to_track = HashMap::new();
        mid_to_track.insert(new_mid.clone(), audio_cid);
        let offer_id = self.pub_offer_id.fetch_add(1, Ordering::Relaxed);
        self.client
            .send_offer_with_mids(&offer_sdp, offer_id, mid_to_track)
            .await
            .map_err(|e| CoreError::Media(e.to_string()))?;

        let answer_sdp = tokio::time::timeout(std::time::Duration::from_secs(10), async {
            loop {
                match events.recv().await {
                    Ok(LiveKitEvent::AnswerReceived { sdp, id }) if id == 0 || id == offer_id => {
                        return Ok(sdp);
                    }
                    Ok(_) => {}
                    Err(broadcast::error::RecvError::Lagged(skipped)) => {
                        warn!(skipped, "LiveKit ScreenShareAudio Answer receiver lagged");
                    }
                    Err(broadcast::error::RecvError::Closed) => {
                        return Err(CoreError::Media(
                            "LiveKit closed before answering ScreenShareAudio re-offer".into(),
                        ));
                    }
                }
            }
        })
        .await
        .map_err(|_| {
            CoreError::Media("Timed out waiting for LiveKit ScreenShareAudio Answer".into())
        })??;

        let pub_guard = self.publisher.lock().await;
        if let Some(handle) = pub_guard.as_ref() {
            handle
                .apply_reoffer_answer(&answer_sdp)
                .await
                .map_err(|e| CoreError::Media(e.to_string()))?;
        }
        *self.screen_audio_track.lock().await = Some((audio_track.clone(), new_mid));
        info!(sid = %audio_track.sid, %stream_name, "Published dedicated LiveKit ScreenShareAudio track");
        Ok(audio_track)
    }

    /// Mutes any active dedicated LiveKit `ScreenShare` video track and clears restore state.
    pub async fn stop_screenshare_video(&self) {
        *self.last_screen_params.lock().await = None;
        if let Some((existing_info, _)) = self.screen_video_track.lock().await.clone() {
            let _ = self.client.mute_track(&existing_info.sid, true).await;
        }
    }

    /// Mutes any active dedicated LiveKit `ScreenShareAudio` track and clears restore state.
    pub async fn stop_screenshare_audio(&self) {
        *self.last_screen_audio_name.lock().await = None;
        if let Some((existing_info, _)) = self.screen_audio_track.lock().await.clone() {
            let _ = self.client.mute_track(&existing_info.sid, true).await;
        }
    }

    /// Clears cached screenshare track metadata (e.g. if the server unpublished the track).
    pub async fn clear_cached_screenshare(&self) {
        *self.screen_video_track.lock().await = None;
        *self.screen_audio_track.lock().await = None;
    }

    /// Restores outbound video routing on the Publisher PeerConnection back to the initial camera `mid`.
    pub async fn restore_camera_mid(&self) {
        if let Some(cam_mid) = self.cam_video_mid.lock().await.clone()
            && let Some(handle) = self.publisher.lock().await.as_ref()
        {
            let _ = handle.set_active_video_mid(cam_mid).await;
        }
    }

    /// Publishes a single local audio/video/screenshare track via LiveKit's Publisher PeerConnection.
    pub async fn publish_track(
        &self,
        name: &str,
        kind: LiveKitTrackKind,
        source: LiveKitTrackSource,
        width: u32,
        height: u32,
        bind_addr: SocketAddr,
    ) -> CoreResult<LiveKitTrackInfo> {
        let cid = uuid::Uuid::new_v4().to_string();
        let mut events = self.client.subscribe();
        let track_info = self
            .client
            .add_track(&cid, name, kind, source, width, height)
            .await
            .map_err(|e| CoreError::Media(e.to_string()))?;

        let (mut peer, offer_sdp) = WebRtcPeer::new_offerer(WebRtcSessionConfig {
            audio: kind == LiveKitTrackKind::Audio,
            video: kind == LiveKitTrackKind::Video,
            direction: WebRtcDirection::SendOnly,
            bind_addr,
            ..Default::default()
        })
        .await
        .map_err(|e| CoreError::Media(e.to_string()))?;

        self.client
            .send_offer(&offer_sdp, 1)
            .await
            .map_err(|e| CoreError::Media(e.to_string()))?;

        let answer_sdp = tokio::time::timeout(std::time::Duration::from_secs(10), async {
            loop {
                match events.recv().await {
                    Ok(LiveKitEvent::AnswerReceived { sdp, .. }) => return Ok(sdp),
                    Ok(_) => {}
                    Err(broadcast::error::RecvError::Lagged(skipped)) => {
                        warn!(skipped, "LiveKit Publisher Answer receiver lagged");
                    }
                    Err(broadcast::error::RecvError::Closed) => {
                        return Err(CoreError::Media(
                            "LiveKit closed before sending Publisher SDP Answer".into(),
                        ));
                    }
                }
            }
        })
        .await
        .map_err(|_| {
            CoreError::Media("Timed out waiting for LiveKit Publisher SDP Answer".into())
        })??;

        peer.apply_answer(&answer_sdp)
            .map_err(|e| CoreError::Media(e.to_string()))?;
        let handle = peer.start();
        self.outbound_pump
            .swap_sink(Some(handle.outbound_tx.clone()));
        *self.publisher.lock().await = Some(handle);
        Ok(track_info)
    }

    /// Clears saved screen-share state when the user explicitly stops sharing.
    pub async fn mark_screenshare_stopped(&self) {
        *self.last_screen_params.lock().await = None;
        *self.last_screen_audio_name.lock().await = None;
    }

    pub async fn close(&self) {
        self.signal_task.abort();
        if let Ok(mut slot) = self.sub_fwd_task.lock()
            && let Some(h) = slot.take()
        {
            h.abort();
        }
        self.outbound_pump.swap_sink(None);
        if let Some(handle) = self.publisher.lock().await.take() {
            handle.stop();
        }
        if let Some(handle) = self.subscriber.lock().await.take() {
            handle.stop();
        }
        let _ = self.client.leave().await;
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

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn livekit_track_label_falls_back_to_identity_when_name_empty() {
        assert_eq!(
            effective_participant_label("Ada Lovelace", "@ada:matrix.org", "PA_1"),
            "Ada Lovelace"
        );
        assert_eq!(
            effective_participant_label("  ", "@ada:matrix.org", "PA_1"),
            "@ada:matrix.org"
        );
        assert_eq!(effective_participant_label("", "", "PA_1"), "PA_1");
    }

    #[tokio::test]
    async fn livekit_full_rejoin_emits_video_ended_for_stale_subscriber_mids() {
        use conflux_livekit::{LiveKitMockConfig, start_livekit_mock_server};
        use std::net::{IpAddr, Ipv4Addr};
        use std::time::Duration;

        let sub_offer_sdp = "\
v=0\r\n\
o=- 1 2 IN IP4 127.0.0.1\r\n\
s=-\r\n\
t=0 0\r\n\
a=group:BUNDLE 0\r\n\
m=video 9 UDP/TLS/RTP/SAVPF 96\r\n\
c=IN IP4 0.0.0.0\r\n\
a=rtcp:9 IN IP4 0.0.0.0\r\n\
a=ice-ufrag:lksub1\r\n\
a=ice-pwd:lksubpassword1234567890\r\n\
a=fingerprint:sha-256 00:11:22:33:44:55:66:77:88:99:AA:BB:CC:DD:EE:FF:00:11:22:33:44:55:66:77:88:99:AA:BB:CC:DD:EE:FF\r\n\
a=setup:actpass\r\n\
a=mid:0\r\n\
a=sendonly\r\n\
a=rtcp-mux\r\n\
a=rtpmap:96 VP8/90000\r\n\
a=msid:PA_alice TR_V_alice\r\n\
a=ssrc:12345 cname:alice\r\n\
a=candidate:1 1 udp 2130706431 127.0.0.1 12345 typ host\r\n";

        let server = start_livekit_mock_server(
            "127.0.0.1:0".parse().unwrap(),
            LiveKitMockConfig {
                initial_subscriber_offer_sdp: Some(sub_offer_sdp.into()),
                drop_first_connection_after: Some(Duration::from_millis(250)),
                reject_reconnect_resume: true,
                ..Default::default()
            },
        )
        .await
        .expect("start LiveKit mock server");

        let bind_addr = SocketAddr::new(IpAddr::V4(Ipv4Addr::LOCALHOST), 0);
        let session = LiveKitSession::connect(
            &server.ws_url(),
            "eyJhbGciOiJIUzI1NiJ9.eyJzdWIiOiJsay1yMTE0In0.sig",
            bind_addr,
        )
        .await
        .expect("connect LiveKitSession");
        let mut media_rx = session.subscribe_inbound_media();

        // Wait for connection #0 drop -> full_rejoin reconnect on connection #1
        let mut saw_ended = false;
        let deadline = tokio::time::Instant::now() + Duration::from_secs(4);
        while tokio::time::Instant::now() < deadline {
            if let Ok(Ok(sample)) =
                tokio::time::timeout(Duration::from_millis(120), media_rx.recv()).await
                && sample.mid == "0"
                && sample.ended
            {
                saw_ended = true;
                break;
            }
        }
        assert!(
            saw_ended,
            "R11.4: LiveKit full_rejoin must emit video_ended('0') for stale Subscriber PC mids"
        );

        session.close().await;
        server.shutdown();
    }

    #[tokio::test]
    async fn publisher_health_decision_requests_rebuild_when_publisher_none_with_publish_params() {
        use conflux_livekit::{LiveKitMockConfig, start_livekit_mock_server};
        use std::net::{IpAddr, Ipv4Addr};

        let server =
            start_livekit_mock_server("127.0.0.1:0".parse().unwrap(), LiveKitMockConfig::default())
                .await
                .expect("start LiveKit mock server");

        let bind_addr = SocketAddr::new(IpAddr::V4(Ipv4Addr::LOCALHOST), 0);
        let session = LiveKitSession::connect(
            &server.ws_url(),
            "eyJhbGciOiJIUzI1NiJ9.eyJzdWIiOiJsay1yMTUxIn0.sig",
            bind_addr,
        )
        .await
        .expect("connect LiveKitSession");

        session
            .publish_audio_and_video("cam", 640, 480, bind_addr)
            .await
            .expect("initial publish");
        // Simulate a transient failed `rebuild_publisher_media`: publisher detached/taken while
        // `last_publish_params` remains `Some(...)`.
        if let Some(old) = session.publisher.lock().await.take() {
            old.stop();
        }

        let decision = session.publisher_health_decision().await;
        assert!(
            matches!(decision, MediaHealthDecision::NeedRebuild { .. }),
            "R15.1: publisher_health_decision must return NeedRebuild when publisher is None but last_publish_params is Some (got {decision:?})"
        );

        session.close().await;
        server.shutdown();
    }
}
