use super::*;
use crate::livekit_session::bridge::{
    LiveKitBridgeConfig, LiveKitBridgeHooks, spawn_livekit_media_bridge,
};
use std::sync::atomic::{AtomicBool, Ordering};

struct BbbLiveKitHooks {
    bbb_client: conflux_bbb::BbbClient,
    self_uid: String,
    cam_stream_name: String,
    screen_stream_name: String,
    cam_announced: AtomicBool,
}

#[async_trait]
impl LiveKitBridgeHooks for BbbLiveKitHooks {
    fn label(&self) -> &'static str {
        "BBB 4.0 LiveKit"
    }

    fn screen_stream_name(&self) -> &str {
        &self.screen_stream_name
    }

    fn screenshare_fps(&self) -> u32 {
        // Official BBB 4.0 `settings.yml`: `public.media.livekit.screenshare.constraints.video.frameRate` (`ideal: 15, max: 15`).
        15
    }

    async fn on_mic_muted(&self, muted: bool) {
        // Wait briefly for BBB Akka to process `UserJoinedVoiceConf` before sending
        // `userSetMuted`, preventing dropped startup unmutes.
        let _ = self
            .bbb_client
            .wait_for_voice_joined(std::time::Duration::from_secs(2))
            .await;
        let _ = self.bbb_client.set_audio_muted(muted).await;
    }

    async fn on_camera_active(&self, active: bool) {
        if active && !self.cam_announced.swap(true, Ordering::AcqRel) {
            if let Err(e) = self
                .bbb_client
                .camera_broadcast_start(&self.cam_stream_name, "camera", false)
                .await
            {
                warn!(error = %e, "BBB 4.0 LiveKit camera_broadcast_start failed");
                self.cam_announced.store(false, Ordering::Release);
            }
        } else if !active
            && self.cam_announced.swap(false, Ordering::AcqRel)
            && let Err(e) = self
                .bbb_client
                .camera_broadcast_stop(&self.cam_stream_name)
                .await
        {
            warn!(error = %e, "BBB 4.0 LiveKit camera_broadcast_stop failed");
        }
    }

    async fn before_screenshare_start(&self) {
        if self.bbb_client.is_moderator().await && !self.bbb_client.is_presenter().await {
            let _ = self.bbb_client.set_presenter(&self.self_uid).await;
            // Allow akka-bbb-apps to apply presenter rights before LiveKit's `track_published`
            // webhook triggers `getScreenBroadcastPermission`.
            tokio::time::sleep(std::time::Duration::from_millis(250)).await;
        }
    }

    async fn on_bridge_closed(&self) {
        if self.cam_announced.swap(false, Ordering::AcqRel) {
            let _ = self
                .bbb_client
                .camera_broadcast_stop(&self.cam_stream_name)
                .await;
        }
    }
}

impl BbbBackend {
    pub(super) async fn start_livekit_media_bridge(
        &self,
        bind_addr: SocketAddr,
        mode: WebRtcMediaMode,
    ) -> CoreResult<ConferenceMediaBridge> {
        let session = self.connect_livekit_inner(bind_addr, mode).await?;
        // Subscribe BEFORE awaiting subscriber ICE+DTLS or media publish so startup
        // reconnect/track events are never missed (subscription ordering invariant).
        let lk_events = session.client.subscribe();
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

        let (bridge, handles) = spawn_livekit_media_bridge(LiveKitBridgeConfig {
            session: Arc::new(session),
            lk_events,
            events_tx: self.events_tx.clone(),
            hooks: BbbLiveKitHooks {
                bbb_client: self.client.clone(),
                self_uid,
                cam_stream_name,
                screen_stream_name,
                cam_announced: AtomicBool::new(false),
            },
        })
        .await?;

        self.register_media_cmd_tx(&bridge.cmd_tx);
        if let Ok(mut tasks) = self.media_tasks.lock() {
            tasks.retain(|h| !h.is_finished());
            tasks.extend(handles);
        }
        Ok(bridge)
    }
}

pub(super) struct BbbWhiteboardAdapter {
    pub(super) client: BbbClient,
}

#[async_trait]
impl WhiteboardController for BbbWhiteboardAdapter {
    async fn submit_annotation(&self, page_id: &str, shape: WhiteboardShape) -> CoreResult<()> {
        let bbb_shape = BbbWhiteboardShape {
            id: shape.id,
            color: BbbColor {
                r: shape.color.r,
                g: shape.color.g,
                b: shape.color.b,
                a: shape.color.a,
            },
            stroke_width: shape.stroke_width,
            kind: match shape.kind {
                WhiteboardShapeKind::Line { x1, y1, x2, y2 } => {
                    BbbWhiteboardShapeKind::Line { x1, y1, x2, y2 }
                }
                WhiteboardShapeKind::Rectangle { x, y, w, h } => {
                    BbbWhiteboardShapeKind::Rectangle { x, y, w, h }
                }
                WhiteboardShapeKind::Ellipse { cx, cy, rx, ry } => {
                    BbbWhiteboardShapeKind::Ellipse { cx, cy, rx, ry }
                }
                WhiteboardShapeKind::Polyline { points } => {
                    BbbWhiteboardShapeKind::Polyline { points }
                }
                WhiteboardShapeKind::Text { x, y, text } => {
                    BbbWhiteboardShapeKind::Text { x, y, text }
                }
            },
        };
        self.client
            .submit_whiteboard_annotation(page_id, &bbb_shape)
            .await
            .map_err(|e| CoreError::Protocol(e.to_string()))
    }

    async fn delete_annotations(
        &self,
        page_id: &str,
        annotation_ids: Vec<String>,
    ) -> CoreResult<()> {
        self.client
            .delete_whiteboard_annotations(page_id, annotation_ids)
            .await
            .map_err(|e| CoreError::Protocol(e.to_string()))
    }
}
