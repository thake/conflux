#![allow(unused_variables, unused_imports)]
use super::*;

pub(super) async fn run_rounds_17_20(
    h: &TestHarnessHandles,
    failures: &mut Vec<String>,
    ran_cases: &mut usize,
) {
    let ui_tx_u = h.ui_tx.clone();
    let media_u = Rc::clone(&h.media);
    let stack_u = h.stack.clone();
    let leave_btn_u = h.leave_btn.clone();
    let participants_list_u = h.participants_list.clone();
    let raise_hand_u = h.raise_hand_btn.clone();
    let raised_state_u = Rc::clone(&h.raised_state);
    let popout_chk_u = h.popout_screen_check.clone();
    let mic_btn_u = h.mic_btn.clone();
    let controls_wrap_u = h.controls_wrap.clone();
    let webrtc_start_gen_u = Arc::clone(&h.webrtc_start_gen);
    let status_badge_u = h.status_badge.clone();
    let tick = || async {
        glib::timeout_future(std::time::Duration::from_millis(60)).await;
    };
    // R17.4: Late ConferenceState::Connecting after JoinError must NOT overwrite "Error" pill on Join screen,
    // and ConferenceState::Left on Join screen while stuck on "Connecting…" must reset header pill to "Ready".
    if crate::test_harness::ux_should_run("R17.4") {
        *ran_cases += 1;
        stack_u.set_visible_child_name("join");
        tick().await;
        let _ = ui_tx_u
            .send(UiMsg::JoinError("Invalid passcode".into()))
            .await;
        tick().await;
        let _ = ui_tx_u
            .send(UiMsg::Conference(ConferenceEvent::StateChanged(
                ConferenceState::Connecting,
            )))
            .await;
        tick().await;
        let pill_after_late_connecting = status_badge_u.text().to_string();
        if pill_after_late_connecting == "Connecting…" {
            failures.push(format!(
                    "R17.4a: stale ConferenceState::Connecting overwrote Error pill on Join screen (pill={pill_after_late_connecting:?})"
                ));
        }

        // Now simulate pill stuck on Connecting… when ConferenceState::Left arrives on Join screen
        status_badge_u.set_text("Connecting…");
        let _ = ui_tx_u
            .send(UiMsg::Conference(ConferenceEvent::StateChanged(
                ConferenceState::Left,
            )))
            .await;
        tick().await;
        let pill_after_left = status_badge_u.text().to_string();
        if pill_after_left == "Connecting…" {
            failures.push(format!(
                    "R17.4b: ConferenceState::Left on Join screen left header pill stuck on Connecting… (pill={pill_after_left:?})"
                ));
        }
    }

    // R18.1: Push-to-Talk green speaking highlight (`dock-btn-speaking`) must NOT be stripped by the 200ms VAD timer while PTT is held
    if crate::test_harness::ux_should_run("R18.1") {
        *ran_cases += 1;
        stack_u.set_visible_child_name("meeting");
        tick().await;
        media_u.borrow_mut().ptt_active = true;
        set_dock_btn_state(
            &mic_btn_u,
            "audio-input-microphone-symbolic",
            "Mic (PTT)",
            DockStyle::Speaking,
        );
        glib::timeout_future(std::time::Duration::from_millis(280)).await;
        if !mic_btn_u.has_css_class("dock-btn-speaking") {
            failures.push(
                "R18.1: 200ms VAD timer stripped dock-btn-speaking while Push-to-Talk was held"
                    .to_string(),
            );
        }
        media_u.borrow_mut().ptt_active = false;
        set_dock_btn_state(
            &mic_btn_u,
            "microphone-disabled-symbolic",
            "Muted",
            DockStyle::Danger,
        );
    }

    // R18.2: SfB MeetingState::Resolving/Joining must NOT clobber Error pill on Join screen,
    // and MeetingState::Left on Join screen must reset "Joining..." pill back to "Ready".
    if crate::test_harness::ux_should_run("R18.2") {
        *ran_cases += 1;
        stack_u.set_visible_child_name("join");
        tick().await;
        let _ = ui_tx_u
            .send(UiMsg::JoinError("Invalid SfB URL".into()))
            .await;
        tick().await;
        let _ = ui_tx_u
            .send(UiMsg::Conference(ConferenceEvent::StateChanged(
                ConferenceState::Connecting,
            )))
            .await;
        tick().await;
        let sfb_pill = status_badge_u.text().to_string();
        if sfb_pill == "Resolving..." || sfb_pill == "Joining..." || sfb_pill == "Connecting…" {
            failures.push(format!(
                "R18.2a: stale Connecting overwrote Error pill on Join screen (pill={sfb_pill:?})"
            ));
        }

        status_badge_u.set_text("Joining...");
        let _ = ui_tx_u
            .send(UiMsg::Conference(ConferenceEvent::StateChanged(
                ConferenceState::Left,
            )))
            .await;
        tick().await;
        let sfb_pill_left = status_badge_u.text().to_string();
        if sfb_pill_left == "Joining..." {
            failures.push(format!(
                    "R18.2b: SfB MeetingState::Left on Join screen left header pill stuck on Joining... (pill={sfb_pill_left:?})"
                ));
        }
    }

    // R18.4: WebRtcMediaFailed and WebRtcMediaReady arriving while on Lobby must NOT clobber "In Lobby"
    // or start live mic/camera in the waiting room.
    if crate::test_harness::ux_should_run("R18.4") {
        *ran_cases += 1;
        let _ = ui_tx_u
            .send(UiMsg::Conference(ConferenceEvent::StateChanged(
                ConferenceState::InLobby,
            )))
            .await;
        tick().await;
        let cur_ws_gen = webrtc_start_gen_u.load(std::sync::atomic::Ordering::SeqCst);
        let _ = ui_tx_u
            .send(UiMsg::WebRtcMediaFailed {
                start_gen: cur_ws_gen,
            })
            .await;
        tick().await;
        let lobby_pill = status_badge_u.text().to_string();
        if lobby_pill != "In Lobby" {
            failures.push(format!(
                    "R18.4a: WebRtcMediaFailed while in Lobby clobbered In Lobby pill (pill={lobby_pill:?})"
                ));
        }

        let (outbound_tx, _outbound_rx) = tokio::sync::mpsc::channel(4);
        let (_inbound_tx, inbound_rx) = tokio::sync::broadcast::channel(4);
        let (_speakers_tx, speakers_rx) = tokio::sync::broadcast::channel(4);
        let (cmd_tx, mut cmd_rx) = tokio::sync::mpsc::channel(8);
        let (_codec_tx, negotiated_video_codec) =
            tokio::sync::watch::channel(conflux_media::VideoCodec::Vp8);
        let (_sim_tx, negotiated_simulcast_rids) =
            tokio::sync::watch::channel(Vec::<String>::new());
        let bridge = conflux_core::ConferenceMediaBridge {
            outbound_tx,
            inbound_rx,
            speakers_rx,
            cmd_tx,
            keyframe_requested: Arc::new(std::sync::atomic::AtomicBool::new(false)),
            screen_keyframe_requested: Arc::new(std::sync::atomic::AtomicBool::new(false)),
            quality: Arc::new(conflux_media::AdaptiveVideoQuality::new(
                conflux_media::AdaptiveBitrateConfig::webrtc_camera(),
            )),
            screen_quality: None,
            sfu_subscribed_simulcast_mask: Arc::new(std::sync::atomic::AtomicU8::new(
                conflux_media::SIMULCAST_MASK_ALL,
            )),
            negotiated_video_codec,
            negotiated_simulcast_rids,
            screen_audio_mode: conflux_core::ScreenAudioMode::DedicatedTrack,
            screenshare_fps: 15,
            e2ee: None,
        };
        let cur_ws_gen = webrtc_start_gen_u.load(std::sync::atomic::Ordering::SeqCst);
        let _ = ui_tx_u
            .send(UiMsg::WebRtcMediaReady {
                start_gen: cur_ws_gen,
                bridge,
            })
            .await;
        tick().await;
        tick().await;
        let started_in_lobby = media_u.borrow().webrtc_cmd_tx.is_some();
        let mut sent_close = false;
        while let Ok(cmd) = cmd_rx.try_recv() {
            if matches!(cmd, conflux_core::WebRtcMediaCommand::Close) {
                sent_close = true;
            }
        }
        if started_in_lobby || !sent_close {
            failures.push(format!(
                    "R18.4b: WebRtcMediaReady while in Lobby started live media instead of closing/deferring (started={started_in_lobby}, closed={sent_close})"
                ));
        }
        leave_btn_u.emit_clicked();
        tick().await;
    }

    // R19.1: Entering Lobby after live WebRTC media is active (e.g. CMS Connected -> InLobby or
    // host moving participant back to lobby) must tear down live mic/camera/media, release
    // call inhibition, and re-arm webrtc_media_pending so re-admission restarts media cleanly.
    if crate::test_harness::ux_should_run("R19.1") {
        *ran_cases += 1;
        let _ = ui_tx_u
            .send(UiMsg::Conference(ConferenceEvent::StateChanged(
                ConferenceState::Connected,
            )))
            .await;
        tick().await;
        media_u.borrow_mut().prejoin_join_muted = false;
        let (outbound_tx, _outbound_rx) = tokio::sync::mpsc::channel(4);
        let (_inbound_tx, inbound_rx) = tokio::sync::broadcast::channel(4);
        let (_speakers_tx, speakers_rx) = tokio::sync::broadcast::channel(4);
        let (cmd_tx, mut cmd_rx) = tokio::sync::mpsc::channel(8);
        let (_codec_tx, negotiated_video_codec) =
            tokio::sync::watch::channel(conflux_media::VideoCodec::Vp8);
        let (_sim_tx, negotiated_simulcast_rids) =
            tokio::sync::watch::channel(Vec::<String>::new());
        let bridge = conflux_core::ConferenceMediaBridge {
            outbound_tx,
            inbound_rx,
            speakers_rx,
            cmd_tx,
            keyframe_requested: Arc::new(std::sync::atomic::AtomicBool::new(false)),
            screen_keyframe_requested: Arc::new(std::sync::atomic::AtomicBool::new(false)),
            quality: Arc::new(conflux_media::AdaptiveVideoQuality::new(
                conflux_media::AdaptiveBitrateConfig::webrtc_camera(),
            )),
            screen_quality: None,
            sfu_subscribed_simulcast_mask: Arc::new(std::sync::atomic::AtomicU8::new(
                conflux_media::SIMULCAST_MASK_ALL,
            )),
            negotiated_video_codec,
            negotiated_simulcast_rids,
            screen_audio_mode: conflux_core::ScreenAudioMode::DedicatedTrack,
            screenshare_fps: 15,
            e2ee: None,
        };
        let cur_ws_gen = webrtc_start_gen_u.load(std::sync::atomic::Ordering::SeqCst);
        let _ = ui_tx_u
            .send(UiMsg::WebRtcMediaReady {
                start_gen: cur_ws_gen,
                bridge,
            })
            .await;
        tick().await;
        tick().await;

        // Now transition to InLobby while media is live
        let _ = ui_tx_u
            .send(UiMsg::Conference(ConferenceEvent::StateChanged(
                ConferenceState::InLobby,
            )))
            .await;
        tick().await;
        tick().await;
        let mut sent_close = false;
        while let Ok(cmd) = cmd_rx.try_recv() {
            if matches!(cmd, conflux_core::WebRtcMediaCommand::Close) {
                sent_close = true;
            }
        }
        let (mic_still_on, cmd_still_on, inhibit_still_on, started_now, pending_now) = {
            let m = media_u.borrow();
            (
                m.webrtc_mic.is_some(),
                m.webrtc_cmd_tx.is_some(),
                m.inhibit_active,
                m.webrtc_media_started,
                m.webrtc_media_pending,
            )
        };
        if mic_still_on
            || cmd_still_on
            || !sent_close
            || inhibit_still_on
            || started_now
            || !pending_now
        {
            failures.push(format!(
                    "R19.1: ConferenceState::InLobby left live media/inhibit active in waiting room (mic={mic_still_on}, cmd={cmd_still_on}, closed={sent_close}, inhibit={inhibit_still_on}, started={started_now}, pending={pending_now})"
                ));
        }
        leave_btn_u.emit_clicked();
        tick().await;
    }

    // R19.2a: Trailing SfB MeetingEvent::Error arriving on Join screen must NOT overwrite Ready pill with "Reconnecting…"
    if crate::test_harness::ux_should_run("R19.2a") {
        *ran_cases += 1;
        stack_u.set_visible_child_name("join");
        tick().await;
        let _ = ui_tx_u
            .send(UiMsg::Conference(ConferenceEvent::Error(
                "Reconnecting after UCWA poll failed".into(),
            )))
            .await;
        tick().await;
        let pill_now = status_badge_u.text().to_string();
        let reconn_now = media_u.borrow().is_reconnecting;
        if pill_now == "Reconnecting…" || reconn_now {
            failures.push(format!(
                    "R19.2a: trailing SfB MeetingEvent::Error clobbered Join screen (pill={pill_now:?}, is_reconnecting={reconn_now})"
                ));
        }
    }

    // R20.1: Meeting -> InLobby -> Connected must clear coupled participant/popout/raise-hand widgets
    // (no duplicate/ghost participant rows) and SrtpAudioReady/SrtpVideoReady must be ignored on Lobby.
    if crate::test_harness::ux_should_run("R20.1") {
        *ran_cases += 1;
        let _ = ui_tx_u
            .send(UiMsg::Conference(ConferenceEvent::StateChanged(
                ConferenceState::Connected,
            )))
            .await;
        tick().await;
        let alice = conflux_core::ConferenceParticipant {
            id: "alice-r20".into(),
            display_name: "Alice R20".into(),
            role: conflux_core::ConferenceRole::Attendee,
            audio_muted: false,
            video_active: false,
            screen_sharing: false,
            hand_raised: false,
            in_lobby: false,
            reaction_emoji: None,
        };
        let _ = ui_tx_u
            .send(UiMsg::Conference(ConferenceEvent::ParticipantJoined(
                alice.clone(),
            )))
            .await;
        tick().await;
        popout_chk_u.set_active(true);
        *raised_state_u.borrow_mut() = true;
        set_dock_btn_state(
            &raise_hand_u,
            "conflux-hand-symbolic",
            "Lower Hand",
            DockStyle::Active,
        );
        // Force live media flag so InLobby triggers teardown_media
        media_u.borrow_mut().webrtc_media_started = true;
        let _ = ui_tx_u
            .send(UiMsg::Conference(ConferenceEvent::StateChanged(
                ConferenceState::InLobby,
            )))
            .await;
        tick().await;
        tick().await;
        let mut rows_in_lobby = 0usize;
        let mut c = participants_list_u.first_child();
        while let Some(child) = c {
            rows_in_lobby += 1;
            c = child.next_sibling();
        }
        if rows_in_lobby != 0 || popout_chk_u.is_active() || *raised_state_u.borrow() {
            failures.push(format!(
                    "R20.1a: ConferenceState::InLobby left stale widgets after teardown (rows={rows_in_lobby}, popout={}, raised={})",
                    popout_chk_u.is_active(),
                    *raised_state_u.borrow()
                ));
        }
        // Re-admit and verify join + leave leaves 0 ghost rows
        let _ = ui_tx_u
            .send(UiMsg::Conference(ConferenceEvent::StateChanged(
                ConferenceState::Connected,
            )))
            .await;
        let _ = ui_tx_u
            .send(UiMsg::Conference(ConferenceEvent::ParticipantJoined(alice)))
            .await;
        tick().await;
        let _ = ui_tx_u
            .send(UiMsg::Conference(ConferenceEvent::ParticipantLeft {
                id: "alice-r20".into(),
            }))
            .await;
        tick().await;
        let mut ghost_rows = 0usize;
        let mut c = participants_list_u.first_child();
        while let Some(child) = c {
            ghost_rows += 1;
            c = child.next_sibling();
        }
        if ghost_rows != 0 {
            failures.push(format!(
                    "R20.1b: Meeting -> InLobby -> Connected left {ghost_rows} ghost participant row(s) after ParticipantLeft"
                ));
        }

        // While on Lobby, SrtpAudioReady / SrtpVideoReady must be ignored
        let _ = ui_tx_u
            .send(UiMsg::Conference(ConferenceEvent::StateChanged(
                ConferenceState::InLobby,
            )))
            .await;
        tick().await;
        let _ = ui_tx_u
            .send(UiMsg::SrtpAudioReady {
                local_rx_port: 54321,
                remote_tx_port: 54322,
                remote_key: [0u8; 30],
                local_ssrc: 1_234_567_000,
            })
            .await;
        let _ = ui_tx_u
            .send(UiMsg::SrtpVideoReady {
                local_rx_port: 54323,
                remote_tx_port: 54324,
                remote_key: [0u8; 30],
                payload_type: 121,
                local_ssrc: 1_234_568_000,
                video_quality: None,
            })
            .await;
        tick().await;
        let (ep_set, vport_set) = {
            let m = media_u.borrow();
            (m.audio_endpoint.is_some(), m.video_tx_port.is_some())
        };
        if ep_set || vport_set {
            failures.push(format!(
                    "R20.1c: SrtpAudioReady/SrtpVideoReady activated SRTP media while on Lobby (audio_ep={ep_set}, video_port={vport_set})"
                ));
        }
        leave_btn_u.emit_clicked();
        tick().await;
    }

    // R20.2: Stale queued WebRtcMediaReady / WebRtcMediaFailed from an older webrtc_start_gen
    // must be rejected even while staying on "meeting" (e.g. after SwitchToBreakoutRoom teardown).
    if crate::test_harness::ux_should_run("R20.2") {
        *ran_cases += 1;
        let _ = ui_tx_u
            .send(UiMsg::Conference(ConferenceEvent::StateChanged(
                ConferenceState::Connected,
            )))
            .await;
        tick().await;
        let old_ws_gen = webrtc_start_gen_u.load(std::sync::atomic::Ordering::SeqCst);
        let _ = ui_tx_u
            .send(UiMsg::SwitchToBreakoutRoom {
                room_name: "Breakout R20".into(),
                join_url: "http://127.0.0.1:9/b/br-r20".into(),
            })
            .await;
        tick().await;
        // Deliver a stale WebRtcMediaReady from old_ws_gen -> must be closed without setting webrtc_media_started
        let (outbound_tx, _outbound_rx) = tokio::sync::mpsc::channel(4);
        let (_inbound_tx, inbound_rx) = tokio::sync::broadcast::channel(4);
        let (_speakers_tx, speakers_rx) = tokio::sync::broadcast::channel(4);
        let (cmd_tx, mut cmd_rx) = tokio::sync::mpsc::channel(8);
        let (_codec_tx, negotiated_video_codec) =
            tokio::sync::watch::channel(conflux_media::VideoCodec::Vp8);
        let (_sim_tx, negotiated_simulcast_rids) =
            tokio::sync::watch::channel(Vec::<String>::new());
        let stale_bridge = conflux_core::ConferenceMediaBridge {
            outbound_tx,
            inbound_rx,
            speakers_rx,
            cmd_tx,
            keyframe_requested: Arc::new(std::sync::atomic::AtomicBool::new(false)),
            screen_keyframe_requested: Arc::new(std::sync::atomic::AtomicBool::new(false)),
            quality: Arc::new(conflux_media::AdaptiveVideoQuality::new(
                conflux_media::AdaptiveBitrateConfig::webrtc_camera(),
            )),
            screen_quality: None,
            sfu_subscribed_simulcast_mask: Arc::new(std::sync::atomic::AtomicU8::new(
                conflux_media::SIMULCAST_MASK_ALL,
            )),
            negotiated_video_codec,
            negotiated_simulcast_rids,
            screen_audio_mode: conflux_core::ScreenAudioMode::DedicatedTrack,
            screenshare_fps: 15,
            e2ee: None,
        };
        let _ = ui_tx_u
            .send(UiMsg::WebRtcMediaReady {
                start_gen: old_ws_gen,
                bridge: stale_bridge,
            })
            .await;
        // Deliver a stale WebRtcMediaFailed from old_ws_gen -> must NOT clobber active breakout with "Media error"
        let _ = ui_tx_u
            .send(UiMsg::WebRtcMediaFailed {
                start_gen: old_ws_gen,
            })
            .await;
        tick().await;
        let mut closed_stale = false;
        while let Ok(cmd) = cmd_rx.try_recv() {
            if matches!(cmd, conflux_core::WebRtcMediaCommand::Close) {
                closed_stale = true;
            }
        }
        let pill_after_stale_fail = status_badge_u.text().to_string();
        let (since_after_stale_fail, cmd_tx_installed) = {
            let m = media_u.borrow();
            (m.connected_since.is_some(), m.webrtc_cmd_tx.is_some())
        };
        if !closed_stale
            || cmd_tx_installed
            || pill_after_stale_fail == "Media error"
            || !since_after_stale_fail
        {
            failures.push(format!(
                    "R20.2: stale WebRtcMediaReady/Failed clobbered active meeting/breakout (closed={closed_stale}, cmd_tx={cmd_tx_installed}, pill={pill_after_stale_fail:?}, connected_since={since_after_stale_fail})"
                ));
        }
        leave_btn_u.emit_clicked();
        tick().await;
    }

    // R20.4: Auto-hidden floating call dock (`controls_wrap`) must reappear when entering a new meeting
    if crate::test_harness::ux_should_run("R20.4") {
        *ran_cases += 1;
        let _ = ui_tx_u
            .send(UiMsg::Conference(ConferenceEvent::StateChanged(
                ConferenceState::Connected,
            )))
            .await;
        tick().await;
        // Simulate 4s pointer-inactivity auto-hide in Meeting #1
        controls_wrap_u.set_visible(false);
        // Exit Meeting #1 cleanly (server-ended or Ctrl+Shift+Q)
        let _ = ui_tx_u
            .send(UiMsg::Conference(ConferenceEvent::StateChanged(
                ConferenceState::Left,
            )))
            .await;
        tick().await;
        // Enter Meeting #2 -> bottom control dock MUST be visible again!
        let _ = ui_tx_u
            .send(UiMsg::Conference(ConferenceEvent::StateChanged(
                ConferenceState::Connected,
            )))
            .await;
        tick().await;
        if !controls_wrap_u.is_visible() {
            failures.push(
                "R20.4: auto-hidden controls_wrap remained invisible when entering Meeting #2"
                    .to_string(),
            );
        }
        controls_wrap_u.set_visible(true);
        leave_btn_u.emit_clicked();
        tick().await;
    }
}
