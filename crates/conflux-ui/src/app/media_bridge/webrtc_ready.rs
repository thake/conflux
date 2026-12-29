use super::slot_book::{IDLE_VIDEO_TTL, MAX_VIDEO_DECODER_TILES, RemoteVideoSlotBook};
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
        }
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
    let effective_mic_muted = match WebRtcMicSender::start_with_dsp_and_aec(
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
            set_dock_btn_state(
                &mic_btn_for_media,
                if join_muted {
                    "microphone-disabled-symbolic"
                } else {
                    "audio-input-microphone-symbolic"
                },
                if join_muted { "Muted" } else { "Mic" },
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
                "Muted",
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
    };
    let _ = bridge
        .cmd_tx
        .try_send(conflux_core::WebRtcMediaCommand::SetMicMuted(
            effective_mic_muted,
        ));

    let initial_codec = *bridge.negotiated_video_codec.borrow();
    let initial_sim_rids = bridge.negotiated_simulcast_rids.borrow().clone();
    let mut codec_rx = bridge.negotiated_video_codec.clone();
    let mut sim_rids_rx = bridge.negotiated_simulcast_rids.clone();
    let mut cur_spk_dev = spk_dev;
    let rx_session_gen = session_gen_for_loop.load(std::sync::atomic::Ordering::SeqCst);
    let rx_task = rt_for_media.spawn(async move {
        const MAX_AUDIO_PLAYERS: usize = 16;
        const IDLE_AUDIO_TTL: std::time::Duration = std::time::Duration::from_secs(60);
        let mut primary_audio_player = initial_audio_player;
        let mut aec_probe_mid: Option<String> = None;
        let mut audio_players: HashMap<String, (WebRtcAudioPlayer, std::time::Instant)> =
            HashMap::new();
        let mut video_tiles: HashMap<
            String,
            (u32, bool, WebRtcVideoDecoderTile, std::time::Instant),
        > = HashMap::new();
        let mut slot_book = RemoteVideoSlotBook::default();
        let mut audio_reap_tick = tokio::time::interval(std::time::Duration::from_secs(15));
        audio_reap_tick.set_missed_tick_behavior(tokio::time::MissedTickBehavior::Delay);
        audio_reap_tick.tick().await;
        loop {
            tokio::select! {
                _ = audio_reap_tick.tick() => {
                    let now = std::time::Instant::now();
                    audio_players.retain(|_, (_, last_rx)| {
                        now.saturating_duration_since(*last_rx) < IDLE_AUDIO_TTL
                    });
                    if aec_probe_mid
                        .as_ref()
                        .is_some_and(|mid| !audio_players.contains_key(mid))
                    {
                        aec_probe_mid = None;
                    }
                    slot_book.prune_expired_failures(now);
                    // Reap idle off-page camera decoders after IDLE_VIDEO_TTL without
                    // removing announced tile slots; keep remote screenshare decoders alive
                    // across long static slides until explicit `Ended`.
                    video_tiles.retain(|_, (_, is_ss, _, last_rx)| {
                        *is_ss || now.saturating_duration_since(*last_rx) < IDLE_VIDEO_TTL
                    });
                }
                Ok(()) = codec_rx.changed() => {
                    let next_codec = *codec_rx.borrow_and_update();
                    let _ = tx_gal.send(UiMsg::SessionScoped {
                        session_gen: rx_session_gen,
                        msg: Box::new(UiMsg::WebRtcVideoCodecChanged(next_codec)),
                    }).await;
                }
                Ok(()) = sim_rids_rx.changed() => {
                    let next_rids = sim_rids_rx.borrow_and_update().clone();
                    let _ = tx_gal.send(UiMsg::SessionScoped {
                        session_gen: rx_session_gen,
                        msg: Box::new(UiMsg::WebRtcSimulcastChanged(next_rids)),
                    }).await;
                }
                Ok(()) = spk_dev_rx.changed() => {
                    cur_spk_dev = spk_dev_rx.borrow().clone();
                    audio_players.clear();
                    aec_probe_mid = None;
                    drop(primary_audio_player.take());
                    primary_audio_player = WebRtcAudioPlayer::start_with_mute_and_aec(
                        cur_spk_dev.as_deref(),
                        Arc::clone(&speaker_muted_flag),
                        Some(&aec_clock_rx),
                    )
                    .ok();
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
                            audio_players.remove(&sample.mid);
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
                            if let Some((p, last_rx)) = audio_players.get_mut(&sample.mid) {
                                *last_rx = now;
                                p.push_opus(data);
                            } else {
                                if audio_players.len() >= MAX_AUDIO_PLAYERS
                                    && let Some(oldest_mid) = audio_players
                                        .iter()
                                        .min_by_key(|(_, (_, t))| *t)
                                        .map(|(k, _)| k.clone())
                                {
                                    audio_players.remove(&oldest_mid);
                                    if aec_probe_mid.as_deref() == Some(oldest_mid.as_str()) {
                                        aec_probe_mid = None;
                                    }
                                }
                                if let Some(p) = primary_audio_player.take() {
                                    p.push_opus(data);
                                    aec_probe_mid = Some(sample.mid.clone());
                                    audio_players.insert(sample.mid, (p, now));
                                } else if aec_probe_mid.is_none()
                                    && let Ok(p) = WebRtcAudioPlayer::start_with_mute_and_aec(
                                        cur_spk_dev.as_deref(),
                                        Arc::clone(&speaker_muted_flag),
                                        Some(&aec_clock_rx),
                                    )
                                {
                                    p.push_opus(data);
                                    aec_probe_mid = Some(sample.mid.clone());
                                    audio_players.insert(sample.mid, (p, now));
                                } else if let Ok(p) = WebRtcAudioPlayer::start_with_mute(
                                    cur_spk_dev.as_deref(),
                                    Arc::clone(&speaker_muted_flag),
                                ) {
                                    p.push_opus(data);
                                    audio_players.insert(sample.mid, (p, now));
                                }
                            }
                        }
                        (
                            WebRtcMediaKind::Video | WebRtcMediaKind::ScreenVideo,
                            WebRtcInboundPayload::Ended,
                        ) => {
                            let active_ssrc = video_tiles
                                .remove(&sample.mid)
                                .map(|(ssrc, _, _, _)| ssrc);
                            let announced_ssrc = slot_book.remove_ended(&sample.mid);
                            if let Some(ssrc) = active_ssrc.or(announced_ssrc) {
                                let _ = tx_gal
                                    .send(UiMsg::SessionScoped {
                                        session_gen: rx_session_gen,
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
                                    .send(UiMsg::SessionScoped {
                                        session_gen: rx_session_gen,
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
                                    .send(UiMsg::SessionScoped {
                                        session_gen: rx_session_gen,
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
                            if !video_tiles.contains_key(&sample.mid) {
                                if slot_book.in_failure_cooldown(&sample.mid, now_v) {
                                    continue;
                                }
                                if video_tiles.len() >= MAX_VIDEO_DECODER_TILES {
                                    if let Some(mid_ev) =
                                        RemoteVideoSlotBook::choose_eviction_candidate(
                                            video_tiles
                                                .iter()
                                                .map(|(m, (_, is_ss, _, t))| (m, *is_ss, *t)),
                                            now_v,
                                        )
                                    {
                                        video_tiles.remove(&mid_ev);
                                    } else {
                                        // All 16 decoder slots are actively receiving frames;
                                        // drop overflow frames instead of thrashing GStreamer
                                        // pipelines & GTK stage rebuilds.
                                        continue;
                                    }
                                }
                                let is_ss = kind == WebRtcMediaKind::ScreenVideo
                                    || sample.mid == "screenshare"
                                    || sample
                                        .label
                                        .as_deref()
                                        .is_some_and(|l| crate::state::is_screen_share_tile(0, l));
                                match WebRtcVideoDecoderTile::start_with_mode(&codec, is_ss) {
                                    Ok(tile) => {
                                        slot_book.clear_failure(&sample.mid);
                                        let ssrc = slot_book.get_or_allocate(&sample.mid, is_ss);
                                        let label = RemoteVideoSlotBook::format_label(
                                            sample.label.as_deref(),
                                            ssrc,
                                            is_ss,
                                        );
                                        let _ = tx_gal
                                            .send(UiMsg::SessionScoped {
                                                session_gen: rx_session_gen,
                                                msg: Box::new(UiMsg::GalleryStreamLabeledAdded {
                                                    stream: RemoteVideoStream {
                                                        ssrc,
                                                        sink: tile.sink_element().clone(),
                                                    },
                                                    mid: Some(sample.mid.clone()),
                                                    label,
                                                }),
                                            })
                                            .await;
                                        video_tiles.insert(
                                            sample.mid.clone(),
                                            (ssrc, is_ss, tile, now_v),
                                        );
                                    }
                                    Err(e) => {
                                        slot_book.record_failure(&sample.mid, now_v);
                                        error!(
                                            mid = %sample.mid,
                                            codec = %codec,
                                            error = %e,
                                            "Failed to start WebRTC video decoder tile (cooling down 5 s)"
                                        );
                                    }
                                }
                            }
                            if let Some((_, _, tile, last_rx)) = video_tiles.get_mut(&sample.mid) {
                                *last_rx = now_v;
                                tile.push_frame(data);
                            }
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
                        .send(UiMsg::SessionScoped {
                            session_gen: rx_session_gen,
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
    if cam_wanted {
        cam_btn_for_media.emit_clicked();
    }
}
