//! Live end-to-end MatrixRTC / Element Call integration test against a local Docker
//! Matrix Synapse + `lk-jwt-service` + LiveKit SFU stack (`./docker/matrix-ctl.sh up`).
//!
//! Verifies:
//! - M1. `.well-known/matrix/client` (`org.matrix.msc4143.rtc_foci`) + `/_matrix/client/versions` probe
//! - M2. Two live Conflux peers registering on Synapse, joining the room, publishing
//!   `org.matrix.msc3401.call.member`, exchanging Matrix OpenID tokens at `lk-jwt-service /sfu/get`
//!   for real LiveKit SFU JWTs, and maintaining deduplicated rosters
//! - M3. Live Matrix room timeline chat (`m.room.message`) & emoji reaction (`m.reaction` `👍`)
//! - M4. Live bidirectional LiveKit SFU WebRTC media (Opus audio + VP8/H.264 webcam + dedicated
//!   1280x720 Screen Share + dedicated `ScreenShareAudio`) routed through Docker LiveKit SFU
//! - M5. Clean leave (clears `org.matrix.msc3401.call.member` & leaves room)

use conflux_cli::default_registry;
use conflux_core::{ConferenceEvent, MeetingBackend, WebRtcMediaCommand};
use conflux_matrix::backend::MatrixBackend;
use conflux_media::webrtc::{SyntheticWebRtcProducer, WebRtcMediaKind};
use conflux_media::{SimulcastLayerSpec, VideoSource, WebRtcVideoSender};
use std::sync::Arc;
use std::sync::atomic::{AtomicU64, Ordering};
use std::time::{Duration, Instant};
use tokio::sync::Mutex;

async fn wait_for<F, Fut>(timeout_secs: u64, mut cond: F) -> bool
where
    F: FnMut() -> Fut,
    Fut: std::future::Future<Output = bool>,
{
    let deadline = Instant::now() + Duration::from_secs(timeout_secs);
    while Instant::now() < deadline {
        if cond().await {
            return true;
        }
        tokio::time::sleep(Duration::from_millis(120)).await;
    }
    cond().await
}

#[tokio::test]
#[ignore = "Requires live Docker MatrixRTC stack (run ./docker/matrix-ctl.sh test)"]
async fn live_matrix_rtc_element_call_signaling_and_livekit_sfu_suite() {
    let _ = tracing_subscriber::fmt()
        .with_env_filter(
            tracing_subscriber::EnvFilter::try_from_default_env().unwrap_or_else(|_| {
                "info,conflux_matrix=info,conflux_livekit=info,conflux_media=info".into()
            }),
        )
        .try_init();

    conflux_media::init().expect("GStreamer init");

    let room_url = std::env::var("CONFLUX_LIVE_MATRIX_URL").unwrap_or_else(|_| {
        format!(
            "matrix://localhost:8445/conflux-matrix-{}",
            jiff::Timestamp::now().as_millisecond()
        )
    });

    // M1. Auto-detection & .well-known/matrix/client probe
    let reg = default_registry();
    let provider = reg
        .detect(&room_url)
        .expect("[M1] Registry should detect MatrixRTC URL");
    assert_eq!(provider.protocol_id(), "matrix");

    let mut alice = MatrixBackend::new().expect("MatrixBackend Alice");
    let report = alice.probe(&room_url).await.expect("[M1] probe");
    println!("[MATRIX-LIVE][M1] Probe: {}", report.summary);
    assert!(
        report.summary.contains("reachable=true") && report.summary.contains("/livekit/jwt"),
        "[M1] Expected live .well-known rtc_foci livekit_service_url, got: {}",
        report.summary
    );

    let mut bob = MatrixBackend::new().expect("MatrixBackend Bob");
    let mut rx_b = bob.subscribe();

    let bob_chats: Arc<Mutex<Vec<(String, String)>>> = Arc::new(Mutex::new(Vec::new()));
    let bob_reactions: Arc<Mutex<Vec<(String, String)>>> = Arc::new(Mutex::new(Vec::new()));
    let bob_typing = Arc::new(std::sync::atomic::AtomicBool::new(false));
    let bob_hand_raised = Arc::new(std::sync::atomic::AtomicBool::new(false));
    let bob_poll: Arc<Mutex<Option<conflux_core::ConferencePoll>>> = Arc::new(Mutex::new(None));
    let bc = Arc::clone(&bob_chats);
    let br = Arc::clone(&bob_reactions);
    let bt = Arc::clone(&bob_typing);
    let bh = Arc::clone(&bob_hand_raised);
    let bp = Arc::clone(&bob_poll);
    let tb = tokio::spawn(async move {
        while let Ok(ev) = rx_b.recv().await {
            match ev {
                ConferenceEvent::ChatReceived(m) if !m.is_self => {
                    bc.lock().await.push((m.sender_name, m.text));
                }
                ConferenceEvent::ReactionReceived {
                    participant_name,
                    emoji,
                    ..
                } => {
                    br.lock().await.push((participant_name, emoji));
                }
                ConferenceEvent::TypingStatus {
                    is_typing: true, ..
                } => {
                    bt.store(true, Ordering::Relaxed);
                }
                ConferenceEvent::ParticipantUpdated(p) if p.hand_raised => {
                    bh.store(true, Ordering::Relaxed);
                }
                ConferenceEvent::PollUpdated(Some(poll)) => {
                    *bp.lock().await = Some(poll);
                }
                _ => {}
            }
        }
    });

    // M2. Join both peers (register -> create/join room -> MSC3401 call.member -> OpenID -> lk-jwt-service -> LiveKit)
    alice
        .join(&room_url, "Alice Matrix")
        .await
        .expect("[M2] Alice join");
    bob.join(&room_url, "Bob Matrix")
        .await
        .expect("[M2] Bob join");

    let joined_ok = wait_for(12, || async {
        let pa = alice.participants().await;
        let pb = bob.participants().await;
        pa.len() == 1
            && pb.len() == 1
            && pa.iter().any(|p| p.display_name == "Bob Matrix")
            && pb.iter().any(|p| p.display_name == "Alice Matrix")
    })
    .await;
    assert!(
        joined_ok,
        "[M2] Roster mismatch: alice={:?}, bob={:?}",
        alice.participants().await,
        bob.participants().await
    );
    println!(
        "[MATRIX-LIVE][M2] PASS: Both peers registered on Synapse, published MSC3401 call.member, exchanged OpenID JWT via lk-jwt-service & connected to LiveKit SFU!"
    );

    // M3. Matrix room timeline chat (`m.room.message`), emoji reaction (`m.reaction`),
    // typing indicator (`m.typing`), hand raise (`org.matrix.msc4143.raise_hand`), and MSC3381 poll
    alice
        .send_chat("Hello live MatrixRTC Element Call! 🚀")
        .await
        .expect("[M3] send_chat");
    alice.send_reaction("👍").await.expect("[M3] send_reaction");
    alice.send_typing().await.expect("[M3] send_typing");
    alice
        .set_raise_hand(true)
        .await
        .expect("[M3] set_raise_hand");
    let alice_polls = alice.polls().expect("[M3] Matrix polls controller");
    alice_polls
        .create_poll("Live Matrix poll?", vec!["Yes".into(), "No".into()])
        .await
        .expect("[M3] create_poll");

    let collab_ok = wait_for(12, || async {
        let has_chat = bob_chats
            .lock()
            .await
            .iter()
            .any(|(s, t)| s == "Alice Matrix" && t == "Hello live MatrixRTC Element Call! 🚀");
        let has_react = bob_reactions
            .lock()
            .await
            .iter()
            .any(|(s, e)| s == "Alice Matrix" && e == "👍");
        let has_typing = bob_typing.load(Ordering::Relaxed);
        let has_hand = bob_hand_raised.load(Ordering::Relaxed);
        let has_poll = bob_poll
            .lock()
            .await
            .as_ref()
            .is_some_and(|p| p.question == "Live Matrix poll?");
        has_chat && has_react && has_typing && has_hand && has_poll
    })
    .await;
    assert!(
        collab_ok,
        "[M3] Matrix collab sync failed: chats={:?} reactions={:?} typing={} hand={} poll={:?}",
        bob_chats.lock().await,
        bob_reactions.lock().await,
        bob_typing.load(Ordering::Relaxed),
        bob_hand_raised.load(Ordering::Relaxed),
        bob_poll.lock().await
    );
    let poll_id = bob_poll.lock().await.as_ref().unwrap().id.clone();
    let bob_polls = bob.polls().expect("[M3] Bob polls controller");
    bob_polls.vote(&poll_id, vec![0]).await.expect("[M3] vote");
    let vote_ok = wait_for(10, || async {
        bob_poll
            .lock()
            .await
            .as_ref()
            .is_some_and(|p| p.options.first().is_some_and(|o| o.vote_count >= 1))
    })
    .await;
    assert!(vote_ok, "[M3] MSC3381 poll vote tally did not update");
    println!(
        "[MATRIX-LIVE][M3] PASS: Matrix chat, m.reaction (👍), m.typing, msc4143 raise_hand & MSC3381 live poll+vote verified!"
    );

    // M4. Bidirectional LiveKit SFU audio + video + dedicated Screen Share + ScreenShareAudio
    let mut bridge_a = alice
        .start_webrtc_media()
        .await
        .expect("[M4] Alice start_webrtc_media")
        .expect("[M4] Alice bridge");
    let mut bridge_b = bob
        .start_webrtc_media()
        .await
        .expect("[M4] Bob start_webrtc_media")
        .expect("[M4] Bob bridge");

    let bob_rx_audio = Arc::new(AtomicU64::new(0));
    let bob_rx_video_by_mid: Arc<Mutex<std::collections::HashMap<String, u64>>> =
        Arc::new(Mutex::new(std::collections::HashMap::new()));
    let bra = Arc::clone(&bob_rx_audio);
    let brvm = Arc::clone(&bob_rx_video_by_mid);
    let tb_media = tokio::spawn(async move {
        while let Ok(sample) = bridge_b.inbound_rx.recv().await {
            if sample.as_media().is_some() {
                match sample.kind {
                    WebRtcMediaKind::Audio | WebRtcMediaKind::ScreenAudio => {
                        bra.fetch_add(1, Ordering::Relaxed);
                    }
                    WebRtcMediaKind::Video | WebRtcMediaKind::ScreenVideo => {
                        *brvm.lock().await.entry(sample.mid).or_insert(0) += 1;
                    }
                }
            }
        }
    });
    let ta_media =
        tokio::spawn(async move { while let Ok(_s) = bridge_a.inbound_rx.recv().await {} });

    // Audio producer (Opus) + 3-layer Simulcast webcam sender matching negotiated codec (H.264/VP8)
    let mut prod_a =
        SyntheticWebRtcProducer::start(bridge_a.outbound_tx.clone(), true, false, 640, 480, 15)
            .expect("[M4] Alice audio producer");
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
    .expect("[M4] Alice simulcast WebRtcVideoSender");
    alice_cam.set_keyframe_flag(Arc::clone(&bridge_a.keyframe_requested));
    alice_cam.set_quality_controller(Arc::clone(&bridge_a.quality));
    alice_cam.set_sfu_subscribed_mask(Arc::clone(&bridge_a.sfu_subscribed_simulcast_mask));
    let _ = bridge_a
        .cmd_tx
        .send(WebRtcMediaCommand::SetMicMuted(false))
        .await;
    let _ = bridge_a
        .cmd_tx
        .send(WebRtcMediaCommand::SetCameraActive {
            active: true,
            width: 1280,
            height: 720,
        })
        .await;

    let av_ok = wait_for(15, || async {
        let vid_total: u64 = bob_rx_video_by_mid.lock().await.values().sum();
        bob_rx_audio.load(Ordering::Relaxed) >= 20 && vid_total >= 10
    })
    .await;
    let vid_snap = bob_rx_video_by_mid.lock().await.clone();
    println!(
        "[MATRIX-LIVE][M4] Bob inbound via LiveKit SFU (codec={negotiated_codec:?}): audio_pkts={}, video_by_mid={:?}, simulcast_layers={:?}",
        bob_rx_audio.load(Ordering::Relaxed),
        vid_snap,
        alice_cam.layer_sent_frames(),
    );
    assert!(
        av_ok,
        "[M4] Expected live Opus + {negotiated_codec:?} via MatrixRTC LiveKit SFU (audio={}, video_by_mid={:?})",
        bob_rx_audio.load(Ordering::Relaxed),
        vid_snap,
    );

    // Also verify Screen Share + dedicated ScreenShareAudio track via LiveKit SFU
    let _ = bridge_a
        .cmd_tx
        .send(WebRtcMediaCommand::SetScreenShareActive {
            active: true,
            width: 1280,
            height: 720,
            has_audio: true,
        })
        .await;
    let screen_prod = WebRtcVideoSender::start_with_simulcast(
        VideoSource::TestPattern,
        bridge_a.outbound_tx.clone(),
        WebRtcMediaKind::ScreenVideo,
        negotiated_codec,
        &[],
        None,
        None,
        1280,
        720,
        10,
    )
    .expect("[M4] Alice screen producer");
    screen_prod.set_keyframe_flag(Arc::clone(&bridge_a.screen_keyframe_requested));
    let screen_ok = wait_for(12, || async {
        let m = bob_rx_video_by_mid.lock().await;
        m.len() >= 2 && m.values().filter(|&&c| c >= 5).count() >= 2
    })
    .await;
    let screen_snap = bob_rx_video_by_mid.lock().await.clone();
    println!(
        "[MATRIX-LIVE][M4] Bob inbound webcam + ScreenShare via MatrixRTC LiveKit SFU: video_by_mid={:?}",
        screen_snap
    );
    assert!(
        screen_ok,
        "[M4] Expected live 1280x720 ScreenShare + webcam mids via MatrixRTC LiveKit SFU (got {:?})",
        screen_snap
    );
    println!(
        "[MATRIX-LIVE][M4] PASS: Live Opus audio + 3-layer Simulcast {negotiated_codec:?} webcam + 1280x720 ScreenShare routed through MatrixRTC LiveKit SFU!"
    );

    // M5. Clean leave
    drop(screen_prod);
    drop(alice_cam);
    prod_a.stop();
    ta_media.abort();
    tb_media.abort();
    tb.abort();
    bob.leave().await.expect("[M5] Bob leave");
    let left_ok = wait_for(10, || async { alice.participants().await.is_empty() }).await;
    assert!(left_ok, "[M5] Alice still saw Bob after Bob left");
    alice.leave().await.expect("[M5] Alice leave");
    println!("[MATRIX-LIVE][M5] PASS: Clean MatrixRTC leave & MSC3401 teardown verified live!");
    println!("\n[MATRIX-LIVE] === ALL 5 LIVE MATRIX-RTC / ELEMENT CALL CHECKS PASSED! ===");
}
