mod policy;
mod publish;
mod publish_guard;
mod viewers;

use super::*;
use policy::CameraThresholdDebouncer;
pub(in crate::bbb_backend) use publish_guard::fetch_bbb_ice_servers;

/// Single-flight shared BBB 3.0 `/bbb-webrtc-sfu` video WebSocket slot.
///
/// `connect_gate` collapses concurrent startup camera joins into a single TLS+WS handshake, while
/// `client` uses `std::sync::Mutex` (never held across `.await`) so `SfuAbortGuard::drop` can
/// always close the active client synchronously without touching `connect_gate`.
#[derive(Clone, Default)]
pub(super) struct SharedVideoSfuSlot {
    client: Arc<std::sync::Mutex<Option<Arc<BbbSfuClient>>>>,
    connect_gate: Arc<tokio::sync::Mutex<()>>,
}

impl SharedVideoSfuSlot {
    pub(super) fn take_and_close(&self) {
        if let Ok(mut g) = self.client.lock()
            && let Some(sfu) = g.take()
        {
            sfu.close();
        }
    }
}

/// State signal sent from `publish.rs` to `viewers.rs` whenever local BBB 3.0 screensharing
/// starts, fails, or stops.
///
/// `Idle { check_remote: true }` is sent only when local sharing failed (never published) or was
/// preempted by another presenter (`!is_presenter`), preventing voluntary local stops from
/// subscribing to our own dying GraphQL `screenshare` row.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(super) enum LocalShareSignal {
    Idle { check_remote: bool },
    Active,
}

type RemoteCamMap = Arc<
    std::sync::Mutex<
        HashMap<String, (Arc<BbbSfuClient>, WebRtcHandle, tokio::task::JoinHandle<()>)>,
    >,
>;
pub(super) type RemoteScreenSlot =
    Arc<std::sync::Mutex<Option<(BbbSfuClient, WebRtcHandle, tokio::task::JoinHandle<()>)>>>;

/// Tears down any active remote BBB 3.0 SFU screenshare viewer, aborting its sample forwarder
/// BEFORE closing the peer/SFU and emitting `video_ended`/`audio_ended` so buffered frames can
/// never resurrect the closed tile.
pub(super) fn close_remote_screen_slot(
    slot: &RemoteScreenSlot,
    inbound_tx: &broadcast::Sender<conflux_media::webrtc::WebRtcInboundSample>,
) -> bool {
    let taken = slot.lock().ok().and_then(|mut g| g.take());
    if let Some((sfu, peer, fwd_task)) = taken {
        fwd_task.abort();
        peer.stop();
        sfu.close();
        let _ = inbound_tx.send(WebRtcInboundSample::video_ended("screenshare"));
        let _ = inbound_tx.send(WebRtcInboundSample::audio_ended("screenshare-audio"));
        true
    } else {
        false
    }
}

/// Consolidated lock-free outbound WebRTC sink set carried by a single `watch` channel so
/// `outbound_router_task` exits cleanly on channel closure without busy-spinning.
#[derive(Clone, Default)]
pub(super) struct SfuOutboundSinks {
    pub(super) audio: Option<mpsc::Sender<WebRtcOutboundSample>>,
    pub(super) cam: Option<mpsc::Sender<WebRtcOutboundSample>>,
    pub(super) screen: Option<mpsc::Sender<WebRtcOutboundSample>>,
    pub(super) screen_has_audio: bool,
}

/// Lossless coalescing visibility bus for `SetRemoteVideoViewport` updates.
/// Latest visibility per `mid` overwrites any unconsumed older state so burst page/layout
/// switches can never drop a viewport update or desync the UI cache.
#[derive(Clone)]
pub(super) struct ViewportVisibilityBus {
    pending: Arc<std::sync::Mutex<HashMap<String, bool>>>,
    seq_tx: tokio::sync::watch::Sender<u64>,
}

impl ViewportVisibilityBus {
    pub(super) fn new() -> (Self, tokio::sync::watch::Receiver<u64>) {
        let (seq_tx, seq_rx) = tokio::sync::watch::channel(0u64);
        (
            Self {
                pending: Arc::new(std::sync::Mutex::new(HashMap::new())),
                seq_tx,
            },
            seq_rx,
        )
    }

    pub(super) fn update(&self, mid: String, visible: bool) {
        if let Ok(mut map) = self.pending.lock() {
            map.insert(mid, visible);
        }
        self.seq_tx.send_modify(|n| *n = n.wrapping_add(1));
    }

    pub(super) fn take_all(&self) -> Vec<(String, bool)> {
        self.pending
            .lock()
            .map(|mut map| map.drain().collect())
            .unwrap_or_default()
    }
}

/// Connects a single BBB 3.0 `/bbb-webrtc-sfu` fullaudio WebSocket + DTLS-SRTP peer, trying
/// official server-offered sendrecv first and falling back cleanly to client-offered sendrecv.
/// Subscribes to `audio_sfu` events BEFORE awaiting SDP/ICE negotiation so early disconnects
/// are never missed (`AGENTS.md` subscription-ordering invariant).
pub(super) async fn connect_sfu_audio_once(
    ws_sfu_url: &str,
    token: &str,
    cookie: Option<&str>,
    bind_addr: SocketAddr,
    stun_servers: &[SocketAddr],
    turn_servers: &[conflux_media::TurnServerConfig],
) -> CoreResult<(BbbSfuClient, WebRtcHandle, broadcast::Receiver<SfuEvent>)> {
    let audio_sfu = BbbSfuClient::connect_with_cookie(ws_sfu_url, token, cookie)
        .await
        .map_err(|e| CoreError::Media(format!("BBB 3.0 SFU audio WS connect failed: {e}")))?;
    let audio_sfu_ev = audio_sfu.subscribe();

    let peer_res: CoreResult<WebRtcHandle> = match audio_sfu
        .start_audio_server_offered(SfuRole::SendRecv, true)
        .await
    {
        Ok(server_offer_sdp) => {
            let clean_offer = sanitize_sfu_sdp(&server_offer_sdp, "0");
            let (peer, answer_sdp) = WebRtcPeer::accept_offer_with_ice_e2ee_and_fallback(
                &clean_offer,
                bind_addr,
                false,
                None,
                None,
                stun_servers,
                turn_servers,
                None,
                true,
            )
            .await
            .map_err(|e| CoreError::Media(format!("SFU server-offer accept failed: {e}")))?;
            audio_sfu
                .send_audio_subscriber_answer(SfuRole::SendRecv, &answer_sdp)
                .await
                .map_err(|e| CoreError::Media(format!("SFU audio answer send failed: {e}")))?;
            info!("Connected classic BBB 3.0 bbb-webrtc-sfu fullaudio (server-offered sendrecv)");
            Ok(peer.start())
        }
        Err(server_err) => {
            warn!(
                error = %server_err,
                "Server-offered SFU audio failed, falling back to client-offered sendrecv"
            );
            let (mut peer, offer_sdp) = WebRtcPeer::new_offerer(WebRtcSessionConfig {
                audio: true,
                video: false,
                direction: WebRtcDirection::SendRecv,
                bind_addr,
                opus_vp8_only: true,
                verify_fingerprint: true,
                stun_servers: stun_servers.to_vec(),
                turn_servers: turn_servers.to_vec(),
                ..Default::default()
            })
            .await
            .map_err(|e| CoreError::Media(format!("SFU client-offer create failed: {e}")))?;
            let answer_sdp = audio_sfu
                .start_media(SfuMediaType::Audio, SfuRole::SendRecv, None, &offer_sdp)
                .await
                .map_err(|e| CoreError::Media(format!("SFU audio start_media failed: {e}")))?;
            let clean_ans =
                sanitize_sfu_sdp(&answer_sdp, peer.audio_mid_str().as_deref().unwrap_or("0"));
            peer.apply_answer(&clean_ans)
                .map_err(|e| CoreError::Media(format!("SFU audio apply_answer failed: {e}")))?;
            Ok(peer.start())
        }
    };

    match peer_res {
        Ok(handle) => Ok((audio_sfu, handle, audio_sfu_ev)),
        Err(err) => {
            audio_sfu.close();
            Err(err)
        }
    }
}

/// Watches a connected BBB 3.0 SFU audio client using a pre-subscribed event receiver for
/// disconnects and errors, resilient to broadcast `Lagged` skips and already-closed sockets.
pub(super) fn spawn_audio_sfu_watch(
    audio_sfu: &BbbSfuClient,
    mut audio_sfu_ev: broadcast::Receiver<SfuEvent>,
    audio_sfu_ws_dropped: Arc<std::sync::atomic::AtomicBool>,
    events_tx: broadcast::Sender<ConferenceEvent>,
) -> tokio::task::JoinHandle<()> {
    let already_closed = audio_sfu.is_closed();
    tokio::spawn(async move {
        if already_closed {
            warn!(
                "BBB 3.0 SFU audio WebSocket already closed at watch startup — scheduling reconnect"
            );
            audio_sfu_ws_dropped.store(true, std::sync::atomic::Ordering::Relaxed);
            let _ = events_tx.send(ConferenceEvent::Error(
                "BBB audio stream interrupted — reconnecting…".into(),
            ));
            return;
        }
        loop {
            let ev = match audio_sfu_ev.recv().await {
                Ok(ev) => ev,
                Err(broadcast::error::RecvError::Lagged(skipped)) => {
                    warn!(skipped, "BBB 3.0 SFU audio event receiver lagged");
                    continue;
                }
                Err(broadcast::error::RecvError::Closed) => break,
            };
            match ev {
                SfuEvent::Disconnected { reason } => {
                    warn!(%reason, "BBB 3.0 SFU audio WebSocket interrupted — scheduling reconnect");
                    audio_sfu_ws_dropped.store(true, std::sync::atomic::Ordering::Relaxed);
                    let _ = events_tx.send(ConferenceEvent::Error(format!(
                        "BBB audio stream interrupted — reconnecting… ({reason})"
                    )));
                    break;
                }
                SfuEvent::Error { code, reason, .. } => {
                    warn!(code, %reason, "BBB 3.0 SFU audio error");
                    let _ = events_tx.send(ConferenceEvent::Error(format!(
                        "BBB audio error ({code}): {reason}"
                    )));
                }
                _ => {}
            }
        }
    })
}

/// Applies BBB 3.0 `cameraQualityThresholds` cap updates to `AdaptiveVideoQuality`.
pub(super) fn apply_threshold_cap(
    quality: &conflux_media::AdaptiveVideoQuality,
    cap_bps: u32,
    max_height: u32,
    active_cameras: usize,
    is_privileged: bool,
) {
    let applied = quality.set_external_cap_bps(cap_bps);
    let applied_h = quality.set_external_max_height(max_height);
    info!(
        active_cameras,
        cap_kbps = cap_bps / 1000,
        applied_kbps = applied / 1000,
        max_height = applied_h,
        is_privileged,
        "BBB 3.0 cameraQualityThresholds updated outbound bitrate & resolution cap"
    );
}

impl BbbBackend {
    /// Connects full-duplex audio + on-demand webcam + remote webcam viewer streams over
    /// classic BigBlueButton 3.0's `/bbb-webrtc-sfu` (mediasoup) WebSocket signaling.
    pub(in crate::bbb_backend) async fn start_sfu_media_bridge(
        &self,
        bind_addr: SocketAddr,
        mode: WebRtcMediaMode,
    ) -> CoreResult<ConferenceMediaBridge> {
        let publish_only = mode == WebRtcMediaMode::PublishOnly;
        let (ws_sfu_url, token) = self
            .client
            .sfu_connection_info()
            .await
            .map_err(|e| CoreError::Protocol(e.to_string()))?;
        let cookie = self.client.sfu_cookie().await;
        let (stun_servers, turn_servers) = fetch_bbb_ice_servers(&self.client).await;
        let stun_servers_for_sfu = stun_servers.clone();
        let turn_servers_for_sfu = turn_servers.clone();

        // Connect audio SFU with one retry (e.g. immediately after returning from a breakout room);
        // keep video/screenshare bridge operational even if audio reconnect hits a transient error.
        // Skip audio SFU entirely in PublishOnly mode (headless video-loop bots).
        let mut audio_triple: Option<(BbbSfuClient, WebRtcHandle, broadcast::Receiver<SfuEvent>)> =
            None;
        if !publish_only {
            for attempt in 1..=2u8 {
                match connect_sfu_audio_once(
                    &ws_sfu_url,
                    &token,
                    cookie.as_deref(),
                    bind_addr,
                    &stun_servers,
                    &turn_servers,
                )
                .await
                {
                    Ok(triple) => {
                        audio_triple = Some(triple);
                        break;
                    }
                    Err(err) => {
                        warn!(error = %err, attempt, "BBB 3.0 SFU audio attempt failed");
                    }
                }
                if attempt < 2 {
                    tokio::time::sleep(std::time::Duration::from_millis(300)).await;
                }
            }
        }
        if audio_triple.is_some() {
            let bbb_lo = self.client.clone();
            tokio::spawn(async move {
                let _ = bbb_lo.set_listen_only_input(false).await;
            });
        } else if !publish_only {
            warn!(
                "Continuing BBB 3.0 SFU bridge with video/screenshare active (audio unavailable)"
            );
        }

        let (outbound_tx, mut outbound_rx) = mpsc::channel::<WebRtcOutboundSample>(128);
        let (inbound_tx, inbound_rx) = broadcast::channel::<WebRtcInboundSample>(512);
        let (speakers_tx, speakers_rx) = broadcast::channel::<Vec<(String, f32)>>(16);
        let (cmd_tx, cmd_rx) =
            mpsc::channel::<WebRtcMediaCommand>(crate::protocol::WEBRTC_CMD_CHANNEL_CAPACITY);
        let (codec_tx, negotiated_video_codec) =
            tokio::sync::watch::channel(conflux_media::VideoCodec::Vp8);

        let (audio_sfu_opt, mut audio_peer_opt, audio_ev_opt) = match audio_triple {
            Some((sfu, peer, ev)) => (Some(sfu), Some(peer), Some(ev)),
            None => (None, None, None),
        };
        let audio_rx_task = if let Some(ref mut audio_peer) = audio_peer_opt {
            let mut audio_in_rx = std::mem::replace(&mut audio_peer.inbound_rx, mpsc::channel(1).1);
            let inbound_tx_audio = inbound_tx.clone();
            Some(tokio::spawn(async move {
                while let Some(sample) = audio_in_rx.recv().await {
                    let _ = inbound_tx_audio.send(sample);
                }
            }))
        } else {
            None
        };

        let (outbound_sinks_tx, mut outbound_sinks_rx) =
            tokio::sync::watch::channel(SfuOutboundSinks {
                audio: audio_peer_opt.as_ref().map(|p| p.outbound_tx.clone()),
                cam: None,
                screen: None,
                screen_has_audio: false,
            });

        let outbound_router_task = tokio::spawn(async move {
            let mut sinks = outbound_sinks_rx.borrow().clone();
            loop {
                tokio::select! {
                    biased;
                    changed = outbound_sinks_rx.changed() => {
                        if changed.is_err() {
                            break;
                        }
                        sinks = outbound_sinks_rx.borrow_and_update().clone();
                    }
                    maybe_sample = outbound_rx.recv() => {
                        let Some(sample) = maybe_sample else {
                            break;
                        };
                        match sample.kind {
                            WebRtcMediaKind::Audio => {
                                if let Some(ref atx) = sinks.audio {
                                    let _ = atx.try_send(sample);
                                }
                            }
                            WebRtcMediaKind::ScreenAudio => {
                                if sinks.screen_has_audio
                                    && let Some(ref stx) = sinks.screen
                                {
                                    let _ = stx.try_send(sample);
                                }
                            }
                            WebRtcMediaKind::Video => {
                                if let Some(ref vtx) = sinks.cam {
                                    let _ = vtx.try_send(sample);
                                }
                            }
                            WebRtcMediaKind::ScreenVideo => {
                                if let Some(ref stx) = sinks.screen {
                                    let _ = stx.try_send(sample);
                                }
                            }
                        }
                    }
                }
            }
        });

        let self_uid =
            self.client.self_user_id().await.unwrap_or_else(|| {
                format!("w_{}", &uuid::Uuid::new_v4().simple().to_string()[..12])
            });
        let client_session_uuid = self.client.client_session_uuid().await;
        let session_cam_stream_name = format!(
            "{self_uid}_{client_session_uuid}_{}{}",
            uuid::Uuid::new_v4().simple(),
            uuid::Uuid::new_v4().simple()
        );
        let shared_video_sfu = SharedVideoSfuSlot::default();
        let shared_video_sfu_view = shared_video_sfu.clone();
        let shared_video_sfu_ctrl = shared_video_sfu.clone();
        let bbb_events = self.client.subscribe();
        let bbb_client_view = self.client.clone();
        let ws_sfu_view = ws_sfu_url.clone();
        let tok_view = token.clone();
        let cookie_view = cookie.clone();
        let self_uid_view = self_uid.clone();
        let inbound_tx_cam = inbound_tx.clone();
        let local_sharing_screen = Arc::new(std::sync::atomic::AtomicBool::new(false));
        let local_sharing_view = Arc::clone(&local_sharing_screen);
        let (local_sharing_tx, local_sharing_rx) =
            tokio::sync::watch::channel(LocalShareSignal::Idle {
                check_remote: false,
            });
        let sfu_closed = Arc::new(std::sync::atomic::AtomicBool::new(false));
        let quality = Arc::new(conflux_media::AdaptiveVideoQuality::new(
            conflux_media::AdaptiveBitrateConfig::webrtc_camera(),
        ));
        let screen_quality = Arc::new(conflux_media::AdaptiveVideoQuality::new(
            conflux_media::AdaptiveBitrateConfig::webrtc_screenshare(),
        ));
        let quality_for_cam_policy = Arc::clone(&quality);
        let sfu_closed_view = Arc::clone(&sfu_closed);
        let remote_cam_handles: RemoteCamMap = Arc::new(std::sync::Mutex::new(HashMap::new()));
        let remote_cams_bg = Arc::clone(&remote_cam_handles);
        let remote_screen_handle: RemoteScreenSlot = Arc::new(std::sync::Mutex::new(None));
        let remote_screen_bg = Arc::clone(&remote_screen_handle);
        let (viewport_bus, remote_cam_task) = if publish_only {
            // Share the exact same debouncer + presenter-privilege policy in PublishOnly mode
            // without allocating unused viewport channels or subscribing inbound SFU viewers.
            let task = tokio::spawn(async move {
                let mut bbb_events = bbb_events;
                let mut cam_policy = bbb_client_view.camera_quality_policy().await;
                let mut is_privileged = bbb_client_view.is_camera_privileged().await;
                let mut active_count = bbb_client_view.active_camera_streams().await.len();
                let mut debouncer = CameraThresholdDebouncer::new(
                    quality_for_cam_policy.external_cap_bps(),
                    quality_for_cam_policy.external_max_height(),
                );
                if let Some((cap, h)) = debouncer.evaluate(
                    &cam_policy,
                    active_count,
                    is_privileged,
                    std::time::Instant::now(),
                ) {
                    apply_threshold_cap(
                        &quality_for_cam_policy,
                        cap,
                        h,
                        active_count,
                        is_privileged,
                    );
                }
                while !sfu_closed_view.load(std::sync::atomic::Ordering::Relaxed) {
                    let pending_sleep = async {
                        match debouncer.next_deadline() {
                            Some(deadline) => {
                                tokio::time::sleep_until(tokio::time::Instant::from_std(deadline))
                                    .await;
                            }
                            None => std::future::pending::<()>().await,
                        }
                    };
                    let mut changed = false;
                    tokio::select! {
                        () = pending_sleep => {
                            if let Some((cap, h)) = debouncer.poll_due(std::time::Instant::now()) {
                                apply_threshold_cap(
                                    &quality_for_cam_policy,
                                    cap,
                                    h,
                                    active_count,
                                    is_privileged,
                                );
                            }
                        }
                        ev = bbb_events.recv() => match ev {
                            Ok(BbbEvent::CameraQualityPolicyUpdated(p)) => {
                                cam_policy = p;
                                changed = true;
                            }
                            Ok(BbbEvent::SelfCameraPrivilegeUpdated { privileged, .. }) => {
                                if is_privileged != privileged {
                                    is_privileged = privileged;
                                    changed = true;
                                }
                            }
                            Ok(BbbEvent::CameraStreamsUpdated(streams)) => {
                                active_count = streams.len();
                                changed = true;
                            }
                            Err(broadcast::error::RecvError::Lagged(_)) => {
                                active_count = bbb_client_view.active_camera_streams().await.len();
                                cam_policy = bbb_client_view.camera_quality_policy().await;
                                is_privileged = bbb_client_view.is_camera_privileged().await;
                                changed = true;
                            }
                            Err(broadcast::error::RecvError::Closed) => break,
                            _ => {}
                        }
                    }
                    if changed
                        && let Some((cap, h)) = debouncer.evaluate(
                            &cam_policy,
                            active_count,
                            is_privileged,
                            std::time::Instant::now(),
                        )
                    {
                        apply_threshold_cap(
                            &quality_for_cam_policy,
                            cap,
                            h,
                            active_count,
                            is_privileged,
                        );
                    }
                }
            });
            (None, task)
        } else {
            let (vbus, vrx) = ViewportVisibilityBus::new();
            let task = viewers::spawn_remote_viewers_task(viewers::RemoteViewersCtx {
                bbb_events,
                bbb_client_view,
                ws_sfu_view,
                tok_view,
                cookie_view,
                self_uid_view,
                inbound_tx_cam,
                local_sharing_view,
                local_sharing_rx,
                quality_for_cam_policy,
                viewport_bus: vbus.clone(),
                viewport_vis_rx: vrx,
                sfu_closed_view,
                remote_cams_bg,
                remote_screen_bg,
                shared_video_sfu_view,
                bind_addr,
                stun_servers: stun_servers.clone(),
                turn_servers: turn_servers.clone(),
                speakers_tx,
            });
            (Some(vbus), task)
        };

        let bbb_client = self.client.clone();
        let events_tx_sfu = self.events_tx.clone();
        let cmd_tx_self = cmd_tx.downgrade();
        let audio_sfu_events_tx = self.events_tx.clone();
        let audio_sfu_ws_dropped = Arc::new(std::sync::atomic::AtomicBool::new(
            !publish_only && audio_sfu_opt.is_none(),
        ));
        if !publish_only && audio_sfu_opt.is_none() {
            let _ = audio_sfu_events_tx.send(ConferenceEvent::Error(
                "BBB audio connection failed — reconnecting…".into(),
            ));
        }
        let audio_sfu_watch = audio_sfu_opt
            .as_ref()
            .zip(audio_ev_opt)
            .map(|(audio_sfu, ev)| {
                spawn_audio_sfu_watch(
                    audio_sfu,
                    ev,
                    Arc::clone(&audio_sfu_ws_dropped),
                    audio_sfu_events_tx,
                )
            });
        let keyframe_requested = Arc::new(std::sync::atomic::AtomicBool::new(false));
        let keyframe_for_sfu = Arc::clone(&keyframe_requested);
        let screen_keyframe_requested = Arc::new(std::sync::atomic::AtomicBool::new(false));
        let screen_keyframe_for_sfu = Arc::clone(&screen_keyframe_requested);
        let quality_for_sfu = Arc::clone(&quality);
        let screen_quality_for_sfu = Arc::clone(&screen_quality);
        self.register_media_cmd_tx(&cmd_tx);
        let sfu_ctrl_task = publish::spawn_sfu_ctrl_task(publish::SfuCtrlCtx {
            sfu_closed,
            outbound_router_task,
            remote_cam_task,
            audio_sfu_opt,
            audio_peer_opt,
            audio_rx_task,
            audio_sfu_watch,
            shared_video_sfu_ctrl,
            remote_cam_handles,
            remote_screen_handle,
            cmd_rx,
            bbb_client,
            events_tx_sfu,
            cmd_tx_self,
            audio_sfu_ws_dropped,
            keyframe_for_sfu,
            screen_keyframe_for_sfu,
            quality_for_sfu,
            screen_quality_for_sfu,
            ws_sfu_url,
            token,
            cookie,
            bind_addr,
            stun_servers_for_sfu,
            turn_servers_for_sfu,
            outbound_sinks_tx,
            inbound_tx,
            local_sharing_screen,
            local_sharing_tx,
            session_cam_stream_name,
            self_uid,
            viewport_bus,
            codec_tx,
        });

        if let Ok(mut tasks) = self.media_tasks.lock() {
            tasks.retain(|h| !h.is_finished());
            tasks.push(sfu_ctrl_task);
        }

        let (_, negotiated_simulcast_rids) = tokio::sync::watch::channel(Vec::new());
        let sfu_subscribed_simulcast_mask = Arc::new(std::sync::atomic::AtomicU8::new(
            conflux_media::SIMULCAST_MASK_ALL,
        ));
        Ok(ConferenceMediaBridge {
            outbound_tx,
            inbound_rx,
            speakers_rx,
            cmd_tx,
            keyframe_requested,
            screen_keyframe_requested,
            quality,
            screen_quality: Some(screen_quality),
            negotiated_video_codec,
            negotiated_simulcast_rids,
            sfu_subscribed_simulcast_mask,
            screen_audio_mode: ScreenAudioMode::DedicatedTrack,
            // Official BBB 3.0 `settings.yml`: `public.kurento.screenshare.constraints.video.frameRate` (`ideal: 5, max: 10`).
            screenshare_fps: 10,
            e2ee: None,
        })
    }
}

/// Returns the active multiplexed BBB 3.0 `/bbb-webrtc-sfu` video WebSocket, connecting
/// lazily on first webcam publish/subscribe and reusing it across all streams in the meeting.
/// Releases `slot`'s mutex BEFORE awaiting the WebSocket/TLS handshake so `SfuAbortGuard::drop`
/// and concurrent operations are never blocked on network I/O.
async fn get_or_connect_video_sfu(
    slot: &SharedVideoSfuSlot,
    sfu_closed: &std::sync::atomic::AtomicBool,
    ws_sfu_url: &str,
    token: &str,
    cookie: Option<&str>,
) -> Option<Arc<BbbSfuClient>> {
    if sfu_closed.load(std::sync::atomic::Ordering::Acquire) {
        return None;
    }
    if let Ok(g) = slot.client.lock()
        && let Some(ref existing) = *g
        && !existing.is_closed()
    {
        return Some(Arc::clone(existing));
    }
    let _gate = slot.connect_gate.lock().await;
    if sfu_closed.load(std::sync::atomic::Ordering::Acquire) {
        return None;
    }
    if let Ok(g) = slot.client.lock()
        && let Some(ref existing) = *g
        && !existing.is_closed()
    {
        return Some(Arc::clone(existing));
    }
    match BbbSfuClient::connect_with_cookie(ws_sfu_url, token, cookie).await {
        Ok(client) => {
            let arc = Arc::new(client);
            let outcome = if let Ok(mut g) = slot.client.lock() {
                if sfu_closed.load(std::sync::atomic::Ordering::Acquire) {
                    Err(None)
                } else if let Some(ref existing) = *g
                    && !existing.is_closed()
                {
                    Err(Some(Arc::clone(existing)))
                } else {
                    *g = Some(Arc::clone(&arc));
                    Ok(())
                }
            } else {
                Err(None)
            };
            match outcome {
                Ok(()) => Some(arc),
                Err(winner) => {
                    arc.close();
                    winner
                }
            }
        }
        Err(e) => {
            warn!(error = %e, "BBB 3.0 SFU shared video WS connect failed");
            None
        }
    }
}

/// Sanitizes `bbb-webrtc-sfu` / mediasoup SDP offers & answers for `str0m`'s strict parser:
/// - Keeps at most one `b=` bandwidth line per `m=` section (`str0m` uses `optional(bandwidth_line())`,
///   while mediasoup emits both `b=TIAS:...` and `b=AS:...`).
/// - Trims trailing whitespace (mediasoup emits `a=rtcp-fb:96 nack ` and `a=rtcp-fb:96 transport-cc `).
/// - Drops empty `a=fmtp:<pt>` lines with no parameters (mediasoup emits `a=fmtp:96 ` for VP8).
/// - Injects `a=mid:` if an `m=` section lacks one.
pub(in crate::bbb_backend) fn sanitize_sfu_sdp(answer_sdp: &str, expected_mid: &str) -> String {
    let mut out = String::with_capacity(answer_sdp.len() + 32);
    let mut in_media = false;
    let mut section_has_mid = false;
    let mut section_has_bw = false;
    let mut section_idx = 0usize;

    let flush_missing_mid = |out: &mut String, idx: usize, expected: &str| {
        let mid = if idx == 0 {
            expected.to_string()
        } else {
            idx.to_string()
        };
        out.push_str(&format!("a=mid:{mid}\r\n"));
    };

    for raw_line in answer_sdp.lines() {
        let line = raw_line.trim_end();
        if line.is_empty() {
            continue;
        }
        if let Some(rest) = line.strip_prefix("a=fmtp:")
            && !rest.contains(' ')
        {
            continue;
        }
        if line.starts_with("m=") {
            if in_media && !section_has_mid {
                flush_missing_mid(&mut out, section_idx, expected_mid);
            }
            if in_media {
                section_idx += 1;
            }
            in_media = true;
            section_has_mid = false;
            section_has_bw = false;
        } else if in_media && line.starts_with("b=") {
            if section_has_bw {
                continue;
            }
            section_has_bw = true;
        } else if in_media && line.starts_with("a=mid:") {
            section_has_mid = true;
        }
        out.push_str(line);
        out.push_str("\r\n");
    }
    if in_media && !section_has_mid {
        flush_missing_mid(&mut out, section_idx, expected_mid);
    }
    out
}
