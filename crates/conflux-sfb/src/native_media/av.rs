//! SfB native A/V negotiation, SRTP audio/video transport startup, camera toggle, and live
//! device hot-switching.

use super::SfbNativeMediaSession;
use crate::{activate_av_bridges, renegotiate_av_video_rw, start_av_negotiation_rw};
use conflux_media::{NativeMediaEvent, ScreenAudioCapture, SharedBackgroundEffect};
use conflux_sfb_media::{
    MultiStreamVideoReceiver, SrtpAudioTransport, SrtpEndpointConfig, SrtpVideoSender,
};
use std::sync::Arc;
use std::sync::atomic::Ordering;
use tracing::{error, info};

pub(super) fn spawn_av_negotiation(
    session: &SfbNativeMediaSession,
    rt: &tokio::runtime::Handle,
    my_gen: u64,
    local_key_b64: String,
    local_vkey_b64: String,
) {
    let client = Arc::clone(&session.client);
    let nice_slot = Arc::clone(&session.sfb_media.nice_ice);
    let state = Arc::clone(&session.state);
    let gen_atomic = Arc::clone(&session.media_gen_atomic);

    let handle = rt.spawn(async move {
        tokio::time::sleep(std::time::Duration::from_millis(150)).await;
        if gen_atomic.load(Ordering::SeqCst) != my_gen {
            return;
        }
        let mras = client.read().await.fetch_media_relay_token().await.ok();
        if gen_atomic.load(Ordering::SeqCst) != my_gen {
            return;
        }
        if let Some(ref tok) = mras {
            let relay_summary = tok
                .relays
                .first()
                .map(|r| r.host_name.clone())
                .unwrap_or_else(|| "direct".into());
            info!(relay = %relay_summary, "SfB session acquired MRAS TURN token");
            if let Ok(st) = state.lock() {
                st.send_event(NativeMediaEvent::MediaStatus(format!(
                    "Connected (ICE / {relay_summary})"
                )));
            }
        }
        match start_av_negotiation_rw(
            &client,
            mras.as_ref(),
            &local_key_b64,
            Some(&local_vkey_b64),
            true,
            false,
            false,
        )
        .await
        {
            Ok(nice) => {
                if gen_atomic.load(Ordering::SeqCst) != my_gen {
                    let _ = tokio::task::spawn_blocking(move || drop(nice)).await;
                    return;
                }
                let mut g = nice_slot.lock().await;
                if let Some(prev) = g.replace(nice) {
                    let _ = tokio::task::spawn_blocking(move || drop(prev)).await;
                }
            }
            Err(e) => {
                error!(error = %e, "SfB A/V negotiation failed");
            }
        }
    });
    session.sfb_media.replace_av_neg_task(handle);
}

pub(super) fn handle_audio_video_negotiated(
    session: &Arc<SfbNativeMediaSession>,
    rt: &tokio::runtime::Handle,
    sdp_answer: String,
) {
    let (my_gen, local_vkey_raw) = {
        let Ok(st) = session.state.lock() else {
            return;
        };
        if !st.active {
            return;
        }
        if st.srtp_audio.is_some() {
            info!("Ignoring mid-call renegotiation SDP answer (active SRTP bridges preserved)");
            return;
        }
        (st.media_gen, st.local_video_srtp_key.raw)
    };

    let sess = Arc::clone(session);
    let nice_slot = Arc::clone(&session.sfb_media.nice_ice);
    let msis = Arc::clone(&session.sfb_media.active_video_msis);
    let slot_labels = Arc::clone(&session.sfb_media.slot_labels);
    let vsr_slot = Arc::clone(&session.sfb_media.vsr_task);
    let gen_atomic = Arc::clone(&session.media_gen_atomic);
    let rt_inner = rt.clone();

    let act_handle = rt.spawn(async move {
        let res_opt = {
            let mut guard = nice_slot.lock().await;
            if gen_atomic.load(Ordering::SeqCst) != my_gen {
                return;
            }
            if let Some(nice) = guard.as_mut() {
                activate_av_bridges(nice, &sdp_answer, local_vkey_raw, 50000, msis, slot_labels)
                    .await
            } else {
                None
            }
        };
        let Some(res) = res_opt else {
            return;
        };
        if gen_atomic.load(Ordering::SeqCst) != my_gen {
            if let Some(h) = res.vsr_task {
                h.abort();
            }
            return;
        }
        if let Some(prev) = std::mem::replace(&mut *vsr_slot.lock().await, res.vsr_task) {
            prev.abort();
        }
        if let Some(a) = res.audio {
            activate_srtp_audio(
                &sess,
                my_gen,
                a.local_rx_port,
                a.remote_tx_port,
                a.remote_key,
                a.local_ssrc,
            );
        }
        if let Some(v) = res.video {
            activate_srtp_video(
                &sess,
                &rt_inner,
                my_gen,
                v.local_rx_port,
                v.remote_tx_port,
                v.remote_key,
                v.payload_type,
                v.local_ssrc,
                res.video_quality,
            );
        }
    });
    session.sfb_media.replace_av_act_task(act_handle);
}

fn activate_srtp_audio(
    session: &SfbNativeMediaSession,
    my_gen: u64,
    local_rx_port: u16,
    remote_tx_port: u16,
    remote_key: [u8; 30],
    local_ssrc: u32,
) {
    let Ok(mut st) = session.state.lock() else {
        return;
    };
    if !st.active || st.media_gen != my_gen {
        return;
    }
    st.audio_endpoint = Some((local_rx_port, remote_tx_port, remote_key));
    st.local_audio_ssrc = Some(local_ssrc);
    let join_muted = st.wanted_mic_muted || !st.can_audio;
    let cfg = SrtpEndpointConfig {
        local_bind_port: local_rx_port,
        remote_host: "127.0.0.1".into(),
        remote_port: remote_tx_port,
        local_key: st.local_srtp_key.raw,
        remote_key,
    };
    match SrtpAudioTransport::new_with_devices_dsp_and_ssrc(
        &cfg,
        false,
        st.mic_device.as_deref(),
        st.speaker_device.as_deref(),
        Arc::clone(&st.audio_dsp),
        Some(local_ssrc),
    ) {
        Ok(mut transport) => {
            transport.set_muted(join_muted);
            transport.set_speaker_muted(st.wanted_speaker_muted);
            if let Err(e) = transport.start() {
                error!(error = %e, "Failed to start SRTP audio");
            } else {
                st.srtp_audio = Some(transport);
                st.send_event(NativeMediaEvent::AudioStarted {
                    mic_muted: join_muted,
                });
                st.send_event(NativeMediaEvent::StatusTooltip(
                    "Connected (Live ICE/SRTP Audio)".into(),
                ));
            }
        }
        Err(e) => error!(error = %e, "SRTP audio init failed"),
    }
}

#[allow(clippy::too_many_arguments)]
fn activate_srtp_video(
    session: &Arc<SfbNativeMediaSession>,
    rt: &tokio::runtime::Handle,
    my_gen: u64,
    local_rx_port: u16,
    remote_tx_port: u16,
    remote_key: [u8; 30],
    payload_type: u8,
    local_ssrc: u32,
    video_quality: Option<Arc<conflux_rtc::AdaptiveVideoQuality>>,
) {
    let Ok(mut st) = session.state.lock() else {
        return;
    };
    if !st.active || st.media_gen != my_gen {
        return;
    }
    st.video_tx_port = Some(remote_tx_port);
    st.video_payload_type = u32::from(payload_type);
    st.local_video_ssrc = Some(local_ssrc);
    st.srtp_video_quality = video_quality;
    let cfg = SrtpEndpointConfig {
        local_bind_port: local_rx_port,
        remote_host: "127.0.0.1".into(),
        remote_port: remote_tx_port,
        local_key: st.local_video_srtp_key.raw,
        remote_key,
    };
    match MultiStreamVideoReceiver::new(&cfg, i32::from(payload_type), false) {
        Ok((rx, mut stream_rx)) => {
            if let Err(e) = rx.start() {
                error!(error = %e, "Failed to start multi-stream SRTP video receiver");
            } else {
                st.srtp_video_rx = Some(rx);
                if let Some(prev) = st.rx_stream_task.take() {
                    prev.abort();
                }
                let sfb_media = Arc::clone(&session.sfb_media);
                let tx_opt = st.event_tx.clone();
                let gen_atomic = Arc::clone(&session.media_gen_atomic);
                let mut stream_idx = 0usize;
                st.rx_stream_task = Some(rt.spawn(async move {
                    while let Some(stream) = stream_rx.recv().await {
                        if gen_atomic.load(Ordering::SeqCst) != my_gen {
                            break;
                        }
                        stream_idx += 1;
                        let label = sfb_media
                            .resolve_stream_label(stream.ssrc)
                            .unwrap_or_else(|| format!("Participant {stream_idx}"));
                        if let Some(ref tx) = tx_opt
                            && tx
                                .send(NativeMediaEvent::RemoteVideoAdded {
                                    stream_id: stream.ssrc,
                                    label,
                                    sink: stream.sink,
                                })
                                .await
                                .is_err()
                        {
                            break;
                        }
                    }
                }));
                st.send_event(NativeMediaEvent::StatusTooltip(
                    "Connected (Live ICE/SRTP Gallery Video)".into(),
                ));
            }
        }
        Err(e) => error!(error = %e, "Multi-stream SRTP video receiver init failed"),
    }
    let want_camera = st.wanted_camera && st.can_video && st.srtp_video_tx.is_none();
    st.send_event(NativeMediaEvent::VideoReady { want_camera });
}

pub(super) fn set_camera_active_inner(
    session: &SfbNativeMediaSession,
    rt: &tokio::runtime::Handle,
    active: bool,
    camera_device: Option<String>,
    effect: SharedBackgroundEffect,
) -> std::result::Result<Option<gstreamer::Element>, String> {
    let mut st = session
        .state
        .lock()
        .map_err(|_| "media lock poisoned".to_string())?;
    st.camera_device = camera_device;
    st.background_effect = effect;
    if !active {
        let old_srtp = st.srtp_video_tx.take();
        if let Some(old) = old_srtp {
            rt.spawn_blocking(move || drop(old));
        }
        if st.video_tx_port.is_some() {
            st.sdp_version += 1;
            let ver = st.sdp_version;
            let ak = st.local_srtp_key.to_sdp_inline_base64();
            let vk = st.local_video_srtp_key.to_sdp_inline_base64();
            let client = Arc::clone(&session.client);
            let nice_ice = Arc::clone(&session.sfb_media.nice_ice);
            rt.spawn(async move {
                let guard = nice_ice.lock().await;
                if let Some(n) = guard.as_ref()
                    && let Err(e) =
                        renegotiate_av_video_rw(&client, n, &ak, Some(&vk), ver, true).await
                {
                    error!(error = %e, "Camera-off UCWA renegotiation failed");
                }
            });
        }
        return Ok(None);
    }

    let Some(v_tx_port) = st.video_tx_port else {
        st.wanted_camera = true;
        return Err("Camera unavailable — video media is not connected".into());
    };
    let vcfg = SrtpEndpointConfig {
        local_bind_port: 0,
        remote_host: "127.0.0.1".into(),
        remote_port: v_tx_port,
        local_key: st.local_video_srtp_key.raw,
        remote_key: st.local_video_srtp_key.raw,
    };
    let tx = SrtpVideoSender::new_webcam_with_device_effect_and_ssrc(
        &vcfg,
        st.video_payload_type,
        true,
        st.camera_device.as_deref(),
        Some(Arc::clone(&st.background_effect)),
        st.local_video_ssrc,
    )
    .map_err(|e| e.to_string())?;
    let preview = tx.preview_sink_element().cloned();
    if let Some(ref q) = st.srtp_video_quality {
        tx.set_quality_controller(Arc::clone(q));
    }
    tx.start().map_err(|e| e.to_string())?;
    info!(
        "Started live SRTP webcam sender (pt={})",
        st.video_payload_type
    );
    st.srtp_video_tx = Some(tx);
    if st.sdp_version > 0 {
        st.sdp_version += 1;
        let ver = st.sdp_version;
        let ak = st.local_srtp_key.to_sdp_inline_base64();
        let vk = st.local_video_srtp_key.to_sdp_inline_base64();
        let client = Arc::clone(&session.client);
        let nice_ice = Arc::clone(&session.sfb_media.nice_ice);
        rt.spawn(async move {
            let guard = nice_ice.lock().await;
            if let Some(n) = guard.as_ref()
                && let Err(e) =
                    renegotiate_av_video_rw(&client, n, &ak, Some(&vk), ver, false).await
            {
                error!(error = %e, "Camera-on UCWA renegotiation failed");
            }
        });
    }
    Ok(preview)
}

pub(super) fn switch_audio_devices_inner(
    session: &SfbNativeMediaSession,
    mic_device: Option<String>,
    speaker_device: Option<String>,
    switch_mic: bool,
    switch_speaker: bool,
) -> bool {
    let Ok(mut st) = session.state.lock() else {
        return false;
    };
    if switch_mic {
        st.mic_device = mic_device;
    }
    if switch_speaker {
        st.speaker_device = speaker_device;
    }
    let Some((local_rx_port, remote_tx_port, remote_key)) = st.audio_endpoint else {
        return true;
    };
    let (mic_muted, spk_muted) = if let Some(old) = st.srtp_audio.take() {
        let mm = old.is_muted();
        let sm = old.is_speaker_muted();
        drop(old);
        st.wanted_mic_muted = mm;
        st.wanted_speaker_muted = sm;
        (mm, sm)
    } else {
        (st.wanted_mic_muted, st.wanted_speaker_muted)
    };
    let cfg = SrtpEndpointConfig {
        local_bind_port: local_rx_port,
        remote_host: "127.0.0.1".into(),
        remote_port: remote_tx_port,
        local_key: st.local_srtp_key.raw,
        remote_key,
    };
    match SrtpAudioTransport::new_with_devices_dsp_and_ssrc(
        &cfg,
        false,
        st.mic_device.as_deref(),
        st.speaker_device.as_deref(),
        Arc::clone(&st.audio_dsp),
        st.local_audio_ssrc,
    ) {
        Ok(mut transport) => {
            transport.set_muted(mic_muted || !st.can_audio);
            transport.set_speaker_muted(spk_muted);
            if let Err(e) = transport.start() {
                error!(error = %e, "Failed to restart SRTP audio on new device");
                return false;
            }
            info!(
                mic = ?st.mic_device,
                speaker = ?st.speaker_device,
                "Hot-switched SRTP audio device mid-call"
            );
            if let Some(old_cap) = st.screen_audio_capture.take() {
                let was_sa_muted = old_cap.is_muted();
                drop(old_cap);
                if let Ok(new_cap) = ScreenAudioCapture::start(transport.screen_audio_mixer()) {
                    new_cap.set_muted(was_sa_muted);
                    st.screen_audio_capture = Some(new_cap);
                }
            }
            st.srtp_audio = Some(transport);
            true
        }
        Err(e) => {
            error!(error = %e, "Failed to re-init SRTP audio on new device");
            false
        }
    }
}

pub(super) fn switch_camera_device_inner(
    session: &SfbNativeMediaSession,
    camera_device: Option<String>,
    effect: SharedBackgroundEffect,
) -> std::result::Result<Option<gstreamer::Element>, String> {
    let mut st = session
        .state
        .lock()
        .map_err(|_| "media lock poisoned".to_string())?;
    st.camera_device = camera_device;
    st.background_effect = effect;
    let Some(v_tx_port) = st.video_tx_port else {
        return Ok(None);
    };
    if st.srtp_video_tx.is_none() {
        return Ok(None);
    }
    st.srtp_video_tx = None;
    let vcfg = SrtpEndpointConfig {
        local_bind_port: 0,
        remote_host: "127.0.0.1".into(),
        remote_port: v_tx_port,
        local_key: st.local_video_srtp_key.raw,
        remote_key: st.local_video_srtp_key.raw,
    };
    let tx = SrtpVideoSender::new_webcam_with_device_effect_and_ssrc(
        &vcfg,
        st.video_payload_type,
        true,
        st.camera_device.as_deref(),
        Some(Arc::clone(&st.background_effect)),
        st.local_video_ssrc,
    )
    .map_err(|e| e.to_string())?;
    let preview = tx.preview_sink_element().cloned();
    if let Some(ref q) = st.srtp_video_quality {
        tx.set_quality_controller(Arc::clone(q));
    }
    tx.start().map_err(|e| e.to_string())?;
    info!(camera = ?st.camera_device, "Hot-switched live SRTP webcam mid-call");
    st.srtp_video_tx = Some(tx);
    Ok(preview)
}
