use super::*;

/// Parses the video bandwidth ceiling in bits/sec from an SDP answer (`b=TIAS:<bps>` or
/// `b=AS:<kbps>` inside the `m=video` media section, falling back to session-level lines).
/// Used to enforce server-advertised BBB 3.0 SFU screenshare caps on `screen_quality`.
pub(super) fn parse_sdp_video_bandwidth_bps(sdp: &str) -> Option<u32> {
    let mut section: Option<&str> = None;
    let mut session_cap: Option<u32> = None;
    let mut video_cap: Option<u32> = None;
    for raw_line in sdp.lines() {
        let line = raw_line.trim();
        if let Some(m) = line.strip_prefix("m=") {
            section = m.split_whitespace().next();
            continue;
        }
        let parsed = if let Some(val) = line.strip_prefix("b=TIAS:") {
            val.trim().parse::<u32>().ok().filter(|&v| v > 0)
        } else if let Some(val) = line.strip_prefix("b=AS:") {
            val.trim()
                .parse::<u32>()
                .ok()
                .filter(|&v| v > 0)
                .map(|kbps| kbps.saturating_mul(1_000))
        } else {
            None
        };
        let Some(bps) = parsed else {
            continue;
        };
        match section {
            Some("video") => {
                video_cap = Some(video_cap.map_or(bps, |cur| cur.min(bps)));
            }
            None => {
                session_cap = Some(session_cap.map_or(bps, |cur| cur.min(bps)));
            }
            _ => {}
        }
    }
    video_cap.or(session_cap)
}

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

#[cfg(test)]
mod tests {
    use super::parse_sdp_video_bandwidth_bps;

    #[test]
    fn parses_video_tias_and_as_without_audio_interference() {
        let sdp = "v=0\r\nm=audio 9 UDP/TLS/RTP/SAVPF 111\r\nb=AS:64\r\nm=video 9 UDP/TLS/RTP/SAVPF 96\r\nb=TIAS:1800000\r\nb=AS:2000\r\n";
        assert_eq!(parse_sdp_video_bandwidth_bps(sdp), Some(1_800_000));

        let sdp_as_only = "v=0\r\nm=video 9 UDP/TLS/RTP/SAVPF 96\r\nb=AS:1500\r\n";
        assert_eq!(parse_sdp_video_bandwidth_bps(sdp_as_only), Some(1_500_000));

        let sdp_audio_only = "v=0\r\nm=audio 9 UDP/TLS/RTP/SAVPF 111\r\nb=AS:64\r\n";
        assert_eq!(parse_sdp_video_bandwidth_bps(sdp_audio_only), None);
    }
}
