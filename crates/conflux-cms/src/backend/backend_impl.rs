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
        if !self_guid.is_empty() {
            let _ = self
                .events_tx
                .send(ConferenceEvent::SelfParticipantId(self_guid.clone()));
        }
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
            let mut in_lobby_bg = false;
            let mut video_blocked_bg = false;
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
                            in_lobby_bg = true;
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
                            in_lobby_bg = false;
                            if !suppress_reconnect {
                                let _ = tx.send(ConferenceEvent::StateChanged(
                                    ConferenceState::Connected,
                                ));
                                let _ = tx.send(ConferenceEvent::ServerInfo {
                                    detail: format!(
                                        "Cisco Meeting Server · Meeting {meeting_label}"
                                    ),
                                    compact_badge: Some("CMS Web Bridge 3".into()),
                                    media_ready: true,
                                });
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
                            let _ = tx.send(ConferenceEvent::SelfParticipantId(self_guid.clone()));
                            let is_mod = p.has_host_privileges();
                            let prev_mod = is_mod_bg.swap(is_mod, Ordering::Relaxed);
                            if is_mod != prev_mod {
                                let mut caps = cms_capabilities(is_mod);
                                caps.video = !video_blocked_bg;
                                let _ = tx.send(ConferenceEvent::CapabilitiesChanged(caps));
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
                        video_blocked,
                        awaiting_activation: _,
                    } => {
                        if audio_blocked {
                            let _ = tx.send(ConferenceEvent::LocalAudioMuted(true));
                        }
                        if video_blocked != video_blocked_bg {
                            video_blocked_bg = video_blocked;
                            let mut caps = cms_capabilities(is_mod_bg.load(Ordering::Relaxed));
                            caps.video = !video_blocked;
                            let _ = tx.send(ConferenceEvent::CapabilitiesChanged(caps));
                            if video_blocked {
                                let _ = tx
                                    .send(ConferenceEvent::Error("Camera blocked by host".into()));
                            }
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
                            compact_badge: Some(if info.recording_active {
                                "CMS · Recording".into()
                            } else {
                                "CMS Web Bridge 3".into()
                            }),
                            media_ready: !in_lobby_bg,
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
                            let stale_ids: Vec<String> = {
                                let mut roster = roster_bg.lock().await;
                                roster.drain().map(|(id, _)| id).collect()
                            };
                            let mut removed_old_self = false;
                            for stale_id in stale_ids {
                                if stale_id == self_guid {
                                    removed_old_self = true;
                                }
                                let _ = tx.send(ConferenceEvent::ParticipantLeft { id: stale_id });
                            }
                            let refreshed = client_ev.self_participant_guid().await;
                            if !refreshed.is_empty() {
                                if !self_guid.is_empty()
                                    && self_guid != refreshed
                                    && !removed_old_self
                                {
                                    let _ = tx.send(ConferenceEvent::ParticipantLeft {
                                        id: self_guid.clone(),
                                    });
                                }
                                self_guid = refreshed;
                                let _ =
                                    tx.send(ConferenceEvent::SelfParticipantId(self_guid.clone()));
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

        // Initial `ServerInfo { media_ready: true }` is emitted by `event_task` once
        // `CmsSessionState::Connected` arrives (after initial `participation/status` confirms
        // `awaitingActivation: false`), keeping lobby joins strictly free of media startup.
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

    async fn start_webrtc_media_with_mode(
        &self,
        _mode: conflux_core::protocol::WebRtcMediaMode,
    ) -> CoreResult<conflux_core::protocol::WebRtcBridgeStatus> {
        let Some(client) = self.client.lock().await.clone() else {
            return Ok(conflux_core::protocol::WebRtcBridgeStatus::PendingMetadata);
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
        let cms_media_rx = client.subscribe();
        let initial_peer = establish_cms_webrtc_peer(
            &client,
            &keyframe_requested,
            &screen_keyframe_requested,
            &quality,
            &inbound_tx,
            false,
            false,
            true,
        )
        .await?;

        let outbound_pump = conflux_core::resilience::ResilientOutboundPump::spawn(Some(
            initial_peer.handle.outbound_tx.clone(),
        ));
        let bridge_outbound_tx = outbound_pump.bridge_tx();
        let (codec_tx, negotiated_video_codec) =
            tokio::sync::watch::channel(initial_peer.handle.negotiated_video_codec());
        *self.peer.lock().await = Some(initial_peer);

        let (cmd_tx, cmd_rx) = mpsc::channel::<WebRtcMediaCommand>(
            conflux_core::protocol::WEBRTC_CMD_CHANNEL_CAPACITY,
        );
        self.media_active.store(true, Ordering::Relaxed);
        let ctrl_and_recovery_task =
            spawn_cms_media_control_loop(media_loop::CmsMediaControlLoopParams {
                client: Arc::clone(&client),
                peer: Arc::clone(&self.peer),
                outbound_pump,
                codec_tx,
                inbound_tx,
                speakers_tx,
                keyframe_requested: Arc::clone(&keyframe_requested),
                screen_keyframe_requested: Arc::clone(&screen_keyframe_requested),
                quality: Arc::clone(&quality),
                events_tx: self.events_tx.clone(),
                media_active: Arc::clone(&self.media_active),
                cmd_rx,
                cms_media_rx,
            });

        if let Ok(mut tasks) = self.media_tasks.lock() {
            tasks.push(ctrl_and_recovery_task);
        }

        let (_, negotiated_simulcast_rids) = tokio::sync::watch::channel(Vec::new());
        let sfu_subscribed_simulcast_mask = Arc::new(std::sync::atomic::AtomicU8::new(
            conflux_rtc::SIMULCAST_MASK_ALL,
        ));
        Ok(conflux_core::protocol::WebRtcBridgeStatus::Ready(
            ConferenceMediaBridge {
                outbound_tx: bridge_outbound_tx,
                inbound_rx,
                speakers_rx,
                cmd_tx,
                keyframe_requested,
                screen_keyframe_requested,
                quality,
                screen_quality: None,
                negotiated_video_codec,
                negotiated_simulcast_rids,
                sfu_subscribed_simulcast_mask,
                screen_audio_mode: ScreenAudioMode::MixIntoMainAudio,
                // Cisco Meeting Server Web Bridge 3 content-sharing target (15 fps balanced clarity/motion).
                screenshare_fps: 15,
                e2ee: None,
            },
        ))
    }
}
