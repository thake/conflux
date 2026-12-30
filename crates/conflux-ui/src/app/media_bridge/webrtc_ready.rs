use super::slot_book::{IDLE_VIDEO_TTL, RemoteVideoSlotBook, max_video_decoder_tiles};
use super::*;
use conflux_media::webrtc::{WebRtcInboundPayload, WebRtcMediaKind};

pub(super) fn handle_webrtc_media_ready(
    ctx: &Rc<AppContext>,
    start_gen: u64,
    mut bridge: conflux_core::ConferenceMediaBridge,
) {
    let media = Rc::clone(&ctx.media);
    let mic_btn_for_media = ctx.meeting.mic_btn.clone();
    let e2ee_badge_for_loop = ctx.header.e2ee_badge.clone();
    let cam_btn_for_media = ctx.meeting.cam_btn.clone();
    let reaction_gen_for_loop = Rc::clone(&ctx.reaction_toast_gen);
    let reaction_toast_for_loop = ctx.meeting.reaction_toast_label.clone();
    let rt_for_media = Arc::clone(&ctx.rt);
    let session_gen_for_loop = Arc::clone(&ctx.session_gen);
    let stack = ctx.stack.clone();
    let tx_for_media = ctx.ui_tx.clone();
    let webrtc_start_gen_for_loop = Arc::clone(&ctx.webrtc_start_gen);

    let cur_gen = webrtc_start_gen_for_loop.load(std::sync::atomic::Ordering::SeqCst);
    let cur_page = stack.visible_child_name();
    if start_gen != cur_gen || cur_page.as_deref() != Some("meeting") {
        let _ = bridge
            .cmd_tx
            .try_send(conflux_core::WebRtcMediaCommand::Close);
        if start_gen == cur_gen {
            let mut m = media.borrow_mut();
            m.webrtc_media_started = false;
            if cur_page.as_deref() == Some("lobby") {
                m.webrtc_media_pending = true;
            }
            drop(m);
            ctx.sync_session_machine_media();
        }
        return;
    }
    ctx.session_sm.borrow_mut().sync_page(Page::Meeting);
    let sgen = session_gen_for_loop.load(std::sync::atomic::Ordering::SeqCst);
    let sm_fx = ctx.drive_session(SessionInput::WebRtcMediaReady {
        session_gen: sgen,
        start_gen,
    });
    if sm_fx.contains(&SessionEffect::DropStaleEvent) {
        let _ = bridge
            .cmd_tx
            .try_send(conflux_core::WebRtcMediaCommand::Close);
        return;
    }
    let (join_muted, cam_wanted, mic_dev, spk_dev, audio_dsp_handle, aec_clock) = {
        let mut m = media.borrow_mut();
        let cam = m.prejoin_cam_wanted;
        m.prejoin_cam_wanted = false;
        m.webrtc_media_started = true;
        let probe_name = format!(
            "conflux-webrtc-echo-probe-{}",
            std::time::SystemTime::now()
                .duration_since(std::time::UNIX_EPOCH)
                .map(|d| d.subsec_nanos())
                .unwrap_or(1)
        );
        let aec_clock = conflux_media::WebRtcAecClock::new(probe_name);
        m.webrtc_aec_clock = Some(aec_clock.clone());
        (
            m.prejoin_join_muted,
            cam,
            m.selected_mic.clone(),
            m.selected_speaker.clone(),
            Arc::clone(&m.audio_dsp),
            aec_clock,
        )
    };
    // Spawn background inbound playback FIRST on the shared `WebRtcAecClock` so `webrtcechoprobe`
    // registers on the exact same monotonic clock & base_time before `webrtcdsp` attaches!
    let tx_gal = tx_for_media.clone();
    let speaker_muted_flag = Arc::clone(&media.borrow().webrtc_speaker_muted);
    let audio_rx_counter = Arc::clone(&media.borrow().webrtc_audio_rx_packets);
    audio_rx_counter.store(0, std::sync::atomic::Ordering::Relaxed);
    speaker_muted_flag.store(false, std::sync::atomic::Ordering::Relaxed);
    let (spk_dev_tx, mut spk_dev_rx) =
        tokio::sync::watch::channel::<Option<String>>(spk_dev.clone());
    let aec_clock_rx = aec_clock.clone();
    let initial_audio_player = WebRtcAudioPlayer::start_with_mute_and_aec(
        spk_dev.as_deref(),
        Arc::clone(&speaker_muted_flag),
        Some(&aec_clock_rx),
    )
    .ok();
    let effective_mic_muted = if !ctx.can_audio.get() {
        media.borrow_mut().webrtc_mic_wanted_muted = true;
        true
    } else {
        match WebRtcMicSender::start_with_dsp_and_aec(
            bridge.outbound_tx.clone(),
            mic_dev.as_deref(),
            join_muted,
            audio_dsp_handle,
            Some(&aec_clock),
        ) {
            Ok(mic) => {
                {
                    let mut m = media.borrow_mut();
                    m.webrtc_mic = Some(mic);
                    m.webrtc_mic_wanted_muted = join_muted;
                }
                let mic_lbl = tr(if join_muted { "dock.muted" } else { "dock.mic" });
                set_dock_btn_state(
                    &mic_btn_for_media,
                    if join_muted {
                        "microphone-disabled-symbolic"
                    } else {
                        "audio-input-microphone-symbolic"
                    },
                    &mic_lbl,
                    if join_muted {
                        DockStyle::Danger
                    } else {
                        DockStyle::Normal
                    },
                );
                join_muted
            }
            Err(e) => {
                error!(error = %e, "Failed to start WebRTC Opus mic sender");
                media.borrow_mut().webrtc_mic_wanted_muted = true;
                set_dock_btn_state(
                    &mic_btn_for_media,
                    "microphone-disabled-symbolic",
                    &tr("dock.muted"),
                    DockStyle::Danger,
                );
                let toast_gen = reaction_gen_for_loop.get().wrapping_add(1);
                reaction_gen_for_loop.set(toast_gen);
                reaction_toast_for_loop.set_text(&format!("Microphone unavailable: {e}"));
                reaction_toast_for_loop.set_visible(true);
                let toast_w = reaction_toast_for_loop.downgrade();
                let gen_ref = Rc::clone(&reaction_gen_for_loop);
                glib::timeout_add_seconds_local_once(5, move || {
                    if gen_ref.get() == toast_gen
                        && let Some(lbl) = toast_w.upgrade()
                    {
                        lbl.set_visible(false);
                    }
                });
                true
            }
        }
    };
    let _ = bridge
        .cmd_tx
        .try_send(conflux_core::WebRtcMediaCommand::SetMicMuted(
            effective_mic_muted,
        ));
    if !cam_wanted || !ctx.can_video.get() {
        let _ = bridge
            .cmd_tx
            .try_send(conflux_core::WebRtcMediaCommand::SetCameraActive {
                active: false,
                width: 0,
                height: 0,
            });
    }

    let initial_codec = *bridge.negotiated_video_codec.borrow();
    let initial_sim_rids = bridge.negotiated_simulcast_rids.borrow().clone();
    let mut codec_rx = bridge.negotiated_video_codec.clone();
    let mut sim_rids_rx = bridge.negotiated_simulcast_rids.clone();
    let mut cur_spk_dev = spk_dev;
    let rx_session_gen = session_gen_for_loop.load(std::sync::atomic::Ordering::SeqCst);
    let rx_webrtc_gen = start_gen;
    let rx_task = rt_for_media.spawn(async move {
        const MAX_AUDIO_PLAYERS: usize = 16;
        const IDLE_AUDIO_TTL: std::time::Duration = std::time::Duration::from_secs(60);

        /// Moves all GStreamer decoder/audio pipelines onto a blocking worker thread on drop
        /// (including when `rx_task` is aborted on Leave/Lobby/Breakout) so `set_state(Null)`
        /// never stalls Tokio worker threads.
        struct RxMediaOwned {
            primary_audio_player: Option<WebRtcAudioPlayer>,
            audio_players: HashMap<String, (WebRtcAudioPlayer, std::time::Instant)>,
            video_tiles: HashMap<
                String,
                (u32, bool, WebRtcVideoDecoderTile, std::time::Instant, bool),
            >,
        }
        impl Drop for RxMediaOwned {
            fn drop(&mut self) {
                let primary = self.primary_audio_player.take();
                let audio = std::mem::take(&mut self.audio_players);
                let video = std::mem::take(&mut self.video_tiles);
                if (primary.is_some() || !audio.is_empty() || !video.is_empty())
                    && let Ok(handle) = tokio::runtime::Handle::try_current()
                {
                    handle.spawn_blocking(move || {
                        drop(video);
                        drop(audio);
                        drop(primary);
                    });
                }
            }
        }
        let drop_blocking = |item: WebRtcAudioPlayer| {
            tokio::task::spawn_blocking(move || drop(item));
        };
        let drop_tile_blocking = |item: WebRtcVideoDecoderTile| {
            tokio::task::spawn_blocking(move || drop(item));
        };

        enum RxStartOutcome {
            SpeakerPrimary {
                spk_gen: u64,
                player: Option<WebRtcAudioPlayer>,
            },
            Audio {
                mid: String,
                seq: u64,
                spk_gen: u64,
                use_aec: bool,
                first_opus: Arc<[u8]>,
                player: Option<WebRtcAudioPlayer>,
            },
            Video {
                mid: String,
                seq: u64,
                label: Option<String>,
                is_ss: bool,
                sw_fallback: bool,
                existing_ssrc: Option<u32>,
                first_frame: Arc<[u8]>,
                result: Result<WebRtcVideoDecoderTile, String>,
            },
        }

        let mut owned = RxMediaOwned {
            primary_audio_player: initial_audio_player,
            audio_players: HashMap::new(),
            video_tiles: HashMap::new(),
        };
        let mut aec_probe_mid: Option<String> = None;
        let mut slot_book = RemoteVideoSlotBook::default();
        let mut start_tasks: tokio::task::JoinSet<RxStartOutcome> = tokio::task::JoinSet::new();
        let mut starting_video_mids: HashMap<String, u64> = HashMap::new();
        let mut starting_audio_mids: HashMap<String, u64> = HashMap::new();
        let mut rx_start_seq: u64 = 0;
        let mut spk_gen: u64 = 0;
        let mut audio_reap_tick = tokio::time::interval(std::time::Duration::from_secs(15));
        audio_reap_tick.set_missed_tick_behavior(tokio::time::MissedTickBehavior::Delay);
        audio_reap_tick.tick().await;
        loop {
            tokio::select! {
                Some(join_res) = start_tasks.join_next(), if !start_tasks.is_empty() => {
                    let Ok(outcome) = join_res else {
                        continue;
                    };
                    match outcome {
                        RxStartOutcome::SpeakerPrimary { spk_gen: g, player } => {
                            if g == spk_gen {
                                if let Some(prev) =
                                    std::mem::replace(&mut owned.primary_audio_player, player)
                                {
                                    drop_blocking(prev);
                                }
                            } else if let Some(stale) = player {
                                drop_blocking(stale);
                            }
                        }
                        RxStartOutcome::Audio {
                            mid,
                            seq,
                            spk_gen: g,
                            use_aec,
                            first_opus,
                            player,
                        } => {
                            let still_wanted = if starting_audio_mids.get(&mid) == Some(&seq) {
                                starting_audio_mids.remove(&mid);
                                g == spk_gen
                            } else {
                                false
                            };
                            if let Some(p) = player {
                                if still_wanted && !owned.audio_players.contains_key(&mid) {
                                    p.push_opus(first_opus);
                                    if use_aec && aec_probe_mid.is_none() {
                                        aec_probe_mid = Some(mid.clone());
                                    }
                                    owned.audio_players.insert(mid, (p, std::time::Instant::now()));
                                } else {
                                    drop_blocking(p);
                                }
                            }
                        }
                        RxStartOutcome::Video {
                            mid,
                            seq,
                            label,
                            is_ss,
                            sw_fallback,
                            existing_ssrc,
                            first_frame,
                            result,
                        } => {
                            let now_v = std::time::Instant::now();
                            let still_wanted = if starting_video_mids.get(&mid) == Some(&seq) {
                                starting_video_mids.remove(&mid);
                                true
                            } else {
                                false
                            };
                            match result {
                                Ok(tile) => {
                                    if !still_wanted || owned.video_tiles.contains_key(&mid) {
                                        drop_tile_blocking(tile);
                                        continue;
                                    }
                                    slot_book.clear_failure(&mid);
                                    let ssrc = existing_ssrc
                                        .unwrap_or_else(|| slot_book.get_or_allocate(&mid, is_ss));
                                    let fmt_label = RemoteVideoSlotBook::format_label(
                                        label.as_deref(),
                                        ssrc,
                                        is_ss,
                                    );
                                    let _ = tx_gal
                                        .send(UiMsg::MediaScoped {
                                            session_gen: rx_session_gen,
                                            webrtc_gen: rx_webrtc_gen,
                                            msg: Box::new(UiMsg::GalleryStreamLabeledAdded {
                                                ssrc,
                                                sink: tile.sink_element().clone(),
                                                mid: Some(mid.clone()),
                                                label: fmt_label,
                                            }),
                                        })
                                        .await;
                                    tile.push_frame(first_frame);
                                    owned.video_tiles.insert(
                                        mid,
                                        (ssrc, is_ss, tile, now_v, sw_fallback),
                                    );
                                }
                                Err(err_msg) => {
                                    slot_book.record_failure(&mid, now_v);
                                    error!(
                                        %mid,
                                        sw_fallback,
                                        error = %err_msg,
                                        "Failed to start WebRTC video decoder tile (cooling down 5 s)"
                                    );
                                }
                            }
                        }
                    }
                }
                _ = audio_reap_tick.tick() => {
                    let now = std::time::Instant::now();
                    let expired_audio: Vec<String> = owned
                        .audio_players
                        .iter()
                        .filter(|(_, (_, last_rx))| {
                            now.saturating_duration_since(*last_rx) >= IDLE_AUDIO_TTL
                        })
                        .map(|(k, _)| k.clone())
                        .collect();
                    if !expired_audio.is_empty() {
                        let mut reaped = Vec::with_capacity(expired_audio.len());
                        for k in expired_audio {
                            if let Some((p, _)) = owned.audio_players.remove(&k) {
                                reaped.push(p);
                            }
                        }
                        tokio::task::spawn_blocking(move || drop(reaped));
                    }
                    if aec_probe_mid
                        .as_ref()
                        .is_some_and(|mid| !owned.audio_players.contains_key(mid))
                    {
                        aec_probe_mid = None;
                    }
                    slot_book.prune_expired_failures(now);
                    // Reap idle off-page camera decoders after IDLE_VIDEO_TTL without
                    // removing announced tile slots; keep remote screenshare decoders alive
                    // across long static slides until explicit `Ended`.
                    let expired_video: Vec<String> = owned
                        .video_tiles
                        .iter()
                        .filter(|(_, (_, is_ss, _, last_rx, _))| {
                            !*is_ss && now.saturating_duration_since(*last_rx) >= IDLE_VIDEO_TTL
                        })
                        .map(|(k, _)| k.clone())
                        .collect();
                    if !expired_video.is_empty() {
                        let mut reaped = Vec::with_capacity(expired_video.len());
                        for k in expired_video {
                            if let Some((_, _, tile, _, _)) = owned.video_tiles.remove(&k) {
                                reaped.push(tile);
                            }
                        }
                        tokio::task::spawn_blocking(move || drop(reaped));
                    }
                }
                Ok(()) = codec_rx.changed() => {
                    let next_codec = *codec_rx.borrow_and_update();
                    let _ = tx_gal.send(UiMsg::MediaScoped {
                        session_gen: rx_session_gen,
                        webrtc_gen: rx_webrtc_gen,
                        msg: Box::new(UiMsg::WebRtcVideoCodecChanged(next_codec)),
                    }).await;
                }
                Ok(()) = sim_rids_rx.changed() => {
                    let next_rids = sim_rids_rx.borrow_and_update().clone();
                    let _ = tx_gal.send(UiMsg::MediaScoped {
                        session_gen: rx_session_gen,
                        webrtc_gen: rx_webrtc_gen,
                        msg: Box::new(UiMsg::WebRtcSimulcastChanged(next_rids)),
                    }).await;
                }
                Ok(()) = spk_dev_rx.changed() => {
                    cur_spk_dev = spk_dev_rx.borrow().clone();
                    spk_gen = spk_gen.wrapping_add(1);
                    starting_audio_mids.clear();
                    let old_players = std::mem::take(&mut owned.audio_players);
                    let old_primary = owned.primary_audio_player.take();
                    aec_probe_mid = None;
                    let dev_clone = cur_spk_dev.clone();
                    let muted_c = Arc::clone(&speaker_muted_flag);
                    let aec_c = aec_clock_rx.clone();
                    let next_spk_gen = spk_gen;
                    start_tasks.spawn_blocking(move || {
                        drop(old_players);
                        drop(old_primary);
                        let player = WebRtcAudioPlayer::start_with_mute_and_aec(
                            dev_clone.as_deref(),
                            muted_c,
                            Some(&aec_c),
                        )
                        .ok();
                        RxStartOutcome::SpeakerPrimary {
                            spk_gen: next_spk_gen,
                            player,
                        }
                    });
                }
                res = bridge.inbound_rx.recv() => {
                    let sample = match res {
                        Ok(sample) => sample,
                        Err(tokio::sync::broadcast::error::RecvError::Lagged(skipped)) => {
                            tracing::warn!(skipped, "WebRTC inbound media receiver lagged");
                            continue;
                        }
                        Err(tokio::sync::broadcast::error::RecvError::Closed) => break,
                    };
                    match (sample.kind, sample.payload) {
                        (
                            WebRtcMediaKind::Audio | WebRtcMediaKind::ScreenAudio,
                            WebRtcInboundPayload::Ended,
                        ) => {
                            starting_audio_mids.remove(&sample.mid);
                            if let Some((p, _)) = owned.audio_players.remove(&sample.mid) {
                                drop_blocking(p);
                            }
                            if aec_probe_mid.as_deref() == Some(sample.mid.as_str()) {
                                aec_probe_mid = None;
                            }
                        }
                        (
                            WebRtcMediaKind::Audio | WebRtcMediaKind::ScreenAudio,
                            WebRtcInboundPayload::Announced,
                        ) => {}
                        (
                            WebRtcMediaKind::Audio | WebRtcMediaKind::ScreenAudio,
                            WebRtcInboundPayload::Media { data, .. },
                        ) => {
                            audio_rx_counter.fetch_add(1, std::sync::atomic::Ordering::Relaxed);
                            let now = std::time::Instant::now();
                            if let Some((p, last_rx)) = owned.audio_players.get_mut(&sample.mid) {
                                *last_rx = now;
                                p.push_opus(data);
                            } else if let std::collections::hash_map::Entry::Vacant(vacant_audio) =
                                starting_audio_mids.entry(sample.mid.clone())
                            {
                                if owned.audio_players.len() >= MAX_AUDIO_PLAYERS
                                    && let Some(oldest_mid) = owned
                                        .audio_players
                                        .iter()
                                        .min_by_key(|(_, (_, t))| *t)
                                        .map(|(k, _)| k.clone())
                                {
                                    if let Some((old_p, _)) = owned.audio_players.remove(&oldest_mid) {
                                        drop_blocking(old_p);
                                    }
                                    if aec_probe_mid.as_deref() == Some(oldest_mid.as_str()) {
                                        aec_probe_mid = None;
                                    }
                                }
                                if let Some(p) = owned.primary_audio_player.take() {
                                    p.push_opus(data);
                                    aec_probe_mid = Some(sample.mid.clone());
                                    owned.audio_players.insert(sample.mid, (p, now));
                                } else {
                                    let use_aec = aec_probe_mid.is_none();
                                    let dev_c = cur_spk_dev.clone();
                                    let muted_c = Arc::clone(&speaker_muted_flag);
                                    let aec_c = aec_clock_rx.clone();
                                    let mid_c = sample.mid;
                                    let cur_spk_gen = spk_gen;
                                    rx_start_seq = rx_start_seq.wrapping_add(1);
                                    let seq = rx_start_seq;
                                    vacant_audio.insert(seq);
                                    start_tasks.spawn_blocking(move || {
                                        let player = std::panic::catch_unwind(
                                            std::panic::AssertUnwindSafe(|| {
                                                if use_aec {
                                                    WebRtcAudioPlayer::start_with_mute_and_aec(
                                                        dev_c.as_deref(),
                                                        muted_c,
                                                        Some(&aec_c),
                                                    )
                                                    .ok()
                                                } else {
                                                    WebRtcAudioPlayer::start_with_mute(
                                                        dev_c.as_deref(),
                                                        muted_c,
                                                    )
                                                    .ok()
                                                }
                                            }),
                                        )
                                        .unwrap_or(None);
                                        RxStartOutcome::Audio {
                                            mid: mid_c,
                                            seq,
                                            spk_gen: cur_spk_gen,
                                            use_aec,
                                            first_opus: data,
                                            player,
                                        }
                                    });
                                }
                            }
                        }
                        (
                            WebRtcMediaKind::Video | WebRtcMediaKind::ScreenVideo,
                            WebRtcInboundPayload::Ended,
                        ) => {
                            starting_video_mids.remove(&sample.mid);
                            let active_ssrc = owned
                                .video_tiles
                                .remove(&sample.mid)
                                .map(|(ssrc, _, tile, _, _)| {
                                    drop_tile_blocking(tile);
                                    ssrc
                                });
                            let announced_ssrc = slot_book.remove_ended(&sample.mid);
                            if let Some(ssrc) = active_ssrc.or(announced_ssrc) {
                                let _ = tx_gal
                                    .send(UiMsg::MediaScoped {
                                        session_gen: rx_session_gen,
                                        webrtc_gen: rx_webrtc_gen,
                                        msg: Box::new(UiMsg::GalleryStreamRemoved(ssrc)),
                                    })
                                    .await;
                            }
                        }
                        (
                            kind @ (WebRtcMediaKind::Video | WebRtcMediaKind::ScreenVideo),
                            WebRtcInboundPayload::Announced,
                        ) => {
                            let is_ss = kind == WebRtcMediaKind::ScreenVideo
                                || sample.mid == "screenshare"
                                || sample
                                    .label
                                    .as_deref()
                                    .is_some_and(|l| crate::state::is_screen_share_tile(0, l));
                            if let Some(ssrc) = slot_book.announce(&sample.mid, is_ss) {
                                let label = RemoteVideoSlotBook::format_label(
                                    sample.label.as_deref(),
                                    ssrc,
                                    is_ss,
                                );
                                let _ = tx_gal
                                    .send(UiMsg::MediaScoped {
                                        session_gen: rx_session_gen,
                                        webrtc_gen: rx_webrtc_gen,
                                        msg: Box::new(UiMsg::GalleryStreamAnnounced {
                                            ssrc,
                                            mid: sample.mid,
                                            label,
                                        }),
                                    })
                                    .await;
                            } else if let Some(lbl) = sample.label
                                && !lbl.trim().is_empty()
                            {
                                // Re-announcement with newly resolved display name.
                                let ssrc = slot_book.get_or_allocate(&sample.mid, is_ss);
                                let label =
                                    RemoteVideoSlotBook::format_label(Some(&lbl), ssrc, is_ss);
                                let _ = tx_gal
                                    .send(UiMsg::MediaScoped {
                                        session_gen: rx_session_gen,
                                        webrtc_gen: rx_webrtc_gen,
                                        msg: Box::new(UiMsg::GalleryStreamAnnounced {
                                            ssrc,
                                            mid: sample.mid,
                                            label,
                                        }),
                                    })
                                    .await;
                            }
                        }
                        (
                            kind @ (WebRtcMediaKind::Video | WebRtcMediaKind::ScreenVideo),
                            WebRtcInboundPayload::Media { codec, data, .. },
                        ) => {
                            let now_v = std::time::Instant::now();
                            if starting_video_mids.contains_key(&sample.mid) {
                                // Decoder pipeline for this `mid` is already initializing on a
                                // blocking thread; drop only this track's frames without stalling
                                // call audio or other active video tracks.
                                continue;
                            }
                            // Runtime HW->SW decoder fallback: if a hardware decoder posted a bus
                            // error mid-stream (e.g., unsupported VA-API profile/resolution),
                            // transparently swap the tile once to a software decoder without
                            // head-of-line blocking `rx_task`.
                            let need_sw_fallback = owned
                                .video_tiles
                                .get(&sample.mid)
                                .is_some_and(|(_, _, tile, _, sw_tried)| {
                                    !*sw_tried
                                        && tile.is_hardware_decoder()
                                        && tile.has_runtime_error()
                                });
                            if need_sw_fallback
                                && let Some((ssrc, is_ss, bad_tile, _, _)) =
                                    owned.video_tiles.remove(&sample.mid)
                            {
                                tracing::warn!(
                                    mid = %sample.mid,
                                    codec = %codec,
                                    "Hardware video decoder reported runtime error — falling back to software decoder"
                                );
                                let mid_c = sample.mid.clone();
                                let lbl_c = sample.label.clone();
                                let codec_c = codec.clone();
                                rx_start_seq = rx_start_seq.wrapping_add(1);
                                let seq = rx_start_seq;
                                starting_video_mids.insert(sample.mid, seq);
                                start_tasks.spawn_blocking(move || {
                                    drop(bad_tile);
                                    let res = std::panic::catch_unwind(
                                        std::panic::AssertUnwindSafe(|| {
                                            WebRtcVideoDecoderTile::start_software_only(
                                                &codec_c, is_ss,
                                            )
                                            .map_err(|e| e.to_string())
                                        }),
                                    )
                                    .unwrap_or_else(|_| {
                                        Err("SW video decoder start panicked".into())
                                    });
                                    RxStartOutcome::Video {
                                        mid: mid_c,
                                        seq,
                                        label: lbl_c,
                                        is_ss,
                                        sw_fallback: true,
                                        existing_ssrc: Some(ssrc),
                                        first_frame: data,
                                        result: res,
                                    }
                                });
                                continue;
                            }
                            if let Some((_, _, tile, last_rx, _)) =
                                owned.video_tiles.get_mut(&sample.mid)
                            {
                                *last_rx = now_v;
                                tile.push_frame(data);
                                continue;
                            }
                            if slot_book.in_failure_cooldown(&sample.mid, now_v) {
                                continue;
                            }
                            if owned.video_tiles.len() + starting_video_mids.len()
                                >= max_video_decoder_tiles()
                            {
                                if let Some(mid_ev) = RemoteVideoSlotBook::choose_eviction_candidate(
                                    owned
                                        .video_tiles
                                        .iter()
                                        .map(|(m, (_, is_ss, _, t, _))| (m, *is_ss, *t)),
                                    now_v,
                                ) {
                                    if let Some((_, _, ev_tile, _, _)) =
                                        owned.video_tiles.remove(&mid_ev)
                                    {
                                        drop_tile_blocking(ev_tile);
                                    }
                                } else {
                                    continue;
                                }
                            }
                            let is_ss = kind == WebRtcMediaKind::ScreenVideo
                                || sample.mid == "screenshare"
                                || sample
                                    .label
                                    .as_deref()
                                    .is_some_and(|l| crate::state::is_screen_share_tile(0, l));
                            let mid_c = sample.mid.clone();
                            let lbl_c = sample.label.clone();
                            let codec_c = codec.clone();
                            rx_start_seq = rx_start_seq.wrapping_add(1);
                            let seq = rx_start_seq;
                            starting_video_mids.insert(sample.mid, seq);
                            start_tasks.spawn_blocking(move || {
                                let res = std::panic::catch_unwind(
                                    std::panic::AssertUnwindSafe(|| {
                                        WebRtcVideoDecoderTile::start_with_mode(&codec_c, is_ss)
                                            .map_err(|e| e.to_string())
                                    }),
                                )
                                .unwrap_or_else(|_| Err("Video decoder start panicked".into()));
                                RxStartOutcome::Video {
                                    mid: mid_c,
                                    seq,
                                    label: lbl_c,
                                    is_ss,
                                    sw_fallback: false,
                                    existing_ssrc: None,
                                    first_frame: data,
                                    result: res,
                                }
                            });
                        }
                    }
                }
            }
        }
    });

    let tx_spk = tx_for_media.clone();
    let spk_task = rt_for_media.spawn(async move {
        loop {
            match bridge.speakers_rx.recv().await {
                Ok(speakers) => {
                    let ids: Vec<String> = speakers.into_iter().map(|(sid, _)| sid).collect();
                    if tx_spk
                        .send(UiMsg::MediaScoped {
                            session_gen: rx_session_gen,
                            webrtc_gen: rx_webrtc_gen,
                            msg: Box::new(UiMsg::WebRtcSpeakers(ids)),
                        })
                        .await
                        .is_err()
                    {
                        break;
                    }
                }
                Err(tokio::sync::broadcast::error::RecvError::Lagged(skipped)) => {
                    tracing::warn!(skipped, "WebRTC speakers receiver lagged");
                }
                Err(tokio::sync::broadcast::error::RecvError::Closed) => break,
            }
        }
    });

    {
        let mut m = media.borrow_mut();
        m.webrtc_outbound_tx = Some(bridge.outbound_tx);
        m.webrtc_cmd_tx = Some(bridge.cmd_tx);
        m.webrtc_keyframe_flag = Some(bridge.keyframe_requested);
        m.webrtc_screen_keyframe_flag = Some(bridge.screen_keyframe_requested);
        m.webrtc_quality = Some(bridge.quality);
        m.webrtc_screen_quality = bridge.screen_quality;
        m.webrtc_sfu_subscribed_mask = Some(bridge.sfu_subscribed_simulcast_mask);
        m.webrtc_screen_audio_mode = bridge.screen_audio_mode;
        m.webrtc_screenshare_fps = bridge.screenshare_fps.clamp(5, 30);
        m.webrtc_e2ee = bridge.e2ee.clone();
        m.webrtc_video_codec = initial_codec;
        m.webrtc_simulcast_rids = initial_sim_rids;
        m.webrtc_speaker_dev_tx = Some(spk_dev_tx);
        m.webrtc_rx_task = Some(rx_task);
        m.webrtc_speakers_task = Some(spk_task);
        m.webrtc_media_pending = false;
    }
    let e2ee_active = bridge.e2ee.as_ref().is_some_and(|c| c.is_enabled());
    e2ee_badge_for_loop.set_visible(e2ee_active);
    if cam_wanted && ctx.can_video.get() {
        cam_btn_for_media.emit_clicked();
    }
}
