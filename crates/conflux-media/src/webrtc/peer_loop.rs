use super::*;

impl WebRtcPeer {
    /// Starts the async ICE + DTLS-SRTP + media I/O pump loop.
    pub fn start(mut self) -> WebRtcHandle {
        let local_addr = self.local_addr;
        let (outbound_tx, mut outbound_rx) = mpsc::channel::<WebRtcOutboundSample>(128);
        let (inbound_tx, inbound_rx) = mpsc::channel::<WebRtcInboundSample>(128);
        let (inbound_data_tx, inbound_data_rx) = mpsc::channel::<WebRtcDataMessage>(128);
        let (control_tx, mut control_rx) = mpsc::channel::<WebRtcControl>(64);
        let connected = Arc::new(AtomicBool::new(false));
        let connected_bg = Arc::clone(&connected);
        let ice_disconnected = Arc::new(AtomicBool::new(false));
        let ice_disconnected_bg = Arc::clone(&ice_disconnected);
        let started_at = Instant::now();
        let last_rx_elapsed_ms = Arc::new(AtomicU64::new(0));
        let last_rx_elapsed_ms_bg = Arc::clone(&last_rx_elapsed_ms);
        let rx_samples = Arc::new(AtomicU64::new(0));
        let rx_samples_bg = Arc::clone(&rx_samples);
        let rx_audio_samples = Arc::new(AtomicU64::new(0));
        let rx_audio_bg = Arc::clone(&rx_audio_samples);
        let rx_video_samples = Arc::new(AtomicU64::new(0));
        let rx_video_bg = Arc::clone(&rx_video_samples);
        let tx_audio_samples = Arc::new(AtomicU64::new(0));
        let tx_audio_bg = Arc::clone(&tx_audio_samples);
        let tx_screen_audio_samples = Arc::new(AtomicU64::new(0));
        let tx_screen_audio_bg = Arc::clone(&tx_screen_audio_samples);
        let tx_video_samples = Arc::new(AtomicU64::new(0));
        let tx_video_bg = Arc::clone(&tx_video_samples);
        let tx_screen_video_samples = Arc::new(AtomicU64::new(0));
        let tx_screen_video_bg = Arc::clone(&tx_screen_video_samples);
        let tx_simulcast_by_rid: Arc<std::sync::Mutex<std::collections::HashMap<String, u64>>> =
            Arc::new(std::sync::Mutex::new(std::collections::HashMap::new()));
        let tx_simulcast_bg = Arc::clone(&tx_simulcast_by_rid);
        let keyframe_requested = Arc::clone(&self.keyframe_flag);
        let keyframe_bg = Arc::clone(&keyframe_requested);
        let screen_keyframe_requested = Arc::clone(&self.screen_keyframe_flag);
        let screen_keyframe_bg = Arc::clone(&screen_keyframe_requested);
        let quality = Arc::clone(&self.quality);
        let quality_bg = Arc::clone(&quality);
        let sfu_subscribed_mask_bg = self.sfu_subscribed_mask.clone();
        let negotiated_video_codec = Arc::clone(&self.negotiated_video_codec);
        let negotiated_codec_rx = self.negotiated_codec_tx.subscribe();
        let negotiated_simulcast_rx = self.negotiated_simulcast_tx.subscribe();
        let negotiated_simulcast_bg = self.negotiated_simulcast_tx.subscribe();
        let bwe_enabled = self.bwe_enabled;
        let extended_vp8_descriptor = self.extended_vp8_descriptor;
        let simulcast_bwe_floor_bps = |layer_count: usize, sfu_mask: u8, min_bps: u32| -> u64 {
            if layer_count < 2 {
                u64::from(min_bps)
            } else if crate::sfu_mask_allows_layer(sfu_mask, "f", layer_count) {
                // Keep TWCC minimum above the `f`-layer resume threshold (520 kbps) so str0m
                // can probe out of a transient congestion dip instead of stalling at `q` (~150 kbps).
                // str0m suppresses padding during active overuse and sends 0 padding once media >= floor.
                600_000u64.max(u64::from(min_bps))
            } else if layer_count >= 3 && crate::sfu_mask_allows_layer(sfu_mask, "h", layer_count) {
                300_000u64.max(u64::from(min_bps))
            } else {
                u64::from(min_bps)
            }
        };

        let task = tokio::spawn(async move {
            let mut buf = vec![0u8; 2048];
            let mut audio_clock = RtpTimestampClock::new_randomized(48_000);
            let mut screen_audio_clock = RtpTimestampClock::new_randomized(48_000);
            let video_base_ts = random_initial_rtp_timestamp(90_000);
            let mut video_ts_by_rid: std::collections::HashMap<Option<Rid>, u64> =
                std::collections::HashMap::new();
            let screen_video_base_ts = random_initial_rtp_timestamp(90_000);
            let mut screen_video_ts: u64 = screen_video_base_ts;
            let mut vp8_state_by_rid: std::collections::HashMap<Option<Rid>, (u16, u64)> =
                std::collections::HashMap::new();
            let mut screen_vp8_picture_id: u16 = 0;
            let mut screen_vp8_seq_no: u64 = 1;
            let mut tx_pkts: u64 = 0;
            let mut rx_pkts: u64 = 0;
            let mut send_err_logged = false;
            let mut write_err_logged = false;
            let mut codec_mismatch_logged = false;
            let mut first_video_tx_logged = false;
            let mut first_screen_tx_logged = false;
            let mut first_screen_audio_tx_logged = false;
            let mut fallback_active_rids: std::collections::HashMap<String, Instant> =
                std::collections::HashMap::new();
            let mut audio_mids: HashSet<Mid> = self
                .audio_mid
                .into_iter()
                .chain(self.screen_audio_mid)
                .collect();
            let mut video_mids: HashSet<Mid> = self
                .video_mid
                .into_iter()
                .chain(self.screen_video_mid)
                .collect();
            let mut pending_screen_audio_mid: Option<Mid> = None;
            let mut pending_screen_video_mid: Option<Mid> = None;
            let mut last_video_rx_by_mid: std::collections::HashMap<Mid, Instant> =
                std::collections::HashMap::new();
            let mut last_pli_by_mid: std::collections::HashMap<Mid, Instant> =
                std::collections::HashMap::new();
            let mut pli_watchdog = tokio::time::interval(Duration::from_millis(2500));
            pli_watchdog.set_missed_tick_behavior(tokio::time::MissedTickBehavior::Delay);
            pli_watchdog.tick().await;
            let mut last_bwe_sfu_mask: u8 = crate::SIMULCAST_MASK_ALL;
            let mut dc_id_to_label: std::collections::HashMap<ChannelId, String> =
                std::collections::HashMap::new();
            let mut dc_label_to_id: std::collections::HashMap<String, ChannelId> =
                std::collections::HashMap::new();
            let mut dc_opened_locally: HashSet<String> = HashSet::new();
            let mut pending_dc_sends: std::collections::HashMap<String, Vec<(bool, Vec<u8>)>> =
                std::collections::HashMap::new();
            let mut pending_ended: std::collections::VecDeque<WebRtcInboundSample> =
                std::collections::VecDeque::new();

            loop {
                // Flush any track-ended lifecycle sentinels that previously saw a full media channel
                // so departed remote decoders/players are never leaked.
                while let Some(front) = pending_ended.front() {
                    match inbound_tx.try_send(front.clone()) {
                        Ok(()) => {
                            pending_ended.pop_front();
                        }
                        Err(mpsc::error::TrySendError::Full(_)) => break,
                        Err(mpsc::error::TrySendError::Closed(_)) => {
                            pending_ended.clear();
                            break;
                        }
                    }
                }
                if bwe_enabled
                    && connected_bg.load(Ordering::Relaxed)
                    && let Some(ref mask_atomic) = sfu_subscribed_mask_bg
                {
                    let cur_mask = mask_atomic.load(Ordering::Relaxed);
                    if cur_mask != last_bwe_sfu_mask {
                        let prev_mask = last_bwe_sfu_mask;
                        last_bwe_sfu_mask = cur_mask;
                        let layer_count = negotiated_simulcast_bg.borrow().len();
                        let qcfg = quality_bg.config();
                        let min_bwe = simulcast_bwe_floor_bps(layer_count, cur_mask, qcfg.min_bps);
                        let desired_max =
                            u64::from(qcfg.max_bps.saturating_add(qcfg.audio_reserve_bps));
                        self.rtc
                            .bwe()
                            .set_bitrate(Bitrate::bps(min_bwe), Bitrate::bps(desired_max));
                        // If the SFU just re-subscribed to `h`/`f` after an idle Low-only period,
                        // restore BWE so upper layers don't wait on slow-start probing.
                        let newly_enabled_upper = (cur_mask & !prev_mask)
                            & (crate::SIMULCAST_MASK_H | crate::SIMULCAST_MASK_F)
                            != 0;
                        if newly_enabled_upper && u64::from(quality_bg.target_bps()) < min_bwe {
                            let init = u64::from(qcfg.start_bps).max(min_bwe);
                            self.rtc.bwe().reset(Bitrate::bps(init));
                            quality_bg.on_bwe_estimate(init);
                        }
                    }
                }
                // Drain all str0m outputs until next timeout
                let timeout = loop {
                    match self.rtc.poll_output() {
                        Ok(Output::Timeout(t)) => break t,
                        Ok(Output::Transmit(t)) => {
                            tx_pkts += 1;
                            if tx_pkts <= 20 {
                                debug!(%local_addr, src = %t.source, dest = %t.destination, bytes = t.contents.len(), first_byte = t.contents.first().copied().unwrap_or(0), "WebRTC UDP TX");
                            }
                            if let Some(ref turn) = self.turn_relay
                                && t.source == turn.relayed_addr()
                            {
                                turn.send_to_peer(t.destination, t.contents.to_vec());
                            } else if let Err(e) =
                                self.socket.send_to(&t.contents, t.destination).await
                                && !send_err_logged
                            {
                                send_err_logged = true;
                                warn!(%local_addr, dest = %t.destination, error = %e, "WebRTC UDP send_to error");
                            }
                        }
                        Ok(Output::Event(ev)) => match ev {
                            Event::Connected => {
                                info!(%local_addr, bwe_enabled, "WebRTC ICE + DTLS-SRTP connected!");
                                connected_bg.store(true, Ordering::Relaxed);
                                write_err_logged = false;
                                if bwe_enabled {
                                    let qcfg = quality_bg.config();
                                    let cur_mask = sfu_subscribed_mask_bg
                                        .as_ref()
                                        .map(|m| m.load(Ordering::Relaxed))
                                        .unwrap_or(crate::SIMULCAST_MASK_ALL);
                                    last_bwe_sfu_mask = cur_mask;
                                    let layer_count = negotiated_simulcast_bg.borrow().len();
                                    let min_bwe = simulcast_bwe_floor_bps(
                                        layer_count,
                                        cur_mask,
                                        qcfg.min_bps,
                                    );
                                    self.rtc.bwe().set_bitrate(
                                        Bitrate::bps(min_bwe),
                                        Bitrate::bps(u64::from(
                                            qcfg.max_bps.saturating_add(qcfg.audio_reserve_bps),
                                        )),
                                    );
                                }
                                // Request immediate keyframes once DTLS-SRTP comes up so remote SFUs decode immediately
                                keyframe_bg.store(true, Ordering::Relaxed);
                                screen_keyframe_bg.store(true, Ordering::Relaxed);
                            }
                            Event::EgressBitrateEstimate(bwe_kind) => {
                                let est = match bwe_kind {
                                    BweKind::Twcc { estimate, .. } => {
                                        Some(("TWCC", estimate.as_u64()))
                                    }
                                    BweKind::Remb { estimate, .. } => {
                                        Some(("REMB", estimate.as_u64()))
                                    }
                                    _ => None,
                                };
                                if let Some((source, egress_bps)) = est {
                                    let prev = quality_bg.target_bps();
                                    let next = quality_bg.on_bwe_estimate(egress_bps);
                                    if next.abs_diff(prev) >= (prev / 10).max(20_000) {
                                        info!(
                                            %local_addr,
                                            source,
                                            egress_kbps = egress_bps / 1000,
                                            prev_kbps = prev / 1000,
                                            target_kbps = next / 1000,
                                            tier = quality_bg.tier().label(),
                                            "WebRTC BWE adapted target video bitrate"
                                        );
                                    }
                                }
                            }
                            Event::IceConnectionStateChange(st) => match st {
                                str0m::IceConnectionState::Disconnected => {
                                    warn!(%local_addr, ?st, "WebRTC ICE disconnected (network drop)");
                                    ice_disconnected_bg.store(true, Ordering::Relaxed);
                                }
                                str0m::IceConnectionState::Connected
                                | str0m::IceConnectionState::Completed => {
                                    info!(%local_addr, ?st, "WebRTC ICE connected");
                                    ice_disconnected_bg.store(false, Ordering::Relaxed);
                                }
                                _ => {
                                    debug!(%local_addr, ?st, "WebRTC ICE state change");
                                }
                            },
                            Event::KeyframeRequest(req) => {
                                info!(%local_addr, mid = %req.mid, kind = ?req.kind, "WebRTC remote keyframe request (PLI/FIR)");
                                if self.screen_video_mid == Some(req.mid) {
                                    screen_keyframe_bg.store(true, Ordering::Relaxed);
                                } else {
                                    keyframe_bg.store(true, Ordering::Relaxed);
                                }
                            }
                            Event::MediaAdded(m) => {
                                let can_send = self.rtc.media(m.mid).is_some_and(|med| {
                                    matches!(
                                        med.direction(),
                                        Direction::SendOnly | Direction::SendRecv
                                    )
                                });
                                match m.kind {
                                    MediaKind::Audio => {
                                        if can_send {
                                            self.audio_mid.get_or_insert(m.mid);
                                        }
                                        audio_mids.insert(m.mid);
                                    }
                                    MediaKind::Video => {
                                        if can_send {
                                            self.video_mid.get_or_insert(m.mid);
                                            self.refresh_negotiated_video_codec();
                                        }
                                        video_mids.insert(m.mid);
                                        if let Some(mut writer) = self.rtc.writer(m.mid) {
                                            let _ = writer
                                                .request_keyframe(None, KeyframeRequestKind::Pli);
                                        }
                                    }
                                }
                                info!(mid = %m.mid, kind = ?m.kind, can_send, "WebRTC remote media added");
                            }
                            Event::MediaChanged(c) => {
                                if c.direction == Direction::Inactive {
                                    let was_audio = audio_mids.remove(&c.mid);
                                    let was_video = video_mids.remove(&c.mid);
                                    last_video_rx_by_mid.remove(&c.mid);
                                    last_pli_by_mid.remove(&c.mid);
                                    if was_audio {
                                        let ended =
                                            WebRtcInboundSample::audio_ended(c.mid.to_string());
                                        if let Err(mpsc::error::TrySendError::Full(s)) =
                                            inbound_tx.try_send(ended)
                                        {
                                            pending_ended.push_back(s);
                                        }
                                    }
                                    if was_video {
                                        let ended =
                                            WebRtcInboundSample::video_ended(c.mid.to_string());
                                        if let Err(mpsc::error::TrySendError::Full(s)) =
                                            inbound_tx.try_send(ended)
                                        {
                                            pending_ended.push_back(s);
                                        }
                                    }
                                    debug!(mid = %c.mid, was_audio, was_video, "Pruned inactive WebRTC media mid");
                                }
                            }
                            Event::ChannelOpen(cid, label) => {
                                info!(%local_addr, %label, "WebRTC DataChannel opened");
                                dc_id_to_label.insert(cid, label.clone());
                                dc_label_to_id.insert(label.clone(), cid);
                                if let Some(queued) = pending_dc_sends.remove(&label)
                                    && let Some(mut ch) = self.rtc.channel(cid)
                                {
                                    for (binary, payload) in queued {
                                        let _ = ch.write(binary, &payload);
                                    }
                                }
                            }
                            Event::ChannelData(cd) => {
                                let label = dc_id_to_label
                                    .get(&cd.id)
                                    .cloned()
                                    .unwrap_or_else(|| "_reliable".to_string());
                                if let Err(e) = inbound_data_tx.try_send(WebRtcDataMessage {
                                    label: label.clone(),
                                    binary: cd.binary,
                                    data: cd.data,
                                }) {
                                    warn!(%label, error = %e, "WebRTC inbound DataChannel queue full/closed; dropped message");
                                }
                            }
                            Event::ChannelClose(cid) => {
                                if let Some(label) = dc_id_to_label.remove(&cid) {
                                    dc_label_to_id.remove(&label);
                                }
                            }
                            Event::MediaData(data) => {
                                let now_rx = Instant::now();
                                let kind = if audio_mids.contains(&data.mid) {
                                    rx_audio_bg.fetch_add(1, Ordering::Relaxed);
                                    WebRtcMediaKind::Audio
                                } else {
                                    video_mids.insert(data.mid);
                                    last_video_rx_by_mid.insert(data.mid, now_rx);
                                    rx_video_bg.fetch_add(1, Ordering::Relaxed);
                                    WebRtcMediaKind::Video
                                };
                                let (codec, e2ee_codec) = match data.params.spec().codec {
                                    str0m::format::Codec::Opus => {
                                        ("Opus".to_string(), crate::e2ee::E2eeMediaCodec::Opus)
                                    }
                                    str0m::format::Codec::Vp8 => {
                                        ("Vp8".to_string(), crate::e2ee::E2eeMediaCodec::Vp8)
                                    }
                                    str0m::format::Codec::Vp9 => {
                                        ("Vp9".to_string(), crate::e2ee::E2eeMediaCodec::Vp9)
                                    }
                                    str0m::format::Codec::H264 => {
                                        ("H264".to_string(), crate::e2ee::E2eeMediaCodec::H264)
                                    }
                                    str0m::format::Codec::Av1 => {
                                        ("Av1".to_string(), crate::e2ee::E2eeMediaCodec::Av1)
                                    }
                                    other => (
                                        format!("{other:?}"),
                                        if kind == WebRtcMediaKind::Audio {
                                            crate::e2ee::E2eeMediaCodec::Opus
                                        } else {
                                            crate::e2ee::E2eeMediaCodec::Vp8
                                        },
                                    ),
                                };
                                let payload_bytes: Arc<[u8]> = if let Some(ref cryptor) = self.e2ee
                                    && cryptor.is_enabled()
                                {
                                    let Some(plain) = cryptor.decrypt_frame(e2ee_codec, &data.data)
                                    else {
                                        // Drop frames failing AES-GCM E2EE authentication cleanly
                                        continue;
                                    };
                                    Arc::from(plain)
                                } else {
                                    data.data
                                };
                                rx_samples_bg.fetch_add(1, Ordering::Relaxed);
                                if inbound_tx
                                    .try_send(WebRtcInboundSample {
                                        kind,
                                        mid: data.mid.to_string(),
                                        rid: data.rid.map(|r| r.to_string()),
                                        codec,
                                        data: payload_bytes,
                                        label: None,
                                        ended: false,
                                    })
                                    .is_err()
                                    && kind == WebRtcMediaKind::Video
                                {
                                    let pli_ok = last_pli_by_mid.get(&data.mid).is_none_or(|t| {
                                        now_rx.saturating_duration_since(*t)
                                            >= Duration::from_secs(1)
                                    });
                                    if pli_ok && let Some(mut writer) = self.rtc.writer(data.mid) {
                                        let _ = writer
                                            .request_keyframe(data.rid, KeyframeRequestKind::Pli);
                                        last_pli_by_mid.insert(data.mid, now_rx);
                                    }
                                }
                            }
                            _ => {}
                        },
                        Err(e) => {
                            warn!(error = %e, "WebRTC poll_output error");
                            return;
                        }
                    }
                };

                let now = Instant::now();
                let sleep_dur = timeout.saturating_duration_since(now);

                tokio::select! {
                    _ = pli_watchdog.tick() => {
                        if connected_bg.load(Ordering::Relaxed)
                            && !ice_disconnected_bg.load(Ordering::Relaxed)
                        {
                            let now_w = Instant::now();
                            let stalled: Vec<Mid> = last_video_rx_by_mid
                                .iter()
                                .filter_map(|(&mid, &last_rx)| {
                                    let age = now_w.saturating_duration_since(last_rx);
                                    let pli_ok = last_pli_by_mid
                                        .get(&mid)
                                        .is_none_or(|t| now_w.saturating_duration_since(*t) >= Duration::from_secs(3));
                                    if age >= Duration::from_secs(3) && age <= Duration::from_secs(20) && pli_ok {
                                        Some(mid)
                                    } else {
                                        None
                                    }
                                })
                                .collect();
                            for mid in stalled {
                                if let Some(mut writer) = self.rtc.writer(mid) {
                                    debug!(%local_addr, %mid, "Remote video stalled >3s; requesting RTCP PLI keyframe");
                                    let _ = writer.request_keyframe(None, KeyframeRequestKind::Pli);
                                    last_pli_by_mid.insert(mid, now_w);
                                }
                            }
                        }
                    }
                    _ = tokio::time::sleep(sleep_dur) => {
                        if self.rtc.handle_input(Input::Timeout(Instant::now())).is_err() {
                            break;
                        }
                    }
                    Some((peer_src, data)) = async {
                        match self.turn_relay.as_mut() {
                            Some(t) => t.rx_from_relay.recv().await,
                            None => std::future::pending().await,
                        }
                    } => {
                        if let Some(ref turn) = self.turn_relay {
                            rx_pkts += 1;
                            let elapsed = (started_at.elapsed().as_millis() as u64).max(1);
                            last_rx_elapsed_ms_bg.store(elapsed, Ordering::Relaxed);
                            if let Ok(recv) = Receive::new(
                                str0m::net::Protocol::Udp,
                                peer_src,
                                turn.relayed_addr(),
                                &data,
                            ) && let Err(e) =
                                self.rtc.handle_input(Input::Receive(Instant::now(), recv))
                            {
                                warn!(%peer_src, error = %e, "WebRTC TURN handle_input(Receive) error");
                            }
                        }
                    }
                    res = self.socket.recv_from(&mut buf) => {
                        match res {
                            Ok((n, source)) => {
                                rx_pkts += 1;
                                let elapsed = (started_at.elapsed().as_millis() as u64).max(1);
                                last_rx_elapsed_ms_bg.store(elapsed, Ordering::Relaxed);
                                if rx_pkts <= 20 {
                                    debug!(%local_addr, %source, bytes = n, first_byte = buf.first().copied().unwrap_or(0), "WebRTC UDP RX");
                                }
                                if let Ok(recv) = Receive::new(
                                    str0m::net::Protocol::Udp,
                                    source,
                                    local_addr,
                                    &buf[..n],
                                ) && let Err(e) =
                                    self.rtc.handle_input(Input::Receive(Instant::now(), recv))
                                {
                                    warn!(%local_addr, %source, error = %e, "WebRTC handle_input(Receive) error");
                                }
                            }
                            Err(e) => {
                                warn!(error = %e, "WebRTC UDP recv error");
                                break;
                            }
                        }
                    }
                    Some(ctrl) = control_rx.recv() => {
                        match ctrl {
                            WebRtcControl::AddRemoteCandidate(cand_sdp) => {
                                if let Err(e) = self.add_remote_candidate(&cand_sdp) {
                                    warn!(error = %e, %cand_sdp, "Ignoring invalid trickle ICE candidate");
                                } else {
                                    let _ = self.rtc.handle_input(Input::Timeout(Instant::now()));
                                }
                            }
                            WebRtcControl::AcceptReoffer { offer_sdp, reply } => {
                                if self.pending_offer.is_some() {
                                    let _ = reply.send(Err(MediaError::Pipeline(
                                        "WebRTC SDP glare: local pending offer is awaiting answer".into(),
                                    )));
                                    continue;
                                }
                                let res = SdpOffer::from_sdp_string(&offer_sdp)
                                    .map_err(|e| MediaError::Pipeline(format!("Invalid WebRTC re-offer SDP: {e}")))
                                    .and_then(|offer| {
                                        self.rtc
                                            .sdp_api()
                                            .accept_offer(offer)
                                            .map(|ans| ans.to_sdp_string())
                                            .map_err(|e| MediaError::Pipeline(format!("WebRTC accept_reoffer failed: {e}")))
                                    });
                                if let Ok(ref ans_sdp) = res {
                                    // Detect any secondary outbound video m-section (e.g. Jitsi
                                    // simultaneous screen share `l-v-screen`) negotiated via
                                    // `accept_reoffer` and bind/unbind `self.screen_video_mid`.
                                    let mut cur_is_video = false;
                                    let mut cur_mid: Option<String> = None;
                                    let mut cur_sends = false;
                                    let mut found_screen_mid: Option<Mid> = None;
                                    let flush_sec = |is_vid: bool,
                                                     mid_opt: &Option<String>,
                                                     sends: bool,
                                                     v_mid: Option<Mid>,
                                                     out: &mut Option<Mid>| {
                                        if is_vid
                                            && sends
                                            && let Some(m_str) = mid_opt.as_deref()
                                        {
                                            let m = Mid::from(m_str);
                                            if v_mid != Some(m) && out.is_none() {
                                                *out = Some(m);
                                            }
                                        }
                                    };
                                    for raw_l in ans_sdp.lines() {
                                        let t = raw_l.trim();
                                        if t.starts_with("m=") {
                                            flush_sec(
                                                cur_is_video,
                                                &cur_mid,
                                                cur_sends,
                                                self.video_mid,
                                                &mut found_screen_mid,
                                            );
                                            cur_is_video = t.starts_with("m=video");
                                            cur_mid = None;
                                            cur_sends = false;
                                        } else if let Some(m_val) = t.strip_prefix("a=mid:") {
                                            cur_mid = Some(m_val.trim().to_string());
                                        } else if t == "a=sendonly" || t == "a=sendrecv" {
                                            cur_sends = true;
                                        }
                                    }
                                    flush_sec(
                                        cur_is_video,
                                        &cur_mid,
                                        cur_sends,
                                        self.video_mid,
                                        &mut found_screen_mid,
                                    );
                                    if let Some(smid) = found_screen_mid {
                                        if self.screen_video_mid != Some(smid) {
                                            info!(%local_addr, mid = %smid, "WebRTC accept_reoffer bound secondary outbound ScreenVideo mid");
                                            self.screen_video_mid = Some(smid);
                                            video_mids.insert(smid);
                                            screen_keyframe_bg.store(true, Ordering::Relaxed);
                                        }
                                    } else if self.screen_video_mid.is_some() {
                                        self.screen_video_mid = None;
                                    }
                                    self.refresh_negotiated_video_codec();
                                }
                                let _ = reply.send(res);
                            }
                            WebRtcControl::AddAudioTrack {
                                stream_id,
                                track_id,
                                reply,
                            } => {
                                if self.pending_offer.is_some() {
                                    let _ = reply.send(Err(MediaError::Pipeline(
                                        "WebRTC SDP renegotiation already in progress".into(),
                                    )));
                                    continue;
                                }
                                let mut change = self.rtc.sdp_api();
                                let new_mid = change.add_media(
                                    MediaKind::Audio,
                                    Direction::SendOnly,
                                    Some(stream_id),
                                    Some(track_id),
                                    None,
                                );
                                let res = match change.apply() {
                                    Some((offer, pending)) => {
                                        self.pending_offer = Some(pending);
                                        pending_screen_audio_mid = Some(new_mid);
                                        audio_mids.insert(new_mid);
                                        Ok((new_mid.to_string(), offer.to_sdp_string()))
                                    }
                                    None => Err(MediaError::Pipeline(
                                        "str0m add_media(Audio) produced no SDP offer".into(),
                                    )),
                                };
                                let _ = reply.send(res);
                            }
                            WebRtcControl::AddVideoTrack {
                                stream_id,
                                track_id,
                                reply,
                            } => {
                                if self.pending_offer.is_some() {
                                    let _ = reply.send(Err(MediaError::Pipeline(
                                        "WebRTC SDP renegotiation already in progress".into(),
                                    )));
                                    continue;
                                }
                                let mut change = self.rtc.sdp_api();
                                let new_mid = change.add_media(
                                    MediaKind::Video,
                                    Direction::SendOnly,
                                    Some(stream_id),
                                    Some(track_id),
                                    None,
                                );
                                let res = match change.apply() {
                                    Some((offer, pending)) => {
                                        self.pending_offer = Some(pending);
                                        pending_screen_video_mid = Some(new_mid);
                                        video_mids.insert(new_mid);
                                        Ok((new_mid.to_string(), offer.to_sdp_string()))
                                    }
                                    None => Err(MediaError::Pipeline(
                                        "str0m add_media produced no SDP offer".into(),
                                    )),
                                };
                                let _ = reply.send(res);
                            }
                            WebRtcControl::ApplyAnswer { answer_sdp, reply } => {
                                let res = self.apply_answer(&answer_sdp);
                                if res.is_ok() {
                                    if let Some(mid) = pending_screen_audio_mid.take() {
                                        self.screen_audio_mid = Some(mid);
                                    }
                                    if let Some(mid) = pending_screen_video_mid.take() {
                                        self.screen_video_mid = Some(mid);
                                        screen_keyframe_bg.store(true, Ordering::Relaxed);
                                    }
                                    let _ = self.rtc.handle_input(Input::Timeout(Instant::now()));
                                } else {
                                    pending_screen_audio_mid = None;
                                    pending_screen_video_mid = None;
                                }
                                let _ = reply.send(res);
                            }
                            WebRtcControl::SetMediaDirection {
                                mid,
                                direction,
                                reply,
                            } => {
                                if self.pending_offer.is_some() {
                                    let _ = reply.send(Err(MediaError::Pipeline(
                                        "WebRTC SDP renegotiation already in progress".into(),
                                    )));
                                    continue;
                                }
                                let mid_val = Mid::from(mid.as_str());
                                let mut change = self.rtc.sdp_api();
                                change.set_direction(mid_val, direction.to_str0m());
                                let res = match change.apply() {
                                    Some((offer, pending)) => {
                                        self.pending_offer = Some(pending);
                                        Ok(offer.to_sdp_string())
                                    }
                                    None => Err(MediaError::Pipeline(
                                        "str0m set_direction produced no SDP re-offer".into(),
                                    )),
                                };
                                let _ = reply.send(res);
                            }
                            WebRtcControl::SetActiveVideoMid(mid_str) => {
                                self.video_mid = Some(Mid::from(mid_str.as_str()));
                            }
                            WebRtcControl::RequestRemoteKeyframes => {
                                let now_w = Instant::now();
                                for &mid in &video_mids {
                                    if let Some(mut writer) = self.rtc.writer(mid) {
                                        let _ = writer.request_keyframe(None, KeyframeRequestKind::Pli);
                                        last_pli_by_mid.insert(mid, now_w);
                                    }
                                }
                            }
                            WebRtcControl::SendData {
                                label,
                                binary,
                                data,
                            } => {
                                if let Some(&cid) = dc_label_to_id.get(&label) {
                                    if let Some(mut ch) = self.rtc.channel(cid)
                                        && let Err(e) = ch.write(binary, &data)
                                    {
                                        warn!(%local_addr, %label, error = %e, "WebRTC DataChannel write failed");
                                    }
                                } else {
                                    // If we accepted an offer with `m=application` (e.g., Jitsi JVB
                                    // `<sctp role="server"/>`), initiate an in-band DCEP DataChannel
                                    // open locally so SCTP connects and `Event::ChannelOpen` fires.
                                    if dc_opened_locally.insert(label.clone()) {
                                        let cfg = str0m::channel::ChannelConfig {
                                            label: label.clone(),
                                            ..Default::default()
                                        };
                                        self.rtc.direct_api().create_data_channel(cfg);
                                        let _ = self
                                            .rtc
                                            .handle_input(Input::Timeout(Instant::now()));
                                    }
                                    let q = pending_dc_sends.entry(label).or_default();
                                    if q.len() < 32 {
                                        q.push((binary, data));
                                    }
                                }
                            }
                            WebRtcControl::Disconnect { reply } => {
                                let _ = self.rtc.close();
                                let _ = self.rtc.handle_input(Input::Timeout(Instant::now()));
                                for _ in 0..32 {
                                    match self.rtc.poll_output() {
                                        Ok(Output::Transmit(t)) => {
                                            if let Some(ref turn) = self.turn_relay
                                                && t.source == turn.relayed_addr()
                                            {
                                                turn.send_to_peer(
                                                    t.destination,
                                                    t.contents.to_vec(),
                                                );
                                            } else {
                                                let _ = self
                                                    .socket
                                                    .send_to(&t.contents, t.destination)
                                                    .await;
                                            }
                                        }
                                        Ok(Output::Timeout(_)) | Err(_) => break,
                                        Ok(Output::Event(_)) => {}
                                    }
                                }
                                let _ = reply.send(());
                                break;
                            }
                        }
                    }
                    Some(sample) = outbound_rx.recv() => {
                        let mid_opt = match sample.kind {
                            WebRtcMediaKind::Audio => self.audio_mid,
                            WebRtcMediaKind::ScreenAudio => self.screen_audio_mid,
                            WebRtcMediaKind::Video => self.video_mid,
                            WebRtcMediaKind::ScreenVideo => self.screen_video_mid,
                        };
                        if let Some(mid) = mid_opt {
                            // Resolve effective simulcast RID against negotiated `rids_tx()` on `mid`:
                            // - Simulcast negotiated (`Rids::Specific`): validate requested RID, or route
                            //   untagged frames (`sample.rid == None`) to the highest negotiated layer.
                            // - Non-simulcast (`Rids::None`): if a multi-layer sender pushes `q`/`h`/`f`,
                            //   forward only the highest layer (`"f"`) stripped of RID for seamless fallback.
                            let effective_rid: Option<Rid> = if sample.kind == WebRtcMediaKind::Video {
                                match self.rtc.media(mid).map(|m| m.rids_tx()) {
                                    Some(Rids::Specific(allowed)) => {
                                        if let Some(ref wanted_str) = sample.rid {
                                            let wanted = Rid::from(wanted_str.as_str());
                                            if allowed.contains(&wanted) {
                                                Some(wanted)
                                            } else {
                                                continue;
                                            }
                                        } else {
                                            // Route untagged single-layer frames onto the base
                                            // simulcast layer (`q`, first SSRC) so SFUs like JVB
                                            // and LiveKit always have an active primary stream.
                                            allowed.first().copied()
                                        }
                                    }
                                    Some(Rids::Any) => sample.rid.as_deref().map(Rid::from),
                                    _ => {
                                        if let Some(ref wanted_str) = sample.rid {
                                            // Non-simulcast answerer fallback (`C2.2`): track all
                                            // recently-active RIDs (450 ms window) and forward only
                                            // the highest active RID (`"f" > "h" > "q"`) so 2-layer
                                            // configs and low-BWE `"f"`-suspended states never black out!
                                            let now_fb = Instant::now();
                                            fallback_active_rids
                                                .insert(wanted_str.clone(), now_fb);
                                            fallback_active_rids.retain(|_, t| {
                                                now_fb.saturating_duration_since(*t)
                                                    <= Duration::from_millis(450)
                                            });
                                            let rid_rank = |r: &str| -> u8 {
                                                match r {
                                                    "f" => 3,
                                                    "h" => 2,
                                                    "q" => 1,
                                                    _ => 0,
                                                }
                                            };
                                            let best_rank = fallback_active_rids
                                                .keys()
                                                .map(|k| rid_rank(k))
                                                .max()
                                                .unwrap_or(0);
                                            if rid_rank(wanted_str) < best_rank {
                                                continue;
                                            }
                                        }
                                        None
                                    }
                                }
                            } else {
                                None
                            };

                            let now_sample = Instant::now();
                            let (clock_hz, ts) = match sample.kind {
                                WebRtcMediaKind::Audio => (
                                    48_000u32,
                                    audio_clock.next_timestamp(now_sample, sample.duration_ms),
                                ),
                                WebRtcMediaKind::ScreenAudio => (
                                    48_000u32,
                                    screen_audio_clock
                                        .next_timestamp(now_sample, sample.duration_ms),
                                ),
                                WebRtcMediaKind::Video => {
                                    let entry = video_ts_by_rid
                                        .entry(effective_rid)
                                        .or_insert(video_base_ts);
                                    let t = if let Some(pts_90k) = sample.rtp_pts_90k {
                                        let shifted = video_base_ts.wrapping_add(pts_90k);
                                        let next = shifted.max(*entry);
                                        *entry = next.wrapping_add(1);
                                        next
                                    } else {
                                        let cur = *entry;
                                        *entry =
                                            entry.wrapping_add((sample.duration_ms as u64) * 90);
                                        cur
                                    };
                                    (90_000u32, t)
                                }
                                WebRtcMediaKind::ScreenVideo => {
                                    let t = if let Some(pts_90k) = sample.rtp_pts_90k {
                                        let shifted = screen_video_base_ts.wrapping_add(pts_90k);
                                        let next = shifted.max(screen_video_ts);
                                        screen_video_ts = next.wrapping_add(1);
                                        next
                                    } else {
                                        let cur = screen_video_ts;
                                        screen_video_ts = screen_video_ts
                                            .wrapping_add((sample.duration_ms as u64) * 90);
                                        cur
                                    };
                                    (90_000u32, t)
                                }
                            };
                            let fallback_pt = self
                                .rtc
                                .media(mid)
                                .and_then(|m| m.remote_pts().first().copied());
                            if let Some(writer) = self.rtc.writer(mid) {
                                let is_video_kind = matches!(
                                    sample.kind,
                                    WebRtcMediaKind::Video | WebRtcMediaKind::ScreenVideo
                                );
                                let chosen = if is_video_kind {
                                    if let Some(wanted) = sample.codec {
                                        let str0m_wanted = match wanted {
                                            VideoCodec::H264 => str0m::format::Codec::H264,
                                            VideoCodec::Vp8 => str0m::format::Codec::Vp8,
                                            VideoCodec::Vp9 => str0m::format::Codec::Vp9,
                                            VideoCodec::Av1 => str0m::format::Codec::Av1,
                                        };
                                        writer
                                            .payload_params()
                                            .find(|p| p.spec().codec == str0m_wanted)
                                            .map(|p| (p.pt(), p.spec().codec))
                                    } else {
                                        writer
                                            .payload_params()
                                            .find(|p| p.spec().codec != str0m::format::Codec::Rtx)
                                            .map(|p| (p.pt(), p.spec().codec))
                                            .or_else(|| {
                                                fallback_pt.map(|pt| (pt, str0m::format::Codec::Vp8))
                                            })
                                    }
                                } else {
                                    writer
                                        .payload_params()
                                        .find(|p| p.spec().codec != str0m::format::Codec::Rtx)
                                        .map(|p| (p.pt(), p.spec().codec))
                                        .or_else(|| {
                                            fallback_pt.map(|pt| (pt, str0m::format::Codec::Opus))
                                        })
                                };
                                if let Some((pt, negotiated_codec)) = chosen {
                                    let is_vp8 = is_video_kind
                                        && negotiated_codec == str0m::format::Codec::Vp8;
                                    // Frame-level SFrame / LiveKit / Jitsi AES-128-GCM E2EE
                                    let wire_data = if let Some(ref cryptor) = self.e2ee
                                        && cryptor.is_enabled()
                                    {
                                        let e2ee_codec = match negotiated_codec {
                                            str0m::format::Codec::Opus => {
                                                crate::e2ee::E2eeMediaCodec::Opus
                                            }
                                            str0m::format::Codec::Vp8 => {
                                                crate::e2ee::E2eeMediaCodec::Vp8
                                            }
                                            str0m::format::Codec::Vp9 => {
                                                crate::e2ee::E2eeMediaCodec::Vp9
                                            }
                                            str0m::format::Codec::H264 => {
                                                crate::e2ee::E2eeMediaCodec::H264
                                            }
                                            str0m::format::Codec::Av1 => {
                                                crate::e2ee::E2eeMediaCodec::Av1
                                            }
                                            _ => crate::e2ee::E2eeMediaCodec::Opus,
                                        };
                                        match cryptor.encrypt_frame(
                                            e2ee_codec,
                                            ts as u32,
                                            &sample.data,
                                        ) {
                                            Some(enc) => enc,
                                            None => sample.data,
                                        }
                                    } else {
                                        sample.data
                                    };
                                    let sample_len = wire_data.len();
                                    let is_keyframe = is_video_kind
                                        && if is_vp8 {
                                            wire_data.first().is_some_and(|b| (b & 0x01) == 0)
                                        } else {
                                            true
                                        };
                                    let res: std::result::Result<(), String> = if is_vp8
                                        && extended_vp8_descriptor
                                    {
                                        // mediasoup 3.14.x AND LiveKit VP8 SFU forwarding benefit from
                                        // RFC 7741 extended 15-bit PictureID (`X=1, I=1, M=1`).
                                        // `str0m`'s `DirectApi::stream_tx_by_mid(mid, effective_rid)`
                                        // automatically stamps both `sdes:mid` and `sdes:rtp-stream-id`
                                        // (`rid`) RTP header extensions per simulcast layer!
                                        let (pic_id, seq_start) =
                                            if sample.kind == WebRtcMediaKind::ScreenVideo {
                                                let pid = screen_vp8_picture_id;
                                                screen_vp8_picture_id =
                                                    pid.wrapping_add(1) & 0x7FFF;
                                                let total = wire_data.len().div_ceil(1160) as u64;
                                                let s = screen_vp8_seq_no;
                                                screen_vp8_seq_no =
                                                    screen_vp8_seq_no.wrapping_add(total);
                                                (pid, s)
                                            } else {
                                                let st = vp8_state_by_rid
                                                    .entry(effective_rid)
                                                    .or_insert((0, 1));
                                                let pid = st.0;
                                                st.0 = pid.wrapping_add(1) & 0x7FFF;
                                                let total = wire_data.len().div_ceil(1160) as u64;
                                                let s = st.1;
                                                st.1 = st.1.wrapping_add(total);
                                                (pid, s)
                                            };
                                        let now_wc = Instant::now();
                                        let rtp_ts = ts as u32;
                                        if let Some(stream) = self
                                            .rtc
                                            .direct_api()
                                            .stream_tx_by_mid(mid, effective_rid)
                                        {
                                            const MAX_VP8_PAYLOAD: usize = 1160;
                                            let mut pkt_buf = [0u8; MAX_VP8_PAYLOAD + 4];
                                            let pid_hi = 0x80 | ((pic_id >> 8) as u8 & 0x7F);
                                            let pid_lo = (pic_id & 0xFF) as u8;
                                            let total_chunks =
                                                wire_data.len().div_ceil(MAX_VP8_PAYLOAD);
                                            for (idx, chunk) in
                                                wire_data.chunks(MAX_VP8_PAYLOAD).enumerate()
                                            {
                                                let seq =
                                                    SeqNo::from(seq_start.wrapping_add(idx as u64));
                                                pkt_buf[0] = if idx == 0 { 0x90 } else { 0x80 };
                                                pkt_buf[1] = 0x80;
                                                pkt_buf[2] = pid_hi;
                                                pkt_buf[3] = pid_lo;
                                                let end = 4 + chunk.len();
                                                pkt_buf[4..end].copy_from_slice(chunk);
                                                stream.write_rtp(
                                                    RtpWrite::new(
                                                        pt,
                                                        seq,
                                                        rtp_ts,
                                                        now_wc,
                                                        &pkt_buf[..end],
                                                    )
                                                    .marker(idx + 1 == total_chunks)
                                                    .nackable(true),
                                                );
                                            }
                                            let _ = self
                                                .rtc
                                                .handle_input(Input::Timeout(Instant::now()));
                                            Ok(())
                                        } else {
                                            Err("no StreamTx for video mid/rid".into())
                                        }
                                    } else {
                                        let writer = if let Some(rid) = effective_rid {
                                            writer.rid(rid)
                                        } else {
                                            writer
                                        };
                                        writer
                                            .write(
                                                pt,
                                                Instant::now(),
                                                str0m::media::MediaTime::new(
                                                    ts,
                                                    str0m::media::Frequency::new(clock_hz).unwrap(),
                                                ),
                                                wire_data,
                                            )
                                            .map_err(|e| e.to_string())
                                    };
                                    match res {
                                        Ok(()) => match sample.kind {
                                            WebRtcMediaKind::Audio => {
                                                tx_audio_bg.fetch_add(1, Ordering::Relaxed);
                                            }
                                            WebRtcMediaKind::ScreenAudio => {
                                                tx_audio_bg.fetch_add(1, Ordering::Relaxed);
                                                let n = tx_screen_audio_bg
                                                    .fetch_add(1, Ordering::Relaxed)
                                                    + 1;
                                                if !first_screen_audio_tx_logged
                                                    && connected_bg.load(Ordering::Relaxed)
                                                {
                                                    first_screen_audio_tx_logged = true;
                                                    info!(
                                                        %local_addr,
                                                        ?pt,
                                                        bytes = sample_len,
                                                        pkt_num = n,
                                                        "WebRTC sending outbound screen-share audio over DTLS-SRTP"
                                                    );
                                                }
                                            }
                                            WebRtcMediaKind::Video => {
                                                if let Some(rid) = effective_rid
                                                    && let Ok(mut map) = tx_simulcast_bg.lock()
                                                {
                                                    *map.entry(rid.to_string()).or_insert(0) += 1;
                                                }
                                                let n = tx_video_bg.fetch_add(1, Ordering::Relaxed) + 1;
                                                if !first_video_tx_logged
                                                    && connected_bg.load(Ordering::Relaxed)
                                                {
                                                    first_video_tx_logged = true;
                                                    info!(
                                                        %local_addr,
                                                        ?pt,
                                                        ?negotiated_codec,
                                                        rid = ?effective_rid,
                                                        bytes = sample_len,
                                                        is_keyframe,
                                                        frame_num = n,
                                                        "WebRTC sending outbound video over DTLS-SRTP"
                                                    );
                                                }
                                            }
                                            WebRtcMediaKind::ScreenVideo => {
                                                tx_video_bg.fetch_add(1, Ordering::Relaxed);
                                                let n = tx_screen_video_bg
                                                    .fetch_add(1, Ordering::Relaxed)
                                                    + 1;
                                                if !first_screen_tx_logged
                                                    && connected_bg.load(Ordering::Relaxed)
                                                {
                                                    first_screen_tx_logged = true;
                                                    info!(
                                                        %local_addr,
                                                        ?pt,
                                                        ?negotiated_codec,
                                                        bytes = sample_len,
                                                        is_keyframe,
                                                        frame_num = n,
                                                        "WebRTC sending outbound screen share over DTLS-SRTP"
                                                    );
                                                }
                                            }
                                        },
                                        Err(e) if !write_err_logged => {
                                            write_err_logged = true;
                                            warn!(error = %e, ?pt, kind = ?sample.kind, "WebRTC writer.write error");
                                        }
                                        Err(_) => {}
                                    }
                                } else if is_video_kind && !codec_mismatch_logged {
                                    codec_mismatch_logged = true;
                                    warn!(
                                        %local_addr,
                                        wanted_codec = ?sample.codec,
                                        kind = ?sample.kind,
                                        "Dropping outbound WebRTC video sample: codec not negotiated on transceiver"
                                    );
                                }
                            }
                        }
                    }
                }
            }
        });

        WebRtcHandle {
            local_addr,
            outbound_tx,
            inbound_rx,
            inbound_data_rx,
            control_tx,
            connected,
            ice_disconnected,
            started_at,
            last_rx_elapsed_ms,
            rx_samples,
            rx_audio_samples,
            rx_video_samples,
            tx_audio_samples,
            tx_screen_audio_samples,
            tx_video_samples,
            tx_screen_video_samples,
            tx_simulcast_by_rid,
            keyframe_requested,
            screen_keyframe_requested,
            quality,
            negotiated_video_codec,
            negotiated_codec_rx,
            negotiated_simulcast_rx,
            task,
        }
    }
}

/// Generates a randomized non-zero initial RTP timestamp per RFC 3550 §5.1 using OS-seeded entropy.
fn random_initial_rtp_timestamp(min_floor: u64) -> u64 {
    use std::collections::hash_map::RandomState;
    use std::hash::{BuildHasher, Hasher};
    let mut h = RandomState::new().build_hasher();
    h.write_u64(min_floor);
    let raw = (h.finish() as u32 & 0x7FFF_FFFF) as u64;
    raw.max(min_floor)
}

/// Monotonic RTP sample clock that advances smoothly by exact frame durations during contiguous
/// capture and catches up to wall-clock elapsed time after mute/DTX silence gaps so `str0m`'s
/// RTCP Sender Report NTP↔RTP mapping never jumps backwards on unmute.
struct RtpTimestampClock {
    clock_hz: u64,
    next_ts: u64,
    last_sent_at: Option<Instant>,
    last_duration_ms: u32,
}

impl RtpTimestampClock {
    fn new_randomized(clock_hz: u64) -> Self {
        Self {
            clock_hz,
            next_ts: random_initial_rtp_timestamp(clock_hz),
            last_sent_at: None,
            last_duration_ms: 0,
        }
    }

    fn next_timestamp(&mut self, now: Instant, duration_ms: u32) -> u64 {
        let dur_ticks = (duration_ms as u64).saturating_mul(self.clock_hz) / 1000;
        if let Some(prev_at) = self.last_sent_at {
            let elapsed = now.saturating_duration_since(prev_at);
            let gap_threshold_ms = ((self.last_duration_ms.max(20) as u64) * 4).max(200);
            if elapsed.as_millis() as u64 > gap_threshold_ms {
                let elapsed_ticks = (elapsed.as_secs_f64() * self.clock_hz as f64).round() as u64;
                let prev_dur_ticks =
                    (self.last_duration_ms as u64).saturating_mul(self.clock_hz) / 1000;
                let extra_ticks = elapsed_ticks.saturating_sub(prev_dur_ticks);
                self.next_ts = self.next_ts.wrapping_add(extra_ticks);
            }
        }
        let ts = self.next_ts;
        self.next_ts = self.next_ts.wrapping_add(dur_ticks.max(1));
        self.last_sent_at = Some(now);
        self.last_duration_ms = duration_ms;
        ts
    }
}
