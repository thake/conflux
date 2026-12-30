//! Live PipeWire / PulseAudio / V4L2 device hot-plug reconciliation for the GTK4 UI.
//!
//! Applies incoming [`conflux_media::DeviceSnapshot`] updates to Settings dropdowns without
//! firing spurious settings-save callbacks, preserves active selections across device
//! additions/reorders, and gracefully falls back active pipelines to System Default when a
//! currently selected device is unplugged.

use super::context::AppContext;
use crate::i18n::tr;
use crate::state::{hot_switch_audio_devices_selective, hot_switch_camera_device};
use crate::theme::{DockStyle, set_dock_btn_state};
use conflux_media::{
    DeviceSnapshot, MediaDeviceInfo, MicLevelMonitor, VideoPipeline, VideoSource,
    reconcile_device_selection,
};
use gtk4::gdk;
use gtk4::prelude::*;
use gtk4::{DropDown, StringList};
use std::cell::RefCell;
use std::rc::Rc;
use std::sync::Arc;
use tracing::{error, info};

fn refresh_dropdown(
    dd: &DropDown,
    targets_cell: &Rc<RefCell<Vec<Option<String>>>>,
    devices: &[MediaDeviceInfo],
    current_target: Option<&str>,
) -> conflux_media::DeviceReconcileResult {
    let res = reconcile_device_selection(devices, current_target);
    let mut names = Vec::with_capacity(devices.len() + 1);
    names.push(tr("settings.device_default"));
    for d in devices {
        names.push(d.display_name.clone());
    }
    let refs: Vec<&str> = names.iter().map(String::as_str).collect();
    *targets_cell.borrow_mut() = res.targets.clone();
    dd.set_model(Some(&StringList::new(&refs)));
    dd.set_selected(res.selected_index as u32);
    res
}

/// Applies the initial background-enumerated [`DeviceSnapshot`] at startup, populating
/// Settings dropdowns and reconciling persisted device selections silently (without emitting
/// live "unplugged" toasts if a previously saved USB headset is not connected at launch).
pub(crate) fn handle_devices_initialized(ctx: &AppContext, snapshot: DeviceSnapshot) {
    let (cur_mic, cur_spk, cur_cam) = {
        let m = ctx.media.borrow();
        (
            m.selected_mic.clone(),
            m.selected_speaker.clone(),
            m.selected_camera.clone(),
        )
    };

    ctx.settings.suppress_device_sync.set(true);
    let mic_res = refresh_dropdown(
        &ctx.settings.mic_dropdown,
        &ctx.settings.mic_targets,
        &snapshot.mics,
        cur_mic.as_deref(),
    );
    let spk_res = refresh_dropdown(
        &ctx.settings.speaker_dropdown,
        &ctx.settings.speaker_targets,
        &snapshot.speakers,
        cur_spk.as_deref(),
    );
    let cam_res = refresh_dropdown(
        &ctx.settings.camera_dropdown,
        &ctx.settings.camera_targets,
        &snapshot.cameras,
        cur_cam.as_deref(),
    );
    ctx.settings.suppress_device_sync.set(false);

    let retry_prejoin_mic = {
        let mut m = ctx.media.borrow_mut();
        if mic_res.fell_back_to_default {
            m.selected_mic = None;
        }
        if spk_res.fell_back_to_default {
            m.selected_speaker = None;
        }
        if cam_res.fell_back_to_default {
            m.selected_camera = None;
        }
        mic_res.fell_back_to_default && m.mic_monitor.is_none()
    };
    if retry_prejoin_mic && ctx.stack.visible_child_name().as_deref() == Some("join") {
        ctx.ensure_prejoin_mic_monitor();
    }
    info!(
        mics = snapshot.mics.len(),
        speakers = snapshot.speakers.len(),
        cameras = snapshot.cameras.len(),
        "Populated audio/video device lists asynchronously"
    );
}

/// Applies a refreshed [`DeviceSnapshot`] to the Settings dropdowns and active media pipelines.
pub(crate) fn handle_devices_changed(ctx: &AppContext, snapshot: DeviceSnapshot) {
    let (cur_mic, cur_spk, cur_cam) = {
        let m = ctx.media.borrow();
        (
            m.selected_mic.clone(),
            m.selected_speaker.clone(),
            m.selected_camera.clone(),
        )
    };

    ctx.settings.suppress_device_sync.set(true);
    let mic_res = refresh_dropdown(
        &ctx.settings.mic_dropdown,
        &ctx.settings.mic_targets,
        &snapshot.mics,
        cur_mic.as_deref(),
    );
    let spk_res = refresh_dropdown(
        &ctx.settings.speaker_dropdown,
        &ctx.settings.speaker_targets,
        &snapshot.speakers,
        cur_spk.as_deref(),
    );
    let cam_res = refresh_dropdown(
        &ctx.settings.camera_dropdown,
        &ctx.settings.camera_targets,
        &snapshot.cameras,
        cur_cam.as_deref(),
    );
    ctx.settings.suppress_device_sync.set(false);

    info!(
        mics = snapshot.mics.len(),
        speakers = snapshot.speakers.len(),
        cameras = snapshot.cameras.len(),
        mic_fallback = mic_res.fell_back_to_default,
        speaker_fallback = spk_res.fell_back_to_default,
        camera_fallback = cam_res.fell_back_to_default,
        "Refreshed audio/video device lists after hot-plug event"
    );

    let mut fallback_messages: Vec<String> = Vec::new();
    {
        let mut m = ctx.media.borrow_mut();

        if mic_res.fell_back_to_default {
            m.selected_mic = None;
            if m.mic_monitor.is_some() {
                let was_auto = m.mic_monitor_is_auto_prejoin;
                m.mic_monitor = None;
                let mon_res = if was_auto {
                    MicLevelMonitor::new_raw(None)
                } else {
                    MicLevelMonitor::new_with_dsp(None, Arc::clone(&m.audio_dsp))
                };
                match mon_res {
                    Ok(mon) => {
                        m.mic_monitor = Some(mon);
                        m.mic_monitor_is_auto_prejoin = was_auto;
                    }
                    Err(e) => {
                        error!(error = %e, "Failed to restart mic monitor on default device");
                        m.mic_monitor_is_auto_prejoin = false;
                        ctx.settings.mic_level_bar.set_fraction(0.0);
                        ctx.prejoin.prejoin_mic_bar.set_fraction(0.0);
                        ctx.settings
                            .test_mic_btn
                            .set_label(&tr("settings.test_mic"));
                        ctx.prejoin
                            .prejoin_mic_test_btn
                            .set_label(&tr("prejoin.mic_test"));
                    }
                }
            }
            if m.can_audio
                && !hot_switch_audio_devices_selective(&mut m, true, false)
                && m.webrtc_mic.is_none()
                && m.srtp_audio.is_none()
            {
                m.ptt_active = false;
                m.sync_webrtc_server_mic_mute();
                m.stop_screen_audio_async(&ctx.rt);
                set_dock_btn_state(
                    &ctx.meeting.mic_btn,
                    "microphone-disabled-symbolic",
                    &tr("dock.muted"),
                    DockStyle::Danger,
                );
                if let Some(ref pw) = m.presenter_window {
                    pw.sync_control_states(&m);
                }
                fallback_messages.push(tr("media.mic_switch_failed"));
            } else {
                fallback_messages.push(tr("devices.mic_unplugged"));
            }
        }

        if spk_res.fell_back_to_default {
            m.selected_speaker = None;
            let switched = hot_switch_audio_devices_selective(&mut m, false, true);
            if m.can_audio && !switched && m.webrtc_mic.is_none() && m.srtp_audio.is_none() {
                m.ptt_active = false;
                m.sync_webrtc_server_mic_mute();
                m.stop_screen_audio_async(&ctx.rt);
                set_dock_btn_state(
                    &ctx.meeting.mic_btn,
                    "microphone-disabled-symbolic",
                    &tr("dock.muted"),
                    DockStyle::Danger,
                );
                if let Some(ref pw) = m.presenter_window {
                    pw.sync_control_states(&m);
                }
                fallback_messages.push(tr("media.mic_switch_failed"));
            }
            fallback_messages.push(tr("devices.speaker_unplugged"));
        }

        if cam_res.fell_back_to_default {
            m.selected_camera = None;
            if m.prejoin_video.is_some() {
                m.prejoin_video = None;
                match VideoPipeline::new_with_device_and_effect(
                    VideoSource::Webcam,
                    None,
                    Some(Arc::clone(&m.background_effect)),
                ) {
                    Ok(v) => {
                        let paintable = crate::video_paintable::coalesce_video_paintable(
                            v.sink_element().property::<gdk::Paintable>("paintable"),
                        );
                        ctx.prejoin.prejoin_picture.set_paintable(Some(&paintable));
                        if v.start().is_ok() {
                            ctx.prejoin.prejoin_placeholder.set_visible(false);
                            m.prejoin_video = Some(v);
                        } else {
                            m.prejoin_cam_wanted = false;
                            ctx.prejoin
                                .prejoin_picture
                                .set_paintable(None::<&gdk::Paintable>);
                            ctx.prejoin.prejoin_placeholder.set_visible(true);
                            set_dock_btn_state(
                                &ctx.prejoin.prejoin_cam_btn,
                                "camera-disabled-symbolic",
                                &tr("prejoin.camera_off"),
                                DockStyle::Danger,
                            );
                        }
                    }
                    Err(e) => {
                        error!(error = %e, "Failed to restart pre-join camera on default device");
                        m.prejoin_cam_wanted = false;
                        ctx.prejoin
                            .prejoin_picture
                            .set_paintable(None::<&gdk::Paintable>);
                        ctx.prejoin.prejoin_placeholder.set_visible(true);
                        set_dock_btn_state(
                            &ctx.prejoin.prejoin_cam_btn,
                            "camera-disabled-symbolic",
                            &tr("prejoin.camera_off"),
                            DockStyle::Danger,
                        );
                    }
                }
            }
            if !hot_switch_camera_device(
                &mut m,
                &ctx.meeting.local_preview_picture,
                &ctx.meeting.local_preview_frame,
            ) {
                set_dock_btn_state(
                    &ctx.meeting.cam_btn,
                    "camera-disabled-symbolic",
                    &tr("dock.camera"),
                    DockStyle::Danger,
                );
                if let Some(ref pw) = m.presenter_window {
                    pw.sync_control_states(&m);
                }
            }
            fallback_messages.push(tr("devices.camera_unplugged"));
        }
    }

    if !fallback_messages.is_empty() {
        let joined = fallback_messages.join(" · ");
        if ctx.stack.visible_child_name().as_deref() == Some("meeting") {
            ctx.show_toast(&joined, 4);
        } else {
            crate::prejoin_view::set_join_status_info(&ctx.prejoin.join_status, &joined);
        }
    } else if ctx.settings.window.is_visible()
        && ctx.stack.visible_child_name().as_deref() == Some("meeting")
    {
        ctx.show_toast(&tr("devices.updated"), 3);
    }
}
