//! Shared LiveKit [`ConferenceMediaBridge`] orchestration reused by BBB 4.0 (`bbb_backend`),
//! standalone LiveKit Meet (`livekit_backend`), and MatrixRTC (`matrix_backend`).
//!
//! Unifies speaker-key resolution, server-side track mute/unpublish handling, screenshare video+audio
//! lifecycle, `UpdateTrackSettings` viewport forwarding, reconnect recovery, and the 2s ICE/UDP
//! watchdog — eliminating ~350 lines of duplicated async tasks and ensuring uniform `Lagged`/`Closed`
//! error handling across all three LiveKit-backed protocols.

use super::LiveKitSession;
use crate::protocol::{
    ConferenceEvent, ConferenceMediaBridge, ConferenceState, CoreError, CoreResult,
    ScreenAudioMode, WEBRTC_CMD_CHANNEL_CAPACITY, WebRtcMediaCommand,
};
use async_trait::async_trait;
use conflux_livekit::LiveKitEvent;
use std::sync::Arc;
use tokio::sync::{broadcast, mpsc};
use tracing::{info, warn};

/// Protocol-specific hooks injected into [`spawn_livekit_media_bridge`].
#[async_trait]
pub(crate) trait LiveKitBridgeHooks: Send + Sync + 'static {
    /// Human-readable protocol prefix for logs & user-facing reconnect banners.
    fn label(&self) -> &'static str;

    /// Normalizes a resolved LiveKit speaker display name / identity into the protocol's roster key.
    fn normalize_speaker_key(&self, raw: String) -> String {
        raw
    }

    /// Whether `events_task` should forward `Reconnecting` / `Disconnected` lifecycle events to
    /// `events_tx`. Set to `false` when the backend's own `join()` event loop already owns them
    /// (e.g. standalone `LiveKitBackend`), preventing duplicate errors and false disconnect banners.
    fn forward_lifecycle_events(&self) -> bool {
        true
    }

    /// Whether a `LiveKitEvent::Disconnected` event should transition the conference to `Failed`
    /// (`true` for MatrixRTC) rather than emitting a non-fatal `ConferenceEvent::Error`.
    fn disconnect_is_fatal(&self) -> bool {
        false
    }

    /// Track name used when publishing local screen-share video & audio tracks.
    fn screen_stream_name(&self) -> &str {
        "screenshare"
    }

    fn screen_audio_name(&self) -> String {
        format!("{}_audio", self.screen_stream_name())
    }

    /// Invoked after `session.set_mic_muted(muted)` (e.g. BBB 4.0 GraphQL `userSetMuted`).
    async fn on_mic_muted(&self, _muted: bool) {}

    /// Invoked after `session.set_camera_active(active)` (e.g. BBB 4.0 `cameraBroadcastStart/Stop`).
    async fn on_camera_active(&self, _active: bool) {}

    /// Invoked right before publishing a local screenshare track (e.g. BBB 4.0 auto-presenter).
    async fn before_screenshare_start(&self) {}

    /// Protocol-native screen-share capture/encode FPS matching the official client default.
    fn screenshare_fps(&self) -> u32 {
        15
    }

    /// Invoked when a remote LiveKit participant's metadata or track mute state updates
    /// (used by MatrixRTC to mirror LiveKit mic mute/unmute into the Matrix roster).
    async fn on_remote_participant_updated(
        &self,
        _participant: &conflux_livekit::LiveKitParticipant,
        _events_tx: &broadcast::Sender<ConferenceEvent>,
    ) {
    }

    /// Invoked when a remote LiveKit participant disconnects (used by MatrixRTC to clear
    /// cached LiveKit media flags while the user may remain in the Matrix room).
    async fn on_remote_participant_left(
        &self,
        _sid: &str,
        _events_tx: &broadcast::Sender<ConferenceEvent>,
    ) {
    }

    /// Invoked when the bridge exits via `Close` or channel drop.
    async fn on_bridge_closed(&self) {}
}

/// Configuration for [`spawn_livekit_media_bridge`].
pub(crate) struct LiveKitBridgeConfig<H: LiveKitBridgeHooks> {
    pub(crate) session: Arc<LiveKitSession>,
    /// Event receiver subscribed BEFORE `publish_audio_and_video` (subscription-ordering invariant).
    pub(crate) lk_events: broadcast::Receiver<LiveKitEvent>,
    pub(crate) events_tx: broadcast::Sender<ConferenceEvent>,
    pub(crate) hooks: H,
}

/// Spawns the unified LiveKit event + command/watchdog tasks and returns the ready
/// [`ConferenceMediaBridge`] together with the two background task handles.
pub(crate) async fn spawn_livekit_media_bridge<H: LiveKitBridgeHooks>(
    cfg: LiveKitBridgeConfig<H>,
) -> CoreResult<(ConferenceMediaBridge, Vec<tokio::task::JoinHandle<()>>)> {
    let LiveKitBridgeConfig {
        session,
        mut lk_events,
        events_tx,
        hooks,
    } = cfg;
    let label = hooks.label();
    let outbound_tx = match session.publisher_outbound_tx().await {
        Some(tx) => tx,
        None if !session.join_info.can_publish => {
            // Subscribe-only LiveKit token: keep the permanent `ResilientOutboundPump` channel
            // open so a mid-call `can_publish: false -> true` permission promotion activates
            // outbound Mic/Camera/ScreenShare immediately without re-bridging the UI.
            session.outbound_bridge_tx()
        }
        None => {
            return Err(CoreError::Media(format!(
                "{label} publisher outbound_tx missing"
            )));
        }
    };
    let inbound_rx = session.subscribe_inbound_media();
    let keyframe_requested = session.keyframe_flag();
    let screen_keyframe_requested = session.screen_keyframe_flag();
    let quality = session.quality();
    let negotiated_video_codec = session.negotiated_video_codec_rx();
    let negotiated_simulcast_rids = session.negotiated_simulcast_rids_rx();
    let sfu_subscribed_simulcast_mask = session.sfu_subscribed_mask();
    let e2ee = session.e2ee();

    let (speakers_tx, speakers_rx) = broadcast::channel::<Vec<(String, f32)>>(32);
    let (cmd_tx, mut cmd_rx) = mpsc::channel::<WebRtcMediaCommand>(WEBRTC_CMD_CHANNEL_CAPACITY);
    let hooks = Arc::new(hooks);

    let ev_events_tx = events_tx.clone();
    let ev_cmd_tx = cmd_tx.downgrade();
    let ev_session = Arc::downgrade(&session);
    let ev_hooks = Arc::clone(&hooks);
    // Forward `LiveKitEvent::Reconnected` from the pre-publish `lk_events` receiver into
    // `ctrl_task` so startup reconnects during `publish_audio_and_video` are never missed.
    let (reconnected_tx, mut reconnected_rx) = mpsc::channel::<bool>(8);

    let events_task = tokio::spawn(async move {
        loop {
            let ev = match lk_events.recv().await {
                Ok(ev) => ev,
                Err(broadcast::error::RecvError::Lagged(skipped)) => {
                    warn!(skipped, protocol = label, "LiveKit event receiver lagged");
                    continue;
                }
                Err(broadcast::error::RecvError::Closed) => break,
            };
            match ev {
                LiveKitEvent::SpeakersChanged(speakers) => {
                    let resolved = if let Some(sess) = ev_session.upgrade() {
                        let mut out = Vec::with_capacity(speakers.len());
                        for (sid, lvl) in speakers {
                            let raw = sess.resolve_speaker_key(&sid).await;
                            out.push((ev_hooks.normalize_speaker_key(raw), lvl));
                        }
                        out
                    } else {
                        speakers
                    };
                    let _ = speakers_tx.send(resolved);
                }
                LiveKitEvent::TrackMuted { sid, muted } => {
                    if let Some(sess) = ev_session.upgrade() {
                        if sess.is_local_audio_sid(&sid).await {
                            let _ = ev_events_tx.send(ConferenceEvent::LocalAudioMuted(muted));
                        } else if muted && sess.is_local_screen_sid(&sid).await {
                            warn!(%sid, protocol = label, "LiveKit server muted active screen share track");
                            if let Some(tx) = ev_cmd_tx.upgrade() {
                                let _ = tx
                                    .send(WebRtcMediaCommand::SetScreenShareActive {
                                        active: false,
                                        width: 0,
                                        height: 0,
                                        has_audio: false,
                                    })
                                    .await;
                            }
                            let _ = ev_events_tx.send(ConferenceEvent::ScreenShareStopped {
                                presenter_id: String::new(),
                            });
                        }
                    }
                }
                LiveKitEvent::TrackUnpublished { sid } => {
                    if let Some(sess) = ev_session.upgrade()
                        && sess.is_local_screen_sid(&sid).await
                    {
                        warn!(%sid, protocol = label, "LiveKit server unpublished active screen share track");
                        sess.clear_cached_screenshare().await;
                        if let Some(tx) = ev_cmd_tx.upgrade() {
                            let _ = tx
                                .send(WebRtcMediaCommand::SetScreenShareActive {
                                    active: false,
                                    width: 0,
                                    height: 0,
                                    has_audio: false,
                                })
                                .await;
                        }
                        let _ = ev_events_tx.send(ConferenceEvent::ScreenShareStopped {
                            presenter_id: String::new(),
                        });
                    }
                }
                LiveKitEvent::ParticipantUpdated(p) => {
                    ev_hooks
                        .on_remote_participant_updated(&p, &ev_events_tx)
                        .await;
                }
                LiveKitEvent::ParticipantLeft { sid } => {
                    ev_hooks
                        .on_remote_participant_left(&sid, &ev_events_tx)
                        .await;
                }
                LiveKitEvent::Reconnecting { attempt } if ev_hooks.forward_lifecycle_events() => {
                    let _ = ev_events_tx.send(ConferenceEvent::Error(format!(
                        "Reconnecting LiveKit ({label}, attempt {attempt})…"
                    )));
                }
                LiveKitEvent::Reconnected { full_rejoin } => {
                    let _ = reconnected_tx.try_send(full_rejoin);
                }
                LiveKitEvent::Disconnected { reason }
                    if ev_hooks.forward_lifecycle_events()
                        && !is_clean_disconnect_reason(&reason) =>
                {
                    if ev_hooks.disconnect_is_fatal() {
                        let _ = ev_events_tx.send(ConferenceEvent::StateChanged(
                            ConferenceState::Failed(format!(
                                "{label} media disconnected: {reason}"
                            )),
                        ));
                    } else {
                        let _ = ev_events_tx.send(ConferenceEvent::Error(format!(
                            "{label} media disconnected: {reason}"
                        )));
                    }
                }
                _ => {}
            }
        }
    });

    let ctrl_events_tx = events_tx;
    let ctrl_hooks = Arc::clone(&hooks);
    let ctrl_task = tokio::spawn(async move {
        let mut sharing_active = false;
        let mut sharing_audio_active = false;
        let mut backoff = crate::resilience::ReconnectBackoff::new(1, 6);
        let mut watchdog = tokio::time::interval(std::time::Duration::from_secs(2));
        watchdog.set_missed_tick_behavior(tokio::time::MissedTickBehavior::Delay);
        watchdog.tick().await;
        let mut health_closed = false;

        loop {
            tokio::select! {
                maybe_cmd = cmd_rx.recv() => {
                    let Some(cmd) = maybe_cmd else {
                        break;
                    };
                    match cmd {
                        WebRtcMediaCommand::SetMicMuted(muted) => {
                            session.set_mic_muted(muted).await;
                            ctrl_hooks.on_mic_muted(muted).await;
                        }
                        WebRtcMediaCommand::SetCameraActive { active, .. } => {
                            session.set_camera_active(active).await;
                            ctrl_hooks.on_camera_active(active).await;
                        }
                        WebRtcMediaCommand::SetScreenShareActive {
                            active,
                            width,
                            height,
                            has_audio,
                        } => {
                            if active && !sharing_active {
                                ctrl_hooks.before_screenshare_start().await;
                                let ss_name = ctrl_hooks.screen_stream_name();
                                match session
                                    .publish_screenshare_on_existing_publisher(
                                        ss_name,
                                        width.max(1280),
                                        height.max(720),
                                    )
                                    .await
                                {
                                    Ok(_) => {
                                        let mut published_audio = false;
                                        if has_audio {
                                            let sa_name = ctrl_hooks.screen_audio_name();
                                            match session
                                                .publish_screenshare_audio_on_existing_publisher(&sa_name)
                                                .await
                                            {
                                                Ok(_) => {
                                                    sharing_audio_active = true;
                                                    published_audio = true;
                                                }
                                                Err(e) => {
                                                    warn!(
                                                        error = %e,
                                                        protocol = label,
                                                        "Failed to publish LiveKit ScreenShareAudio; continuing video-only"
                                                    );
                                                }
                                            }
                                        }
                                        sharing_active = true;
                                        info!(
                                            protocol = label,
                                            has_audio = published_audio,
                                            "Started LiveKit ScreenShare track"
                                        );
                                    }
                                    Err(e) => {
                                        warn!(error = %e, protocol = label, "Failed to publish LiveKit ScreenShare track");
                                        let _ = ctrl_events_tx.send(
                                            ConferenceEvent::ScreenShareFailed {
                                                reason: e.to_string(),
                                            },
                                        );
                                    }
                                }
                            } else if active && sharing_active {
                                if has_audio && !sharing_audio_active {
                                    let sa_name = ctrl_hooks.screen_audio_name();
                                    match session
                                        .publish_screenshare_audio_on_existing_publisher(&sa_name)
                                        .await
                                    {
                                        Ok(_) => {
                                            sharing_audio_active = true;
                                        }
                                        Err(e) => {
                                            warn!(
                                                error = %e,
                                                protocol = label,
                                                "Failed to enable mid-share LiveKit ScreenShareAudio"
                                            );
                                        }
                                    }
                                } else if !has_audio && sharing_audio_active {
                                    session.stop_screenshare_audio().await;
                                    sharing_audio_active = false;
                                }
                            } else if !active {
                                if sharing_active {
                                    session.stop_screenshare_video().await;
                                    session.mark_screenshare_stopped().await;
                                    sharing_active = false;
                                }
                                if sharing_audio_active {
                                    session.stop_screenshare_audio().await;
                                    sharing_audio_active = false;
                                }
                            }
                        }
                        WebRtcMediaCommand::SetRemoteVideoViewport {
                            mid,
                            width,
                            height,
                            visible,
                            priority,
                        } => {
                            if let Err(e) = session
                                .set_remote_video_viewport(&mid, width, height, visible, priority)
                                .await
                            {
                                tracing::debug!(
                                    error = %e,
                                    %mid,
                                    protocol = label,
                                    "LiveKit UpdateTrackSettings failed"
                                );
                            }
                        }
                        WebRtcMediaCommand::Close => {
                            break;
                        }
                    }
                }
                maybe_reconn = reconnected_rx.recv(), if !health_closed => {
                    match maybe_reconn {
                        Some(full_rejoin) => {
                            if session.join_info.can_publish
                                && (full_rejoin
                                    || session.publisher_needs_recovery_after_ws_reconnect().await)
                            {
                                let _ = ctrl_events_tx.send(ConferenceEvent::Error(format!(
                                    "Connection dropped — reconnecting {label} media…"
                                )));
                                match session.rebuild_publisher_media("LiveKit WS reconnected").await {
                                    Ok(_) => {
                                        backoff.record_success();
                                        let _ = ctrl_events_tx.send(ConferenceEvent::StateChanged(
                                            ConferenceState::Connected,
                                        ));
                                    }
                                    Err(e) => {
                                        backoff.record_failure();
                                        warn!(
                                            error = %e,
                                            protocol = label,
                                            "LiveKit publisher rebuild failed; watchdog will retry"
                                        );
                                    }
                                }
                            } else {
                                session.request_keyframes().await;
                                let _ = ctrl_events_tx.send(ConferenceEvent::StateChanged(
                                    ConferenceState::Connected,
                                ));
                            }
                        }
                        None => {
                            health_closed = true;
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
                        let _ = ctrl_events_tx.send(ConferenceEvent::Error(format!(
                            "Connection dropped — reconnecting {label} media…"
                        )));
                        if session.rebuild_publisher_media(reason).await.is_ok() {
                            backoff.record_success();
                            let _ = ctrl_events_tx.send(ConferenceEvent::StateChanged(
                                ConferenceState::Connected,
                            ));
                        } else {
                            backoff.record_failure();
                        }
                    }
                }
            }
        }
        ctrl_hooks.on_bridge_closed().await;
        session.close().await;
    });

    let screenshare_fps = hooks.screenshare_fps();
    let bridge = ConferenceMediaBridge {
        outbound_tx,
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
        screen_audio_mode: ScreenAudioMode::DedicatedTrack,
        screenshare_fps,
        e2ee,
    };
    Ok((bridge, vec![events_task, ctrl_task]))
}

/// Returns `true` when a LiveKit disconnect reason represents a graceful/clean shutdown rather
/// than an unexpected media drop, avoiding spurious error banners on normal Leave.
pub(crate) fn is_clean_disconnect_reason(reason: &str) -> bool {
    let r = reason.trim();
    r.is_empty() || r.eq_ignore_ascii_case("client_initiated") || r.eq_ignore_ascii_case("left")
}

#[cfg(test)]
mod tests {
    use super::is_clean_disconnect_reason;

    #[test]
    fn clean_disconnect_reasons_are_filtered_from_error_banners() {
        assert!(is_clean_disconnect_reason(""));
        assert!(is_clean_disconnect_reason("  "));
        assert!(is_clean_disconnect_reason("client_initiated"));
        assert!(is_clean_disconnect_reason("CLIENT_INITIATED"));
        assert!(is_clean_disconnect_reason("left"));
        assert!(!is_clean_disconnect_reason("server_shutdown"));
        assert!(!is_clean_disconnect_reason("websocket closed unexpectedly"));
    }
}
