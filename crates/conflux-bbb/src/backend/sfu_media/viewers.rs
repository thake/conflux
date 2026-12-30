use super::policy::{CameraThresholdDebouncer, CameraViewerReconciler, RemoteScreenCoordinator};
use super::*;
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};

/// RAII guard ensuring `stream_id` is removed from `connecting_cams` even on task abort or panic.
struct ConnectingCamGuard {
    set: Arc<std::sync::Mutex<HashSet<String>>>,
    stream_id: String,
}

impl Drop for ConnectingCamGuard {
    fn drop(&mut self) {
        if let Ok(mut g) = self.set.lock() {
            g.remove(&self.stream_id);
        }
    }
}

/// RAII guard ensuring a `watch::Sender<bool>` teardown gate signals `true` and cleans up
/// `stopping_cams` even if the teardown task is aborted or panics (immune to lost wakeups!).
struct StoppingCamGuard {
    map: Arc<std::sync::Mutex<HashMap<String, tokio::sync::watch::Receiver<bool>>>>,
    stream_id: String,
    done_tx: tokio::sync::watch::Sender<bool>,
}

impl Drop for StoppingCamGuard {
    fn drop(&mut self) {
        if let Ok(mut g) = self.map.lock() {
            g.remove(&self.stream_id);
        }
        let _ = self.done_tx.send(true);
    }
}

/// Owned slot for an in-flight remote screenshare negotiation task; aborts on drop or replace.
struct ScreenConnectSlot(Option<tokio::task::JoinHandle<()>>);

impl ScreenConnectSlot {
    fn is_inflight(&mut self) -> bool {
        if self.0.as_ref().is_some_and(|h| h.is_finished()) {
            self.0 = None;
        }
        self.0.is_some()
    }

    fn set(&mut self, handle: tokio::task::JoinHandle<()>) {
        if let Some(prev) = self.0.replace(handle) {
            prev.abort();
        }
    }

    fn abort_and_clear(&mut self) -> bool {
        if let Some(prev) = self.0.take() {
            let active = !prev.is_finished();
            prev.abort();
            active
        } else {
            false
        }
    }
}

impl Drop for ScreenConnectSlot {
    fn drop(&mut self) {
        if let Some(prev) = self.0.take() {
            prev.abort();
        }
    }
}

pub(super) struct RemoteViewersCtx {
    pub(super) bbb_events: broadcast::Receiver<BbbEvent>,
    pub(super) bbb_client_view: crate::BbbClient,
    pub(super) ws_sfu_view: String,
    pub(super) tok_view: String,
    pub(super) cookie_view: Option<String>,
    pub(super) self_uid_view: String,
    pub(super) inbound_tx_cam: broadcast::Sender<conflux_rtc::webrtc::WebRtcInboundSample>,
    pub(super) local_sharing_view: Arc<AtomicBool>,
    pub(super) local_sharing_rx: tokio::sync::watch::Receiver<LocalShareSignal>,
    pub(super) quality_for_cam_policy: Arc<conflux_rtc::AdaptiveVideoQuality>,
    pub(super) viewport_bus: ViewportVisibilityBus,
    pub(super) viewport_vis_rx: tokio::sync::watch::Receiver<u64>,
    pub(super) sfu_closed_view: Arc<AtomicBool>,
    pub(super) remote_cams_bg: RemoteCamMap,
    pub(super) remote_screen_bg: RemoteScreenSlot,
    pub(super) shared_video_sfu_view: SharedVideoSfuSlot,
    pub(super) bind_addr: SocketAddr,
    pub(super) stun_servers: Vec<SocketAddr>,
    pub(super) turn_servers: Vec<conflux_rtc::TurnServerConfig>,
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
        mut local_sharing_rx,
        quality_for_cam_policy,
        viewport_bus,
        mut viewport_vis_rx,
        sfu_closed_view,
        remote_cams_bg,
        remote_screen_bg,
        shared_video_sfu_view,
        bind_addr,
        stun_servers,
        turn_servers,
        speakers_tx,
    } = ctx;
    tokio::spawn(async move {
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

        let connecting_cams: Arc<std::sync::Mutex<HashSet<String>>> =
            Arc::new(std::sync::Mutex::new(HashSet::new()));
        // Per-stream watch-based teardown gate (`false` -> `true`): immune to lost wakeups
        // regardless of lock-drop ordering between teardown completion and rapid re-subscribe.
        let stopping_cams: Arc<
            std::sync::Mutex<HashMap<String, tokio::sync::watch::Receiver<bool>>>,
        > = Arc::new(std::sync::Mutex::new(HashMap::new()));
        let mut screen_coord = RemoteScreenCoordinator::default();
        let mut screen_connect_slot = ScreenConnectSlot(None);
        let want_remote_screen = Arc::new(AtomicBool::new(false));
        let remote_screen_gen = Arc::new(AtomicU64::new(0));
        let stun_servers_shared = Arc::new(stun_servers);
        let turn_servers_shared = Arc::new(turn_servers);
        let shared_wanted_ids: Arc<std::sync::Mutex<HashSet<String>>> =
            Arc::new(std::sync::Mutex::new(HashSet::new()));
        let mut latest_streams: Vec<(String, String, String)> = Vec::new();
        let mut reconciler = CameraViewerReconciler::default();
        let mut cam_policy = bbb_client_view.camera_quality_policy().await;
        let mut is_privileged = bbb_client_view.is_camera_privileged().await;
        let mut debouncer = CameraThresholdDebouncer::new(
            quality_for_cam_policy.external_cap_bps(),
            quality_for_cam_policy.external_max_height(),
        );
        let mut initial_iter = initial_events.into_iter();
        // Returns `true` ONLY when a cancelled/rejected connect task observes that its stream
        // became wanted again during teardown, triggering an immediate re-reconcile without
        // spinning on permanent SFU errors.
        let mut viewer_tasks: tokio::task::JoinSet<bool> = tokio::task::JoinSet::new();
        let mut health_tick = tokio::time::interval(std::time::Duration::from_millis(2500));
        health_tick.set_missed_tick_behavior(tokio::time::MissedTickBehavior::Delay);
        health_tick.tick().await;
        let mut cam_retry_backoff = conflux_core::resilience::ReconnectBackoff::new(2, 16);
        let mut screen_retry_backoff = conflux_core::resilience::ReconnectBackoff::new(2, 16);

        loop {
            let mut reconcile_cameras = false;
            while let Some(res) = viewer_tasks.try_join_next() {
                if matches!(res, Ok(true)) {
                    reconcile_cameras = true;
                }
            }
            let ev_opt: Option<BbbEvent> = if reconcile_cameras {
                None
            } else if let Some(seed_ev) = initial_iter.next() {
                Some(seed_ev)
            } else {
                let pending_debounce = async {
                    match debouncer.next_deadline() {
                        Some(deadline) => {
                            tokio::time::sleep_until(tokio::time::Instant::from_std(deadline))
                                .await;
                        }
                        None => std::future::pending::<()>().await,
                    }
                };
                tokio::select! {
                    () = pending_debounce => {
                        if let Some((cap, max_h)) = debouncer.poll_due(std::time::Instant::now()) {
                            apply_threshold_cap(
                                &quality_for_cam_policy,
                                cap,
                                max_h,
                                latest_streams.len(),
                                is_privileged,
                            );
                        }
                        None
                    }
                    _ = health_tick.tick() => {
                        let any_dead_cam = remote_cams_bg.lock().is_ok_and(|m| {
                            m.values()
                                .any(|(sfu, peer, _)| sfu.is_closed() || peer.is_ice_disconnected())
                        });
                        // Acquire each `std::sync::Mutex` sequentially (never nested) to preserve
                        // strict lock-order independence with `viewer_tasks` commit (`cams -> wanted`).
                        let mut missing_cams: Vec<String> = shared_wanted_ids
                            .lock()
                            .map(|w| w.iter().cloned().collect())
                            .unwrap_or_default();
                        if !missing_cams.is_empty()
                            && let Ok(subs) = remote_cams_bg.lock()
                        {
                            missing_cams.retain(|sid| !subs.contains_key(sid));
                        }
                        if !missing_cams.is_empty()
                            && let Ok(conns) = connecting_cams.lock()
                        {
                            missing_cams.retain(|sid| !conns.contains(sid));
                        }
                        if !missing_cams.is_empty()
                            && let Ok(stops) = stopping_cams.lock()
                        {
                            missing_cams.retain(|sid| !stops.contains_key(sid));
                        }
                        let any_missing_wanted_cam = !missing_cams.is_empty();
                        if any_dead_cam {
                            cam_retry_backoff.record_success();
                            reconcile_cameras = true;
                        } else if any_missing_wanted_cam {
                            if cam_retry_backoff.is_ready() {
                                cam_retry_backoff.record_failure();
                                reconcile_cameras = true;
                            }
                        } else {
                            cam_retry_backoff.record_success();
                        }
                        let (has_active_screen, dead_screen) = remote_screen_bg
                            .lock()
                            .map(|g| match g.as_ref() {
                                Some((sfu, peer, _)) => {
                                    (true, sfu.is_closed() || peer.is_ice_disconnected())
                                }
                                None => (false, false),
                            })
                            .unwrap_or((false, false));
                        let want_screen_now = !local_sharing_view.load(Ordering::Acquire)
                            && want_remote_screen.load(Ordering::Acquire);
                        let missing_screen = want_screen_now
                            && !has_active_screen
                            && !screen_connect_slot.is_inflight();
                        if dead_screen && want_screen_now {
                            screen_retry_backoff.record_success();
                            Some(BbbEvent::ScreenShareStarted {
                                presenter_id: "presenter".into(),
                                presenter_name: "Presenter".into(),
                            })
                        } else if missing_screen {
                            if screen_retry_backoff.is_ready() {
                                screen_retry_backoff.record_failure();
                                Some(BbbEvent::ScreenShareStarted {
                                    presenter_id: "presenter".into(),
                                    presenter_name: "Presenter".into(),
                                })
                            } else {
                                None
                            }
                        } else {
                            if has_active_screen || !want_screen_now {
                                screen_retry_backoff.record_success();
                            }
                            None
                        }
                    }
                    Some(res) = viewer_tasks.join_next(), if !viewer_tasks.is_empty() => {
                        if matches!(res, Ok(true)) {
                            reconcile_cameras = true;
                        }
                        None
                    }
                    res = bbb_events.recv() => match res {
                        Ok(ev) => Some(ev),
                        Err(broadcast::error::RecvError::Lagged(skipped)) => {
                            warn!(skipped, "BBB 3.0 SFU remote-viewer event receiver lagged; re-hydrating state");
                            latest_streams = bbb_client_view.active_camera_streams().await;
                            cam_policy = bbb_client_view.camera_quality_policy().await;
                            is_privileged = bbb_client_view.is_camera_privileged().await;
                            reconcile_cameras = true;
                            let remote_ss_active = bbb_client_view.has_active_screenshare().await;
                            if remote_ss_active && !local_sharing_view.load(Ordering::Acquire) {
                                Some(BbbEvent::ScreenShareStarted {
                                    presenter_id: "presenter".into(),
                                    presenter_name: "Presenter".into(),
                                })
                            } else if !remote_ss_active
                                && (remote_screen_bg.lock().is_ok_and(|g| g.is_some())
                                    || screen_connect_slot.is_inflight())
                            {
                                Some(BbbEvent::ScreenShareStopped {
                                    presenter_id: String::new(),
                                })
                            } else {
                                None
                            }
                        }
                        Err(broadcast::error::RecvError::Closed) => break,
                    },
                    changed = viewport_vis_rx.changed() => {
                        if changed.is_err() {
                            break;
                        }
                        let _ = *viewport_vis_rx.borrow_and_update();
                        for (mid, visible) in viewport_bus.take_all() {
                            if reconciler.set_mid_visible(mid, visible) {
                                reconcile_cameras = true;
                            }
                        }
                        None
                    }
                    changed = local_sharing_rx.changed() => {
                        if changed.is_err() {
                            break;
                        }
                        let sig = *local_sharing_rx.borrow_and_update();
                        match sig {
                            LocalShareSignal::Active => {
                                want_remote_screen.store(false, Ordering::Release);
                                let stop_gen = screen_coord.on_local_takeover();
                                remote_screen_gen.store(stop_gen, Ordering::Release);
                                let was_connecting = screen_connect_slot.abort_and_clear();
                                let closed_active =
                                    close_remote_screen_slot(&remote_screen_bg, &inbound_tx_cam);
                                if !closed_active && was_connecting {
                                    let _ = inbound_tx_cam
                                        .send(WebRtcInboundSample::video_ended("screenshare"));
                                    let _ = inbound_tx_cam
                                        .send(WebRtcInboundSample::audio_ended("screenshare-audio"));
                                }
                                None
                            }
                            LocalShareSignal::Idle { check_remote: true }
                                if bbb_client_view.has_active_screenshare().await =>
                            {
                                // Local share failed or was preempted by a remote presenter:
                                // immediately re-trigger remote viewer subscription.
                                Some(BbbEvent::ScreenShareStarted {
                                    presenter_id: "presenter".into(),
                                    presenter_name: "Presenter".into(),
                                })
                            }
                            LocalShareSignal::Idle { .. } => None,
                        }
                    }
                }
            };

            if let Some(ev) = ev_opt {
                match ev {
                    BbbEvent::ScreenShareStarted { .. } => {
                        let local_sharing = local_sharing_view.load(Ordering::Acquire);
                        if local_sharing {
                            // Local presenter took over screensharing: invalidate any in-flight or
                            // lingering remote viewer immediately so the old presenter's stream
                            // cannot stay open as a black frame.
                            want_remote_screen.store(false, Ordering::Release);
                            let stop_gen = screen_coord.on_local_takeover();
                            remote_screen_gen.store(stop_gen, Ordering::Release);
                            let was_connecting = screen_connect_slot.abort_and_clear();
                            if close_remote_screen_slot(&remote_screen_bg, &inbound_tx_cam) {
                                info!(
                                    "Stopped stale remote BBB 3.0 SFU screen share viewer while local user is sharing"
                                );
                            } else if was_connecting {
                                let _ = inbound_tx_cam
                                    .send(WebRtcInboundSample::video_ended("screenshare"));
                                let _ = inbound_tx_cam
                                    .send(WebRtcInboundSample::audio_ended("screenshare-audio"));
                            }
                            continue;
                        }
                        want_remote_screen.store(true, Ordering::Release);
                        // Evict any dead remote screenshare viewer whose SFU WS or ICE dropped so
                        // `on_started` can cleanly resubscribe instead of staying stuck on a black tile.
                        let stale_screen_dead = remote_screen_bg.lock().is_ok_and(|g| {
                            g.as_ref().is_some_and(|(sfu, peer, _)| {
                                sfu.is_closed() || peer.is_ice_disconnected()
                            })
                        });
                        if stale_screen_dead {
                            warn!(
                                "Evicting dead remote BBB 3.0 SFU screenshare viewer before resubscribe"
                            );
                            let _ = close_remote_screen_slot(&remote_screen_bg, &inbound_tx_cam);
                        }
                        let has_active = remote_screen_bg.lock().is_ok_and(|g| g.is_some());
                        let has_inflight = screen_connect_slot.is_inflight();
                        let Some(my_gen) = screen_coord.on_started(false, has_active, has_inflight)
                        else {
                            continue;
                        };
                        remote_screen_gen.store(my_gen, Ordering::Release);
                        // Spawn screenshare viewer negotiation onto an owned abort-on-drop slot so
                        // WebSocket/ICE handshakes never stall viewport updates or debounce timers
                        // and rapid presenter takeover cleanly aborts stale in-flight attempts.
                        let bbb_c = bbb_client_view.clone();
                        let ws_c = ws_sfu_view.clone();
                        let tok_c = tok_view.clone();
                        let cookie_c = cookie_view.clone();
                        let inbound_c = inbound_tx_cam.clone();
                        let local_sh_c = Arc::clone(&local_sharing_view);
                        let closed_c = Arc::clone(&sfu_closed_view);
                        let screen_slot_c = Arc::clone(&remote_screen_bg);
                        let want_c = Arc::clone(&want_remote_screen);
                        let gen_c = Arc::clone(&remote_screen_gen);
                        let stun_c = Arc::clone(&stun_servers_shared);
                        let turn_c = Arc::clone(&turn_servers_shared);
                        screen_connect_slot.set(tokio::spawn(async move {
                            let Some((meeting_id, voice_conf, user_id, user_name)) =
                                bbb_c.screenshare_context().await
                            else {
                                warn!(
                                    "Skipping BBB 3.0 SFU screenshare viewer: missing meeting/voiceBridge context"
                                );
                                return;
                            };
                            let sfu = match BbbSfuClient::connect_with_cookie(
                                &ws_c,
                                &tok_c,
                                cookie_c.as_deref(),
                            )
                            .await
                            {
                                Ok(sfu) => sfu,
                                Err(e) => {
                                    warn!(error = %e, "BBB 3.0 SFU screenshare viewer WS connect failed");
                                    return;
                                }
                            };
                            let remote_has_audio = bbb_c.active_screenshare_has_audio().await;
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
                                    match WebRtcPeer::accept_offer_with_ice_e2ee_and_fallback(
                                        &clean_offer,
                                        bind_addr,
                                        false,
                                        None,
                                        None,
                                        &stun_c,
                                        &turn_c,
                                        None,
                                        true,
                                    )
                                    .await
                                    {
                                        Ok((peer, ans_sdp)) => {
                                            match sfu
                                                .send_screenshare_subscriber_answer(
                                                    &voice_conf,
                                                    &user_id,
                                                    &ans_sdp,
                                                )
                                                .await
                                            {
                                                Ok(()) => {
                                                    let mut handle = peer.start();
                                                    // Verify generation & active desire under `screen_slot_c`
                                                    // BEFORE spawning the sample forwarder or committing so a
                                                    // concurrent `ScreenShareStopped` can never leave a stale
                                                    // handle poisoning future remote screen shares.
                                                    let stale = closed_c.load(Ordering::Acquire)
                                                        || local_sh_c.load(Ordering::Acquire)
                                                        || !want_c.load(Ordering::Acquire)
                                                        || gen_c.load(Ordering::Acquire) != my_gen;
                                                    if stale {
                                                        handle.stop();
                                                        sfu.close();
                                                        return;
                                                    }
                                                    let mut ss_rx = std::mem::replace(
                                                        &mut handle.inbound_rx,
                                                        mpsc::channel(1).1,
                                                    );
                                                    // Commit under `screen_slot_c` BEFORE spawning
                                                    // `fwd_task` so a rejected/cancelled viewer can
                                                    // never emit a sample after `video_ended`.
                                                    let rejected =
                                                        if let Ok(mut g) = screen_slot_c.lock() {
                                                            if closed_c.load(Ordering::Acquire)
                                                                || local_sh_c
                                                                    .load(Ordering::Acquire)
                                                                || !want_c.load(Ordering::Acquire)
                                                                || gen_c.load(Ordering::Acquire)
                                                                    != my_gen
                                                            {
                                                                Some((sfu, handle))
                                                            } else {
                                                                let fwd = inbound_c.clone();
                                                                let fwd_task =
                                                                    tokio::spawn(async move {
                                                                        while let Some(mut sample) =
                                                                            ss_rx.recv().await
                                                                        {
                                                                            if sample.kind
                                                                                == WebRtcMediaKind::Audio
                                                                            {
                                                                                sample.mid =
                                                                                    "screenshare-audio"
                                                                                        .to_string();
                                                                            } else {
                                                                                sample.mid =
                                                                                    "screenshare"
                                                                                        .to_string();
                                                                                sample.label = Some(
                                                                                    "Screen Share"
                                                                                        .to_string(),
                                                                                );
                                                                            }
                                                                            let _ = fwd.send(sample);
                                                                        }
                                                                    });
                                                                if let Some((
                                                                    old_sfu,
                                                                    old_h,
                                                                    old_fwd,
                                                                )) = g.replace((
                                                                    sfu, handle, fwd_task,
                                                                )) {
                                                                    old_fwd.abort();
                                                                    old_h.stop();
                                                                    old_sfu.close();
                                                                }
                                                                None
                                                            }
                                                        } else {
                                                            Some((sfu, handle))
                                                        };
                                                    if let Some((sfu, handle)) = rejected {
                                                        handle.stop();
                                                        sfu.close();
                                                        return;
                                                    }
                                                    info!(
                                                        has_audio = remote_has_audio,
                                                        "Subscribed to remote BBB 3.0 SFU screen share"
                                                    );
                                                }
                                                Err(e) => {
                                                    warn!(error = %e, "BBB 3.0 SFU screenshare subscriber answer send failed");
                                                    sfu.close();
                                                }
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
                        }));
                    }
                    BbbEvent::ScreenShareStopped { .. } => {
                        want_remote_screen.store(false, Ordering::Release);
                        let stop_gen = screen_coord.on_stopped();
                        remote_screen_gen.store(stop_gen, Ordering::Release);
                        let was_connecting = screen_connect_slot.abort_and_clear();
                        if close_remote_screen_slot(&remote_screen_bg, &inbound_tx_cam) {
                            info!("Stopped remote BBB 3.0 SFU screen share viewer");
                        } else if was_connecting {
                            let _ = inbound_tx_cam
                                .send(WebRtcInboundSample::video_ended("screenshare"));
                            let _ = inbound_tx_cam
                                .send(WebRtcInboundSample::audio_ended("screenshare-audio"));
                            info!(
                                "Cancelled in-flight BBB 3.0 SFU remote screen share negotiation"
                            );
                        }
                    }
                    BbbEvent::SelfRoleUpdated {
                        is_presenter: false,
                        ..
                    } => {
                        // If another user took presenter rights and started sharing while our
                        // StopSharing raced ahead of GraphQL `user` update, subscribe now.
                        if !local_sharing_view.load(Ordering::Acquire)
                            && remote_screen_bg.lock().is_ok_and(|g| g.is_none())
                            && !screen_connect_slot.is_inflight()
                            && bbb_client_view.has_active_screenshare().await
                        {
                            let _ = local_sharing_rx.borrow_and_update();
                            initial_iter = vec![BbbEvent::ScreenShareStarted {
                                presenter_id: "presenter".into(),
                                presenter_name: "Presenter".into(),
                            }]
                            .into_iter();
                        }
                    }
                    BbbEvent::CameraQualityPolicyUpdated(pol) => {
                        cam_policy = pol;
                        reconcile_cameras = true;
                    }
                    BbbEvent::SelfCameraPrivilegeUpdated { privileged, .. } => {
                        if is_privileged != privileged {
                            is_privileged = privileged;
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
                if let Some((cap, max_h)) = debouncer.evaluate(
                    &cam_policy,
                    latest_streams.len(),
                    is_privileged,
                    std::time::Instant::now(),
                ) {
                    apply_threshold_cap(
                        &quality_for_cam_policy,
                        cap,
                        max_h,
                        latest_streams.len(),
                        is_privileged,
                    );
                }

                // Evict any dead remote SFU camera viewers whose shared WS closed or ICE dropped
                // so the reconciler immediately re-subscribes them; when the shared SFU WS is
                // still open (ICE-only drop), serialize `stop_media` through `stopping_cams`.
                let mut dead_viewers: Vec<(String, Arc<BbbSfuClient>, WebRtcHandle)> = Vec::new();
                if let Ok(mut map) = remote_cams_bg.lock() {
                    let dead_ids: Vec<String> = map
                        .iter()
                        .filter(|(_, (sfu, peer, _))| sfu.is_closed() || peer.is_ice_disconnected())
                        .map(|(k, _)| k.clone())
                        .collect();
                    for sid in dead_ids {
                        if let Some((sfu, peer, fwd_task)) = map.remove(&sid) {
                            warn!(%sid, "Evicting dead remote BBB 3.0 SFU webcam viewer for resubscribe");
                            fwd_task.abort();
                            if sfu.is_closed() {
                                peer.stop();
                            } else {
                                dead_viewers.push((sid, sfu, peer));
                            }
                        }
                    }
                }
                for (sid, sfu, peer) in dead_viewers {
                    let (done_tx, done_rx) = tokio::sync::watch::channel(false);
                    if let Ok(mut map) = stopping_cams.lock() {
                        map.insert(sid.clone(), done_rx);
                    }
                    let stop_guard = StoppingCamGuard {
                        map: Arc::clone(&stopping_cams),
                        stream_id: sid.clone(),
                        done_tx,
                    };
                    viewer_tasks.spawn(async move {
                        let _guard = stop_guard;
                        peer.stop_graceful().await;
                        let _ = sfu
                            .stop_media(SfuMediaType::Video, SfuRole::Viewer, Some(&sid))
                            .await;
                        false
                    });
                }
                let subscribed_now: HashSet<String> = remote_cams_bg
                    .lock()
                    .map(|m| m.keys().cloned().collect())
                    .unwrap_or_default();
                let plan = reconciler.reconcile(
                    &latest_streams,
                    &self_uid_view,
                    &cam_policy,
                    &subscribed_now,
                );
                for gone in plan.ended_offscreen {
                    let _ = inbound_tx_cam.send(WebRtcInboundSample::video_ended(gone));
                }
                for (stream_id, user_name) in plan.announcements {
                    let _ = inbound_tx_cam
                        .send(WebRtcInboundSample::video_announced(stream_id, user_name));
                }
                if let Ok(mut sw) = shared_wanted_ids.lock() {
                    *sw = plan.wanted_ids.clone();
                }

                let mut stopped_viewers: Vec<(String, Arc<BbbSfuClient>, WebRtcHandle)> =
                    Vec::new();
                if let Ok(mut map) = remote_cams_bg.lock() {
                    let drop_ids: Vec<String> = map
                        .keys()
                        .filter(|k| !plan.wanted_ids.contains(*k))
                        .cloned()
                        .collect();
                    for sid in drop_ids {
                        if let Some((sfu, peer, fwd_task)) = map.remove(&sid) {
                            // Abort forwarder BEFORE emitting `video_ended` so buffered frames
                            // can never resurrect the closed/paused camera tile.
                            fwd_task.abort();
                            if !plan.all_active_ids.contains(&sid) {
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
                    let (done_tx, done_rx) = tokio::sync::watch::channel(false);
                    if let Ok(mut map) = stopping_cams.lock() {
                        map.insert(sid.clone(), done_rx);
                    }
                    let stop_guard = StoppingCamGuard {
                        map: Arc::clone(&stopping_cams),
                        stream_id: sid.clone(),
                        done_tx,
                    };
                    viewer_tasks.spawn(async move {
                        let _guard = stop_guard;
                        peer.stop_graceful().await;
                        let _ = sfu
                            .stop_media(SfuMediaType::Video, SfuRole::Viewer, Some(&sid))
                            .await;
                        false
                    });
                }

                for (stream_id, user_name) in plan.wanted_streams {
                    if remote_cams_bg
                        .lock()
                        .is_ok_and(|m| m.contains_key(&stream_id))
                    {
                        continue;
                    }
                    let inserted = connecting_cams
                        .lock()
                        .is_ok_and(|mut g| g.insert(stream_id.clone()));
                    if !inserted {
                        continue;
                    }
                    let conn_guard = ConnectingCamGuard {
                        set: Arc::clone(&connecting_cams),
                        stream_id: stream_id.clone(),
                    };
                    let ws_sfu_c = ws_sfu_view.clone();
                    let tok_c = tok_view.clone();
                    let cookie_c = cookie_view.clone();
                    let video_sfu_slot_c = shared_video_sfu_view.clone();
                    let inbound_c = inbound_tx_cam.clone();
                    let cams_c = Arc::clone(&remote_cams_bg);
                    let stop_c = Arc::clone(&stopping_cams);
                    let closed_c = Arc::clone(&sfu_closed_view);
                    let wanted_c = Arc::clone(&shared_wanted_ids);
                    let stun_c = Arc::clone(&stun_servers_shared);
                    let turn_c = Arc::clone(&turn_servers_shared);
                    viewer_tasks.spawn(async move {
                        let conn_guard = conn_guard;
                        // Race-free wait on any in-flight `stop_media` for the exact same `stream_id`.
                        let stop_rx = stop_c.lock().ok().and_then(|g| g.get(&stream_id).cloned());
                        if let Some(mut rx) = stop_rx {
                            let _ = rx.wait_for(|&done| done).await;
                        }
                        if closed_c.load(Ordering::Acquire)
                            || !wanted_c.lock().is_ok_and(|w| w.contains(&stream_id))
                        {
                            drop(conn_guard);
                            return !closed_c.load(Ordering::Acquire)
                                && wanted_c.lock().is_ok_and(|w| w.contains(&stream_id));
                        }
                        let res: Option<(Arc<BbbSfuClient>, WebRtcHandle)> = async {
                            let sfu = get_or_connect_video_sfu(
                                &video_sfu_slot_c,
                                &closed_c,
                                &ws_sfu_c,
                                &tok_c,
                                cookie_c.as_deref(),
                            )
                            .await?;
                            let offer_sdp = match sfu.start_video_viewer(&stream_id).await {
                                Ok(sdp) => sdp,
                                Err(e) => {
                                    warn!(%stream_id, error = %e, "BBB 3.0 SFU camera viewer start failed");
                                    return None;
                                }
                            };
                            let clean_offer = sanitize_sfu_sdp(&offer_sdp, "0");
                            let (peer, ans_sdp) =
                                match WebRtcPeer::accept_offer_with_ice_e2ee_and_fallback(
                                    &clean_offer,
                                    bind_addr,
                                    false,
                                    None,
                                    None,
                                    &stun_c,
                                    &turn_c,
                                    None,
                                    true,
                                )
                            .await
                            {
                                Ok(pair) => pair,
                                Err(e) => {
                                    warn!(%stream_id, error = %e, "BBB 3.0 SFU camera viewer accept_offer failed");
                                    let _ = sfu
                                        .stop_media(
                                            SfuMediaType::Video,
                                            SfuRole::Viewer,
                                            Some(&stream_id),
                                        )
                                        .await;
                                    return None;
                                }
                            };
                            if let Err(e) = sfu
                                .send_video_subscriber_answer(&stream_id, &ans_sdp)
                                .await
                            {
                                warn!(%stream_id, error = %e, "BBB 3.0 SFU camera viewer answer send failed");
                                let _ = sfu
                                    .stop_media(
                                        SfuMediaType::Video,
                                        SfuRole::Viewer,
                                        Some(&stream_id),
                                    )
                                    .await;
                                return None;
                            }
                            Some((sfu, peer.start()))
                        }
                        .await;
                        if let Some((sfu, mut handle)) = res {
                            // Commit into `cams_c` BEFORE spawning the sample forwarder so a
                            // camera paused or departed mid-negotiation can never emit stale
                            // frames after `video_ended`.
                            let cam_rx =
                                std::mem::replace(&mut handle.inbound_rx, mpsc::channel(1).1);
                            let rejected = if let Ok(mut m) = cams_c.lock() {
                                let still_wanted =
                                    wanted_c.lock().is_ok_and(|w| w.contains(&stream_id));
                                if closed_c.load(Ordering::Acquire) || !still_wanted {
                                    Some((sfu, handle))
                                } else {
                                    let sid_tag = stream_id.clone();
                                    let label_tag = if user_name.trim().is_empty() {
                                        "Participant".to_string()
                                    } else {
                                        user_name
                                    };
                                    let mut cam_rx = cam_rx;
                                    let fwd_task = tokio::spawn(async move {
                                        while let Some(mut sample) = cam_rx.recv().await {
                                            sample.mid = sid_tag.clone();
                                            sample.label = Some(label_tag.clone());
                                            let _ = inbound_c.send(sample);
                                        }
                                    });
                                    info!(%stream_id, "Subscribed to remote BBB 3.0 SFU webcam");
                                    if let Some((_, old_peer, old_fwd)) =
                                        m.insert(stream_id.clone(), (sfu, handle, fwd_task))
                                    {
                                        old_fwd.abort();
                                        old_peer.stop();
                                    }
                                    None
                                }
                            } else {
                                Some((sfu, handle))
                            };
                            if let Some((sfu, handle)) = rejected {
                                // Register a teardown gate and release `conn_guard` BEFORE awaiting
                                // `stop_graceful` / `stop_media` so a rapid Gallery flip back to
                                // this page is never silently dropped while we tear down.
                                let (done_tx, done_rx) = tokio::sync::watch::channel(false);
                                if let Ok(mut map) = stop_c.lock() {
                                    map.insert(stream_id.clone(), done_rx);
                                }
                                let stop_guard = StoppingCamGuard {
                                    map: Arc::clone(&stop_c),
                                    stream_id: stream_id.clone(),
                                    done_tx,
                                };
                                drop(conn_guard);
                                handle.stop_graceful().await;
                                let _ = sfu
                                    .stop_media(
                                        SfuMediaType::Video,
                                        SfuRole::Viewer,
                                        Some(&stream_id),
                                    )
                                    .await;
                                drop(stop_guard);
                                return !closed_c.load(Ordering::Acquire)
                                    && wanted_c.lock().is_ok_and(|w| w.contains(&stream_id));
                            }
                        }
                        false
                    });
                }
            }
        }
    })
}
