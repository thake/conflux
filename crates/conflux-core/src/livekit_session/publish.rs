use super::*;
use std::collections::HashMap;

impl LiveKitSession {
    /// Publishes BOTH a Microphone Opus audio track AND a Camera VP8 video track on one
    /// LiveKit Publisher `str0m` PeerConnection, exchanging SDP Offer/Answer + Trickle ICE.
    pub async fn publish_audio_and_video(
        &self,
        camera_stream_name: &str,
        width: u32,
        height: u32,
        bind_addr: SocketAddr,
    ) -> CoreResult<(LiveKitTrackInfo, LiveKitTrackInfo)> {
        self.publish_audio_and_video_with_source(
            camera_stream_name,
            LiveKitTrackSource::Camera,
            width,
            height,
            bind_addr,
        )
        .await
    }

    /// Publishes a Microphone Opus audio track alongside a VP8 video track with an explicit
    /// LiveKit [`LiveKitTrackSource`] (`Camera` or `ScreenShare`).
    pub async fn publish_audio_and_video_with_source(
        &self,
        video_stream_name: &str,
        video_source: LiveKitTrackSource,
        width: u32,
        height: u32,
        bind_addr: SocketAddr,
    ) -> CoreResult<(LiveKitTrackInfo, LiveKitTrackInfo)> {
        let audio_cid = uuid::Uuid::new_v4().to_string();
        let video_cid = uuid::Uuid::new_v4().to_string();
        let av_stream_id = uuid::Uuid::new_v4().to_string();
        let mut events = self.client.subscribe();

        let audio_track = self
            .client
            .add_track(
                &audio_cid,
                "microphone",
                LiveKitTrackKind::Audio,
                LiveKitTrackSource::Microphone,
                0,
                0,
            )
            .await
            .map_err(|e| CoreError::Media(e.to_string()))?;

        let (hw_auto_codec, av1_enc_ok, h264_enc_ok, caps_snap) =
            tokio::task::spawn_blocking(|| {
                (
                    conflux_media::preferred_auto_video_codec(),
                    conflux_media::has_av1_encode_support(),
                    conflux_media::has_h264_encode_support(),
                    conflux_media::probe_capabilities().clone(),
                )
            })
            .await
            .unwrap_or((
                conflux_media::VideoCodec::Vp8,
                false,
                false,
                conflux_media::HwAccelCapabilities::default(),
            ));
        let (sim_policy, sim_codec_name) = conflux_media::livekit_simulcast_codec_plan(
            conflux_media::effective_video_codec_policy_override(),
            hw_auto_codec,
            av1_enc_ok,
            h264_enc_ok,
        );
        // Check hardware encoder availability for the ACTUAL planned outbound codec (not any
        // arbitrary GPU encoder): e.g. NVIDIA/AMD have H.264 HW but no VP8 HW, so selecting
        // VP8/VP9 on a 2–4 core CPU-only codec path must adapt layers for CPU encoding.
        let planned_hw_enc = match sim_codec_name {
            "h264" => caps_snap.h264_enc.as_deref(),
            "vp9" => caps_snap.vp9_enc.as_deref(),
            "av1" => caps_snap.av1_enc.as_deref(),
            _ => caps_snap.vp8_enc.as_deref(),
        };
        let hw_multi_session = conflux_media::is_hw_accel_enabled()
            && planned_hw_enc.is_some_and(|n| !n.contains("v4l2"));

        let want_simulcast = video_source == LiveKitTrackSource::Camera
            && !conflux_media::is_simulcast_env_disabled();
        let lk_sim_layers: Vec<LiveKitSimulcastLayer> = if want_simulcast {
            let base_layers = conflux_media::SimulcastLayerSpec::default_webcam_layers(
                width.max(320) as i32,
                height.max(240) as i32,
                20,
            );
            let adapted = conflux_media::SimulcastLayerSpec::adapt_for_host_hardware(
                base_layers,
                hw_multi_session,
            );
            // Collapse single-layer adapted plans (e.g. <=2-core CPU-only hosts) to standard
            // non-simulcast video instead of emitting a single-RID `a=simulcast:send f` line.
            if adapted.len() <= 1 {
                Vec::new()
            } else {
                adapted
                    .into_iter()
                    .map(|s| LiveKitSimulcastLayer {
                        rid: s.rid,
                        width: s.width as u32,
                        height: s.height as u32,
                        bitrate: s.max_bitrate_bps,
                    })
                    .collect()
            }
        } else {
            Vec::new()
        };
        let simulcast_rids: Vec<String> = lk_sim_layers.iter().map(|l| l.rid.clone()).collect();

        let video_track = self
            .client
            .add_track_with_simulcast_codec(
                &video_cid,
                video_stream_name,
                LiveKitTrackKind::Video,
                video_source,
                width,
                height,
                &lk_sim_layers,
                sim_codec_name,
            )
            .await
            .map_err(|e| CoreError::Media(e.to_string()))?;

        let mut turn_servers: Vec<conflux_media::TurnServerConfig> = self
            .join_info
            .ice_servers
            .iter()
            .flat_map(|s| {
                s.urls.iter().filter_map(|u| {
                    conflux_media::TurnServerConfig::parse_ice_url(u, &s.username, &s.credential)
                })
            })
            .collect();
        turn_servers.extend(self.extra_turn_servers.iter().cloned());
        let mut stun_urls: Vec<String> = self
            .join_info
            .ice_servers
            .iter()
            .flat_map(|s| s.urls.iter())
            .filter(|u| {
                let low = u.trim().to_ascii_lowercase();
                low.starts_with("stun:") || low.starts_with("stuns:")
            })
            .cloned()
            .collect();
        stun_urls.extend(self.extra_stun_urls.iter().cloned());
        let stun_servers = super::resolve_stun_urls(&stun_urls).await;

        let (mut peer, offer_sdp) = WebRtcPeer::new_offerer(WebRtcSessionConfig {
            audio: true,
            screen_audio: false,
            video: true,
            screen_video: false,
            screen_video_direction: None,
            direction: WebRtcDirection::SendOnly,
            bind_addr,
            audio_stream_id: Some(av_stream_id.clone()),
            audio_track_id: Some(audio_cid.clone()),
            video_stream_id: Some(av_stream_id),
            video_track_id: Some(video_cid.clone()),
            opus_vp8_only: false,
            // Match `AddTrackRequest`'s `SimulcastCodec { codec }` declaration (`vp8`, `vp9`,
            // `h264`, or `av1`) so SDP and LiveKit signaling agree on the active simulcast codec.
            video_codec_policy: if want_simulcast {
                sim_policy
            } else {
                WebRtcVideoCodecPolicy::Auto
            },
            simulcast_rids,
            verify_fingerprint: true,
            keyframe_flag: Some(Arc::clone(&self.keyframe_requested)),
            screen_keyframe_flag: Some(Arc::clone(&self.screen_keyframe_requested)),
            enable_bwe: true,
            extended_vp8_descriptor: true,
            quality: Some(Arc::clone(&self.quality)),
            sfu_subscribed_mask: Some(Arc::clone(&self.sfu_subscribed_mask)),
            stun_servers,
            turn_servers,
            data_channels: vec!["_reliable".to_string()],
            e2ee: self.e2ee.clone(),
        })
        .await
        .map_err(|e| CoreError::Media(e.to_string()))?;

        let mut mid_to_track = HashMap::new();
        if let Some(m) = peer.audio_mid_str() {
            mid_to_track.insert(m, audio_cid);
        }
        let cam_mid = peer.video_mid_str();
        if let Some(m) = cam_mid.clone() {
            mid_to_track.insert(m, video_cid);
        }

        let offer_id = self.pub_offer_id.fetch_add(1, Ordering::Relaxed);
        self.client
            .send_offer_with_mids(&offer_sdp, offer_id, mid_to_track)
            .await
            .map_err(|e| CoreError::Media(e.to_string()))?;

        let answer_sdp = tokio::time::timeout(std::time::Duration::from_secs(10), async {
            loop {
                match events.recv().await {
                    Ok(LiveKitEvent::AnswerReceived { sdp, id }) if id == 0 || id == offer_id => {
                        return Ok(sdp);
                    }
                    Ok(_) => {}
                    Err(broadcast::error::RecvError::Lagged(skipped)) => {
                        warn!(skipped, "LiveKit Publisher Answer receiver lagged");
                    }
                    Err(broadcast::error::RecvError::Closed) => {
                        return Err(CoreError::Media(
                            "LiveKit closed before sending Publisher SDP Answer".into(),
                        ));
                    }
                }
            }
        })
        .await
        .map_err(|_| {
            CoreError::Media("Timed out waiting for LiveKit Publisher SDP Answer".into())
        })??;

        peer.apply_answer(&answer_sdp)
            .map_err(|e| CoreError::Media(e.to_string()))?;
        self.negotiated_codec_tx
            .send_replace(peer.negotiated_video_codec());
        let negotiated_rids = peer.negotiated_simulcast_rids();
        if !negotiated_rids.is_empty() {
            info!(
                rids = ?negotiated_rids,
                codec = peer.negotiated_video_codec().as_str(),
                "LiveKit negotiated multi-layer simulcast video"
            );
        }
        self.negotiated_simulcast_tx.send_replace(negotiated_rids);
        let handle = peer.start();
        let next_sink = handle.outbound_tx.clone();
        let mut pub_guard = self.publisher.lock().await;
        let queued: Vec<String> = {
            let mut q = self.pending_pub_candidates.lock().await;
            std::mem::take(&mut *q)
        };
        for cand in queued {
            debug!(%cand, "Applying queued Publisher trickle ICE candidate");
            let _ = handle.add_remote_candidate(cand).await;
        }
        *pub_guard = Some(handle);
        drop(pub_guard);
        self.outbound_pump.swap_sink(Some(next_sink));
        *self.last_publish_params.lock().await = Some(PublishVideoParams {
            stream_name: video_stream_name.to_string(),
            source: video_source,
            width,
            height,
            bind_addr,
        });
        *self.audio_track_sid.lock().await = Some(audio_track.sid.clone());
        if video_source == LiveKitTrackSource::Camera {
            *self.cam_video_mid.lock().await = cam_mid;
            *self.cam_track_sid.lock().await = Some(video_track.sid.clone());
            // Start each fresh camera track with all spatial layers enabled until LiveKit sends
            // a `SubscribedQualityUpdate` for the new `track_sid`.
            self.sfu_subscribed_mask
                .store(SIMULCAST_MASK_ALL, Ordering::Relaxed);
        }
        // Re-apply user's desired mic/camera mute states onto the newly minted track SIDs (`C3`)!
        if self.desired_mic_muted.load(Ordering::Relaxed) {
            let _ = self.client.mute_track(&audio_track.sid, true).await;
        }
        if video_source == LiveKitTrackSource::Camera
            && self.desired_camera_muted.load(Ordering::Relaxed)
        {
            let _ = self.client.mute_track(&video_track.sid, true).await;
        }
        Ok((audio_track, video_track))
    }

    /// Renegotiates a dedicated LiveKit `TrackSource::ScreenShare` track on the **existing**
    /// connected Publisher PeerConnection (or reuses the already-published screenshare transceiver
    /// if toggled back on) so ICE/DTLS and audio remain completely uninterrupted.
    pub async fn publish_screenshare_on_existing_publisher(
        &self,
        stream_name: &str,
        width: u32,
        height: u32,
    ) -> CoreResult<LiveKitTrackInfo> {
        if let Some((existing_info, _existing_mid)) = self.screen_video_track.lock().await.clone() {
            self.client
                .mute_track(&existing_info.sid, false)
                .await
                .map_err(|e| CoreError::Media(e.to_string()))?;
            *self.last_screen_params.lock().await = Some((stream_name.to_string(), width, height));
            return Ok(existing_info);
        }

        let video_cid = uuid::Uuid::new_v4().to_string();
        let screen_stream_id = uuid::Uuid::new_v4().to_string();
        let mut events = self.client.subscribe();

        let video_track = self
            .client
            .add_track(
                &video_cid,
                stream_name,
                LiveKitTrackKind::Video,
                LiveKitTrackSource::ScreenShare,
                width,
                height,
            )
            .await
            .map_err(|e| CoreError::Media(e.to_string()))?;

        let (new_mid, offer_sdp) = {
            let pub_guard = self.publisher.lock().await;
            let handle = pub_guard
                .as_ref()
                .ok_or_else(|| CoreError::Media("No active LiveKit Publisher PC".into()))?;
            handle
                .add_video_track(&screen_stream_id, &video_cid)
                .await
                .map_err(|e| CoreError::Media(e.to_string()))?
        };

        let mut mid_to_track = HashMap::new();
        mid_to_track.insert(new_mid.clone(), video_cid);
        let offer_id = self.pub_offer_id.fetch_add(1, Ordering::Relaxed);
        self.client
            .send_offer_with_mids(&offer_sdp, offer_id, mid_to_track)
            .await
            .map_err(|e| CoreError::Media(e.to_string()))?;

        let answer_sdp = tokio::time::timeout(std::time::Duration::from_secs(10), async {
            loop {
                match events.recv().await {
                    Ok(LiveKitEvent::AnswerReceived { sdp, id }) if id == 0 || id == offer_id => {
                        return Ok(sdp);
                    }
                    Ok(_) => {}
                    Err(broadcast::error::RecvError::Lagged(skipped)) => {
                        warn!(skipped, "LiveKit ScreenShare Answer receiver lagged");
                    }
                    Err(broadcast::error::RecvError::Closed) => {
                        return Err(CoreError::Media(
                            "LiveKit closed before answering ScreenShare re-offer".into(),
                        ));
                    }
                }
            }
        })
        .await
        .map_err(|_| {
            CoreError::Media("Timed out waiting for LiveKit ScreenShare Answer".into())
        })??;

        let pub_guard = self.publisher.lock().await;
        if let Some(handle) = pub_guard.as_ref() {
            handle
                .apply_reoffer_answer(&answer_sdp)
                .await
                .map_err(|e| CoreError::Media(e.to_string()))?;
        }
        *self.screen_video_track.lock().await = Some((video_track.clone(), new_mid));
        *self.last_screen_params.lock().await = Some((stream_name.to_string(), width, height));
        Ok(video_track)
    }

    /// Renegotiates a dedicated LiveKit `TrackSource::ScreenShareAudio` Opus track on the
    /// **existing** connected Publisher PeerConnection (or unmutes the cached track when
    /// screen sharing resumes) so mic audio, camera, and screen video stay uninterrupted.
    pub async fn publish_screenshare_audio_on_existing_publisher(
        &self,
        stream_name: &str,
    ) -> CoreResult<LiveKitTrackInfo> {
        if let Some((existing_info, _existing_mid)) = self.screen_audio_track.lock().await.clone() {
            self.client
                .mute_track(&existing_info.sid, false)
                .await
                .map_err(|e| CoreError::Media(e.to_string()))?;
            *self.last_screen_audio_name.lock().await = Some(stream_name.to_string());
            return Ok(existing_info);
        }

        let audio_cid = uuid::Uuid::new_v4().to_string();
        let screen_audio_stream_id = uuid::Uuid::new_v4().to_string();
        let mut events = self.client.subscribe();

        let audio_track = self
            .client
            .add_track(
                &audio_cid,
                stream_name,
                LiveKitTrackKind::Audio,
                LiveKitTrackSource::ScreenShareAudio,
                0,
                0,
            )
            .await
            .map_err(|e| CoreError::Media(e.to_string()))?;

        let (new_mid, offer_sdp) = {
            let pub_guard = self.publisher.lock().await;
            let handle = pub_guard
                .as_ref()
                .ok_or_else(|| CoreError::Media("No active LiveKit Publisher PC".into()))?;
            handle
                .add_audio_track(&screen_audio_stream_id, &audio_cid)
                .await
                .map_err(|e| CoreError::Media(e.to_string()))?
        };

        let mut mid_to_track = HashMap::new();
        mid_to_track.insert(new_mid.clone(), audio_cid);
        let offer_id = self.pub_offer_id.fetch_add(1, Ordering::Relaxed);
        self.client
            .send_offer_with_mids(&offer_sdp, offer_id, mid_to_track)
            .await
            .map_err(|e| CoreError::Media(e.to_string()))?;

        let answer_sdp = tokio::time::timeout(std::time::Duration::from_secs(10), async {
            loop {
                match events.recv().await {
                    Ok(LiveKitEvent::AnswerReceived { sdp, id }) if id == 0 || id == offer_id => {
                        return Ok(sdp);
                    }
                    Ok(_) => {}
                    Err(broadcast::error::RecvError::Lagged(skipped)) => {
                        warn!(skipped, "LiveKit ScreenShareAudio Answer receiver lagged");
                    }
                    Err(broadcast::error::RecvError::Closed) => {
                        return Err(CoreError::Media(
                            "LiveKit closed before answering ScreenShareAudio re-offer".into(),
                        ));
                    }
                }
            }
        })
        .await
        .map_err(|_| {
            CoreError::Media("Timed out waiting for LiveKit ScreenShareAudio Answer".into())
        })??;

        let pub_guard = self.publisher.lock().await;
        if let Some(handle) = pub_guard.as_ref() {
            handle
                .apply_reoffer_answer(&answer_sdp)
                .await
                .map_err(|e| CoreError::Media(e.to_string()))?;
        }
        *self.screen_audio_track.lock().await = Some((audio_track.clone(), new_mid));
        *self.last_screen_audio_name.lock().await = Some(stream_name.to_string());
        info!(sid = %audio_track.sid, %stream_name, "Published dedicated LiveKit ScreenShareAudio track");
        Ok(audio_track)
    }

    /// Mutes any active dedicated LiveKit `ScreenShare` video track and clears restore state.
    pub async fn stop_screenshare_video(&self) {
        *self.last_screen_params.lock().await = None;
        if let Some((existing_info, _)) = self.screen_video_track.lock().await.clone() {
            let _ = self.client.mute_track(&existing_info.sid, true).await;
        }
    }

    /// Mutes any active dedicated LiveKit `ScreenShareAudio` track and clears restore state.
    pub async fn stop_screenshare_audio(&self) {
        *self.last_screen_audio_name.lock().await = None;
        if let Some((existing_info, _)) = self.screen_audio_track.lock().await.clone() {
            let _ = self.client.mute_track(&existing_info.sid, true).await;
        }
    }

    /// Clears cached screenshare track metadata (e.g. if the server unpublished the track).
    pub async fn clear_cached_screenshare(&self) {
        *self.screen_video_track.lock().await = None;
        *self.screen_audio_track.lock().await = None;
    }

    /// Restores outbound video routing on the Publisher PeerConnection back to the initial camera `mid`.
    pub async fn restore_camera_mid(&self) {
        if let Some(cam_mid) = self.cam_video_mid.lock().await.clone()
            && let Some(handle) = self.publisher.lock().await.as_ref()
        {
            let _ = handle.set_active_video_mid(cam_mid).await;
        }
    }

    /// Publishes a single local audio/video/screenshare track via LiveKit's Publisher PeerConnection.
    pub async fn publish_track(
        &self,
        name: &str,
        kind: LiveKitTrackKind,
        source: LiveKitTrackSource,
        width: u32,
        height: u32,
        bind_addr: SocketAddr,
    ) -> CoreResult<LiveKitTrackInfo> {
        let cid = uuid::Uuid::new_v4().to_string();
        let mut events = self.client.subscribe();
        let track_info = self
            .client
            .add_track(&cid, name, kind, source, width, height)
            .await
            .map_err(|e| CoreError::Media(e.to_string()))?;

        let mut turn_servers: Vec<conflux_media::TurnServerConfig> = self
            .join_info
            .ice_servers
            .iter()
            .flat_map(|s| {
                s.urls.iter().filter_map(|u| {
                    conflux_media::TurnServerConfig::parse_ice_url(u, &s.username, &s.credential)
                })
            })
            .collect();
        turn_servers.extend(self.extra_turn_servers.iter().cloned());
        let mut stun_urls: Vec<String> = self
            .join_info
            .ice_servers
            .iter()
            .flat_map(|s| s.urls.iter())
            .filter(|u| {
                let low = u.trim().to_ascii_lowercase();
                low.starts_with("stun:") || low.starts_with("stuns:")
            })
            .cloned()
            .collect();
        stun_urls.extend(self.extra_stun_urls.iter().cloned());
        let stun_servers = super::resolve_stun_urls(&stun_urls).await;

        let (mut peer, offer_sdp) = WebRtcPeer::new_offerer(WebRtcSessionConfig {
            audio: kind == LiveKitTrackKind::Audio,
            video: kind == LiveKitTrackKind::Video,
            direction: WebRtcDirection::SendOnly,
            bind_addr,
            stun_servers,
            turn_servers,
            e2ee: self.e2ee.clone(),
            ..Default::default()
        })
        .await
        .map_err(|e| CoreError::Media(e.to_string()))?;

        self.client
            .send_offer(&offer_sdp, 1)
            .await
            .map_err(|e| CoreError::Media(e.to_string()))?;

        let answer_sdp = tokio::time::timeout(std::time::Duration::from_secs(10), async {
            loop {
                match events.recv().await {
                    Ok(LiveKitEvent::AnswerReceived { sdp, .. }) => return Ok(sdp),
                    Ok(_) => {}
                    Err(broadcast::error::RecvError::Lagged(skipped)) => {
                        warn!(skipped, "LiveKit Publisher Answer receiver lagged");
                    }
                    Err(broadcast::error::RecvError::Closed) => {
                        return Err(CoreError::Media(
                            "LiveKit closed before sending Publisher SDP Answer".into(),
                        ));
                    }
                }
            }
        })
        .await
        .map_err(|_| {
            CoreError::Media("Timed out waiting for LiveKit Publisher SDP Answer".into())
        })??;

        peer.apply_answer(&answer_sdp)
            .map_err(|e| CoreError::Media(e.to_string()))?;
        let handle = peer.start();
        self.outbound_pump
            .swap_sink(Some(handle.outbound_tx.clone()));
        *self.publisher.lock().await = Some(handle);
        Ok(track_info)
    }

    /// Clears saved screen-share state when the user explicitly stops sharing.
    pub async fn mark_screenshare_stopped(&self) {
        *self.last_screen_params.lock().await = None;
        *self.last_screen_audio_name.lock().await = None;
    }

    pub async fn close(&self) {
        self.subscriber_closed.store(true, Ordering::Release);
        self.signal_task.abort();
        if let Ok(mut slot) = self.sub_fwd_task.lock()
            && let Some(h) = slot.take()
        {
            h.abort();
        }
        self.outbound_pump.swap_sink(None);
        if let Some(handle) = self.publisher.lock().await.take() {
            handle.stop_graceful().await;
        }
        if let Some(handle) = self.subscriber.lock().await.take() {
            handle.stop_graceful().await;
        }
        let _ = self.client.leave().await;
    }
}
