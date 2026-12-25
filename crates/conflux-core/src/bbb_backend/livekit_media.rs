use super::*;

impl BbbBackend {
    pub(super) async fn start_livekit_media_bridge(
        &self,
        bind_addr: SocketAddr,
    ) -> CoreResult<ConferenceMediaBridge> {
        let session = self.connect_livekit(bind_addr).await?;
        // Subscribe BEFORE awaiting subscriber ICE+DTLS or media publish so startup
        // reconnect/track events are never missed (subscription ordering invariant).
        let mut lk_events = session.client.subscribe();
        // Wait for the primary Subscriber PeerConnection to become ICE+DTLS active first so
        // LiveKit transitions the participant to `ACTIVE` and fires `participant_joined` BEFORE
        // publishing audio/video tracks (matching official LiveKit JS SDK `subscriber_primary`
        // and preventing BBB 4.0's `callerNum` & voice-join unmute ordering race).
        if session.join_info.subscriber_primary {
            let _ = session
                .wait_until_subscriber_connected(std::time::Duration::from_millis(2500))
                .await;
        }
        let self_uid =
            self.client.self_user_id().await.unwrap_or_else(|| {
                format!("w_{}", &uuid::Uuid::new_v4().simple().to_string()[..12])
            });
        let client_session_uuid = self.client.client_session_uuid().await;
        let device_hash = format!(
            "{}{}",
            uuid::Uuid::new_v4().simple(),
            uuid::Uuid::new_v4().simple()
        );
        let cam_stream_name = format!("{self_uid}_{client_session_uuid}_{device_hash}");
        let screen_stream_name = format!("{self_uid}_{client_session_uuid}_screen");
        let (cam_w, cam_h) = conflux_media::camera_resolution_preset().dimensions();
        let _ = session
            .publish_audio_and_video(&cam_stream_name, cam_w as u32, cam_h as u32, bind_addr)
            .await?;
        let outbound_tx = session
            .publisher_outbound_tx()
            .await
            .ok_or_else(|| CoreError::Media("LiveKit publisher outbound_tx missing".into()))?;
        let inbound_rx = session.subscribe_inbound_media();
        let (cmd_tx, mut cmd_rx) = mpsc::channel::<WebRtcMediaCommand>(32);
        let bbb_client = self.client.clone();
        // Match official BBB 4.0 HTML5 audio lifecycle (`userSetListenOnlyInput(false)`) once
        // voice conference join is acknowledged by Akka.
        {
            let bbb_lo = self.client.clone();
            tokio::spawn(async move {
                let _ = bbb_lo
                    .wait_for_voice_joined(std::time::Duration::from_secs(3))
                    .await;
                let _ = bbb_lo.set_listen_only_input(false).await;
            });
        }

        let session = Arc::new(session);
        let keyframe_requested = session.keyframe_flag();
        let screen_keyframe_requested = session.screen_keyframe_flag();
        let quality = session.quality();
        let negotiated_video_codec = session.negotiated_video_codec_rx();
        let negotiated_simulcast_rids = session.negotiated_simulcast_rids_rx();
        let sfu_subscribed_simulcast_mask = session.sfu_subscribed_mask();
        let e2ee = session.e2ee();
        let (speakers_tx, speakers_rx) = broadcast::channel::<Vec<(String, f32)>>(32);
        let lk_events_tx = self.events_tx.clone();
        // Weak refs break any cycle if ConferenceMediaBridge is dropped without Close
        let lk_cmd_tx = cmd_tx.downgrade();
        let session_for_lk = Arc::downgrade(&session);
        let lk_ev_task = tokio::spawn(async move {
            loop {
                let ev = match lk_events.recv().await {
                    Ok(ev) => ev,
                    Err(broadcast::error::RecvError::Lagged(skipped)) => {
                        warn!(skipped, "BBB 4.0 LiveKit event receiver lagged");
                        continue;
                    }
                    Err(broadcast::error::RecvError::Closed) => break,
                };
                match ev {
                    LiveKitEvent::SpeakersChanged(s) => {
                        let resolved = if let Some(sess) = session_for_lk.upgrade() {
                            let mut out = Vec::with_capacity(s.len());
                            for (sid, lvl) in s {
                                out.push((sess.resolve_speaker_key(&sid).await, lvl));
                            }
                            out
                        } else {
                            s
                        };
                        let _ = speakers_tx.send(resolved);
                    }
                    LiveKitEvent::TrackMuted { sid, muted } => {
                        if let Some(sess) = session_for_lk.upgrade() {
                            if sess.is_local_audio_sid(&sid).await {
                                let _ = lk_events_tx.send(ConferenceEvent::LocalAudioMuted(muted));
                            } else if muted && sess.is_local_screen_sid(&sid).await {
                                warn!(%sid, "BBB 4.0 LiveKit server muted active screen share track");
                                if let Some(tx) = lk_cmd_tx.upgrade() {
                                    let _ = tx
                                        .send(WebRtcMediaCommand::SetScreenShareActive {
                                            active: false,
                                            width: 0,
                                            height: 0,
                                            has_audio: false,
                                        })
                                        .await;
                                }
                                let _ = lk_events_tx.send(ConferenceEvent::ScreenShareStopped {
                                    presenter_id: String::new(),
                                });
                            }
                        }
                    }
                    LiveKitEvent::TrackUnpublished { sid } => {
                        if let Some(sess) = session_for_lk.upgrade()
                            && sess.is_local_screen_sid(&sid).await
                        {
                            warn!(%sid, "BBB 4.0 LiveKit server unpublished active screen share track");
                            sess.clear_cached_screenshare().await;
                            if let Some(tx) = lk_cmd_tx.upgrade() {
                                let _ = tx
                                    .send(WebRtcMediaCommand::SetScreenShareActive {
                                        active: false,
                                        width: 0,
                                        height: 0,
                                        has_audio: false,
                                    })
                                    .await;
                            }
                            let _ = lk_events_tx.send(ConferenceEvent::ScreenShareStopped {
                                presenter_id: String::new(),
                            });
                        }
                    }
                    LiveKitEvent::Reconnecting { attempt } => {
                        let _ = lk_events_tx.send(ConferenceEvent::Error(format!(
                            "Reconnecting LiveKit (attempt {attempt})…"
                        )));
                    }
                    LiveKitEvent::Reconnected { full_rejoin } => {
                        if let Some(sess) = session_for_lk.upgrade() {
                            if full_rejoin
                                || sess.publisher_needs_recovery_after_ws_reconnect().await
                            {
                                let _ = lk_events_tx.send(ConferenceEvent::Error(
                                    "Connection dropped — reconnecting LiveKit media…".into(),
                                ));
                                match sess
                                    .rebuild_publisher_media("BBB 4.0 LiveKit WS reconnected")
                                    .await
                                {
                                    Ok(_) => {
                                        let _ = lk_events_tx.send(ConferenceEvent::StateChanged(
                                            ConferenceState::Connected,
                                        ));
                                    }
                                    Err(e) => {
                                        warn!(
                                            error = %e,
                                            "BBB 4.0 LiveKit publisher rebuild failed; watchdog will retry"
                                        );
                                        let _ = lk_events_tx.send(ConferenceEvent::Error(format!(
                                            "Reconnecting LiveKit media failed ({e}) — retrying…"
                                        )));
                                    }
                                }
                            } else {
                                sess.request_keyframes().await;
                                let _ = lk_events_tx.send(ConferenceEvent::StateChanged(
                                    ConferenceState::Connected,
                                ));
                            }
                        } else {
                            let _ = lk_events_tx
                                .send(ConferenceEvent::StateChanged(ConferenceState::Connected));
                        }
                    }
                    LiveKitEvent::Disconnected { reason } => {
                        let _ = lk_events_tx.send(ConferenceEvent::Error(format!(
                            "LiveKit media disconnected: {reason}"
                        )));
                    }
                    _ => {}
                }
            }
        });

        let events_for_lk_watchdog = self.events_tx.clone();
        let lk_cmd_task = tokio::spawn(async move {
            let mut cam_announced = false;
            let mut screen_announced = false;
            let mut screen_audio_announced = false;
            let mut backoff = crate::resilience::ReconnectBackoff::new(1, 6);
            let mut watchdog = tokio::time::interval(std::time::Duration::from_secs(2));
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
                                session.set_mic_muted(muted).await;
                                // Wait briefly for BBB Akka to process `UserJoinedVoiceConf`
                                // before sending `userSetMuted`, preventing dropped startup unmutes.
                                let _ = bbb_client
                                    .wait_for_voice_joined(std::time::Duration::from_secs(2))
                                    .await;
                                let _ = bbb_client.set_audio_muted(muted).await;
                            }
                            WebRtcMediaCommand::SetCameraActive { active, .. } => {
                                session.set_camera_active(active).await;
                                if active && !cam_announced {
                                    let _ = bbb_client
                                        .camera_broadcast_start(&cam_stream_name, "camera", false)
                                        .await;
                                    cam_announced = true;
                                } else if !active && cam_announced {
                                    let _ = bbb_client
                                        .camera_broadcast_stop(&cam_stream_name)
                                        .await;
                                    cam_announced = false;
                                }
                            }
                            WebRtcMediaCommand::SetScreenShareActive {
                                active,
                                width,
                                height,
                                has_audio,
                            } => {
                                if active && !screen_announced {
                                    if bbb_client.is_moderator().await && !bbb_client.is_presenter().await {
                                        let _ = bbb_client.set_presenter(&self_uid).await;
                                        // Allow akka-bbb-apps to apply presenter rights before LiveKit's
                                        // `track_published` webhook triggers `getScreenBroadcastPermission`.
                                        tokio::time::sleep(std::time::Duration::from_millis(250)).await;
                                    }
                                    match session
                                        .publish_screenshare_on_existing_publisher(
                                            &screen_stream_name,
                                            width.max(1280),
                                            height.max(720),
                                        )
                                        .await
                                    {
                                        Ok(_) => {
                                            let mut published_audio = false;
                                            if has_audio {
                                                let sa_name = format!("{screen_stream_name}_audio");
                                                match session
                                                    .publish_screenshare_audio_on_existing_publisher(
                                                        &sa_name,
                                                    )
                                                    .await
                                                {
                                                    Ok(_) => {
                                                        screen_audio_announced = true;
                                                        published_audio = true;
                                                    }
                                                    Err(e) => {
                                                        warn!(
                                                            error = %e,
                                                            "Failed to publish BBB 4.0 LiveKit ScreenShareAudio track; continuing video-only"
                                                        );
                                                    }
                                                }
                                            }
                                            // BBB 4.0 `LiveKitBbbManager._handleScreenShareTrackPublished`
                                            // automatically announces the `SCREEN_SHARE` LiveKit track to
                                            // `akka-bbb-apps` via `ScreenshareRTMPBroadcastStartedEvent2x`;
                                            // calling `cameraBroadcastStart` would create a bogus extra camera tile.
                                            screen_announced = true;
                                            info!(
                                                %screen_stream_name,
                                                has_audio = published_audio,
                                                "Started BBB 4.0 LiveKit ScreenShare track"
                                            );
                                        }
                                        Err(e) => {
                                            warn!(error = %e, "Failed to publish dedicated LiveKit ScreenShare track");
                                            let _ = events_for_lk_watchdog.send(
                                                ConferenceEvent::ScreenShareFailed {
                                                    reason: e.to_string(),
                                                },
                                            );
                                        }
                                    }
                                } else if active && screen_announced {
                                    if has_audio && !screen_audio_announced {
                                        let sa_name = format!("{screen_stream_name}_audio");
                                        if session
                                            .publish_screenshare_audio_on_existing_publisher(&sa_name)
                                            .await
                                            .is_ok()
                                        {
                                            screen_audio_announced = true;
                                        }
                                    } else if !has_audio && screen_audio_announced {
                                        session.stop_screenshare_audio().await;
                                        screen_audio_announced = false;
                                    }
                                } else if !active && screen_announced {
                                    session.stop_screenshare_video().await;
                                    session.mark_screenshare_stopped().await;
                                    session.stop_screenshare_audio().await;
                                    screen_announced = false;
                                    screen_audio_announced = false;
                                }
                            }
                            WebRtcMediaCommand::SetRemoteVideoViewport {
                                mid,
                                width,
                                height,
                                visible,
                                priority,
                            } => {
                                let _ = session
                                    .set_remote_video_viewport(
                                        &mid, width, height, visible, priority,
                                    )
                                    .await;
                            }
                            WebRtcMediaCommand::Close => {
                                break;
                            }
                        }
                    }
                    _ = watchdog.tick() => {
                        if !backoff.is_ready() {
                            continue;
                        }
                        if let crate::resilience::MediaHealthDecision::NeedRebuild { reason } =
                            session.publisher_health_decision().await
                        {
                            let _ = events_for_lk_watchdog.send(ConferenceEvent::Error(
                                "Connection dropped — reconnecting LiveKit media…".into(),
                            ));
                            if session.rebuild_publisher_media(reason).await.is_ok() {
                                backoff.record_success();
                                let _ = events_for_lk_watchdog
                                    .send(ConferenceEvent::StateChanged(ConferenceState::Connected));
                            } else {
                                backoff.record_failure();
                            }
                        }
                    }
                }
            }
            if screen_announced {
                let _ = bbb_client.camera_broadcast_stop(&screen_stream_name).await;
            }
            if cam_announced {
                let _ = bbb_client.camera_broadcast_stop(&cam_stream_name).await;
            }
            session.close().await;
        });

        if let Ok(mut tasks) = self.media_tasks.lock() {
            tasks.retain(|h| !h.is_finished());
            tasks.push(lk_ev_task);
            tasks.push(lk_cmd_task);
        }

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
            e2ee,
        })
    }
}
