#![allow(unused_variables, unused_imports)]
use super::*;

fn dummy_paintable() -> gdk::Paintable {
    let px = glib::Bytes::from_owned(vec![0xFFu8; 4 * 4 * 4]);
    gdk::MemoryTexture::new(4, 4, gdk::MemoryFormat::R8g8b8a8, &px, 16).upcast()
}

pub(super) async fn run_rounds_24_28(
    h: &TestHarnessHandles,
    failures: &mut Vec<String>,
    ran_cases: &mut usize,
) {
    let ui_tx_u = h.ui_tx.clone();
    let media_u = Rc::clone(&h.media);
    let leave_btn_u = h.leave_btn.clone();
    let session_gen_u = Arc::clone(&h.session_gen);
    let tick = || async {
        glib::timeout_future(std::time::Duration::from_millis(60)).await;
    };

    // =========================================================================
    // ROUND 1 (R24.x): Pre-Join, Passphrase/E2EE Isolation, Rooms & Probe Races
    // =========================================================================

    // R24.1: Switching from Passcode mode OR roomA#e2ee=secretA to roomB#e2ee must NEVER leak
    // the previous room's passcode or E2EE secret into Room B's E2EE field or global cryptor.
    if crate::test_harness::ux_should_run("R24.1") {
        *ran_cases += 1;
        h.url_entry.set_text("https://cms.example.com/meeting/123");
        tick().await;
        let _ = ui_tx_u
            .send(UiMsg::JoinError(
                "CMS join failed (401 Unauthorized)".into(),
            ))
            .await;
        tick().await;
        h.e2ee_entry.set_text("985055");
        tick().await;
        h.url_entry.set_text("https://meet.jit.si/room-b#e2ee");
        tick().await;
        let leaked_passcode = h.e2ee_entry.text().to_string();

        h.url_entry
            .set_text("https://meet.jit.si/room-a#e2ee=secretA");
        tick().await;
        h.url_entry.set_text("https://meet.jit.si/room-b#e2ee");
        tick().await;
        let leaked_e2ee = h.e2ee_entry.text().to_string();
        let leaked_global = conflux_media::global_e2ee_passphrase();
        let expected_detected = format!("🔒 {}", tr("prejoin.e2ee_detected_hint"));
        if !leaked_passcode.is_empty()
            || !leaked_e2ee.is_empty()
            || leaked_global.is_some()
            || h.e2ee_active_hint.text().as_str() != expected_detected
        {
            failures.push(format!(
                "R24.1: cross-room secret leaked into E2EE field (passcode={leaked_passcode:?}, e2ee={leaked_e2ee:?}, global={leaked_global:?}, hint={:?})",
                h.e2ee_active_hint.text()
            ));
        }
        h.url_entry.set_text("");
        tick().await;
    }

    // R24.2: Schemeless localhost:PORT URL must recall saved per-host display name on type AND
    // preserve a user-edited display name override when clicking Join (no snap-back!).
    if crate::test_harness::ux_should_run("R24.2") {
        *ran_cases += 1;
        media_u
            .borrow_mut()
            .settings
            .record_host_display_name("http://localhost:8444/standup", "Alice Old");
        h.url_entry.set_text("");
        tick().await;
        h.url_entry.set_text("localhost:8444/design");
        tick().await;
        let recalled_on_type = h.name_entry.text().to_string();
        h.name_entry.set_text("Bob Custom");
        tick().await;
        h.join_btn.emit_clicked();
        tick().await;
        let joined_name = media_u.borrow().local_display_name.clone();
        let entry_after_join = h.name_entry.text().to_string();
        if recalled_on_type != "Alice Old"
            || joined_name != "Bob Custom"
            || entry_after_join != "Bob Custom"
        {
            failures.push(format!(
                "R24.2: schemeless localhost per-host recall/override broken (recalled={recalled_on_type:?}, joined={joined_name:?}, entry={entry_after_join:?})"
            ));
        }
        leave_btn_u.emit_clicked();
        tick().await;
    }

    // R24.3: Attempting to join an unsupported/typo URL must reject synchronously before
    // polluting Recent Rooms / host_display_names or tearing down Green Room camera preview.
    if crate::test_harness::ux_should_run("R24.3") {
        *ran_cases += 1;
        let bogus_url = "https://not-a-meeting.example.org/notes";
        {
            let mut m = media_u.borrow_mut();
            m.settings.recent_meetings.clear();
            m.settings
                .host_display_names
                .remove("not-a-meeting.example.org");
        }
        h.url_entry.set_text(bogus_url);
        tick().await;
        h.join_btn.emit_clicked();
        tick().await;
        tick().await;
        let (polluted_recent, polluted_host) = {
            let m = media_u.borrow();
            (
                m.settings.recent_meetings.iter().any(|u| u == bogus_url),
                m.settings
                    .host_display_names
                    .contains_key("not-a-meeting.example.org"),
            )
        };
        if polluted_recent || polluted_host || !h.join_status.is_visible() {
            failures.push(format!(
                "R24.3: unsupported URL join polluted recents/hosts (recent={polluted_recent}, host={polluted_host}, status_vis={})",
                h.join_status.is_visible()
            ));
        }
        h.url_entry.set_text("");
        tick().await;
    }

    // R24.4: Stale ProbeResult arriving after URL change / JoinError / entering Meeting
    // must NOT clobber join_status passcode prompts or pollute Pre-Join.
    if crate::test_harness::ux_should_run("R24.4") {
        *ran_cases += 1;
        h.url_entry.set_text("https://cms.example.com/meeting/123");
        tick().await;
        let _ = ui_tx_u
            .send(UiMsg::JoinError(
                "CMS join failed (401 Unauthorized)".into(),
            ))
            .await;
        tick().await;
        let prompt_before = h.join_status.text().to_string();
        let _ = ui_tx_u
            .send(UiMsg::ProbeResult {
                probe_gen: 0,
                result: Err("stale url-a timeout".into()),
            })
            .await;
        tick().await;
        let prompt_after = h.join_status.text().to_string();
        let _ = ui_tx_u
            .send(UiMsg::Conference(ConferenceEvent::StateChanged(
                ConferenceState::Connected,
            )))
            .await;
        tick().await;
        let _ = ui_tx_u
            .send(UiMsg::ProbeResult {
                probe_gen: 0,
                result: Err("stale meeting-time probe".into()),
            })
            .await;
        tick().await;
        let polluted_in_meeting = h.join_status.text().contains("stale meeting-time probe");
        if prompt_after != prompt_before || polluted_in_meeting {
            failures.push(format!(
                "R24.4: stale ProbeResult clobbered join_status (before={prompt_before:?}, after={prompt_after:?}, in_meeting={polluted_in_meeting})"
            ));
        }
        leave_btn_u.emit_clicked();
        tick().await;
    }

    // =========================================================================
    // ROUND 2 (R25.x): Stage, Pinning, Pop-out, Diagnostics HUD & Multi-Sharer
    // =========================================================================

    // R25.1: Pinning a remote webcam while an inline Shared Screen / Whiteboard is active
    // must keep `video_picture` mounted on stage alongside the pinned participant (not orphaned!).
    if crate::test_harness::ux_should_run("R25.1") {
        *ran_cases += 1;
        let _ = ui_tx_u
            .send(UiMsg::Conference(ConferenceEvent::StateChanged(
                ConferenceState::Connected,
            )))
            .await;
        tick().await;
        h.video_picture.set_paintable(Some(&dummy_paintable()));
        {
            let mut m = media_u.borrow_mut();
            m.stage_content_active = true;
            m.stage_is_whiteboard = true;
            m.screen_popped_out = false;
            m.layout_mode = LayoutMode::SideBySide;
            m.pinned_ssrcs.clear();
            m.remote_tiles = vec![crate::state::RemoteTileData {
                ssrc: 9000,
                mid: Some("mid_alice".into()),
                label: "Alice".into(),
                paintable: dummy_paintable(),
            }];
        }
        rebuild_stage(
            &h.stage_container,
            &h.video_picture,
            &h.local_preview_frame,
            &media_u,
            &h.layout_btn,
        );
        let before_parent = h.video_picture.parent().is_some();
        // Now pin Alice!
        media_u.borrow_mut().pinned_ssrcs.push(9000);
        rebuild_stage(
            &h.stage_container,
            &h.video_picture,
            &h.local_preview_frame,
            &media_u,
            &h.layout_btn,
        );
        let after_parent = h.video_picture.parent().is_some();
        if !before_parent || !after_parent {
            failures.push(format!(
                "R25.1: pinning participant while inline screen/whiteboard active orphaned video_picture (before={before_parent}, after={after_parent})"
            ));
        }
        leave_btn_u.emit_clicked();
        tick().await;
    }

    // R25.2: Stopping screen share via share_btn while an RDP/VbSS popout window is open
    // must close the popout window and reset popout_screen_check (not leave frozen popout stuck).
    if crate::test_harness::ux_should_run("R25.2") {
        *ran_cases += 1;
        let _ = ui_tx_u
            .send(UiMsg::Conference(ConferenceEvent::StateChanged(
                ConferenceState::Connected,
            )))
            .await;
        tick().await;
        h.video_picture.set_paintable(Some(&dummy_paintable()));
        {
            let mut m = media_u.borrow_mut();
            m.stage_content_active = true;
            m.stage_is_whiteboard = false;
            m.fake_screen_sharing = true;
        }
        h.popout_screen_check.set_active(true);
        tick().await;
        let pop_created = media_u.borrow().popout_window.is_some();

        h.share_btn.emit_clicked();
        tick().await;

        let pop_still_open = media_u.borrow().popout_window.is_some();
        let chk_still_active = h.popout_screen_check.is_active();
        if !pop_created || pop_still_open || chk_still_active {
            failures.push(format!(
                "R25.2: stopping share left popout stuck open (pop_created={pop_created}, pop_still_open={pop_still_open}, chk_still_active={chk_still_active})"
            ));
        }
        leave_btn_u.emit_clicked();
        tick().await;
    }

    // R25.3: Diagnostics HUD must reset webrtc_audio_rx_packets across Leave/Rejoin, refresh
    // immediately when toggled on, and display active screen-share status.
    if crate::test_harness::ux_should_run("R25.3") {
        *ran_cases += 1;
        let _ = ui_tx_u
            .send(UiMsg::Conference(ConferenceEvent::StateChanged(
                ConferenceState::Connected,
            )))
            .await;
        tick().await;
        media_u
            .borrow()
            .webrtc_audio_rx_packets
            .store(4200, std::sync::atomic::Ordering::Relaxed);
        h.diagnostics_hud_check.set_active(true);
        glib::timeout_future(std::time::Duration::from_millis(1200)).await;

        // Leave Meeting A -> Join Meeting B with local screen share active
        leave_btn_u.emit_clicked();
        tick().await;
        let _ = ui_tx_u
            .send(UiMsg::Conference(ConferenceEvent::StateChanged(
                ConferenceState::Connected,
            )))
            .await;
        tick().await;
        media_u.borrow_mut().fake_screen_sharing = true;
        h.diagnostics_hud_check.set_active(true);
        // Immediate check right after toggle (before 1s timer ticks)
        let hud_lbl = h
            .diagnostics_hud
            .last_child()
            .and_then(|w| w.downcast::<gtk4::Label>().ok())
            .expect("diagnostics_hud_body label");
        let imm_text = hud_lbl.text().to_string();
        glib::timeout_future(std::time::Duration::from_millis(1200)).await;
        let tick_text = hud_lbl.text().to_string();

        if imm_text.contains("4200") || tick_text.contains("4200") || !tick_text.contains("Screen:")
        {
            failures.push(format!(
                "R25.3: Diagnostics HUD leaked previous meeting rx=4200 or lacked Screen status (imm={imm_text:?}, tick={tick_text:?})"
            ));
        }
        h.diagnostics_hud_check.set_active(false);
        leave_btn_u.emit_clicked();
        tick().await;
    }

    // R25.4: Multi-sharer — when GalleryStreamRemoved removes Alice's share BEFORE
    // ScreenShareStopped { presenter_id: "p-alice" } arrives, Bob's concurrent share & pin
    // MUST remain intact (and prefix collisions like "Al" vs "Alice" must not wipe Alice).
    if crate::test_harness::ux_should_run("R25.4") {
        *ran_cases += 1;
        let _ = ui_tx_u
            .send(UiMsg::Conference(ConferenceEvent::StateChanged(
                ConferenceState::Connected,
            )))
            .await;
        tick().await;
        {
            let mut m = media_u.borrow_mut();
            m.roster_participants = vec![
                ("p-al".into(), "Al".into()),
                ("p-alice".into(), "Alice".into()),
                ("p-bob".into(), "Bob".into()),
            ];
            m.remote_tiles = vec![
                crate::state::RemoteTileData {
                    ssrc: 0x5353_0001,
                    mid: Some("mid_ss_alice".into()),
                    label: "Alice (Screen Share)".into(),
                    paintable: dummy_paintable(),
                },
                crate::state::RemoteTileData {
                    ssrc: 9001,
                    mid: Some("mid_ss_bob".into()),
                    label: "Bob (Screen Share)".into(),
                    paintable: dummy_paintable(),
                },
            ];
            m.pinned_ssrcs = vec![9001];
        }
        let cur_gen = session_gen_u.load(std::sync::atomic::Ordering::SeqCst);
        // 1. "Al" stops (prefix of "Alice") -> Alice & Bob must both remain!
        let _ = ui_tx_u
            .send(UiMsg::SessionScoped {
                session_gen: cur_gen,
                msg: Box::new(UiMsg::Conference(ConferenceEvent::ScreenShareStopped {
                    presenter_id: "p-al".into(),
                })),
            })
            .await;
        tick().await;
        let alice_after_al = media_u
            .borrow()
            .remote_tiles
            .iter()
            .any(|t| t.ssrc == 0x5353_0001);

        // 2. Alice's track ends via GalleryStreamRemoved BEFORE ScreenShareStopped("p-alice")
        let _ = ui_tx_u
            .send(UiMsg::SessionScoped {
                session_gen: cur_gen,
                msg: Box::new(UiMsg::GalleryStreamRemoved(0x5353_0001)),
            })
            .await;
        tick().await;
        let _ = ui_tx_u
            .send(UiMsg::SessionScoped {
                session_gen: cur_gen,
                msg: Box::new(UiMsg::Conference(ConferenceEvent::ScreenShareStopped {
                    presenter_id: "p-alice".into(),
                })),
            })
            .await;
        tick().await;

        let (bob_present, bob_pinned) = {
            let m = media_u.borrow();
            (
                m.remote_tiles.iter().any(|t| t.ssrc == 9001),
                m.pinned_ssrcs.contains(&9001),
            )
        };
        if !alice_after_al || !bob_present || !bob_pinned {
            failures.push(format!(
                "R25.4: multi-sharer ScreenShareStopped wiped concurrent remote share (alice_after_al={alice_after_al}, bob_present={bob_present}, bob_pinned={bob_pinned})"
            ));
        }
        leave_btn_u.emit_clicked();
        tick().await;
    }

    // =========================================================================
    // ROUND 4 (R27.x): Sidebar Chat, People/Lobby, Hand-Raise & Polls
    // =========================================================================

    // R27.1: Unadmitted lobby guests (`in_lobby == true`) must appear in `participants_list` for
    // moderation, but MUST NOT leak into `roster_participants` (stage/DM dropdown); admitting or
    // returning them to lobby via ParticipantUpdated must keep `roster_participants` synced.
    if crate::test_harness::ux_should_run("R27.1") {
        *ran_cases += 1;
        let caps = conflux_core::Capabilities {
            private_chat: true,
            moderator_controls: true,
            ..Default::default()
        };
        let _ = ui_tx_u.send(UiMsg::CapabilitiesUpdated(caps)).await;
        let _ = ui_tx_u
            .send(UiMsg::Conference(ConferenceEvent::StateChanged(
                ConferenceState::Connected,
            )))
            .await;
        tick().await;
        let lobby_guest = conflux_core::ConferenceParticipant {
            id: "lg-r27".into(),
            display_name: "Lobby Guest".into(),
            role: conflux_core::ConferenceRole::Guest,
            in_lobby: true,
            audio_muted: true,
            video_active: false,
            screen_sharing: false,
            hand_raised: false,
            reaction_emoji: None,
        };
        let _ = ui_tx_u
            .send(UiMsg::Conference(ConferenceEvent::ParticipantJoined(
                lobby_guest.clone(),
            )))
            .await;
        tick().await;
        let in_roster_while_lobby = media_u
            .borrow()
            .roster_participants
            .iter()
            .any(|(id, _)| id == "lg-r27");
        let in_dm_while_lobby = h
            .chat_recipients
            .borrow()
            .iter()
            .any(|(id, _)| id.as_deref() == Some("lg-r27"));

        // Admit guest -> must enter roster_participants & chat_recipients
        let mut admitted = lobby_guest.clone();
        admitted.in_lobby = false;
        let _ = ui_tx_u
            .send(UiMsg::Conference(ConferenceEvent::ParticipantUpdated(
                admitted,
            )))
            .await;
        tick().await;
        let in_roster_admitted = media_u
            .borrow()
            .roster_participants
            .iter()
            .any(|(id, _)| id == "lg-r27");
        let in_dm_admitted = h
            .chat_recipients
            .borrow()
            .iter()
            .any(|(id, _)| id.as_deref() == Some("lg-r27"));

        // Return guest to lobby -> must leave roster_participants & chat_recipients
        let _ = ui_tx_u
            .send(UiMsg::Conference(ConferenceEvent::ParticipantUpdated(
                lobby_guest,
            )))
            .await;
        tick().await;
        let in_roster_relobby = media_u
            .borrow()
            .roster_participants
            .iter()
            .any(|(id, _)| id == "lg-r27");

        if in_roster_while_lobby
            || in_dm_while_lobby
            || !in_roster_admitted
            || !in_dm_admitted
            || in_roster_relobby
        {
            failures.push(format!(
                "R27.1: lobby guest leaked or failed to sync roster/DM (lobby_r={in_roster_while_lobby}, lobby_dm={in_dm_while_lobby}, adm_r={in_roster_admitted}, adm_dm={in_dm_admitted}, relobby_r={in_roster_relobby})"
            ));
        }
        leave_btn_u.emit_clicked();
        tick().await;
    }

    // R27.2: Moderator lowering the local user's hand (`ParticipantUpdated` with hand_raised=false)
    // must sync `raised_state` and `raise_hand_btn` back to lowered state.
    if crate::test_harness::ux_should_run("R27.2") {
        *ran_cases += 1;
        h.name_entry.set_text("Alice");
        media_u.borrow_mut().local_display_name = "Alice".into();
        let caps = conflux_core::Capabilities {
            raise_hand: true,
            ..Default::default()
        };
        let _ = ui_tx_u.send(UiMsg::CapabilitiesUpdated(caps)).await;
        let _ = ui_tx_u
            .send(UiMsg::Conference(ConferenceEvent::StateChanged(
                ConferenceState::Connected,
            )))
            .await;
        tick().await;
        h.raise_hand_btn.emit_clicked();
        tick().await;
        let raised_after_click = media_u.borrow().raised_state;
        let mut self_p = conflux_core::ConferenceParticipant {
            id: "self-r27".into(),
            display_name: "Alice".into(),
            role: conflux_core::ConferenceRole::Attendee,
            in_lobby: false,
            audio_muted: false,
            video_active: false,
            screen_sharing: false,
            hand_raised: true,
            reaction_emoji: None,
        };
        let _ = ui_tx_u
            .send(UiMsg::Conference(ConferenceEvent::ParticipantUpdated(
                self_p.clone(),
            )))
            .await;
        tick().await;
        // Moderator lowers Alice's hand
        self_p.hand_raised = false;
        let _ = ui_tx_u
            .send(UiMsg::Conference(ConferenceEvent::ParticipantUpdated(
                self_p,
            )))
            .await;
        tick().await;
        let still_raised = media_u.borrow().raised_state;
        let btn_still_active = h.raise_hand_btn.has_css_class("dock-btn-active");
        if !raised_after_click || still_raised || btn_still_active {
            failures.push(format!(
                "R27.2: moderator lowering local hand did not sync raise_hand_btn (clicked={raised_after_click}, still_raised={still_raised}, btn_active={btn_still_active})"
            ));
        }
        leave_btn_u.emit_clicked();
        tick().await;
    }

    // R27.3: Incoming remote chat messages must NOT yank the chat scrollbar to the bottom when
    // the user scrolled up to read earlier messages (while own sent messages still auto-scroll).
    if crate::test_harness::ux_should_run("R27.3") {
        *ran_cases += 1;
        let _ = ui_tx_u
            .send(UiMsg::Conference(ConferenceEvent::StateChanged(
                ConferenceState::Connected,
            )))
            .await;
        tick().await;
        h.sidebar_dock_btn.emit_clicked();
        tick().await;
        for i in 0..30 {
            let _ = ui_tx_u
                .send(UiMsg::Conference(ConferenceEvent::ChatReceived(
                    conflux_core::ConferenceChatMessage {
                        id: format!("m-r27-{i}"),
                        sender_id: "bob".into(),
                        sender_name: "Bob".into(),
                        text: format!(
                            "Message #{i} with enough text to wrap and fill chat viewport nicely."
                        ),
                        timestamp: jiff::Timestamp::now(),
                        is_self: false,
                        recipient_id: None,
                        recipient_name: None,
                    },
                )))
                .await;
        }
        let chat_scroll = h
            .chat_list
            .ancestor(gtk4::ScrolledWindow::static_type())
            .and_then(|w| w.downcast::<gtk4::ScrolledWindow>().ok())
            .expect("chat_list ancestor ScrolledWindow");
        let adj = chat_scroll.vadjustment();
        for _ in 0..10 {
            tick().await;
            if adj.upper() > adj.page_size() + 60.0 {
                break;
            }
        }
        // Drain any pending idle auto-scrolls from the 30 seeded messages before scrolling up.
        tick().await;
        adj.set_value(0.0);
        tick().await;
        // Remote message arrives while user is scrolled to top
        let _ = ui_tx_u
            .send(UiMsg::Conference(ConferenceEvent::ChatReceived(
                conflux_core::ConferenceChatMessage {
                    id: "m-r27-remote".into(),
                    sender_id: "bob".into(),
                    sender_name: "Bob".into(),
                    text: "Incoming message while reading history".into(),
                    timestamp: jiff::Timestamp::now(),
                    is_self: false,
                    recipient_id: None,
                    recipient_name: None,
                },
            )))
            .await;
        tick().await;
        let val_after_remote = adj.value();
        let overflowed = adj.upper() > adj.page_size() + 60.0;
        // Self message should still scroll back to bottom
        let _ = ui_tx_u
            .send(UiMsg::Conference(ConferenceEvent::ChatReceived(
                conflux_core::ConferenceChatMessage {
                    id: "m-r27-self".into(),
                    sender_id: "me".into(),
                    sender_name: "Me".into(),
                    text: "My own reply".into(),
                    timestamp: jiff::Timestamp::now(),
                    is_self: true,
                    recipient_id: None,
                    recipient_name: None,
                },
            )))
            .await;
        tick().await;
        let at_bottom_after_self = adj.value() + adj.page_size() >= adj.upper() - 2.0;
        if overflowed && (val_after_remote >= 48.0 || !at_bottom_after_self) {
            failures.push(format!(
                "R27.3: remote chat yanked scrolled-up viewport (val_after_remote={val_after_remote:.1}, at_bottom_after_self={at_bottom_after_self}, upper={:.1}, page={:.1})",
                adj.upper(),
                adj.page_size()
            ));
        }
        leave_btn_u.emit_clicked();
        tick().await;
    }

    // R27.4: Poll vote-count updates for an already-viewed poll must NOT re-trigger the
    // `"Polls •"` unread badge on every vote (while a brand-new poll ID MUST trigger it).
    if crate::test_harness::ux_should_run("R27.4") {
        *ran_cases += 1;
        let caps = conflux_core::Capabilities {
            polls: true,
            chat: true,
            ..Default::default()
        };
        let _ = ui_tx_u.send(UiMsg::CapabilitiesUpdated(caps)).await;
        let _ = ui_tx_u
            .send(UiMsg::Conference(ConferenceEvent::StateChanged(
                ConferenceState::Connected,
            )))
            .await;
        tick().await;
        let make_poll = |id: &str, votes: u32| conflux_core::ConferencePoll {
            id: id.into(),
            question: "Ready?".into(),
            multiple_response: false,
            ended: false,
            published: false,
            options: vec![conflux_core::PollOption {
                id: 0,
                key: "Yes".into(),
                vote_count: votes,
            }],
        };
        // New poll arrives while on Chat -> unread badge ON
        let _ = ui_tx_u
            .send(UiMsg::Conference(ConferenceEvent::PollUpdated(Some(
                make_poll("poll-r27-1", 0),
            ))))
            .await;
        tick().await;
        let unread_on_new = h.polls_dock_btn.has_css_class("dock-btn-unread");
        // User views Polls, then returns to Chat -> unread badge OFF
        h.polls_dock_btn.emit_clicked();
        tick().await;
        h.sidebar_dock_btn.emit_clicked();
        tick().await;
        // Another participant votes on the SAME poll -> badge must STAY OFF!
        let _ = ui_tx_u
            .send(UiMsg::Conference(ConferenceEvent::PollUpdated(Some(
                make_poll("poll-r27-1", 3),
            ))))
            .await;
        tick().await;
        let unread_after_vote = h.polls_dock_btn.has_css_class("dock-btn-unread");
        // A brand-new poll arrives -> badge MUST turn ON again!
        let _ = ui_tx_u
            .send(UiMsg::Conference(ConferenceEvent::PollUpdated(Some(
                make_poll("poll-r27-2", 0),
            ))))
            .await;
        tick().await;
        let unread_on_second = h.polls_dock_btn.has_css_class("dock-btn-unread");
        if !unread_on_new || unread_after_vote || !unread_on_second {
            failures.push(format!(
                "R27.4: PollUpdated vote count re-flashed unread badge (new={unread_on_new}, after_vote={unread_after_vote}, second={unread_on_second})"
            ));
        }
        leave_btn_u.emit_clicked();
        tick().await;
    }
}
