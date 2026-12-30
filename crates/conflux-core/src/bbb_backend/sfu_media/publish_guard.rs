use super::*;

pub(super) struct SfuCtrlCtx {
    pub(super) sfu_closed: Arc<std::sync::atomic::AtomicBool>,
    pub(super) outbound_router_task: tokio::task::JoinHandle<()>,
    pub(super) remote_cam_task: tokio::task::JoinHandle<()>,
    pub(super) audio_sfu_opt: Option<BbbSfuClient>,
    pub(super) audio_peer_opt: Option<WebRtcHandle>,
    pub(super) audio_rx_task: Option<tokio::task::JoinHandle<()>>,
    pub(super) audio_sfu_watch: Option<tokio::task::JoinHandle<()>>,
    pub(super) shared_video_sfu_ctrl: SharedVideoSfuSlot,
    pub(super) remote_cam_handles: RemoteCamMap,
    pub(super) remote_screen_handle: RemoteScreenSlot,
    pub(super) cmd_rx: mpsc::Receiver<WebRtcMediaCommand>,
    pub(super) bbb_client: conflux_bbb::BbbClient,
    pub(super) events_tx_sfu: broadcast::Sender<ConferenceEvent>,
    pub(super) cmd_tx_self: mpsc::WeakSender<WebRtcMediaCommand>,
    pub(super) audio_sfu_ws_dropped: Arc<std::sync::atomic::AtomicBool>,
    pub(super) keyframe_for_sfu: Arc<std::sync::atomic::AtomicBool>,
    pub(super) screen_keyframe_for_sfu: Arc<std::sync::atomic::AtomicBool>,
    pub(super) quality_for_sfu: Arc<conflux_media::AdaptiveVideoQuality>,
    pub(super) screen_quality_for_sfu: Arc<conflux_media::AdaptiveVideoQuality>,
    pub(super) ws_sfu_url: String,
    pub(super) token: String,
    pub(super) cookie: Option<String>,
    pub(super) bind_addr: SocketAddr,
    pub(super) stun_servers_for_sfu: Vec<SocketAddr>,
    pub(super) turn_servers_for_sfu: Vec<conflux_media::TurnServerConfig>,
    pub(super) outbound_sinks_tx: tokio::sync::watch::Sender<SfuOutboundSinks>,
    pub(super) inbound_tx: broadcast::Sender<conflux_media::webrtc::WebRtcInboundSample>,
    pub(super) local_sharing_screen: Arc<std::sync::atomic::AtomicBool>,
    pub(super) local_sharing_tx: tokio::sync::watch::Sender<LocalShareSignal>,
    pub(super) session_cam_stream_name: String,
    pub(super) self_uid: String,
    pub(super) viewport_bus: Option<ViewportVisibilityBus>,
    pub(super) codec_tx: tokio::sync::watch::Sender<conflux_media::VideoCodec>,
}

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

/// Resolves `stun:` / `stuns:` URLs returned by BBB `/bigbluebutton/api/stuns` into socket
/// addresses (up to 2 IPv4/IPv6 endpoints per server, deduplicated).
pub(super) async fn resolve_bbb_stun_urls(urls: &[String]) -> Vec<SocketAddr> {
    let mut out = Vec::new();
    for raw in urls {
        let trimmed = raw.trim();
        let lower_prefix = trimmed.get(..6).map(str::to_ascii_lowercase);
        let rest = if lower_prefix.as_deref() == Some("stuns:") {
            &trimmed[6..]
        } else if trimmed
            .get(..5)
            .is_some_and(|p| p.eq_ignore_ascii_case("stun:"))
        {
            &trimmed[5..]
        } else {
            trimmed
        };
        let rest = rest.strip_prefix("//").unwrap_or(rest);
        let host_port = rest.split(['?', '/']).next().unwrap_or("");
        let (host, port) = if let Some(after_lb) = host_port.strip_prefix('[') {
            if let Some((h, tail)) = after_lb.split_once(']') {
                let p = tail
                    .strip_prefix(':')
                    .and_then(|s| s.parse::<u16>().ok())
                    .unwrap_or(3478);
                (h, p)
            } else {
                continue;
            }
        } else if host_port.matches(':').count() == 1
            && let Some((h, p_str)) = host_port.rsplit_once(':')
            && let Ok(p) = p_str.parse::<u16>()
        {
            (h, p)
        } else if !host_port.is_empty() {
            (host_port, 3478)
        } else {
            continue;
        };
        if let Ok(Ok(addrs)) = tokio::time::timeout(
            std::time::Duration::from_secs(3),
            tokio::net::lookup_host((host, port)),
        )
        .await
        {
            for addr in addrs.take(2) {
                if !out.contains(&addr) {
                    out.push(addr);
                }
            }
        }
    }
    out
}

/// Fetches and resolves both STUN and TURN servers from BBB `/bigbluebutton/api/stuns`.
pub(in crate::bbb_backend) async fn fetch_bbb_ice_servers(
    bbb_client: &conflux_bbb::BbbClient,
) -> (Vec<SocketAddr>, Vec<conflux_media::TurnServerConfig>) {
    let (stun_urls, raw_turns) = bbb_client.fetch_ice_servers().await;
    let stun_servers = resolve_bbb_stun_urls(&stun_urls).await;
    let turn_servers = raw_turns
        .into_iter()
        .filter_map(|(url, user, pass)| {
            conflux_media::TurnServerConfig::parse_ice_url(&url, &user, &pass)
        })
        .collect();
    (stun_servers, turn_servers)
}

/// Fetches fresh BBB 3.0 STUN + TURN/ICE servers before opening a new outbound PeerConnection,
/// falling back to the startup lists when a refresh returns none.
pub(super) async fn refresh_ice_servers(
    bbb_client: &conflux_bbb::BbbClient,
    fallback_stun: &[SocketAddr],
    fallback_turn: &[conflux_media::TurnServerConfig],
) -> (Vec<SocketAddr>, Vec<conflux_media::TurnServerConfig>) {
    let (fresh_stun, fresh_turn) = fetch_bbb_ice_servers(bbb_client).await;
    let stuns = if fresh_stun.is_empty() {
        fallback_stun.to_vec()
    } else {
        fresh_stun
    };
    let turns = if fresh_turn.is_empty() {
        fallback_turn.to_vec()
    } else {
        fresh_turn
    };
    (stuns, turns)
}

/// Watches an active BBB 3.0 SFU outbound screen-share session for 3s health telemetry and
/// server-initiated interruptions (`StopSharing` / `PlayStop` / `Disconnected`).
#[allow(clippy::too_many_arguments)]
pub(super) fn spawn_screen_watch_task(
    mut ss_ev: broadcast::Receiver<SfuEvent>,
    ss_connected: Arc<std::sync::atomic::AtomicBool>,
    ss_tx_frames: Arc<std::sync::atomic::AtomicU64>,
    ss_cmd_tx: mpsc::WeakSender<WebRtcMediaCommand>,
    ss_events_tx: broadcast::Sender<ConferenceEvent>,
    ss_uid: String,
    ss_interrupted: Arc<std::sync::atomic::AtomicBool>,
    try_audio: bool,
) -> tokio::task::JoinHandle<()> {
    tokio::spawn(async move {
        let health_fut = tokio::time::sleep(std::time::Duration::from_secs(3));
        tokio::pin!(health_fut);
        let mut health_logged = false;
        loop {
            tokio::select! {
                _ = &mut health_fut, if !health_logged => {
                    health_logged = true;
                    info!(
                        dtls_connected = ss_connected.load(std::sync::atomic::Ordering::Relaxed),
                        tx_video_frames = ss_tx_frames.load(std::sync::atomic::Ordering::Relaxed),
                        has_audio = try_audio,
                        "BBB 3.0 SFU outbound screen share 3s health check"
                    );
                }
                res = ss_ev.recv() => {
                    match res {
                        Ok(SfuEvent::StopSharing { .. })
                        | Ok(SfuEvent::PlayStop { .. })
                        | Ok(SfuEvent::Disconnected { .. }) => {
                            warn!("BBB 3.0 SFU outbound screen share interrupted by server");
                            ss_interrupted.store(
                                true,
                                std::sync::atomic::Ordering::Release,
                            );
                            if let Some(tx) = ss_cmd_tx.upgrade() {
                                let _ = tx
                                    .send(WebRtcMediaCommand::SetScreenShareActive {
                                        active: false,
                                        width: 0,
                                        height: 0,
                                        has_audio: false,
                                    })
                                    .await;
                            }
                            let _ = ss_events_tx.send(
                                ConferenceEvent::ScreenShareStopped {
                                    presenter_id: ss_uid,
                                },
                            );
                            break;
                        }
                        Ok(SfuEvent::Error { code, reason, .. }) => {
                            warn!(code, %reason, "BBB 3.0 SFU outbound screen share error");
                        }
                        Err(broadcast::error::RecvError::Lagged(skipped)) => {
                            warn!(skipped, "BBB 3.0 SFU screen share watcher lagged");
                        }
                        Err(broadcast::error::RecvError::Closed) => break,
                        _ => {}
                    }
                }
            }
        }
    })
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
            for (_, (_sfu, peer, fwd_task)) in map.drain() {
                fwd_task.abort();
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

/// Concurrently tears down all active BBB 3.0 SFU outbound/inbound streams so `stop_media`,
/// `camera_broadcast_stop`, and `WebRtcHandle::stop_graceful` finish within the graceful
/// leave window instead of timing out sequentially.
pub(super) async fn teardown_sfu_ctrl_gracefully(
    guard: &mut SfuAbortGuard,
    bbb_client: &conflux_bbb::BbbClient,
    local_sharing_screen: &std::sync::atomic::AtomicBool,
    local_sharing_tx: &tokio::sync::watch::Sender<LocalShareSignal>,
    outbound_sinks_tx: &tokio::sync::watch::Sender<SfuOutboundSinks>,
) {
    guard
        .sfu_closed
        .store(true, std::sync::atomic::Ordering::Release);
    for h in guard.fixed_tasks.drain(..) {
        h.abort();
    }
    if let Some(h) = guard.cam_announce_task.take() {
        h.abort();
    }
    if let Some(h) = guard.screen_watch_task.take() {
        h.abort();
    }
    if let Some(h) = guard.audio_rx_task.take() {
        h.abort();
    }
    if let Some(h) = guard.audio_sfu_watch.take() {
        h.abort();
    }
    outbound_sinks_tx.send_modify(|s| {
        s.audio = None;
        s.cam = None;
        s.screen = None;
        s.screen_has_audio = false;
    });

    let active_screen = guard.active_screen_sfu.take();
    let active_cam = guard.active_cam_sfu.take();
    let taken_screen = guard
        .remote_screen_handle
        .lock()
        .ok()
        .and_then(|mut g| g.take());
    let drained_cams: Vec<_> = guard
        .remote_cam_handles
        .lock()
        .map(|mut m| m.drain().collect())
        .unwrap_or_default();
    let audio_peer = guard.audio_peer_opt.take();
    let audio_sfu = guard.audio_sfu_opt.take();

    let screen_fut = async {
        if let Some((ss_sfu, handle)) = active_screen {
            local_sharing_screen.store(false, std::sync::atomic::Ordering::Release);
            let _ = local_sharing_tx.send(LocalShareSignal::Idle {
                check_remote: false,
            });
            handle.stop_graceful().await;
            let _ = ss_sfu
                .stop_media(SfuMediaType::Screenshare, SfuRole::Send, None)
                .await;
            ss_sfu.close();
        }
    };
    let cam_fut = async {
        if let Some((active_cam_name, cam_sfu, handle)) = active_cam {
            handle.stop_graceful().await;
            let (_, _) = tokio::join!(
                cam_sfu.stop_media(SfuMediaType::Video, SfuRole::Share, Some(&active_cam_name)),
                bbb_client.camera_broadcast_stop(&active_cam_name),
            );
        }
    };
    let remote_screen_fut = async {
        if let Some((sfu, peer, fwd_task)) = taken_screen {
            fwd_task.abort();
            peer.stop_graceful().await;
            let _ = sfu
                .stop_media(SfuMediaType::Screenshare, SfuRole::Recv, None)
                .await;
            sfu.close();
        }
    };
    let remote_cams_fut = async {
        let mut js = tokio::task::JoinSet::new();
        for (stream, (sfu, peer, fwd_task)) in drained_cams {
            fwd_task.abort();
            js.spawn(async move {
                peer.stop_graceful().await;
                let _ = sfu
                    .stop_media(SfuMediaType::Video, SfuRole::Viewer, Some(&stream))
                    .await;
            });
        }
        while js.join_next().await.is_some() {}
    };
    let audio_fut = async {
        if let Some(peer) = audio_peer {
            peer.stop_graceful().await;
        }
        if let Some(sfu) = audio_sfu {
            let _ = sfu
                .stop_media(SfuMediaType::Audio, SfuRole::SendRecv, None)
                .await;
            sfu.close();
        }
    };

    tokio::join!(
        screen_fut,
        cam_fut,
        remote_screen_fut,
        remote_cams_fut,
        audio_fut
    );
    guard.shared_video_sfu.take_and_close();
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
