//! Media teardown, pre-join mic monitor, local screen-share stop, and multi-monitor presenter
//! mode orchestration split out of [`super::AppContext`].

use super::*;

impl AppContext {
    /// Single source of truth for tearing down live audio, video, screen share, popout,
    /// presenter companion, and screen-sleep inhibition.
    pub(crate) fn teardown_media(&self) {
        let (popout_to_close, pw_to_hide, should_restore_main) = {
            self.webrtc_start_gen.fetch_add(1, Ordering::SeqCst);
            if let Ok(mut g) = self.webrtc_start_task.lock()
                && let Some(h) = g.take()
            {
                h.abort();
            }
            if let Ok(mut g) = self.av_neg_task.lock()
                && let Some(h) = g.take()
            {
                h.abort();
            }
            if let Ok(mut g) = self.as_init_task.lock()
                && let Some(h) = g.take()
            {
                h.abort();
            }
            {
                let vsr_slot = Arc::clone(&self.vsr_task);
                let nice_slot = Arc::clone(&self.nice_ice);
                let offer_slot = Arc::clone(&self.app_sharing_offer);
                self.rt.spawn(async move {
                    if let Some(h) = vsr_slot.lock().await.take() {
                        h.abort();
                    }
                    *nice_slot.lock().await = None;
                    *offer_slot.lock().await = None;
                });
            }
            let mut m = self.media.borrow_mut();
            m.release_call_inhibit(&self.app);
            m.audio = None;
            m.mic_monitor = None;
            m.settings_test_video = None;
            m.srtp_audio = None;
            m.srtp_video_tx = None;
            m.srtp_video_rx = None;
            m.video_tx_port = None;
            m.audio_endpoint = None;
            m.local_audio_ssrc = None;
            m.local_video_ssrc = None;
            m.sdp_version = 0;
            m.local_srtp_key = SrtpKeyMaterial::generate();
            m.local_video_srtp_key = SrtpKeyMaterial::generate();
            m.remote_tiles.clear();
            m.roster_participants.clear();
            m.participant_meta.clear();
            m.self_participant_id = None;
            m.pinned_ssrcs.clear();
            m.layout_before_auto_screenshare = None;
            m.stage_page = 0;
            m.last_viewport_reports.clear();
            m.raised_hands.clear();
            m.active_reactions.clear();
            m.video = None;
            m.prejoin_video = None;
            m.screencast = None;
            m.screen_capture = None;
            m.rdp_active = false;
            m.stage_is_whiteboard = false;
            m.rdp_resolution = None;
            m.screen_zoom = 1.0;
            m.screen_popped_out = false;
            m.fake_screen_sharing = false;
            m.av_started = false;
            m.app_sharing_started = false;
            m.connected_since = None;
            m.breakout_timers.clear();
            m.typing_users.clear();
            m.unread_chat_count = 0;
            m.active_speaker_name = None;
            m.ptt_active = false;
            m.prejoin_cam_wanted = false;
            if let Some(cmd_tx) = m.webrtc_cmd_tx.take() {
                let _ = cmd_tx.try_send(conflux_core::WebRtcMediaCommand::Close);
            }
            m.webrtc_outbound_tx = None;
            m.webrtc_keyframe_flag = None;
            m.webrtc_screen_keyframe_flag = None;
            m.webrtc_quality = None;
            m.webrtc_sfu_subscribed_mask = None;
            m.webrtc_e2ee = None;
            m.srtp_video_quality = None;
            m.webrtc_mic = None;
            m.webrtc_video_tx = None;
            m.webrtc_screen_tx = None;
            m.webrtc_screen_quality = None;
            m.recent_speakers.clear();
            let should_restore = m.take_restore_main_window();
            m.webrtc_simulcast_rids.clear();
            m.webrtc_video_codec = conflux_media::VideoCodec::Vp8;
            m.webrtc_aec_clock = None;
            m.webrtc_screen_audio_mode = conflux_core::ScreenAudioMode::DedicatedTrack;
            m.stop_screen_audio();
            m.webrtc_speaker_dev_tx = None;
            m.webrtc_speaker_muted.store(false, Ordering::Relaxed);
            m.webrtc_audio_rx_packets.store(0, Ordering::Relaxed);
            m.webrtc_media_started = false;
            m.webrtc_media_pending = false;
            if let Some(h) = m.webrtc_rx_task.take() {
                h.abort();
            }
            if let Some(h) = m.webrtc_speakers_task.take() {
                h.abort();
            }
            if let Some(h) = m.rdp_task.take() {
                h.abort();
            }
            super::super::vbss::clear_vbss_state(&mut m, &self.rt);
            (
                m.popout_window.take(),
                m.presenter_window.clone(),
                should_restore,
            )
        };
        // Present main window ONLY AFTER `MediaState` RefCell borrow is dropped!
        if should_restore_main {
            self.window.set_visible(true);
            self.window.present();
            crate::stage::sync_remote_video_viewports(&self.meeting.stage_container, &self.media);
        }
        if let Some(pw) = pw_to_hide {
            pw.hide();
        }
        crate::stage::sync_remote_video_viewports(&self.meeting.stage_container, &self.media);
        self.meeting.presenter_dock_btn.set_visible(false);
        if let Some(w) = popout_to_close {
            w.set_child(None::<&gtk4::Widget>);
            w.destroy();
        }
        self.meeting
            .video_picture
            .set_paintable(None::<&gdk::Paintable>);
        clear_slide_pixbuf_cache();
        self.meeting
            .local_preview_picture
            .set_paintable(None::<&gdk::Paintable>);
        self.meeting.local_preview_hand_badge.set_visible(false);
        self.meeting.local_preview_reaction_badge.set_visible(false);
        self.meeting.local_preview_reaction_badge.set_text("");
        self.meeting.local_preview_frame.set_visible(false);
        self.meeting.typing_label.set_visible(false);
        self.meeting.typing_label.set_text("");
        self.prejoin
            .prejoin_mic_test_btn
            .set_label(&tr("prejoin.mic_test"));
        self.prejoin.prejoin_mic_bar.set_fraction(0.0);
        self.settings
            .test_mic_btn
            .set_label(&tr("settings.test_mic"));
        self.settings.mic_level_bar.set_fraction(0.0);
        self.settings
            .test_video_preview
            .set_paintable(None::<&gdk::Paintable>);
        self.settings.test_video_preview.set_visible(false);
        self.settings
            .test_video_btn
            .set_label(&tr("settings.test_video"));
        set_dock_btn_state(
            &self.meeting.mic_btn,
            "microphone-disabled-symbolic",
            &tr("dock.muted"),
            DockStyle::Danger,
        );
        set_dock_btn_state(
            &self.meeting.speaker_btn,
            "audio-volume-high-symbolic",
            &tr("dock.audio"),
            DockStyle::Normal,
        );
        set_dock_btn_state(
            &self.meeting.cam_btn,
            "camera-disabled-symbolic",
            &tr("dock.camera"),
            DockStyle::Danger,
        );
        set_dock_btn_state(
            &self.meeting.share_btn,
            "screen-shared-symbolic",
            &tr("dock.share"),
            DockStyle::Normal,
        );
        self.rebuild_stage();
    }

    /// Starts the always-on Pre-Join microphone level monitor whenever on the `"join"` screen.
    pub(crate) fn ensure_prejoin_mic_monitor(&self) {
        if !self.auto_prejoin_mic
            || self.stack.visible_child_name().as_deref() != Some("join")
            || std::env::var("CONFLUX_NO_AUTO_MIC_MONITOR").is_ok()
        {
            return;
        }
        let mut m = self.media.borrow_mut();
        if m.mic_monitor.is_some() {
            return;
        }
        if let Ok(mon) = conflux_media::MicLevelMonitor::new_raw(m.selected_mic.as_deref()) {
            m.mic_monitor = Some(mon);
        }
    }

    /// Single source of truth for stopping an active local screen share across ALL protocols
    /// (WebRTC, SfB VbSS, SfB Legacy RDP) — invoked from the dock Share button, Minimal Mode Stop,
    /// capability revocation, and external GNOME/Wayland PipeWire termination.
    pub(crate) fn stop_local_screen_share(&self) -> bool {
        let (was_sharing, was_webrtc, cleared_rdp, pw_to_hide, should_restore_main) = {
            let mut m = self.media.borrow_mut();
            let active = m.screencast.is_some()
                || m.screen_capture.is_some()
                || m.vbss_video_tx.is_some()
                || m.webrtc_screen_tx.is_some()
                || m.fake_screen_sharing;
            if !active {
                let restore = m.take_restore_main_window();
                (false, false, false, None, restore)
            } else {
                if let Some(h) = m.rdp_task.take() {
                    h.abort();
                }
                crate::app::vbss::clear_vbss_state(&mut m, &self.rt);
                let was_webrtc = m.webrtc_cmd_tx.is_some();
                m.stop_screen_audio();
                if was_webrtc {
                    m.webrtc_screen_tx = None;
                    m.webrtc_screen_quality = None;
                    if let Some(ref cmd_tx) = m.webrtc_cmd_tx {
                        let _ = cmd_tx.try_send(
                            conflux_core::WebRtcMediaCommand::SetScreenShareActive {
                                active: false,
                                width: 0,
                                height: 0,
                                has_audio: false,
                            },
                        );
                    }
                }
                m.screen_capture = None;
                m.screencast = None;
                m.fake_screen_sharing = false;
                let cleared_rdp = if !m.stage_is_whiteboard && m.rdp_active {
                    m.rdp_active = false;
                    m.screen_popped_out = false;
                    m.rdp_resolution = None;
                    m.screen_zoom = 1.0;
                    true
                } else {
                    false
                };
                let restore = m.take_restore_main_window();
                (
                    true,
                    was_webrtc,
                    cleared_rdp,
                    m.presenter_window.clone(),
                    restore,
                )
            }
        };
        // Present main window ONLY AFTER `MediaState` RefCell borrow is dropped!
        if should_restore_main {
            self.window.set_visible(true);
            self.window.present();
            crate::stage::sync_remote_video_viewports(&self.meeting.stage_container, &self.media);
        }
        if !was_sharing {
            return false;
        }
        if cleared_rdp {
            self.meeting
                .video_picture
                .set_paintable(None::<&gdk::Paintable>);
            self.header.popout_screen_check.set_active(false);
            crate::stage::sync_popout_window(
                &self.meeting.stage_container,
                &self.meeting.video_picture,
                &self.meeting.local_preview_frame,
                &self.media,
                &self.header.layout_btn,
                &self.header.popout_screen_check,
            );
        }
        if let Some(pw) = pw_to_hide {
            pw.hide();
        }
        crate::stage::sync_remote_video_viewports(&self.meeting.stage_container, &self.media);
        self.meeting.presenter_dock_btn.set_visible(false);
        set_dock_btn_state(
            &self.meeting.share_btn,
            "screen-shared-symbolic",
            &tr("dock.share"),
            DockStyle::Normal,
        );
        self.header
            .status_pill
            .set_tooltip_text(Some("Connected to meeting"));
        if !was_webrtc && let Some(client) = self.active_sfb_client() {
            let offer_slot = Arc::clone(&self.app_sharing_offer);
            self.rt.spawn(async move {
                *offer_slot.lock().await = None;
                if let Err(e) = client.read().await.stop_application_sharing().await {
                    tracing::error!(error = %e, "Stop RDP screen sharing failed");
                }
            });
        }
        true
    }

    /// Applies configurable multi-monitor & window-mode behavior when starting a local screen share:
    /// - `"auto"` (Default): on a 2+ monitor setup, keeps **Full Window** on the non-shared monitor
    ///   (moving Conflux to another monitor if it is sitting on the shared monitor); on a single
    ///   monitor, hides `main_window` and enters **Minimal Mode** so Conflux is not captured.
    /// - `"full_window"`: keeps Full Window visible (moving to another monitor if sitting on the
    ///   shared monitor on a 2+ monitor setup).
    /// - `"minimal"`: always hides `main_window` and enters Minimal Mode.
    pub(crate) fn apply_share_started_window_mode(
        &self,
        is_monitor: bool,
        shared_pos: Option<(i32, i32)>,
        shared_size: Option<(i32, i32)>,
    ) {
        let mode = ShareStartMode::from_key(&self.media.borrow().settings.share_start_mode);
        let probe = probe_monitor_placement(&self.window, is_monitor, shared_pos, shared_size);
        match decide_share_start_action(
            mode,
            probe.monitor_count,
            probe.window_on_shared_monitor,
            probe.non_shared_monitor.is_some(),
        ) {
            ShareStartAction::EnterMinimalMode => {
                crate::presenter_window::enter_minimal_presenter_mode(
                    &self.media,
                    &self.app,
                    &self.window,
                    true,
                );
            }
            ShareStartAction::MoveFullWindowToOtherMonitor => {
                if let Some(target_mon) = probe.non_shared_monitor {
                    tracing::info!(
                        monitor = ?target_mon.connector(),
                        "Moving Conflux full window to non-shared monitor on screen share start"
                    );
                    self.window.fullscreen_on_monitor(&target_mon);
                }
                self.window.present();
            }
            ShareStartAction::KeepFullWindow => {
                self.window.present();
            }
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum ShareStartMode {
    Auto,
    FullWindow,
    Minimal,
}

impl ShareStartMode {
    pub(crate) fn from_key(key: &str) -> Self {
        match key {
            "full_window" => Self::FullWindow,
            "minimal" => Self::Minimal,
            _ => Self::Auto,
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum ShareStartAction {
    KeepFullWindow,
    MoveFullWindowToOtherMonitor,
    EnterMinimalMode,
}

/// Pure policy deciding how the main window should behave when starting a local screen share.
pub(crate) fn decide_share_start_action(
    mode: ShareStartMode,
    monitor_count: u32,
    window_on_shared_monitor: bool,
    has_other_monitor: bool,
) -> ShareStartAction {
    match mode {
        ShareStartMode::Minimal => ShareStartAction::EnterMinimalMode,
        ShareStartMode::FullWindow => {
            if monitor_count >= 2 && window_on_shared_monitor && has_other_monitor {
                ShareStartAction::MoveFullWindowToOtherMonitor
            } else {
                ShareStartAction::KeepFullWindow
            }
        }
        ShareStartMode::Auto => {
            if monitor_count >= 2 {
                if window_on_shared_monitor && has_other_monitor {
                    ShareStartAction::MoveFullWindowToOtherMonitor
                } else {
                    ShareStartAction::KeepFullWindow
                }
            } else {
                ShareStartAction::EnterMinimalMode
            }
        }
    }
}

struct MonitorPlacementProbe {
    monitor_count: u32,
    window_on_shared_monitor: bool,
    non_shared_monitor: Option<gdk::Monitor>,
}

fn probe_monitor_placement(
    window: &gtk4::ApplicationWindow,
    is_monitor: bool,
    shared_pos: Option<(i32, i32)>,
    shared_size: Option<(i32, i32)>,
) -> MonitorPlacementProbe {
    let Some(display) = gdk::Display::default() else {
        return MonitorPlacementProbe {
            monitor_count: 1,
            window_on_shared_monitor: true,
            non_shared_monitor: None,
        };
    };
    let monitors_model = display.monitors();
    let monitor_count = monitors_model.n_items();
    if monitor_count < 2 {
        return MonitorPlacementProbe {
            monitor_count,
            window_on_shared_monitor: true,
            non_shared_monitor: None,
        };
    }
    let monitors: Vec<gdk::Monitor> = (0..monitor_count)
        .filter_map(|i| {
            monitors_model
                .item(i)
                .and_then(|o| o.downcast::<gdk::Monitor>().ok())
        })
        .collect();
    let win_mon = window
        .surface()
        .and_then(|s| display.monitor_at_surface(&s));
    let same_monitor = |a: &gdk::Monitor, b: &gdk::Monitor| -> bool {
        a.geometry() == b.geometry() && a.connector() == b.connector()
    };

    // Identify which monitor is being shared: prefer explicit portal origin+size center point,
    // then fall back to matching a unique monitor's dimensions when sharing a full monitor.
    let shared_mon = if let Some((px, py)) = shared_pos {
        let (sw, sh) = shared_size.unwrap_or((1, 1));
        let cx = px + sw / 2;
        let cy = py + sh / 2;
        monitors.iter().find(|m| {
            let g = m.geometry();
            cx >= g.x() && cx < g.x() + g.width() && cy >= g.y() && cy < g.y() + g.height()
        })
    } else if is_monitor && let Some((sw, sh)) = shared_size {
        let matches: Vec<&gdk::Monitor> = monitors
            .iter()
            .filter(|m| {
                let g = m.geometry();
                let sf = m.scale_factor().max(1);
                (g.width() == sw && g.height() == sh)
                    || (g.width() * sf == sw && g.height() * sf == sh)
            })
            .collect();
        if matches.len() == 1 {
            Some(matches[0])
        } else {
            None
        }
    } else {
        None
    };

    let window_on_shared_monitor = match (win_mon.as_ref(), shared_mon) {
        (Some(wm), Some(sm)) => same_monitor(wm, sm),
        _ => false,
    };
    let non_shared_monitor = match shared_mon {
        Some(sm) => monitors.iter().find(|m| !same_monitor(m, sm)).cloned(),
        None => win_mon
            .as_ref()
            .and_then(|wm| monitors.iter().find(|m| !same_monitor(m, wm)).cloned()),
    };

    MonitorPlacementProbe {
        monitor_count,
        window_on_shared_monitor,
        non_shared_monitor,
    }
}

#[cfg(test)]
mod share_start_tests {
    use super::*;

    #[test]
    fn share_start_policy_handles_auto_full_and_minimal_modes() {
        // Default Auto: 2+ monitors keeps Full Window on the non-shared monitor
        assert_eq!(
            decide_share_start_action(ShareStartMode::Auto, 2, false, true),
            ShareStartAction::KeepFullWindow
        );
        // Default Auto: 2+ monitors when sitting on shared monitor moves Full Window to other monitor
        assert_eq!(
            decide_share_start_action(ShareStartMode::Auto, 2, true, true),
            ShareStartAction::MoveFullWindowToOtherMonitor
        );
        // Default Auto: 1 monitor enters Minimal Mode so Conflux does not capture itself
        assert_eq!(
            decide_share_start_action(ShareStartMode::Auto, 1, true, false),
            ShareStartAction::EnterMinimalMode
        );
        // Always Full Window: never auto-enters Minimal Mode even on 1 monitor
        assert_eq!(
            decide_share_start_action(ShareStartMode::FullWindow, 1, true, false),
            ShareStartAction::KeepFullWindow
        );
        assert_eq!(
            decide_share_start_action(ShareStartMode::FullWindow, 2, true, true),
            ShareStartAction::MoveFullWindowToOtherMonitor
        );
        // Always Minimal Mode: enters Minimal Mode even on 2+ monitors
        assert_eq!(
            decide_share_start_action(ShareStartMode::Minimal, 2, false, true),
            ShareStartAction::EnterMinimalMode
        );
    }
}
