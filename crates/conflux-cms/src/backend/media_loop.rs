use super::*;

#[allow(clippy::too_many_arguments)]
async fn rebuild_cms_media(
    reason: &str,
    client: &Arc<CmsClient>,
    peer_slot: &Arc<Mutex<Option<CmsActivePeer>>>,
    sink: &tokio::sync::watch::Sender<Option<mpsc::Sender<WebRtcOutboundSample>>>,
    codec_tx: &tokio::sync::watch::Sender<conflux_rtc::VideoCodec>,
    inbound_tx: &broadcast::Sender<WebRtcInboundSample>,
    kf: &Arc<AtomicBool>,
    skf: &Arc<AtomicBool>,
    quality: &Arc<AdaptiveVideoQuality>,
    events_tx: &broadcast::Sender<ConferenceEvent>,
    sharing_active: bool,
    audio_muted: bool,
    video_muted: bool,
) -> bool {
    warn!(
        reason,
        sharing_active, "Rebuilding CMS WebRTC media session in-place"
    );
    let _ = events_tx.send(ConferenceEvent::Error(
        "Connection dropped — reconnecting CMS media…".into(),
    ));
    let _ = sink.send(None);
    let (prev_audio_mid, prev_video_mid, prev_screen_mid) = {
        let mut guard = peer_slot.lock().await;
        let old = guard.take();
        let am = old.as_ref().and_then(|p| p.audio_mid.clone());
        let vm = old.as_ref().and_then(|p| p.video_mid.clone());
        let sm = old.as_ref().and_then(|p| p.screen_mid.clone());
        if let Some(old_peer) = old {
            old_peer.stop();
        }
        (am, vm, sm)
    };
    if let Some(am) = prev_audio_mid {
        let _ = inbound_tx.send(WebRtcInboundSample::audio_ended(am));
    }
    if let Some(vm) = prev_video_mid {
        let _ = inbound_tx.send(WebRtcInboundSample::video_ended(vm));
    }
    if let Some(sm) = prev_screen_mid {
        let _ = inbound_tx.send(WebRtcInboundSample::video_ended(sm));
    }

    match establish_cms_webrtc_peer(
        client,
        kf,
        skf,
        quality,
        inbound_tx,
        sharing_active,
        audio_muted,
        video_muted,
    )
    .await
    {
        Ok(fresh) => {
            let _ = codec_tx.send_replace(fresh.handle.negotiated_video_codec());
            let _ = sink.send_replace(Some(fresh.handle.outbound_tx.clone()));
            fresh.handle.request_remote_keyframes().await;
            *peer_slot.lock().await = Some(fresh);
            kf.store(true, Ordering::Relaxed);
            skf.store(true, Ordering::Relaxed);
            let _ = events_tx.send(ConferenceEvent::StateChanged(ConferenceState::Connected));
            info!(
                reason,
                sharing_active, "CMS WebRTC media session recovered in-place"
            );
            true
        }
        Err(e) => {
            warn!(reason, error = %e, "CMS WebRTC media rebuild attempt failed");
            false
        }
    }
}

pub(super) struct CmsMediaControlLoopParams {
    pub(super) client: Arc<CmsClient>,
    pub(super) peer: Arc<Mutex<Option<CmsActivePeer>>>,
    pub(super) outbound_pump: conflux_core::resilience::ResilientOutboundPump,
    pub(super) codec_tx: tokio::sync::watch::Sender<conflux_rtc::VideoCodec>,
    pub(super) inbound_tx: broadcast::Sender<WebRtcInboundSample>,
    pub(super) speakers_tx: broadcast::Sender<Vec<(String, f32)>>,
    pub(super) keyframe_requested: Arc<AtomicBool>,
    pub(super) screen_keyframe_requested: Arc<AtomicBool>,
    pub(super) quality: Arc<AdaptiveVideoQuality>,
    pub(super) events_tx: broadcast::Sender<ConferenceEvent>,
    pub(super) media_active: Arc<AtomicBool>,
    pub(super) cmd_rx: mpsc::Receiver<WebRtcMediaCommand>,
    pub(super) cms_media_rx: broadcast::Receiver<CmsEvent>,
}

/// Runs the CMS WebRTC control, screen-share renegotiation, stream selection, speaker activity,
/// and ICE/signaling health-watchdog loop.
pub(super) fn spawn_cms_media_control_loop(
    params: CmsMediaControlLoopParams,
) -> tokio::task::JoinHandle<()> {
    let CmsMediaControlLoopParams {
        client: client_for_ctrl,
        peer: peer_for_ctrl,
        outbound_pump: pump_for_ctrl,
        codec_tx: codec_tx_for_ctrl,
        inbound_tx: inbound_tx_for_ctrl,
        speakers_tx,
        keyframe_requested: kf_for_ctrl,
        screen_keyframe_requested: skf_for_ctrl,
        quality: quality_for_ctrl,
        events_tx: events_tx_for_ctrl,
        media_active: media_active_ctrl,
        mut cmd_rx,
        mut cms_media_rx,
    } = params;

    tokio::spawn(async move {
        let sink_for_ctrl = pump_for_ctrl.sink_handle();
        let mut audio_muted = false;
        let mut video_muted = true;
        let mut sharing_active = false;
        let mut remote_extended_active = false;
        let mut last_advertised_streams = None;
        let mut viewport_width: u32 = 1280;
        let mut viewport_height: u32 = 720;
        let mut speaking_participants: HashMap<String, String> = HashMap::new();
        let mut reconnect_backoff = conflux_core::resilience::ReconnectBackoff::new(1, 6);
        let mut watchdog = tokio::time::interval(Duration::from_millis(1500));
        watchdog.set_missed_tick_behavior(tokio::time::MissedTickBehavior::Delay);
        watchdog.tick().await;

        loop {
            tokio::select! {
                maybe_cmd = cmd_rx.recv() => {
                    let Some(cmd) = maybe_cmd else {
                        break;
                    };
                    match cmd {
                        WebRtcMediaCommand::SetMicMuted(muted) => {
                            audio_muted = muted;
                            let _ = client_for_ctrl
                                .set_media_status(audio_muted, video_muted, true)
                                .await;
                        }
                        WebRtcMediaCommand::SetCameraActive { active, .. } => {
                            video_muted = !active;
                            let _ = client_for_ctrl
                                .set_media_status(audio_muted, video_muted, true)
                                .await;
                        }
                        WebRtcMediaCommand::SetScreenShareActive { active, .. } => {
                            if active == sharing_active {
                                continue;
                            }
                            let new_dir = if active {
                                WebRtcDirection::SendOnly
                            } else {
                                WebRtcDirection::RecvOnly
                            };
                            let reoffer_info = {
                                let mut guard = peer_for_ctrl.lock().await;
                                match guard.as_mut() {
                                    Some(p) => match p.screen_mid.clone() {
                                        Some(sm) => match p.handle.set_media_direction(&sm, new_dir).await {
                                            Ok(raw_sdp) => {
                                                p.offer_version = p.offer_version.saturating_add(1);
                                                Some(Ok((
                                                    sm,
                                                    raw_sdp,
                                                    p.offer_version,
                                                    p.shared_cname.clone(),
                                                    p.audio_mid.clone(),
                                                    p.video_mid.clone(),
                                                )))
                                            }
                                            Err(e) => Some(Err(e)),
                                        },
                                        None => None,
                                    },
                                    None => {
                                        sharing_active = active;
                                        remote_extended_active = false;
                                        None
                                    }
                                }
                            };
                            let Some(res) = reoffer_info else {
                                continue;
                            };
                            match res {
                                Ok((sm, raw_reoffer_sdp, ver, cname, am, vm)) => {
                                    let reoffer_sdp = prepare_cms_sdp_offer_with_options(
                                        &raw_reoffer_sdp,
                                        ver,
                                        &cname,
                                        true,
                                    );
                                    let mut streams = Vec::new();
                                    if active {
                                        streams.push(CmsOfferStream {
                                            purpose: CmsStreamPurpose::Extended,
                                            audio_stream_identifier: None,
                                            video_stream_identifier: Some(sm.clone()),
                                        });
                                    }
                                    streams.push(CmsOfferStream {
                                        purpose: CmsStreamPurpose::Main,
                                        audio_stream_identifier: am,
                                        video_stream_identifier: vm,
                                    });
                                    let mut ans_rx = client_for_ctrl.subscribe();
                                    info!(
                                        active,
                                        screen_mid = %sm,
                                        "Renegotiating CMS Extended presentation stream"
                                    );
                                    if let Err(e) = client_for_ctrl
                                        .send_offer(&reoffer_sdp, &[], &streams)
                                        .await
                                    {
                                        warn!(error = %e, "CMS screen share re-offer send failed; rebuilding peer");
                                        remote_extended_active = false;
                                        if active {
                                            let _ = inbound_tx_for_ctrl
                                                .send(WebRtcInboundSample::video_ended(sm.clone()));
                                        }
                                        let ok = rebuild_cms_media(
                                            "CMS screen share re-offer send failed",
                                            &client_for_ctrl,
                                            &peer_for_ctrl,
                                            &sink_for_ctrl,
                                            &codec_tx_for_ctrl,
                                            &inbound_tx_for_ctrl,
                                            &kf_for_ctrl,
                                            &skf_for_ctrl,
                                            &quality_for_ctrl,
                                            &events_tx_for_ctrl,
                                            active,
                                            audio_muted,
                                            video_muted,
                                        )
                                        .await;
                                        if ok {
                                            sharing_active = active;
                                        } else if active {
                                            sharing_active = false;
                                            let _ = events_tx_for_ctrl.send(
                                                ConferenceEvent::ScreenShareFailed {
                                                    reason: format!("CMS screen share failed: {e}"),
                                                },
                                            );
                                            let _ = rebuild_cms_media(
                                                "CMS fallback main-only after screen share failure",
                                                &client_for_ctrl,
                                                &peer_for_ctrl,
                                                &sink_for_ctrl,
                                                &codec_tx_for_ctrl,
                                                &inbound_tx_for_ctrl,
                                                &kf_for_ctrl,
                                                &skf_for_ctrl,
                                                &quality_for_ctrl,
                                                &events_tx_for_ctrl,
                                                false,
                                                audio_muted,
                                                video_muted,
                                            )
                                            .await;
                                        } else {
                                            sharing_active = false;
                                        }
                                        continue;
                                    }
                                    let ans = tokio::time::timeout(Duration::from_secs(8), async {
                                        loop {
                                            match ans_rx.recv().await {
                                                Ok(CmsEvent::RemoteSdpAnswer { sdp }) => {
                                                    return Some(sdp);
                                                }
                                                Ok(_) => {}
                                                Err(broadcast::error::RecvError::Lagged(_)) => {}
                                                Err(broadcast::error::RecvError::Closed) => {
                                                    return None;
                                                }
                                            }
                                        }
                                    })
                                    .await
                                    .ok()
                                    .flatten();
                                    let mut renegotiation_failed = false;
                                    if let Some(raw_ans) = ans {
                                        let norm = normalize_cms_sdp_answer(&raw_ans);
                                        let guard = peer_for_ctrl.lock().await;
                                        if let Some(p) = guard.as_ref() {
                                            if let Err(e) = p.handle.apply_reoffer_answer(&norm).await {
                                                warn!(error = %e, "CMS screen share apply_reoffer_answer failed; rebuilding peer");
                                                renegotiation_failed = true;
                                            } else {
                                                sharing_active = active;
                                                if active {
                                                    remote_extended_active = false;
                                                    let _ = inbound_tx_for_ctrl.send(
                                                        WebRtcInboundSample::video_ended(
                                                            sm.clone(),
                                                        ),
                                                    );
                                                }
                                                skf_for_ctrl.store(true, Ordering::Relaxed);
                                                info!(
                                                    active,
                                                    "CMS Extended presentation renegotiation complete"
                                                );
                                            }
                                        }
                                    } else {
                                        warn!(
                                            active,
                                            "Timed out waiting for CMS screen share SDP answer; rebuilding peer"
                                        );
                                        renegotiation_failed = true;
                                    }
                                    if renegotiation_failed {
                                        remote_extended_active = false;
                                        if active {
                                            let _ = inbound_tx_for_ctrl
                                                .send(WebRtcInboundSample::video_ended(sm.clone()));
                                        }
                                        let ok = rebuild_cms_media(
                                            "CMS screen share renegotiation failed",
                                            &client_for_ctrl,
                                            &peer_for_ctrl,
                                            &sink_for_ctrl,
                                            &codec_tx_for_ctrl,
                                            &inbound_tx_for_ctrl,
                                            &kf_for_ctrl,
                                            &skf_for_ctrl,
                                            &quality_for_ctrl,
                                            &events_tx_for_ctrl,
                                            active,
                                            audio_muted,
                                            video_muted,
                                        )
                                        .await;
                                        if ok {
                                            sharing_active = active;
                                        } else if active {
                                            sharing_active = false;
                                            let _ = events_tx_for_ctrl.send(
                                                ConferenceEvent::ScreenShareFailed {
                                                    reason: "CMS screen share renegotiation failed"
                                                        .into(),
                                                },
                                            );
                                            let _ = rebuild_cms_media(
                                                "CMS fallback main-only after screen share failure",
                                                &client_for_ctrl,
                                                &peer_for_ctrl,
                                                &sink_for_ctrl,
                                                &codec_tx_for_ctrl,
                                                &inbound_tx_for_ctrl,
                                                &kf_for_ctrl,
                                                &skf_for_ctrl,
                                                &quality_for_ctrl,
                                                &events_tx_for_ctrl,
                                                false,
                                                audio_muted,
                                                video_muted,
                                            )
                                            .await;
                                        } else {
                                            sharing_active = false;
                                        }
                                    }
                                }
                                Err(e) => {
                                    warn!(error = %e, active, "CMS set_media_direction failed; rebuilding peer");
                                    let ok = rebuild_cms_media(
                                        "CMS screen share direction reset",
                                        &client_for_ctrl,
                                        &peer_for_ctrl,
                                        &sink_for_ctrl,
                                        &codec_tx_for_ctrl,
                                        &inbound_tx_for_ctrl,
                                        &kf_for_ctrl,
                                        &skf_for_ctrl,
                                        &quality_for_ctrl,
                                        &events_tx_for_ctrl,
                                        active,
                                        audio_muted,
                                        video_muted,
                                    )
                                    .await;
                                    if ok {
                                        sharing_active = active;
                                    } else if active {
                                        sharing_active = false;
                                        let _ = events_tx_for_ctrl.send(
                                            ConferenceEvent::ScreenShareFailed {
                                                reason: format!(
                                                    "CMS screen share direction update failed: {e}"
                                                ),
                                            },
                                        );
                                        let _ = rebuild_cms_media(
                                            "CMS fallback main-only after direction failure",
                                            &client_for_ctrl,
                                            &peer_for_ctrl,
                                            &sink_for_ctrl,
                                            &codec_tx_for_ctrl,
                                            &inbound_tx_for_ctrl,
                                            &kf_for_ctrl,
                                            &skf_for_ctrl,
                                            &quality_for_ctrl,
                                            &events_tx_for_ctrl,
                                            false,
                                            audio_muted,
                                            video_muted,
                                        )
                                        .await;
                                    } else {
                                        sharing_active = false;
                                    }
                                }
                            }
                        }
                        WebRtcMediaCommand::SetRemoteVideoViewport {
                            width,
                            height,
                            visible,
                            ..
                        } => {
                            if visible
                                && width > 0
                                && height > 0
                                && (width, height) != (viewport_width, viewport_height)
                            {
                                viewport_width = width;
                                viewport_height = height;
                                if last_advertised_streams.is_some() {
                                    send_stream_size_hint(
                                        &client_for_ctrl,
                                        viewport_width,
                                        viewport_height,
                                    )
                                    .await;
                                }
                            }
                        }
                        WebRtcMediaCommand::Close => {
                            media_active_ctrl.store(false, Ordering::Relaxed);
                            break;
                        }
                    }
                }
                ev_res = cms_media_rx.recv() => {
                    match ev_res {
                        Ok(CmsEvent::StreamsAdvertised { streams }) => {
                            let has_extended = streams.iter().any(|s| {
                                s.purpose == CmsStreamPurpose::Extended
                                    && s.video_stream_identifier
                                        .as_deref()
                                        .is_some_and(|id| !id.trim().is_empty())
                            });
                            if remote_extended_active && !has_extended {
                                let sm_opt = peer_for_ctrl
                                    .lock()
                                    .await
                                    .as_ref()
                                    .and_then(|p| p.screen_mid.clone());
                                if let Some(sm) = sm_opt {
                                    let _ = inbound_tx_for_ctrl
                                        .send(WebRtcInboundSample::video_ended(sm));
                                }
                            }
                            remote_extended_active = has_extended && !sharing_active;
                            last_advertised_streams = Some(streams.clone());
                            let selection =
                                build_default_stream_selection(&streams, true, true, true);
                            if !selection.is_empty()
                                && client_for_ctrl
                                    .send_stream_selection(&selection)
                                    .await
                                    .is_ok()
                            {
                                send_stream_size_hint(
                                    &client_for_ctrl,
                                    viewport_width,
                                    viewport_height,
                                )
                                .await;
                            }
                        }
                        Ok(CmsEvent::ParticipantUpsert(p)) => {
                            if p.speaking && !p.display_name.is_empty() {
                                speaking_participants.insert(p.guid, p.display_name);
                            } else {
                                speaking_participants.remove(&p.guid);
                            }
                            let active: Vec<(String, f32)> = speaking_participants
                                .keys()
                                .map(|guid| (guid.clone(), 0.85_f32))
                                .collect();
                            let _ = speakers_tx.send(active);
                        }
                        Ok(CmsEvent::ParticipantRemoved { guid }) => {
                            if speaking_participants.remove(&guid).is_some() {
                                let active: Vec<(String, f32)> = speaking_participants
                                    .keys()
                                    .map(|guid| (guid.clone(), 0.85_f32))
                                    .collect();
                                let _ = speakers_tx.send(active);
                            }
                        }
                        Ok(CmsEvent::Reconnected { call_moved, rejoined }) => {
                            last_advertised_streams = None;
                            if call_moved || rejoined {
                                speaking_participants.clear();
                                let _ = speakers_tx.send(Vec::new());
                            }
                            let media_unhealthy = {
                                let guard = peer_for_ctrl.lock().await;
                                match guard.as_ref() {
                                    None => true,
                                    Some(p) => {
                                        p.handle.is_ice_disconnected()
                                            || (p.handle.is_connected()
                                                && p.handle.idle_rx_ms() >= 4_000)
                                    }
                                }
                            };
                            if call_moved || rejoined || media_unhealthy {
                                let reason = if rejoined {
                                    "signaling rejoined with fresh JWT"
                                } else if call_moved {
                                    "CMS call moved to new bridge"
                                } else {
                                    "signaling reconnected while media was disrupted"
                                };
                                remote_extended_active = false;
                                if rebuild_cms_media(
                                    reason,
                                    &client_for_ctrl,
                                    &peer_for_ctrl,
                                    &sink_for_ctrl,
                                    &codec_tx_for_ctrl,
                                    &inbound_tx_for_ctrl,
                                    &kf_for_ctrl,
                                    &skf_for_ctrl,
                                    &quality_for_ctrl,
                                    &events_tx_for_ctrl,
                                    sharing_active,
                                    audio_muted,
                                    video_muted,
                                )
                                .await
                                {
                                    reconnect_backoff.record_success();
                                } else {
                                    reconnect_backoff.record_failure();
                                }
                            } else {
                                let _ = client_for_ctrl
                                    .set_media_status(audio_muted, video_muted, true)
                                    .await;
                                if let Some(p) = peer_for_ctrl.lock().await.as_ref() {
                                    p.handle.request_remote_keyframes().await;
                                }
                                kf_for_ctrl.store(true, Ordering::Relaxed);
                                let _ = events_tx_for_ctrl.send(ConferenceEvent::StateChanged(
                                    ConferenceState::Connected,
                                ));
                            }
                        }
                        Ok(CmsEvent::ServerStreamSelection {
                            extended_video_active,
                        }) => {
                            if extended_video_active && !sharing_active {
                                remote_extended_active = true;
                            } else if !extended_video_active && !sharing_active {
                                remote_extended_active = false;
                                if let Some(sm) = peer_for_ctrl
                                    .lock()
                                    .await
                                    .as_ref()
                                    .and_then(|p| p.screen_mid.clone())
                                {
                                    let _ = inbound_tx_for_ctrl
                                        .send(WebRtcInboundSample::video_ended(sm));
                                }
                            } else if !extended_video_active && sharing_active {
                                info!(
                                    "CMS server preempted Extended stream; resetting local sharing_active and returning screen_mid to RecvOnly"
                                );
                                sharing_active = false;
                                let stop_reoffer = {
                                    let mut guard = peer_for_ctrl.lock().await;
                                    match guard.as_mut() {
                                        Some(p) => match p.screen_mid.clone() {
                                            Some(sm) => p
                                                .handle
                                                .set_media_direction(&sm, WebRtcDirection::RecvOnly)
                                                .await
                                                .ok()
                                                .map(|raw_sdp| {
                                                    p.offer_version = p.offer_version.saturating_add(1);
                                                    (
                                                        raw_sdp,
                                                        p.offer_version,
                                                        p.shared_cname.clone(),
                                                        p.audio_mid.clone(),
                                                        p.video_mid.clone(),
                                                    )
                                                }),
                                            None => None,
                                        },
                                        None => None,
                                    }
                                };
                                let mut preemption_reoffer_ok = false;
                                if let Some((raw_reoffer_sdp, ver, cname, am, vm)) = stop_reoffer {
                                    let reoffer_sdp = prepare_cms_sdp_offer_with_options(
                                        &raw_reoffer_sdp,
                                        ver,
                                        &cname,
                                        true,
                                    );
                                    let streams = vec![CmsOfferStream {
                                        purpose: CmsStreamPurpose::Main,
                                        audio_stream_identifier: am,
                                        video_stream_identifier: vm,
                                    }];
                                    let mut ans_rx = client_for_ctrl.subscribe();
                                    if client_for_ctrl
                                        .send_offer(&reoffer_sdp, &[], &streams)
                                        .await
                                        .is_ok()
                                        && let Some(raw_ans) = tokio::time::timeout(
                                            Duration::from_secs(5),
                                            async {
                                                loop {
                                                    match ans_rx.recv().await {
                                                        Ok(CmsEvent::RemoteSdpAnswer { sdp }) => {
                                                            return Some(sdp);
                                                        }
                                                        Ok(_) => {}
                                                        Err(broadcast::error::RecvError::Lagged(
                                                            _,
                                                        )) => {}
                                                        Err(broadcast::error::RecvError::Closed) => {
                                                            return None;
                                                        }
                                                    }
                                                }
                                            },
                                        )
                                        .await
                                        .ok()
                                        .flatten()
                                    {
                                        let norm = normalize_cms_sdp_answer(&raw_ans);
                                        if let Some(p) = peer_for_ctrl.lock().await.as_ref()
                                            && p.handle.apply_reoffer_answer(&norm).await.is_ok()
                                        {
                                            preemption_reoffer_ok = true;
                                        }
                                    }
                                }
                                if !preemption_reoffer_ok {
                                    warn!("CMS preemption RecvOnly re-offer failed; rebuilding peer to keep str0m state synchronized");
                                    let _ = rebuild_cms_media(
                                        "CMS preemption re-offer failed",
                                        &client_for_ctrl,
                                        &peer_for_ctrl,
                                        &sink_for_ctrl,
                                        &codec_tx_for_ctrl,
                                        &inbound_tx_for_ctrl,
                                        &kf_for_ctrl,
                                        &skf_for_ctrl,
                                        &quality_for_ctrl,
                                        &events_tx_for_ctrl,
                                        sharing_active,
                                        audio_muted,
                                        video_muted,
                                    )
                                    .await;
                                }
                            }
                        }
                        Ok(CmsEvent::SessionEnded { .. }) => {
                            break;
                        }
                        Ok(_) => {}
                        Err(broadcast::error::RecvError::Lagged(skipped)) => {
                            warn!(skipped, "CMS media event receiver lagged; checking peer health");
                            let healthy = peer_for_ctrl.lock().await.as_ref().is_some_and(|p| {
                                p.handle.is_connected() && !p.handle.is_ice_disconnected()
                            });
                            if healthy {
                                let _ = events_tx_for_ctrl.send(ConferenceEvent::StateChanged(
                                    ConferenceState::Connected,
                                ));
                            } else if rebuild_cms_media(
                                "CMS media receiver lagged while peer unhealthy",
                                &client_for_ctrl,
                                &peer_for_ctrl,
                                &sink_for_ctrl,
                                &codec_tx_for_ctrl,
                                &inbound_tx_for_ctrl,
                                &kf_for_ctrl,
                                &skf_for_ctrl,
                                &quality_for_ctrl,
                                &events_tx_for_ctrl,
                                sharing_active,
                                audio_muted,
                                video_muted,
                            )
                            .await
                            {
                                reconnect_backoff.record_success();
                            }
                        }
                        Err(broadcast::error::RecvError::Closed) => break,
                    }
                }
                _ = watchdog.tick() => {
                    if !reconnect_backoff.is_ready() {
                        continue;
                    }
                    let rebuild_reason: Option<&'static str> = {
                        let mut guard = peer_for_ctrl.lock().await;
                        match guard.as_mut() {
                            None => Some("previous CMS media reconnect pending"),
                            Some(p) => match conflux_core::resilience::evaluate_webrtc_health(
                                &p.handle,
                                &mut p.ice_disconnected_since,
                                Duration::from_secs(4),
                                Duration::from_secs(10),
                            ) {
                                conflux_core::resilience::MediaHealthDecision::NeedRebuild {
                                    reason,
                                } => Some(reason),
                                conflux_core::resilience::MediaHealthDecision::Healthy => None,
                            },
                        }
                    };
                    if let Some(reason) = rebuild_reason {
                        if rebuild_cms_media(
                            reason,
                            &client_for_ctrl,
                            &peer_for_ctrl,
                            &sink_for_ctrl,
                            &codec_tx_for_ctrl,
                            &inbound_tx_for_ctrl,
                            &kf_for_ctrl,
                            &skf_for_ctrl,
                            &quality_for_ctrl,
                            &events_tx_for_ctrl,
                            sharing_active,
                            audio_muted,
                            video_muted,
                        )
                        .await
                        {
                            reconnect_backoff.record_success();
                        } else {
                            reconnect_backoff.record_failure();
                        }
                    }
                }
            }
        }
        media_active_ctrl.store(false, std::sync::atomic::Ordering::Relaxed);
        pump_for_ctrl.swap_sink(None);
        if let Some(p) = peer_for_ctrl.lock().await.take() {
            p.stop();
        }
    })
}
