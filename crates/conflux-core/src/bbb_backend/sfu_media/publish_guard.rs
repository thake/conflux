use super::*;

/// Fetches fresh BBB 3.0 TURN/ICE servers before opening a new outbound PeerConnection, falling
/// back to the startup list when the refresh returns none.
pub(super) async fn refresh_turn_servers(
    bbb_client: &conflux_bbb::BbbClient,
    fallback: &[conflux_media::TurnServerConfig],
) -> Vec<conflux_media::TurnServerConfig> {
    let fresh: Vec<conflux_media::TurnServerConfig> = bbb_client
        .fetch_turn_servers()
        .await
        .into_iter()
        .filter_map(|(url, user, pass)| {
            conflux_media::TurnServerConfig::parse_ice_url(&url, &user, &pass)
        })
        .collect();
    if fresh.is_empty() {
        fallback.to_vec()
    } else {
        fresh
    }
}

/// RAII drop guard ensuring that even if `sfu_ctrl_task` is aborted immediately by
/// `BbbBackend::leave()` or `Drop` (before reaching the post-loop cleanup block),
/// every child task is aborted and every SFU WebSocket + `str0m` peer is closed.
pub(super) struct SfuAbortGuard {
    pub(super) sfu_closed: Arc<std::sync::atomic::AtomicBool>,
    pub(super) fixed_tasks: Vec<tokio::task::JoinHandle<()>>,
    pub(super) cam_announce_task: Option<tokio::task::JoinHandle<()>>,
    pub(super) screen_watch_task: Option<tokio::task::JoinHandle<()>>,
    pub(super) audio_sfu_opt: Option<BbbSfuClient>,
    pub(super) audio_peer_opt: Option<WebRtcHandle>,
    pub(super) audio_rx_task: Option<tokio::task::JoinHandle<()>>,
    pub(super) audio_sfu_watch: Option<tokio::task::JoinHandle<()>>,
    pub(super) active_cam_sfu: Option<(String, Arc<BbbSfuClient>, WebRtcHandle)>,
    pub(super) active_screen_sfu: Option<(BbbSfuClient, WebRtcHandle)>,
    pub(super) shared_video_sfu: SharedVideoSfuSlot,
    pub(super) remote_cam_handles: RemoteCamMap,
    pub(super) remote_screen_handle: RemoteScreenSlot,
}

impl Drop for SfuAbortGuard {
    fn drop(&mut self) {
        self.sfu_closed
            .store(true, std::sync::atomic::Ordering::Release);
        for t in self.fixed_tasks.drain(..) {
            t.abort();
        }
        if let Some(h) = self.cam_announce_task.take() {
            h.abort();
        }
        if let Some(h) = self.screen_watch_task.take() {
            h.abort();
        }
        if let Some(h) = self.audio_rx_task.take() {
            h.abort();
        }
        if let Some(h) = self.audio_sfu_watch.take() {
            h.abort();
        }
        if let Some((sfu, handle)) = self.active_screen_sfu.take() {
            handle.stop();
            sfu.close();
        }
        if let Some((_, _sfu, handle)) = self.active_cam_sfu.take() {
            handle.stop();
        }
        if let Ok(mut g) = self.remote_screen_handle.lock()
            && let Some((sfu, peer, fwd_task)) = g.take()
        {
            fwd_task.abort();
            peer.stop();
            sfu.close();
        }
        if let Ok(mut map) = self.remote_cam_handles.lock() {
            for (_, (_sfu, peer)) in map.drain() {
                peer.stop();
            }
        }
        self.shared_video_sfu.take_and_close();
        if let Some(peer) = self.audio_peer_opt.take() {
            peer.stop();
        }
        if let Some(sfu) = self.audio_sfu_opt.take() {
            sfu.close();
        }
    }
}
