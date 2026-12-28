#![allow(unused_imports, dead_code)]
use super::*;
use std::path::Path;

pub(crate) fn mint_livekit_jwt(
    api_key: &str,
    api_secret: &str,
    room: &str,
    identity: &str,
    display_name: &str,
) -> String {
    let now = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .expect("clock")
        .as_secs();
    let header = serde_json::json!({
        "alg": "HS256",
        "typ": "JWT",
    });
    let claims = serde_json::json!({
        "iss": api_key,
        "sub": identity,
        "name": display_name,
        "nbf": now.saturating_sub(30),
        "iat": now,
        "exp": now + 3600,
        "video": {
            "roomJoin": true,
            "room": room,
            "canPublish": true,
            "canSubscribe": true,
            "canPublishData": true,
        }
    });
    let b64 = base64::engine::general_purpose::URL_SAFE_NO_PAD;
    let h_enc = b64.encode(serde_json::to_vec(&header).expect("json header"));
    let c_enc = b64.encode(serde_json::to_vec(&claims).expect("json claims"));
    let signing_input = format!("{h_enc}.{c_enc}");
    let mut mac =
        HmacSha256::new_from_slice(api_secret.as_bytes()).expect("HMAC accepts any key size");
    mac.update(signing_input.as_bytes());
    let sig = b64.encode(mac.finalize().into_bytes());
    format!("{signing_input}.{sig}")
}

pub(crate) type VideoTrackFrames = (String, Option<String>, Vec<Vec<u8>>);
pub(crate) type BobTrackSnapshot = (String, String, Option<String>, Vec<Vec<u8>>);

#[derive(Default)]
pub(crate) struct PeerInboundCollector {
    pub(crate) audio_pkts: Mutex<Vec<Vec<u8>>>,
    pub(crate) total_audio_count: AtomicU64,
    pub(crate) video_by_mid: Mutex<HashMap<String, VideoTrackFrames>>,
    pub(crate) total_video_by_mid: Mutex<HashMap<String, u64>>,
    pub(crate) ended_mids: Mutex<HashSet<String>>,
    pub(crate) speaker_batches: AtomicU64,
}

impl PeerInboundCollector {
    pub(crate) async fn clear_video_frames(&self, mid: &str) {
        if let Some(entry) = self.video_by_mid.lock().await.get_mut(mid) {
            entry.2.clear();
        }
    }

    async fn total_video_frames(&self, mid: &str) -> u64 {
        self.total_video_by_mid
            .lock()
            .await
            .get(mid)
            .copied()
            .unwrap_or(0)
    }

    pub(crate) fn spawn(
        mut inbound_rx: tokio::sync::broadcast::Receiver<
            conflux_media::webrtc::WebRtcInboundSample,
        >,
        mut speakers_rx: tokio::sync::broadcast::Receiver<Vec<(String, f32)>>,
    ) -> (
        Arc<Self>,
        tokio::task::JoinHandle<()>,
        tokio::task::JoinHandle<()>,
    ) {
        let this = Arc::new(Self::default());
        let c1 = Arc::clone(&this);
        let t1 = tokio::spawn(async move {
            loop {
                match inbound_rx.recv().await {
                    Ok(sample) => {
                        let (codec, data) = match sample.payload {
                            conflux_media::webrtc::WebRtcInboundPayload::Ended => {
                                c1.ended_mids.lock().await.insert(sample.mid);
                                continue;
                            }
                            conflux_media::webrtc::WebRtcInboundPayload::Announced => continue,
                            conflux_media::webrtc::WebRtcInboundPayload::Media {
                                codec,
                                data,
                                ..
                            } => (codec, data),
                        };
                        match sample.kind {
                            WebRtcMediaKind::Audio | WebRtcMediaKind::ScreenAudio => {
                                c1.total_audio_count.fetch_add(1, Ordering::Relaxed);
                                let mut g = c1.audio_pkts.lock().await;
                                if g.len() < 500 {
                                    g.push(data.to_vec());
                                }
                            }
                            WebRtcMediaKind::Video | WebRtcMediaKind::ScreenVideo => {
                                *c1.total_video_by_mid
                                    .lock()
                                    .await
                                    .entry(sample.mid.clone())
                                    .or_insert(0) += 1;
                                let mut g = c1.video_by_mid.lock().await;
                                let entry = g
                                    .entry(sample.mid)
                                    .or_insert_with(|| (codec, sample.label.clone(), Vec::new()));
                                if entry.1.is_none() && sample.label.is_some() {
                                    entry.1 = sample.label;
                                }
                                if entry.2.len() < 90 {
                                    entry.2.push(data.to_vec());
                                }
                            }
                        }
                    }
                    Err(tokio::sync::broadcast::error::RecvError::Lagged(_)) => continue,
                    Err(tokio::sync::broadcast::error::RecvError::Closed) => break,
                }
            }
        });
        let c2 = Arc::clone(&this);
        let t2 = tokio::spawn(async move {
            while let Ok(batch) = speakers_rx.recv().await {
                if !batch.is_empty() {
                    c2.speaker_batches.fetch_add(1, Ordering::Relaxed);
                }
            }
        });
        (this, t1, t2)
    }
}

pub(crate) async fn wait_for<F, Fut>(timeout_secs: u64, mut pred: F) -> bool
where
    F: FnMut() -> Fut,
    Fut: std::future::Future<Output = bool>,
{
    let deadline = tokio::time::Instant::now() + Duration::from_secs(timeout_secs);
    while tokio::time::Instant::now() < deadline {
        if pred().await {
            return true;
        }
        tokio::time::sleep(Duration::from_millis(200)).await;
    }
    false
}

pub(crate) async fn wait_connected_and_ready(
    events: &mut tokio::sync::broadcast::Receiver<ConferenceEvent>,
    label: &str,
) {
    let mut saw_connected = false;
    let mut saw_ready = false;
    let deadline = tokio::time::Instant::now() + Duration::from_secs(15);
    while tokio::time::Instant::now() < deadline && !(saw_connected && saw_ready) {
        if let Ok(Ok(ev)) = tokio::time::timeout(Duration::from_millis(300), events.recv()).await {
            match ev {
                ConferenceEvent::StateChanged(ConferenceState::Connected) => {
                    saw_connected = true;
                }
                ConferenceEvent::ServerInfo {
                    media_ready: true, ..
                } => {
                    saw_ready = true;
                }
                ConferenceEvent::Error(e) => {
                    panic!("[{label}] Unexpected error during join: {e}");
                }
                _ => {}
            }
        }
    }
    assert!(
        saw_connected && saw_ready,
        "[{label}] Expected Connected + ServerInfo(media_ready=true)"
    );
}

pub(crate) async fn run_adaptive_stream_and_simulcast_pause_checks(
    alice_sfu_mask: &Arc<std::sync::atomic::AtomicU8>,
    bob_cmd_tx: &tokio::sync::mpsc::Sender<WebRtcMediaCommand>,
    carol_cmd_tx: &tokio::sync::mpsc::Sender<WebRtcMediaCommand>,
    col_bob: &Arc<PeerInboundCollector>,
    col_carol: &Arc<PeerInboundCollector>,
    alice_cam: &conflux_media::WebRtcVideoSender,
    out_dir: &Path,
) {
    let out_dir = out_dir.to_path_buf();
    // -------------------------------------------------------------------------
    // L4b. Receive-Side Viewport-Aware Simulcast (LiveKit Adaptive Stream UpdateTrackSettings)
    // -------------------------------------------------------------------------
    // Prove Bob dynamically switches Alice's live 3-layer simulcast (`q` 176x132 / `h` 320x240 /
    // `f` 640x480) via `SetRemoteVideoViewport` -> `UpdateTrackSettings`, plus Focus-mode pause/resume!
    let alice_cam_mid_on_bob = {
        let g = col_bob.video_by_mid.lock().await;
        g.keys()
            .next()
            .cloned()
            .expect("[L4b] Bob must have an active inbound video mid for Alice")
    };
    let wait_for_bob_dims = |mid: String,
                             tag: &'static str,
                             out_base: PathBuf,
                             col_bob_c: Arc<PeerInboundCollector>,
                             pred: fn(u32, u32) -> bool| async move {
        let deadline = tokio::time::Instant::now() + Duration::from_secs(10);
        let mut last = (0u32, 0u32, 0usize);
        while tokio::time::Instant::now() < deadline {
            col_bob_c.clear_video_frames(&mid).await;
            let is_video_keyframe = |codec: &str, f: &[u8]| -> bool {
                if f.is_empty() {
                    return false;
                }
                if codec.eq_ignore_ascii_case("H264") || codec.eq_ignore_ascii_case("H.264") {
                    f.windows(5)
                        .any(|w| w[0..4] == [0, 0, 0, 1] && matches!(w[4] & 0x1f, 5 | 7))
                        || f.windows(4)
                            .any(|w| w[0..3] == [0, 0, 1] && matches!(w[3] & 0x1f, 5 | 7))
                } else {
                    (f[0] & 0x01) == 0
                }
            };
            let got_frames = wait_for(4, || {
                let b = Arc::clone(&col_bob_c);
                let m = mid.clone();
                async move {
                    b.video_by_mid.lock().await.get(&m).is_some_and(|t| {
                        // Wait until we captured at least one keyframe plus subsequent frames
                        // so 30fps GOPs always decode cleanly for VP8 or H.264.
                        let kf_pos = t.2.iter().position(|f| is_video_keyframe(&t.0, f));
                        kf_pos.is_some_and(|pos| t.2.len() >= pos + 6)
                    })
                }
            })
            .await;
            if got_frames
                && let Some((codec, _, frames)) =
                    col_bob_c.video_by_mid.lock().await.get(&mid).cloned()
            {
                let start = frames
                    .iter()
                    .position(|f| is_video_keyframe(&codec, f))
                    .unwrap_or(0);
                if let Ok((w, h, cnt, _)) =
                    decode_video_frames_to_png(&codec, &frames[start..], &out_base.join(tag))
                {
                    last = (w, h, cnt);
                    if cnt >= 3 && pred(w, h) {
                        return Ok((w, h, cnt));
                    }
                }
            }
            tokio::time::sleep(Duration::from_millis(250)).await;
        }
        Err(last)
    };

    // 1. Thumbnail viewport (196x114) -> LiveKit SFU switches Bob to LOW (`q`, 320x180)
    bob_cmd_tx
        .send(WebRtcMediaCommand::SetRemoteVideoViewport {
            mid: alice_cam_mid_on_bob.clone(),
            width: 196,
            height: 114,
            visible: true,
            priority: 2,
        })
        .await
        .unwrap();
    let (low_w, low_h, low_cnt) = wait_for_bob_dims(
        alice_cam_mid_on_bob.clone(),
        "bob_sim_low",
        out_dir.clone(),
        Arc::clone(col_bob),
        |w, h| (280..=360).contains(&w) && (160..=210).contains(&h),
    )
    .await
    .unwrap_or_else(|last| {
        panic!("[L4b] Bob did not switch down to LOW q (320x180) for 196x114 thumbnail viewport, last={last:?}")
    });
    println!(
        "[LK-LIVE][L4b] Thumbnail viewport (196x114) -> decoded {low_w}x{low_h} ({low_cnt} frames)"
    );

    // 2. Medium gallery viewport (640x360) -> LiveKit SFU switches Bob to MEDIUM (`h`, 640x360)
    bob_cmd_tx
        .send(WebRtcMediaCommand::SetRemoteVideoViewport {
            mid: alice_cam_mid_on_bob.clone(),
            width: 640,
            height: 360,
            visible: true,
            priority: 2,
        })
        .await
        .unwrap();
    let (med_w, med_h, med_cnt) = wait_for_bob_dims(
        alice_cam_mid_on_bob.clone(),
        "bob_sim_med",
        out_dir.clone(),
        Arc::clone(col_bob),
        |w, h| (600..=680).contains(&w) && (320..=400).contains(&h),
    )
    .await
    .unwrap_or_else(|last| {
        panic!("[L4b] Bob did not switch to MEDIUM h (640x360) for 640x360 viewport, last={last:?}")
    });
    println!(
        "[LK-LIVE][L4b] Medium viewport (640x360) -> decoded {med_w}x{med_h} ({med_cnt} frames)"
    );

    // 3. Spotlight viewport (1280x720) -> LiveKit SFU upgrades Bob to HIGH (`f`, 1280x720)
    bob_cmd_tx
        .send(WebRtcMediaCommand::SetRemoteVideoViewport {
            mid: alice_cam_mid_on_bob.clone(),
            width: 1280,
            height: 720,
            visible: true,
            priority: 1,
        })
        .await
        .unwrap();
    let (hi_w, hi_h, hi_cnt) = wait_for_bob_dims(
        alice_cam_mid_on_bob.clone(),
        "bob_sim_high",
        out_dir.clone(),
        Arc::clone(col_bob),
        |w, h| w >= 1200 && h >= 680,
    )
    .await
    .unwrap_or_else(|last| {
        panic!(
            "[L4b] Bob did not upgrade to HIGH f (1280x720) for spotlight viewport, last={last:?}"
        )
    });
    println!(
        "[LK-LIVE][L4b] Spotlight viewport (1280x720) -> decoded {hi_w}x{hi_h} ({hi_cnt} frames)"
    );

    // 4. Hidden in Focus mode (visible=false) -> LiveKit pauses downstream RTP, then resumes on visible=true!
    bob_cmd_tx
        .send(WebRtcMediaCommand::SetRemoteVideoViewport {
            mid: alice_cam_mid_on_bob.clone(),
            width: 0,
            height: 0,
            visible: false,
            priority: 0,
        })
        .await
        .unwrap();
    tokio::time::sleep(Duration::from_millis(800)).await;
    let paused_start = col_bob.total_video_frames(&alice_cam_mid_on_bob).await;
    tokio::time::sleep(Duration::from_millis(1200)).await;
    let paused_end = col_bob.total_video_frames(&alice_cam_mid_on_bob).await;
    assert!(
        paused_end.saturating_sub(paused_start) <= 2,
        "[L4b] Expected LiveKit to pause Bob's video track when disabled=true (delta={})",
        paused_end.saturating_sub(paused_start)
    );

    bob_cmd_tx
        .send(WebRtcMediaCommand::SetRemoteVideoViewport {
            mid: alice_cam_mid_on_bob.clone(),
            width: 1280,
            height: 720,
            visible: true,
            priority: 1,
        })
        .await
        .unwrap();
    let (res_w, res_h, res_cnt) = wait_for_bob_dims(
        alice_cam_mid_on_bob.clone(),
        "bob_sim_resumed",
        out_dir.clone(),
        Arc::clone(col_bob),
        |w, h| w >= 1200 && h >= 680,
    )
    .await
    .unwrap_or_else(|last| {
        panic!("[L4b] Bob did not resume at HIGH f (1280x720) after re-enabling viewport, last={last:?}")
    });
    println!(
        "[LK-LIVE][L4b] PASS: Receive-side Adaptive Stream switched live {low_w}x{low_h} -> {med_w}x{med_h} -> {hi_w}x{hi_h} -> paused (delta={}) -> resumed {res_w}x{res_h} ({res_cnt} frames)!",
        paused_end.saturating_sub(paused_start)
    );

    // -------------------------------------------------------------------------
    // L4c. Server-Driven Publisher Simulcast Pausing (LiveKit SubscribedQualityUpdate)
    // -------------------------------------------------------------------------
    // When EVERY subscriber (both Bob AND Carol) only needs LOW (`196x114`), real Docker
    // LiveKit v1.13+ sends `SubscribedQualityUpdate` disabling `h`/`f` on Alice so her
    // publisher pauses unsubscribed HD encoders at 0% CPU — and cleanly resumes `f` when
    // Bob switches back to spotlight (`1280x720`)!
    let alice_cam_mid_on_carol = {
        let g = col_carol.video_by_mid.lock().await;
        g.keys()
            .next()
            .cloned()
            .expect("[L4c] Carol must have an active inbound video mid for Alice")
    };
    bob_cmd_tx
        .send(WebRtcMediaCommand::SetRemoteVideoViewport {
            mid: alice_cam_mid_on_bob.clone(),
            width: 196,
            height: 114,
            visible: true,
            priority: 2,
        })
        .await
        .unwrap();
    carol_cmd_tx
        .send(WebRtcMediaCommand::SetRemoteVideoViewport {
            mid: alice_cam_mid_on_carol.clone(),
            width: 196,
            height: 114,
            visible: true,
            priority: 2,
        })
        .await
        .unwrap();
    let sfu_paused_hd = wait_for(12, || async {
        let mask = alice_sfu_mask.load(Ordering::Relaxed);
        (mask & conflux_media::SIMULCAST_MASK_F) == 0
            && !alice_cam.active_simulcast_rids().iter().any(|r| r == "f")
    })
    .await;
    println!(
        "[LK-LIVE][L4c] After both Bob & Carol requested 196x114 LOW: alice_sfu_mask={:#05b}, active_rids={:?}",
        alice_sfu_mask.load(Ordering::Relaxed),
        alice_cam.active_simulcast_rids(),
    );
    assert!(
        sfu_paused_hd,
        "[L4c] Expected live LiveKit SubscribedQualityUpdate to pause Alice's unsubscribed `f` layer (mask={:#05b}, active={:?})",
        alice_sfu_mask.load(Ordering::Relaxed),
        alice_cam.active_simulcast_rids()
    );

    // Now Bob requests Spotlight 1280x720 again -> LiveKit re-enables `f` on Alice and Bob decodes 1280x720!
    bob_cmd_tx
        .send(WebRtcMediaCommand::SetRemoteVideoViewport {
            mid: alice_cam_mid_on_bob.clone(),
            width: 1280,
            height: 720,
            visible: true,
            priority: 1,
        })
        .await
        .unwrap();
    let sfu_resumed_hd = wait_for(10, || async {
        let mask = alice_sfu_mask.load(Ordering::Relaxed);
        (mask & conflux_media::SIMULCAST_MASK_F) != 0
            && alice_cam.active_simulcast_rids().iter().any(|r| r == "f")
    })
    .await;
    assert!(
        sfu_resumed_hd,
        "[L4c] Expected live LiveKit SubscribedQualityUpdate to resume Alice's `f` layer when Bob expanded to 1280x720"
    );
    let (res2_w, res2_h, res2_cnt) = wait_for_bob_dims(
        alice_cam_mid_on_bob.clone(),
        "bob_sim_sfu_resumed",
        out_dir.clone(),
        Arc::clone(col_bob),
        |w, h| w >= 1200 && h >= 680,
    )
    .await
    .unwrap_or_else(|last| {
        panic!("[L4c] Bob did not decode resumed 1280x720 HIGH layer after SFU unpaused Alice `f`, last={last:?}")
    });
    println!(
        "[LK-LIVE][L4c] PASS: LiveKit SubscribedQualityUpdate paused unsubscribed `f` layer on Alice and resumed to {res2_w}x{res2_h} ({res2_cnt} frames) on Bob!"
    );
}
