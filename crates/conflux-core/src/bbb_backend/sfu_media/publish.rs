pub(super) use super::publish_guard::SfuCtrlCtx;
use super::publish_guard::{
    SfuAbortGuard, parse_sdp_video_bandwidth_bps, refresh_turn_servers,
    teardown_sfu_ctrl_gracefully,
};
use super::*;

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
        screen_quality_for_sfu,
        ws_sfu_url,
        token,
        cookie,
        bind_addr,
        turn_servers_for_sfu,
        outbound_sinks_tx,
        inbound_tx,
        local_sharing_screen,
        local_sharing_tx,
        session_cam_stream_name,
        self_uid,
        viewport_bus,
        codec_tx,
    } = ctx;
    tokio::spawn(async move {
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
            shared_video_sfu: shared_video_sfu_ctrl.clone(),
            remote_cam_handles: Arc::clone(&remote_cam_handles),
            remote_screen_handle: Arc::clone(&remote_screen_handle),
        };
        let mut want_cam = false;
        let mut want_screen = false;
        let cam_sfu_interrupted = Arc::new(std::sync::atomic::AtomicBool::new(false));
        let cam_started_ok = Arc::new(std::sync::atomic::AtomicBool::new(false));
        let server_interrupted_screen = Arc::new(std::sync::atomic::AtomicBool::new(false));
        let mut audio_ice_disc_since: Option<std::time::Instant> = None;
        let mut cam_ice_disc_since: Option<std::time::Instant> = None;
        let mut screen_ice_disc_since: Option<std::time::Instant> = None;
        let inbound_tx_audio_reconn = inbound_tx.clone();
        let mut last_screen_dims: (u32, u32) = (1280, 720);
        let mut last_screen_has_audio = false;
        let mut audio_backoff = crate::resilience::ReconnectBackoff::new(1, 6);
        let mut cam_backoff = crate::resilience::ReconnectBackoff::new(1, 6);
        let mut screen_backoff = crate::resilience::ReconnectBackoff::new(1, 6);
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
                    if (audio_ws_dead || audio_ice_dead) && audio_backoff.is_ready() {
                        warn!(
                            audio_ws_dead,
                            audio_ice_dead,
                            "BBB 3.0 SFU audio unhealthy — rebuilding audio SFU in-place"
                        );
                        let _ = events_tx_sfu.send(ConferenceEvent::Error(
                            "Connection dropped — reconnecting BBB audio…".into(),
                        ));
                        outbound_sinks_tx.send_modify(|s| s.audio = None);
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
                        let audio_turn_servers =
                            refresh_turn_servers(&bbb_client, &turn_servers_for_sfu).await;
                        match connect_sfu_audio_once(
                            &ws_sfu_url,
                            &token,
                            cookie.as_deref(),
                            bind_addr,
                            &audio_turn_servers,
                        )
                        .await
                        {
                            Ok((new_sfu, mut new_peer, new_audio_ev)) => {
                                outbound_sinks_tx
                                    .send_modify(|s| s.audio = Some(new_peer.outbound_tx.clone()));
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
                                guard.audio_sfu_watch = Some(spawn_audio_sfu_watch(
                                    &new_sfu,
                                    new_audio_ev,
                                    Arc::clone(&audio_sfu_ws_dropped),
                                    events_tx_sfu.clone(),
                                ));
                                guard.audio_peer_opt = Some(new_peer);
                                guard.audio_sfu_opt = Some(new_sfu);
                                audio_backoff.record_success();
                                let _ = events_tx_sfu.send(ConferenceEvent::StateChanged(
                                    ConferenceState::Connected,
                                ));
                                info!("Reconnected BBB 3.0 SFU audio in-place");
                            }
                            Err(e) => {
                                warn!(error = %e, "BBB 3.0 SFU audio in-place reconnect failed");
                                audio_sfu_ws_dropped
                                    .store(true, std::sync::atomic::Ordering::Relaxed);
                                audio_backoff.record_failure();
                            }
                        }
                    }
                    let cam_ws_or_srv_dead = cam_sfu_interrupted
                        .load(std::sync::atomic::Ordering::Acquire)
                        || guard
                            .active_cam_sfu
                            .as_ref()
                            .is_some_and(|(_, sfu, _)| sfu.is_closed());
                    if cam_started_ok.swap(false, std::sync::atomic::Ordering::AcqRel) {
                        cam_backoff.record_success();
                    }
                    if !want_cam {
                        cam_sfu_interrupted.store(false, std::sync::atomic::Ordering::Release);
                    }
                    let cam_dead = want_cam
                        && (cam_ws_or_srv_dead
                            || guard.active_cam_sfu.as_ref().is_some_and(|(_, _, h)| {
                                matches!(
                                    crate::resilience::evaluate_webrtc_health(
                                        h,
                                        &mut cam_ice_disc_since,
                                        std::time::Duration::from_secs(4),
                                        std::time::Duration::from_secs(10),
                                    ),
                                    crate::resilience::MediaHealthDecision::NeedRebuild { .. }
                                )
                            }));
                    if want_cam
                        && (cam_dead || guard.active_cam_sfu.is_none())
                        && cam_backoff.is_ready()
                    {
                        if cam_dead {
                            warn!("BBB 3.0 SFU camera unhealthy — rebuilding camera SFU in-place");
                            let _ = events_tx_sfu.send(ConferenceEvent::Error(
                                "Connection dropped — reconnecting BBB camera…".into(),
                            ));
                            cam_sfu_interrupted.store(false, std::sync::atomic::Ordering::Release);
                            if let Some(h) = guard.cam_announce_task.take() {
                                h.abort();
                            }
                            if let Some((old_name, old_sfu, old_h)) = guard.active_cam_sfu.take() {
                                outbound_sinks_tx.send_modify(|s| s.cam = None);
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
                        cam_backoff.record_failure();
                        let (cam_w, cam_h) = conflux_media::camera_resolution_preset().dimensions();
                        if let Some(tx) = cmd_tx_self.upgrade() {
                            let _ = tx.try_send(WebRtcMediaCommand::SetCameraActive {
                                active: true,
                                width: cam_w as u32,
                                height: cam_h as u32,
                            });
                        }
                    }
                    // `SfuEvent::Disconnected` on screenshare is handled as a clean stop by
                    // `screen_watch_task` (which signals `active: false` + `ScreenShareStopped`),
                    // so the watchdog only rebuilds ICE-disconnected sessions while `want_screen`.
                    let ss_dead = want_screen
                        && guard.active_screen_sfu.as_ref().is_some_and(|(_, h)| {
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
                    if want_screen
                        && (ss_dead || guard.active_screen_sfu.is_none())
                        && screen_backoff.is_ready()
                    {
                        if ss_dead {
                            warn!("BBB 3.0 SFU screen share ICE disconnected — rebuilding screen share SFU in-place");
                            let _ = events_tx_sfu.send(ConferenceEvent::Error(
                                "Connection dropped — reconnecting BBB screen share…".into(),
                            ));
                            if let Some(h) = guard.screen_watch_task.take() {
                                h.abort();
                            }
                            if let Some((old_sfu, old_h)) = guard.active_screen_sfu.take() {
                                outbound_sinks_tx.send_modify(|s| {
                                    s.screen_has_audio = false;
                                    s.screen = None;
                                });
                                old_h.stop_graceful().await;
                                old_sfu.close();
                            }
                            screen_ice_disc_since = None;
                        }
                        screen_backoff.record_failure();
                        if let Some(tx) = cmd_tx_self.upgrade() {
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
                            outbound_sinks_tx
                                .send_modify(|s| s.cam = Some(handle.outbound_tx.clone()));
                            continue;
                        }
                        let cam_stream_name = session_cam_stream_name.clone();
                        // Refresh `/bigbluebutton/api/stuns` before opening the camera PeerConnection
                        // to match official BBB 3.0 HTML5 ICE config fetching and rotate TURN creds.
                        let cam_turn_servers =
                            refresh_turn_servers(&bbb_client, &turn_servers_for_sfu).await;
                        match get_or_connect_video_sfu(
                            &shared_video_sfu_ctrl,
                            &guard.sfu_closed,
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
                                    turn_servers: cam_turn_servers,
                                    ..Default::default()
                                })
                                .await
                                {
                                    Ok((mut peer, offer_sdp)) => {
                                        // Subscribe BEFORE `start_media` so immediate `playStart`/
                                        // `playStop`/`error` events are never missed.
                                        let mut cam_ev = cam_sfu.subscribe();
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
                                                        outbound_sinks_tx.send_modify(|s| {
                                                            s.cam =
                                                                Some(handle.outbound_tx.clone());
                                                        });
                                                        cam_sfu_interrupted.store(
                                                            false,
                                                            std::sync::atomic::Ordering::Release,
                                                        );
                                                        let _ = events_tx_sfu.send(
                                                            ConferenceEvent::StateChanged(
                                                                ConferenceState::Connected,
                                                            ),
                                                        );
                                                        let cam_connected = handle.connected_flag();
                                                        let cam_tx_frames =
                                                            handle.tx_video_counter();
                                                        let bbb_ann = bbb_client.clone();
                                                        let stream_ann = cam_stream_name.clone();
                                                        let cam_int_flag =
                                                            Arc::clone(&cam_sfu_interrupted);
                                                        let cam_ok_flag =
                                                            Arc::clone(&cam_started_ok);
                                                        if let Some(prev) =
                                                            guard.cam_announce_task.take()
                                                        {
                                                            prev.abort();
                                                        }
                                                        guard.cam_announce_task = Some(
                                                            tokio::spawn(async move {
                                                                #[derive(
                                                                    Clone, Copy, PartialEq, Eq,
                                                                )]
                                                                enum PlayStartOutcome {
                                                                    Started,
                                                                    Rejected,
                                                                    TimedOut,
                                                                }
                                                                let outcome = tokio::time::timeout(
                                                                    std::time::Duration::from_secs(4),
                                                                    async {
                                                                        loop {
                                                                            let ev = match cam_ev.recv().await {
                                                                                Ok(ev) => ev,
                                                                                Err(broadcast::error::RecvError::Lagged(skipped)) => {
                                                                                    warn!(skipped, "BBB 3.0 SFU camera playStart receiver lagged");
                                                                                    continue;
                                                                                }
                                                                                Err(broadcast::error::RecvError::Closed) => return PlayStartOutcome::Rejected,
                                                                            };
                                                                            match ev {
                                                                                SfuEvent::PlayStart { camera_id, .. }
                                                                                    if camera_id.is_none()
                                                                                        || camera_id.as_deref() == Some(stream_ann.as_str()) =>
                                                                                {
                                                                                    return PlayStartOutcome::Started;
                                                                                }
                                                                                SfuEvent::Error { camera_id, code, reason }
                                                                                    if camera_id.is_none()
                                                                                        || camera_id.as_deref() == Some(stream_ann.as_str()) =>
                                                                                {
                                                                                    warn!(code, %reason, "BBB 3.0 SFU camera error while waiting for playStart");
                                                                                    return PlayStartOutcome::Rejected;
                                                                                }
                                                                                SfuEvent::Disconnected { reason } => {
                                                                                    warn!(%reason, "BBB 3.0 SFU camera WS closed while waiting for playStart");
                                                                                    return PlayStartOutcome::Rejected;
                                                                                }
                                                                                _ => {}
                                                                            }
                                                                        }
                                                                    },
                                                                )
                                                                .await
                                                                .unwrap_or(PlayStartOutcome::TimedOut);
                                                                if outcome
                                                                    == PlayStartOutcome::Rejected
                                                                {
                                                                    warn!(
                                                                        %stream_ann,
                                                                        "Skipping BBB 3.0 cameraBroadcastStart after SFU rejection/disconnect"
                                                                    );
                                                                    cam_int_flag.store(
                                                                        true,
                                                                        std::sync::atomic::Ordering::Release,
                                                                    );
                                                                    return;
                                                                }
                                                                let dtls_up = cam_connected
                                                                    .load(std::sync::atomic::Ordering::Relaxed);
                                                                if outcome
                                                                    == PlayStartOutcome::TimedOut
                                                                    && !dtls_up
                                                                {
                                                                    warn!(
                                                                        %stream_ann,
                                                                        "Skipping BBB 3.0 cameraBroadcastStart after playStart timeout with DTLS down"
                                                                    );
                                                                    cam_int_flag.store(
                                                                        true,
                                                                        std::sync::atomic::Ordering::Release,
                                                                    );
                                                                    return;
                                                                }
                                                                cam_ok_flag.store(
                                                                    true,
                                                                    std::sync::atomic::Ordering::Release,
                                                                );
                                                                info!(
                                                                    %stream_ann,
                                                                    got_play_start = outcome == PlayStartOutcome::Started,
                                                                    dtls_connected = dtls_up,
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
                                                                                    cam_int_flag.store(
                                                                                        true,
                                                                                        std::sync::atomic::Ordering::Release,
                                                                                    );
                                                                                    break;
                                                                                }
                                                                                Ok(SfuEvent::Error { camera_id, code, reason })
                                                                                    if camera_id.is_none()
                                                                                        || camera_id.as_deref() == Some(stream_ann.as_str()) =>
                                                                                {
                                                                                    warn!(code, %reason, %stream_ann, "BBB 3.0 SFU camera runtime error");
                                                                                }
                                                                                Ok(SfuEvent::Disconnected { reason }) => {
                                                                                    warn!(%reason, %stream_ann, "BBB 3.0 SFU camera WebSocket disconnected");
                                                                                    cam_int_flag.store(
                                                                                        true,
                                                                                        std::sync::atomic::Ordering::Release,
                                                                                    );
                                                                                    break;
                                                                                }
                                                                                Err(broadcast::error::RecvError::Lagged(skipped)) => {
                                                                                    warn!(skipped, %stream_ann, "BBB 3.0 SFU camera health receiver lagged");
                                                                                }
                                                                                Err(broadcast::error::RecvError::Closed) => {
                                                                                    cam_int_flag.store(
                                                                                        true,
                                                                                        std::sync::atomic::Ordering::Release,
                                                                                    );
                                                                                    break;
                                                                                }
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
                                                let msg = e.to_string();
                                                warn!(error = %msg, "BBB 3.0 SFU camera start failed");
                                                let lower = msg.to_ascii_lowercase();
                                                if lower.contains("2001")
                                                    || lower.contains("2003")
                                                    || lower.contains("2200")
                                                    || lower.contains("forbidden")
                                                    || lower.contains("not allowed")
                                                    || lower.contains("locked")
                                                {
                                                    want_cam = false;
                                                    let _ = events_tx_sfu.send(
                                                        ConferenceEvent::Error(format!(
                                                            "BBB camera rejected by server: {msg}"
                                                        )),
                                                    );
                                                }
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
                    } else if !active {
                        cam_sfu_interrupted.store(false, std::sync::atomic::Ordering::Release);
                        cam_ice_disc_since = None;
                        if let Some(h) = guard.cam_announce_task.take() {
                            h.abort();
                        }
                        if let Some((active_cam_name, cam_sfu, handle)) =
                            guard.active_cam_sfu.take()
                        {
                            outbound_sinks_tx.send_modify(|s| s.cam = None);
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
                }
                WebRtcMediaCommand::SetScreenShareActive {
                    active,
                    width,
                    height,
                    has_audio,
                } => {
                    want_screen = active;
                    // Support toggling system audio live mid-share on BBB 3.0 SFU: disabling audio
                    // silences the audio sink immediately; enabling audio on a video-only SFU
                    // session tears down and re-publishes with `hasAudio: true`.
                    if active
                        && guard.active_screen_sfu.is_some()
                        && has_audio != last_screen_has_audio
                    {
                        if !has_audio {
                            last_screen_has_audio = false;
                            outbound_sinks_tx.send_modify(|s| s.screen_has_audio = false);
                        } else if let Some((old_sfu, old_h)) = guard.active_screen_sfu.take() {
                            if let Some(h) = guard.screen_watch_task.take() {
                                h.abort();
                            }
                            outbound_sinks_tx.send_modify(|s| {
                                s.screen_has_audio = false;
                                s.screen = None;
                            });
                            old_h.stop_graceful().await;
                            let _ = old_sfu
                                .stop_media(SfuMediaType::Screenshare, SfuRole::Share, None)
                                .await;
                            old_sfu.close();
                        }
                    }
                    if active && guard.active_screen_sfu.is_none() {
                        last_screen_dims = (width.max(640), height.max(360));
                        last_screen_has_audio = has_audio;
                        // Verify meeting/voiceBridge context BEFORE mutating `local_sharing_screen`
                        // or tearing down an active remote viewer so an early exit never strands
                        // `want_screen` / `local_sharing_screen` or silently omits `ScreenShareFailed`.
                        let Some((meeting_id, voice_conf, user_id, user_name)) =
                            bbb_client.screenshare_context().await
                        else {
                            warn!(
                                "Cannot start BBB 3.0 SFU screen share: missing meetingId/voiceConf"
                            );
                            want_screen = false;
                            let _ = events_tx_sfu.send(ConferenceEvent::ScreenShareFailed {
                                reason: "BBB 3.0 meeting context unavailable for screen share"
                                    .into(),
                            });
                            continue;
                        };
                        // Mark local sharing active immediately and notify `viewers.rs` to cancel
                        // any in-flight or active remote screenshare viewer so presenter takeover
                        // never leaves the previous presenter's stopped stream as a black frame.
                        local_sharing_screen.store(true, std::sync::atomic::Ordering::Release);
                        let _ = local_sharing_tx.send(LocalShareSignal::Active);
                        if close_remote_screen_slot(&remote_screen_handle, &inbound_tx) {
                            info!(
                                "Closed active remote BBB 3.0 SFU screen share viewer on local presenter takeover"
                            );
                        }
                        // BBB 3.0 SFU uses independent mediasoup producers for webcam (`active_cam_sfu`)
                        // and screenshare (`active_screen_sfu`), so keep any active webcam running
                        // concurrently alongside the screen share.
                        if bbb_client.is_moderator().await && !bbb_client.is_presenter().await {
                            let _ = bbb_client.set_presenter(&self_uid).await;
                            // Give akka-bbb-apps a brief moment to apply presenter rights before SFU auth check
                            tokio::time::sleep(std::time::Duration::from_millis(250)).await;
                        }
                        let ss_turn_servers =
                            refresh_turn_servers(&bbb_client, &turn_servers_for_sfu).await;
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
                                    quality: Some(Arc::clone(&screen_quality_for_sfu)),
                                    turn_servers: ss_turn_servers.clone(),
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
                                bitrate: if width > 1920 || height > 1080 {
                                    2500
                                } else {
                                    1800
                                },
                                width,
                                height,
                            };
                            // Subscribe BEFORE `start_screenshare_sender` so immediate server
                            // rejections, `stopSharing`, or disconnects are never missed.
                            let mut ss_ev = ss_sfu.subscribe();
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
                                            let sdp_cap_bps =
                                                parse_sdp_video_bandwidth_bps(&ans_sdp)
                                                    .unwrap_or(0);
                                            screen_quality_for_sfu
                                                .set_external_cap_bps(sdp_cap_bps);
                                            server_interrupted_screen
                                                .store(false, std::sync::atomic::Ordering::Release);
                                            let _ = codec_tx.send(peer.negotiated_video_codec());
                                            let handle = peer.start();
                                            last_screen_has_audio = try_audio;
                                            outbound_sinks_tx.send_modify(|s| {
                                                s.screen_has_audio = try_audio;
                                                s.screen = Some(handle.outbound_tx.clone());
                                            });
                                            screen_backoff.record_success();
                                            let _ =
                                                events_tx_sfu.send(ConferenceEvent::StateChanged(
                                                    ConferenceState::Connected,
                                                ));
                                            local_sharing_screen
                                                .store(true, std::sync::atomic::Ordering::Release);
                                            let _ = local_sharing_tx.send(LocalShareSignal::Active);
                                            let ss_connected = handle.connected_flag();
                                            let ss_tx_frames = handle.tx_video_counter();
                                            let ss_cmd_tx = cmd_tx_self.clone();
                                            let ss_events_tx = events_tx_sfu.clone();
                                            let ss_uid = self_uid.clone();
                                            let ss_interrupted =
                                                Arc::clone(&server_interrupted_screen);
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
                                                                        ss_interrupted.store(
                                                                            true,
                                                                            std::sync::atomic::Ordering::Release,
                                                                        );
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
                                                                    Ok(SfuEvent::Error { code, reason, .. }) => {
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
                            local_sharing_screen.store(false, std::sync::atomic::Ordering::Release);
                            let _ = local_sharing_tx
                                .send(LocalShareSignal::Idle { check_remote: true });
                            let _ = events_tx_sfu.send(ConferenceEvent::ScreenShareFailed {
                                reason: last_ss_err
                                    .unwrap_or_else(|| "BBB 3.0 SFU rejected screen share".into()),
                            });
                        }
                    } else if !active {
                        if let Some((ss_sfu, handle)) = guard.active_screen_sfu.take() {
                            if let Some(h) = guard.screen_watch_task.take() {
                                h.abort();
                            }
                            outbound_sinks_tx.send_modify(|s| {
                                s.screen_has_audio = false;
                                s.screen = None;
                            });
                            screen_ice_disc_since = None;
                            handle.stop_graceful().await;
                            let _ = ss_sfu
                                .stop_media(SfuMediaType::Screenshare, SfuRole::Send, None)
                                .await;
                            ss_sfu.close();
                            info!("Stopped BBB 3.0 SFU outbound screen share");
                        }
                        screen_quality_for_sfu.set_external_cap_bps(0);
                        // Clear `local_sharing_screen` AFTER `stop_media`/`close` and probe for
                        // a remote share if the server interrupted our share (preemption before
                        // GraphQL `SelfRoleUpdated` arrives) OR another user took presenter rights.
                        let was_interrupted = server_interrupted_screen
                            .swap(false, std::sync::atomic::Ordering::AcqRel);
                        let check_remote = was_interrupted || !bbb_client.is_presenter().await;
                        local_sharing_screen.store(false, std::sync::atomic::Ordering::Release);
                        let _ = local_sharing_tx.send(LocalShareSignal::Idle { check_remote });
                    }
                }
                WebRtcMediaCommand::SetRemoteVideoViewport { mid, visible, .. } => {
                    if let Some(ref vbus) = viewport_bus {
                        vbus.update(mid, visible);
                    }
                }
                WebRtcMediaCommand::Close => {
                    break;
                }
            }
        }
        teardown_sfu_ctrl_gracefully(
            &mut guard,
            &bbb_client,
            &local_sharing_screen,
            &local_sharing_tx,
            &outbound_sinks_tx,
        )
        .await;
    })
}
