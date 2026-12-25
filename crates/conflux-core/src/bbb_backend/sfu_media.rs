use super::*;

type SharedVideoSfuSlot = Arc<Mutex<Option<Arc<BbbSfuClient>>>>;
type RemoteCamMap = Arc<std::sync::Mutex<HashMap<String, (Arc<BbbSfuClient>, WebRtcHandle)>>>;

impl BbbBackend {
    /// Connects full-duplex audio + on-demand webcam + remote webcam viewer streams over
    /// classic BigBlueButton 3.0's `/bbb-webrtc-sfu` (mediasoup) WebSocket signaling.
    pub(super) async fn start_sfu_media_bridge(
        &self,
        bind_addr: SocketAddr,
    ) -> CoreResult<ConferenceMediaBridge> {
        let (ws_sfu_url, token) = self
            .client
            .sfu_connection_info()
            .await
            .map_err(|e| CoreError::Protocol(e.to_string()))?;
        let cookie = self.client.sfu_cookie().await;
        let turn_servers: Vec<conflux_media::TurnServerConfig> = self
            .client
            .fetch_turn_servers()
            .await
            .into_iter()
            .filter_map(|(url, user, pass)| {
                conflux_media::TurnServerConfig::parse_ice_url(&url, &user, &pass)
            })
            .collect();
        let turn_servers_for_sfu = turn_servers.clone();

        // Connect audio SFU with one retry (e.g. immediately after returning from a breakout room);
        // keep video/screenshare bridge operational even if audio reconnect hits a transient error.
        let mut audio_pair: Option<(BbbSfuClient, WebRtcHandle)> = None;
        for attempt in 1..=2u8 {
            match BbbSfuClient::connect_with_cookie(&ws_sfu_url, &token, cookie.as_deref()).await {
                Ok(audio_sfu) => {
                    let peer_res = match audio_sfu
                        .start_audio_server_offered(SfuRole::SendRecv, true)
                        .await
                    {
                        Ok(server_offer_sdp) => {
                            let clean_offer = sanitize_sfu_sdp(&server_offer_sdp, "0");
                            match WebRtcPeer::accept_offer(&clean_offer, bind_addr).await {
                                Ok((peer, answer_sdp)) => {
                                    match audio_sfu
                                        .send_audio_subscriber_answer(
                                            SfuRole::SendRecv,
                                            &answer_sdp,
                                        )
                                        .await
                                    {
                                        Ok(_) => {
                                            info!(
                                                "Connected classic BBB 3.0 bbb-webrtc-sfu fullaudio (server-offered sendrecv)"
                                            );
                                            Ok(peer.start())
                                        }
                                        Err(e) => Err(e.to_string()),
                                    }
                                }
                                Err(e) => Err(e.to_string()),
                            }
                        }
                        Err(server_err) => {
                            warn!(error = %server_err, attempt, "Server-offered SFU audio failed, falling back to client-offered sendrecv");
                            match WebRtcPeer::new_offerer(WebRtcSessionConfig {
                                audio: true,
                                video: false,
                                direction: WebRtcDirection::SendRecv,
                                bind_addr,
                                opus_vp8_only: true,
                                verify_fingerprint: true,
                                turn_servers: turn_servers.clone(),
                                ..Default::default()
                            })
                            .await
                            {
                                Ok((mut peer, offer_sdp)) => {
                                    match audio_sfu
                                        .start_media(
                                            SfuMediaType::Audio,
                                            SfuRole::SendRecv,
                                            None,
                                            &offer_sdp,
                                        )
                                        .await
                                    {
                                        Ok(answer_sdp) => {
                                            let clean_ans = sanitize_sfu_sdp(
                                                &answer_sdp,
                                                peer.audio_mid_str().as_deref().unwrap_or("0"),
                                            );
                                            match peer.apply_answer(&clean_ans) {
                                                Ok(()) => Ok(peer.start()),
                                                Err(e) => Err(e.to_string()),
                                            }
                                        }
                                        Err(e) => Err(e.to_string()),
                                    }
                                }
                                Err(e) => Err(e.to_string()),
                            }
                        }
                    };
                    match peer_res {
                        Ok(peer) => {
                            audio_pair = Some((audio_sfu, peer));
                            break;
                        }
                        Err(err_msg) => {
                            warn!(error = %err_msg, attempt, "BBB 3.0 SFU audio handshake failed");
                            audio_sfu.close();
                        }
                    }
                }
                Err(e) => {
                    warn!(error = %e, attempt, "BBB 3.0 SFU audio WS connect failed");
                }
            }
            if attempt < 2 {
                tokio::time::sleep(std::time::Duration::from_millis(300)).await;
            }
        }
        if audio_pair.is_some() {
            // Emit official BBB 3.0 HTML5 `userSetListenOnlyInput(false)` asynchronously so
            // media bridge startup is never blocked waiting on a GraphQL ack.
            let bbb_lo = self.client.clone();
            tokio::spawn(async move {
                let _ = bbb_lo.set_listen_only_input(false).await;
            });
        } else {
            warn!(
                "Continuing BBB 3.0 SFU bridge with video/screenshare active (audio unavailable)"
            );
        }

        let (outbound_tx, mut outbound_rx) = mpsc::channel::<WebRtcOutboundSample>(128);
        let (inbound_tx, inbound_rx) = broadcast::channel::<WebRtcInboundSample>(512);
        let (_speakers_tx, speakers_rx) = broadcast::channel::<Vec<(String, f32)>>(16);
        let (cmd_tx, mut cmd_rx) = mpsc::channel::<WebRtcMediaCommand>(32);
        let (codec_tx, negotiated_video_codec) =
            tokio::sync::watch::channel(conflux_media::VideoCodec::Vp8);

        // Forward inbound SFU audio samples into the shared ConferenceMediaBridge
        let (audio_sfu_opt, audio_peer_opt) = match audio_pair {
            Some((sfu, peer)) => (Some(sfu), Some(peer)),
            None => (None, None),
        };
        let mut audio_peer_opt = audio_peer_opt;
        let audio_rx_task = if let Some(ref mut audio_peer) = audio_peer_opt {
            let mut audio_in_rx = std::mem::replace(&mut audio_peer.inbound_rx, mpsc::channel(1).1);
            let inbound_tx_audio = inbound_tx.clone();
            Some(tokio::spawn(async move {
                while let Some(sample) = audio_in_rx.recv().await {
                    let _ = inbound_tx_audio.send(sample);
                }
            }))
        } else {
            None
        };

        let (audio_out_tx, mut audio_out_rx) =
            tokio::sync::watch::channel::<Option<mpsc::Sender<WebRtcOutboundSample>>>(
                audio_peer_opt.as_ref().map(|p| p.outbound_tx.clone()),
            );
        let (cam_out_tx, mut cam_out_rx) =
            tokio::sync::watch::channel::<Option<mpsc::Sender<WebRtcOutboundSample>>>(None);
        let (screen_out_tx, mut screen_out_rx) =
            tokio::sync::watch::channel::<Option<mpsc::Sender<WebRtcOutboundSample>>>(None);
        let (screen_has_audio_tx, mut screen_has_audio_rx) = tokio::sync::watch::channel(false);

        // Lock-free outbound demuxer (zero mutex locks per frame, hot-swappable on SFU rebuild!)
        let outbound_router_task = tokio::spawn(async move {
            let mut active_audio_tx = audio_out_rx.borrow().clone();
            let mut active_cam_tx = cam_out_rx.borrow().clone();
            let mut active_screen_tx = screen_out_rx.borrow().clone();
            let mut active_screen_audio = *screen_has_audio_rx.borrow();
            loop {
                tokio::select! {
                    biased;
                    changed = audio_out_rx.changed() => {
                        if changed.is_ok() {
                            active_audio_tx = audio_out_rx.borrow_and_update().clone();
                        }
                    }
                    changed = cam_out_rx.changed() => {
                        if changed.is_ok() {
                            active_cam_tx = cam_out_rx.borrow_and_update().clone();
                        }
                    }
                    changed = screen_out_rx.changed() => {
                        if changed.is_ok() {
                            active_screen_tx = screen_out_rx.borrow_and_update().clone();
                        }
                    }
                    changed = screen_has_audio_rx.changed() => {
                        if changed.is_ok() {
                            active_screen_audio = *screen_has_audio_rx.borrow_and_update();
                        }
                    }
                    maybe_sample = outbound_rx.recv() => {
                        let Some(sample) = maybe_sample else {
                            break;
                        };
                        match sample.kind {
                            WebRtcMediaKind::Audio => {
                                if let Some(ref atx) = active_audio_tx {
                                    let _ = atx.try_send(sample);
                                }
                            }
                            WebRtcMediaKind::ScreenAudio => {
                                if active_screen_audio
                                    && let Some(ref stx) = active_screen_tx
                                {
                                    let _ = stx.try_send(sample);
                                }
                            }
                            WebRtcMediaKind::Video => {
                                if let Some(ref vtx) = active_cam_tx {
                                    let _ = vtx.try_send(sample);
                                }
                            }
                            WebRtcMediaKind::ScreenVideo => {
                                if let Some(ref stx) = active_screen_tx {
                                    let _ = stx.try_send(sample);
                                }
                            }
                        }
                    }
                }
            }
        });

        // Subscribe to remote BBB 3.0 camera streams (`user_camera`) AND remote screenshares (`screenshare`)
        let self_uid =
            self.client.self_user_id().await.unwrap_or_else(|| {
                format!("w_{}", &uuid::Uuid::new_v4().simple().to_string()[..12])
            });
        let client_session_uuid = self.client.client_session_uuid().await;
        // Official BBB 3.0 HTML5 camera stream ID format (`<userId>_<clientSessionUUID>_<64-hex>`),
        // reused across camera OFF->ON restarts within the same meeting session.
        let session_cam_stream_name = format!(
            "{self_uid}_{client_session_uuid}_{}{}",
            uuid::Uuid::new_v4().simple(),
            uuid::Uuid::new_v4().simple()
        );
        // Single multiplexed `/bbb-webrtc-sfu` video WebSocket shared by outbound camera publish and
        // all inbound remote camera viewers (matching official BBB 3.0 HTML5's 3-WS architecture).
        let shared_video_sfu: SharedVideoSfuSlot = Arc::new(Mutex::new(None));
        let shared_video_sfu_view = Arc::clone(&shared_video_sfu);
        let shared_video_sfu_ctrl = Arc::clone(&shared_video_sfu);
        let mut bbb_events = self.client.subscribe();
        let bbb_client_view = self.client.clone();
        let ws_sfu_view = ws_sfu_url.clone();
        let tok_view = token.clone();
        let cookie_view = cookie.clone();
        let self_uid_view = self_uid.clone();
        let inbound_tx_cam = inbound_tx.clone();
        let local_sharing_screen = Arc::new(std::sync::atomic::AtomicBool::new(false));
        let local_sharing_view = Arc::clone(&local_sharing_screen);
        let sfu_closed = Arc::new(std::sync::atomic::AtomicBool::new(false));
        let quality = Arc::new(conflux_media::AdaptiveVideoQuality::new(
            conflux_media::AdaptiveBitrateConfig::webrtc_camera(),
        ));
        let quality_for_cam_policy = Arc::clone(&quality);
        let (viewport_vis_tx, mut viewport_vis_rx) = mpsc::channel::<(String, bool)>(64);
        let sfu_closed_view = Arc::clone(&sfu_closed);
        let remote_cam_handles: RemoteCamMap = Arc::new(std::sync::Mutex::new(HashMap::new()));
        let remote_cams_bg = Arc::clone(&remote_cam_handles);
        let remote_screen_handle: Arc<std::sync::Mutex<Option<(BbbSfuClient, WebRtcHandle)>>> =
            Arc::new(std::sync::Mutex::new(None));
        let remote_screen_bg = Arc::clone(&remote_screen_handle);
        let remote_cam_task = tokio::spawn(async move {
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
            loop {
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
                            let remote_has_audio =
                                bbb_client_view.active_screenshare_has_audio().await;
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
                                                    while let Some(mut sample) = ss_rx.recv().await
                                                    {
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
                        hidden_mids.remove(gone);
                        let is_self_cam = *gone == self_uid_view
                            || gone.starts_with(&format!("{self_uid_view}_"));
                        if !is_self_cam
                            && !remote_cams_bg.lock().is_ok_and(|m| m.contains_key(gone))
                        {
                            let _ =
                                inbound_tx_cam.send(WebRtcInboundSample::video_ended(gone.clone()));
                        }
                    }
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
                        wanted_streams.push((
                            stream_id.clone(),
                            user_id.clone(),
                            user_name.clone(),
                        ));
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
                        tokio::spawn(async move {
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
        });

        // Control command loop: mic mute, outbound camera share/stop, outbound screenshare send/stop, clean close
        let bbb_client = self.client.clone();
        let events_tx_sfu = self.events_tx.clone();
        // WeakSender breaks the cmd_tx <-> cmd_rx cycle if ConferenceMediaBridge is dropped without Close
        let cmd_tx_self = cmd_tx.downgrade();
        let audio_sfu_events_tx = self.events_tx.clone();
        let audio_sfu_ws_dropped =
            Arc::new(std::sync::atomic::AtomicBool::new(audio_sfu_opt.is_none()));
        if audio_sfu_opt.is_none() {
            let _ = audio_sfu_events_tx.send(ConferenceEvent::Error(
                "BBB audio connection failed — reconnecting…".into(),
            ));
        }
        let audio_sfu_ws_dropped_watch = Arc::clone(&audio_sfu_ws_dropped);
        let audio_sfu_watch = audio_sfu_opt.as_ref().map(|audio_sfu| {
            let mut audio_sfu_ev = audio_sfu.subscribe();
            tokio::spawn(async move {
                loop {
                    let ev = match audio_sfu_ev.recv().await {
                        Ok(ev) => ev,
                        Err(broadcast::error::RecvError::Lagged(skipped)) => {
                            warn!(skipped, "BBB 3.0 SFU audio event receiver lagged");
                            continue;
                        }
                        Err(broadcast::error::RecvError::Closed) => break,
                    };
                    match ev {
                        SfuEvent::Disconnected { reason } => {
                            warn!(%reason, "BBB 3.0 SFU audio WebSocket interrupted — scheduling reconnect");
                            audio_sfu_ws_dropped_watch
                                .store(true, std::sync::atomic::Ordering::Relaxed);
                            let _ = audio_sfu_events_tx.send(ConferenceEvent::Error(format!(
                                "BBB audio stream interrupted — reconnecting… ({reason})"
                            )));
                            break;
                        }
                        SfuEvent::Error { code, reason } => {
                            warn!(code, %reason, "BBB 3.0 SFU audio error");
                            let _ = audio_sfu_events_tx.send(ConferenceEvent::Error(format!(
                                "BBB audio error ({code}): {reason}"
                            )));
                        }
                        _ => {}
                    }
                }
            })
        });
        let keyframe_requested = Arc::new(std::sync::atomic::AtomicBool::new(false));
        let keyframe_for_sfu = Arc::clone(&keyframe_requested);
        let screen_keyframe_requested = Arc::new(std::sync::atomic::AtomicBool::new(false));
        let screen_keyframe_for_sfu = Arc::clone(&screen_keyframe_requested);
        let quality_for_sfu = Arc::clone(&quality);
        let sfu_self_cmd_tx = cmd_tx.downgrade();
        let sfu_watchdog_events_tx = self.events_tx.clone();
        let sfu_ctrl_task = tokio::spawn(async move {
            // RAII drop guard guarantees that even if `sfu_ctrl_task` is aborted immediately by
            // `BbbBackend::leave()` or `Drop` (before reaching the post-loop cleanup block),
            // every child task is aborted and every SFU WebSocket + `str0m` peer is closed.
            struct SfuAbortGuard {
                sfu_closed: Arc<std::sync::atomic::AtomicBool>,
                fixed_tasks: Vec<tokio::task::JoinHandle<()>>,
                cam_announce_task: Option<tokio::task::JoinHandle<()>>,
                screen_watch_task: Option<tokio::task::JoinHandle<()>>,
                audio_sfu_opt: Option<BbbSfuClient>,
                audio_peer_opt: Option<WebRtcHandle>,
                audio_rx_task: Option<tokio::task::JoinHandle<()>>,
                audio_sfu_watch: Option<tokio::task::JoinHandle<()>>,
                active_cam_sfu: Option<(String, Arc<BbbSfuClient>, WebRtcHandle)>,
                active_screen_sfu: Option<(BbbSfuClient, WebRtcHandle)>,
                shared_video_sfu: SharedVideoSfuSlot,
                remote_cam_handles: RemoteCamMap,
                remote_screen_handle: Arc<std::sync::Mutex<Option<(BbbSfuClient, WebRtcHandle)>>>,
            }
            impl Drop for SfuAbortGuard {
                fn drop(&mut self) {
                    self.sfu_closed
                        .store(true, std::sync::atomic::Ordering::Relaxed);
                    for t in self.fixed_tasks.drain(..) {
                        t.abort();
                    }
                    if let Some(h) = self.cam_announce_task.take() {
                        h.abort();
                    }
                    if let Some(h) = self.screen_watch_task.take() {
                        h.abort();
                    }
                    if let Some(h) = self.audio_rx_task.take() {
                        h.abort();
                    }
                    if let Some(h) = self.audio_sfu_watch.take() {
                        h.abort();
                    }
                    if let Some((sfu, handle)) = self.active_screen_sfu.take() {
                        handle.stop();
                        sfu.close();
                    }
                    if let Some((_, _sfu, handle)) = self.active_cam_sfu.take() {
                        handle.stop();
                    }
                    if let Ok(mut g) = self.remote_screen_handle.lock()
                        && let Some((sfu, peer)) = g.take()
                    {
                        peer.stop();
                        sfu.close();
                    }
                    if let Ok(mut map) = self.remote_cam_handles.lock() {
                        for (_, (_sfu, peer)) in map.drain() {
                            peer.stop();
                        }
                    }
                    if let Ok(mut vsfu) = self.shared_video_sfu.try_lock()
                        && let Some(sfu) = vsfu.take()
                    {
                        sfu.close();
                    }
                    if let Some(peer) = self.audio_peer_opt.take() {
                        peer.stop();
                    }
                    if let Some(sfu) = self.audio_sfu_opt.take() {
                        sfu.close();
                    }
                }
            }
            let fixed_tasks = vec![outbound_router_task, remote_cam_task];
            let mut guard = SfuAbortGuard {
                sfu_closed: Arc::clone(&sfu_closed),
                fixed_tasks,
                cam_announce_task: None,
                screen_watch_task: None,
                audio_sfu_opt,
                audio_peer_opt,
                audio_rx_task,
                audio_sfu_watch,
                active_cam_sfu: None,
                active_screen_sfu: None,
                shared_video_sfu: Arc::clone(&shared_video_sfu_ctrl),
                remote_cam_handles: Arc::clone(&remote_cam_handles),
                remote_screen_handle: Arc::clone(&remote_screen_handle),
            };
            let mut want_cam = false;
            let mut want_screen = false;
            let mut audio_ice_disc_since: Option<std::time::Instant> = None;
            let mut cam_ice_disc_since: Option<std::time::Instant> = None;
            let mut screen_ice_disc_since: Option<std::time::Instant> = None;
            let inbound_tx_audio_reconn = inbound_tx.clone();
            let mut last_screen_dims: (u32, u32) = (1280, 720);
            let mut last_screen_has_audio = false;
            let mut sfu_backoff = crate::resilience::ReconnectBackoff::new(1, 6);
            let mut sfu_watchdog = tokio::time::interval(std::time::Duration::from_secs(2));
            sfu_watchdog.set_missed_tick_behavior(tokio::time::MissedTickBehavior::Delay);
            sfu_watchdog.tick().await;
            loop {
                let cmd = tokio::select! {
                    maybe_cmd = cmd_rx.recv() => {
                        match maybe_cmd {
                            Some(c) => c,
                            None => break,
                        }
                    }
                    _ = sfu_watchdog.tick() => {
                        if !sfu_backoff.is_ready() {
                            continue;
                        }
                        let audio_ws_dead =
                            audio_sfu_ws_dropped.load(std::sync::atomic::Ordering::Relaxed);
                        let audio_ice_dead = guard.audio_peer_opt.as_ref().is_some_and(|h| {
                            matches!(
                                crate::resilience::evaluate_webrtc_health(
                                    h,
                                    &mut audio_ice_disc_since,
                                    std::time::Duration::from_secs(4),
                                    std::time::Duration::from_secs(10),
                                ),
                                crate::resilience::MediaHealthDecision::NeedRebuild { .. }
                            )
                        });
                        if audio_ws_dead || audio_ice_dead {
                            warn!(
                                audio_ws_dead,
                                audio_ice_dead,
                                "BBB 3.0 SFU audio unhealthy — rebuilding audio SFU in-place"
                            );
                            let _ = sfu_watchdog_events_tx.send(ConferenceEvent::Error(
                                "Connection dropped — reconnecting BBB audio…".into(),
                            ));
                            let _ = audio_out_tx.send(None);
                            if let Some(h) = guard.audio_rx_task.take() {
                                h.abort();
                            }
                            if let Some(h) = guard.audio_sfu_watch.take() {
                                h.abort();
                            }
                            if let Some(old_p) = guard.audio_peer_opt.take() {
                                old_p.stop();
                            }
                            if let Some(old_s) = guard.audio_sfu_opt.take() {
                                old_s.close();
                            }
                            audio_ice_disc_since = None;
                            audio_sfu_ws_dropped
                                .store(false, std::sync::atomic::Ordering::Relaxed);
                            if let Ok(new_sfu) = BbbSfuClient::connect_with_cookie(
                                &ws_sfu_url,
                                &token,
                                cookie.as_deref(),
                            )
                            .await
                            {
                                let rebuilt = match new_sfu
                                    .start_audio_server_offered(SfuRole::SendRecv, true)
                                    .await
                                {
                                    Ok(server_offer_sdp) => {
                                        let clean_offer = sanitize_sfu_sdp(&server_offer_sdp, "0");
                                        match WebRtcPeer::accept_offer(&clean_offer, bind_addr).await
                                        {
                                            Ok((peer, answer_sdp))
                                                if new_sfu
                                                    .send_audio_subscriber_answer(
                                                        SfuRole::SendRecv,
                                                        &answer_sdp,
                                                    )
                                                    .await
                                                    .is_ok() =>
                                            {
                                                Some(peer.start())
                                            }
                                            _ => None,
                                        }
                                    }
                                    Err(_) => None,
                                };
                                if let Some(mut new_peer) = rebuilt {
                                    let _ = audio_out_tx.send(Some(new_peer.outbound_tx.clone()));
                                    let mut new_in_rx = std::mem::replace(
                                        &mut new_peer.inbound_rx,
                                        mpsc::channel(1).1,
                                    );
                                    let fwd_tx = inbound_tx_audio_reconn.clone();
                                    guard.audio_rx_task = Some(tokio::spawn(async move {
                                        while let Some(sample) = new_in_rx.recv().await {
                                            let _ = fwd_tx.send(sample);
                                        }
                                    }));
                                    let mut watch_rx = new_sfu.subscribe();
                                    let drop_flag = Arc::clone(&audio_sfu_ws_dropped);
                                    let ev_tx = sfu_watchdog_events_tx.clone();
                                    guard.audio_sfu_watch = Some(tokio::spawn(async move {
                                        while let Ok(ev) = watch_rx.recv().await {
                                            if let SfuEvent::Disconnected { reason } = ev {
                                                drop_flag.store(
                                                    true,
                                                    std::sync::atomic::Ordering::Relaxed,
                                                );
                                                let _ = ev_tx.send(ConferenceEvent::Error(format!(
                                                    "BBB audio stream interrupted — reconnecting… ({reason})"
                                                )));
                                                break;
                                            }
                                        }
                                    }));
                                    guard.audio_peer_opt = Some(new_peer);
                                    guard.audio_sfu_opt = Some(new_sfu);
                                    sfu_backoff.record_success();
                                    let _ = sfu_watchdog_events_tx.send(
                                        ConferenceEvent::StateChanged(ConferenceState::Connected),
                                    );
                                    info!("Reconnected BBB 3.0 SFU audio in-place");
                                } else {
                                    new_sfu.close();
                                    audio_sfu_ws_dropped
                                        .store(true, std::sync::atomic::Ordering::Relaxed);
                                    sfu_backoff.record_failure();
                                }
                            } else {
                                audio_sfu_ws_dropped
                                    .store(true, std::sync::atomic::Ordering::Relaxed);
                                sfu_backoff.record_failure();
                            }
                        }
                        let cam_dead = guard.active_cam_sfu.as_ref().is_some_and(|(_, _, h)| {
                            matches!(
                                crate::resilience::evaluate_webrtc_health(
                                    h,
                                    &mut cam_ice_disc_since,
                                    std::time::Duration::from_secs(4),
                                    std::time::Duration::from_secs(10),
                                ),
                                crate::resilience::MediaHealthDecision::NeedRebuild { .. }
                            )
                        });
                        if cam_dead || (want_cam && guard.active_cam_sfu.is_none()) {
                            if cam_dead {
                                warn!("BBB 3.0 SFU camera ICE disconnected — rebuilding camera SFU in-place");
                                let _ = sfu_watchdog_events_tx.send(ConferenceEvent::Error(
                                    "Connection dropped — reconnecting BBB camera…".into(),
                                ));
                                if let Some((old_name, old_sfu, old_h)) = guard.active_cam_sfu.take() {
                                    let _ = cam_out_tx.send(None);
                                    old_h.stop_graceful().await;
                                    let _ = old_sfu
                                        .stop_media(
                                            SfuMediaType::Video,
                                            SfuRole::Share,
                                            Some(&old_name),
                                        )
                                        .await;
                                    let _ = bbb_client.camera_broadcast_stop(&old_name).await;
                                }
                                cam_ice_disc_since = None;
                            }
                            sfu_backoff.record_failure();
                            let (cam_w, cam_h) = conflux_media::camera_resolution_preset().dimensions();
                            if let Some(tx) = sfu_self_cmd_tx.upgrade() {
                                let _ = tx.try_send(WebRtcMediaCommand::SetCameraActive {
                                    active: true,
                                    width: cam_w as u32,
                                    height: cam_h as u32,
                                });
                            }
                        }
                        let ss_dead = guard.active_screen_sfu.as_ref().is_some_and(|(_, h)| {
                            matches!(
                                crate::resilience::evaluate_webrtc_health(
                                    h,
                                    &mut screen_ice_disc_since,
                                    std::time::Duration::from_secs(4),
                                    std::time::Duration::from_secs(10),
                                ),
                                crate::resilience::MediaHealthDecision::NeedRebuild { .. }
                            )
                        });
                        if ss_dead || (want_screen && guard.active_screen_sfu.is_none()) {
                            if ss_dead {
                                warn!("BBB 3.0 SFU screen share ICE disconnected — rebuilding screen share SFU in-place");
                                let _ = sfu_watchdog_events_tx.send(ConferenceEvent::Error(
                                    "Connection dropped — reconnecting BBB screen share…".into(),
                                ));
                                if let Some((old_sfu, old_h)) = guard.active_screen_sfu.take() {
                                    let _ = screen_out_tx.send(None);
                                    old_h.stop_graceful().await;
                                    old_sfu.close();
                                }
                                screen_ice_disc_since = None;
                            }
                            sfu_backoff.record_failure();
                            if let Some(tx) = sfu_self_cmd_tx.upgrade() {
                                let _ = tx.try_send(WebRtcMediaCommand::SetScreenShareActive {
                                    active: true,
                                    width: last_screen_dims.0,
                                    height: last_screen_dims.1,
                                    has_audio: last_screen_has_audio,
                                });
                            }
                        }
                        continue;
                    }
                };
                match cmd {
                    WebRtcMediaCommand::SetMicMuted(muted) => {
                        let _ = bbb_client.set_audio_muted(muted).await;
                    }
                    WebRtcMediaCommand::SetCameraActive { active, .. } => {
                        want_cam = active;
                        if active {
                            if let Some((_, _, ref handle)) = guard.active_cam_sfu {
                                let _ = cam_out_tx.send(Some(handle.outbound_tx.clone()));
                                continue;
                            }
                            let cam_stream_name = session_cam_stream_name.clone();
                            // Refresh `/bigbluebutton/api/stuns` before opening the camera PeerConnection
                            // to match official BBB 3.0 HTML5 ICE config fetching.
                            let _ = bbb_client.fetch_turn_servers().await;
                            match get_or_connect_video_sfu(
                                &shared_video_sfu_ctrl,
                                &ws_sfu_url,
                                &token,
                                cookie.as_deref(),
                            )
                            .await
                            {
                                Some(cam_sfu) => {
                                    match WebRtcPeer::new_offerer(WebRtcSessionConfig {
                                        audio: false,
                                        video: true,
                                        direction: WebRtcDirection::SendOnly,
                                        bind_addr,
                                        opus_vp8_only: false,
                                        video_codec_policy:
                                            conflux_media::webrtc::WebRtcVideoCodecPolicy::Auto,
                                        // mediasoup `bbb-webrtc-sfu` video answers advertise
                                        // `a=fingerprint:sha-384`, which `str0m` 0.26 cannot hash.
                                        verify_fingerprint: false,
                                        // Disable str0m BWE padding probes on BBB 3.0 SFU single-layer
                                        // producers: without negotiated RTX, str0m emits periodic 5 s
                                        // `ssrc:0` probe bursts that mediasoup drops with WARN logs.
                                        // `AdaptiveVideoQuality` still adapts via real RTCP loss/RTT/PLI.
                                        enable_bwe: false,
                                        keyframe_flag: Some(Arc::clone(&keyframe_for_sfu)),
                                        quality: Some(Arc::clone(&quality_for_sfu)),
                                        turn_servers: turn_servers_for_sfu.clone(),
                                        ..Default::default()
                                    })
                                    .await
                                    {
                                        Ok((mut peer, offer_sdp)) => {
                                            match cam_sfu
                                                .start_media(
                                                    SfuMediaType::Video,
                                                    SfuRole::Share,
                                                    Some(&cam_stream_name),
                                                    &offer_sdp,
                                                )
                                                .await
                                            {
                                                Ok(ans_sdp) => {
                                                    let normalized_ans = sanitize_sfu_sdp(
                                                        &ans_sdp,
                                                        peer.video_mid_str()
                                                            .as_deref()
                                                            .unwrap_or("0"),
                                                    );
                                                    match peer.apply_answer(&normalized_ans) {
                                                        Ok(_) => {
                                                            let _ = codec_tx.send(
                                                                peer.negotiated_video_codec(),
                                                            );
                                                            let handle = peer.start();
                                                            let _ = cam_out_tx.send(Some(
                                                                handle.outbound_tx.clone(),
                                                            ));
                                                            sfu_backoff.record_success();
                                                            let _ = events_tx_sfu.send(
                                                                ConferenceEvent::StateChanged(
                                                                    ConferenceState::Connected,
                                                                ),
                                                            );
                                                            let cam_connected =
                                                                handle.connected_flag();
                                                            let cam_tx_frames =
                                                                handle.tx_video_counter();
                                                            // Wait for `bbb-webrtc-sfu` `playStart` (media FLOWING) before
                                                            // announcing `cameraBroadcastStart` via GraphQL, matching official
                                                            // BBB 3.0 `VideoProvider.handlePlayStart` so viewers subscribe to a
                                                            // live flowing producer instead of a not-yet-connected peer.
                                                            let mut cam_ev = cam_sfu.subscribe();
                                                            let bbb_ann = bbb_client.clone();
                                                            let stream_ann =
                                                                cam_stream_name.clone();
                                                            if let Some(prev) =
                                                                guard.cam_announce_task.take()
                                                            {
                                                                prev.abort();
                                                            }
                                                            guard.cam_announce_task = Some(
                                                                tokio::spawn(async move {
                                                                    let got_play_start = tokio::time::timeout(
                                                                    std::time::Duration::from_secs(4),
                                                                    async {
                                                                        loop {
                                                                            let ev = match cam_ev.recv().await {
                                                                                Ok(ev) => ev,
                                                                                Err(broadcast::error::RecvError::Lagged(skipped)) => {
                                                                                    warn!(skipped, "BBB 3.0 SFU camera playStart receiver lagged");
                                                                                    continue;
                                                                                }
                                                                                Err(broadcast::error::RecvError::Closed) => return false,
                                                                            };
                                                                            match ev {
                                                                                SfuEvent::PlayStart { camera_id, .. }
                                                                                    if camera_id.is_none()
                                                                                        || camera_id.as_deref() == Some(stream_ann.as_str()) =>
                                                                                {
                                                                                    return true;
                                                                                }
                                                                                SfuEvent::Error { code, reason } => {
                                                                                    warn!(code, %reason, "BBB 3.0 SFU camera error while waiting for playStart");
                                                                                    return false;
                                                                                }
                                                                                SfuEvent::Disconnected { reason } => {
                                                                                    warn!(%reason, "BBB 3.0 SFU camera WS closed while waiting for playStart");
                                                                                    return false;
                                                                                }
                                                                                _ => {}
                                                                            }
                                                                        }
                                                                    },
                                                                )
                                                                .await
                                                                .unwrap_or(false);
                                                                    info!(
                                                                        %stream_ann,
                                                                        got_play_start,
                                                                        dtls_connected = cam_connected.load(std::sync::atomic::Ordering::Relaxed),
                                                                        tx_video_frames = cam_tx_frames.load(std::sync::atomic::Ordering::Relaxed),
                                                                        "Announcing BBB 3.0 cameraBroadcastStart"
                                                                    );
                                                                    match bbb_ann
                                                                        .camera_broadcast_start(
                                                                            &stream_ann,
                                                                            "camera",
                                                                            false,
                                                                        )
                                                                        .await
                                                                    {
                                                                        Ok(_) => {
                                                                            info!(%stream_ann, "BBB 3.0 cameraBroadcastStart acknowledged");
                                                                        }
                                                                        Err(e) => {
                                                                            warn!(error = %e, %stream_ann, "BBB 3.0 cameraBroadcastStart failed");
                                                                        }
                                                                    }
                                                                    // Monitor subsequent SFU events & log 3s video tx health
                                                                    let health_fut = tokio::time::sleep(std::time::Duration::from_secs(3));
                                                                    tokio::pin!(health_fut);
                                                                    let mut health_logged = false;
                                                                    loop {
                                                                        tokio::select! {
                                                                            _ = &mut health_fut, if !health_logged => {
                                                                                health_logged = true;
                                                                                info!(
                                                                                    %stream_ann,
                                                                                    dtls_connected = cam_connected.load(std::sync::atomic::Ordering::Relaxed),
                                                                                    tx_video_frames = cam_tx_frames.load(std::sync::atomic::Ordering::Relaxed),
                                                                                    "BBB 3.0 SFU outbound camera 3s health check"
                                                                                );
                                                                            }
                                                                            res = cam_ev.recv() => {
                                                                                match res {
                                                                                    Ok(SfuEvent::PlayStop { camera_id, .. })
                                                                                        if camera_id.is_none()
                                                                                            || camera_id.as_deref() == Some(stream_ann.as_str()) =>
                                                                                    {
                                                                                        warn!(%stream_ann, "BBB 3.0 SFU camera received playStop from server");
                                                                                        break;
                                                                                    }
                                                                                    Ok(SfuEvent::Error { code, reason }) => {
                                                                                        warn!(code, %reason, %stream_ann, "BBB 3.0 SFU camera runtime error");
                                                                                    }
                                                                                    Ok(SfuEvent::Disconnected { reason }) => {
                                                                                        warn!(%reason, %stream_ann, "BBB 3.0 SFU camera WebSocket disconnected");
                                                                                        break;
                                                                                    }
                                                                                    Err(broadcast::error::RecvError::Lagged(skipped)) => {
                                                                                        warn!(skipped, %stream_ann, "BBB 3.0 SFU camera health receiver lagged");
                                                                                    }
                                                                                    Err(broadcast::error::RecvError::Closed) => break,
                                                                                    _ => {}
                                                                                }
                                                                            }
                                                                        }
                                                                    }
                                                                }),
                                                            );
                                                            info!(
                                                                %cam_stream_name,
                                                                "Started BBB 3.0 SFU webcam publish (awaiting playStart)"
                                                            );
                                                            guard.active_cam_sfu = Some((
                                                                cam_stream_name,
                                                                cam_sfu,
                                                                handle,
                                                            ));
                                                        }
                                                        Err(e) => {
                                                            warn!(
                                                                error = %e,
                                                                ans_sdp = %crate::protocol::redact_sdp(&normalized_ans),
                                                                "BBB 3.0 SFU camera apply_answer failed"
                                                            );
                                                            let _ = cam_sfu
                                                                .stop_media(
                                                                    SfuMediaType::Video,
                                                                    SfuRole::Share,
                                                                    Some(&cam_stream_name),
                                                                )
                                                                .await;
                                                        }
                                                    }
                                                }
                                                Err(e) => {
                                                    warn!(error = %e, "BBB 3.0 SFU camera start failed");
                                                }
                                            }
                                        }
                                        Err(e) => {
                                            warn!(error = %e, "WebRtcPeer camera offer failed");
                                        }
                                    }
                                }
                                None => warn!("BBB 3.0 SFU camera WS connect failed"),
                            }
                        } else if !active
                            && let Some((active_cam_name, cam_sfu, handle)) =
                                guard.active_cam_sfu.take()
                        {
                            if let Some(h) = guard.cam_announce_task.take() {
                                h.abort();
                            }
                            let _ = cam_out_tx.send(None);
                            cam_ice_disc_since = None;
                            handle.stop_graceful().await;
                            let _ = cam_sfu
                                .stop_media(
                                    SfuMediaType::Video,
                                    SfuRole::Share,
                                    Some(&active_cam_name),
                                )
                                .await;
                            let _ = bbb_client.camera_broadcast_stop(&active_cam_name).await;
                        }
                    }
                    WebRtcMediaCommand::SetScreenShareActive {
                        active,
                        width,
                        height,
                        has_audio,
                    } => {
                        want_screen = active;
                        if active && guard.active_screen_sfu.is_none() {
                            last_screen_dims = (width.max(640), height.max(360));
                            last_screen_has_audio = has_audio;
                            // BBB 3.0 SFU uses independent mediasoup producers for webcam (`active_cam_sfu`)
                            // and screenshare (`active_screen_sfu`), so keep any active webcam running
                            // concurrently alongside the screen share.
                            if bbb_client.is_moderator().await && !bbb_client.is_presenter().await {
                                let _ = bbb_client.set_presenter(&self_uid).await;
                                // Give akka-bbb-apps a brief moment to apply presenter rights before SFU auth check
                                tokio::time::sleep(std::time::Duration::from_millis(250)).await;
                            }
                            let Some((meeting_id, voice_conf, user_id, user_name)) =
                                bbb_client.screenshare_context().await
                            else {
                                warn!(
                                    "Cannot start BBB 3.0 SFU screen share: missing meetingId/voiceConf"
                                );
                                continue;
                            };
                            let _ = bbb_client.fetch_turn_servers().await;
                            // Try native `hasAudio: true` (dual m=audio + m=video) first when requested;
                            // if a BBB 3.0 server rejects screen audio, fall back transparently to video-only.
                            let attempts: &[bool] =
                                if has_audio { &[true, false] } else { &[false] };
                            let mut last_ss_err: Option<String> = None;
                            for &try_audio in attempts {
                                let Ok(ss_sfu) = BbbSfuClient::connect_with_cookie(
                                    &ws_sfu_url,
                                    &token,
                                    cookie.as_deref(),
                                )
                                .await
                                else {
                                    warn!("BBB 3.0 SFU screen share WS connect failed");
                                    last_ss_err =
                                        Some("BBB SFU WebSocket connection failed".into());
                                    break;
                                };
                                let Ok((mut peer, offer_sdp)) =
                                    WebRtcPeer::new_offerer(WebRtcSessionConfig {
                                        audio: false,
                                        screen_audio: try_audio,
                                        video: false,
                                        screen_video: true,
                                        direction: WebRtcDirection::SendOnly,
                                        bind_addr,
                                        opus_vp8_only: false,
                                        video_codec_policy:
                                            conflux_media::webrtc::WebRtcVideoCodecPolicy::Auto,
                                        verify_fingerprint: false,
                                        enable_bwe: false,
                                        screen_keyframe_flag: Some(Arc::clone(
                                            &screen_keyframe_for_sfu,
                                        )),
                                        quality: Some(Arc::clone(&quality_for_sfu)),
                                        turn_servers: turn_servers_for_sfu.clone(),
                                        ..Default::default()
                                    })
                                    .await
                                else {
                                    warn!("WebRtcPeer screen share offer failed");
                                    ss_sfu.close();
                                    break;
                                };
                                let params = SfuScreenshareParams {
                                    internal_meeting_id: &meeting_id,
                                    voice_bridge: &voice_conf,
                                    user_name: &user_name,
                                    caller_name: &user_id,
                                    has_audio: try_audio,
                                    content_type: "screenshare",
                                    bitrate: 1500,
                                    width,
                                    height,
                                };
                                match ss_sfu.start_screenshare_sender(&params, &offer_sdp).await {
                                    Ok(ans_sdp) => {
                                        let first_mid = if try_audio {
                                            peer.screen_audio_mid_str()
                                                .or_else(|| peer.screen_video_mid_str())
                                        } else {
                                            peer.screen_video_mid_str()
                                        };
                                        let normalized_ans = sanitize_sfu_sdp(
                                            &ans_sdp,
                                            first_mid.as_deref().unwrap_or("0"),
                                        );
                                        match peer.apply_answer(&normalized_ans) {
                                            Ok(_) => {
                                                let _ =
                                                    codec_tx.send(peer.negotiated_video_codec());
                                                let handle = peer.start();
                                                let _ = screen_has_audio_tx.send(try_audio);
                                                let _ = screen_out_tx
                                                    .send(Some(handle.outbound_tx.clone()));
                                                sfu_backoff.record_success();
                                                let _ = events_tx_sfu.send(
                                                    ConferenceEvent::StateChanged(
                                                        ConferenceState::Connected,
                                                    ),
                                                );
                                                local_sharing_screen.store(
                                                    true,
                                                    std::sync::atomic::Ordering::Relaxed,
                                                );
                                                let ss_connected = handle.connected_flag();
                                                let ss_tx_frames = handle.tx_video_counter();
                                                let mut ss_ev = ss_sfu.subscribe();
                                                let ss_cmd_tx = cmd_tx_self.clone();
                                                let ss_events_tx = events_tx_sfu.clone();
                                                let ss_uid = self_uid.clone();
                                                if let Some(prev) = guard.screen_watch_task.take() {
                                                    prev.abort();
                                                }
                                                guard.screen_watch_task = Some(tokio::spawn(
                                                    async move {
                                                        let health_fut = tokio::time::sleep(
                                                            std::time::Duration::from_secs(3),
                                                        );
                                                        tokio::pin!(health_fut);
                                                        let mut health_logged = false;
                                                        loop {
                                                            tokio::select! {
                                                                _ = &mut health_fut, if !health_logged => {
                                                                    health_logged = true;
                                                                    info!(
                                                                        dtls_connected = ss_connected.load(std::sync::atomic::Ordering::Relaxed),
                                                                        tx_video_frames = ss_tx_frames.load(std::sync::atomic::Ordering::Relaxed),
                                                                        has_audio = try_audio,
                                                                        "BBB 3.0 SFU outbound screen share 3s health check"
                                                                    );
                                                                }
                                                                res = ss_ev.recv() => {
                                                                    match res {
                                                                        Ok(SfuEvent::StopSharing { .. })
                                                                        | Ok(SfuEvent::PlayStop { .. })
                                                                        | Ok(SfuEvent::Disconnected { .. }) => {
                                                                            warn!("BBB 3.0 SFU outbound screen share interrupted by server");
                                                                            if let Some(tx) = ss_cmd_tx.upgrade() {
                                                                                let _ = tx
                                                                                    .send(WebRtcMediaCommand::SetScreenShareActive {
                                                                                        active: false,
                                                                                        width: 0,
                                                                                        height: 0,
                                                                                        has_audio: false,
                                                                                    })
                                                                                    .await;
                                                                            }
                                                                            let _ = ss_events_tx.send(
                                                                                ConferenceEvent::ScreenShareStopped {
                                                                                    presenter_id: ss_uid,
                                                                                },
                                                                            );
                                                                            break;
                                                                        }
                                                                        Ok(SfuEvent::Error { code, reason }) => {
                                                                            warn!(code, %reason, "BBB 3.0 SFU outbound screen share error");
                                                                        }
                                                                        Err(broadcast::error::RecvError::Lagged(skipped)) => {
                                                                            warn!(skipped, "BBB 3.0 SFU screen share watcher lagged");
                                                                        }
                                                                        Err(broadcast::error::RecvError::Closed) => break,
                                                                        _ => {}
                                                                    }
                                                                }
                                                            }
                                                        }
                                                    },
                                                ));
                                                guard.active_screen_sfu = Some((ss_sfu, handle));
                                                info!(
                                                    has_audio = try_audio,
                                                    "Started BBB 3.0 SFU outbound screen share"
                                                );
                                                break;
                                            }
                                            Err(e) => {
                                                warn!(
                                                    error = %e,
                                                    has_audio = try_audio,
                                                    "BBB 3.0 SFU screen share apply_answer failed"
                                                );
                                                last_ss_err = Some(e.to_string());
                                                ss_sfu.close();
                                            }
                                        }
                                    }
                                    Err(e) => {
                                        warn!(
                                            error = %e,
                                            has_audio = try_audio,
                                            "BBB 3.0 SFU screen share start failed"
                                        );
                                        last_ss_err = Some(e.to_string());
                                        ss_sfu.close();
                                    }
                                }
                            }
                            if guard.active_screen_sfu.is_none() {
                                want_screen = false;
                                let _ = events_tx_sfu.send(ConferenceEvent::ScreenShareFailed {
                                    reason: last_ss_err.unwrap_or_else(|| {
                                        "BBB 3.0 SFU rejected screen share".into()
                                    }),
                                });
                            }
                        } else if !active
                            && let Some((ss_sfu, handle)) = guard.active_screen_sfu.take()
                        {
                            if let Some(h) = guard.screen_watch_task.take() {
                                h.abort();
                            }
                            local_sharing_screen.store(false, std::sync::atomic::Ordering::Relaxed);
                            let _ = screen_has_audio_tx.send(false);
                            let _ = screen_out_tx.send(None);
                            screen_ice_disc_since = None;
                            handle.stop_graceful().await;
                            let _ = ss_sfu
                                .stop_media(SfuMediaType::Screenshare, SfuRole::Send, None)
                                .await;
                            ss_sfu.close();
                            info!("Stopped BBB 3.0 SFU outbound screen share");
                        }
                    }
                    WebRtcMediaCommand::SetRemoteVideoViewport { mid, visible, .. } => {
                        let _ = viewport_vis_tx.try_send((mid, visible));
                    }
                    WebRtcMediaCommand::Close => {
                        break;
                    }
                }
            }
            // Unified post-loop teardown so explicit `Close` / dropped `cmd_tx` send graceful
            // `stop_media` before `guard` drops (and abrupt aborts still run `SfuAbortGuard::drop`).
            guard
                .sfu_closed
                .store(true, std::sync::atomic::Ordering::Relaxed);
            for h in guard.fixed_tasks.drain(..) {
                h.abort();
            }
            if let Some(h) = guard.cam_announce_task.take() {
                h.abort();
            }
            if let Some(h) = guard.screen_watch_task.take() {
                h.abort();
            }
            if let Some((ss_sfu, handle)) = guard.active_screen_sfu.take() {
                local_sharing_screen.store(false, std::sync::atomic::Ordering::Relaxed);
                let _ = screen_out_tx.send(None);
                handle.stop_graceful().await;
                let _ = ss_sfu
                    .stop_media(SfuMediaType::Screenshare, SfuRole::Send, None)
                    .await;
                ss_sfu.close();
            }
            if let Some((active_cam_name, cam_sfu, handle)) = guard.active_cam_sfu.take() {
                let _ = cam_out_tx.send(None);
                handle.stop_graceful().await;
                let _ = cam_sfu
                    .stop_media(SfuMediaType::Video, SfuRole::Share, Some(&active_cam_name))
                    .await;
                let _ = bbb_client.camera_broadcast_stop(&active_cam_name).await;
            }
            let taken_screen = guard
                .remote_screen_handle
                .lock()
                .ok()
                .and_then(|mut g| g.take());
            if let Some((sfu, peer)) = taken_screen {
                peer.stop_graceful().await;
                let _ = sfu
                    .stop_media(SfuMediaType::Screenshare, SfuRole::Recv, None)
                    .await;
                sfu.close();
            }
            let drained_cams: Vec<(String, (Arc<BbbSfuClient>, WebRtcHandle))> = guard
                .remote_cam_handles
                .lock()
                .map(|mut m| m.drain().collect())
                .unwrap_or_default();
            for (stream, (sfu, peer)) in drained_cams {
                peer.stop_graceful().await;
                let _ = sfu
                    .stop_media(SfuMediaType::Video, SfuRole::Viewer, Some(&stream))
                    .await;
            }
            if let Some(video_sfu) = guard.shared_video_sfu.lock().await.take() {
                video_sfu.close();
            }
            if let Some(audio_peer) = guard.audio_peer_opt.take() {
                audio_peer.stop_graceful().await;
            }
            if let Some(audio_sfu) = guard.audio_sfu_opt.take() {
                let _ = audio_sfu
                    .stop_media(SfuMediaType::Audio, SfuRole::SendRecv, None)
                    .await;
                audio_sfu.close();
            }
        });

        if let Ok(mut tasks) = self.media_tasks.lock() {
            tasks.retain(|h| !h.is_finished());
            tasks.push(sfu_ctrl_task);
        }

        let (_, negotiated_simulcast_rids) = tokio::sync::watch::channel(Vec::new());
        let sfu_subscribed_simulcast_mask = Arc::new(std::sync::atomic::AtomicU8::new(
            conflux_media::SIMULCAST_MASK_ALL,
        ));
        Ok(ConferenceMediaBridge {
            outbound_tx,
            inbound_rx,
            speakers_rx,
            cmd_tx,
            keyframe_requested,
            screen_keyframe_requested,
            quality,
            negotiated_video_codec,
            negotiated_simulcast_rids,
            sfu_subscribed_simulcast_mask,
            screen_audio_mode: ScreenAudioMode::DedicatedTrack,
            e2ee: None,
        })
    }
}

/// Returns the active multiplexed BBB 3.0 `/bbb-webrtc-sfu` video WebSocket, connecting
/// lazily on first webcam publish/subscribe and reusing it across all streams in the meeting.
async fn get_or_connect_video_sfu(
    slot: &SharedVideoSfuSlot,
    ws_sfu_url: &str,
    token: &str,
    cookie: Option<&str>,
) -> Option<Arc<BbbSfuClient>> {
    let mut g = slot.lock().await;
    if let Some(ref existing) = *g
        && !existing.is_closed()
    {
        return Some(Arc::clone(existing));
    }
    match BbbSfuClient::connect_with_cookie(ws_sfu_url, token, cookie).await {
        Ok(client) => {
            let arc = Arc::new(client);
            *g = Some(Arc::clone(&arc));
            Some(arc)
        }
        Err(e) => {
            warn!(error = %e, "BBB 3.0 SFU shared video WS connect failed");
            None
        }
    }
}

/// Sanitizes `bbb-webrtc-sfu` / mediasoup SDP offers & answers for `str0m`'s strict parser:
/// - Keeps at most one `b=` bandwidth line per `m=` section (`str0m` uses `optional(bandwidth_line())`,
///   while mediasoup emits both `b=TIAS:...` and `b=AS:...`).
/// - Trims trailing whitespace (mediasoup emits `a=rtcp-fb:96 nack ` and `a=rtcp-fb:96 transport-cc `).
/// - Drops empty `a=fmtp:<pt>` lines with no parameters (mediasoup emits `a=fmtp:96 ` for VP8).
/// - Injects `a=mid:` if an `m=` section lacks one.
pub(super) fn sanitize_sfu_sdp(answer_sdp: &str, expected_mid: &str) -> String {
    let mut out = String::with_capacity(answer_sdp.len() + 32);
    let mut in_media = false;
    let mut section_has_mid = false;
    let mut section_has_bw = false;
    let mut section_idx = 0usize;

    let flush_missing_mid = |out: &mut String, idx: usize, expected: &str| {
        let mid = if idx == 0 {
            expected.to_string()
        } else {
            idx.to_string()
        };
        out.push_str(&format!("a=mid:{mid}\r\n"));
    };

    for raw_line in answer_sdp.lines() {
        let line = raw_line.trim_end();
        if line.is_empty() {
            continue;
        }
        // Drop empty `a=fmtp:<pt>` lines that have no parameter string after the payload type
        if let Some(rest) = line.strip_prefix("a=fmtp:")
            && !rest.contains(' ')
        {
            continue;
        }
        if line.starts_with("m=") {
            if in_media && !section_has_mid {
                flush_missing_mid(&mut out, section_idx, expected_mid);
            }
            if in_media {
                section_idx += 1;
            }
            in_media = true;
            section_has_mid = false;
            section_has_bw = false;
        } else if in_media && line.starts_with("b=") {
            if section_has_bw {
                continue;
            }
            section_has_bw = true;
        } else if in_media && line.starts_with("a=mid:") {
            section_has_mid = true;
        }
        out.push_str(line);
        out.push_str("\r\n");
    }
    if in_media && !section_has_mid {
        flush_missing_mid(&mut out, section_idx, expected_mid);
    }
    out
}
