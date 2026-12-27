use super::*;

pub(super) struct JingleMediaCtx {
    pub(super) client: JitsiClient,
    pub(super) bind_addr: SocketAddr,
    pub(super) inbound_tx: broadcast::Sender<WebRtcInboundSample>,
    pub(super) speakers_tx: broadcast::Sender<Vec<(String, f32)>>,
    pub(super) sink_tx: tokio::sync::watch::Sender<
        Option<mpsc::Sender<conflux_media::webrtc::WebRtcOutboundSample>>,
    >,
    pub(super) active_peer: Arc<Mutex<Option<JitsiActivePeer>>>,
    pub(super) mid_to_owner: Arc<Mutex<HashMap<String, String>>>,
    pub(super) colibri_tx: Arc<Mutex<Option<mpsc::Sender<String>>>>,
    pub(super) colibri_task: Arc<Mutex<Option<AbortOnDrop>>>,
    pub(super) bridge_keyframe_flag: Arc<AtomicBool>,
    pub(super) bridge_screen_keyframe_flag: Arc<AtomicBool>,
    pub(super) quality: Arc<AdaptiveVideoQuality>,
    pub(super) sfu_subscribed_mask: Arc<AtomicU8>,
    pub(super) codec_tx: tokio::sync::watch::Sender<VideoCodec>,
    pub(super) sim_tx: tokio::sync::watch::Sender<Vec<String>>,
    pub(super) simulcast_rids: Vec<&'static str>,
    pub(super) e2ee: Option<conflux_media::SharedFrameCryptor>,
    pub(super) publish_only: bool,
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

/// Resolves a JVB Colibri `DominantSpeakerEndpointChangeEvent` endpoint ID (MUC nick) to the
/// participant's display name and publishes it on `speakers_tx` (clearing remote highlight when
/// the local endpoint becomes dominant speaker).
pub(super) async fn emit_jitsi_dominant_speaker(
    client: &JitsiClient,
    speakers_tx: &broadcast::Sender<Vec<(String, f32)>>,
    endpoint_id: &str,
) {
    let local_nick = client.local_nick().await;
    if endpoint_id == local_nick {
        let _ = speakers_tx.send(Vec::new());
        return;
    }
    let resolved = client
        .participant_display_name(endpoint_id)
        .await
        .unwrap_or_else(|| endpoint_id.to_string());
    let _ = speakers_tx.send(vec![(resolved, 0.9)]);
}

pub(super) async fn accept_jingle_offer(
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
    let (init_default_h, init_last_n) = if ctx.publish_only { (0, 0) } else { (720, 12) };
    let has_colibri_ws = if let Some(ws_url) = offer
        .contents
        .iter()
        .find_map(|c| c.colibri_ws_url.as_ref())
        .cloned()
    {
        let (ws_tx, h) =
            ctx.client
                .spawn_colibri_ws_with_constraints(ws_url, init_default_h, init_last_n);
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
    // (using Chrome/lib-jitsi-meet's exact DataChannel label `"JVB data channel"`).
    if !has_colibri_ws {
        let constraints_json = build_colibri_receiver_constraints(&[], init_default_h, init_last_n)
            .to_string()
            .into_bytes();
        let _ = handle
            .send_data("JVB data channel", false, constraints_json)
            .await;
    }

    let fwd_tx = ctx.inbound_tx.clone();
    let speakers_tx_dc = ctx.speakers_tx.clone();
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
        // Task-local label cache avoids per-video-frame async mutex & full-roster clones
        // (eliminating hundreds of lock acquisitions & thousands of String allocs/sec).
        let mut label_cache: HashMap<String, String> = HashMap::new();
        let mut dc_open = true;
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
                    if sample.is_ended() {
                        label_cache.remove(&sample.mid);
                    } else if sample.kind != WebRtcMediaKind::Audio && sample.label.is_none() {
                        if let Some(cached) = label_cache.get(&sample.mid) {
                            sample.label = Some(cached.clone());
                        } else {
                            let owner = mid_map.lock().await.get(&sample.mid).cloned();
                            if let Some(nick) = owner {
                                let resolved = client_lbl
                                    .participant_display_name(&nick)
                                    .await
                                    .unwrap_or(nick);
                                if label_cache.len() >= 128 {
                                    label_cache.clear();
                                }
                                label_cache.insert(sample.mid.clone(), resolved.clone());
                                sample.label = Some(resolved);
                            } else {
                                sample.label = Some("Jitsi Participant".to_string());
                            }
                        }
                    }
                    let _ = fwd_tx.send(sample);
                }
                maybe_dc = data_rx.recv(), if dc_open => {
                    let Some(dc) = maybe_dc else {
                        dc_open = false;
                        continue;
                    };
                    if let Ok(txt) = std::str::from_utf8(&dc.data) {
                        if let Some(ideal_h) = parse_colibri_sender_constraints(txt) {
                            apply_jitsi_sender_video_constraints(ideal_h, &quality_dc, &mask_dc);
                        } else if let Some(endpoint_id) = parse_colibri_dominant_speaker(txt) {
                            emit_jitsi_dominant_speaker(&client_lbl, &speakers_tx_dc, &endpoint_id)
                                .await;
                        }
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

pub(super) async fn apply_jingle_source_add(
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
            // Deduplicate by both `mid` and active `primary_ssrc` so re-sent `source-add` after
            // inactive-slot reuse (which retains the prior slot's `mid`) never creates duplicates.
            if tracks.iter().any(|t| {
                t.active && (t.mid == mid || t.ssrcs.iter().any(|s| s.ssrc == primary_ssrc))
            }) {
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
pub(super) async fn apply_jingle_source_remove(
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
pub(super) async fn deactivate_tracks_for_participant(
    nick: &str,
    base_offer: &Arc<Mutex<Option<JingleStanza>>>,
    remote_tracks: &Arc<Mutex<Vec<UnifiedPlanRemoteTrack>>>,
    mid_to_owner: &Arc<Mutex<HashMap<String, String>>>,
    inbound_tx: &broadcast::Sender<WebRtcInboundSample>,
    active_peer: &Arc<Mutex<Option<JitsiActivePeer>>>,
    simulcast_rids: &[&str],
    local_screen: Option<bool>,
) {
    // Acquire locks in canonical order (`base_offer` -> `remote_tracks` -> `mid_to_owner`)
    // matching `apply_jingle_source_add` / `apply_jingle_source_remove`.
    let base_guard = base_offer.lock().await;
    let mut tracks = remote_tracks.lock().await;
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
    let reoffer_sdp = base_guard
        .as_ref()
        .map(|base| jingle_to_unified_plan_sdp_full(base, &tracks, simulcast_rids, local_screen));
    drop(owner_map);
    drop(tracks);
    drop(base_guard);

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
