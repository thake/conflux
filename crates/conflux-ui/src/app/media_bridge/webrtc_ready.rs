use super::*;

#[allow(unused_variables)]
pub(super) fn handle_webrtc_media_ready(
    ctx: &Rc<AppContext>,
    start_gen: u64,
    mut bridge: conflux_core::ConferenceMediaBridge,
) {
    let active_backend_for_loop = Arc::clone(&ctx.active_backend);
    let as_offer_for_media = Arc::clone(&ctx.app_sharing_offer);
    let cam_btn_for_media = ctx.meeting.cam_btn.clone();
    let e2ee_badge_for_loop = ctx.header.e2ee_badge.clone();
    let layout_btn_for_loop = ctx.header.layout_btn.clone();
    let local_preview_for_loop = ctx.meeting.local_preview_frame.clone();
    let local_preview_pic_for_loop = ctx.meeting.local_preview_picture.clone();
    let media = Rc::clone(&ctx.media);
    let mic_btn_for_media = ctx.meeting.mic_btn.clone();
    let msis_for_media = Arc::clone(&ctx.active_video_msis);
    let popout_check_for_loop = ctx.header.popout_screen_check.clone();
    let presenter_dock_for_loop = ctx.meeting.presenter_dock_btn.clone();
    let prog_layout_for_loop = Rc::clone(&ctx.programmatic_layout);
    let reaction_gen_for_loop = Rc::clone(&ctx.reaction_toast_gen);
    let reaction_toast_for_loop = ctx.meeting.reaction_toast_label.clone();
    let rt_for_media = Arc::clone(&ctx.rt);
    let session_gen_for_loop = Arc::clone(&ctx.session_gen);
    let share_btn_for_loop = ctx.meeting.share_btn.clone();
    let sharer_rx_for_media = Arc::clone(&ctx.sharer_frame_rx);
    let side_by_side_for_loop = ctx.header.side_by_side_btn.clone();
    let slot_labels_for_media = Arc::clone(&ctx.slot_labels);
    let stack = ctx.stack.clone();
    let stage_container = ctx.meeting.stage_container.clone();
    let status_badge = ctx.header.status_badge.clone();
    let status_dot = ctx.header.status_dot.clone();
    let status_pill = ctx.header.status_pill.clone();
    let tx_for_media = ctx.ui_tx.clone();
    let video_picture = ctx.meeting.video_picture.clone();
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
    let (join_muted, cam_wanted, mic_dev, spk_dev, audio_dsp_handle, echo_probe) = {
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
        m.webrtc_echo_probe = Some(probe_name.clone());
        (
            m.prejoin_join_muted,
            cam,
            m.selected_mic.clone(),
            m.selected_speaker.clone(),
            Arc::clone(&m.audio_dsp),
            probe_name,
        )
    };
    // Spawn background inbound pump FIRST so `webrtcechoprobe` registers before
    // `webrtcdsp` looks it up on the WebRTC mic pipeline!
    let tx_gal = tx_for_media.clone();
    let speaker_muted_flag = Arc::clone(&media.borrow().webrtc_speaker_muted);
    let audio_rx_counter = Arc::clone(&media.borrow().webrtc_audio_rx_packets);
    audio_rx_counter.store(0, std::sync::atomic::Ordering::Relaxed);
    speaker_muted_flag.store(false, std::sync::atomic::Ordering::Relaxed);
    let (spk_dev_tx, mut spk_dev_rx) =
        tokio::sync::watch::channel::<Option<String>>(spk_dev.clone());
    let echo_probe_rx = echo_probe.clone();
    let initial_audio_player = WebRtcAudioPlayer::start_with_mute_and_probe(
        spk_dev.as_deref(),
        Arc::clone(&speaker_muted_flag),
        Some(&echo_probe_rx),
    )
    .ok();
    let effective_mic_muted = match WebRtcMicSender::start_with_dsp(
        bridge.outbound_tx.clone(),
        mic_dev.as_deref(),
        join_muted,
        audio_dsp_handle,
        Some(&echo_probe),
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
            const IDLE_AUDIO_TTL: std::time::Duration =
                std::time::Duration::from_secs(60);
            let mut primary_audio_player = initial_audio_player;
            let mut audio_players: HashMap<
                String,
                (WebRtcAudioPlayer, std::time::Instant),
            > = HashMap::new();
            const MAX_VIDEO_DECODER_TILES: usize = 16;
            const IDLE_VIDEO_TTL: std::time::Duration = std::time::Duration::from_secs(90);
            let mut video_tiles: HashMap<
                String,
                (u32, bool, WebRtcVideoDecoderTile, std::time::Instant),
            > = HashMap::new();
            let mut failed_video_mids: HashMap<String, std::time::Instant> =
                HashMap::new();
            let mut next_ssrc: u32 = 9000;
            let mut audio_reap_tick =
                tokio::time::interval(std::time::Duration::from_secs(15));
            audio_reap_tick
                .set_missed_tick_behavior(tokio::time::MissedTickBehavior::Delay);
            audio_reap_tick.tick().await;
            loop {
                tokio::select! {
                    _ = audio_reap_tick.tick() => {
                        let now = std::time::Instant::now();
                        audio_players.retain(|_, (_, last_rx)| {
                            now.saturating_duration_since(*last_rx) < IDLE_AUDIO_TTL
                        });
                        failed_video_mids.retain(|_, t| {
                            now.saturating_duration_since(*t)
                                < std::time::Duration::from_secs(30)
                        });
                        let expired_ssrcs: Vec<u32> = video_tiles
                            .iter()
                            .filter(|(_, (_, _, _, last_rx))| {
                                now.saturating_duration_since(*last_rx) >= IDLE_VIDEO_TTL
                            })
                            .map(|(_, (ssrc, _, _, _))| *ssrc)
                            .collect();
                        if !expired_ssrcs.is_empty() {
                            video_tiles.retain(|_, (_, _, _, last_rx)| {
                                now.saturating_duration_since(*last_rx) < IDLE_VIDEO_TTL
                            });
                            for ssrc in expired_ssrcs {
                                let _ = tx_gal
                                    .send(UiMsg::SessionScoped {
                                        session_gen: rx_session_gen,
                                        msg: Box::new(UiMsg::GalleryStreamRemoved(ssrc)),
                                    })
                                    .await;
                            }
                        }
                    }
                    Ok(()) = codec_rx.changed() => {
                        let next_codec = *codec_rx.borrow_and_update();
                        let _ = tx_gal.try_send(UiMsg::SessionScoped {
                            session_gen: rx_session_gen,
                            msg: Box::new(UiMsg::WebRtcVideoCodecChanged(next_codec)),
                        });
                    }
                    Ok(()) = sim_rids_rx.changed() => {
                        let next_rids = sim_rids_rx.borrow_and_update().clone();
                        let _ = tx_gal.try_send(UiMsg::SessionScoped {
                            session_gen: rx_session_gen,
                            msg: Box::new(UiMsg::WebRtcSimulcastChanged(next_rids)),
                        });
                    }
                    Ok(()) = spk_dev_rx.changed() => {
                        cur_spk_dev = spk_dev_rx.borrow().clone();
                        audio_players.clear();
                        drop(primary_audio_player.take());
                        primary_audio_player = WebRtcAudioPlayer::start_with_mute_and_probe(
                            cur_spk_dev.as_deref(),
                            Arc::clone(&speaker_muted_flag),
                            Some(&echo_probe_rx),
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
                        match sample.kind {
                            conflux_media::webrtc::WebRtcMediaKind::Audio
                            | conflux_media::webrtc::WebRtcMediaKind::ScreenAudio => {
                                if sample.ended {
                                    audio_players.remove(&sample.mid);
                                    continue;
                                }
                                audio_rx_counter.fetch_add(1, std::sync::atomic::Ordering::Relaxed);
                                let now = std::time::Instant::now();
                                if let Some((p, last_rx)) = audio_players.get_mut(&sample.mid) {
                                    *last_rx = now;
                                    p.push_opus(sample.data);
                                } else {
                                    if audio_players.len() >= MAX_AUDIO_PLAYERS
                                        && let Some(oldest_mid) = audio_players
                                            .iter()
                                            .min_by_key(|(_, (_, t))| *t)
                                            .map(|(k, _)| k.clone())
                                    {
                                        audio_players.remove(&oldest_mid);
                                    }
                                    if let Some(p) = primary_audio_player.take() {
                                        p.push_opus(sample.data);
                                        audio_players.insert(sample.mid, (p, now));
                                    } else if let Ok(p) = WebRtcAudioPlayer::start_with_mute(
                                        cur_spk_dev.as_deref(),
                                        Arc::clone(&speaker_muted_flag),
                                    ) {
                                        p.push_opus(sample.data);
                                        audio_players.insert(sample.mid, (p, now));
                                    }
                                }
                            }
                            conflux_media::webrtc::WebRtcMediaKind::Video
                            | conflux_media::webrtc::WebRtcMediaKind::ScreenVideo => {
                                if sample.ended {
                                    failed_video_mids.remove(&sample.mid);
                                    if let Some((ssrc, _, _tile, _)) =
                                        video_tiles.remove(&sample.mid)
                                    {
                                        let _ = tx_gal
                                            .send(UiMsg::SessionScoped {
                                                session_gen: rx_session_gen,
                                                msg: Box::new(UiMsg::GalleryStreamRemoved(ssrc)),
                                            })
                                            .await;
                                    }
                                    continue;
                                }
                                let now_v = std::time::Instant::now();
                                if !video_tiles.contains_key(&sample.mid) {
                                    if let Some(last_fail) = failed_video_mids.get(&sample.mid)
                                        && last_fail.elapsed() < std::time::Duration::from_secs(5)
                                    {
                                        continue;
                                    }
                                    if video_tiles.len() >= MAX_VIDEO_DECODER_TILES {
                                        // Evict the stalest non-screenshare decoder tile first (falling
                                        // back to global oldest) so GStreamer/VA-API pipelines stay bounded.
                                        let evict_mid = video_tiles
                                            .iter()
                                            .filter(|(_, (_, is_ss, _, _))| !*is_ss)
                                            .min_by_key(|(_, (_, _, _, t))| *t)
                                            .or_else(|| {
                                                video_tiles
                                                    .iter()
                                                    .min_by_key(|(_, (_, _, _, t))| *t)
                                            })
                                            .map(|(k, _)| k.clone());
                                        if let Some(mid_ev) = evict_mid
                                            && let Some((ev_ssrc, _, _tile, _)) =
                                                video_tiles.remove(&mid_ev)
                                        {
                                            let _ = tx_gal
                                                .send(UiMsg::SessionScoped {
                                                    session_gen: rx_session_gen,
                                                    msg: Box::new(UiMsg::GalleryStreamRemoved(
                                                        ev_ssrc,
                                                    )),
                                                })
                                                .await;
                                        }
                                    }
                                    match WebRtcVideoDecoderTile::start(&sample.codec) {
                                        Ok(tile) => {
                                            failed_video_mids.remove(&sample.mid);
                                            let is_ss = sample.kind
                                                == conflux_media::webrtc::WebRtcMediaKind::ScreenVideo
                                                || sample.mid == "screenshare";
                                            let ssrc = if is_ss
                                                && !video_tiles
                                                    .values()
                                                    .any(|(s, _, _, _)| *s == 0x5353_0001)
                                            {
                                                0x5353_0001
                                            } else {
                                                let s = next_ssrc;
                                                next_ssrc += 1;
                                                s
                                            };
                                            let label = match sample.label.clone() {
                                                Some(l)
                                                    if is_ss
                                                        && !l.contains("Screen Share") =>
                                                {
                                                    format!("{l} (Screen Share)")
                                                }
                                                Some(l) => l,
                                                None => {
                                                    if is_ss {
                                                        "Screen Share".to_string()
                                                    } else {
                                                        format!(
                                                            "Participant {}",
                                                            ssrc.saturating_sub(8999)
                                                        )
                                                    }
                                                }
                                            };
                                            let _ = tx_gal.try_send(UiMsg::SessionScoped {
                                                session_gen: rx_session_gen,
                                                msg: Box::new(UiMsg::GalleryStreamLabeledAdded {
                                                    stream: RemoteVideoStream {
                                                        ssrc,
                                                        sink: tile.sink_element().clone(),
                                                    },
                                                    mid: Some(sample.mid.clone()),
                                                    label,
                                                }),
                                            });
                                            video_tiles.insert(
                                                sample.mid.clone(),
                                                (ssrc, is_ss, tile, now_v),
                                            );
                                        }
                                        Err(e) => {
                                            failed_video_mids.insert(
                                                sample.mid.clone(),
                                                std::time::Instant::now(),
                                            );
                                            error!(
                                                mid = %sample.mid,
                                                codec = %sample.codec,
                                                error = %e,
                                                "Failed to start WebRTC video decoder tile (cooling down 5 s)"
                                            );
                                        }
                                    }
                                }
                                if let Some((_, _, tile, last_rx)) =
                                    video_tiles.get_mut(&sample.mid)
                                {
                                    *last_rx = now_v;
                                    tile.push_frame(sample.data);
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
        let e2ee_active = bridge.e2ee.as_ref().is_some_and(|c| c.is_enabled());
        m.webrtc_e2ee = bridge.e2ee;
        e2ee_badge_for_loop
            .set_visible(e2ee_active && stack.visible_child_name().as_deref() == Some("meeting"));
        m.webrtc_screen_audio_mode = bridge.screen_audio_mode;
        m.webrtc_video_codec = initial_codec;
        m.webrtc_simulcast_rids = initial_sim_rids;
        m.webrtc_speaker_dev_tx = Some(spk_dev_tx);
        if let Some(old) = m.webrtc_rx_task.replace(rx_task) {
            old.abort();
        }
        if let Some(old) = m.webrtc_speakers_task.replace(spk_task) {
            old.abort();
        }
    }
    if cam_wanted {
        cam_btn_for_media.emit_clicked();
    }
}
