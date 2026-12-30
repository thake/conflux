use super::*;

#[async_trait]
impl MeetingBackend for JitsiBackend {
    fn protocol_id(&self) -> &'static str {
        "jitsi"
    }

    fn display_name(&self) -> &'static str {
        "Jitsi Meet"
    }

    fn capabilities(&self) -> Capabilities {
        jitsi_capabilities(self.is_moderator.load(Ordering::Relaxed))
    }

    fn subscribe(&self) -> broadcast::Receiver<ConferenceEvent> {
        self.events_tx.subscribe()
    }

    async fn probe(&self, url: &str) -> CoreResult<BackendProbeReport> {
        let (parsed, cfg) = self
            .client
            .probe(url)
            .await
            .map_err(|e| CoreError::Protocol(e.to_string()))?;
        Ok(BackendProbeReport {
            protocol_id: "jitsi".into(),
            protocol_name: "Jitsi Meet".into(),
            normalized_url: parsed.redacted_url(),
            server_host: parsed.host,
            summary: format!(
                "Jitsi Meet ({}) | domain={} | muc={} | reachable={}",
                parsed.room, cfg.domain, cfg.muc_domain, cfg.server_reachable
            ),
            capabilities: jitsi_capabilities(true),
        })
    }

    async fn join(&mut self, url: &str, display_name: &str) -> CoreResult<()> {
        self.client
            .join(url, display_name)
            .await
            .map_err(|e| CoreError::Auth(e.to_string()))
    }

    async fn send_chat(&self, text: &str) -> CoreResult<()> {
        self.client
            .send_chat(text)
            .await
            .map_err(|e| CoreError::Protocol(e.to_string()))
    }

    async fn send_private_chat(&self, recipient_id: &str, text: &str) -> CoreResult<()> {
        self.client
            .send_private_chat(recipient_id, text)
            .await
            .map_err(|e| CoreError::Protocol(e.to_string()))
    }

    async fn send_typing(&self) -> CoreResult<()> {
        Err(CoreError::UnsupportedCapability {
            backend: "jitsi",
            capability: "typing_indicator",
        })
    }

    async fn set_raise_hand(&self, raised: bool) -> CoreResult<()> {
        self.client
            .set_raise_hand(raised)
            .await
            .map_err(|e| CoreError::Protocol(e.to_string()))
    }

    async fn send_reaction(&self, emoji: &str) -> CoreResult<()> {
        self.client
            .send_reaction(emoji)
            .await
            .map_err(|e| CoreError::Protocol(e.to_string()))
    }

    fn moderation(&self) -> Option<Arc<dyn ModeratorController>> {
        if self.is_moderator.load(Ordering::Relaxed) {
            Some(Arc::new(JitsiModeratorAdapter {
                client: self.client.clone(),
            }))
        } else {
            None
        }
    }

    fn polls(&self) -> Option<Arc<dyn PollController>> {
        Some(Arc::new(JitsiPollAdapter {
            client: self.client.clone(),
        }))
    }

    fn breakouts(&self) -> Option<Arc<dyn BreakoutController>> {
        Some(Arc::new(JitsiBreakoutAdapter {
            client: self.client.clone(),
        }))
    }

    async fn participants(&self) -> Vec<ConferenceParticipant> {
        self.client
            .participants()
            .await
            .into_iter()
            .map(map_participant)
            .collect()
    }

    async fn leave(&mut self) -> CoreResult<()> {
        self.abort_media_tasks();
        if let Some(peer) = self.active_peer.lock().await.take() {
            peer.fwd_task.abort();
            peer.handle.stop_graceful().await;
        }
        self.client
            .leave()
            .await
            .map_err(|e| CoreError::Protocol(e.to_string()))
    }

    async fn start_webrtc_media_with_mode(
        &self,
        mode: crate::protocol::WebRtcMediaMode,
    ) -> CoreResult<crate::protocol::WebRtcBridgeStatus> {
        let publish_only = mode == crate::protocol::WebRtcMediaMode::PublishOnly;
        self.abort_media_tasks();
        let _ = self.active_peer.lock().await.take();
        let bind_addr = SocketAddr::new(IpAddr::V4(Ipv4Addr::UNSPECIFIED), 0);
        let (inbound_tx, inbound_rx) = broadcast::channel::<WebRtcInboundSample>(256);
        let (speakers_tx, speakers_rx) = broadcast::channel::<Vec<(String, f32)>>(16);
        let (cmd_tx, mut cmd_rx) =
            mpsc::channel::<WebRtcMediaCommand>(crate::protocol::WEBRTC_CMD_CHANNEL_CAPACITY);
        let (codec_tx, codec_rx) = tokio::sync::watch::channel(VideoCodec::Vp8);
        let (sim_tx, sim_rx) = tokio::sync::watch::channel(Vec::<String>::new());
        let (close_tx, mut close_rx) = tokio::sync::oneshot::channel::<()>();
        let pump = ResilientOutboundPump::spawn(None);
        let outbound_tx = pump.bridge_tx();
        let sink_tx_j = pump.sink_handle();
        let sink_tx_ctrl = pump.sink_handle();

        let mut jrx = self.client.subscribe();
        let base_offer: Arc<Mutex<Option<JingleStanza>>> = Arc::new(Mutex::new(None));
        let base_offer_ctrl = Arc::clone(&base_offer);
        let remote_tracks: Arc<Mutex<Vec<UnifiedPlanRemoteTrack>>> =
            Arc::new(Mutex::new(Vec::new()));
        let remote_tracks_ctrl = Arc::clone(&remote_tracks);
        // Tracks secondary local outbound screen share slot (`None` = not yet created,
        // `Some((active, ssrcs, groups))` = created & bound to `JITSI_LOCAL_SCREEN_MID`).
        type LocalScreenSlot = Option<(bool, Vec<JingleSsrc>, Vec<JingleSsrcGroup>)>;
        let local_screen_slot: Arc<Mutex<LocalScreenSlot>> = Arc::new(Mutex::new(None));
        let local_screen_ctrl = Arc::clone(&local_screen_slot);
        let mid_to_owner: Arc<Mutex<HashMap<String, String>>> =
            Arc::new(Mutex::new(HashMap::new()));
        let mid_to_owner_ctrl = Arc::clone(&mid_to_owner);
        let colibri_tx: Arc<Mutex<Option<mpsc::Sender<String>>>> = Arc::new(Mutex::new(None));
        let colibri_tx_ctrl = Arc::clone(&colibri_tx);
        let colibri_task: Arc<Mutex<Option<AbortOnDrop>>> = Arc::new(Mutex::new(None));
        let colibri_task_ctrl = Arc::clone(&colibri_task);
        let keyframe_requested = Arc::new(AtomicBool::new(false));
        let screen_keyframe_requested = Arc::new(AtomicBool::new(false));
        let quality = Arc::new(AdaptiveVideoQuality::new(
            AdaptiveBitrateConfig::webrtc_camera(),
        ));
        let sfu_subscribed_simulcast_mask = Arc::new(AtomicU8::new(SIMULCAST_MASK_ALL));
        // Enable resolution- & hardware-adaptive Jitsi simulcast (`q`/`f` or `q`/`h`/`f`),
        // collapsing to single-layer non-simulcast on <=2-core CPU-only hosts.
        let (preset_w, preset_h) = conflux_media::camera_resolution_preset().dimensions();
        let hw_multi_session = tokio::task::spawn_blocking(|| {
            let caps = conflux_media::probe_capabilities();
            let auto_codec = conflux_media::preferred_auto_video_codec();
            let av1_enc_ok = conflux_media::has_av1_encode_support();
            let h264_enc_ok = conflux_media::has_h264_encode_support();
            let (_, planned_codec) = conflux_media::livekit_simulcast_codec_plan(
                conflux_media::effective_video_codec_policy_override(),
                auto_codec,
                av1_enc_ok,
                h264_enc_ok,
            );
            let hw_enc = match planned_codec {
                "h264" => caps.h264_enc.as_deref(),
                "vp9" => caps.vp9_enc.as_deref(),
                "av1" => caps.av1_enc.as_deref(),
                _ => caps.vp8_enc.as_deref(),
            };
            conflux_media::is_hw_accel_enabled() && hw_enc.is_some_and(|n| !n.contains("v4l2"))
        })
        .await
        .unwrap_or(false);
        let adapted_sim = if conflux_media::is_simulcast_env_disabled() {
            Vec::new()
        } else {
            let base = conflux_media::SimulcastLayerSpec::default_webcam_layers(
                preset_w.max(320),
                preset_h.max(240),
                20,
            );
            conflux_media::SimulcastLayerSpec::adapt_for_host_hardware(base, hw_multi_session)
        };
        let simulcast_rids: Vec<&'static str> = if adapted_sim.len() <= 1 {
            Vec::new()
        } else {
            adapted_sim
                .into_iter()
                .filter_map(|s| match s.rid.as_str() {
                    "q" => Some("q"),
                    "h" => Some("h"),
                    "f" => Some("f"),
                    _ => None,
                })
                .collect()
        };
        let simulcast_rids_ctrl = simulcast_rids.clone();
        let e2ee = conflux_media::global_frame_cryptor(conflux_media::JITSI_E2EE_SALT);
        let media_ctx = JingleMediaCtx {
            client: self.client.clone(),
            bind_addr,
            inbound_tx: inbound_tx.clone(),
            speakers_tx: speakers_tx.clone(),
            sink_tx: sink_tx_j,
            active_peer: Arc::clone(&self.active_peer),
            remote_tracks: Arc::clone(&remote_tracks),
            mid_to_owner: Arc::clone(&mid_to_owner),
            colibri_tx: Arc::clone(&colibri_tx),
            colibri_task: Arc::clone(&colibri_task),
            bridge_keyframe_flag: Arc::clone(&keyframe_requested),
            bridge_screen_keyframe_flag: Arc::clone(&screen_keyframe_requested),
            quality: Arc::clone(&quality),
            sfu_subscribed_mask: Arc::clone(&sfu_subscribed_simulcast_mask),
            codec_tx,
            sim_tx,
            simulcast_rids,
            e2ee: e2ee.clone(),
            publish_only,
        };

        // Pre-allocate `JITSI_LOCAL_SCREEN_MID` as `a=inactive` from the very first offer so its
        // RFC 8829 m-line index stays fixed even after remote `source-add` tracks are appended.
        // Partition pre-existing participants' sources out of `session-initiate` (late-join) so
        // they receive dedicated Unified Plan m-sections and `mid_to_owner` entries immediately.
        if let Some(existing_offer) = self.client.last_jingle_offer().await {
            if self.client.last_accepted_jingle_sid().await.as_deref()
                == Some(existing_offer.sid.as_str())
            {
                // Resuming a parked Jitsi backend (e.g. Return to Main Room after breakout):
                // cycle MUC presence so Jicofo allocates a fresh JVB endpoint + new `session-initiate`
                // instead of replaying a duplicate `session-accept` on an already-accepted `sid`.
                if let Err(e) = self.client.renegotiate_muc_media().await {
                    warn!(error = %e, "Jitsi MUC media renegotiation failed on resume");
                }
            } else {
                let (stripped_base, initial_remotes) =
                    partition_jingle_session_initiate(&existing_offer);
                *base_offer.lock().await = Some(stripped_base.clone());
                {
                    let mut tracks = remote_tracks.lock().await;
                    let mut owner_map = mid_to_owner.lock().await;
                    merge_jingle_sources_into_tracks(&initial_remotes, &mut tracks, &mut owner_map);
                }
                if let Err(e) = accept_jingle_offer(&media_ctx, &stripped_base, Some(false)).await {
                    warn!(error = %e, "Initial Jitsi Jingle session-initiate accept failed");
                } else {
                    for sa in self.client.pending_source_adds().await {
                        apply_jingle_source_add(
                            &sa,
                            &base_offer,
                            &remote_tracks,
                            &mid_to_owner,
                            &media_ctx.active_peer,
                            &media_ctx.simulcast_rids,
                            Some(false),
                        )
                        .await;
                    }
                }
            }
        } else if self.client.last_accepted_jingle_sid().await.is_some() {
            // A `session-terminate` cleared `last_jingle_offer` while the main room was parked
            // during a breakout room; cycle MUC presence so Jicofo sends a fresh `session-initiate`.
            if let Err(e) = self.client.renegotiate_muc_media().await {
                warn!(error = %e, "Jitsi MUC media renegotiation failed after parked session-terminate");
            }
        }

        let reoffer_lock: Arc<Mutex<()>> = Arc::new(Mutex::new(()));
        let reoffer_lock_jingle = Arc::clone(&reoffer_lock);
        let reoffer_lock_ctrl = Arc::clone(&reoffer_lock);

        let events_tx_jingle = self.events_tx.clone();
        let jingle_task = tokio::spawn(async move {
            let _pump_keep = pump;
            let mut ice_disc_since: Option<std::time::Instant> = None;
            let mut ice_backoff = crate::resilience::ReconnectBackoff::new(2, 16);
            let mut ice_watchdog = tokio::time::interval(std::time::Duration::from_secs(2));
            ice_watchdog.set_missed_tick_behavior(tokio::time::MissedTickBehavior::Delay);
            ice_watchdog.tick().await;
            loop {
                let ev = tokio::select! {
                    _ = &mut close_rx => break,
                    _ = ice_watchdog.tick() => {
                        let need_reneg = {
                            let peer_g = media_ctx.active_peer.lock().await;
                            peer_g.as_ref().is_some_and(|p| {
                                matches!(
                                    crate::resilience::evaluate_webrtc_health(
                                        &p.handle,
                                        &mut ice_disc_since,
                                        std::time::Duration::from_secs(6),
                                        std::time::Duration::from_secs(12),
                                    ),
                                    crate::resilience::MediaHealthDecision::NeedRebuild { .. }
                                )
                            })
                        };
                        if need_reneg && ice_backoff.is_ready() {
                            ice_backoff.record_failure();
                            ice_disc_since = None;
                            warn!("Jitsi JVB ICE disconnected — triggering MUC media renegotiation");
                            let _ = media_ctx.client.renegotiate_muc_media().await;
                        } else if !need_reneg && ice_disc_since.is_none() {
                            ice_backoff.record_success();
                        }
                        continue;
                    }
                    res = jrx.recv() => match res {
                        Ok(ev) => ev,
                        Err(broadcast::error::RecvError::Lagged(_)) => continue,
                        Err(broadcast::error::RecvError::Closed) => break,
                    },
                };
                match ev {
                    JitsiEvent::JingleOffer(offer) => {
                        let _reoffer_guard = reoffer_lock_jingle.lock().await;
                        let is_duplicate = base_offer
                            .lock()
                            .await
                            .as_ref()
                            .is_some_and(|b| b.sid == offer.sid && b.iq_id == offer.iq_id);
                        if is_duplicate {
                            continue;
                        }
                        let (stripped_base, initial_remotes) =
                            partition_jingle_session_initiate(&offer);
                        *base_offer.lock().await = Some(stripped_base.clone());
                        // Tear down the previous peer & forwarder BEFORE emitting `video_ended` /
                        // `audio_ended` so buffered frames cannot resurrect closed tiles.
                        let _ = media_ctx.sink_tx.send(None);
                        let _ = media_ctx.active_peer.lock().await.take();
                        {
                            let mut tracks = remote_tracks.lock().await;
                            let mut owner_map = media_ctx.mid_to_owner.lock().await;
                            for t in tracks.drain(..) {
                                if t.active {
                                    if t.media == "video" {
                                        let _ = media_ctx
                                            .inbound_tx
                                            .send(WebRtcInboundSample::video_ended(t.mid));
                                    } else if t.media == "audio" {
                                        let _ = media_ctx
                                            .inbound_tx
                                            .send(WebRtcInboundSample::audio_ended(t.mid));
                                    }
                                }
                            }
                            owner_map.clear();
                            merge_jingle_sources_into_tracks(
                                &initial_remotes,
                                &mut tracks,
                                &mut owner_map,
                            );
                        }
                        let was_sharing_screen = local_screen_slot
                            .lock()
                            .await
                            .take()
                            .is_some_and(|(active, ..)| active);
                        if was_sharing_screen {
                            let self_nick = media_ctx.client.local_nick().await;
                            let _ = events_tx_jingle.send(ConferenceEvent::ScreenShareStopped {
                                presenter_id: self_nick,
                            });
                        }
                        if let Err(e) =
                            accept_jingle_offer(&media_ctx, &stripped_base, Some(false)).await
                        {
                            warn!(error = %e, "Jitsi Jingle session-initiate accept failed");
                        }
                    }
                    JitsiEvent::JingleSourceAdd(src_add) => {
                        let _reoffer_guard = reoffer_lock_jingle.lock().await;
                        let ls = Some(
                            local_screen_slot
                                .lock()
                                .await
                                .as_ref()
                                .is_some_and(|(a, _, _)| *a),
                        );
                        apply_jingle_source_add(
                            &src_add,
                            &base_offer,
                            &remote_tracks,
                            &media_ctx.mid_to_owner,
                            &media_ctx.active_peer,
                            &media_ctx.simulcast_rids,
                            ls,
                        )
                        .await;
                    }
                    JitsiEvent::JingleSourceRemove(src_rem) => {
                        let _reoffer_guard = reoffer_lock_jingle.lock().await;
                        let ls = Some(
                            local_screen_slot
                                .lock()
                                .await
                                .as_ref()
                                .is_some_and(|(a, _, _)| *a),
                        );
                        apply_jingle_source_remove(
                            &src_rem,
                            &base_offer,
                            &remote_tracks,
                            &media_ctx.mid_to_owner,
                            &media_ctx.inbound_tx,
                            &media_ctx.active_peer,
                            &media_ctx.simulcast_rids,
                            ls,
                        )
                        .await;
                    }
                    JitsiEvent::ParticipantLeft { nick } => {
                        let _reoffer_guard = reoffer_lock_jingle.lock().await;
                        let ls = Some(
                            local_screen_slot
                                .lock()
                                .await
                                .as_ref()
                                .is_some_and(|(a, _, _)| *a),
                        );
                        deactivate_tracks_for_participant(
                            &nick,
                            &base_offer,
                            &remote_tracks,
                            &media_ctx.mid_to_owner,
                            &media_ctx.inbound_tx,
                            &media_ctx.active_peer,
                            &media_ctx.simulcast_rids,
                            ls,
                        )
                        .await;
                    }
                    JitsiEvent::SenderVideoConstraints { ideal_height } => {
                        apply_jitsi_sender_video_constraints(
                            ideal_height,
                            &media_ctx.quality,
                            &media_ctx.sfu_subscribed_mask,
                        );
                    }
                    JitsiEvent::DominantSpeakerChanged { endpoint_id } => {
                        emit_jitsi_dominant_speaker(
                            &media_ctx.client,
                            &media_ctx.speakers_tx,
                            &endpoint_id,
                        )
                        .await;
                    }
                    JitsiEvent::JingleTerminated { .. } => {
                        let _reoffer_guard = reoffer_lock_jingle.lock().await;
                        let _ = media_ctx.sink_tx.send(None);
                        *media_ctx.colibri_tx.lock().await = None;
                        let _ = media_ctx.colibri_task.lock().await.take();
                        let _ = media_ctx.active_peer.lock().await.take();
                        *base_offer.lock().await = None;
                        let was_sharing_screen = local_screen_slot
                            .lock()
                            .await
                            .take()
                            .is_some_and(|(active, ..)| active);
                        if was_sharing_screen {
                            let self_nick = media_ctx.client.local_nick().await;
                            let _ = events_tx_jingle.send(ConferenceEvent::ScreenShareStopped {
                                presenter_id: self_nick,
                            });
                        }
                        {
                            let mut tracks = remote_tracks.lock().await;
                            for t in tracks.drain(..) {
                                if t.active {
                                    if t.media == "video" {
                                        let _ = media_ctx
                                            .inbound_tx
                                            .send(WebRtcInboundSample::video_ended(t.mid));
                                    } else if t.media == "audio" {
                                        let _ = media_ctx
                                            .inbound_tx
                                            .send(WebRtcInboundSample::audio_ended(t.mid));
                                    }
                                }
                            }
                        }
                        media_ctx.mid_to_owner.lock().await.clear();
                    }
                    _ => {}
                }
            }
            *media_ctx.colibri_tx.lock().await = None;
            let _ = media_ctx.colibri_task.lock().await.take();
        });

        let client_ctrl = self.client.clone();
        let events_tx_ctrl = self.events_tx.clone();
        let active_peer_ctrl = Arc::clone(&self.active_peer);
        let ctrl_task = tokio::spawn(async move {
            let mut close_tx = Some(close_tx);
            let mut viewports_by_mid: HashMap<String, (u32, bool, u8)> = HashMap::new();
            let mut cam_active = false;
            let mut screen_active = false;
            while let Some(cmd) = cmd_rx.recv().await {
                match cmd {
                    WebRtcMediaCommand::SetMicMuted(muted) => {
                        let _ = client_ctrl.set_audio_muted(muted).await;
                    }
                    WebRtcMediaCommand::SetCameraActive { active, .. } => {
                        cam_active = active;
                        let _ = client_ctrl
                            .set_video_muted(!(cam_active || screen_active))
                            .await;
                    }
                    WebRtcMediaCommand::SetScreenShareActive { active, .. } => {
                        let _reoffer_guard = reoffer_lock_ctrl.lock().await;
                        let base_opt = base_offer_ctrl.lock().await.clone();
                        if active {
                            let Some(base) = base_opt else {
                                warn!(
                                    "Cannot start Jitsi screen share before Jingle session-initiate"
                                );
                                let _ = events_tx_ctrl.send(ConferenceEvent::ScreenShareFailed {
                                    reason: "Jitsi media session is not ready yet".into(),
                                });
                                continue;
                            };
                            let tracks_snap = remote_tracks_ctrl.lock().await.clone();
                            let reoffer_sdp = jingle_to_unified_plan_sdp_full(
                                &base,
                                &tracks_snap,
                                &simulcast_rids_ctrl,
                                Some(true),
                            );
                            let ans_res = if let Some(peer) = active_peer_ctrl.lock().await.as_ref()
                            {
                                peer.handle.accept_reoffer(reoffer_sdp).await
                            } else {
                                Err(conflux_media::MediaError::Pipeline(
                                    "No active Jitsi WebRTC peer".into(),
                                ))
                            };
                            match ans_res {
                                Ok(ans_sdp) => {
                                    let (ssrcs, groups) =
                                        extract_sdp_section_ssrcs(&ans_sdp, JITSI_LOCAL_SCREEN_MID);
                                    if ssrcs.is_empty() {
                                        warn!(
                                            "Jitsi screen share reoffer answer produced no SSRCs"
                                        );
                                        let rollback_sdp = jingle_to_unified_plan_sdp_full(
                                            &base,
                                            &tracks_snap,
                                            &simulcast_rids_ctrl,
                                            Some(false),
                                        );
                                        if let Some(peer) = active_peer_ctrl.lock().await.as_ref() {
                                            let _ = peer.handle.accept_reoffer(rollback_sdp).await;
                                        }
                                        let _ = events_tx_ctrl.send(
                                            ConferenceEvent::ScreenShareFailed {
                                                reason: "Jitsi screen share negotiated no SSRCs"
                                                    .into(),
                                            },
                                        );
                                        continue;
                                    }
                                    let our_jid = client_ctrl.local_jid().await;
                                    let ep_id = base
                                        .to
                                        .rsplit('/')
                                        .next()
                                        .filter(|s| !s.is_empty())
                                        .unwrap_or("local");
                                    let source_name = format!("{ep_id}-v1");
                                    let iq_id =
                                        format!("src-add-{}", uuid::Uuid::new_v4().simple());
                                    let msid = format!("{ep_id}-screen screen0");
                                    let xml = build_jingle_source_stanza(
                                        "source-add",
                                        &iq_id,
                                        &base,
                                        &our_jid,
                                        &ssrcs,
                                        &groups,
                                        Some(&msid),
                                        Some(&source_name),
                                        Some("desktop"),
                                    );
                                    match client_ctrl.send_jingle_xml(xml).await {
                                        Ok(()) => {
                                            screen_active = true;
                                            let _ = client_ctrl
                                                .set_video_muted(!(cam_active || screen_active))
                                                .await;
                                            *local_screen_ctrl.lock().await =
                                                Some((true, ssrcs.clone(), groups));
                                            info!(
                                                ssrc_count = ssrcs.len(),
                                                "Advertised simultaneous Jitsi screen share track via Jingle source-add"
                                            );
                                        }
                                        Err(e) => {
                                            warn!(
                                                error = %e,
                                                "Failed to send Jitsi screen share source-add IQ; rolling back local screen m-section"
                                            );
                                            let rollback_sdp = jingle_to_unified_plan_sdp_full(
                                                &base,
                                                &tracks_snap,
                                                &simulcast_rids_ctrl,
                                                Some(false),
                                            );
                                            if let Some(peer) =
                                                active_peer_ctrl.lock().await.as_ref()
                                            {
                                                let _ =
                                                    peer.handle.accept_reoffer(rollback_sdp).await;
                                            }
                                            *local_screen_ctrl.lock().await =
                                                Some((false, Vec::new(), Vec::new()));
                                            let _ = events_tx_ctrl.send(
                                                ConferenceEvent::ScreenShareFailed {
                                                    reason: format!(
                                                        "Jitsi screen share source-add failed: {e}"
                                                    ),
                                                },
                                            );
                                        }
                                    }
                                }
                                Err(e) => {
                                    warn!(
                                        error = %e,
                                        "Failed to negotiate secondary Jitsi screen share m-section"
                                    );
                                    let _ =
                                        events_tx_ctrl.send(ConferenceEvent::ScreenShareFailed {
                                            reason: format!(
                                                "Jitsi screen share negotiation failed: {e}"
                                            ),
                                        });
                                }
                            }
                        } else {
                            screen_active = false;
                            let _ = client_ctrl
                                .set_video_muted(!(cam_active || screen_active))
                                .await;
                            if let Some(base) = base_opt {
                                let prev = {
                                    let mut guard = local_screen_ctrl.lock().await;
                                    match guard.take() {
                                        Some((true, ssrcs, groups)) => {
                                            *guard = Some((false, Vec::new(), Vec::new()));
                                            Some((ssrcs, groups))
                                        }
                                        other => {
                                            *guard = other;
                                            None
                                        }
                                    }
                                };
                                if let Some((ssrcs, groups)) = prev {
                                    let our_jid = client_ctrl.local_jid().await;
                                    let ep_id = base
                                        .to
                                        .rsplit('/')
                                        .next()
                                        .filter(|s| !s.is_empty())
                                        .unwrap_or("local");
                                    let source_name = format!("{ep_id}-v1");
                                    let iq_id =
                                        format!("src-rem-{}", uuid::Uuid::new_v4().simple());
                                    let msid = format!("{ep_id}-screen screen0");
                                    let xml = build_jingle_source_stanza(
                                        "source-remove",
                                        &iq_id,
                                        &base,
                                        &our_jid,
                                        &ssrcs,
                                        &groups,
                                        Some(&msid),
                                        Some(&source_name),
                                        Some("desktop"),
                                    );
                                    let _ = client_ctrl.send_jingle_xml(xml).await;
                                    let tracks_snap = remote_tracks_ctrl.lock().await.clone();
                                    let reoffer_sdp = jingle_to_unified_plan_sdp_full(
                                        &base,
                                        &tracks_snap,
                                        &simulcast_rids_ctrl,
                                        Some(false),
                                    );
                                    if let Some(peer) = active_peer_ctrl.lock().await.as_ref() {
                                        let _ = peer.handle.accept_reoffer(reoffer_sdp).await;
                                    }
                                    info!(
                                        "Stopped Jitsi screen share via Jingle source-remove (webcam kept active)"
                                    );
                                }
                            }
                        }
                    }
                    WebRtcMediaCommand::SetRemoteVideoViewport {
                        mid,
                        height,
                        visible,
                        priority,
                        ..
                    } => {
                        // Lock order: `remote_tracks` -> `mid_to_owner` (canonical across jitsi_backend).
                        let tracks = remote_tracks_ctrl.lock().await;
                        let owner_map = mid_to_owner_ctrl.lock().await;
                        // Prune viewports for departed mids so the map stays bounded (including
                        // when the last remote participant leaves and `owner_map` becomes empty).
                        if owner_map.is_empty() {
                            if !visible {
                                viewports_by_mid.remove(&mid);
                            } else {
                                if viewports_by_mid.len() >= 64 {
                                    viewports_by_mid.clear();
                                }
                                viewports_by_mid
                                    .insert(mid, (height, visible, priority.min(255) as u8));
                            }
                        } else {
                            viewports_by_mid.retain(|m, _| owner_map.contains_key(m));
                            if owner_map.contains_key(&mid) {
                                viewports_by_mid
                                    .insert(mid, (height, visible, priority.min(255) as u8));
                            }
                        }
                        let entries: Vec<(String, u32, bool, u8)> = viewports_by_mid
                            .iter()
                            .map(|(m, &(h, vis, prio))| {
                                let source_name = tracks
                                    .iter()
                                    .find(|t| t.active && t.mid == *m)
                                    .and_then(|t| {
                                        t.ssrcs
                                            .iter()
                                            .find_map(|s| {
                                                s.label.as_deref().filter(|l| {
                                                    l.rsplit_once("-v").is_some_and(|(_, idx)| {
                                                        !idx.is_empty()
                                                            && idx
                                                                .bytes()
                                                                .all(|b| b.is_ascii_digit())
                                                    })
                                                })
                                            })
                                            .map(str::to_string)
                                            .or_else(|| {
                                                owner_map.get(m).map(|nick| {
                                                    if t.is_screenshare() {
                                                        format!("{nick}-v1")
                                                    } else {
                                                        format!("{nick}-v0")
                                                    }
                                                })
                                            })
                                    })
                                    .unwrap_or_else(|| {
                                        owner_map.get(m).cloned().unwrap_or_else(|| m.clone())
                                    });
                                (source_name, h, vis, prio)
                            })
                            .collect();
                        drop(owner_map);
                        drop(tracks);
                        let (default_h, last_n) = if publish_only { (0, 0) } else { (720, 12) };
                        let msg_str =
                            build_colibri_receiver_constraints(&entries, default_h, last_n)
                                .to_string();
                        let sent_over_ws = {
                            let mut ws_slot = colibri_tx_ctrl.lock().await;
                            if let Some(ws_tx) = ws_slot.as_ref() {
                                match ws_tx.try_send(msg_str.clone()) {
                                    Ok(()) => true,
                                    Err(tokio::sync::mpsc::error::TrySendError::Full(_)) => {
                                        warn!(
                                            "Jitsi Colibri WS send queue full; dropping stale ReceiverVideoConstraints"
                                        );
                                        true
                                    }
                                    Err(tokio::sync::mpsc::error::TrySendError::Closed(_)) => {
                                        *ws_slot = None;
                                        false
                                    }
                                }
                            } else {
                                false
                            }
                        };
                        if !sent_over_ws && let Some(peer) = active_peer_ctrl.lock().await.as_ref()
                        {
                            let _ = peer
                                .handle
                                .send_data("JVB data channel", false, msg_str.into_bytes())
                                .await;
                        }
                    }
                    WebRtcMediaCommand::Close => {
                        break;
                    }
                }
            }
            // Unified teardown on BOTH explicit `WebRtcMediaCommand::Close` and dropped `cmd_tx`
            // so `active_peer` / Colibri WS are always released even if `try_send(Close)` hit Full.
            let _ = sink_tx_ctrl.send(None);
            *colibri_tx_ctrl.lock().await = None;
            let _ = colibri_task_ctrl.lock().await.take();
            let _ = active_peer_ctrl.lock().await.take();
            if let Some(tx) = close_tx.take() {
                let _ = tx.send(());
            }
        });

        if let Ok(mut tasks) = self.media_tasks.lock() {
            tasks.push(jingle_task);
            tasks.push(ctrl_task);
        }

        Ok(crate::protocol::WebRtcBridgeStatus::Ready(
            ConferenceMediaBridge {
                outbound_tx,
                inbound_rx,
                speakers_rx,
                cmd_tx,
                keyframe_requested,
                screen_keyframe_requested,
                quality,
                screen_quality: None,
                negotiated_video_codec: codec_rx,
                negotiated_simulcast_rids: sim_rx,
                sfu_subscribed_simulcast_mask,
                screen_audio_mode: ScreenAudioMode::MixIntoMainAudio,
                // Official Jitsi Meet `config.js`: `desktopSharingFrameRate: { min: 5, max: 5 }`.
                screenshare_fps: 5,
                e2ee,
            },
        ))
    }
}
