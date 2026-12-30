//! Live mid-call audio & webcam hot-switching helpers separated from [`super::MediaState`]
//! data definitions.

use super::MediaState;
use conflux_media::{ScreenAudioCapture, WebRtcMicSender, WebRtcVideoSender};
use conflux_sfb_media::{SrtpAudioTransport, SrtpEndpointConfig, SrtpVideoSender};
use gtk4::gdk;
use gtk4::prelude::*;
use gtk4::{Overlay, Picture};
use tracing::{error, info};

/// Hot-switches the active SRTP or WebRTC/LiveKit audio pipeline to the newly chosen
/// PipeWire mic/speaker without dropping the call, causing cross-device dropouts, or losing
/// recovery ability if a chosen device fails to open.
pub(crate) fn hot_switch_audio_devices_selective(
    m: &mut MediaState,
    switch_mic: bool,
    switch_speaker: bool,
) -> bool {
    let mut ok = true;
    // 1. WebRTC / LiveKit speaker hot-switch
    if switch_speaker && let Some(ref tx) = m.webrtc_speaker_dev_tx {
        let _ = tx.send(m.selected_speaker.clone());
        info!(speaker = ?m.selected_speaker, "Hot-switched WebRTC speaker device mid-call");
    }
    // 2. WebRTC / LiveKit mic hot-switch (also re-binds `webrtcdsp` to the fresh
    //    `webrtcechoprobe` when the speaker pipeline is rebuilt on `switch_speaker`, preserving
    //    synchronized AEC3 clock & base_time across device switches!)
    if m.can_audio
        && (switch_mic || switch_speaker)
        && m.webrtc_outbound_tx
            .as_ref()
            .is_some_and(|tx| !tx.is_closed())
    {
        let was_muted = if let Some(old_mic) = m.webrtc_mic.take() {
            let mu = old_mic.is_muted();
            drop(old_mic);
            m.webrtc_mic_wanted_muted = mu;
            mu
        } else {
            m.webrtc_mic_wanted_muted
        };
        if let Some(outbound_tx) = m.webrtc_outbound_tx.clone() {
            match WebRtcMicSender::start_with_dsp_and_aec(
                outbound_tx,
                m.selected_mic.as_deref(),
                was_muted,
                std::sync::Arc::clone(&m.audio_dsp),
                m.webrtc_aec_clock.as_ref(),
            ) {
                Ok(new_mic) => {
                    info!(mic = ?m.selected_mic, "Hot-switched WebRTC mic device mid-call");
                    if let Some(old_cap) = m.screen_audio_capture.take() {
                        let was_sa_muted = old_cap.is_muted();
                        drop(old_cap);
                        if let Ok(new_cap) = ScreenAudioCapture::start(new_mic.screen_audio_mixer())
                        {
                            new_cap.set_muted(was_sa_muted);
                            m.screen_audio_capture = Some(new_cap);
                        }
                    }
                    m.webrtc_mic = Some(new_mic);
                }
                Err(e) => {
                    error!(error = %e, "Failed to restart WebRTC mic on new device");
                    ok = false;
                }
            }
        }
    }

    // 3. SfB SRTP audio hot-switch (still recovers if `srtp_audio` previously failed to open)
    let Some((local_rx_port, remote_tx_port, remote_key)) = m.audio_endpoint else {
        return ok;
    };
    let (mic_muted, spk_muted) = if let Some(old) = m.srtp_audio.take() {
        let mm = old.is_muted();
        let sm = old.is_speaker_muted();
        drop(old);
        m.webrtc_mic_wanted_muted = mm;
        (mm, sm)
    } else {
        (m.webrtc_mic_wanted_muted, false)
    };

    let cfg = SrtpEndpointConfig {
        local_bind_port: local_rx_port,
        remote_host: "127.0.0.1".into(),
        remote_port: remote_tx_port,
        local_key: m.local_srtp_key.raw,
        remote_key,
    };
    match SrtpAudioTransport::new_with_devices_dsp_and_ssrc(
        &cfg,
        false,
        m.selected_mic.as_deref(),
        m.selected_speaker.as_deref(),
        std::sync::Arc::clone(&m.audio_dsp),
        m.local_audio_ssrc,
    ) {
        Ok(mut transport) => {
            transport.set_muted(mic_muted || !m.can_audio);
            transport.set_speaker_muted(spk_muted);
            if let Err(e) = transport.start() {
                error!(error = %e, "Failed to restart SRTP audio on new device");
                ok = false;
            } else {
                info!(
                    mic = ?m.selected_mic,
                    speaker = ?m.selected_speaker,
                    "Hot-switched SRTP audio device mid-call"
                );
                if let Some(old_cap) = m.screen_audio_capture.take() {
                    let was_sa_muted = old_cap.is_muted();
                    drop(old_cap);
                    if let Ok(new_cap) = ScreenAudioCapture::start(transport.screen_audio_mixer()) {
                        new_cap.set_muted(was_sa_muted);
                        m.screen_audio_capture = Some(new_cap);
                    }
                }
                m.srtp_audio = Some(transport);
            }
        }
        Err(e) => {
            error!(error = %e, "Failed to re-init SRTP audio on new device");
            ok = false;
        }
    }
    ok
}

#[cfg(any(debug_assertions, feature = "test-harness"))]
pub(crate) fn hot_switch_audio_devices(m: &mut MediaState) {
    let _ = hot_switch_audio_devices_selective(m, true, true);
}

/// Hot-switches the active live webcam sender (SRTP or WebRTC/LiveKit) to the newly chosen
/// V4L2/PipeWire camera mid-call. Returns `false` if a previously active camera failed to reopen.
pub(crate) fn hot_switch_camera_device(
    m: &mut MediaState,
    local_preview_picture: &Picture,
    local_preview_frame: &Overlay,
) -> bool {
    // 1. WebRTC / LiveKit webcam hot-switch (independent of active screen share!)
    if m.webrtc_video_tx.is_some()
        && let Some(outbound_tx) = m.webrtc_outbound_tx.clone()
    {
        m.webrtc_video_tx = None;
        let preset = conflux_media::camera_resolution_preset();
        let (cw, ch) = preset.dimensions();
        let cfps = preset.fps();
        let sim_specs = m.desired_webcam_simulcast_specs(cw, ch, cfps);
        match WebRtcVideoSender::start_with_simulcast(
            conflux_media::VideoSource::Webcam,
            outbound_tx,
            conflux_media::webrtc::WebRtcMediaKind::Video,
            m.webrtc_video_codec,
            &sim_specs,
            m.selected_camera.as_deref(),
            Some(std::sync::Arc::clone(&m.background_effect)),
            cw,
            ch,
            cfps,
        ) {
            Ok(vtx) => {
                if let Some(ref kf) = m.webrtc_keyframe_flag {
                    vtx.set_keyframe_flag(std::sync::Arc::clone(kf));
                }
                if let Some(ref q) = m.webrtc_quality {
                    vtx.set_quality_controller(std::sync::Arc::clone(q));
                }
                if let Some(ref mask) = m.webrtc_sfu_subscribed_mask {
                    vtx.set_sfu_subscribed_mask(std::sync::Arc::clone(mask));
                }
                if let Some(sink) = vtx.preview_sink_element() {
                    let paintable = crate::video_paintable::coalesce_video_paintable(
                        sink.property::<gdk::Paintable>("paintable"),
                    );
                    local_preview_picture.set_paintable(Some(&paintable));
                    crate::meeting_view::sync_docked_self_paintable(m, Some(&paintable));
                    local_preview_frame.set_visible(m.should_show_floating_self_pip());
                }
                info!(camera = ?m.selected_camera, "Hot-switched live WebRTC webcam mid-call");
                m.webrtc_video_tx = Some(vtx);
                return true;
            }
            Err(e) => {
                error!(error = %e, "Failed to restart WebRTC webcam on newly selected camera");
                local_preview_picture.set_paintable(None::<&gdk::Paintable>);
                crate::meeting_view::sync_docked_self_paintable(m, None);
                local_preview_frame.set_visible(false);
                if let Some(ref cmd_tx) = m.webrtc_cmd_tx {
                    let _ = cmd_tx.try_send(conflux_core::WebRtcMediaCommand::SetCameraActive {
                        active: false,
                        width: 0,
                        height: 0,
                    });
                }
                return false;
            }
        }
    }

    // 2. SfB SRTP webcam hot-switch
    let Some(v_tx_port) = m.video_tx_port else {
        return true;
    };
    if m.srtp_video_tx.is_none() {
        return true;
    }
    m.srtp_video_tx = None;

    let vcfg = SrtpEndpointConfig {
        local_bind_port: 0,
        remote_host: "127.0.0.1".into(),
        remote_port: v_tx_port,
        local_key: m.local_video_srtp_key.raw,
        remote_key: m.local_video_srtp_key.raw,
    };
    match SrtpVideoSender::new_webcam_with_device_effect_and_ssrc(
        &vcfg,
        m.video_payload_type,
        true,
        m.selected_camera.as_deref(),
        Some(std::sync::Arc::clone(&m.background_effect)),
        m.local_video_ssrc,
    ) {
        Ok(tx) => {
            if let Some(sink) = tx.preview_sink_element() {
                let paintable = crate::video_paintable::coalesce_video_paintable(
                    sink.property::<gdk::Paintable>("paintable"),
                );
                local_preview_picture.set_paintable(Some(&paintable));
                crate::meeting_view::sync_docked_self_paintable(m, Some(&paintable));
                local_preview_frame.set_visible(m.should_show_floating_self_pip());
            }
            if let Some(ref q) = m.srtp_video_quality {
                tx.set_quality_controller(std::sync::Arc::clone(q));
            }
            if let Err(e) = tx.start() {
                error!(error = %e, "Failed to restart SRTP webcam on new camera");
                local_preview_picture.set_paintable(None::<&gdk::Paintable>);
                crate::meeting_view::sync_docked_self_paintable(m, None);
                local_preview_frame.set_visible(false);
                false
            } else {
                info!(camera = ?m.selected_camera, "Hot-switched live webcam mid-call");
                m.srtp_video_tx = Some(tx);
                true
            }
        }
        Err(e) => {
            error!(error = %e, "Failed to open newly selected camera");
            local_preview_picture.set_paintable(None::<&gdk::Paintable>);
            local_preview_frame.set_visible(false);
            false
        }
    }
}
