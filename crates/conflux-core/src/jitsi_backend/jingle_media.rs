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
    pub(super) remote_tracks: Arc<Mutex<Vec<UnifiedPlanRemoteTrack>>>,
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
    let initial_tracks = ctx.remote_tracks.lock().await.clone();
    let offer_sdp =
        jingle_to_unified_plan_sdp_full(offer, &initial_tracks, &ctx.simulcast_rids, local_screen);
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
    // Resolve STUN servers from Jitsi `/config.js` + XEP-0215 `extdisco:2` (IPv4 & IPv6)
    let mut stun_addrs: Vec<SocketAddr> = Vec::new();
    for raw in ctx.client.stun_urls().await {
        let no_query = raw.split('?').next().unwrap_or(&raw).trim();
        let host_port = no_query
            .trim_start_matches("stuns:")
            .trim_start_matches("stun:")
            .trim_start_matches("//");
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
                if !stun_addrs.contains(&a) {
                    stun_addrs.push(a);
                }
            }
        }
    }
    let turn_servers: Vec<conflux_media::TurnServerConfig> = ctx
        .client
        .turn_servers()
        .await
        .into_iter()
        .filter_map(|(url, user, pass)| {
            conflux_media::TurnServerConfig::parse_ice_url(&url, &user, &pass)
        })
        .collect();
    let (peer, answer_sdp) = WebRtcPeer::accept_offer_with_ice_and_e2ee(
        &offer_sdp,
        ctx.bind_addr,
        true,
        Some(Arc::clone(&ctx.quality)),
        Some(Arc::clone(&ctx.sfu_subscribed_mask)),
        &stun_addrs,
        &turn_servers,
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
    ctx.client.mark_jingle_offer_accepted(&offer.sid).await;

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
    let remote_tracks_map = Arc::clone(&ctx.remote_tracks);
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
        // Task-local label + screenshare cache avoids per-video-frame async mutex & full-roster
        // clones (eliminating hundreds of lock acquisitions & thousands of String allocs/sec).
        let mut label_cache: HashMap<String, (String, bool)> = HashMap::new();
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
                        if let Some((cached, is_ss)) = label_cache.get(&sample.mid) {
                            sample.label = Some(cached.clone());
                            if *is_ss {
                                sample.kind = WebRtcMediaKind::ScreenVideo;
                            }
                        } else {
                            let is_ss = remote_tracks_map
                                .lock()
                                .await
                                .iter()
                                .find(|t| t.active && t.mid == sample.mid)
                                .is_some_and(UnifiedPlanRemoteTrack::is_screenshare);
                            let owner = mid_map.lock().await.get(&sample.mid).cloned();
                            if let Some(nick) = owner {
                                let name = client_lbl
                                    .participant_display_name(&nick)
                                    .await
                                    .unwrap_or(nick);
                                let resolved = if is_ss {
                                    format!("{name} (Screen Share)")
                                } else {
                                    name
                                };
                                if label_cache.len() >= 128 {
                                    label_cache.clear();
                                }
                                label_cache.insert(sample.mid.clone(), (resolved.clone(), is_ss));
                                sample.label = Some(resolved);
                            } else {
                                // Do not cache unresolved fallback labels so once `mid_to_owner`
                                // is populated the next frame resolves the real display name.
                                sample.label = Some(if is_ss {
                                    "Screen Share".to_string()
                                } else {
                                    "Jitsi Participant".to_string()
                                });
                            }
                            if is_ss {
                                sample.kind = WebRtcMediaKind::ScreenVideo;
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

fn is_jvb_bridge_ssrc(s: &JingleSsrc) -> bool {
    if let Some(o) = s.owner.as_deref() {
        let nick = o.split('/').next_back().unwrap_or(o);
        if nick.eq_ignore_ascii_case("jvb") {
            return true;
        }
        if !nick.is_empty() {
            return false;
        }
    }
    if let Some(m) = s.msid.as_deref() {
        if m.starts_with("mixedmslabel") {
            return true;
        }
        if !m.trim().is_empty() {
            return false;
        }
    }
    s.label.as_deref().is_none_or(|l| l.trim().is_empty())
}

/// Partitions a Jingle `session-initiate` into:
/// - `stripped_base`: the base offer containing only JVB bridge/dummy sources (`jvb` /
///   `mixedmslabel*`) for the primary `m=audio`/`m=video` sections, and
/// - `initial_remotes`: a synthetic stanza containing all pre-existing participants' remote
///   audio/video sources (for late-join into an already-active Jitsi room) so they are promoted
///   into dedicated Unified Plan `remote_tracks` + `mid_to_owner` entries from the first SDP.
pub(super) fn partition_jingle_session_initiate(
    offer: &JingleStanza,
) -> (JingleStanza, JingleStanza) {
    let mut stripped = offer.clone();
    let mut remotes = offer.clone();
    remotes.contents.clear();

    for content in &mut stripped.contents {
        if content.ssrcs.is_empty() || (content.media != "audio" && content.media != "video") {
            continue;
        }
        // Mark any SSRC explicitly attributed to a non-JVB participant, then propagate across
        // `FID`/`SIM` `ssrc_groups` so unattributed companion RTX SSRCs move with their primary.
        let mut is_remote: Vec<bool> = content
            .ssrcs
            .iter()
            .map(|s| !is_jvb_bridge_ssrc(s))
            .collect();
        let ssrc_idx: HashMap<&str, usize> = content
            .ssrcs
            .iter()
            .enumerate()
            .map(|(i, s)| (s.ssrc.as_str(), i))
            .collect();
        let mut changed = true;
        while changed {
            changed = false;
            for g in &content.ssrc_groups {
                let any_remote = g
                    .ssrcs
                    .iter()
                    .filter_map(|sid| ssrc_idx.get(sid.as_str()))
                    .any(|&i| is_remote[i]);
                if any_remote {
                    for sid in &g.ssrcs {
                        if let Some(&i) = ssrc_idx.get(sid.as_str())
                            && !is_remote[i]
                        {
                            is_remote[i] = true;
                            changed = true;
                        }
                    }
                }
            }
        }
        if !is_remote.iter().any(|&r| r) {
            continue;
        }
        let mut jvb_ssrcs = Vec::new();
        let mut remote_ssrcs = Vec::new();
        let mut remote_set: std::collections::HashSet<String> = std::collections::HashSet::new();
        for (idx, s) in std::mem::take(&mut content.ssrcs).into_iter().enumerate() {
            if is_remote[idx] {
                remote_set.insert(s.ssrc.clone());
                remote_ssrcs.push(s);
            } else {
                jvb_ssrcs.push(s);
            }
        }
        let mut jvb_groups = Vec::new();
        let mut remote_groups = Vec::new();
        for g in std::mem::take(&mut content.ssrc_groups) {
            if g.ssrcs.iter().any(|sid| remote_set.contains(sid)) {
                remote_groups.push(g);
            } else {
                jvb_groups.push(g);
            }
        }
        content.ssrcs = jvb_ssrcs;
        content.ssrc_groups = jvb_groups;

        let mut rc = content.clone();
        rc.ssrcs = remote_ssrcs;
        rc.ssrc_groups = remote_groups;
        remotes.contents.push(rc);
    }

    (stripped, remotes)
}

/// Merges remote audio/video sources from a `source-add` (or extracted late-join
/// `session-initiate`) into `tracks` and `owner_map`. Returns `true` if any track was added.
pub(super) fn merge_jingle_sources_into_tracks(
    stanza: &JingleStanza,
    tracks: &mut Vec<UnifiedPlanRemoteTrack>,
    owner_map: &mut HashMap<String, String>,
) -> bool {
    let mut changed = false;

    for content in &stanza.contents {
        if content.ssrcs.is_empty() || (content.media != "audio" && content.media != "video") {
            continue;
        }
        // Group SSRCs belonging to the same stream so companion FID/SIM RTX/simulcast SSRCs
        // stay attached to their primary SSRC (even when Jicofo `json-encoded-sources` omits
        // `"m"`/`"v"` on secondary SSRCs), while a participant's camera (`-v0`) and simultaneous
        // screenshare (`-v1` / `videoType="desktop"`) always produce distinct Unified Plan mids.
        let mut ssrc_to_idx: HashMap<&str, usize> = HashMap::with_capacity(content.ssrcs.len());
        for (idx, s) in content.ssrcs.iter().enumerate() {
            ssrc_to_idx.insert(s.ssrc.as_str(), idx);
        }
        let mut parent: Vec<usize> = (0..content.ssrcs.len()).collect();
        let find_root = |parent: &mut Vec<usize>, mut x: usize| -> usize {
            while parent[x] != x {
                parent[x] = parent[parent[x]];
                x = parent[x];
            }
            x
        };
        let union_idx = |parent: &mut Vec<usize>, a: usize, b: usize| {
            let ra = find_root(parent, a);
            let rb = find_root(parent, b);
            if ra != rb {
                parent[rb] = ra;
            }
        };
        // 1. Unify SSRCs explicitly linked by `FID` / `SIM` `ssrc-group`s.
        let mut in_ssrc_group = vec![false; content.ssrcs.len()];
        for g in &content.ssrc_groups {
            let mut first: Option<usize> = None;
            for sid in &g.ssrcs {
                if let Some(&idx) = ssrc_to_idx.get(sid.as_str()) {
                    in_ssrc_group[idx] = true;
                    if let Some(f) = first {
                        union_idx(&mut parent, f, idx);
                    } else {
                        first = Some(idx);
                    }
                }
            }
        }
        // 2. Unify SSRCs sharing the same `(owner_nick, source_key)` — preferring Jitsi
        //    `source-name` (`label`, e.g. `alice-v0` vs `alice-v1`) over `msid` because Jicofo
        //    `json-encoded-sources` puts `"n"` on all SSRCs of a track and `"m"` only on primary.
        //    Skip bare (`source_key.is_empty()`) SSRCs already linked by `FID`/`SIM` in Step 1 so
        //    two disjoint `FID` groups with unattributed RTX SSRCs never bridge together.
        let mut key_first: HashMap<(String, String, bool), usize> = HashMap::new();
        let mut owners: Vec<(String, bool)> = Vec::with_capacity(content.ssrcs.len());
        for (idx, s) in content.ssrcs.iter().enumerate() {
            let explicit_owner = s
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
                });
            let has_explicit_owner = explicit_owner.is_some();
            let owner_nick = explicit_owner.unwrap_or_else(|| format!("ssrc{}", s.ssrc));
            let source_key = s
                .label
                .as_deref()
                .filter(|l| !l.is_empty())
                .or_else(|| {
                    s.msid.as_deref().and_then(|m| {
                        m.split_whitespace()
                            .nth(1)
                            .or_else(|| m.split_whitespace().next())
                    })
                })
                .unwrap_or("")
                .to_string();
            let desktop_tiebreak = if source_key.is_empty() {
                s.is_desktop()
            } else {
                false
            };
            if !(source_key.is_empty() && in_ssrc_group[idx]) {
                let key = (owner_nick.clone(), source_key, desktop_tiebreak);
                if let Some(&prev) = key_first.get(&key) {
                    union_idx(&mut parent, prev, idx);
                } else {
                    key_first.insert(key, idx);
                }
            }
            owners.push((owner_nick, has_explicit_owner));
        }
        let mut by_root: Vec<(usize, String, bool, Vec<JingleSsrc>)> = Vec::new();
        for (idx, s) in content.ssrcs.iter().enumerate() {
            let root = find_root(&mut parent, idx);
            let (ref own, explicit) = owners[idx];
            if let Some((_, existing_own, existing_exp, list)) =
                by_root.iter_mut().find(|(r, _, _, _)| *r == root)
            {
                if !*existing_exp && explicit {
                    *existing_own = own.clone();
                    *existing_exp = true;
                }
                list.push(s.clone());
            } else {
                by_root.push((root, own.clone(), explicit, vec![s.clone()]));
            }
        }

        for (_, owner_nick, _, ssrcs) in by_root {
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

    changed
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
    let changed = merge_jingle_sources_into_tracks(src_add, &mut tracks, &mut owner_map);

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
