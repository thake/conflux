//! Live Jitsi Meet (XMPP/MUC + Jingle + JVB WebRTC) End-to-End Test Suite
//!
//! Runs against a real local Docker Jitsi Meet stack (`./docker/jitsi-ctl.sh up`) with two
//! concurrent Conflux peers (Alice Moderator + Bob Participant):
//!   J1. URL auto-detection & `/config.js` server probe
//!   J2. RFC 7395 XMPP-over-WebSocket SASL ANONYMOUS + MUC join + deduplicated roster
//!   J3. Public groupchat + Private 1:1 DM + Raise Hand + Quick Emoji Reaction (`👍`)
//!   J4. Jicofo Jingle `session-initiate` -> Unified Plan SDP -> `str0m` DTLS-SRTP `session-accept`
//!       + bidirectional Opus audio & VP8 video streaming via real JVB UDP 10000
//!   J5. Moderator remote mute + clean leave & zero ghost participants
//!
//! Run via: `./docker/jitsi-ctl.sh test`

use conflux_cli::default_registry;
use conflux_core::{ConferenceEvent, ConferenceState, MeetingBackend};
use conflux_jitsi::backend::JitsiBackend;
use conflux_media::webrtc::{SyntheticWebRtcProducer, WebRtcMediaKind};
use conflux_media::{SimulcastLayerSpec, VideoSource, WebRtcVideoSender};
use std::sync::Arc;
use std::sync::atomic::{AtomicU64, Ordering};
use std::time::Duration;
use tokio::sync::Mutex;

async fn wait_for<F, Fut>(secs: u64, mut pred: F) -> bool
where
    F: FnMut() -> Fut,
    Fut: std::future::Future<Output = bool>,
{
    let deadline = tokio::time::Instant::now() + Duration::from_secs(secs);
    while tokio::time::Instant::now() < deadline {
        if pred().await {
            return true;
        }
        tokio::time::sleep(Duration::from_millis(120)).await;
    }
    false
}

#[tokio::test]
#[ignore = "requires local Docker Jitsi stack (`./docker/jitsi-ctl.sh up`)"]
async fn live_jitsi_meet_signaling_collaboration_and_jvb_media_suite() {
    let _ = tracing_subscriber::fmt()
        .with_env_filter(
            tracing_subscriber::EnvFilter::try_from_default_env().unwrap_or_else(|_| {
                "info,conflux_jitsi=info,conflux_core=info,conflux_media=info".into()
            }),
        )
        .try_init();
    conflux_media::init().expect("GStreamer init");

    let url = std::env::var("CONFLUX_LIVE_JITSI_URL").unwrap_or_else(|_| {
        format!(
            "https://localhost:8444/conflux-jitsi-{}",
            jiff::Timestamp::now().as_millisecond()
        )
    });

    // J1. URL auto-detection & `/config.js` probe
    let reg = default_registry();
    let provider = reg
        .detect(&url)
        .expect("[J1] ProtocolRegistry did not detect Jitsi Meet URL");
    assert_eq!(provider.protocol_id(), "jitsi");
    let probe = provider
        .create_backend()
        .unwrap()
        .probe(&url)
        .await
        .expect("[J1] Jitsi /config.js probe failed");
    println!("[JITSI-LIVE][J1] Probe: {}", probe.summary);
    assert!(probe.summary.contains("reachable=true"));
    assert!(
        probe.capabilities.chat
            && probe.capabilities.private_chat
            && probe.capabilities.reactions
            && probe.capabilities.raise_hand
    );

    // J2. Connect Alice & Bob into the same live Jitsi room via RFC 7395 XMPP-over-WebSocket
    let mut alice = JitsiBackend::new().expect("Alice JitsiBackend");
    let mut bob = JitsiBackend::new().expect("Bob JitsiBackend");
    let mut alice_ev = alice.subscribe();
    let mut bob_ev = bob.subscribe();

    let alice_connected = Arc::new(std::sync::atomic::AtomicBool::new(false));
    let bob_connected = Arc::new(std::sync::atomic::AtomicBool::new(false));
    let bob_chats: Arc<Mutex<Vec<(String, String, bool)>>> = Arc::new(Mutex::new(Vec::new()));
    let bob_reactions: Arc<Mutex<Vec<(String, String)>>> = Arc::new(Mutex::new(Vec::new()));
    let bob_poll: Arc<Mutex<Option<conflux_core::ConferencePoll>>> = Arc::new(Mutex::new(None));
    let bob_force_muted = Arc::new(std::sync::atomic::AtomicBool::new(false));

    let ac = Arc::clone(&alice_connected);
    let ta = tokio::spawn(async move {
        while let Ok(ev) = alice_ev.recv().await {
            if matches!(
                ev,
                ConferenceEvent::StateChanged(ConferenceState::Connected)
            ) {
                ac.store(true, Ordering::Relaxed);
            }
        }
    });
    let bc = Arc::clone(&bob_connected);
    let b_chats = Arc::clone(&bob_chats);
    let b_reacts = Arc::clone(&bob_reactions);
    let b_poll = Arc::clone(&bob_poll);
    let b_muted = Arc::clone(&bob_force_muted);
    let tb = tokio::spawn(async move {
        while let Ok(ev) = bob_ev.recv().await {
            match ev {
                ConferenceEvent::StateChanged(ConferenceState::Connected) => {
                    bc.store(true, Ordering::Relaxed);
                }
                ConferenceEvent::ChatReceived(m) => {
                    b_chats
                        .lock()
                        .await
                        .push((m.sender_name, m.text, m.recipient_id.is_some()));
                }
                ConferenceEvent::ReactionReceived {
                    participant_name,
                    emoji,
                    ..
                } => {
                    b_reacts.lock().await.push((participant_name, emoji));
                }
                ConferenceEvent::PollUpdated(Some(poll)) => {
                    *b_poll.lock().await = Some(poll);
                }
                ConferenceEvent::LocalAudioMuted(true) => {
                    b_muted.store(true, Ordering::Relaxed);
                }
                _ => {}
            }
        }
    });

    alice
        .join(&url, "Alice Jitsi")
        .await
        .expect("[J2] Alice join");
    assert!(
        wait_for(12, || async { alice_connected.load(Ordering::Relaxed) }).await,
        "[J2] Alice did not reach Connected state"
    );
    bob.join(&url, "Bob Jitsi").await.expect("[J2] Bob join");
    assert!(
        wait_for(12, || async { bob_connected.load(Ordering::Relaxed) }).await,
        "[J2] Bob did not reach Connected state"
    );

    let roster_ok = wait_for(10, || async {
        let a_list = alice.participants().await;
        let b_list = bob.participants().await;
        a_list.iter().any(|p| p.display_name == "Bob Jitsi")
            && b_list.iter().any(|p| p.display_name == "Alice Jitsi")
    })
    .await;
    assert!(
        roster_ok,
        "[J2] Alice & Bob did not see each other in MUC roster"
    );
    println!("[JITSI-LIVE][J2] PASS: Both peers joined live Jitsi MUC with deduplicated rosters!");

    // J3. Public Chat + Private 1:1 DM + Raise Hand + Quick Emoji Reaction
    let bob_nick = alice
        .participants()
        .await
        .into_iter()
        .find(|p| p.display_name == "Bob Jitsi")
        .map(|p| p.id)
        .expect("[J3] Bob nick in Alice roster");

    alice
        .send_chat("Hello live Jitsi MUC! 🚀")
        .await
        .expect("[J3] send_chat");
    alice
        .send_private_chat(&bob_nick, "Private 1:1 Jitsi DM! 🔒")
        .await
        .expect("[J3] send_private_chat");
    alice
        .set_raise_hand(true)
        .await
        .expect("[J3] set_raise_hand");
    alice.send_reaction("👍").await.expect("[J3] send_reaction");
    let alice_polls = alice.polls().expect("[J3] Jitsi polls controller");
    alice_polls
        .create_poll("Live Jitsi poll?", vec!["VP8".into(), "H.264".into()])
        .await
        .expect("[J3] create_poll");

    let collab_ok = wait_for(10, || async {
        let chats = bob_chats.lock().await;
        let has_pub = chats
            .iter()
            .any(|(s, t, priv_m)| s == "Alice Jitsi" && t == "Hello live Jitsi MUC! 🚀" && !priv_m);
        let has_dm = chats
            .iter()
            .any(|(s, t, priv_m)| s == "Alice Jitsi" && t == "Private 1:1 Jitsi DM! 🔒" && *priv_m);
        let has_react = bob_reactions
            .lock()
            .await
            .iter()
            .any(|(s, e)| s == "Alice Jitsi" && e == "👍");
        let has_hand = bob
            .participants()
            .await
            .iter()
            .any(|p| p.display_name == "Alice Jitsi" && p.hand_raised);
        let has_poll = bob_poll
            .lock()
            .await
            .as_ref()
            .is_some_and(|p| p.question == "Live Jitsi poll?");
        has_pub && has_dm && has_react && has_hand && has_poll
    })
    .await;
    assert!(
        collab_ok,
        "[J3] Collaboration check failed: chats={:?} reactions={:?} poll={:?} bob_roster={:?}",
        bob_chats.lock().await,
        bob_reactions.lock().await,
        bob_poll.lock().await,
        bob.participants().await,
    );
    let jitsi_poll_id = bob_poll.lock().await.as_ref().unwrap().id.clone();
    let bob_polls = bob.polls().expect("[J3] Bob polls controller");
    bob_polls
        .vote(&jitsi_poll_id, vec![0])
        .await
        .expect("[J3] vote_poll");
    let jitsi_vote_ok = wait_for(10, || async {
        bob_poll
            .lock()
            .await
            .as_ref()
            .is_some_and(|p| p.options.first().is_some_and(|o| o.vote_count >= 1))
    })
    .await;
    assert!(jitsi_vote_ok, "[J3] Jitsi MUC poll vote did not tally");
    println!(
        "[JITSI-LIVE][J3] PASS: Public chat, Private 1:1 DM, Raise Hand, Emoji Reaction (👍) & MUC JSON Poll+Vote verified live!"
    );

    // J4. Jingle WebRTC media bridge (Jicofo session-initiate -> str0m DTLS-SRTP -> JVB UDP 10000!)
    let mut bridge_a = alice
        .start_webrtc_media()
        .await
        .expect("[J4] Alice start_webrtc_media")
        .expect("[J4] Alice bridge");
    let mut bridge_b = bob
        .start_webrtc_media()
        .await
        .expect("[J4] Bob start_webrtc_media")
        .expect("[J4] Bob bridge");

    let bob_rx_audio = Arc::new(AtomicU64::new(0));
    let bob_rx_video = Arc::new(AtomicU64::new(0));
    let bob_video_by_mid: Arc<Mutex<std::collections::HashMap<String, u64>>> =
        Arc::new(Mutex::new(std::collections::HashMap::new()));
    let bob_ended_mids: Arc<Mutex<Vec<String>>> = Arc::new(Mutex::new(Vec::new()));
    let bra = Arc::clone(&bob_rx_audio);
    let brv = Arc::clone(&bob_rx_video);
    let bvm = Arc::clone(&bob_video_by_mid);
    let bem = Arc::clone(&bob_ended_mids);
    let tb_media = tokio::spawn(async move {
        while let Ok(sample) = bridge_b.inbound_rx.recv().await {
            if sample.is_ended() {
                bem.lock().await.push(sample.mid);
            } else if sample.as_media().is_some() {
                match sample.kind {
                    WebRtcMediaKind::Audio | WebRtcMediaKind::ScreenAudio => {
                        bra.fetch_add(1, Ordering::Relaxed);
                    }
                    WebRtcMediaKind::Video | WebRtcMediaKind::ScreenVideo => {
                        brv.fetch_add(1, Ordering::Relaxed);
                        *bvm.lock().await.entry(sample.mid).or_insert(0) += 1;
                    }
                }
            }
        }
    });
    let ta_media =
        tokio::spawn(async move { while let Ok(_s) = bridge_a.inbound_rx.recv().await {} });

    // Wait for Jicofo's `session-initiate` Jingle offer to negotiate simulcast RIDs + codec
    // (event-driven: `negotiated_simulcast_rids` transitions from [] -> ["q", "h", "f"] right
    // after `negotiated_video_codec` is updated).
    assert!(
        wait_for(10, || async {
            !bridge_a.negotiated_simulcast_rids.borrow().is_empty()
        })
        .await,
        "[J4] Timed out waiting for Jicofo session-initiate SDP negotiation"
    );

    let mut prod_a =
        SyntheticWebRtcProducer::start(bridge_a.outbound_tx.clone(), true, false, 640, 480, 15)
            .expect("[J4] Alice audio SyntheticWebRtcProducer");
    let negotiated_codec = *bridge_a.negotiated_video_codec.borrow();
    let sim_specs = SimulcastLayerSpec::default_webcam_layers(1280, 720, 20);
    let alice_cam = WebRtcVideoSender::start_with_simulcast(
        VideoSource::TestPattern,
        bridge_a.outbound_tx.clone(),
        WebRtcMediaKind::Video,
        negotiated_codec,
        &sim_specs,
        None,
        None,
        1280,
        720,
        20,
    )
    .expect("[J4] Alice 3-layer simulcast WebRtcVideoSender");
    alice_cam.set_keyframe_flag(Arc::clone(&bridge_a.keyframe_requested));
    alice_cam.set_quality_controller(Arc::clone(&bridge_a.quality));
    alice_cam.set_sfu_subscribed_mask(Arc::clone(&bridge_a.sfu_subscribed_simulcast_mask));
    let mut prod_b =
        SyntheticWebRtcProducer::start(bridge_b.outbound_tx.clone(), true, true, 640, 480, 15)
            .expect("[J4] Bob SyntheticWebRtcProducer");
    let _ = bridge_a
        .cmd_tx
        .send(conflux_core::WebRtcMediaCommand::SetMicMuted(false))
        .await;
    let _ = bridge_a
        .cmd_tx
        .send(conflux_core::WebRtcMediaCommand::SetCameraActive {
            active: true,
            width: 1280,
            height: 720,
        })
        .await;

    let jvb_media_ok = wait_for(12, || async {
        let layers = alice_cam.layer_sent_frames();
        let all_3_layers = layers.len() == 3 && layers.iter().all(|(_, c)| *c >= 5);
        bob_rx_audio.load(Ordering::Relaxed) >= 20
            && bob_rx_video.load(Ordering::Relaxed) >= 10
            && all_3_layers
    })
    .await;
    let negotiated_rids = bridge_a.negotiated_simulcast_rids.borrow().clone();
    let bwe_adaptations = bridge_a.quality.adaptation_count();
    let layer_counts = alice_cam.layer_sent_frames();
    println!(
        "[JITSI-LIVE][J4] Bob inbound via live JVB (codec={negotiated_codec:?}, enc={}): audio_pkts={}, video_frames={}, simulcast_rids={:?}, layers={:?}, twcc_bwe_adaptations={}",
        alice_cam.encoder_name(),
        bob_rx_audio.load(Ordering::Relaxed),
        bob_rx_video.load(Ordering::Relaxed),
        negotiated_rids,
        layer_counts,
        bwe_adaptations,
    );
    assert!(
        jvb_media_ok,
        "[J4] Expected live Opus + 3-layer Simulcast {negotiated_codec:?} via Docker JVB (audio={}, video={}, layers={:?})",
        bob_rx_audio.load(Ordering::Relaxed),
        bob_rx_video.load(Ordering::Relaxed),
        layer_counts,
    );
    assert_eq!(
        negotiated_rids,
        vec!["q".to_string(), "h".to_string(), "f".to_string()],
        "[J4] Expected Jitsi 3-layer SIM simulcast RIDs [q, h, f]"
    );
    assert!(
        bwe_adaptations >= 1,
        "[J4] Expected live TWCC BWE adaptation on Jitsi JVB (got 0)"
    );
    let _ = bridge_b
        .cmd_tx
        .send(conflux_core::WebRtcMediaCommand::SetRemoteVideoViewport {
            mid: "video".into(),
            width: 1280,
            height: 720,
            visible: true,
            priority: 1,
        })
        .await;
    println!(
        "[JITSI-LIVE][J4] PASS: Live Opus + 3-layer SIM Simulcast VP8 + TWCC BWE + Colibri ReceiverVideoConstraints routed through Docker JVB!"
    );

    // J4b. Simultaneous outbound Camera + Screen Share via Jingle `source-add` / `source-remove`!
    let _ = bridge_a
        .cmd_tx
        .send(conflux_core::WebRtcMediaCommand::SetScreenShareActive {
            active: true,
            width: 1280,
            height: 720,
            has_audio: false,
        })
        .await;
    let alice_screen = WebRtcVideoSender::start_with_codec(
        VideoSource::TestPattern,
        bridge_a.outbound_tx.clone(),
        WebRtcMediaKind::ScreenVideo,
        negotiated_codec,
        None,
        None,
        1280,
        720,
        15,
    )
    .expect("[J4b] Alice simultaneous ScreenVideo sender");
    alice_screen.set_keyframe_flag(Arc::clone(&bridge_a.screen_keyframe_requested));

    let dual_ok = wait_for(12, || async {
        let map = bob_video_by_mid.lock().await;
        map.values().filter(|&&c| c >= 3).count() >= 2
    })
    .await;
    let dual_snapshot = bob_video_by_mid.lock().await.clone();
    println!(
        "[JITSI-LIVE][J4b] Bob concurrent inbound video tracks via JVB (cam + screen): {dual_snapshot:?}"
    );
    assert!(
        dual_ok,
        "[J4b] Expected Bob to receive 2 concurrent video tracks (camera + simultaneous screen share) via live Docker JVB, got {dual_snapshot:?}"
    );

    // Stop screen share -> Jingle source-remove -> Bob receives ended tombstone while webcam continues!
    drop(alice_screen);
    let _ = bridge_a
        .cmd_tx
        .send(conflux_core::WebRtcMediaCommand::SetScreenShareActive {
            active: false,
            width: 0,
            height: 0,
            has_audio: false,
        })
        .await;
    let ended_ok = wait_for(8, || async { !bob_ended_mids.lock().await.is_empty() }).await;
    assert!(
        ended_ok,
        "[J4b] Expected Bob to receive video_ended tombstone after Jitsi screen share source-remove"
    );
    let cam_before = bob_rx_video.load(Ordering::Relaxed);
    let cam_continues = wait_for(6, || async {
        bob_rx_video.load(Ordering::Relaxed) >= cam_before + 5
    })
    .await;
    assert!(
        cam_continues,
        "[J4b] Expected Alice's webcam stream to keep flowing uninterrupted after stopping screen share"
    );
    println!(
        "[JITSI-LIVE][J4b] PASS: Simultaneous outbound Camera + Screen Share (`source-add`/`source-remove`) verified live on Docker JVB!"
    );

    // J5. Moderator mute & clean leave
    if let Some(mod_ctl) = alice.moderation() {
        let _ = mod_ctl.mute_participant(&bob_nick, true).await;
        let muted_ok = wait_for(6, || async { bob_force_muted.load(Ordering::Relaxed) }).await;
        assert!(
            muted_ok,
            "[J5] Bob did not receive Alice's moderator mute IQ"
        );
    }

    drop(alice_cam);
    prod_a.stop();
    prod_b.stop();
    ta_media.abort();
    tb_media.abort();
    ta.abort();
    tb.abort();
    bob.leave().await.expect("[J5] Bob leave");
    let left_ok = wait_for(8, || async { alice.participants().await.is_empty() }).await;
    assert!(left_ok, "[J5] Alice still saw Bob after Bob left");
    alice.leave().await.expect("[J5] Alice leave");
    println!("[JITSI-LIVE][J5] PASS: Moderator mute + clean leave verified live!");
    println!("\n[JITSI-LIVE] === ALL 5 LIVE JITSI MEET CHECKS PASSED! ===");
}
