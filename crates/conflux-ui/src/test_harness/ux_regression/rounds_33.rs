use super::*;
use crate::test_harness::ux_should_run as should_run;

/// Round 33: Post-portability UX regression tests covering:
/// - R33.1: `UiMsg::DevicesInitialized` silent startup fallback (no false "unplugged" toast)
/// - R33.2: Narrow-viewport (`760px`) Breakouts & Polls drawer widgets fit without clipping
/// - R33.3: Multi-response poll voting allows toggling multiple options simultaneously
/// - R33.4: Moderator waiting-room lobby guest sets `dock-btn-unread` badge and clears on admit
/// - R33.5: Standard `Ctrl+Q` (`app.quit`) action registered + `JoinError` URL secret redaction
/// - R33.6: Revoking `caps.video` while `Enlarge Self-View` is active clears docked self tile
pub(super) async fn run_rounds_33(
    h: &TestHarnessHandles,
    failures: &mut Vec<String>,
    ran_cases: &mut usize,
) {
    let tick = || glib::timeout_future(std::time::Duration::from_millis(75));
    let ui_tx = h.ui_tx.clone();

    // R33.1: Startup DevicesInitialized with a missing saved device must NOT flash an unplug toast.
    if should_run("R33.1") {
        *ran_cases += 1;
        h.reaction_toast_label.set_visible(false);
        h.reaction_toast_label.set_text("");
        {
            let mut m = h.media.borrow_mut();
            m.selected_mic = Some("usb-nonexistent-mic-on-other-pc".into());
            m.selected_speaker = Some("usb-nonexistent-spk-on-other-pc".into());
            m.selected_camera = Some("/dev/video99".into());
        }
        let _ = ui_tx
            .send(UiMsg::DevicesInitialized(conflux_media::DeviceSnapshot {
                mics: Vec::new(),
                speakers: Vec::new(),
                cameras: Vec::new(),
            }))
            .await;
        tick().await;
        if h.reaction_toast_label.is_visible() {
            failures.push(format!(
                "R33.1: DevicesInitialized emitted unexpected startup toast: '{}'",
                h.reaction_toast_label.text()
            ));
        }
        if h.media.borrow().selected_mic.is_some()
            || h.media.borrow().selected_speaker.is_some()
            || h.media.borrow().selected_camera.is_some()
        {
            failures.push(
                "R33.1: DevicesInitialized failed to fall back missing saved devices to System Default"
                    .into(),
            );
        }
    }

    // R33.2: Narrow-viewport (760px) Breakouts & Polls controls stay within sidebar bounds.
    if should_run("R33.2") {
        *ran_cases += 1;
        h.window.set_default_size(760, 600);
        h.window.present();
        h.stack.set_visible_child_name("meeting");
        let _ = ui_tx
            .send(UiMsg::Conference(ConferenceEvent::StateChanged(
                ConferenceState::Connected,
            )))
            .await;
        let _ = ui_tx
            .send(UiMsg::CapabilitiesUpdated(conflux_core::Capabilities {
                breakout_rooms: true,
                breakout_control: true,
                breakout_duration: true,
                breakout_free_join: true,
                breakout_broadcast: true,
                polls: true,
                poll_control: true,
                poll_publish: true,
                poll_cancel: true,
                ..Default::default()
            }))
            .await;
        h.breakouts_dock_btn.emit_clicked();
        tick().await;
        tick().await;
        let sb_w = h.sidebar.width().max(220);
        let dur_min = h
            .breakout_duration_spin
            .measure(gtk4::Orientation::Horizontal, -1)
            .0;
        if dur_min > sb_w {
            failures.push(format!(
                "R33.2: breakout_duration_spin minimum width ({dur_min}px) exceeds narrow sidebar ({sb_w}px)"
            ));
        }
        h.polls_dock_btn.emit_clicked();
        tick().await;
        let pub_min = h
            .poll_publish_btn
            .measure(gtk4::Orientation::Horizontal, -1)
            .0;
        let end_min = h
            .poll_cancel_btn
            .measure(gtk4::Orientation::Horizontal, -1)
            .0;
        if pub_min + end_min > sb_w {
            failures.push(format!(
                "R33.2: poll Publish ({pub_min}px) + End ({end_min}px) minimum widths exceed narrow sidebar ({sb_w}px)"
            ));
        }
        h.window.set_default_size(1180, 740);
        tick().await;
    }

    // R33.3: Multi-response poll (`multiple_response == true`) keeps multiple options selected.
    if should_run("R33.3") {
        *ran_cases += 1;
        h.stack.set_visible_child_name("meeting");
        let _ = ui_tx
            .send(UiMsg::CapabilitiesUpdated(conflux_core::Capabilities {
                polls: true,
                poll_control: true,
                ..Default::default()
            }))
            .await;
        let _ = ui_tx
            .send(UiMsg::Conference(ConferenceEvent::PollUpdated(Some(
                conflux_core::ConferencePoll {
                    id: "r33-multi-poll".into(),
                    question: "Select all that apply".into(),
                    multiple_response: true,
                    published: false,
                    ended: false,
                    options: vec![
                        conflux_core::PollOption {
                            id: 0,
                            key: "Option A".into(),
                            vote_count: 0,
                        },
                        conflux_core::PollOption {
                            id: 1,
                            key: "Option B".into(),
                            vote_count: 0,
                        },
                    ],
                },
            ))))
            .await;
        tick().await;
        let mut btns = Vec::new();
        let mut c = h.poll_options_box.first_child();
        while let Some(w) = c {
            if let Ok(b) = w.clone().downcast::<gtk4::Button>() {
                btns.push(b);
            }
            c = w.next_sibling();
        }
        if btns.len() != 2 {
            failures.push(format!(
                "R33.3: expected 2 multi-response poll buttons, found {}",
                btns.len()
            ));
        } else {
            btns[0].emit_clicked();
            btns[1].emit_clicked();
            tick().await;
            let sel = h.media.borrow().voted_poll_options.clone();
            let ok = sel.as_ref().is_some_and(|(pid, ids)| {
                pid == "r33-multi-poll" && ids.contains(&0) && ids.contains(&1)
            });
            if !ok {
                failures.push(format!(
                    "R33.3: multi-response poll failed to preserve both selected options (got {sel:?})"
                ));
            }
        }
    }

    // R33.4: Waiting-room lobby guest sets moderator badge on `people_dock_btn` and clears on admit.
    if should_run("R33.4") {
        *ran_cases += 1;
        h.stack.set_visible_child_name("meeting");
        let _ = ui_tx
            .send(UiMsg::CapabilitiesUpdated(conflux_core::Capabilities {
                moderator_controls: true,
                ..Default::default()
            }))
            .await;
        let _ = ui_tx
            .send(UiMsg::Conference(ConferenceEvent::ParticipantJoined(
                conflux_core::ConferenceParticipant {
                    id: "r33-lobby-guest".into(),
                    display_name: "Waiting Guest".into(),
                    role: conflux_core::ConferenceRole::Attendee,
                    audio_muted: true,
                    video_active: false,
                    screen_sharing: false,
                    hand_raised: false,
                    in_lobby: true,
                    reaction_emoji: None,
                },
            )))
            .await;
        tick().await;
        if !h.people_dock_btn.has_css_class("dock-btn-unread") {
            failures.push(
                "R33.4: waiting-room lobby guest did not mark people_dock_btn with dock-btn-unread"
                    .into(),
            );
        }
        let _ = ui_tx
            .send(UiMsg::Conference(ConferenceEvent::ParticipantUpdated(
                conflux_core::ConferenceParticipant {
                    id: "r33-lobby-guest".into(),
                    display_name: "Waiting Guest".into(),
                    role: conflux_core::ConferenceRole::Attendee,
                    audio_muted: true,
                    video_active: false,
                    screen_sharing: false,
                    hand_raised: false,
                    in_lobby: false,
                    reaction_emoji: None,
                },
            )))
            .await;
        tick().await;
        if h.people_dock_btn.has_css_class("dock-btn-unread") {
            failures.push(
                "R33.4: admitting lobby guest failed to clear dock-btn-unread on people_dock_btn"
                    .into(),
            );
        }
        let _ = ui_tx
            .send(UiMsg::Conference(ConferenceEvent::ParticipantLeft {
                id: "r33-lobby-guest".into(),
            }))
            .await;
        tick().await;
    }

    // R33.5: Standard `app.quit` action (`<Primary>q`) is registered & JoinError redacts URL secrets.
    if should_run("R33.5") {
        *ran_cases += 1;
        if h.app.lookup_action("quit").is_none() {
            failures.push("R33.5: GTK application is missing standard app.quit action".into());
        }
        let accels = h.app.accels_for_action("app.quit");
        if !accels
            .iter()
            .any(|a| a.as_str() == "<Primary>q" || a.as_str() == "<Control>q")
        {
            failures.push(format!(
                "R33.5: expected <Primary>q/<Control>q accelerator on app.quit (got {accels:?})"
            ));
        }
        h.stack.set_visible_child_name("join");
        let _ = ui_tx
            .send(UiMsg::JoinError(
                "HTTP error for https://meet.example.test/room?jwt=TOPSECRET99&passcode=1234"
                    .into(),
            ))
            .await;
        tick().await;
        let shown = h.join_status.text();
        if shown.contains("TOPSECRET99") || shown.contains("1234") {
            failures.push(format!(
                "R33.5: JoinError banner leaked unredacted URL secret: {shown}"
            ));
        }
    }

    // R33.6: Revoking `caps.video` while `Enlarge Self-View` is active removes docked self tile.
    if should_run("R33.6") {
        *ran_cases += 1;
        h.stack.set_visible_child_name("meeting");
        let _ = ui_tx
            .send(UiMsg::CapabilitiesUpdated(conflux_core::Capabilities {
                video: true,
                ..Default::default()
            }))
            .await;
        // Provide a dummy local preview paintable & enable Enlarge Self-View so a docked tile builds.
        let pb = gdk::MemoryTexture::new(
            4,
            4,
            gdk::MemoryFormat::R8g8b8a8,
            &glib::Bytes::from_owned(vec![128u8; 64]),
            16,
        );
        h.local_preview_picture.set_paintable(Some(&pb));
        h.enlarge_self_check.set_active(true);
        {
            let mut m = h.media.borrow_mut();
            m.settings.enlarge_self_view = true;
            m.layout_mode = LayoutMode::Gallery;
        }
        rebuild_stage(
            &h.stage_container,
            &h.video_picture,
            &h.local_preview_frame,
            &h.media,
            &h.layout_btn,
        );
        tick().await;
        let had_docked = h.media.borrow().docked_self_tile.is_some();
        let _ = ui_tx
            .send(UiMsg::CapabilitiesUpdated(conflux_core::Capabilities {
                video: false,
                ..Default::default()
            }))
            .await;
        tick().await;
        if had_docked && h.media.borrow().docked_self_tile.is_some() {
            failures
                .push("R33.6: revoking caps.video left a stale docked_self_tile on stage".into());
        }
        h.enlarge_self_check.set_active(false);
        h.media.borrow_mut().settings.enlarge_self_view = false;
        let _ = ui_tx
            .send(UiMsg::CapabilitiesUpdated(
                conflux_core::Capabilities::default(),
            ))
            .await;
        tick().await;
    }
}
