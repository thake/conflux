use super::*;

#[allow(unused_variables)]
pub(super) fn wire_probe_and_join(ctx: &Rc<AppContext>) {
    let active_backend = Arc::clone(&ctx.active_backend);
    let active_breakouts = Arc::clone(&ctx.active_breakouts);
    let active_passphrase_mode = Rc::clone(&ctx.active_passphrase_mode);
    let active_polls = Arc::clone(&ctx.active_polls);
    let app = ctx.app.clone();
    let app_sharing_offer = Arc::clone(&ctx.app_sharing_offer);
    let as_init_task = Arc::clone(&ctx.as_init_task);
    let av_neg_task = Arc::clone(&ctx.av_neg_task);
    let breakout_event_task = Arc::clone(&ctx.breakout_event_task);
    let cam_btn = ctx.meeting.cam_btn.clone();
    let sfb_client_slot = Arc::clone(&ctx.sfb_client);
    let e2ee_entry = ctx.prejoin.e2ee_entry.clone();
    let in_breakout_mode = Arc::clone(&ctx.in_breakout_mode);
    let join_btn = ctx.prejoin.join_btn.clone();
    let join_in_flight = Rc::clone(&ctx.join_in_flight);
    let join_status = ctx.prejoin.join_status.clone();
    let local_preview_frame = ctx.meeting.local_preview_frame.clone();
    let local_preview_picture = ctx.meeting.local_preview_picture.clone();
    let main_event_task = Arc::clone(&ctx.main_event_task);
    let media = Rc::clone(&ctx.media);
    let mic_btn = ctx.meeting.mic_btn.clone();
    let mic_level_bar = ctx.settings.mic_level_bar.clone();
    let name_entry = ctx.prejoin.name_entry.clone();
    let nice_ice = Arc::clone(&ctx.nice_ice);
    let parked_main_backend = Arc::clone(&ctx.parked_main_backend);
    let pending_leave_task = Arc::clone(&ctx.pending_leave_task);
    let prejoin_mic_bar = ctx.prejoin.prejoin_mic_bar.clone();
    let prejoin_mic_test_btn = ctx.prejoin.prejoin_mic_test_btn.clone();
    let presenter_dock_btn = ctx.meeting.presenter_dock_btn.clone();
    let probe_btn = ctx.prejoin.probe_btn.clone();
    let recent_box = ctx.prejoin.recent_box.clone();
    let recent_btn = ctx.prejoin.recent_btn.clone();
    let recent_popover = ctx.prejoin.recent_popover.clone();
    let rt = Arc::clone(&ctx.rt);
    let save_room_dialog = &ctx.save_room;
    let session_gen = Arc::clone(&ctx.session_gen);
    let settings_window = ctx.settings.window.clone();
    let share_btn = ctx.meeting.share_btn.clone();
    let sharer_frame_rx = Arc::clone(&ctx.sharer_frame_rx);
    let speaker_btn = ctx.meeting.speaker_btn.clone();
    let status_pill = ctx.header.status_pill.clone();
    let test_mic_btn = ctx.settings.test_mic_btn.clone();
    let test_video_btn = ctx.settings.test_video_btn.clone();
    let test_video_preview = ctx.settings.test_video_preview.clone();
    let ui_tx = ctx.ui_tx.clone();
    let url_entry = ctx.prejoin.url_entry.clone();
    let video_picture = ctx.meeting.video_picture.clone();
    let vsr_task = Arc::clone(&ctx.vsr_task);
    let window = ctx.window.clone();

    {
        let rt = Arc::clone(&rt);
        let url_entry = url_entry.clone();
        let join_status_p = join_status.clone();
        let probe_gen_p = Arc::clone(&ctx.probe_gen);
        let tx = ui_tx.clone();
        probe_btn.connect_clicked(move |_| {
            let raw_url = url_entry.text().to_string();
            if raw_url.trim().is_empty() {
                crate::prejoin_view::set_join_status_error(
                    &join_status_p,
                    "Please enter a meeting link first.",
                );
                url_entry.grab_focus();
                return;
            }
            let url = normalize_meeting_url(&raw_url);
            let my_probe_gen =
                probe_gen_p.fetch_add(1, std::sync::atomic::Ordering::SeqCst) + 1;
            let tx = tx.clone();
            rt.spawn(async move {
                let registry = default_registry();
                let Some(provider) = registry.detect(&url) else {
                    let _ = tx
                        .send(UiMsg::ProbeResult {
                            probe_gen: my_probe_gen,
                            result: Err(
                                "Unsupported meeting link. Open Settings → Meeting Links to see supported URL formats."
                                    .into(),
                            ),
                        })
                        .await;
                    return;
                };
                let res = match provider.create_backend() {
                    Ok(backend) => backend
                        .probe(&url)
                        .await
                        .map(|r| r.summary)
                        .map_err(|e| e.to_string()),
                    Err(e) => Err(e.to_string()),
                };
                let _ = tx
                    .send(UiMsg::ProbeResult {
                        probe_gen: my_probe_gen,
                        result: res,
                    })
                    .await;
            });
        });
    }

    {
        let sfb_slot_join = Arc::clone(&sfb_client_slot);
        let backend_slot = Arc::clone(&active_backend);
        let main_task_join = Arc::clone(&main_event_task);
        let in_br_join = Arc::clone(&in_breakout_mode);
        let breakouts_slot = Arc::clone(&active_breakouts);
        let polls_slot = Arc::clone(&active_polls);
        let av_neg_join = Arc::clone(&av_neg_task);
        let as_init_join = Arc::clone(&as_init_task);
        let pending_leave_join = Arc::clone(&pending_leave_task);
        let session_gen_join = Arc::clone(&session_gen);
        let rt = Arc::clone(&rt);
        let url_entry = url_entry.clone();
        let recent_box_j = recent_box.clone();
        let recent_btn_j = recent_btn.clone();
        let recent_pop_j = recent_popover.clone();
        let name_entry = name_entry.clone();
        let join_status_j = join_status.clone();
        let e2ee_entry_j = e2ee_entry.clone();
        let passphrase_mode_j = Rc::clone(&active_passphrase_mode);
        let prejoin_mic_test_j = prejoin_mic_test_btn.clone();
        let prejoin_mic_bar_j = prejoin_mic_bar.clone();
        let test_mic_btn_j = test_mic_btn.clone();
        let mic_level_bar_j = mic_level_bar.clone();
        let test_vid_btn_j = test_video_btn.clone();
        let test_vid_prev_j = test_video_preview.clone();
        let join_in_flight_j = Rc::clone(&join_in_flight);
        let join_btn_self = join_btn.clone();
        let probe_gen_join = Arc::clone(&ctx.probe_gen);
        let ctx_rb = Rc::clone(ctx);
        let media_join = Rc::clone(&media);
        let tx = ui_tx.clone();
        join_btn.connect_clicked(move |_| {
            if join_in_flight_j.get() {
                return;
            }
            let raw_name = name_entry.text().to_string();
            let raw_url = normalize_meeting_url(&url_entry.text());
            if raw_url.is_empty() {
                crate::prejoin_view::set_join_status_error(
                    &join_status_j,
                    "Please enter a meeting link first.",
                );
                url_entry.grab_focus();
                return;
            }
            let entered_secret = e2ee_entry_j.text();
            let effective_secret = if !entered_secret.trim().is_empty() {
                entered_secret.to_string()
            } else if passphrase_mode_j.get() == PassphraseMode::E2ee {
                extract_url_e2ee_secret(&raw_url).unwrap_or_default()
            } else {
                String::new()
            };
            if passphrase_mode_j.get() == PassphraseMode::E2ee && effective_secret.trim().is_empty()
            {
                crate::prejoin_view::set_join_status_error(
                    &join_status_j,
                    "This link requires an E2EE passphrase before joining.",
                );
                e2ee_entry_j.grab_focus();
                return;
            }
            let (url, e2ee_opt) = if passphrase_mode_j.get() == PassphraseMode::Passcode
                && !effective_secret.trim().is_empty()
            {
                (append_passcode_to_url(&raw_url, &effective_secret), None)
            } else if !effective_secret.trim().is_empty() {
                (raw_url.clone(), Some(effective_secret))
            } else {
                (raw_url.clone(), None)
            };
            *ctx_rb.active_conference_url.borrow_mut() = Some(raw_url.clone());
            let _ = crate::app::background_rules::apply_for_context(
                &ctx_rb,
                Some(raw_url.as_str()),
                None,
                false,
            );
            // Synchronous protocol validation BEFORE locking join_btn, destroying Green Room
            // preview, or polluting Recent Rooms / host_display_names with unsupported URLs!
            if default_registry().detect(&url).is_none() {
                crate::prejoin_view::set_join_status_error(
                    &join_status_j,
                    "Join failed: Unsupported meeting link. Open Settings → Meeting Links to see supported URL formats.",
                );
                url_entry.grab_focus();
                return;
            }
            if raw_url != url_entry.text().as_str() {
                url_entry.set_text(&raw_url);
                // Keep the user's explicit display name if URL normalization triggered recall.
                if name_entry.text().as_str() != raw_name.as_str() {
                    name_entry.set_text(&raw_name);
                }
            }
            probe_gen_join.fetch_add(1, std::sync::atomic::Ordering::SeqCst);
            join_in_flight_j.set(true);
            join_btn_self.set_sensitive(false);
            join_btn_self.set_label(&tr("app.status.joining"));
            crate::prejoin_view::set_join_status_info(&join_status_j, &tr("app.status.joining"));
            let my_gen = session_gen_join.fetch_add(1, std::sync::atomic::Ordering::SeqCst) + 1;
            let name = if raw_name.trim().is_empty() {
                UserSettings::default().display_name
            } else {
                raw_name.trim().to_string()
            };
            conflux_media::set_global_e2ee_passphrase(e2ee_opt);
            prejoin_mic_test_j.set_label(&tr("prejoin.mic_test"));
            prejoin_mic_bar_j.set_fraction(0.0);
            test_mic_btn_j.set_label(&tr("settings.test_mic"));
            mic_level_bar_j.set_fraction(0.0);
            test_vid_prev_j.set_paintable(None::<&gdk::Paintable>);
            test_vid_prev_j.set_visible(false);
            test_vid_btn_j.set_label(&tr("settings.test_video"));
            let safe_url = redact_url_secrets(&url);
            info!(url = %safe_url, %name, "Join button clicked");
            *ctx_rb.main_session_scope.borrow_mut() =
                conflux_common::derive_http_origin(&url).and_then(|origin| {
                    default_registry()
                        .detect(&url)
                        .map(|p| (origin, p.protocol_id().to_string()))
                });
            let updated_recent = {
                let mut m = media_join.borrow_mut();
                m.local_display_name = name.clone();
                m.drain_prejoin_and_test_pipelines_async(&ctx_rb.rt);
                m.webrtc_media_started = false;
                m.webrtc_media_pending = false;
                m.is_reconnecting = false;
                m.last_disconnect_error = None;
                m.e2ee_mismatch_warned = false;
                if crate::app::prejoin_wiring::extract_signed_bbb_full_name(&url).is_none() {
                    m.settings.record_host_display_name(&url, &name);
                }
                m.settings.record_recent_meeting(&url);
                if m.persist_settings {
                    m.settings.save();
                }
                Some(m.settings.recent_meetings.clone())
            };
            if let Some(meetings) = updated_recent {
                refresh_recent_meetings_popover(
                    &recent_box_j,
                    &recent_btn_j,
                    &recent_pop_j,
                    &url_entry,
                    &meetings,
                );
            }
            ctx_rb.rebuild_rooms();
            let sfb_slot_ref = Arc::clone(&sfb_slot_join);
            let backend_slot = Arc::clone(&backend_slot);
            let parked_slot_ref = Arc::clone(&ctx_rb.parked_main_backend);
            let br_task_slot_ref = Arc::clone(&ctx_rb.breakout_event_task);
            let main_task_slot = Arc::clone(&main_task_join);
            let in_br_flag = Arc::clone(&in_br_join);
            let breakouts_slot = Arc::clone(&breakouts_slot);
            let polls_slot = Arc::clone(&polls_slot);
            let av_neg_slot = Arc::clone(&av_neg_join);
            let as_init_slot = Arc::clone(&as_init_join);
            let pending_leave_slot = Arc::clone(&pending_leave_join);
            let gen_join_ref = Arc::clone(&session_gen_join);
            let tx = tx.clone();
            rt.spawn(async move {
                // Serialize any in-flight leave() before starting a new join() so Leave never races & kills Meeting #2!
                if let Ok(mut g) = av_neg_slot.lock()
                    && let Some(h) = g.take()
                {
                    h.abort();
                }
                if let Ok(mut g) = as_init_slot.lock()
                    && let Some(h) = g.take()
                {
                    h.abort();
                }
                let pending_leave = pending_leave_slot.lock().ok().and_then(|mut g| g.take());
                if let Some(leave_h) = pending_leave {
                    let _ = leave_h.await;
                }
                if gen_join_ref.load(std::sync::atomic::Ordering::SeqCst) != my_gen {
                    return;
                }
                in_br_flag.store(false, std::sync::atomic::Ordering::SeqCst);
                if let Some(prev) = br_task_slot_ref.lock().await.take() {
                    prev.abort();
                }
                if let Some(prev) = main_task_slot.lock().await.take() {
                    prev.abort();
                }
                let (prev_act, prev_parked) = {
                    let mut parked_g = parked_slot_ref.lock().await;
                    let mut active_g = backend_slot.lock().await;
                    (active_g.take(), parked_g.take())
                };
                if let Some(mut prev_b) = prev_act {
                    let _ = prev_b.leave().await;
                }
                if let Some(mut prev_m) = prev_parked {
                    let _ = prev_m.leave().await;
                }
                if let Ok(mut g) = sfb_slot_ref.lock() {
                    *g = None;
                }
                if gen_join_ref.load(std::sync::atomic::Ordering::SeqCst) != my_gen {
                    return;
                }
                let registry = default_registry();
                let Some(provider) = registry.detect(&url) else {
                    let _ = tx
                        .send(UiMsg::SessionScoped {
                            session_gen: my_gen,
                            msg: Box::new(UiMsg::JoinError(
                                "Unsupported meeting link. Open Settings → Meeting Links (or click '?' beside Meeting Link) to see supported URL formats."
                                    .into(),
                            )),
                        })
                        .await;
                    return;
                };
                let safe_url = redact_url_secrets(&url);
                info!(protocol = provider.protocol_id(), url = %safe_url, "Joining via unified conference backend");
                match provider.create_backend() {
                    Ok(mut backend) => {
                        let caps = backend.capabilities();
                        let badge = if provider.protocol_id() == "sfb" {
                            "SfB 2019 · SRTP".to_string()
                        } else {
                            provider.display_name().to_string()
                        };
                        if let Ok(mut g) = sfb_slot_ref.lock() {
                            *g = backend.sfb_client();
                        }
                        let _ = tx
                            .send(UiMsg::SessionScoped {
                                session_gen: my_gen,
                                msg: Box::new(UiMsg::CapabilitiesUpdated(caps)),
                            })
                            .await;
                        let _ = tx
                            .send(UiMsg::SessionScoped {
                                session_gen: my_gen,
                                msg: Box::new(UiMsg::ProtocolBadge(badge)),
                            })
                            .await;
                        let mut rx = backend.subscribe();
                        let tx_ev = tx.clone();
                        let in_br_ev = Arc::clone(&in_br_flag);
                        let gen_fwd = Arc::clone(&gen_join_ref);
                        let fwd_handle = tokio::spawn(async move {
                            loop {
                                let ev = match rx.recv().await {
                                    Ok(ev) => ev,
                                    Err(tokio::sync::broadcast::error::RecvError::Lagged(skipped)) => {
                                        tracing::warn!(skipped, "Conference backend event forwarder lagged");
                                        continue;
                                    }
                                    Err(tokio::sync::broadcast::error::RecvError::Closed) => break,
                                };
                                if gen_fwd.load(std::sync::atomic::Ordering::SeqCst) != my_gen {
                                    break;
                                }
                                if in_br_ev.load(std::sync::atomic::Ordering::SeqCst) {
                                    match ev {
                                        ConferenceEvent::BreakoutRoomsUpdated(rooms) => {
                                            let empty = rooms.is_empty();
                                            if tx_ev
                                                .send(UiMsg::SessionScoped {
                                                    session_gen: my_gen,
                                                    msg: Box::new(UiMsg::Conference(
                                                        ConferenceEvent::BreakoutRoomsUpdated(
                                                            rooms,
                                                        ),
                                                    )),
                                                })
                                                .await
                                                .is_err()
                                            {
                                                break;
                                            }
                                            if empty {
                                                let _ = tx_ev
                                                    .send(UiMsg::SessionScoped {
                                                        session_gen: my_gen,
                                                        msg: Box::new(UiMsg::ReturnToMainRoom),
                                                    })
                                                    .await;
                                            }
                                        }
                                        ConferenceEvent::BreakoutRoomLeft => {
                                            let _ = tx_ev
                                                .send(UiMsg::SessionScoped {
                                                    session_gen: my_gen,
                                                    msg: Box::new(UiMsg::ReturnToMainRoom),
                                                })
                                                .await;
                                        }
                                        ev @ (ConferenceEvent::BreakoutRoomMoveRequested { .. }
                                        | ConferenceEvent::StateChanged(
                                            ConferenceState::Failed(_)
                                                | ConferenceState::Denied { .. }
                                                | ConferenceState::Left,
                                        )) => {
                                            if tx_ev
                                                .send(UiMsg::SessionScoped {
                                                    session_gen: my_gen,
                                                    msg: Box::new(UiMsg::Conference(ev)),
                                                })
                                                .await
                                                .is_err()
                                            {
                                                break;
                                            }
                                        }
                                        _ => {}
                                    }
                                    continue;
                                }
                                if tx_ev
                                    .send(UiMsg::SessionScoped {
                                        session_gen: my_gen,
                                        msg: Box::new(UiMsg::Conference(ev)),
                                    })
                                    .await
                                    .is_err()
                                {
                                    break;
                                }
                            }
                        });
                        let fwd_abort = fwd_handle.abort_handle();
                        {
                            let mut main_g = main_task_slot.lock().await;
                            if gen_join_ref.load(std::sync::atomic::Ordering::SeqCst) != my_gen {
                                fwd_abort.abort();
                                return;
                            }
                            if let Some(prev) = main_g.replace(fwd_handle) {
                                prev.abort();
                            }
                        }
                        if let Err(e) = backend.join(&url, &name).await {
                            cleanup_failed_join_forwarder(
                                &fwd_abort,
                                &main_task_slot,
                                &gen_join_ref,
                                my_gen,
                            )
                            .await;
                            if gen_join_ref.load(std::sync::atomic::Ordering::SeqCst) == my_gen {
                                if let Ok(mut g) = sfb_slot_ref.lock() {
                                    *g = None;
                                }
                                error!(error = %e, "Conference backend join failed");
                                let _ = tx
                                    .send(UiMsg::SessionScoped {
                                        session_gen: my_gen,
                                        msg: Box::new(UiMsg::JoinError(e.to_string())),
                                    })
                                    .await;
                            }
                            return;
                        }
                        let stale_join = {
                            let mut backend_g = backend_slot.lock().await;
                            if gen_join_ref.load(std::sync::atomic::Ordering::SeqCst) == my_gen {
                                *breakouts_slot.lock().await = backend.breakouts();
                                *polls_slot.lock().await = backend.polls();
                                *backend_g = Some(backend);
                                None
                            } else {
                                Some(backend)
                            }
                        };
                        if let Some(mut stale_b) = stale_join {
                            let _ = stale_b.leave().await;
                        }
                    }
                    Err(e) => {
                        if gen_join_ref.load(std::sync::atomic::Ordering::SeqCst) == my_gen {
                            error!(error = %e, "Conference backend creation failed");
                            let _ = tx
                                .send(UiMsg::SessionScoped {
                                    session_gen: my_gen,
                                    msg: Box::new(UiMsg::JoinError(e.to_string())),
                                })
                                .await;
                        }
                    }
                }
            });
        });
    }
}
