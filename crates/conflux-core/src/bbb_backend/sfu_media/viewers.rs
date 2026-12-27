use super::*;

pub(super) struct RemoteViewersCtx {
    pub(super) bbb_events: broadcast::Receiver<BbbEvent>,
    pub(super) bbb_client_view: conflux_bbb::BbbClient,
    pub(super) ws_sfu_view: String,
    pub(super) tok_view: String,
    pub(super) cookie_view: Option<String>,
    pub(super) self_uid_view: String,
    pub(super) inbound_tx_cam: broadcast::Sender<conflux_media::webrtc::WebRtcInboundSample>,
    pub(super) local_sharing_view: Arc<std::sync::atomic::AtomicBool>,
    pub(super) quality_for_cam_policy: Arc<conflux_media::AdaptiveVideoQuality>,
    pub(super) viewport_vis_rx: mpsc::Receiver<(String, bool)>,
    pub(super) sfu_closed_view: Arc<std::sync::atomic::AtomicBool>,
    pub(super) remote_cams_bg: RemoteCamMap,
    pub(super) remote_screen_bg: Arc<std::sync::Mutex<Option<(BbbSfuClient, WebRtcHandle)>>>,
    pub(super) shared_video_sfu_view: SharedVideoSfuSlot,
    pub(super) bind_addr: SocketAddr,
    pub(super) speakers_tx: broadcast::Sender<Vec<(String, f32)>>,
}

pub(super) fn spawn_remote_viewers_task(ctx: RemoteViewersCtx) -> tokio::task::JoinHandle<()> {
    let RemoteViewersCtx {
        mut bbb_events,
        bbb_client_view,
        ws_sfu_view,
        tok_view,
        cookie_view,
        self_uid_view,
        inbound_tx_cam,
        local_sharing_view,
        quality_for_cam_policy,
        mut viewport_vis_rx,
        sfu_closed_view,
        remote_cams_bg,
        remote_screen_bg,
        shared_video_sfu_view,
        bind_addr,
        speakers_tx,
    } = ctx;
    tokio::spawn(async move {
        // Seed with already-active remote cameras & screenshare so late-starting media bridges
        // never miss streams that were started before we joined!
        let mut initial_events: Vec<BbbEvent> = Vec::new();
        let existing_cams = bbb_client_view.active_camera_streams().await;
        if !existing_cams.is_empty() {
            initial_events.push(BbbEvent::CameraStreamsUpdated(existing_cams));
        }
        if bbb_client_view.has_active_screenshare().await {
            initial_events.push(BbbEvent::ScreenShareStarted {
                presenter_id: "presenter".into(),
                presenter_name: "Presenter".into(),
            });
        }
        let initial_speakers: Vec<(String, f32)> = bbb_client_view
            .participants()
            .await
            .into_iter()
            .filter(|p| p.talking && p.id != self_uid_view)
            .map(|p| (p.display_name, 0.85))
            .collect();
        if !initial_speakers.is_empty() {
            let _ = speakers_tx.send(initial_speakers);
        }
        let connecting_cams: Arc<Mutex<HashSet<String>>> = Arc::new(Mutex::new(HashSet::new()));
        let shared_wanted_ids: Arc<std::sync::Mutex<HashSet<String>>> =
            Arc::new(std::sync::Mutex::new(HashSet::new()));
        let mut latest_streams: Vec<(String, String, String)> = Vec::new();
        let mut prev_active_ids: HashSet<String> = HashSet::new();
        let mut hidden_mids: HashSet<String> = HashSet::new();
        let mut cam_policy = bbb_client_view.camera_quality_policy().await;
        let mut is_privileged = bbb_client_view.is_presenter().await;
        let mut last_threshold_change: Option<tokio::time::Instant> = None;
        let mut initial_iter = initial_events.into_iter();
        let mut viewer_tasks: tokio::task::JoinSet<()> = tokio::task::JoinSet::new();
        loop {
            // Reap completed viewer handshake tasks so JoinSet stays bounded; dropping
            // `remote_cam_task` aborts all in-flight viewer handshakes immediately.
            while viewer_tasks.try_join_next().is_some() {}
            let mut reconcile_cameras = false;
            let ev_opt: Option<BbbEvent> = if let Some(seed_ev) = initial_iter.next() {
                Some(seed_ev)
            } else {
                tokio::select! {
                    res = bbb_events.recv() => match res {
                        Ok(ev) => Some(ev),
                        Err(broadcast::error::RecvError::Lagged(skipped)) => {
                            warn!(skipped, "BBB 3.0 SFU remote-viewer event receiver lagged");
                            continue;
                        }
                        Err(broadcast::error::RecvError::Closed) => break,
                    },
                    maybe_vis = viewport_vis_rx.recv() => {
                        if let Some((mid, visible)) = maybe_vis {
                            let changed = if visible {
                                hidden_mids.remove(&mid)
                            } else {
                                hidden_mids.insert(mid)
                            };
                            if changed {
                                reconcile_cameras = true;
                            }
                        }
                        None
                    }
                }
            };
            if let Some(ev) = ev_opt {
                match ev {
                    BbbEvent::ScreenShareStarted { .. } => {
                        if local_sharing_view.load(std::sync::atomic::Ordering::Relaxed)
                            || remote_screen_bg.lock().is_ok_and(|g| g.is_some())
                        {
                            continue;
                        }
                        let Some((meeting_id, voice_conf, user_id, user_name)) =
                            bbb_client_view.screenshare_context().await
                        else {
                            warn!(
                                "Skipping BBB 3.0 SFU screenshare viewer: missing meeting/voiceBridge context"
                            );
                            continue;
                        };
                        let Ok(sfu) = BbbSfuClient::connect_with_cookie(
                            &ws_sfu_view,
                            &tok_view,
                            cookie_view.as_deref(),
                        )
                        .await
                        else {
                            continue;
                        };
                        let remote_has_audio = bbb_client_view.active_screenshare_has_audio().await;
                        let params = SfuScreenshareParams {
                            internal_meeting_id: &meeting_id,
                            voice_bridge: &voice_conf,
                            user_name: &user_name,
                            caller_name: &user_id,
                            has_audio: remote_has_audio,
                            content_type: "screenshare",
                            bitrate: 1500,
                            width: 0,
                            height: 0,
                        };
                        match sfu.start_screenshare_viewer(&params).await {
                            Ok(offer_sdp) => {
                                let clean_offer = sanitize_sfu_sdp(&offer_sdp, "0");
                                match WebRtcPeer::accept_offer(&clean_offer, bind_addr).await {
                                    Ok((peer, ans_sdp)) => {
                                        if sfu
                                            .send_screenshare_subscriber_answer(
                                                &voice_conf,
                                                &user_id,
                                                &ans_sdp,
                                            )
                                            .await
                                            .is_ok()
                                        {
                                            let mut handle = peer.start();
                                            let mut ss_rx = std::mem::replace(
                                                &mut handle.inbound_rx,
                                                mpsc::channel(1).1,
                                            );
                                            let fwd = inbound_tx_cam.clone();
                                            tokio::spawn(async move {
                                                while let Some(mut sample) = ss_rx.recv().await {
                                                    if sample.kind == WebRtcMediaKind::Audio {
                                                        sample.mid =
                                                            "screenshare-audio".to_string();
                                                    } else {
                                                        sample.mid = "screenshare".to_string();
                                                        sample.label =
                                                            Some("Screen Share".to_string());
                                                    }
                                                    let _ = fwd.send(sample);
                                                }
                                            });
                                            info!(
                                                has_audio = remote_has_audio,
                                                "Subscribed to remote BBB 3.0 SFU screen share"
                                            );
                                            if sfu_closed_view
                                                .load(std::sync::atomic::Ordering::Relaxed)
                                            {
                                                handle.stop();
                                                sfu.close();
                                            } else if let Ok(mut g) = remote_screen_bg.lock() {
                                                *g = Some((sfu, handle));
                                            }
                                        } else {
                                            sfu.close();
                                        }
                                    }
                                    Err(e) => {
                                        warn!(error = %e, "BBB 3.0 SFU screenshare accept_offer failed");
                                        sfu.close();
                                    }
                                }
                            }
                            Err(e) => {
                                warn!(error = %e, "BBB 3.0 SFU screenshare viewer start failed");
                                sfu.close();
                            }
                        }
                    }
                    BbbEvent::ScreenShareStopped { .. } => {
                        let taken = remote_screen_bg.lock().ok().and_then(|mut g| g.take());
                        if let Some((sfu, peer)) = taken {
                            peer.stop();
                            sfu.close();
                            let _ = inbound_tx_cam
                                .send(WebRtcInboundSample::video_ended("screenshare"));
                            let _ = inbound_tx_cam
                                .send(WebRtcInboundSample::audio_ended("screenshare-audio"));
                            info!("Stopped remote BBB 3.0 SFU screen share viewer");
                        }
                    }
                    BbbEvent::CameraQualityPolicyUpdated(pol) => {
                        cam_policy = pol;
                        reconcile_cameras = true;
                    }
                    BbbEvent::SelfRoleUpdated { is_presenter, .. } => {
                        if is_privileged != is_presenter {
                            is_privileged = is_presenter;
                            reconcile_cameras = true;
                        }
                    }
                    BbbEvent::CameraStreamsUpdated(streams) => {
                        latest_streams = streams;
                        reconcile_cameras = true;
                    }
                    BbbEvent::ActiveSpeakersChanged(speakers) => {
                        let _ = speakers_tx.send(speakers);
                    }
                    _ => {}
                }
            }
            if reconcile_cameras {
                // 1. Outbound BBB 3.0 `cameraQualityThresholds` bitrate + resolution step-down / restore
                //    (debounced by `cam_policy.debounce_ms` to avoid resolution thrashing).
                let cap_bps = cam_policy
                    .resolve_bitrate_cap_bps(latest_streams.len(), is_privileged)
                    .unwrap_or(0);
                let max_h = cam_policy
                    .resolve_max_height(latest_streams.len(), is_privileged)
                    .unwrap_or(0);
                let debounce_ok = last_threshold_change.is_none_or(|t| {
                    t.elapsed() >= std::time::Duration::from_millis(cam_policy.debounce_ms)
                });
                if (cap_bps != quality_for_cam_policy.external_cap_bps()
                    || max_h != quality_for_cam_policy.external_max_height())
                    && debounce_ok
                {
                    last_threshold_change = Some(tokio::time::Instant::now());
                    let applied = quality_for_cam_policy.set_external_cap_bps(cap_bps);
                    let applied_h = quality_for_cam_policy.set_external_max_height(max_h);
                    info!(
                        active_cameras = latest_streams.len(),
                        cap_kbps = cap_bps / 1000,
                        applied_kbps = applied / 1000,
                        max_height = applied_h,
                        is_privileged,
                        "BBB 3.0 cameraQualityThresholds updated outbound bitrate & resolution cap"
                    );
                }

                // 2. Inbound BBB 3.0 webcam pagination & Focus-mode visibility subscription
                let all_active_ids: HashSet<String> =
                    latest_streams.iter().map(|(s, _, _)| s.clone()).collect();
                // Prune departed cameras from `hidden_mids` so it never grows unboundedly,
                // and emit `video_ended` for any remote camera that stopped while paused
                // off-screen (already absent from `remote_cams_bg`) so no frozen zombie tile
                // lingers on stage.
                for gone in prev_active_ids.difference(&all_active_ids) {
                    let is_self_cam =
                        *gone == self_uid_view || gone.starts_with(&format!("{self_uid_view}_"));
                    if !is_self_cam && !remote_cams_bg.lock().is_ok_and(|m| m.contains_key(gone)) {
                        let _ = inbound_tx_cam.send(WebRtcInboundSample::video_ended(gone.clone()));
                    }
                }
                hidden_mids.retain(|m| all_active_ids.contains(m));
                prev_active_ids = all_active_ids.clone();
                let max_subs = if cam_policy.pagination_enabled {
                    cam_policy.max_visible_webcams.max(1)
                } else {
                    usize::MAX
                };
                let mut wanted_streams: Vec<(String, String, String)> = Vec::new();
                for (stream_id, user_id, user_name) in &latest_streams {
                    if *user_id == self_uid_view
                        || *stream_id == self_uid_view
                        || stream_id.starts_with(&format!("{self_uid_view}_"))
                    {
                        continue;
                    }
                    if hidden_mids.contains(stream_id) {
                        continue;
                    }
                    if wanted_streams.len() >= max_subs {
                        break;
                    }
                    wanted_streams.push((stream_id.clone(), user_id.clone(), user_name.clone()));
                }
                let wanted_ids: HashSet<String> =
                    wanted_streams.iter().map(|(s, _, _)| s.clone()).collect();
                if let Ok(mut sw) = shared_wanted_ids.lock() {
                    *sw = wanted_ids.clone();
                }

                let mut stopped_viewers: Vec<(String, Arc<BbbSfuClient>, WebRtcHandle)> =
                    Vec::new();
                if let Ok(mut map) = remote_cams_bg.lock() {
                    let drop_ids: Vec<String> = map
                        .keys()
                        .filter(|k| !wanted_ids.contains(*k))
                        .cloned()
                        .collect();
                    for sid in drop_ids {
                        if let Some((sfu, peer)) = map.remove(&sid) {
                            // Only emit `video_ended` if the remote user actually stopped
                            // their camera; when merely paused by pagination/Focus-mode,
                            // preserve the tile slot so returning restores smoothly.
                            if !all_active_ids.contains(&sid) {
                                let _ = inbound_tx_cam
                                    .send(WebRtcInboundSample::video_ended(sid.clone()));
                            } else {
                                info!(%sid, "Paused off-screen BBB 3.0 SFU webcam viewer");
                            }
                            stopped_viewers.push((sid, sfu, peer));
                        }
                    }
                }
                for (sid, sfu, peer) in stopped_viewers {
                    tokio::spawn(async move {
                        peer.stop_graceful().await;
                        let _ = sfu
                            .stop_media(SfuMediaType::Video, SfuRole::Viewer, Some(&sid))
                            .await;
                    });
                }
                for (stream_id, _user_id, user_name) in wanted_streams {
                    if remote_cams_bg
                        .lock()
                        .is_ok_and(|m| m.contains_key(&stream_id))
                        || !connecting_cams.lock().await.insert(stream_id.clone())
                    {
                        continue;
                    }
                    // Spawn per-camera SFU subscription over the single multiplexed video WS
                    let ws_sfu_c = ws_sfu_view.clone();
                    let tok_c = tok_view.clone();
                    let cookie_c = cookie_view.clone();
                    let bbb_stuns_c = bbb_client_view.clone();
                    let video_sfu_slot_c = Arc::clone(&shared_video_sfu_view);
                    let inbound_c = inbound_tx_cam.clone();
                    let cams_c = Arc::clone(&remote_cams_bg);
                    let conn_c = Arc::clone(&connecting_cams);
                    let closed_c = Arc::clone(&sfu_closed_view);
                    let wanted_c = Arc::clone(&shared_wanted_ids);
                    viewer_tasks.spawn(async move {
                        let res: Option<(Arc<BbbSfuClient>, WebRtcHandle)> = async {
                            // Refresh `/bigbluebutton/api/stuns` before opening each viewer PeerConnection
                            // to match official BBB 3.0 HTML5 ICE config fetching.
                            let _ = bbb_stuns_c.fetch_turn_servers().await;
                            let sfu = get_or_connect_video_sfu(
                                &video_sfu_slot_c,
                                &ws_sfu_c,
                                &tok_c,
                                cookie_c.as_deref(),
                            )
                            .await?;
                            let Ok(offer_sdp) = sfu.start_video_viewer(&stream_id).await else {
                                return None;
                            };
                            let clean_offer = sanitize_sfu_sdp(&offer_sdp, "0");
                            let Ok((peer, ans_sdp)) =
                                WebRtcPeer::accept_offer(&clean_offer, bind_addr).await
                            else {
                                let _ = sfu
                                    .stop_media(
                                        SfuMediaType::Video,
                                        SfuRole::Viewer,
                                        Some(&stream_id),
                                    )
                                    .await;
                                return None;
                            };
                            if sfu
                                .send_video_subscriber_answer(&stream_id, &ans_sdp)
                                .await
                                .is_err()
                            {
                                let _ = sfu
                                    .stop_media(
                                        SfuMediaType::Video,
                                        SfuRole::Viewer,
                                        Some(&stream_id),
                                    )
                                    .await;
                                return None;
                            }
                            let mut handle = peer.start();
                            let mut cam_rx =
                                std::mem::replace(&mut handle.inbound_rx, mpsc::channel(1).1);
                            let sid_tag = stream_id.clone();
                            let label_tag = if user_name.trim().is_empty() {
                                "Participant".to_string()
                            } else {
                                user_name
                            };
                            tokio::spawn(async move {
                                while let Some(mut sample) = cam_rx.recv().await {
                                    sample.mid = sid_tag.clone();
                                    sample.label = Some(label_tag.clone());
                                    let _ = inbound_c.send(sample);
                                }
                            });
                            Some((sfu, handle))
                        }
                        .await;
                        conn_c.lock().await.remove(&stream_id);
                        if let Some((sfu, handle)) = res {
                            // Check `closed_c` AND `wanted_c` while holding `cams_c` so a camera
                            // that departed/hid mid-handshake can never leak a zombie viewer.
                            let keep = if let Ok(mut m) = cams_c.lock() {
                                let still_wanted =
                                    wanted_c.lock().is_ok_and(|w| w.contains(&stream_id));
                                if closed_c.load(std::sync::atomic::Ordering::Relaxed)
                                    || !still_wanted
                                {
                                    false
                                } else {
                                    info!(%stream_id, "Subscribed to remote BBB 3.0 SFU webcam");
                                    m.insert(stream_id.clone(), (sfu.clone(), handle));
                                    return;
                                }
                            } else {
                                false
                            };
                            if !keep {
                                handle.stop_graceful().await;
                                let _ = sfu
                                    .stop_media(
                                        SfuMediaType::Video,
                                        SfuRole::Viewer,
                                        Some(&stream_id),
                                    )
                                    .await;
                            }
                        }
                    });
                }
            }
        }
    })
}
