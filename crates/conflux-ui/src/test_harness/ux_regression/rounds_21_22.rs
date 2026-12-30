#![allow(unused_variables, unused_imports)]
use super::*;

pub(super) async fn run_rounds_21_22(
    h: &TestHarnessHandles,
    failures: &mut Vec<String>,
    ran_cases: &mut usize,
) {
    let ui_tx_u = h.ui_tx.clone();
    let media_u = Rc::clone(&h.media);
    let stack_u = h.stack.clone();
    let leave_btn_u = h.leave_btn.clone();
    let participants_list_u = h.participants_list.clone();
    let wb_draw_bar_u = h.whiteboard_draw_bar.clone();
    let active_slide_u = Rc::clone(&h.active_slide_for_draw);
    let share_btn_u = h.share_btn.clone();
    let local_prev_u = h.local_preview_frame.clone();
    let chat_buf_u = h.chat_buffer.clone();
    let raised_state_u = Rc::clone(&h.raised_state);
    let controls_wrap_u = h.controls_wrap.clone();
    let session_gen_u = Arc::clone(&h.session_gen);
    let hide_self_chk_u = h.hide_self_check.clone();
    let presenter_dock_u = h.presenter_dock_btn.clone();
    let status_pill_u = h.status_pill.clone();
    let cam_btn_u = h.cam_btn.clone();
    let status_badge_u = h.status_badge.clone();
    let tick = || async {
        glib::timeout_future(std::time::Duration::from_millis(60)).await;
    };
    // R21.1: PresentationUpdated arriving while on Lobby must NOT populate active_slide or show wb_draw_bar
    if crate::test_harness::ux_should_run("R21.1") {
        *ran_cases += 1;
        let wb_caps = conflux_core::Capabilities {
            whiteboard_draw: true,
            ..Default::default()
        };
        let _ = ui_tx_u.send(UiMsg::CapabilitiesUpdated(wb_caps)).await;
        let _ = ui_tx_u
            .send(UiMsg::Conference(ConferenceEvent::StateChanged(
                ConferenceState::InLobby,
            )))
            .await;
        tick().await;
        let slide = conflux_core::PresentationSlide {
            presentation_id: "pres-r21".into(),
            page_id: "page-r21".into(),
            page_num: 1,
            total_pages: 1,
            presentation_name: "Deck R21".into(),
            image_url: None,
            image_bytes: None,
            width: 640.0,
            height: 480.0,
            annotations: Vec::new(),
        };
        let _ = ui_tx_u
            .send(UiMsg::Conference(ConferenceEvent::PresentationUpdated(
                slide,
            )))
            .await;
        tick().await;
        tick().await;
        let _ = ui_tx_u
            .send(UiMsg::Conference(ConferenceEvent::StateChanged(
                ConferenceState::Connected,
            )))
            .await;
        tick().await;
        if wb_draw_bar_u.is_visible() || active_slide_u.borrow().is_some() {
            failures.push(format!(
                    "R21.1: PresentationUpdated in Lobby leaked wb_draw_bar / active_slide over blank stage (wb_vis={}, slide_some={})",
                    wb_draw_bar_u.is_visible(),
                    active_slide_u.borrow().is_some()
                ));
        }
        leave_btn_u.emit_clicked();
        tick().await;
    }

    // R21.2: SessionScoped messages already queued in ui_tx from a previous session_gen must be
    // dropped after Leave (must NOT yank user back to "meeting" or append ghost participants).
    if crate::test_harness::ux_should_run("R21.2") {
        *ran_cases += 1;
        let stale_gen = session_gen_u.load(std::sync::atomic::Ordering::SeqCst);
        let _ = ui_tx_u
            .send(UiMsg::SessionScoped {
                session_gen: stale_gen,
                msg: Box::new(UiMsg::Conference(ConferenceEvent::StateChanged(
                    ConferenceState::Connected,
                ))),
            })
            .await;
        let _ = ui_tx_u
            .send(UiMsg::SessionScoped {
                session_gen: stale_gen,
                msg: Box::new(UiMsg::Conference(ConferenceEvent::ParticipantJoined(
                    conflux_core::ConferenceParticipant {
                        id: "ghost-r21".into(),
                        display_name: "Ghost R21".into(),
                        role: conflux_core::ConferenceRole::Attendee,
                        audio_muted: false,
                        video_active: false,
                        screen_sharing: false,
                        hand_raised: false,
                        in_lobby: false,
                        reaction_emoji: None,
                    },
                ))),
            })
            .await;
        // User clicks Leave BEFORE those queued events are drained (bumping session_gen)
        leave_btn_u.emit_clicked();
        tick().await;
        tick().await;
        let cur_page = stack_u.visible_child_name().map(|s| s.to_string());
        let inhibit_leaked = media_u.borrow().inhibit_active;
        let ghost_present = participants_list_u.first_child().is_some();
        if cur_page.as_deref() != Some("join") || inhibit_leaked || ghost_present {
            failures.push(format!(
                    "R21.2: stale queued SessionScoped events after Leave corrupted Join screen (page={cur_page:?}, inhibit={inhibit_leaked}, ghost={ghost_present})"
                ));
        }
        leave_btn_u.emit_clicked();
        tick().await;
    }

    // R21.4: Spending >= 4s on Join screen (with controls_wrap already visible=true) and then
    // entering Meeting must reset the dock inactivity timer so controls_wrap stays visible past 1.2s.
    if crate::test_harness::ux_should_run("R21.4") {
        *ran_cases += 1;
        stack_u.set_visible_child_name("join");
        controls_wrap_u.set_visible(true);
        glib::timeout_future(std::time::Duration::from_millis(4150)).await;
        let _ = ui_tx_u
            .send(UiMsg::Conference(ConferenceEvent::StateChanged(
                ConferenceState::Connected,
            )))
            .await;
        tick().await;
        glib::timeout_future(std::time::Duration::from_millis(1250)).await;
        if !controls_wrap_u.is_visible() {
            failures.push(
                    "R21.4: controls_wrap vanished within <=1.2s of entering Meeting after >=4s on Join screen"
                        .to_string(),
                );
        }
        controls_wrap_u.set_visible(true);
        leave_btn_u.emit_clicked();
        tick().await;
    }

    // R22.1: cleanup_session_on_exit (server-initiated Failed/Denied/Left) must bump session_gen
    // so trailing SessionScoped Connected/ParticipantJoined events queued behind it are dropped.
    if crate::test_harness::ux_should_run("R22.1") {
        *ran_cases += 1;
        let _ = ui_tx_u
            .send(UiMsg::Conference(ConferenceEvent::StateChanged(
                ConferenceState::Connected,
            )))
            .await;
        tick().await;
        let cur_gen = session_gen_u.load(std::sync::atomic::Ordering::SeqCst);
        let _ = ui_tx_u
            .send(UiMsg::SessionScoped {
                session_gen: cur_gen,
                msg: Box::new(UiMsg::Conference(ConferenceEvent::StateChanged(
                    ConferenceState::Failed("Kicked by host".into()),
                ))),
            })
            .await;
        let _ = ui_tx_u
            .send(UiMsg::SessionScoped {
                session_gen: cur_gen,
                msg: Box::new(UiMsg::Conference(ConferenceEvent::StateChanged(
                    ConferenceState::Connected,
                ))),
            })
            .await;
        let _ = ui_tx_u
            .send(UiMsg::SessionScoped {
                session_gen: cur_gen,
                msg: Box::new(UiMsg::Conference(ConferenceEvent::ParticipantJoined(
                    conflux_core::ConferenceParticipant {
                        id: "ghost-r22".into(),
                        display_name: "Ghost R22".into(),
                        role: conflux_core::ConferenceRole::Attendee,
                        audio_muted: false,
                        video_active: false,
                        screen_sharing: false,
                        hand_raised: false,
                        in_lobby: false,
                        reaction_emoji: None,
                    },
                ))),
            })
            .await;
        tick().await;
        tick().await;
        let cur_page = stack_u.visible_child_name().map(|s| s.to_string());
        let (inhibit_leaked, roster_nonempty) = {
            let m = media_u.borrow();
            (m.inhibit_active, !m.roster_participants.is_empty())
        };
        if cur_page.as_deref() != Some("join") || inhibit_leaked || roster_nonempty {
            failures.push(format!(
                    "R22.1: server-initiated Failed did not bump session_gen, allowing trailing queued events to yank back to meeting (page={cur_page:?}, inhibit={inhibit_leaked}, roster={roster_nonempty})"
                ));
        }
        leave_btn_u.emit_clicked();
        tick().await;
    }

    // R22.2: Unscoped async callbacks (ChatSendFailed, RaiseHandFailed, RdpScreenStopped)
    // arriving after Leave (on Join screen) must NOT leak chat text, flip Raise Hand, or clobber status tooltip.
    if crate::test_harness::ux_should_run("R22.2") {
        *ran_cases += 1;
        stack_u.set_visible_child_name("join");
        tick().await;
        let _ = ui_tx_u
            .send(UiMsg::ChatSendFailed {
                text: "meeting-1 secret".into(),
                error: "closed".into(),
            })
            .await;
        let _ = ui_tx_u
            .send(UiMsg::RaiseHandFailed {
                reverted_to: true,
                error: "closed".into(),
            })
            .await;
        let _ = ui_tx_u
            .send(UiMsg::NativeMedia(
                conflux_media::NativeMediaEvent::ScreenShareStopped {
                    stopped_local: true,
                },
            ))
            .await;
        tick().await;
        let leaked_chat = chat_buf_u
            .text(&chat_buf_u.start_iter(), &chat_buf_u.end_iter(), false)
            .to_string();
        let leaked_raise = *raised_state_u.borrow();
        let leaked_tip = status_pill_u
            .tooltip_text()
            .map(|s| s.to_string())
            .unwrap_or_default();
        if !leaked_chat.is_empty() || leaked_raise || leaked_tip == "Connected to meeting" {
            failures.push(format!(
                    "R22.2: post-Leave ChatSendFailed/RaiseHandFailed/RdpScreenStopped leaked onto Join (chat={leaked_chat:?}, raised={leaked_raise}, tip={leaked_tip:?})"
                ));
        }
        chat_buf_u.set_text("");
        *raised_state_u.borrow_mut() = false;
        leave_btn_u.emit_clicked();
        tick().await;
    }

    // R22.3: Revoking caps.screenshare mid-share must stop active local screen share & hide presenter_dock_btn
    if crate::test_harness::ux_should_run("R22.3") {
        *ran_cases += 1;
        let ss_caps = conflux_core::Capabilities {
            screenshare: true,
            ..Default::default()
        };
        let _ = ui_tx_u
            .send(UiMsg::Conference(ConferenceEvent::StateChanged(
                ConferenceState::Connected,
            )))
            .await;
        let _ = ui_tx_u
            .send(UiMsg::Conference(ConferenceEvent::CapabilitiesChanged(
                ss_caps,
            )))
            .await;
        tick().await;
        share_btn_u.emit_clicked();
        tick().await;
        tick().await;
        let was_sharing = media_u.borrow().fake_screen_sharing;
        let no_ss_caps = conflux_core::Capabilities {
            screenshare: false,
            ..Default::default()
        };
        let _ = ui_tx_u
            .send(UiMsg::Conference(ConferenceEvent::CapabilitiesChanged(
                no_ss_caps,
            )))
            .await;
        tick().await;
        tick().await;
        let still_sharing = media_u.borrow().fake_screen_sharing;
        let pres_vis = presenter_dock_u.is_visible();
        if !was_sharing || still_sharing || pres_vis || share_btn_u.is_visible() {
            failures.push(format!(
                    "R22.3: revoking caps.screenshare hid share_btn while leaving local share/presenter running (was={was_sharing}, still={still_sharing}, pres_vis={pres_vis}, share_vis={})",
                    share_btn_u.is_visible()
                ));
        }
        leave_btn_u.emit_clicked();
        tick().await;
    }

    // R22.4: Permanent LiveKit media disconnect after Reconnecting must clear orange "Reconnecting…" pill
    if crate::test_harness::ux_should_run("R22.4") {
        *ran_cases += 1;
        let _ = ui_tx_u
            .send(UiMsg::Conference(ConferenceEvent::StateChanged(
                ConferenceState::Connected,
            )))
            .await;
        tick().await;
        let _ = ui_tx_u
            .send(UiMsg::Conference(ConferenceEvent::Error(
                "Reconnecting LiveKit (attempt 1)…".into(),
            )))
            .await;
        tick().await;
        let _ = ui_tx_u
            .send(UiMsg::Conference(ConferenceEvent::Error(
                "LiveKit media disconnected: server leave".into(),
            )))
            .await;
        tick().await;
        let reconn_stuck = media_u.borrow().is_reconnecting;
        let badge_after_disc = status_badge_u.text().to_string();
        if reconn_stuck || badge_after_disc == "Reconnecting…" {
            failures.push(format!(
                    "R22.4: terminal LiveKit media disconnect left header stuck on Reconnecting… (is_reconnecting={reconn_stuck}, badge={badge_after_disc:?})"
                ));
        }
        leave_btn_u.emit_clicked();
        tick().await;
    }

    // R22.5: Toggling "Hide Self-View" ON then OFF must restore local camera PiP even when using MediaState.video fallback
    if crate::test_harness::ux_should_run("R22.5") {
        *ran_cases += 1;
        let _ = ui_tx_u
            .send(UiMsg::Conference(ConferenceEvent::StateChanged(
                ConferenceState::Connected,
            )))
            .await;
        tick().await;
        cam_btn_u.emit_clicked();
        tick().await;
        let had_video_fallback = media_u.borrow().video.is_some();
        hide_self_chk_u.set_active(true);
        tick().await;
        hide_self_chk_u.set_active(false);
        tick().await;
        if !had_video_fallback || !local_prev_u.is_visible() {
            failures.push(format!(
                    "R22.5: toggling Hide Self-View OFF failed to restore local PiP for MediaState.video (video_some={had_video_fallback}, pip_vis={})",
                    local_prev_u.is_visible()
                ));
        }
        leave_btn_u.emit_clicked();
        tick().await;
    }

    // R22.6: Rejected/failed screen-share takeover (`ConferenceEvent::ScreenShareFailed`) must
    // tear down local capture, hide Presenter Companion, reset Share button, and show an error toast
    if crate::test_harness::ux_should_run("R22.6") {
        *ran_cases += 1;
        let ss_caps = conflux_core::Capabilities {
            screenshare: true,
            ..Default::default()
        };
        let _ = ui_tx_u
            .send(UiMsg::Conference(ConferenceEvent::StateChanged(
                ConferenceState::Connected,
            )))
            .await;
        let _ = ui_tx_u
            .send(UiMsg::Conference(ConferenceEvent::CapabilitiesChanged(
                ss_caps,
            )))
            .await;
        tick().await;
        share_btn_u.emit_clicked();
        tick().await;
        tick().await;
        let was_sharing = media_u.borrow().fake_screen_sharing;
        let was_danger = share_btn_u.has_css_class("dock-btn-danger");
        let _ = ui_tx_u
            .send(UiMsg::Conference(ConferenceEvent::ScreenShareFailed {
                reason: "Another participant is already sharing".into(),
            }))
            .await;
        tick().await;
        tick().await;
        let still_sharing = media_u.borrow().fake_screen_sharing;
        let still_screen_audio = media_u.borrow().screen_audio_active;
        let pres_vis = presenter_dock_u.is_visible();
        let share_active = share_btn_u.has_css_class("dock-btn-danger")
            || share_btn_u.has_css_class("dock-btn-active");
        let toast_vis = h.reaction_toast_label.is_visible();
        let toast_txt = h.reaction_toast_label.text().to_string();
        if !was_sharing
            || !was_danger
            || still_sharing
            || still_screen_audio
            || pres_vis
            || share_active
            || !toast_vis
            || !toast_txt.contains("Another participant is already sharing")
        {
            failures.push(format!(
                "R22.6: ScreenShareFailed left UI stuck or missing error toast (was={was_sharing}, was_danger={was_danger}, still={still_sharing}, audio={still_screen_audio}, pres_vis={pres_vis}, share_active={share_active}, toast_vis={toast_vis}, toast={toast_txt:?})"
            ));
        }
        leave_btn_u.emit_clicked();
        tick().await;
    }

    // R22.7: Remote presenter takeover (`ConferenceEvent::ScreenShareStarted` arriving ahead of
    // or without `ScreenShareStopped`) must tear down local WebRTC screen share, send
    // `SetScreenShareActive { active: false }`, hide Presenter Companion, and reset Share button.
    if crate::test_harness::ux_should_run("R22.7") {
        *ran_cases += 1;
        let ss_caps = conflux_core::Capabilities {
            screenshare: true,
            ..Default::default()
        };
        let _ = ui_tx_u
            .send(UiMsg::Conference(ConferenceEvent::StateChanged(
                ConferenceState::Connected,
            )))
            .await;
        let _ = ui_tx_u
            .send(UiMsg::Conference(ConferenceEvent::CapabilitiesChanged(
                ss_caps,
            )))
            .await;
        tick().await;
        let (cmd_tx, mut cmd_rx) = tokio::sync::mpsc::channel(8);
        media_u.borrow_mut().webrtc_cmd_tx = Some(cmd_tx);
        share_btn_u.emit_clicked();
        tick().await;
        tick().await;
        while cmd_rx.try_recv().is_ok() {}
        let _ = ui_tx_u
            .send(UiMsg::Conference(ConferenceEvent::ScreenShareStarted {
                presenter_id: "remote-cms-1".into(),
                presenter_name: "CMS Remote Presenter".into(),
            }))
            .await;
        tick().await;
        tick().await;
        let mut saw_stop_cmd = false;
        while let Ok(cmd) = cmd_rx.try_recv() {
            if matches!(
                cmd,
                conflux_core::WebRtcMediaCommand::SetScreenShareActive { active: false, .. }
            ) {
                saw_stop_cmd = true;
            }
        }
        let still_sharing = media_u.borrow().fake_screen_sharing;
        let pres_vis = presenter_dock_u.is_visible();
        let share_active = share_btn_u.has_css_class("dock-btn-danger")
            || share_btn_u.has_css_class("dock-btn-active");
        if still_sharing || pres_vis || share_active || !saw_stop_cmd {
            failures.push(format!(
                "R22.7: remote ScreenShareStarted takeover failed to tear down local WebRTC share (still_sharing={still_sharing}, pres_vis={pres_vis}, share_active={share_active}, saw_stop_cmd={saw_stop_cmd})"
            ));
        }
        leave_btn_u.emit_clicked();
        tick().await;
    }

    // R23.1: Concurrent multi-sharer SFU UX (LiveKit / Jitsi / MatrixRTC):
    // 1) In Speaker mode with webcam + 2 concurrent remote screen shares, unpinned spotlight &
    //    Adaptive Stream viewport must prioritize screen share over webcam even when webcam is speaking.
    // 2) Diagnostics HUD must report both active local share + concurrent remote screen share count
    //    (and all remote shares when local share is off).
    // 3) Removing one screen share via GalleryStreamRemoved must keep the 2nd screen share active
    //    and promote it cleanly to spotlight.
    if crate::test_harness::ux_should_run("R23.1") {
        *ran_cases += 1;
        let _ = ui_tx_u
            .send(UiMsg::Conference(ConferenceEvent::StateChanged(
                ConferenceState::Connected,
            )))
            .await;
        tick().await;
        let (cmd_tx, mut cmd_rx) = tokio::sync::mpsc::channel(32);
        {
            let mut m = media_u.borrow_mut();
            m.webrtc_cmd_tx = Some(cmd_tx);
            m.layout_mode = LayoutMode::Speaker;
            m.active_speaker_name = Some("Alice".into());
            m.pinned_ssrcs.clear();
            m.last_viewport_reports.clear();
            let tex = gtk4::gdk::MemoryTexture::new(
                16,
                16,
                gtk4::gdk::MemoryFormat::R8g8b8a8,
                &glib::Bytes::from_owned(vec![0u8; 16 * 16 * 4]),
                16 * 4,
            );
            let p: gtk4::gdk::Paintable = tex.upcast();
            m.remote_tiles = vec![
                crate::state::RemoteTileData {
                    ssrc: 9000,
                    mid: Some("mid_cam_alice".into()),
                    label: "Alice".into(),
                    paintable: p.clone(),
                },
                crate::state::RemoteTileData {
                    ssrc: 0x5353_0001,
                    mid: Some("mid_ss_bob".into()),
                    label: "Bob (Screen Share)".into(),
                    paintable: p.clone(),
                },
                crate::state::RemoteTileData {
                    ssrc: 9001,
                    mid: Some("mid_ss_carol".into()),
                    label: "Carol (Screen Share)".into(),
                    paintable: p,
                },
            ];
            m.fake_screen_sharing = true;
        }
        // Switch to Speaker mode via real UI button and trigger rebuild_stage + sync_remote_video_viewports
        h.speaker_mode_btn.set_active(true);
        rebuild_stage(
            &h.stage_container,
            &h.video_picture,
            &h.local_preview_frame,
            &media_u,
            &h.layout_btn,
        );
        tick().await;
        let _ = ui_tx_u
            .send(UiMsg::WebRtcSpeakers(vec!["Alice".into()]))
            .await;
        tick().await;
        let mut vp_map = std::collections::HashMap::new();
        while let Ok(cmd) = cmd_rx.try_recv() {
            if let conflux_core::WebRtcMediaCommand::SetRemoteVideoViewport {
                mid, priority, ..
            } = cmd
            {
                vp_map.insert(mid, priority);
            }
        }
        // Check HUD while BOTH local share and 2 remote screen shares are active
        h.stats_popover.popup();
        glib::timeout_future(std::time::Duration::from_millis(1200)).await;
        let hud_both = h.stats_screen_lbl.text().to_string();
        // Now stop local share and verify HUD reports both remote screen shares
        media_u.borrow_mut().fake_screen_sharing = false;
        glib::timeout_future(std::time::Duration::from_millis(1200)).await;
        let hud_two_remote = h.stats_screen_lbl.text().to_string();
        h.stats_popover.popdown();

        // Remove Bob's screen share -> Carol's screen share must remain and receive priority=1
        let _ = ui_tx_u.send(UiMsg::GalleryStreamRemoved(0x5353_0001)).await;
        tick().await;
        let mut vp_after_remove = std::collections::HashMap::new();
        while let Ok(cmd) = cmd_rx.try_recv() {
            if let conflux_core::WebRtcMediaCommand::SetRemoteVideoViewport {
                mid, priority, ..
            } = cmd
            {
                vp_after_remove.insert(mid, priority);
            }
        }
        let carol_remains = media_u.borrow().remote_tiles.iter().any(|t| t.ssrc == 9001);
        if vp_map.get("mid_ss_bob") != Some(&1)
            || vp_map.get("mid_cam_alice") != Some(&2)
            || !hud_both.contains("Sharing your screen")
            || !hud_both.contains("2 remote")
            || !hud_two_remote.contains("2 screen shares")
            || !carol_remains
            || vp_after_remove.get("mid_ss_carol") != Some(&1)
        {
            failures.push(format!(
                "R23.1: multi-sharer UX regression (vp={vp_map:?}, hud_both={hud_both:?}, hud_two_remote={hud_two_remote:?}, carol_remains={carol_remains}, vp_after={vp_after_remove:?})"
            ));
        }
        leave_btn_u.emit_clicked();
        tick().await;
    }

    // R23.2 (CR-8a): Stopping local screen share (`ScreenShareStopped { presenter_id: "" }`)
    // MUST NOT wipe concurrent remote screen-share tiles (e.g., Bob sharing while we stop ours).
    if crate::test_harness::ux_should_run("R23.2") {
        *ran_cases += 1;
        {
            let mut m = media_u.borrow_mut();
            m.fake_screen_sharing = true;
            let px = gtk4::glib::Bytes::from_owned(vec![0xFFu8; 4 * 4 * 4]);
            let p: gtk4::gdk::Paintable =
                gtk4::gdk::MemoryTexture::new(4, 4, gtk4::gdk::MemoryFormat::R8g8b8a8, &px, 16)
                    .upcast();
            m.remote_tiles = vec![crate::state::RemoteTileData {
                ssrc: 0x5353_0001,
                mid: Some("mid_ss_bob".into()),
                label: "Bob (Screen Share)".into(),
                paintable: p,
            }];
        }

        let cur_gen = h.session_gen.load(std::sync::atomic::Ordering::SeqCst);
        let _ = ui_tx_u
            .send(UiMsg::SessionScoped {
                session_gen: cur_gen,
                msg: Box::new(UiMsg::Conference(
                    conflux_core::ConferenceEvent::ScreenShareStopped {
                        presenter_id: String::new(),
                    },
                )),
            })
            .await;
        tick().await;

        let (still_local, bob_present) = {
            let m = media_u.borrow();
            (
                m.fake_screen_sharing,
                m.remote_tiles.iter().any(|t| t.ssrc == 0x5353_0001),
            )
        };
        if still_local || !bob_present {
            failures.push(format!(
                "R23.2 (CR-8a): empty presenter_id local ScreenShareStopped wiped concurrent remote screen share (still_local={still_local}, bob_present={bob_present})"
            ));
        }
        leave_btn_u.emit_clicked();
        tick().await;
    }
}
