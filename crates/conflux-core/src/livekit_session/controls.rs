use super::*;

impl LiveKitSession {
    /// Resolves a LiveKit participant SID (from `SpeakersChanged`) to the display name or identity
    /// so UI active-speaker highlighting matches BBB 4.0 and MatrixRTC roster entries.
    pub async fn resolve_speaker_key(&self, sid: &str) -> String {
        self.registry
            .read()
            .await
            .participant_label(sid)
            .unwrap_or_else(|| sid.to_string())
    }

    /// Evaluates the Publisher PeerConnection's ICE/UDP health using the shared protocol-independent
    /// watchdog so LiveKit & BBB 4.0 recover from ICE drops / UDP blackouts automatically.
    pub async fn publisher_health_decision(&self) -> MediaHealthDecision {
        let pub_guard = self.publisher.lock().await;
        let Some(handle) = pub_guard.as_ref() else {
            drop(pub_guard);
            if self.last_publish_params.lock().await.is_some() {
                return MediaHealthDecision::NeedRebuild {
                    reason: "LiveKit publisher offline after previous reconnect failure",
                };
            }
            return MediaHealthDecision::Healthy;
        };
        let mut since = self.pub_ice_disc_since.lock().await;
        evaluate_webrtc_health(
            handle,
            &mut since,
            std::time::Duration::from_secs(4),
            std::time::Duration::from_secs(10),
        )
    }

    /// Returns `true` when the Publisher PC is currently disconnected or silent (>4 s) after WS reconnect.
    pub async fn publisher_needs_recovery_after_ws_reconnect(&self) -> bool {
        let guard = self.publisher.lock().await;
        match guard.as_ref() {
            None => self.last_publish_params.lock().await.is_some(),
            Some(h) => h.is_ice_disconnected() || (h.is_connected() && h.idle_rx_ms() >= 4_000),
        }
    }

    /// Subscribes to decoded LiveKit WebRTC DataChannel messages (chat & user packets).
    pub fn subscribe_data(&self) -> broadcast::Receiver<LiveKitDataMessage> {
        self.inbound_data_tx.subscribe()
    }

    /// Publishes a standard LiveKit room chat message over the Publisher `_reliable` DataChannel.
    pub async fn send_chat_message(&self, text: &str) -> CoreResult<String> {
        let id = uuid::Uuid::new_v4().to_string();
        let now_ms = jiff::Timestamp::now().as_millisecond();
        let payload = encode_livekit_chat_packet(&id, now_ms, text, &self.join_info.local_identity);
        let pub_guard = self.publisher.lock().await;
        let Some(handle) = pub_guard.as_ref() else {
            return Err(CoreError::Media(
                "LiveKit publisher not active — join media before sending data-channel chat".into(),
            ));
        };
        handle
            .send_data("_reliable", true, payload)
            .await
            .map_err(|e| CoreError::Media(e.to_string()))?;
        Ok(id)
    }

    /// Publishes an application `UserPacket` over the Publisher `_reliable` DataChannel
    /// (used for LiveKit reactions and custom structured messages).
    pub async fn send_user_data(
        &self,
        topic: &str,
        payload: Vec<u8>,
        destination_identities: Vec<String>,
    ) -> CoreResult<()> {
        let encoded = encode_livekit_user_packet(
            topic,
            payload,
            &self.join_info.local_identity,
            destination_identities,
        );
        let pub_guard = self.publisher.lock().await;
        let Some(handle) = pub_guard.as_ref() else {
            return Err(CoreError::Media("LiveKit publisher not active".into()));
        };
        handle
            .send_data("_reliable", true, encoded)
            .await
            .map_err(|e| CoreError::Media(e.to_string()))
    }

    /// Requests fresh keyframes from remote LiveKit subscribers and triggers local encoder IDRs.
    pub async fn request_keyframes(&self) {
        if let Some(sub) = self.subscriber.lock().await.as_ref() {
            sub.request_remote_keyframes().await;
        }
        self.keyframe_requested.store(true, Ordering::Relaxed);
        self.screen_keyframe_requested
            .store(true, Ordering::Relaxed);
    }

    /// Updates the desired microphone mute state and forwards `mute_track` to the current dynamic
    /// LiveKit `audio_track.sid` (automatically re-applied across in-place publisher rebuilds).
    pub async fn set_mic_muted(&self, muted: bool) {
        self.desired_mic_muted.store(muted, Ordering::Relaxed);
        if let Some(sid) = self.audio_track_sid.lock().await.clone() {
            let _ = self.client.mute_track(&sid, muted).await;
        }
    }

    /// Updates the desired camera active state and forwards `mute_track` to the current dynamic
    /// LiveKit `video_track.sid` (automatically re-applied across in-place publisher rebuilds).
    pub async fn set_camera_active(&self, active: bool) {
        self.desired_camera_muted.store(!active, Ordering::Relaxed);
        if active {
            // Reset any SFU all-paused mask left over from the muted period so freshly unmuted
            // camera frames + IDR keyframes reach LiveKit immediately and trigger fresh
            // `SubscribedQualityUpdate` layer selection.
            self.sfu_subscribed_mask
                .store(SIMULCAST_MASK_ALL, Ordering::Relaxed);
            self.keyframe_requested.store(true, Ordering::Relaxed);
        }
        if let Some(sid) = self.cam_track_sid.lock().await.clone() {
            let _ = self.client.mute_track(&sid, !active).await;
        }
    }

    /// Sends receive-side Adaptive Stream / simulcast layer preferences (`UpdateTrackSettings`)
    /// for the subscribed remote video track mapped to `mid`. Deduplicates identical viewport
    /// reports so layout rebuilds without dimension changes never spam signaling.
    pub async fn set_remote_video_viewport(
        &self,
        mid: &str,
        width: u32,
        height: u32,
        visible: bool,
        priority: u32,
    ) -> CoreResult<bool> {
        let key = (width, height, visible, priority);
        let Some((track_sid, prev_vp)) = self.registry.write().await.set_desired_viewport(mid, key)
        else {
            return Ok(false);
        };
        let settings = build_track_settings(track_sid.clone(), width, height, visible, priority);
        debug!(
            %mid,
            %track_sid,
            width = settings.width,
            height = settings.height,
            disabled = settings.disabled,
            quality = ?settings.quality,
            priority = settings.priority,
            "Sending LiveKit receive-side simulcast UpdateTrackSettings"
        );
        if let Err(e) = self.client.update_track_settings(&settings).await {
            self.registry
                .write()
                .await
                .restore_desired_viewport(mid, key, prev_vp);
            return Err(CoreError::Media(e.to_string()));
        }
        Ok(true)
    }

    /// Returns `true` if `sid` matches our currently active local microphone track SID.
    pub async fn is_local_audio_sid(&self, sid: &str) -> bool {
        self.audio_track_sid.lock().await.as_deref() == Some(sid)
    }

    /// Returns `true` if `sid` matches our currently active local screen-share video track SID.
    pub async fn is_local_screen_sid(&self, sid: &str) -> bool {
        self.screen_video_track
            .lock()
            .await
            .as_ref()
            .is_some_and(|(info, _)| info.sid == sid)
    }

    /// Transparently rebuilds the LiveKit Publisher PeerConnection in-place without disrupting
    /// the UI's outbound channel, automatically restoring active camera + screen share tracks
    /// and re-applying current mic/camera mute states (`C3`).
    pub async fn rebuild_publisher_media(&self, reason: &str) -> CoreResult<bool> {
        let _rebuild_guard = self.rebuild_lock.lock().await;
        let Some(params) = self.last_publish_params.lock().await.clone() else {
            return Ok(false);
        };
        let screen_restore = self.last_screen_params.lock().await.clone();
        let screen_audio_restore = self.last_screen_audio_name.lock().await.clone();
        warn!(
            reason,
            restore_screenshare = screen_restore.is_some(),
            restore_screen_audio = screen_audio_restore.is_some(),
            "Rebuilding LiveKit Publisher WebRTC media session in-place"
        );
        self.outbound_pump.swap_sink(None);
        if let Some(old) = self.publisher.lock().await.take() {
            old.stop();
        }
        *self.screen_video_track.lock().await = None;
        *self.screen_audio_track.lock().await = None;
        *self.pub_ice_disc_since.lock().await = None;

        self.publish_audio_and_video_with_source(
            &params.stream_name,
            params.source,
            params.width,
            params.height,
            params.bind_addr,
        )
        .await?;
        if let Some((ss_name, sw, sh)) = screen_restore
            && let Err(e) = self
                .publish_screenshare_on_existing_publisher(&ss_name, sw, sh)
                .await
        {
            warn!(error = %e, "LiveKit screen share restore after media rebuild failed");
        }
        if let Some(sa_name) = screen_audio_restore
            && let Err(e) = self
                .publish_screenshare_audio_on_existing_publisher(&sa_name)
                .await
        {
            warn!(error = %e, "LiveKit screen-share audio restore after media rebuild failed");
        }
        self.request_keyframes().await;
        info!(reason, "LiveKit Publisher WebRTC media rebuilt in-place");
        Ok(true)
    }

    /// Subscribes to live updates of the SDP-negotiated outbound video codec on the Publisher PC.
    pub fn negotiated_video_codec_rx(&self) -> tokio::sync::watch::Receiver<VideoCodec> {
        self.negotiated_codec_tx.subscribe()
    }

    /// Subscribes to live updates of SDP-negotiated outbound simulcast RIDs (`["q", "h", "f"]`).
    pub fn negotiated_simulcast_rids_rx(&self) -> tokio::sync::watch::Receiver<Vec<String>> {
        self.negotiated_simulcast_tx.subscribe()
    }

    /// Returns the shared RTCP PLI/FIR keyframe request flag wired to the Publisher camera transceiver.
    pub fn keyframe_flag(&self) -> Arc<AtomicBool> {
        Arc::clone(&self.keyframe_requested)
    }

    /// Returns the dedicated RTCP PLI/FIR keyframe request flag wired to the Publisher screen-share transceiver.
    pub fn screen_keyframe_flag(&self) -> Arc<AtomicBool> {
        Arc::clone(&self.screen_keyframe_requested)
    }

    /// Returns the shared adaptive outbound video bitrate controller driven by `str0m` BWE.
    pub fn quality(&self) -> Arc<AdaptiveVideoQuality> {
        Arc::clone(&self.quality)
    }

    /// Lock-free bitmask of outbound simulcast spatial layers currently requested by LiveKit
    /// (`SubscribedQualityUpdate`), shared directly with `WebRtcVideoSender`.
    pub fn sfu_subscribed_mask(&self) -> Arc<AtomicU8> {
        Arc::clone(&self.sfu_subscribed_mask)
    }

    /// Optional active SFrame/LiveKit AES-128-GCM End-to-End Encryption cryptor.
    pub fn e2ee(&self) -> Option<conflux_media::SharedFrameCryptor> {
        self.e2ee.clone()
    }

    /// Subscribes to decrypted inbound audio/video frames arriving on the LiveKit Subscriber PC.
    pub fn subscribe_inbound_media(&self) -> broadcast::Receiver<WebRtcInboundSample> {
        self.inbound_media_tx.subscribe()
    }

    /// Returns whether the Subscriber `str0m` DTLS-SRTP PeerConnection has negotiated and connected.
    pub async fn subscriber_connected(&self) -> bool {
        self.subscriber
            .lock()
            .await
            .as_ref()
            .is_some_and(WebRtcHandle::is_connected)
    }

    /// Waits up to `timeout` for the Subscriber PeerConnection to finish ICE+DTLS connection
    /// (which makes LiveKit transition the participant to `ACTIVE` and fire `participant_joined`
    /// BEFORE local tracks are published, matching official LiveKit JS SDK `subscriber_primary`).
    pub async fn wait_until_subscriber_connected(&self, timeout: std::time::Duration) -> bool {
        let deadline = tokio::time::Instant::now() + timeout;
        loop {
            if self.subscriber_connected().await {
                return true;
            }
            if tokio::time::Instant::now() >= deadline {
                return false;
            }
            tokio::time::sleep(std::time::Duration::from_millis(25)).await;
        }
    }

    /// Returns whether the Subscriber `str0m` PeerConnection has been initialized from a LiveKit Offer.
    pub async fn has_subscriber(&self) -> bool {
        self.subscriber.lock().await.is_some()
    }

    /// Returns `(connected, rx_audio_samples, rx_video_samples)` for the Subscriber PeerConnection.
    pub async fn subscriber_stats(&self) -> (bool, u64, u64) {
        self.subscriber
            .lock()
            .await
            .as_ref()
            .map(|h| (h.is_connected(), h.rx_audio_count(), h.rx_video_count()))
            .unwrap_or((false, 0, 0))
    }

    /// Returns `(connected, tx_audio_samples, tx_video_samples)` for the Publisher PeerConnection.
    pub async fn publisher_stats(&self) -> (bool, u64, u64) {
        self.publisher
            .lock()
            .await
            .as_ref()
            .map(|h| (h.is_connected(), h.tx_audio_count(), h.tx_video_count()))
            .unwrap_or((false, 0, 0))
    }

    /// Returns the live `can_publish` permission (updated on mid-call promotion/demotion).
    pub fn can_publish_now(&self) -> bool {
        self.can_publish_live.load(Ordering::Acquire)
    }

    /// Updates the live `can_publish` permission when LiveKit broadcasts a permission change.
    pub fn set_can_publish(&self, can_publish: bool) {
        self.can_publish_live.store(can_publish, Ordering::Release);
    }

    /// Returns the permanent `ResilientOutboundPump` sender unconditionally (even for initially
    /// subscribe-only participants) so mid-call `can_publish: false -> true` promotion seamlessly
    /// activates outbound Mic/Camera/ScreenShare over the existing UI media bridge.
    pub fn outbound_bridge_tx(&self) -> mpsc::Sender<WebRtcOutboundSample> {
        self.outbound_pump.bridge_tx()
    }

    /// Returns a permanent lock-free outbound channel bridged via [`ResilientOutboundPump`]
    /// so Publisher PeerConnection rebuilds never disrupt local GStreamer pipelines.
    pub async fn publisher_outbound_tx(&self) -> Option<mpsc::Sender<WebRtcOutboundSample>> {
        if self.publisher.lock().await.is_some() {
            Some(self.outbound_pump.bridge_tx())
        } else {
            None
        }
    }
}
