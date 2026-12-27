mod publish;
mod viewers;

use super::*;

type SharedVideoSfuSlot = Arc<Mutex<Option<Arc<BbbSfuClient>>>>;
type RemoteCamMap = Arc<std::sync::Mutex<HashMap<String, (Arc<BbbSfuClient>, WebRtcHandle)>>>;

impl BbbBackend {
    /// Connects full-duplex audio + on-demand webcam + remote webcam viewer streams over
    /// classic BigBlueButton 3.0's `/bbb-webrtc-sfu` (mediasoup) WebSocket signaling.
    pub(in crate::bbb_backend) async fn start_sfu_media_bridge(
        &self,
        bind_addr: SocketAddr,
    ) -> CoreResult<ConferenceMediaBridge> {
        let (ws_sfu_url, token) = self
            .client
            .sfu_connection_info()
            .await
            .map_err(|e| CoreError::Protocol(e.to_string()))?;
        let cookie = self.client.sfu_cookie().await;
        let turn_servers: Vec<conflux_media::TurnServerConfig> = self
            .client
            .fetch_turn_servers()
            .await
            .into_iter()
            .filter_map(|(url, user, pass)| {
                conflux_media::TurnServerConfig::parse_ice_url(&url, &user, &pass)
            })
            .collect();
        let turn_servers_for_sfu = turn_servers.clone();

        // Connect audio SFU with one retry (e.g. immediately after returning from a breakout room);
        // keep video/screenshare bridge operational even if audio reconnect hits a transient error.
        let mut audio_pair: Option<(BbbSfuClient, WebRtcHandle)> = None;
        for attempt in 1..=2u8 {
            match BbbSfuClient::connect_with_cookie(&ws_sfu_url, &token, cookie.as_deref()).await {
                Ok(audio_sfu) => {
                    let peer_res = match audio_sfu
                        .start_audio_server_offered(SfuRole::SendRecv, true)
                        .await
                    {
                        Ok(server_offer_sdp) => {
                            let clean_offer = sanitize_sfu_sdp(&server_offer_sdp, "0");
                            match WebRtcPeer::accept_offer_with_ice_and_e2ee(
                                &clean_offer,
                                bind_addr,
                                false,
                                None,
                                None,
                                &[],
                                &turn_servers,
                                None,
                            )
                            .await
                            {
                                Ok((peer, answer_sdp)) => {
                                    match audio_sfu
                                        .send_audio_subscriber_answer(
                                            SfuRole::SendRecv,
                                            &answer_sdp,
                                        )
                                        .await
                                    {
                                        Ok(_) => {
                                            info!(
                                                "Connected classic BBB 3.0 bbb-webrtc-sfu fullaudio (server-offered sendrecv)"
                                            );
                                            Ok(peer.start())
                                        }
                                        Err(e) => Err(e.to_string()),
                                    }
                                }
                                Err(e) => Err(e.to_string()),
                            }
                        }
                        Err(server_err) => {
                            warn!(error = %server_err, attempt, "Server-offered SFU audio failed, falling back to client-offered sendrecv");
                            match WebRtcPeer::new_offerer(WebRtcSessionConfig {
                                audio: true,
                                video: false,
                                direction: WebRtcDirection::SendRecv,
                                bind_addr,
                                opus_vp8_only: true,
                                verify_fingerprint: true,
                                turn_servers: turn_servers.clone(),
                                ..Default::default()
                            })
                            .await
                            {
                                Ok((mut peer, offer_sdp)) => {
                                    match audio_sfu
                                        .start_media(
                                            SfuMediaType::Audio,
                                            SfuRole::SendRecv,
                                            None,
                                            &offer_sdp,
                                        )
                                        .await
                                    {
                                        Ok(answer_sdp) => {
                                            let clean_ans = sanitize_sfu_sdp(
                                                &answer_sdp,
                                                peer.audio_mid_str().as_deref().unwrap_or("0"),
                                            );
                                            match peer.apply_answer(&clean_ans) {
                                                Ok(()) => Ok(peer.start()),
                                                Err(e) => Err(e.to_string()),
                                            }
                                        }
                                        Err(e) => Err(e.to_string()),
                                    }
                                }
                                Err(e) => Err(e.to_string()),
                            }
                        }
                    };
                    match peer_res {
                        Ok(peer) => {
                            audio_pair = Some((audio_sfu, peer));
                            break;
                        }
                        Err(err_msg) => {
                            warn!(error = %err_msg, attempt, "BBB 3.0 SFU audio handshake failed");
                            audio_sfu.close();
                        }
                    }
                }
                Err(e) => {
                    warn!(error = %e, attempt, "BBB 3.0 SFU audio WS connect failed");
                }
            }
            if attempt < 2 {
                tokio::time::sleep(std::time::Duration::from_millis(300)).await;
            }
        }
        if audio_pair.is_some() {
            // Emit official BBB 3.0 HTML5 `userSetListenOnlyInput(false)` asynchronously so
            // media bridge startup is never blocked waiting on a GraphQL ack.
            let bbb_lo = self.client.clone();
            tokio::spawn(async move {
                let _ = bbb_lo.set_listen_only_input(false).await;
            });
        } else {
            warn!(
                "Continuing BBB 3.0 SFU bridge with video/screenshare active (audio unavailable)"
            );
        }

        let (outbound_tx, mut outbound_rx) = mpsc::channel::<WebRtcOutboundSample>(128);
        let (inbound_tx, inbound_rx) = broadcast::channel::<WebRtcInboundSample>(512);
        let (speakers_tx, speakers_rx) = broadcast::channel::<Vec<(String, f32)>>(16);
        let (cmd_tx, cmd_rx) = mpsc::channel::<WebRtcMediaCommand>(32);
        let (codec_tx, negotiated_video_codec) =
            tokio::sync::watch::channel(conflux_media::VideoCodec::Vp8);

        // Forward inbound SFU audio samples into the shared ConferenceMediaBridge
        let (audio_sfu_opt, audio_peer_opt) = match audio_pair {
            Some((sfu, peer)) => (Some(sfu), Some(peer)),
            None => (None, None),
        };
        let mut audio_peer_opt = audio_peer_opt;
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

        let (audio_out_tx, mut audio_out_rx) =
            tokio::sync::watch::channel::<Option<mpsc::Sender<WebRtcOutboundSample>>>(
                audio_peer_opt.as_ref().map(|p| p.outbound_tx.clone()),
            );
        let (cam_out_tx, mut cam_out_rx) =
            tokio::sync::watch::channel::<Option<mpsc::Sender<WebRtcOutboundSample>>>(None);
        let (screen_out_tx, mut screen_out_rx) =
            tokio::sync::watch::channel::<Option<mpsc::Sender<WebRtcOutboundSample>>>(None);
        let (screen_has_audio_tx, mut screen_has_audio_rx) = tokio::sync::watch::channel(false);

        // Lock-free outbound demuxer (zero mutex locks per frame, hot-swappable on SFU rebuild!)
        let outbound_router_task = tokio::spawn(async move {
            let mut active_audio_tx = audio_out_rx.borrow().clone();
            let mut active_cam_tx = cam_out_rx.borrow().clone();
            let mut active_screen_tx = screen_out_rx.borrow().clone();
            let mut active_screen_audio = *screen_has_audio_rx.borrow();
            loop {
                tokio::select! {
                    biased;
                    changed = audio_out_rx.changed() => {
                        if changed.is_ok() {
                            active_audio_tx = audio_out_rx.borrow_and_update().clone();
                        }
                    }
                    changed = cam_out_rx.changed() => {
                        if changed.is_ok() {
                            active_cam_tx = cam_out_rx.borrow_and_update().clone();
                        }
                    }
                    changed = screen_out_rx.changed() => {
                        if changed.is_ok() {
                            active_screen_tx = screen_out_rx.borrow_and_update().clone();
                        }
                    }
                    changed = screen_has_audio_rx.changed() => {
                        if changed.is_ok() {
                            active_screen_audio = *screen_has_audio_rx.borrow_and_update();
                        }
                    }
                    maybe_sample = outbound_rx.recv() => {
                        let Some(sample) = maybe_sample else {
                            break;
                        };
                        match sample.kind {
                            WebRtcMediaKind::Audio => {
                                if let Some(ref atx) = active_audio_tx {
                                    let _ = atx.try_send(sample);
                                }
                            }
                            WebRtcMediaKind::ScreenAudio => {
                                if active_screen_audio
                                    && let Some(ref stx) = active_screen_tx
                                {
                                    let _ = stx.try_send(sample);
                                }
                            }
                            WebRtcMediaKind::Video => {
                                if let Some(ref vtx) = active_cam_tx {
                                    let _ = vtx.try_send(sample);
                                }
                            }
                            WebRtcMediaKind::ScreenVideo => {
                                if let Some(ref stx) = active_screen_tx {
                                    let _ = stx.try_send(sample);
                                }
                            }
                        }
                    }
                }
            }
        });

        // Subscribe to remote BBB 3.0 camera streams (`user_camera`) AND remote screenshares (`screenshare`)
        let self_uid =
            self.client.self_user_id().await.unwrap_or_else(|| {
                format!("w_{}", &uuid::Uuid::new_v4().simple().to_string()[..12])
            });
        let client_session_uuid = self.client.client_session_uuid().await;
        // Official BBB 3.0 HTML5 camera stream ID format (`<userId>_<clientSessionUUID>_<64-hex>`),
        // reused across camera OFF->ON restarts within the same meeting session.
        let session_cam_stream_name = format!(
            "{self_uid}_{client_session_uuid}_{}{}",
            uuid::Uuid::new_v4().simple(),
            uuid::Uuid::new_v4().simple()
        );
        // Single multiplexed `/bbb-webrtc-sfu` video WebSocket shared by outbound camera publish and
        // all inbound remote camera viewers (matching official BBB 3.0 HTML5's 3-WS architecture).
        let shared_video_sfu: SharedVideoSfuSlot = Arc::new(Mutex::new(None));
        let shared_video_sfu_view = Arc::clone(&shared_video_sfu);
        let shared_video_sfu_ctrl = Arc::clone(&shared_video_sfu);
        let bbb_events = self.client.subscribe();
        let bbb_client_view = self.client.clone();
        let ws_sfu_view = ws_sfu_url.clone();
        let tok_view = token.clone();
        let cookie_view = cookie.clone();
        let self_uid_view = self_uid.clone();
        let inbound_tx_cam = inbound_tx.clone();
        let local_sharing_screen = Arc::new(std::sync::atomic::AtomicBool::new(false));
        let local_sharing_view = Arc::clone(&local_sharing_screen);
        let sfu_closed = Arc::new(std::sync::atomic::AtomicBool::new(false));
        let quality = Arc::new(conflux_media::AdaptiveVideoQuality::new(
            conflux_media::AdaptiveBitrateConfig::webrtc_camera(),
        ));
        let quality_for_cam_policy = Arc::clone(&quality);
        let (viewport_vis_tx, viewport_vis_rx) = mpsc::channel::<(String, bool)>(64);
        let sfu_closed_view = Arc::clone(&sfu_closed);
        let remote_cam_handles: RemoteCamMap = Arc::new(std::sync::Mutex::new(HashMap::new()));
        let remote_cams_bg = Arc::clone(&remote_cam_handles);
        let remote_screen_handle: Arc<std::sync::Mutex<Option<(BbbSfuClient, WebRtcHandle)>>> =
            Arc::new(std::sync::Mutex::new(None));
        let remote_screen_bg = Arc::clone(&remote_screen_handle);
        let remote_cam_task = viewers::spawn_remote_viewers_task(viewers::RemoteViewersCtx {
            bbb_events,
            bbb_client_view,
            ws_sfu_view,
            tok_view,
            cookie_view,
            self_uid_view,
            inbound_tx_cam,
            local_sharing_view,
            quality_for_cam_policy,
            viewport_vis_rx,
            sfu_closed_view,
            remote_cams_bg,
            remote_screen_bg,
            shared_video_sfu_view,
            bind_addr,
            speakers_tx,
        });

        // Control command loop: mic mute, outbound camera share/stop, outbound screenshare send/stop, clean close
        let bbb_client = self.client.clone();
        let events_tx_sfu = self.events_tx.clone();
        // WeakSender breaks the cmd_tx <-> cmd_rx cycle if ConferenceMediaBridge is dropped without Close
        let cmd_tx_self = cmd_tx.downgrade();
        let audio_sfu_events_tx = self.events_tx.clone();
        let audio_sfu_ws_dropped =
            Arc::new(std::sync::atomic::AtomicBool::new(audio_sfu_opt.is_none()));
        if audio_sfu_opt.is_none() {
            let _ = audio_sfu_events_tx.send(ConferenceEvent::Error(
                "BBB audio connection failed — reconnecting…".into(),
            ));
        }
        let audio_sfu_ws_dropped_watch = Arc::clone(&audio_sfu_ws_dropped);
        let audio_sfu_watch = audio_sfu_opt.as_ref().map(|audio_sfu| {
            let mut audio_sfu_ev = audio_sfu.subscribe();
            tokio::spawn(async move {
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
                            audio_sfu_ws_dropped_watch
                                .store(true, std::sync::atomic::Ordering::Relaxed);
                            let _ = audio_sfu_events_tx.send(ConferenceEvent::Error(format!(
                                "BBB audio stream interrupted — reconnecting… ({reason})"
                            )));
                            break;
                        }
                        SfuEvent::Error { code, reason } => {
                            warn!(code, %reason, "BBB 3.0 SFU audio error");
                            let _ = audio_sfu_events_tx.send(ConferenceEvent::Error(format!(
                                "BBB audio error ({code}): {reason}"
                            )));
                        }
                        _ => {}
                    }
                }
            })
        });
        let keyframe_requested = Arc::new(std::sync::atomic::AtomicBool::new(false));
        let keyframe_for_sfu = Arc::clone(&keyframe_requested);
        let screen_keyframe_requested = Arc::new(std::sync::atomic::AtomicBool::new(false));
        let screen_keyframe_for_sfu = Arc::clone(&screen_keyframe_requested);
        let quality_for_sfu = Arc::clone(&quality);
        let sfu_self_cmd_tx = cmd_tx.downgrade();
        let sfu_watchdog_events_tx = self.events_tx.clone();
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
            sfu_self_cmd_tx,
            sfu_watchdog_events_tx,
            ws_sfu_url,
            token,
            cookie,
            bind_addr,
            turn_servers_for_sfu,
            audio_out_tx,
            cam_out_tx,
            screen_out_tx,
            inbound_tx,
            local_sharing_screen,
            session_cam_stream_name,
            self_uid,
            viewport_vis_tx,
            codec_tx,
            screen_has_audio_tx,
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
            negotiated_video_codec,
            negotiated_simulcast_rids,
            sfu_subscribed_simulcast_mask,
            screen_audio_mode: ScreenAudioMode::DedicatedTrack,
            e2ee: None,
        })
    }
}

/// Returns the active multiplexed BBB 3.0 `/bbb-webrtc-sfu` video WebSocket, connecting
/// lazily on first webcam publish/subscribe and reusing it across all streams in the meeting.
async fn get_or_connect_video_sfu(
    slot: &SharedVideoSfuSlot,
    ws_sfu_url: &str,
    token: &str,
    cookie: Option<&str>,
) -> Option<Arc<BbbSfuClient>> {
    let mut g = slot.lock().await;
    if let Some(ref existing) = *g
        && !existing.is_closed()
    {
        return Some(Arc::clone(existing));
    }
    match BbbSfuClient::connect_with_cookie(ws_sfu_url, token, cookie).await {
        Ok(client) => {
            let arc = Arc::new(client);
            *g = Some(Arc::clone(&arc));
            Some(arc)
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
        // Drop empty `a=fmtp:<pt>` lines that have no parameter string after the payload type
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
