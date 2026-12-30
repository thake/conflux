#![allow(unused_variables, unused_imports)]
use super::*;

pub(super) async fn run_rounds_10_16(
    h: &TestHarnessHandles,
    failures: &mut Vec<String>,
    ran_cases: &mut usize,
) {
    let ui_tx_u = h.ui_tx.clone();
    let media_u = Rc::clone(&h.media);
    let stack_u = h.stack.clone();
    let leave_btn_u = h.leave_btn.clone();
    let e2ee_badge_u = h.e2ee_badge.clone();
    let test_vid_btn_u = h.test_video_btn.clone();
    let test_vid_prev_u = h.test_video_preview.clone();
    let video_pic_u = h.video_picture.clone();
    let in_br_u = Arc::clone(&h.in_breakout_mode);
    let active_backend_u = Arc::clone(&h.active_backend);
    let rt_u = Arc::clone(&h.rt);
    let webrtc_start_gen_u = Arc::clone(&h.webrtc_start_gen);
    let test_mic_btn_u = h.test_mic_btn.clone();
    let mic_level_bar_u = h.mic_level_bar.clone();
    let parked_main_u = Arc::clone(&h.parked_main_backend);
    let status_badge_u = h.status_badge.clone();
    let breakout_banner_u = h.breakout_active_banner.clone();
    let breakout_lbl_u = h.breakout_active_label.clone();
    let tick = || async {
        glib::timeout_future(std::time::Duration::from_millis(60)).await;
    };
    // ROUND 10 UX REGRESSION TESTS (R10.2, R10.3)
    // =========================================================================

    // R10.2: Leaving while UiMsg::ReturnToMainRoom is in-flight must not leak parked main_backend or flash Media error on Green Room
    if crate::test_harness::ux_should_run("R10.2") {
        *ran_cases += 1;
        struct SlowFailingMainBackend {
            left_called: Arc<std::sync::atomic::AtomicBool>,
            media_entered: Arc<std::sync::atomic::AtomicBool>,
            media_gate: Arc<tokio::sync::Notify>,
            ev_tx: tokio::sync::broadcast::Sender<ConferenceEvent>,
        }
        impl conflux_core::MeetingBackend for SlowFailingMainBackend {
            fn protocol_id(&self) -> &'static str {
                "bbb"
            }
            fn display_name(&self) -> &'static str {
                "BigBlueButton (Test)"
            }
            fn capabilities(&self) -> conflux_core::Capabilities {
                conflux_core::Capabilities::default()
            }
            fn subscribe(&self) -> tokio::sync::broadcast::Receiver<ConferenceEvent> {
                self.ev_tx.subscribe()
            }
            fn probe<'life0, 'life1, 'async_trait>(
                &'life0 self,
                _raw_url: &'life1 str,
            ) -> std::pin::Pin<
                Box<
                    dyn std::future::Future<
                            Output = conflux_core::CoreResult<conflux_core::BackendProbeReport>,
                        > + Send
                        + 'async_trait,
                >,
            >
            where
                'life0: 'async_trait,
                'life1: 'async_trait,
                Self: 'async_trait,
            {
                Box::pin(async { Err(conflux_core::CoreError::Protocol("unused".into())) })
            }
            fn join<'life0, 'life1, 'life2, 'async_trait>(
                &'life0 mut self,
                _raw_url: &'life1 str,
                _display_name: &'life2 str,
            ) -> std::pin::Pin<
                Box<
                    dyn std::future::Future<Output = conflux_core::CoreResult<()>>
                        + Send
                        + 'async_trait,
                >,
            >
            where
                'life0: 'async_trait,
                'life1: 'async_trait,
                'life2: 'async_trait,
                Self: 'async_trait,
            {
                Box::pin(async { Ok(()) })
            }
            fn leave<'life0, 'async_trait>(
                &'life0 mut self,
            ) -> std::pin::Pin<
                Box<
                    dyn std::future::Future<Output = conflux_core::CoreResult<()>>
                        + Send
                        + 'async_trait,
                >,
            >
            where
                'life0: 'async_trait,
                Self: 'async_trait,
            {
                self.left_called
                    .store(true, std::sync::atomic::Ordering::SeqCst);
                Box::pin(async { Ok(()) })
            }
            fn send_chat<'life0, 'life1, 'async_trait>(
                &'life0 self,
                _text: &'life1 str,
            ) -> std::pin::Pin<
                Box<
                    dyn std::future::Future<Output = conflux_core::CoreResult<()>>
                        + Send
                        + 'async_trait,
                >,
            >
            where
                'life0: 'async_trait,
                'life1: 'async_trait,
                Self: 'async_trait,
            {
                Box::pin(async { Ok(()) })
            }
            fn send_typing<'life0, 'async_trait>(
                &'life0 self,
            ) -> std::pin::Pin<
                Box<
                    dyn std::future::Future<Output = conflux_core::CoreResult<()>>
                        + Send
                        + 'async_trait,
                >,
            >
            where
                'life0: 'async_trait,
                Self: 'async_trait,
            {
                Box::pin(async { Ok(()) })
            }
            fn participants<'life0, 'async_trait>(
                &'life0 self,
            ) -> std::pin::Pin<
                Box<
                    dyn std::future::Future<Output = Vec<conflux_core::ConferenceParticipant>>
                        + Send
                        + 'async_trait,
                >,
            >
            where
                'life0: 'async_trait,
                Self: 'async_trait,
            {
                Box::pin(async {
                    vec![conflux_core::ConferenceParticipant {
                        id: "ghost-r10".into(),
                        display_name: "Ghost Alice".into(),
                        role: conflux_core::ConferenceRole::Attendee,
                        audio_muted: false,
                        video_active: false,
                        screen_sharing: false,
                        in_lobby: false,
                        hand_raised: false,
                        reaction_emoji: None,
                    }]
                })
            }
            fn start_webrtc_media<'life0, 'async_trait>(
                &'life0 self,
            ) -> std::pin::Pin<
                Box<
                    dyn std::future::Future<
                            Output = conflux_core::CoreResult<
                                Option<conflux_core::ConferenceMediaBridge>,
                            >,
                        > + Send
                        + 'async_trait,
                >,
            >
            where
                'life0: 'async_trait,
                Self: 'async_trait,
            {
                let entered = Arc::clone(&self.media_entered);
                let gate = Arc::clone(&self.media_gate);
                Box::pin(async move {
                    entered.store(true, std::sync::atomic::Ordering::SeqCst);
                    gate.notified().await;
                    Err(conflux_core::CoreError::Media(
                        "simulated media failure".into(),
                    ))
                })
            }
        }

        let left_called = Arc::new(std::sync::atomic::AtomicBool::new(false));
        let media_entered = Arc::new(std::sync::atomic::AtomicBool::new(false));
        let media_gate = Arc::new(tokio::sync::Notify::new());
        let left_chk = Arc::clone(&left_called);
        let entered_chk = Arc::clone(&media_entered);
        let gate_chk = Arc::clone(&media_gate);
        let parked_slot = Arc::clone(&parked_main_u);
        rt_u.block_on(async move {
            let (ev_tx, _) = tokio::sync::broadcast::channel(8);
            *parked_slot.write().await = Some(Box::new(SlowFailingMainBackend {
                left_called: left_chk,
                media_entered: entered_chk,
                media_gate: gate_chk,
                ev_tx,
            }));
        });
        stack_u.set_visible_child_name("meeting");
        let _ = ui_tx_u
            .send(UiMsg::Conference(ConferenceEvent::StateChanged(
                ConferenceState::Connected,
            )))
            .await;
        tick().await;
        in_br_u.store(true, std::sync::atomic::Ordering::SeqCst);
        let _ = ui_tx_u.send(UiMsg::ReturnToMainRoom).await;
        for _ in 0..300 {
            if media_entered.load(std::sync::atomic::Ordering::SeqCst) {
                break;
            }
            glib::timeout_future(std::time::Duration::from_millis(10)).await;
        }
        if !media_entered.load(std::sync::atomic::Ordering::SeqCst) {
            failures.push(
                "R10.2: ReturnToMainRoom never entered start_webrtc_media() before Leave".into(),
            );
        }
        // User clicks Leave while ReturnToMainRoom's start_webrtc_media() is deterministically blocked in flight
        leave_btn_u.emit_clicked();
        tick().await;
        media_gate.notify_waiters();
        for _ in 0..300 {
            let active_empty = {
                let slot = Arc::clone(&active_backend_u);
                rt_u.block_on(async move { slot.read().await.is_none() })
            };
            if left_called.load(std::sync::atomic::Ordering::SeqCst) && active_empty {
                break;
            }
            glib::timeout_future(std::time::Duration::from_millis(10)).await;
        }
        tick().await;

        let leaked_backend = {
            let slot = Arc::clone(&active_backend_u);
            rt_u.block_on(async move { slot.read().await.is_some() })
        };
        let left_was_called = left_called.load(std::sync::atomic::Ordering::SeqCst);
        let leaked_roster = !media_u.borrow().roster_participants.is_empty();
        let badge_txt = status_badge_u.text().to_string();
        if leaked_backend || !left_was_called || leaked_roster || badge_txt == "Media error" {
            failures.push(format!(
                    "R10.2: Leave during in-flight ReturnToMainRoom leaked state (active_backend={leaked_backend}, left_called={left_was_called}, roster_nonempty={leaked_roster}, badge={badge_txt:?})"
                ));
        }
        let slot_clean = Arc::clone(&active_backend_u);
        rt_u.block_on(async move {
            *slot_clean.write().await = None;
        });
    }

    // R10.3: Breakout transitions & wire_leave must reset Test Microphone button & mic_level_bar
    if crate::test_harness::ux_should_run("R10.3") {
        *ran_cases += 1;
        // R10.3a: ReturnToMainRoom resets test_mic_btn & mic_level_bar
        stack_u.set_visible_child_name("meeting");
        test_mic_btn_u.set_label(&tr("prejoin.mic_test_stop"));
        mic_level_bar_u.set_fraction(0.65);
        in_br_u.store(true, std::sync::atomic::Ordering::SeqCst);
        let _ = ui_tx_u.send(UiMsg::ReturnToMainRoom).await;
        tick().await;
        tick().await;
        if test_mic_btn_u.label().as_deref() != Some(tr("settings.test_mic").as_str())
            || mic_level_bar_u.fraction() > 0.01
        {
            failures.push(format!(
                    "R10.3a: ReturnToMainRoom left Settings Test Microphone stuck (label={:?}, frac={:.2})",
                    test_mic_btn_u.label(),
                    mic_level_bar_u.fraction()
                ));
        }
        in_br_u.store(false, std::sync::atomic::Ordering::SeqCst);

        // R10.3b: wire_leave resets mic_level_bar to 0.0 even when unmapped
        mic_level_bar_u.set_fraction(0.65);
        leave_btn_u.emit_clicked();
        tick().await;
        if mic_level_bar_u.fraction() > 0.01 {
            failures.push(format!(
                "R10.3b: wire_leave left Settings mic_level_bar frozen at {:.2}",
                mic_level_bar_u.fraction()
            ));
        }
    }

    // =========================================================================
    // ROUND 11 UX REGRESSION TESTS (R11.1, R11.2)
    // =========================================================================

    // R11.1: Queued UiMsg::SwitchToBreakoutRoom arriving after Leave must NOT show breakout banner on Green Room or leak in_breakout_mode
    if crate::test_harness::ux_should_run("R11.1") {
        *ran_cases += 1;
        leave_btn_u.emit_clicked();
        tick().await;
        let _ = ui_tx_u
            .send(UiMsg::SwitchToBreakoutRoom {
                room_name: "Stale Breakout".into(),
                join_url: "https://bbb.example.org/html5client/?sessionToken=stale".into(),
            })
            .await;
        tick().await;
        tick().await;
        let leaked_banner = breakout_banner_u.is_visible() || breakout_lbl_u.is_visible();
        let leaked_name = media_u.borrow().breakout_active_name.is_some();
        let leaked_in_br = in_br_u.load(std::sync::atomic::Ordering::SeqCst);
        if leaked_banner || leaked_name || leaked_in_br {
            failures.push(format!(
                    "R11.1: Stale SwitchToBreakoutRoom after Leave corrupted Green Room (banner={leaked_banner}, name={leaked_name}, in_br={leaked_in_br})"
                ));
        }
        breakout_banner_u.set_visible(false);
        media_u.borrow_mut().breakout_active_name = None;
        in_br_u.store(false, std::sync::atomic::Ordering::SeqCst);
    }

    // R11.2: Queued GalleryStreamLabeledAdded & RdpScreenFrameReady arriving after Leave must NOT pollute remote_tiles or video_picture
    if crate::test_harness::ux_should_run("R11.2") {
        *ran_cases += 1;
        leave_btn_u.emit_clicked();
        tick().await;
        let _tile_r112 = conflux_media::WebRtcVideoDecoderTile::start("VP8").ok();
        if let Some(ref tile) = _tile_r112 {
            let _ = ui_tx_u
                .send(UiMsg::GalleryStreamLabeledAdded {
                    ssrc: 9999,
                    sink: tile.sink_element().clone(),
                    mid: Some("mid_ghost".into()),
                    label: "Ghost Tile".into(),
                })
                .await;
        }
        let frame_slot = Arc::new(std::sync::Mutex::new(Some(
            conflux_media::NativeMediaFrame {
                width: 4,
                height: 4,
                rgba: vec![255u8; 64],
            },
        )));
        let pending_flag = Arc::new(std::sync::atomic::AtomicBool::new(true));
        let _ = ui_tx_u
            .send(UiMsg::NativeMedia(
                conflux_media::NativeMediaEvent::ScreenShareFrameReady {
                    slot: frame_slot,
                    pending: pending_flag,
                },
            ))
            .await;
        tick().await;
        tick().await;
        let leaked_tile = !media_u.borrow().remote_tiles.is_empty();
        let leaked_rdp = media_u.borrow().stage_content_active || video_pic_u.paintable().is_some();
        if leaked_tile || leaked_rdp {
            failures.push(format!(
                    "R11.2: Queued media frames after Leave leaked into Green Room (tiles={}, rdp={}, pic={})",
                    media_u.borrow().remote_tiles.len(),
                    media_u.borrow().stage_content_active,
                    video_pic_u.paintable().is_some()
                ));
        }
        media_u.borrow_mut().remote_tiles.clear();
        media_u.borrow_mut().stage_content_active = false;
        video_pic_u.set_paintable(None::<&gdk::Paintable>);
    }

    // =========================================================================
    // ROUND 12 UX REGRESSION TESTS (R12.1)
    // =========================================================================

    // R12.1: Stale UiMsg::ReturnToMainRoom arriving after Leave must NOT set webrtc_media_started or connected_since on Green Room
    if crate::test_harness::ux_should_run("R12.1") {
        *ran_cases += 1;
        leave_btn_u.emit_clicked();
        tick().await;
        in_br_u.store(true, std::sync::atomic::Ordering::SeqCst);
        let _ = ui_tx_u.send(UiMsg::ReturnToMainRoom).await;
        tick().await;
        tick().await;
        let leaked_started = media_u.borrow().webrtc_media_started;
        let leaked_since = media_u.borrow().connected_since.is_some();
        if leaked_started || leaked_since {
            failures.push(format!(
                    "R12.1: Stale ReturnToMainRoom after Leave corrupted Green Room (webrtc_media_started={leaked_started}, connected_since={leaked_since})"
                ));
        }
        media_u.borrow_mut().webrtc_media_started = false;
        media_u.borrow_mut().connected_since = None;
        in_br_u.store(false, std::sync::atomic::Ordering::SeqCst);
    }

    // =========================================================================
    // ROUND 13 UX REGRESSION TESTS (R13.1)
    // =========================================================================

    // R13.1: Host/server LocalAudioMuted(true) before WebRtcMediaReady must NOT be reverted to live unmuted
    if crate::test_harness::ux_should_run("R13.1") {
        *ran_cases += 1;
        stack_u.set_visible_child_name("meeting");
        {
            let mut m = media_u.borrow_mut();
            m.webrtc_mic = None;
            m.prejoin_join_muted = false;
            m.webrtc_mic_wanted_muted = false;
        }
        let _ = ui_tx_u
            .send(UiMsg::Conference(ConferenceEvent::LocalAudioMuted(true)))
            .await;
        tick().await;
        let (outbound_tx, _outbound_rx) = tokio::sync::mpsc::channel(8);
        let (_inbound_tx, inbound_rx) = tokio::sync::broadcast::channel(8);
        let (_speakers_tx, speakers_rx) = tokio::sync::broadcast::channel(8);
        let (cmd_tx, mut cmd_rx) = tokio::sync::mpsc::channel(16);
        let (_codec_tx, negotiated_video_codec) =
            tokio::sync::watch::channel(conflux_media::VideoCodec::Vp8);
        let (_rids_tx, negotiated_simulcast_rids) =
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
        let mut sent_unmute = false;
        while let Ok(cmd) = cmd_rx.try_recv() {
            if matches!(cmd, conflux_core::WebRtcMediaCommand::SetMicMuted(false)) {
                sent_unmute = true;
            }
        }
        let (wanted_muted, mic_live_unmuted) = {
            let m = media_u.borrow();
            (
                m.webrtc_mic_wanted_muted,
                m.webrtc_mic.as_ref().is_some_and(|w| !w.is_muted()),
            )
        };
        if !wanted_muted || mic_live_unmuted || sent_unmute {
            failures.push(format!(
                    "R13.1: WebRtcMediaReady overrode prior host mute LocalAudioMuted(true) (wanted_muted={wanted_muted}, mic_live_unmuted={mic_live_unmuted}, sent_unmute={sent_unmute})"
                ));
        }
        leave_btn_u.emit_clicked();
        tick().await;
    }

    // =========================================================================
    // ROUND 14 UX REGRESSION TESTS (R14.2)
    // =========================================================================

    // R14.2: ScreenShareStopped must stop BOTH screencast AND webrtc_screen_tx (no `||` short-circuit leak!)
    if crate::test_harness::ux_should_run("R14.2") {
        *ran_cases += 1;
        stack_u.set_visible_child_name("meeting");
        let (out_tx, _out_rx) = tokio::sync::mpsc::channel(8);
        let vtx = conflux_media::WebRtcVideoSender::start_with_kind(
            conflux_media::VideoSource::TestPattern,
            out_tx,
            conflux_media::webrtc::WebRtcMediaKind::ScreenVideo,
            None,
            None,
            320,
            240,
            10,
        )
        .ok();
        let sc = conflux_media::ScreenCastSession::synthetic_for_test(1280, 720);
        if let (Some(vtx), Some(sc)) = (vtx, sc) {
            {
                let mut m = media_u.borrow_mut();
                m.screencast = Some(sc);
                m.webrtc_screen_tx = Some(vtx);
            }
            let _ = ui_tx_u
                .send(UiMsg::Conference(ConferenceEvent::ScreenShareStopped {
                    presenter_id: String::new(),
                }))
                .await;
            tick().await;
            tick().await;
            let m = media_u.borrow();
            if m.screencast.is_some() || m.webrtc_screen_tx.is_some() {
                failures.push(format!(
                        "R14.2: ScreenShareStopped leaked live screen encoder due to || short-circuit (screencast={}, webrtc_screen_tx={})",
                        m.screencast.is_some(),
                        m.webrtc_screen_tx.is_some()
                    ));
            }
            drop(m);
            let mut m = media_u.borrow_mut();
            m.screencast = None;
            m.webrtc_screen_tx = None;
        } else {
            failures.push("R14.2: failed to initialize test screencast + WebRtcVideoSender".into());
        }
    }

    // =========================================================================
    // ROUND 15 UX REGRESSION TESTS (R15.3)
    // =========================================================================

    // R15.3: E2EE header badge must appear in Meeting, hide on Meeting -> InLobby, and reappear on InLobby -> Connected
    if crate::test_harness::ux_should_run("R15.3") {
        *ran_cases += 1;
        stack_u.set_visible_child_name("meeting");
        tick().await;
        let (outbound_tx, _outbound_rx) = tokio::sync::mpsc::channel(8);
        let (_inbound_tx, inbound_rx) = tokio::sync::broadcast::channel(8);
        let (_speakers_tx, speakers_rx) = tokio::sync::broadcast::channel(8);
        let (cmd_tx, _cmd_rx) = tokio::sync::mpsc::channel(8);
        let (_codec_tx, negotiated_video_codec) =
            tokio::sync::watch::channel(conflux_media::VideoCodec::Vp8);
        let (_rids_tx, negotiated_simulcast_rids) =
            tokio::sync::watch::channel(Vec::<String>::new());
        let cryptor =
            conflux_media::e2ee::FrameCryptor::from_passphrase("r15-secret", b"conflux-test-salt");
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
            e2ee: Some(cryptor),
        };
        let cur_ws_gen = webrtc_start_gen_u.load(std::sync::atomic::Ordering::SeqCst);
        let _ = ui_tx_u
            .send(UiMsg::WebRtcMediaReady {
                start_gen: cur_ws_gen,
                bridge,
            })
            .await;
        tick().await;
        if !e2ee_badge_u.is_visible() {
            failures
                .push("R15.3a: WebRtcMediaReady on Meeting screen did not show E2EE badge".into());
        }
        let _ = ui_tx_u
            .send(UiMsg::Conference(ConferenceEvent::StateChanged(
                ConferenceState::InLobby,
            )))
            .await;
        tick().await;
        if e2ee_badge_u.is_visible() {
            failures.push(
                "R15.3b: E2EE badge leaked onto Lobby screen after Meeting -> InLobby".into(),
            );
        }
        let _ = ui_tx_u
            .send(UiMsg::Conference(ConferenceEvent::StateChanged(
                ConferenceState::Connected,
            )))
            .await;
        tick().await;
        // Re-deliver fresh E2EE media bridge after Lobby re-admission (R19.1 tears down media in Lobby)
        let (outbound_tx2, _outbound_rx2) = tokio::sync::mpsc::channel(8);
        let (_inbound_tx2, inbound_rx2) = tokio::sync::broadcast::channel(8);
        let (_speakers_tx2, speakers_rx2) = tokio::sync::broadcast::channel(8);
        let (cmd_tx2, _cmd_rx2) = tokio::sync::mpsc::channel(8);
        let (_codec_tx2, negotiated_video_codec2) =
            tokio::sync::watch::channel(conflux_media::VideoCodec::Vp8);
        let (_rids_tx2, negotiated_simulcast_rids2) =
            tokio::sync::watch::channel(Vec::<String>::new());
        let bridge2 = conflux_core::ConferenceMediaBridge {
            outbound_tx: outbound_tx2,
            inbound_rx: inbound_rx2,
            speakers_rx: speakers_rx2,
            cmd_tx: cmd_tx2,
            keyframe_requested: Arc::new(std::sync::atomic::AtomicBool::new(false)),
            screen_keyframe_requested: Arc::new(std::sync::atomic::AtomicBool::new(false)),
            quality: Arc::new(conflux_media::AdaptiveVideoQuality::new(
                conflux_media::AdaptiveBitrateConfig::webrtc_camera(),
            )),
            screen_quality: None,
            sfu_subscribed_simulcast_mask: Arc::new(std::sync::atomic::AtomicU8::new(
                conflux_media::SIMULCAST_MASK_ALL,
            )),
            negotiated_video_codec: negotiated_video_codec2,
            negotiated_simulcast_rids: negotiated_simulcast_rids2,
            screen_audio_mode: conflux_core::ScreenAudioMode::DedicatedTrack,
            screenshare_fps: 15,
            e2ee: Some(conflux_media::e2ee::FrameCryptor::from_passphrase(
                "r15-secret",
                b"conflux-test-salt",
            )),
        };
        let cur_ws_gen2 = webrtc_start_gen_u.load(std::sync::atomic::Ordering::SeqCst);
        let _ = ui_tx_u
            .send(UiMsg::WebRtcMediaReady {
                start_gen: cur_ws_gen2,
                bridge: bridge2,
            })
            .await;
        tick().await;
        if !e2ee_badge_u.is_visible() {
            failures.push(
                "R15.3c: E2EE badge permanently disappeared after Meeting -> InLobby -> Connected"
                    .into(),
            );
        }
        leave_btn_u.emit_clicked();
        tick().await;
    }

    // =========================================================================
    // ROUND 16 UX REGRESSION TESTS (R16.3, R16.4)
    // =========================================================================

    // R16.3: Server-initiated exit (cleanup_session_on_exit) must stop settings_test_video & restore default_layout
    if crate::test_harness::ux_should_run("R16.3") {
        *ran_cases += 1;
        stack_u.set_visible_child_name("meeting");
        {
            let mut m = media_u.borrow_mut();
            m.settings.default_layout = "speaker".to_string();
            m.layout_mode = LayoutMode::Focus;
        }
        test_vid_btn_u.emit_clicked();
        tick().await;
        let _ = ui_tx_u
            .send(UiMsg::Conference(ConferenceEvent::StateChanged(
                ConferenceState::Failed("Removed by server".into()),
            )))
            .await;
        tick().await;
        tick().await;
        let (test_vid_still_on, layout_now) = {
            let m = media_u.borrow();
            (m.settings_test_video.is_some(), m.layout_mode)
        };
        if test_vid_still_on
            || test_vid_prev_u.is_visible()
            || test_vid_btn_u.label().as_deref() != Some(tr("settings.test_video").as_str())
        {
            failures.push(format!(
                    "R16.3a: cleanup_session_on_exit leaked settings_test_video / stale Test Video UI (active={test_vid_still_on}, vis={}, lbl={:?})",
                    test_vid_prev_u.is_visible(),
                    test_vid_btn_u.label()
                ));
        }
        if layout_now != LayoutMode::Speaker {
            failures.push(format!(
                    "R16.3b: cleanup_session_on_exit did not restore default_layout=speaker (got {layout_now:?})"
                ));
        }
        // Clean up in case RED test leaked it
        media_u.borrow_mut().settings_test_video = None;
        test_vid_prev_u.set_visible(false);
        test_vid_btn_u.set_label(&tr("settings.test_video"));
    }

    // R16.4: 1s E2EE key-mismatch timer must NOT leak e2ee_badge onto Lobby or burn toast before entering Meeting
    if crate::test_harness::ux_should_run("R16.4") {
        *ran_cases += 1;
        stack_u.set_visible_child_name("lobby");
        tick().await;
        let cryptor = conflux_media::e2ee::FrameCryptor::from_passphrase(
            "r16-wrong-passphrase",
            b"conflux-test-salt",
        );
        for _ in 0..12 {
            let _ = cryptor.decrypt_frame(
                conflux_media::e2ee::E2eeMediaCodec::Opus,
                &[
                    0x01, 0x02, 0x03, 0x04, 0x05, 0x06, 0x07, 0x08, 0x09, 0x0a, 0x0b, 0x0c,
                ],
            );
        }
        {
            let mut m = media_u.borrow_mut();
            m.webrtc_e2ee = Some(cryptor);
            m.e2ee_mismatch_warned = false;
        }
        glib::timeout_future(std::time::Duration::from_millis(1200)).await;
        let lobby_badge_vis = e2ee_badge_u.is_visible();
        let lobby_warned = media_u.borrow().e2ee_mismatch_warned;
        if lobby_badge_vis || lobby_warned {
            failures.push(format!(
                    "R16.4a: 1s E2EE mismatch timer leaked onto Lobby (badge_vis={lobby_badge_vis}, warned={lobby_warned})"
                ));
        }
        // Now enter Meeting -> mismatch badge & warned flag must fire within next 1s tick
        stack_u.set_visible_child_name("meeting");
        glib::timeout_future(std::time::Duration::from_millis(1200)).await;
        if !e2ee_badge_u.is_visible() || !media_u.borrow().e2ee_mismatch_warned {
            failures.push(format!(
                    "R16.4b: E2EE mismatch warning failed to fire after entering Meeting (badge_vis={}, warned={})",
                    e2ee_badge_u.is_visible(),
                    media_u.borrow().e2ee_mismatch_warned
                ));
        }
        leave_btn_u.emit_clicked();
        tick().await;
    }
}
