//! Skype for Business A/V & ApplicationSharing SDP negotiation activation handlers
//! split out of `participants_media.rs`.

use super::*;

pub(super) fn handle_audio_video_negotiated(ctx: &Rc<AppContext>, sdp_answer: String) {
    if ctx.stack.visible_child_name().as_deref() != Some("meeting") {
        return;
    }
    if ctx.media.borrow().srtp_audio.is_some() {
        info!("Ignoring mid-call renegotiation SDP answer (active SRTP bridges preserved)");
        return;
    }
    let nice_slot = Arc::clone(&ctx.nice_ice);
    let tx = ctx.ui_tx.clone();
    let fallback_port = ctx.media.borrow().local_audio_port;
    let local_vkey_raw = ctx.media.borrow().local_video_srtp_key.raw;
    let msis_for_av = Arc::clone(&ctx.active_video_msis);
    let slot_labels_for_av = Arc::clone(&ctx.slot_labels);
    let vsr_slot = Arc::clone(&ctx.vsr_task);
    let srtp_gen = ctx.session_gen.load(std::sync::atomic::Ordering::SeqCst);
    let media_gen = ctx
        .webrtc_start_gen
        .load(std::sync::atomic::Ordering::SeqCst);
    let act_handle = ctx.rt.spawn(async move {
        let mut guard = nice_slot.lock().await;
        if let Some(nice) = guard.as_mut()
            && let Some(res) = activate_av_bridges(
                nice,
                &sdp_answer,
                local_vkey_raw,
                fallback_port,
                msis_for_av,
                slot_labels_for_av,
            )
            .await
        {
            if let Some(prev) = std::mem::replace(&mut *vsr_slot.lock().await, res.vsr_task) {
                prev.abort();
            }
            if let Some(a) = res.audio {
                let _ = tx
                    .send(UiMsg::MediaScoped {
                        session_gen: srtp_gen,
                        webrtc_gen: media_gen,
                        msg: Box::new(UiMsg::SrtpAudioReady {
                            local_rx_port: a.local_rx_port,
                            remote_tx_port: a.remote_tx_port,
                            remote_key: a.remote_key,
                            local_ssrc: a.local_ssrc,
                        }),
                    })
                    .await;
            }
            if let Some(v) = res.video {
                let _ = tx
                    .send(UiMsg::MediaScoped {
                        session_gen: srtp_gen,
                        webrtc_gen: media_gen,
                        msg: Box::new(UiMsg::SrtpVideoReady {
                            local_rx_port: v.local_rx_port,
                            remote_tx_port: v.remote_tx_port,
                            remote_key: v.remote_key,
                            payload_type: v.payload_type,
                            local_ssrc: v.local_ssrc,
                            video_quality: res.video_quality,
                        }),
                    })
                    .await;
            }
        }
    });
    if let Ok(mut g) = ctx.av_act_task.lock()
        && let Some(prev) = g.replace(act_handle)
    {
        prev.abort();
    }
}

pub(super) fn handle_application_sharing_negotiated(ctx: &Rc<AppContext>, sdp_answer: String) {
    if ctx.stack.visible_child_name().as_deref() != Some("meeting") {
        return;
    }
    if sdp_answer.contains("m=video ") {
        if ctx.media.borrow().vbss_video_rx.is_some() || ctx.media.borrow().vbss_video_tx.is_some()
        {
            info!("Ignoring duplicate VbSS ApplicationSharing SDP answer");
            return;
        }
        super::super::vbss::spawn_vbss_answer_activation(ctx, sdp_answer);
        return;
    }
    if ctx.media.borrow().rdp_task.is_some() {
        info!("Ignoring duplicate/renegotiation ApplicationSharing SDP answer");
        return;
    }
    let Some(sfb_c) = ctx.active_sfb_client() else {
        return;
    };
    let offer_slot = Arc::clone(&ctx.app_sharing_offer);
    let rx_slot = Arc::clone(&ctx.sharer_frame_rx);
    let tx = ctx.ui_tx.clone();
    let rdp_session_gen = ctx.session_gen.load(std::sync::atomic::Ordering::SeqCst);
    let handle = ctx.rt.spawn(async move {
        let Some(offer) = offer_slot.lock().await.clone() else {
            error!("ApplicationSharingNegotiated without local offer");
            return;
        };
        let sharer_src = if offer.role == AppSharingRole::Sharer {
            rx_slot
                .lock()
                .await
                .take()
                .map(|(frame_rx, width, height)| SharerFrameSource {
                    frame_rx,
                    width,
                    height,
                })
        } else {
            None
        };
        let (viewer_tx, mut viewer_rx) = tokio::sync::mpsc::channel::<RdpFrame>(8);
        let tx_fwd = tx.clone();
        let latest_slot: Arc<std::sync::Mutex<Option<RdpFrame>>> =
            Arc::new(std::sync::Mutex::new(None));
        let pending_flag = Arc::new(std::sync::atomic::AtomicBool::new(false));
        let fwd = tokio::spawn(async move {
            while let Some(frame) = viewer_rx.recv().await {
                if let Ok(mut g) = latest_slot.lock() {
                    *g = Some(frame);
                }
                if !pending_flag.swap(true, std::sync::atomic::Ordering::AcqRel)
                    && tx_fwd
                        .send(UiMsg::SessionScoped {
                            session_gen: rdp_session_gen,
                            msg: Box::new(UiMsg::RdpScreenFrameReady {
                                slot: Arc::clone(&latest_slot),
                                pending: Arc::clone(&pending_flag),
                            }),
                        })
                        .await
                        .is_err()
                {
                    break;
                }
            }
        });
        if let Err(e) =
            run_appsharing_session(sfb_c, offer, &sdp_answer, sharer_src, Some(viewer_tx)).await
        {
            error!(error = %e, "ApplicationSharing session failed");
        }
        fwd.abort();
        let _ = tx
            .send(UiMsg::SessionScoped {
                session_gen: rdp_session_gen,
                msg: Box::new(UiMsg::RdpScreenStopped),
            })
            .await;
    });
    ctx.media.borrow_mut().rdp_task = Some(handle);
}
