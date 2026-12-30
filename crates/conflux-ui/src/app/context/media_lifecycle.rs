//! Media teardown, pre-join mic monitor, local screen-share stop, and multi-monitor presenter
//! mode orchestration split out of [`super::AppContext`].

use super::*;

impl AppContext {
    /// Single source of truth for tearing down live audio, video, screen share, popout,
    /// presenter companion, and screen-sleep inhibition.
    pub(crate) fn teardown_media(&self) {
        let (popout_to_close, pw_to_hide, should_restore_main, was_auto_fs) = {
            let expected_sgen = self.session_gen.load(Ordering::SeqCst);
            let expected_wgen = self.webrtc_start_gen.fetch_add(1, Ordering::SeqCst) + 1;
            self.screencast_gen.fetch_add(1, Ordering::SeqCst);
            self.portal_session_gen.fetch_add(1, Ordering::SeqCst);
            self.vbss_gen.fetch_add(1, Ordering::SeqCst);
            self.screencast_request_in_flight.set(None);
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
            if let Ok(mut g) = self.av_act_task.lock()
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
                let sgen_ref = Arc::clone(&self.session_gen);
                let wgen_ref = Arc::clone(&self.webrtc_start_gen);
                let vsr_slot = Arc::clone(&self.vsr_task);
                let nice_slot = Arc::clone(&self.nice_ice);
                let offer_slot = Arc::clone(&self.app_sharing_offer);
                self.rt.spawn(async move {
                    let still_owner = || {
                        sgen_ref.load(Ordering::SeqCst) == expected_sgen
                            && wgen_ref.load(Ordering::SeqCst) == expected_wgen
                    };
                    {
                        let mut g = vsr_slot.lock().await;
                        if !still_owner() {
                            return;
                        }
                        if let Some(h) = g.take() {
                            h.abort();
                        }
                    }
                    let taken_nice = {
                        let mut g = nice_slot.lock().await;
                        if !still_owner() {
                            return;
                        }
                        g.take()
                    };
                    if let Some(nice) = taken_nice {
                        let _ = tokio::task::spawn_blocking(move || drop(nice)).await;
                    }
                    {
                        let mut g = offer_slot.lock().await;
                        if still_owner() {
                            *g = None;
                        }
                    }
                });
            }
            let mut m = self.media.borrow_mut();
            m.share_placement_gen = m.share_placement_gen.wrapping_add(1);
            m.auto_unfullscreen_placement_gen = None;
            m.release_call_inhibit(&self.app);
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
            m.muted_participants.clear();
            m.active_reactions.clear();
            m.stop_screenshare_pipelines_async(&self.rt);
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
            m.first_unread_chat_row = None;
            m.stage_pointer_pressed = false;
            m.strip_drag_pending = false;
            m.pip_drag_active = false;
            let was_auto_fs = std::mem::replace(&mut m.auto_fullscreened_for_share, false);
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
            m.webrtc_screen_quality = None;
            m.webrtc_sfu_subscribed_mask = None;
            m.webrtc_e2ee = None;
            m.srtp_video_quality = None;
            m.recent_speakers.clear();
            let should_restore = m.take_restore_main_window();
            m.webrtc_simulcast_rids.clear();
            m.webrtc_video_codec = conflux_media::VideoCodec::Vp8;
            m.webrtc_aec_clock = None;
            m.webrtc_screen_audio_mode = conflux_core::ScreenAudioMode::DedicatedTrack;
            m.drain_media_pipelines_async(&self.rt);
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
            super::super::vbss::clear_vbss_state(&mut m, &self.rt, &self.vbss_gen);
            (
                m.popout_window.take(),
                m.presenter_window.clone(),
                should_restore,
                was_auto_fs,
            )
        };
        // Present main window ONLY AFTER `MediaState` RefCell borrow is dropped, and BEFORE
        // `unfullscreen()` so Wayland compositors always apply unfullscreen to a mapped surface.
        if should_restore_main {
            self.window.set_visible(true);
            self.window.present();
            crate::stage::sync_remote_video_viewports(&self.meeting.stage_container, &self.media);
        }
        if was_auto_fs {
            self.window.unfullscreen();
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
            m.mic_monitor_is_auto_prejoin = true;
        }
    }

    /// Single source of truth for stopping an active local screen share across ALL protocols
    /// (WebRTC, SfB VbSS, SfB Legacy RDP) — invoked from the dock Share button, Minimal Mode Stop,
    /// capability revocation, and external GNOME/Wayland PipeWire termination.
    pub(crate) fn stop_local_screen_share(&self) -> bool {
        let (
            was_sharing,
            was_webrtc,
            cleared_rdp,
            pw_to_hide,
            should_restore_main,
            should_unfullscreen,
        ) = {
            let mut m = self.media.borrow_mut();
            self.screencast_gen.fetch_add(1, Ordering::SeqCst);
            self.portal_session_gen.fetch_add(1, Ordering::SeqCst);
            m.share_placement_gen = m.share_placement_gen.wrapping_add(1);
            m.auto_unfullscreen_placement_gen = None;
            let active = m.screencast.is_some()
                || m.screen_capture.is_some()
                || m.vbss_video_tx.is_some()
                || m.webrtc_screen_tx.is_some()
                || m.fake_screen_sharing;
            if !active {
                let restore = m.take_restore_main_window();
                let unfs = std::mem::replace(&mut m.auto_fullscreened_for_share, false);
                (false, false, false, None, restore, unfs)
            } else {
                if let Some(h) = m.rdp_task.take() {
                    h.abort();
                }
                if let Ok(mut g) = self.as_init_task.lock()
                    && let Some(h) = g.take()
                {
                    h.abort();
                }
                crate::app::vbss::clear_vbss_state(&mut m, &self.rt, &self.vbss_gen);
                let was_webrtc = m.webrtc_cmd_tx.is_some();
                if was_webrtc && let Some(ref cmd_tx) = m.webrtc_cmd_tx {
                    let _ =
                        cmd_tx.try_send(conflux_core::WebRtcMediaCommand::SetScreenShareActive {
                            active: false,
                            width: 0,
                            height: 0,
                            has_audio: false,
                        });
                }
                m.stop_screen_audio_async(&self.rt);
                m.stop_screenshare_pipelines_async(&self.rt);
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
                let unfs = std::mem::replace(&mut m.auto_fullscreened_for_share, false);
                (
                    true,
                    was_webrtc,
                    cleared_rdp,
                    m.presenter_window.clone(),
                    restore,
                    unfs,
                )
            }
        };
        // Present main window ONLY AFTER `MediaState` RefCell borrow is dropped, and BEFORE
        // `unfullscreen()` so Wayland compositors always apply unfullscreen to a mapped surface.
        if should_restore_main {
            self.window.set_visible(true);
            self.window.present();
            crate::stage::sync_remote_video_viewports(&self.meeting.stage_container, &self.media);
        }
        if should_unfullscreen {
            self.window.unfullscreen();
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
        let action = decide_share_start_action(
            mode,
            probe.monitor_count,
            probe.window_on_shared_monitor,
            probe.non_shared_monitor.is_some(),
        );
        tracing::info!(
            ?mode,
            ?action,
            monitor_count = probe.monitor_count,
            window_on_shared_monitor = probe.window_on_shared_monitor,
            target_monitor = ?probe.non_shared_monitor.as_ref().and_then(|m| m.connector()),
            is_monitor,
            ?shared_pos,
            ?shared_size,
            "Resolved screen-share window placement"
        );
        match action {
            ShareStartAction::EnterMinimalMode => {
                crate::presenter_window::enter_minimal_presenter_mode(
                    &self.media,
                    &self.app,
                    &self.window,
                    true,
                );
            }
            ShareStartAction::MoveFullWindowToOtherMonitor => {
                // Only run the unmap + `fullscreen_on_monitor` + `unfullscreen` + `maximize`
                // workaround on GNOME/Mutter Wayland (where `xdg-shell` lacks cross-monitor window
                // placement). On tiling WMs (Sway/Hyprland/i3) or non-Mutter compositors (KWin,
                // XFCE, Cinnamon, MATE), avoid fullscreen flashing and fighting the WM: switch
                // cleanly to Minimal Presenter Mode instead.
                if !crate::desktop_env::is_gnome_wayland() || crate::desktop_env::is_tiling_wm() {
                    // Honor explicit `ShareStartMode::FullWindow`: never force Minimal Mode when
                    // the user opted out of it. Only `ShareStartMode::Auto` falls back to Minimal
                    // Presenter Mode on non-GNOME/tiling desktops where cross-monitor placement
                    // isn't possible without fighting the WM.
                    if mode == ShareStartMode::Auto {
                        crate::presenter_window::enter_minimal_presenter_mode(
                            &self.media,
                            &self.app,
                            &self.window,
                            true,
                        );
                    }
                    return;
                }
                if let Some(target_mon) = probe.non_shared_monitor {
                    // Wayland (`xdg-shell`) only accepts a target monitor via
                    // `fullscreen_on_monitor`. Briefly unmapping the toplevel (while holding the
                    // GApplication so GTK does not quit) resets Mutter's old monitor-1
                    // `saved_rect`, so the freshly mapped toplevel anchors natively on
                    // `target_mon`.
                    //
                    // Critical Mutter/GNOME Wayland ordering: NEVER call `maximize()` before
                    // `unfullscreen()` while entering fullscreen — Mutter drops the pending
                    // maximize on `unset_fullscreen` and restores the old unmaximized rect
                    // (~half of the 2nd monitor) while GTK still thinks `is_maximized() == true`.
                    // Instead: map fullscreen on `target_mon` -> `unfullscreen()` first -> wait
                    // for Mutter to settle on `target_mon` -> cleanly toggle `maximize()` so the
                    // window fills 100% of `target_mon`'s work area without staying fullscreen.
                    // Avoid `window.present()` so focus stays on the shared application.
                    let was_user_fs = self.window.is_fullscreen();
                    let target_geom = target_mon.geometry();
                    let placement_gen = {
                        let mut m = self.media.borrow_mut();
                        m.share_placement_gen = m.share_placement_gen.wrapping_add(1);
                        if !was_user_fs {
                            m.auto_fullscreened_for_share = true;
                        }
                        m.share_placement_gen
                    };
                    let hold = self.app.hold();
                    let win_w = self.window.downgrade();
                    let media_w = Rc::downgrade(&self.media);
                    self.window.set_visible(false);
                    glib::idle_add_local_once(move || {
                        let Some(win) = win_w.upgrade() else {
                            drop(hold);
                            return;
                        };
                        let still_valid = media_w
                            .upgrade()
                            .is_some_and(|m| m.borrow().share_placement_gen == placement_gen);
                        if !still_valid {
                            let hidden_for_minimal = media_w
                                .upgrade()
                                .is_some_and(|m| m.borrow().main_window_hidden_for_share);
                            if !hidden_for_minimal {
                                win.set_visible(true);
                            }
                            drop(hold);
                            return;
                        }
                        if !was_user_fs && win.is_maximized() {
                            win.unmaximize();
                        }
                        win.fullscreen_on_monitor(&target_mon);
                        win.set_visible(true);
                        drop(hold);
                        if !was_user_fs {
                            let win_unfs = win.downgrade();
                            let media_unfs = media_w.clone();
                            glib::timeout_add_local_once(
                                std::time::Duration::from_millis(200),
                                move || {
                                    let still_valid = media_unfs.upgrade().is_some_and(|m| {
                                        m.borrow().share_placement_gen == placement_gen
                                    });
                                    if !still_valid {
                                        return;
                                    }
                                    if let Some(w) = win_unfs.upgrade() {
                                        if let Some(m) = media_unfs.upgrade() {
                                            m.borrow_mut().auto_unfullscreen_placement_gen =
                                                Some(placement_gen);
                                        }
                                        w.unfullscreen();
                                        let win_max = w.downgrade();
                                        let media_max = media_unfs.clone();
                                        glib::timeout_add_local_once(
                                            std::time::Duration::from_millis(120),
                                            move || {
                                                let still_valid =
                                                    media_max.upgrade().is_some_and(|m| {
                                                        m.borrow().share_placement_gen
                                                            == placement_gen
                                                    });
                                                if !still_valid {
                                                    return;
                                                }
                                                let Some(w2) = win_max.upgrade() else {
                                                    return;
                                                };
                                                if w2.is_fullscreen() {
                                                    w2.unfullscreen();
                                                }
                                                if w2.is_maximized() {
                                                    w2.unmaximize();
                                                    let win_remax = w2.downgrade();
                                                    let media_remax = media_max.clone();
                                                    glib::timeout_add_local_once(
                                                        std::time::Duration::from_millis(60),
                                                        move || {
                                                            let still_valid = media_remax
                                                                .upgrade()
                                                                .is_some_and(|m| {
                                                                    m.borrow().share_placement_gen
                                                                        == placement_gen
                                                                });
                                                            if still_valid
                                                                && let Some(w3) =
                                                                    win_remax.upgrade()
                                                                && !w3.is_fullscreen()
                                                            {
                                                                w3.maximize();
                                                            }
                                                        },
                                                    );
                                                } else {
                                                    w2.maximize();
                                                }
                                                let win_verify = w2.downgrade();
                                                let media_verify = media_max.clone();
                                                let min_w = (target_geom.width() * 4) / 5;
                                                glib::timeout_add_local_once(
                                                    std::time::Duration::from_millis(220),
                                                    move || {
                                                        let still_valid = media_verify
                                                            .upgrade()
                                                            .is_some_and(|m| {
                                                                m.borrow().share_placement_gen
                                                                    == placement_gen
                                                            });
                                                        if !still_valid {
                                                            return;
                                                        }
                                                        let Some(w4) = win_verify.upgrade() else {
                                                            return;
                                                        };
                                                        if !w4.is_fullscreen()
                                                            && (!w4.is_maximized()
                                                                || (min_w > 0
                                                                    && w4.width() < min_w))
                                                        {
                                                            w4.unmaximize();
                                                            let win_fix = w4.downgrade();
                                                            let media_fix = media_verify.clone();
                                                            glib::idle_add_local_once(move || {
                                                                let still_valid = media_fix
                                                                    .upgrade()
                                                                    .is_some_and(|m| {
                                                                        m.borrow()
                                                                            .share_placement_gen
                                                                            == placement_gen
                                                                    });
                                                                if still_valid
                                                                    && let Some(w5) =
                                                                        win_fix.upgrade()
                                                                    && !w5.is_fullscreen()
                                                                {
                                                                    w5.maximize();
                                                                }
                                                            });
                                                        }
                                                        tracing::info!(
                                                            width = w4.width(),
                                                            height = w4.height(),
                                                            target_w = target_geom.width(),
                                                            target_h = target_geom.height(),
                                                            maximized = w4.is_maximized(),
                                                            fullscreen = w4.is_fullscreen(),
                                                            "Settled 2nd-monitor maximized placement after screen share start"
                                                        );
                                                    },
                                                );
                                            },
                                        );
                                    }
                                    if let Some(m) = media_unfs.upgrade() {
                                        m.borrow_mut().auto_fullscreened_for_share = false;
                                    }
                                },
                            );
                        }
                    });
                }
            }
            ShareStartAction::KeepFullWindow => {
                // Keep Conflux visible on the non-shared monitor without calling `present()`,
                // avoiding raising Conflux over the shared application.
            }
        }
    }

    /// Synchronizes whiteboard toolbar visibility, slide-dependent button states (keeping Upload
    /// accessible even before a slide is loaded), and strip-aware margins so TopStrip/StripLeft
    /// participant tiles are never obscured.
    pub(crate) fn sync_whiteboard_toolbar_visibility(&self) {
        let can_draw = self.can_whiteboard_draw.get();
        let has_slide = self.active_slide_for_draw.borrow().is_some();
        let (wb_hidden, popped, has_webrtc_ss, non_wb_rdp, mode, pip_strip) = {
            let m = self.media.borrow();
            let has_ss = m
                .remote_tiles
                .iter()
                .any(|t| crate::state::is_screen_share_tile(t.ssrc, &t.label));
            (
                m.hide_whiteboard,
                m.screen_popped_out,
                has_ss,
                m.rdp_active && !m.stage_is_whiteboard,
                m.layout_mode,
                m.last_rendered_pip_strip,
            )
        };
        let in_meeting = self.stack.visible_child_name().as_deref() == Some("meeting");
        let show_bar = in_meeting
            && can_draw
            && has_slide
            && !wb_hidden
            && !popped
            && !has_webrtc_ss
            && !non_wb_rdp;
        self.meeting.whiteboard_draw_bar.set_visible(show_bar);
        self.meeting.wb_draw_toggle_btn.set_sensitive(has_slide);
        self.meeting.wb_color_btn.set_sensitive(has_slide);
        self.meeting.wb_clear_btn.set_sensitive(has_slide);
        if !has_slide {
            self.meeting.wb_draw_toggle_btn.set_active(false);
        }
        crate::stage::position_whiteboard_draw_bar(
            &self.meeting.whiteboard_draw_bar,
            mode,
            pip_strip.0,
            pip_strip.1,
            pip_strip.2,
        );
    }

    /// Unified reset of active poll card, unread indicators (including `⋮` More button badge),
    /// and optionally the poll composer rows/question across Lobby, Breakout, and Exit transitions.
    pub(crate) fn reset_poll_ui(self: &Rc<Self>, clear_composer: bool) {
        *self.current_poll_id.borrow_mut() = None;
        {
            let mut m = self.media.borrow_mut();
            m.has_unread_poll = false;
            m.voted_poll_options = None;
        }
        self.meeting.more_btn.remove_css_class("dock-btn-unread");
        self.meeting.poll_publish_btn.set_sensitive(false);
        self.meeting.poll_cancel_btn.set_sensitive(false);
        self.meeting
            .poll_question_label
            .set_text(&tr("polls.no_active"));
        self.meeting
            .poll_status_label
            .set_text(&tr("polls.waiting_hint"));
        while let Some(child) = self.meeting.poll_options_box.first_child() {
            self.meeting.poll_options_box.remove(&child);
        }
        let on_polls = self.header.show_sidebar_check.is_active()
            && self.meeting.sidebar_stack.visible_child_name().as_deref() == Some("polls");
        set_dock_btn_state(
            &self.meeting.polls_dock_btn,
            "view-list-symbolic",
            &tr("dock.polls"),
            if on_polls {
                DockStyle::Active
            } else {
                DockStyle::Normal
            },
        );
        if clear_composer {
            self.meeting.poll_question_entry.set_text("");
            crate::app::polls_composer::reset_poll_composer_options(self);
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

    // Identify which monitor is being shared:
    // 1. Prefer exact origin match when `is_monitor` (immune to HiDPI physical-size center
    //    overshooting into a neighboring monitor regardless of `display.monitors()` order).
    // 2. Otherwise match portal origin+size center point, guarding `in_log` so a physical-pixel
    //    size (`sw > g.width() || sh > g.height()`) never spills into an adjacent monitor.
    // 3. Fall through to unique monitor dimension matching when position is omitted or unmatched.
    let match_by_pos = shared_pos.and_then(|(px, py)| {
        if is_monitor
            && let Some(exact) = monitors.iter().find(|m| {
                let g = m.geometry();
                px == g.x() && py == g.y()
            })
        {
            return Some(exact);
        }
        let (sw, sh) = shared_size.unwrap_or((1, 1));
        monitors.iter().find(|m| {
            let g = m.geometry();
            // Use GTK 4.12 fractional `monitor.scale()` (`f64`) so 125%/150%/175% HiDPI monitors
            // match accurately instead of rounding up to integer `2`.
            let sf = crate::desktop_env::monitor_fractional_scale(m);
            let origin_in_mon =
                px >= g.x() && px < g.x() + g.width() && py >= g.y() && py < g.y() + g.height();
            let size_fits_log = sw <= g.width() + 2 && sh <= g.height() + 2;
            let cx_log = px + sw / 2;
            let cy_log = py + sh / 2;
            let in_log = size_fits_log
                && (!is_monitor || origin_in_mon)
                && cx_log >= g.x()
                && cx_log < g.x() + g.width()
                && cy_log >= g.y()
                && cy_log < g.y() + g.height();
            let cx_phys = px + ((sw as f64) / sf / 2.0).round() as i32;
            let cy_phys = py + ((sh as f64) / sf / 2.0).round() as i32;
            let in_phys = sf > 1.01
                && (sw > g.width() + 2 || sh > g.height() + 2)
                && origin_in_mon
                && cx_phys >= g.x()
                && cx_phys < g.x() + g.width()
                && cy_phys >= g.y()
                && cy_phys < g.y() + g.height();
            in_log || in_phys
        })
    });
    let shared_mon = match_by_pos.or_else(|| {
        let (sw, sh) = shared_size?;
        let slack = if is_monitor { 2 } else { 140 };
        let matches: Vec<&gdk::Monitor> = monitors
            .iter()
            .filter(|m| {
                let g = m.geometry();
                let sf = crate::desktop_env::monitor_fractional_scale(m);
                let phys_w = ((g.width() as f64) * sf).round() as i32;
                let phys_h = ((g.height() as f64) * sf).round() as i32;
                let phys_slack = ((slack as f64) * sf).round() as i32;
                // Allow both horizontal (left/right dock) and vertical (top/bottom panel) slack
                let log_match = sw <= g.width() + 2
                    && sh <= g.height() + 2
                    && (g.width() - sw).abs() <= slack
                    && (g.height() - sh).abs() <= slack;
                let phys_match = sw <= phys_w + 2
                    && sh <= phys_h + 2
                    && (phys_w - sw).abs() <= phys_slack
                    && (phys_h - sh).abs() <= phys_slack;
                log_match || phys_match
            })
            .collect();
        if matches.len() == 1 {
            Some(matches[0])
        } else {
            None
        }
    });

    let non_shared_monitor = match shared_mon {
        Some(sm) => monitors.iter().find(|m| !same_monitor(m, sm)).cloned(),
        None => win_mon
            .as_ref()
            .and_then(|wm| monitors.iter().find(|m| !same_monitor(m, wm)).cloned()),
    };
    // Only move Conflux when we know it sits on the shared monitor (or during a full-monitor
    // share whose monitor couldn't be uniquely disambiguated). For single-window shares on
    // identical dual monitors where Wayland omits `position`, PipeWire already isolates the
    // window, so avoid blindly jumping fullscreen onto the other monitor (which might cover the
    // shared app itself).
    let window_on_shared_monitor = match (win_mon.as_ref(), shared_mon) {
        (Some(wm), Some(sm)) => same_monitor(wm, sm),
        (Some(_), None) => is_monitor && non_shared_monitor.is_some(),
        _ => false,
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
