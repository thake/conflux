use super::*;

#[async_trait]
impl MeetingBackend for CmsBackend {
    fn protocol_id(&self) -> &'static str {
        "cms"
    }

    fn display_name(&self) -> &'static str {
        "Cisco Meeting Server"
    }

    fn capabilities(&self) -> Capabilities {
        cms_capabilities(self.is_moderator.load(Ordering::Relaxed))
    }

    fn moderation(&self) -> Option<Arc<dyn ModeratorController>> {
        if self.is_moderator.load(Ordering::Relaxed) {
            Some(Arc::new(CmsModeratorAdapter {
                client: Arc::clone(&self.client),
                participants: Arc::clone(&self.participants),
            }))
        } else {
            None
        }
    }

    fn subscribe(&self) -> broadcast::Receiver<ConferenceEvent> {
        self.events_tx.subscribe()
    }

    async fn probe(&self, url: &str) -> CoreResult<BackendProbeReport> {
        let parsed = CmsMeetingUrl::parse(url).map_err(map_cms_error)?;
        let host = parsed
            .origin
            .strip_prefix("https://")
            .or_else(|| parsed.origin.strip_prefix("http://"))
            .unwrap_or(&parsed.origin)
            .to_string();

        let probe_info = CmsClient::probe(url).await.ok();
        let ver_str = probe_info
            .as_ref()
            .and_then(|p| p.server_version.as_deref())
            .map(|v| format!(" v{v}"))
            .unwrap_or_default();
        let auth_mode = if parsed.secret.is_some() {
            "invite-secret"
        } else if parsed.passcode.is_some() {
            "passcode"
        } else {
            "open"
        };
        let summary = format!(
            "Cisco Meeting Server{ver_str} ({host}) | meeting={} | auth={auth_mode}",
            parsed.meeting_label()
        );
        Ok(BackendProbeReport {
            protocol_id: "cms".into(),
            protocol_name: "Cisco Meeting Server".into(),
            normalized_url: parsed.redacted_summary(),
            server_host: host,
            summary,
            capabilities: cms_capabilities(false),
        })
    }

    async fn join(&mut self, url: &str, display_name: &str) -> CoreResult<()> {
        let _ = self
            .events_tx
            .send(ConferenceEvent::StateChanged(ConferenceState::Connecting));

        let (client, mut cms_rx) = CmsClient::join(url, display_name)
            .await
            .map_err(map_cms_error)?;
        let client = Arc::new(client);
        let mut self_guid = client.self_participant_guid().await;
        let client_ev = Arc::clone(&client);
        let meeting_label = client.url().meeting_label().to_string();

        *self.client.lock().await = Some(Arc::clone(&client));
        self.participants.lock().await.clear();

        if let Some(old) = self.event_task.take() {
            old.abort();
        }
        let tx = self.events_tx.clone();
        let roster_bg = Arc::clone(&self.participants);
        let is_mod_bg = Arc::clone(&self.is_moderator);
        let media_active_bg = Arc::clone(&self.media_active);
        media_active_bg.store(false, Ordering::Relaxed);
        is_mod_bg.store(false, Ordering::Relaxed);
        self.event_task = Some(tokio::spawn(async move {
            let mut awaiting_reconnect_connected = false;
            loop {
                let ev = match cms_rx.recv().await {
                    Ok(ev) => ev,
                    Err(broadcast::error::RecvError::Lagged(skipped)) => {
                        warn!(skipped, "CMS backend event receiver lagged");
                        continue;
                    }
                    Err(broadcast::error::RecvError::Closed) => break,
                };
                match ev {
                    CmsEvent::StateChanged(st) => match st {
                        CmsSessionState::Connecting => {
                            let _ =
                                tx.send(ConferenceEvent::StateChanged(ConferenceState::Connecting));
                        }
                        CmsSessionState::InLobby => {
                            awaiting_reconnect_connected = false;
                            let _ =
                                tx.send(ConferenceEvent::StateChanged(ConferenceState::InLobby));
                        }
                        CmsSessionState::Connected => {
                            // Suppress ONLY post-reconnect `Connected` while WebRTC media is active
                            // so `ctrl_and_recovery_task` emits `Connected` after media recovery
                            // succeeds; initial connect and lobby admission always pass through.
                            let suppress_reconnect = awaiting_reconnect_connected
                                && media_active_bg.load(Ordering::Relaxed);
                            awaiting_reconnect_connected = false;
                            if !suppress_reconnect {
                                let _ = tx.send(ConferenceEvent::StateChanged(
                                    ConferenceState::Connected,
                                ));
                            }
                        }
                        CmsSessionState::Reconnecting => {
                            awaiting_reconnect_connected = true;
                            let _ = tx.send(ConferenceEvent::Error(
                                "Reconnecting Cisco Meeting Server…".into(),
                            ));
                        }
                        CmsSessionState::Disconnected { reason } => {
                            if let Some(r) = reason.filter(|s| !s.trim().is_empty()) {
                                let _ = tx.send(ConferenceEvent::StateChanged(
                                    ConferenceState::Failed(r),
                                ));
                            } else {
                                let _ =
                                    tx.send(ConferenceEvent::StateChanged(ConferenceState::Left));
                            }
                            break;
                        }
                    },
                    CmsEvent::ParticipantUpsert(p) => {
                        if !self_guid.is_empty() && p.guid == self_guid {
                            let is_mod = p.has_host_privileges();
                            let prev_mod = is_mod_bg.swap(is_mod, Ordering::Relaxed);
                            if is_mod != prev_mod {
                                let _ = tx.send(ConferenceEvent::CapabilitiesChanged(
                                    cms_capabilities(is_mod),
                                ));
                            }
                        }
                        let mapped = map_cms_participant(&p);
                        let prev = roster_bg
                            .lock()
                            .await
                            .insert(p.guid.clone(), mapped.clone());
                        let was_sharing = prev.as_ref().is_some_and(|old| old.screen_sharing);
                        if prev.is_none() {
                            let _ = tx.send(ConferenceEvent::ParticipantJoined(mapped.clone()));
                        } else {
                            let _ = tx.send(ConferenceEvent::ParticipantUpdated(mapped.clone()));
                        }
                        if mapped.screen_sharing && !was_sharing {
                            let _ = tx.send(ConferenceEvent::ScreenShareStarted {
                                presenter_id: mapped.id,
                                presenter_name: mapped.display_name,
                            });
                        } else if !mapped.screen_sharing && was_sharing {
                            let _ = tx.send(ConferenceEvent::ScreenShareStopped {
                                presenter_id: mapped.id,
                            });
                        }
                    }
                    CmsEvent::ParticipantRemoved { guid } => {
                        roster_bg.lock().await.remove(&guid);
                        let _ = tx.send(ConferenceEvent::ParticipantLeft { id: guid });
                    }
                    CmsEvent::ChatMessage(msg) => {
                        let is_self = !self_guid.is_empty() && msg.participant_guid == self_guid;
                        let _ = tx.send(ConferenceEvent::ChatReceived(ConferenceChatMessage {
                            id: msg.message_guid,
                            sender_id: msg.participant_guid,
                            sender_name: msg.display_name,
                            text: msg.body,
                            timestamp: msg.timestamp,
                            is_self,
                            recipient_id: None,
                            recipient_name: msg.is_direct.then(|| "You".to_string()),
                        }));
                    }
                    CmsEvent::RemoteMediaBlocked {
                        audio_blocked,
                        video_blocked: _,
                        awaiting_activation: _,
                    } => {
                        if audio_blocked {
                            let _ = tx.send(ConferenceEvent::LocalAudioMuted(true));
                        }
                    }
                    CmsEvent::CallInfoUpdated(info) => {
                        let title = info.name.unwrap_or_else(|| meeting_label.clone());
                        let mut detail = format!("Cisco Meeting Server · {title}");
                        if info.recording_active {
                            detail.push_str(" · Recording");
                        }
                        let _ = tx.send(ConferenceEvent::ServerInfo {
                            detail,
                            media_ready: true,
                        });
                    }
                    CmsEvent::ServerStreamSelection {
                        extended_video_active,
                    } => {
                        if !extended_video_active {
                            let _ = tx.send(ConferenceEvent::ScreenShareStopped {
                                presenter_id: String::new(),
                            });
                        }
                    }
                    CmsEvent::Reconnected {
                        call_moved,
                        rejoined,
                    } => {
                        if call_moved || rejoined {
                            let refreshed = client_ev.self_participant_guid().await;
                            if !refreshed.is_empty() {
                                self_guid = refreshed;
                            }
                        }
                    }
                    CmsEvent::SessionEnded { reason } => {
                        let is_denied = reason
                            .as_deref()
                            .is_some_and(|r| r.to_ascii_lowercase().contains("denied"));
                        if is_denied {
                            let detail = reason
                                .map(|r| format!("Admission denied by Cisco Meeting Server ({r})"))
                                .unwrap_or_else(|| "Admission denied by host".into());
                            let _ =
                                tx.send(ConferenceEvent::StateChanged(ConferenceState::Denied {
                                    reason: detail,
                                }));
                        } else {
                            if let Some(r) = reason {
                                let _ = tx.send(ConferenceEvent::Error(format!(
                                    "Disconnected by Cisco Meeting Server: {r}"
                                )));
                            }
                            let _ = tx.send(ConferenceEvent::StateChanged(ConferenceState::Left));
                        }
                        break;
                    }
                    _ => {}
                }
            }
        }));

        // `CmsClient::join` already enqueued `CmsSessionState::Connected` on `cms_rx` before any
        // server-pushed `InLobby` status; letting `event_task` forward it in FIFO order avoids a
        // duplicate `Connected` racing with `InLobby`.
        let _ = self.events_tx.send(ConferenceEvent::ServerInfo {
            detail: format!(
                "Cisco Meeting Server · Meeting {}",
                client.url().meeting_label()
            ),
            media_ready: true,
        });
        Ok(())
    }

    async fn send_chat(&self, text: &str) -> CoreResult<()> {
        let client = self
            .client
            .lock()
            .await
            .clone()
            .ok_or(CoreError::NotConnected)?;
        client.send_chat(text).await.map_err(map_cms_error)
    }

    async fn send_typing(&self) -> CoreResult<()> {
        Err(CoreError::UnsupportedCapability {
            backend: "cms",
            capability: "typing_indicator",
        })
    }

    async fn set_raise_hand(&self, raised: bool) -> CoreResult<()> {
        let client = self
            .client
            .lock()
            .await
            .clone()
            .ok_or(CoreError::NotConnected)?;
        client.set_hand_raised(raised).await.map_err(map_cms_error)
    }

    async fn participants(&self) -> Vec<ConferenceParticipant> {
        self.participants.lock().await.values().cloned().collect()
    }

    async fn leave(&mut self) -> CoreResult<()> {
        if let Some(h) = self.event_task.take() {
            h.abort();
        }
        self.abort_media_tasks();
        if let Some(peer) = self.peer.lock().await.take() {
            peer.stop();
        }
        self.participants.lock().await.clear();
        if let Some(client) = self.client.lock().await.take() {
            let _ = client.leave().await;
        }
        let _ = self
            .events_tx
            .send(ConferenceEvent::StateChanged(ConferenceState::Left));
        Ok(())
    }

    async fn start_webrtc_media(&self) -> CoreResult<Option<ConferenceMediaBridge>> {
        let Some(client) = self.client.lock().await.clone() else {
            return Ok(None);
        };

        let keyframe_requested = Arc::new(AtomicBool::new(false));
        let screen_keyframe_requested = Arc::new(AtomicBool::new(false));
        let quality = Arc::new(AdaptiveVideoQuality::new(
            AdaptiveBitrateConfig::webrtc_camera(),
        ));
        let (inbound_tx, inbound_rx) = broadcast::channel::<WebRtcInboundSample>(512);
        let (speakers_tx, speakers_rx) = broadcast::channel::<Vec<(String, f32)>>(32);

        // Tear down any previous media tasks/peer cleanly if start_webrtc_media is called again.
        self.abort_media_tasks();
        if let Some(old_peer) = self.peer.lock().await.take() {
            old_peer.stop();
        }

        // Subscribe BEFORE `establish_cms_webrtc_peer` so `/api/call/streams/advertisement`,
        // `ParticipantUpsert`, and `Reconnected` events pushed right after the SDP answer are
        // never missed between `establish_cms_webrtc_peer` returning and spawning `ctrl_and_recovery_task`.
        let mut cms_media_rx = client.subscribe();
        let initial_peer = establish_cms_webrtc_peer(
            &client,
            &keyframe_requested,
            &screen_keyframe_requested,
            &quality,
            &inbound_tx,
            false,
            false,
            false,
        )
        .await?;

        let outbound_pump = crate::resilience::ResilientOutboundPump::spawn(Some(
            initial_peer.handle.outbound_tx.clone(),
        ));
        let bridge_outbound_tx = outbound_pump.bridge_tx();
        let (codec_tx, negotiated_video_codec) =
            tokio::sync::watch::channel(initial_peer.handle.negotiated_video_codec());
        *self.peer.lock().await = Some(initial_peer);

        let (cmd_tx, mut cmd_rx) = mpsc::channel::<WebRtcMediaCommand>(32);
        let client_for_ctrl = Arc::clone(&client);
        let peer_for_ctrl = Arc::clone(&self.peer);
        let pump_for_ctrl = outbound_pump;
        let codec_tx_for_ctrl = codec_tx;
        let inbound_tx_for_ctrl = inbound_tx.clone();
        let kf_for_ctrl = Arc::clone(&keyframe_requested);
        let skf_for_ctrl = Arc::clone(&screen_keyframe_requested);
        let quality_for_ctrl = Arc::clone(&quality);
        let events_tx_for_ctrl = self.events_tx.clone();

        self.media_active.store(true, Ordering::Relaxed);
        let media_active_ctrl = Arc::clone(&self.media_active);
        let ctrl_and_recovery_task = tokio::spawn(async move {
            let sink_for_ctrl = pump_for_ctrl.sink_handle();
            let mut audio_muted = false;
            let mut video_muted = false;
            let mut sharing_active = false;
            let mut remote_extended_active = false;
            let mut last_advertised_streams = None;
            let mut speaking_participants: HashMap<String, String> = HashMap::new();
            let mut reconnect_backoff = crate::resilience::ReconnectBackoff::new(1, 6);
            let mut watchdog = tokio::time::interval(Duration::from_millis(1500));
            watchdog.set_missed_tick_behavior(tokio::time::MissedTickBehavior::Delay);
            watchdog.tick().await;

            // Helper closure for transparent in-place media rebuild.
            #[allow(clippy::too_many_arguments)]
            async fn rebuild_cms_media(
                reason: &str,
                client: &Arc<CmsClient>,
                peer_slot: &Arc<Mutex<Option<CmsActivePeer>>>,
                sink: &tokio::sync::watch::Sender<Option<mpsc::Sender<WebRtcOutboundSample>>>,
                codec_tx: &tokio::sync::watch::Sender<conflux_media::VideoCodec>,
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
                        let _ = events_tx
                            .send(ConferenceEvent::StateChanged(ConferenceState::Connected));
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
                                                        p.audio_mid.clone(),
                                                        p.video_mid.clone(),
                                                    )))
                                                }
                                                Err(e) => Some(Err(e)),
                                            },
                                            None => None,
                                        },
                                        None => {
                                            // Media is currently rebuilding; remember desired state so
                                            // the next rebuild restores screen sharing automatically!
                                            sharing_active = active;
                                            None
                                        }
                                    }
                                };
                                let Some(res) = reoffer_info else {
                                    continue;
                                };
                                match res {
                                    Ok((sm, raw_reoffer_sdp, ver, am, vm)) => {
                                        let reoffer_cands = extract_cms_candidates(
                                            &raw_reoffer_sdp,
                                            &[am.as_deref(), vm.as_deref(), Some(sm.as_str())],
                                        );
                                        let reoffer_sdp = prepare_cms_sdp_offer(&raw_reoffer_sdp, ver);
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
                                            candidates = reoffer_cands.len(),
                                            "Renegotiating CMS Extended presentation stream"
                                        );
                                        if let Err(e) = client_for_ctrl
                                            .send_offer(&reoffer_sdp, &reoffer_cands, &streams)
                                            .await
                                        {
                                            warn!(error = %e, "CMS screen share re-offer send failed; rebuilding peer");
                                            sharing_active = active;
                                            let _ = rebuild_cms_media(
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
                                                sharing_active,
                                                audio_muted,
                                                video_muted,
                                            )
                                            .await;
                                            continue;
                                        }
                                        let ans = tokio::time::timeout(Duration::from_secs(8), async {
                                            while let Ok(ev) = ans_rx.recv().await {
                                                if let CmsEvent::RemoteSdpAnswer { sdp } = ev {
                                                    return Some(sdp);
                                                }
                                            }
                                            None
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
                                            sharing_active = active;
                                            let _ = rebuild_cms_media(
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
                                                sharing_active,
                                                audio_muted,
                                                video_muted,
                                            )
                                            .await;
                                        }
                                    }
                                    Err(e) => {
                                        warn!(error = %e, active, "CMS set_media_direction failed; rebuilding peer");
                                        sharing_active = active;
                                        let _ = rebuild_cms_media(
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
                                            sharing_active,
                                            audio_muted,
                                            video_muted,
                                        )
                                        .await;
                                    }
                                }
                            }
                            WebRtcMediaCommand::SetRemoteVideoViewport { .. } => {}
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
                                remote_extended_active = has_extended;
                                last_advertised_streams = Some(streams.clone());
                                let selection =
                                    build_default_stream_selection(&streams, true, true, true);
                                if !selection.is_empty() {
                                    let _ = client_for_ctrl.send_stream_selection(&selection).await;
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
                                    // WebSocket briefly blipped while UDP stayed healthy: re-sync
                                    // mute state, stream selection, and request fresh keyframes.
                                    let _ = client_for_ctrl
                                        .set_media_status(audio_muted, video_muted, true)
                                        .await;
                                    if let Some(streams) = &last_advertised_streams {
                                        let sel = build_default_stream_selection(
                                            streams, true, true, true,
                                        );
                                        if !sel.is_empty() {
                                            let _ = client_for_ctrl.send_stream_selection(&sel).await;
                                        }
                                    }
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
                                if !extended_video_active && !sharing_active {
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
                                    // Return `screen_mid` to RecvOnly so we can both receive another
                                    // presenter's Extended stream and cleanly re-offer SendOnly later.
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
                                                            sm,
                                                            raw_sdp,
                                                            p.offer_version,
                                                            p.audio_mid.clone(),
                                                            p.video_mid.clone(),
                                                        )
                                                    }),
                                                None => None,
                                            },
                                            None => None,
                                        }
                                    };
                                    if let Some((sm, raw_reoffer_sdp, ver, am, vm)) = stop_reoffer {
                                        let reoffer_cands = extract_cms_candidates(
                                            &raw_reoffer_sdp,
                                            &[am.as_deref(), vm.as_deref(), Some(sm.as_str())],
                                        );
                                        let reoffer_sdp = prepare_cms_sdp_offer(&raw_reoffer_sdp, ver);
                                        let streams = vec![CmsOfferStream {
                                            purpose: CmsStreamPurpose::Main,
                                            audio_stream_identifier: am,
                                            video_stream_identifier: vm,
                                        }];
                                        let mut ans_rx = client_for_ctrl.subscribe();
                                        if client_for_ctrl
                                            .send_offer(&reoffer_sdp, &reoffer_cands, &streams)
                                            .await
                                            .is_ok()
                                            && let Some(raw_ans) = tokio::time::timeout(
                                                Duration::from_secs(5),
                                                async {
                                                    while let Ok(ev) = ans_rx.recv().await {
                                                        if let CmsEvent::RemoteSdpAnswer { sdp } = ev {
                                                            return Some(sdp);
                                                        }
                                                    }
                                                    None
                                                },
                                            )
                                            .await
                                            .ok()
                                            .flatten()
                                        {
                                            let norm = normalize_cms_sdp_answer(&raw_ans);
                                            if let Some(p) = peer_for_ctrl.lock().await.as_ref() {
                                                let _ = p.handle.apply_reoffer_answer(&norm).await;
                                            }
                                        }
                                    }
                                }
                            }
                            Ok(CmsEvent::SessionEnded { .. }) => {
                                break;
                            }
                            Ok(_) => {}
                            Err(broadcast::error::RecvError::Lagged(_)) => {}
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
                                Some(p) => match crate::resilience::evaluate_webrtc_health(
                                    &p.handle,
                                    &mut p.ice_disconnected_since,
                                    Duration::from_secs(4),
                                    Duration::from_secs(10),
                                ) {
                                    crate::resilience::MediaHealthDecision::NeedRebuild {
                                        reason,
                                    } => Some(reason),
                                    crate::resilience::MediaHealthDecision::Healthy => None,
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
            pump_for_ctrl.swap_sink(None);
            if let Some(p) = peer_for_ctrl.lock().await.take() {
                p.stop();
            }
        });

        if let Ok(mut tasks) = self.media_tasks.lock() {
            tasks.push(ctrl_and_recovery_task);
        }

        let (_, negotiated_simulcast_rids) = tokio::sync::watch::channel(Vec::new());
        let sfu_subscribed_simulcast_mask = Arc::new(std::sync::atomic::AtomicU8::new(
            conflux_media::SIMULCAST_MASK_ALL,
        ));
        Ok(Some(ConferenceMediaBridge {
            outbound_tx: bridge_outbound_tx,
            inbound_rx,
            speakers_rx,
            cmd_tx,
            keyframe_requested,
            screen_keyframe_requested,
            quality,
            negotiated_video_codec,
            negotiated_simulcast_rids,
            sfu_subscribed_simulcast_mask,
            screen_audio_mode: ScreenAudioMode::MixIntoMainAudio,
            e2ee: None,
        }))
    }
}
