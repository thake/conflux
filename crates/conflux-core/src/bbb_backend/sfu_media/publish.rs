use super::*;

pub(super) struct SfuCtrlCtx {
    pub(super) sfu_closed: Arc<std::sync::atomic::AtomicBool>,
    pub(super) outbound_router_task: tokio::task::JoinHandle<()>,
    pub(super) remote_cam_task: tokio::task::JoinHandle<()>,
    pub(super) audio_sfu_opt: Option<BbbSfuClient>,
    pub(super) audio_peer_opt: Option<WebRtcHandle>,
    pub(super) audio_rx_task: Option<tokio::task::JoinHandle<()>>,
    pub(super) audio_sfu_watch: Option<tokio::task::JoinHandle<()>>,
    pub(super) shared_video_sfu_ctrl: SharedVideoSfuSlot,
    pub(super) remote_cam_handles: RemoteCamMap,
    pub(super) remote_screen_handle: Arc<std::sync::Mutex<Option<(BbbSfuClient, WebRtcHandle)>>>,
    pub(super) cmd_rx: mpsc::Receiver<WebRtcMediaCommand>,
    pub(super) bbb_client: conflux_bbb::BbbClient,
    pub(super) events_tx_sfu: broadcast::Sender<ConferenceEvent>,
    pub(super) cmd_tx_self: mpsc::WeakSender<WebRtcMediaCommand>,
    pub(super) audio_sfu_ws_dropped: Arc<std::sync::atomic::AtomicBool>,
    pub(super) keyframe_for_sfu: Arc<std::sync::atomic::AtomicBool>,
    pub(super) screen_keyframe_for_sfu: Arc<std::sync::atomic::AtomicBool>,
    pub(super) quality_for_sfu: Arc<conflux_media::AdaptiveVideoQuality>,
    pub(super) sfu_self_cmd_tx: mpsc::WeakSender<WebRtcMediaCommand>,
    pub(super) sfu_watchdog_events_tx: broadcast::Sender<ConferenceEvent>,
    pub(super) ws_sfu_url: String,
    pub(super) token: String,
    pub(super) cookie: Option<String>,
    pub(super) bind_addr: SocketAddr,
    pub(super) turn_servers_for_sfu: Vec<conflux_media::TurnServerConfig>,
    pub(super) audio_out_tx: tokio::sync::watch::Sender<
        Option<mpsc::Sender<conflux_media::webrtc::WebRtcOutboundSample>>,
    >,
    pub(super) cam_out_tx: tokio::sync::watch::Sender<
        Option<mpsc::Sender<conflux_media::webrtc::WebRtcOutboundSample>>,
    >,
    pub(super) screen_out_tx: tokio::sync::watch::Sender<
        Option<mpsc::Sender<conflux_media::webrtc::WebRtcOutboundSample>>,
    >,
    pub(super) inbound_tx: broadcast::Sender<conflux_media::webrtc::WebRtcInboundSample>,
    pub(super) local_sharing_screen: Arc<std::sync::atomic::AtomicBool>,
    pub(super) session_cam_stream_name: String,
    pub(super) self_uid: String,
    pub(super) viewport_vis_tx: mpsc::Sender<(String, bool)>,
    pub(super) codec_tx: tokio::sync::watch::Sender<conflux_media::VideoCodec>,
    pub(super) screen_has_audio_tx: tokio::sync::watch::Sender<bool>,
}

pub(super) fn spawn_sfu_ctrl_task(ctx: SfuCtrlCtx) -> tokio::task::JoinHandle<()> {
    let SfuCtrlCtx {
        sfu_closed,
        outbound_router_task,
        remote_cam_task,
        audio_sfu_opt,
        audio_peer_opt,
        audio_rx_task,
        audio_sfu_watch,
        shared_video_sfu_ctrl,
        remote_cam_handles,
        remote_screen_handle,
        mut cmd_rx,
        bbb_client,
        events_tx_sfu,
        cmd_tx_self,
        audio_sfu_ws_dropped,
        keyframe_for_sfu,
        screen_keyframe_for_sfu,
        quality_for_sfu,
        sfu_self_cmd_tx,
        sfu_watchdog_events_tx,
        ws_sfu_url,
        token,
        cookie,
        bind_addr,
        turn_servers_for_sfu,
        audio_out_tx,
        cam_out_tx,
        screen_out_tx,
        inbound_tx,
        local_sharing_screen,
        session_cam_stream_name,
        self_uid,
        viewport_vis_tx,
        codec_tx,
        screen_has_audio_tx,
    } = ctx;
    tokio::spawn(async move {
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
                                                    peer.video_mid_str().as_deref().unwrap_or("0"),
                                                );
                                                match peer.apply_answer(&normalized_ans) {
                                                    Ok(_) => {
                                                        let _ = codec_tx
                                                            .send(peer.negotiated_video_codec());
                                                        let handle = peer.start();
                                                        let _ = cam_out_tx
                                                            .send(Some(handle.outbound_tx.clone()));
                                                        sfu_backoff.record_success();
                                                        let _ = events_tx_sfu.send(
                                                            ConferenceEvent::StateChanged(
                                                                ConferenceState::Connected,
                                                            ),
                                                        );
                                                        let cam_connected = handle.connected_flag();
                                                        let cam_tx_frames =
                                                            handle.tx_video_counter();
                                                        // Wait for `bbb-webrtc-sfu` `playStart` (media FLOWING) before
                                                        // announcing `cameraBroadcastStart` via GraphQL, matching official
                                                        // BBB 3.0 `VideoProvider.handlePlayStart` so viewers subscribe to a
                                                        // live flowing producer instead of a not-yet-connected peer.
                                                        let mut cam_ev = cam_sfu.subscribe();
                                                        let bbb_ann = bbb_client.clone();
                                                        let stream_ann = cam_stream_name.clone();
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
                                                                let health_fut = tokio::time::sleep(
                                                                    std::time::Duration::from_secs(
                                                                        3,
                                                                    ),
                                                                );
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
                            .stop_media(SfuMediaType::Video, SfuRole::Share, Some(&active_cam_name))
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
                        let attempts: &[bool] = if has_audio { &[true, false] } else { &[false] };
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
                                last_ss_err = Some("BBB SFU WebSocket connection failed".into());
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
                                            let _ = codec_tx.send(peer.negotiated_video_codec());
                                            let handle = peer.start();
                                            let _ = screen_has_audio_tx.send(try_audio);
                                            let _ = screen_out_tx
                                                .send(Some(handle.outbound_tx.clone()));
                                            sfu_backoff.record_success();
                                            let _ =
                                                events_tx_sfu.send(ConferenceEvent::StateChanged(
                                                    ConferenceState::Connected,
                                                ));
                                            local_sharing_screen
                                                .store(true, std::sync::atomic::Ordering::Relaxed);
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
                                reason: last_ss_err
                                    .unwrap_or_else(|| "BBB 3.0 SFU rejected screen share".into()),
                            });
                        }
                    } else if !active && let Some((ss_sfu, handle)) = guard.active_screen_sfu.take()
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
    })
}
