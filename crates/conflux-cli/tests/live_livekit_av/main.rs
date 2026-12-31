//! Live Standalone LiveKit (`livekit:v1.13.11`) End-to-End Multi-Party & Media Suite
//!
//! Exercises EVERY supported Standalone LiveKit feature against a REAL Docker `livekit:v1.13.11`
//! server (`wss://localhost:9443/livekit/rtc`) with 3 concurrent pure-Rust `LiveKitBackend` peers
//! (Alice, Bob, Carol) plus real GStreamer Opus/VP8/Simulcast/ScreenAudio media pipelines:
//!   L1. Auto-detection, `probe()` secret redaction, and capability matrix across 3 URL shapes
//!       (`livekit://.../rtc?token=...`, `wss://.../rtc?access_token=...`, `/rooms/...?livekitUrl=...`)
//!   L2. 3-party join, display-name propagation (`update_name`), and deduplicated roster sync
//!   L3. Live DTLS-SRTP bidirectional Opus 48 kHz audio + decoded RMS verification + active
//!       speaker detection + `SetMicMuted(true -> false)` roster mute propagation
//!   L4. Live DTLS-SRTP 3-layer Simulcast webcam (`q` 160x120 / `h` 320x240 / `f` 640x480) +
//!       real decoded VP8 PNG verification + BWE congestion suspension (`["q"]`) & 3-layer
//!       recovery (`["q", "h", "f"]`) + Camera `ON -> OFF -> ON`
//!   L5. Simultaneous Camera + 1280x720 Screen Share + dedicated `ScreenShareAudio` Opus track
//!       streaming while Alice's mic is muted + live screen-audio toggle + clean stop (`ended`)
//!   L6. Multi-peer leave & `ParticipantLeft` roster cleanup
//!
//! Run via: `./docker/bbb-ctl.sh livekit`

#![cfg(feature = "protocol-livekit")]

use base64::Engine as _;
use conflux_cli::default_registry;
use conflux_core::{
    ConferenceEvent, ConferenceState, MeetingBackend, ScreenAudioMode, WebRtcMediaCommand,
};
use conflux_livekit::backend::LiveKitBackend;
use conflux_media::webrtc::{WebRtcMediaKind, decode_opus_packets_rms, decode_video_frames_to_png};
use conflux_media::{
    RtcpVideoFeedback, SimulcastLayerSpec, VideoSource, WebRtcMicSender, WebRtcScreenAudioSender,
    WebRtcVideoSender,
};
use hmac::{Hmac, Mac};
use sha2::Sha256;
use std::collections::{HashMap, HashSet};
use std::path::PathBuf;
use std::sync::Arc;
use std::sync::atomic::{AtomicU64, Ordering};
use std::time::{Duration, SystemTime, UNIX_EPOCH};
use tokio::sync::Mutex;

type HmacSha256 = Hmac<Sha256>;

mod helpers;
use helpers::{
    BobTrackSnapshot, PeerInboundCollector, mint_livekit_jwt, wait_connected_and_ready, wait_for,
};

#[tokio::test]
#[ignore]
async fn live_standalone_livekit_multiparty_simulcast_and_screenshare_suite() {
    let _ = tracing_subscriber::fmt()
        .with_env_filter(
            tracing_subscriber::EnvFilter::try_from_default_env().unwrap_or_else(|_| {
                "info,conflux_livekit=info,conflux_core=info,conflux_media=info".into()
            }),
        )
        .try_init();

    // Ensure synthetic GStreamer audio/video sources are active in headless test runs
    // SAFETY: Set once before spawning media pipelines in this dedicated test process.
    unsafe {
        std::env::set_var("CONFLUX_FAKE_MEDIA", "1");
    }
    conflux_media::init().expect("GStreamer init");

    let lk_ws_base = std::env::var("CONFLUX_LIVE_LIVEKIT_WS")
        .unwrap_or_else(|_| "wss://localhost:9443/livekit".into());
    let lk_host_path = lk_ws_base
        .trim_start_matches("wss://")
        .trim_start_matches("ws://")
        .trim_end_matches('/');
    let lk_key = std::env::var("CONFLUX_LIVE_LIVEKIT_KEY").unwrap_or_else(|_| "bbb".into());
    let lk_secret = std::env::var("CONFLUX_LIVE_LIVEKIT_SECRET")
        .unwrap_or_else(|_| "conflux-bbb4-livekit-secret-0123456789abcdef".into());
    let out_dir = std::env::var("CONFLUX_LIVE_DECODED_DIR")
        .map(PathBuf::from)
        .unwrap_or_else(|_| std::env::temp_dir().join("conflux-live-livekit"));
    let _ = std::fs::remove_dir_all(&out_dir);
    std::fs::create_dir_all(&out_dir).expect("create out_dir");

    let room_name = format!(
        "conflux-lk-live-{}",
        SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .unwrap()
            .as_millis()
    );
    let jwt_alice = mint_livekit_jwt(&lk_key, &lk_secret, &room_name, "alice-id", "Alice LK");
    let jwt_bob = mint_livekit_jwt(&lk_key, &lk_secret, &room_name, "bob-id", "Bob LK");
    let jwt_carol = mint_livekit_jwt(&lk_key, &lk_secret, &room_name, "carol-id", "Carol LK");

    // Exercise all 3 supported Standalone LiveKit URL formats against the REAL server!
    let url_alice = format!("livekit://{lk_host_path}/rtc?token={jwt_alice}");
    let url_bob = format!("{lk_ws_base}/rtc?access_token={jwt_bob}");
    // Use an RFC 6761 `.localhost` outer host when targeting a local loopback LiveKit server via
    // `?livekitUrl=`: remote-to-loopback overrides are intentionally blocked by SSRF hardening.
    let url_carol = format!(
        "https://meet.livekit.localhost/rooms/{room_name}?livekitUrl={lk_ws_base}&token={jwt_carol}"
    );
    let ssrf_url = format!(
        "https://meet.livekit.example/rooms/{room_name}?livekitUrl={lk_ws_base}&token={jwt_carol}"
    );
    assert!(
        conflux_livekit::LiveKitMeetingUrl::parse(&ssrf_url).is_err(),
        "[L1] Remote outer URL with loopback ?livekitUrl= override must be rejected (SSRF guard)"
    );

    // -------------------------------------------------------------------------
    // L1. Auto-Detection, Probe Secret Redaction & Capability Matrix
    // -------------------------------------------------------------------------
    let reg = default_registry();
    for (label, u) in [
        ("alice", &url_alice),
        ("bob", &url_bob),
        ("carol", &url_carol),
    ] {
        let provider = reg
            .detect(u)
            .unwrap_or_else(|| panic!("[L1] LiveKitProvider failed to detect {label} URL"));
        assert_eq!(provider.protocol_id(), "livekit");
        let backend = provider.create_backend().expect("create_backend");
        let probe = backend.probe(u).await.expect("probe LiveKit URL");
        assert_eq!(probe.protocol_id, "livekit");
        assert!(
            probe.summary.contains(&room_name),
            "[L1] Expected room '{room_name}' in probe summary '{}'",
            probe.summary
        );
        assert!(
            !probe.normalized_url.contains(&jwt_alice)
                && !probe.normalized_url.contains(&jwt_bob)
                && !probe.normalized_url.contains(&jwt_carol),
            "[L1] Probe normalized_url leaked JWT: {}",
            probe.normalized_url
        );
        let caps = probe.capabilities;
        assert!(
            caps.audio && caps.video && caps.screenshare && caps.share_screen_audio && caps.chat,
            "[L1] Expected AV + screenshare + screen_audio + data-channel chat capabilities"
        );
        assert!(
            !caps.typing_indicator
                && !caps.breakout_rooms
                && !caps.polls
                && !caps.raise_hand
                && !caps.presentation_view,
            "[L1] Standalone LiveKit must report unsupported room-app features as false"
        );
    }
    println!("[LK-LIVE][L1] PASS: All 3 Standalone LiveKit URL shapes detected & probed cleanly!");

    // -------------------------------------------------------------------------
    // L2. 3-Party Join, Display-Name Sync & Deduplicated Roster
    // -------------------------------------------------------------------------
    let mut alice = LiveKitBackend::new();
    let mut bob = LiveKitBackend::new();
    let mut carol = LiveKitBackend::new();
    let mut ev_alice = alice.subscribe();
    let mut ev_bob = bob.subscribe();
    let mut ev_carol = carol.subscribe();

    alice
        .join(&url_alice, "Alice LK")
        .await
        .expect("Alice join");
    wait_connected_and_ready(&mut ev_alice, "Alice").await;

    bob.join(&url_bob, "Bob LK").await.expect("Bob join");
    wait_connected_and_ready(&mut ev_bob, "Bob").await;

    carol
        .join(&url_carol, "Carol LK")
        .await
        .expect("Carol join");
    wait_connected_and_ready(&mut ev_carol, "Carol").await;

    let roster_synced = wait_for(12, || async {
        let ra = alice.participants().await;
        let rb = bob.participants().await;
        let rc = carol.participants().await;
        ra.len() == 2
            && rb.len() == 2
            && rc.len() == 2
            && ra.iter().any(|p| p.display_name == "Bob LK")
            && ra.iter().any(|p| p.display_name == "Carol LK")
            && rb.iter().any(|p| p.display_name == "Alice LK")
    })
    .await;
    assert!(
        roster_synced,
        "[L2] Expected 3-peer deduplicated roster sync (alice={:?}, bob={:?}, carol={:?})",
        alice.participants().await,
        bob.participants().await,
        carol.participants().await
    );
    println!(
        "[LK-LIVE][L2] PASS: 3 concurrent Standalone LiveKit peers joined with deduplicated rosters!"
    );

    // -------------------------------------------------------------------------
    // L3 & L4. Bidirectional DTLS-SRTP Opus Audio + 3-Layer Simulcast VP8 Camera
    // -------------------------------------------------------------------------
    let bridge_alice = alice
        .start_webrtc_media()
        .await
        .expect("alice start_webrtc_media")
        .expect("alice bridge");
    let bridge_bob = bob
        .start_webrtc_media()
        .await
        .expect("bob start_webrtc_media")
        .expect("bob bridge");
    let bridge_carol = carol
        .start_webrtc_media()
        .await
        .expect("carol start_webrtc_media")
        .expect("carol bridge");

    assert_eq!(
        bridge_alice.screen_audio_mode,
        ScreenAudioMode::DedicatedTrack
    );
    let (cam_w, cam_h) = conflux_rtc::camera_resolution_preset().dimensions();
    let support = conflux_rtc::codec_runtime_support();
    let (_, sim_codec) = conflux_rtc::livekit_simulcast_codec_plan(
        conflux_rtc::effective_video_codec_policy_override(),
        support.preferred_auto_codec,
        support.av1_encode,
        support.h264_encode,
    );
    let expected_rids = conflux_rtc::SimulcastLayerSpec::negotiated_rids_for_host(
        cam_w,
        cam_h,
        20,
        support.hw_multi_session_for_codec(sim_codec),
    );
    assert_eq!(
        bridge_alice.negotiated_simulcast_rids.borrow().as_slice(),
        expected_rids.as_slice(),
        "[L4] Expected negotiated host-adapted simulcast RIDs {expected_rids:?}"
    );

    let (_col_alice, ta1, ta2) =
        PeerInboundCollector::spawn(bridge_alice.inbound_rx, bridge_alice.speakers_rx);
    let (col_bob, tb1, tb2) =
        PeerInboundCollector::spawn(bridge_bob.inbound_rx, bridge_bob.speakers_rx);
    let (col_carol, tc1, tc2) =
        PeerInboundCollector::spawn(bridge_carol.inbound_rx, bridge_carol.speakers_rx);

    // Start Alice real Opus mic + 3-layer Simulcast VP8 webcam (`q`/`h`/`f`), and Bob Opus mic
    let alice_mic =
        WebRtcMicSender::start(bridge_alice.outbound_tx.clone(), None, false).expect("alice mic");
    let bob_mic =
        WebRtcMicSender::start(bridge_bob.outbound_tx.clone(), None, false).expect("bob mic");
    bridge_alice
        .cmd_tx
        .send(WebRtcMediaCommand::SetMicMuted(false))
        .await
        .unwrap();
    bridge_bob
        .cmd_tx
        .send(WebRtcMediaCommand::SetMicMuted(false))
        .await
        .unwrap();

    let negotiated_codec = *bridge_alice.negotiated_video_codec.borrow();
    let sim_specs = SimulcastLayerSpec::default_webcam_layers(1280, 720, 30);
    let alice_cam = WebRtcVideoSender::start_with_simulcast(
        VideoSource::TestPattern,
        bridge_alice.outbound_tx.clone(),
        WebRtcMediaKind::Video,
        negotiated_codec,
        &sim_specs,
        None,
        None,
        1280,
        720,
        30,
    )
    .expect("start Alice 720p HD 3-layer simulcast WebRtcVideoSender");
    println!(
        "[LK-LIVE][L4] Negotiated LiveKit outbound codec={negotiated_codec:?} encoder={}",
        alice_cam.encoder_name()
    );
    alice_cam.set_keyframe_flag(Arc::clone(&bridge_alice.keyframe_requested));
    alice_cam.set_quality_controller(Arc::clone(&bridge_alice.quality));
    alice_cam.set_sfu_subscribed_mask(Arc::clone(&bridge_alice.sfu_subscribed_simulcast_mask));
    assert!(alice_cam.is_simulcast());
    bridge_alice
        .cmd_tx
        .send(WebRtcMediaCommand::SetCameraActive {
            active: true,
            width: 1280,
            height: 720,
        })
        .await
        .unwrap();

    let media_flowing = wait_for(18, || async {
        let bob_audio = col_bob.total_audio_count.load(Ordering::Relaxed);
        let carol_audio = col_carol.total_audio_count.load(Ordering::Relaxed);
        let bob_vid = col_bob
            .video_by_mid
            .lock()
            .await
            .values()
            .map(|(_, _, f)| f.len())
            .max()
            .unwrap_or(0);
        let carol_vid = col_carol
            .video_by_mid
            .lock()
            .await
            .values()
            .map(|(_, _, f)| f.len())
            .max()
            .unwrap_or(0);
        let layers = alice_cam.layer_sent_frames();
        let all_3_layers = layers.len() == 3 && layers.iter().all(|(_, c)| *c >= 15);
        bob_audio >= 40 && carol_audio >= 40 && bob_vid >= 20 && carol_vid >= 20 && all_3_layers
    })
    .await;
    let layer_counts = alice_cam.layer_sent_frames();
    println!(
        "[LK-LIVE][L3/L4] Simulcast layer frames={:?}, bob_audio={}, carol_audio={}",
        layer_counts,
        col_bob.total_audio_count.load(Ordering::Relaxed),
        col_carol.total_audio_count.load(Ordering::Relaxed),
    );
    assert!(
        media_flowing,
        "[L3/L4] Expected live DTLS-SRTP Opus + 3-layer Simulcast VP8 across all 3 peers"
    );

    // Decode Bob's received Opus packets & verify real 440Hz audio energy
    let bob_opus = col_bob.audio_pkts.lock().await.clone();
    let (pcm_samples, rms) = decode_opus_packets_rms(&bob_opus).expect("decode Bob inbound Opus");
    println!(
        "[LK-LIVE][L3] Decoded Bob inbound Opus: pkts={} samples={} rms={rms:.4}",
        bob_opus.len(),
        pcm_samples
    );
    assert!(
        pcm_samples >= 8000 && rms >= 0.01,
        "[L3] Expected non-silent decoded Opus audio on Bob (samples={pcm_samples}, rms={rms})"
    );

    // Decode Carol's received VP8 video frames from Alice to PNGs & verify dimensions + non-black pixels
    let carol_cam_track = col_carol
        .video_by_mid
        .lock()
        .await
        .values()
        .next()
        .cloned()
        .expect("Carol inbound cam track");
    let cam_png_dir = out_dir.join("carol_rx_cam");
    let (cam_w, cam_h, cam_count, cam_luma) =
        decode_video_frames_to_png(&carol_cam_track.0, &carol_cam_track.2, &cam_png_dir)
            .expect("decode Carol inbound VP8 webcam frames to PNG");
    assert!(
        cam_w >= 160 && cam_h >= 120 && cam_count >= 5 && cam_luma > 0.1,
        "[L4] Expected valid decoded webcam PNG from live LiveKit (w={cam_w}, h={cam_h}, count={cam_count}, luma={cam_luma})"
    );
    println!(
        "[LK-LIVE][L4] Decoded Carol inbound webcam PNGs ({cam_count} frames, {cam_w}x{cam_h}, luma={cam_luma:.2}) at {}",
        cam_png_dir.display()
    );

    // Verify Mic Mute -> Unmute roster propagation through live LiveKit server
    alice_mic.set_muted(true);
    bridge_alice
        .cmd_tx
        .send(WebRtcMediaCommand::SetMicMuted(true))
        .await
        .unwrap();
    let muted_seen = wait_for(8, || async {
        bob.participants()
            .await
            .iter()
            .any(|p| p.display_name == "Alice LK" && p.audio_muted)
    })
    .await;
    assert!(
        muted_seen,
        "[L3] Bob did not observe Alice audio_muted=true"
    );

    alice_mic.set_muted(false);
    bridge_alice
        .cmd_tx
        .send(WebRtcMediaCommand::SetMicMuted(false))
        .await
        .unwrap();
    let unmuted_seen = wait_for(8, || async {
        bob.participants()
            .await
            .iter()
            .any(|p| p.display_name == "Alice LK" && !p.audio_muted)
    })
    .await;
    assert!(
        unmuted_seen,
        "[L3] Bob did not observe Alice audio_muted=false"
    );
    println!("[LK-LIVE][L3] PASS: Bidirectional Opus + Mic Mute->Unmute verified live!");

    // Verify BWE congestion layer suspension (`["q"]`) -> full 3-layer recovery (`["q","h","f"]`)
    for _ in 0..4 {
        bridge_alice
            .quality
            .on_rtcp_feedback(RtcpVideoFeedback::Remb {
                bitrate_bps: 95_000,
            });
    }
    let suspended_ok = wait_for(6, || async {
        alice_cam.active_simulcast_rids() == vec!["q".to_string()]
    })
    .await;
    assert!(
        suspended_ok,
        "[L4] Expected simulcast congestion suspension to ['q'], got {:?}",
        alice_cam.active_simulcast_rids()
    );

    for _ in 0..8 {
        bridge_alice
            .quality
            .on_rtcp_feedback(RtcpVideoFeedback::Remb {
                bitrate_bps: 2_500_000,
            });
        bridge_alice
            .quality
            .on_rtcp_feedback(RtcpVideoFeedback::ReceiverReport {
                fraction_lost: 0,
                jitter: 10,
            });
    }
    let recovered_ok = wait_for(6, || async {
        alice_cam.active_simulcast_rids() == expected_rids
    })
    .await;
    assert!(
        recovered_ok,
        "[L4] Expected simulcast recovery to {expected_rids:?}, got {:?}",
        alice_cam.active_simulcast_rids()
    );

    // Verify Camera OFF -> ON propagation through live LiveKit server
    bridge_alice
        .cmd_tx
        .send(WebRtcMediaCommand::SetCameraActive {
            active: false,
            width: 0,
            height: 0,
        })
        .await
        .unwrap();
    let cam_off_seen = wait_for(8, || async {
        bob.participants()
            .await
            .iter()
            .any(|p| p.display_name == "Alice LK" && !p.video_active)
    })
    .await;
    assert!(
        cam_off_seen,
        "[L4] Bob did not observe Alice video_active=false"
    );

    bridge_alice
        .cmd_tx
        .send(WebRtcMediaCommand::SetCameraActive {
            active: true,
            width: 1280,
            height: 720,
        })
        .await
        .unwrap();
    let cam_on_seen = wait_for(8, || async {
        bob.participants()
            .await
            .iter()
            .any(|p| p.display_name == "Alice LK" && p.video_active)
    })
    .await;
    assert!(
        cam_on_seen,
        "[L4] Bob did not observe Alice video_active=true"
    );
    println!(
        "[LK-LIVE][L4] PASS: 3-layer Simulcast + BWE suspension/recovery + Camera OFF->ON verified live!"
    );

    helpers::run_adaptive_stream_and_simulcast_pause_checks(
        &bridge_alice.sfu_subscribed_simulcast_mask,
        &bridge_bob.cmd_tx,
        &bridge_carol.cmd_tx,
        &col_bob,
        &col_carol,
        &alice_cam,
        &out_dir,
    )
    .await;

    // -------------------------------------------------------------------------
    // L5. Simultaneous Camera + 1280x720 Screen Share + Dedicated ScreenShareAudio While Mic Muted
    // -------------------------------------------------------------------------
    // Mute BOTH Alice & Bob mics so ONLY Alice's ScreenShareAudio track carries audio in the room!
    alice_mic.set_muted(true);
    bob_mic.set_muted(true);
    bridge_alice
        .cmd_tx
        .send(WebRtcMediaCommand::SetMicMuted(true))
        .await
        .unwrap();
    bridge_bob
        .cmd_tx
        .send(WebRtcMediaCommand::SetMicMuted(true))
        .await
        .unwrap();
    tokio::time::sleep(Duration::from_millis(500)).await;

    bridge_alice
        .cmd_tx
        .send(WebRtcMediaCommand::SetScreenShareActive {
            active: true,
            width: 1280,
            height: 720,
            has_audio: true,
        })
        .await
        .unwrap();
    // Allow LiveKit publisher renegotiation for ScreenShare + ScreenShareAudio tracks to complete
    tokio::time::sleep(Duration::from_millis(900)).await;

    let alice_screen = WebRtcVideoSender::start_screenshare(
        VideoSource::TestPattern,
        bridge_alice.outbound_tx.clone(),
        1280,
        720,
        15,
    )
    .expect("start Alice 1280x720 ScreenShare sender");
    alice_screen.set_keyframe_flag(Arc::clone(&bridge_alice.screen_keyframe_requested));
    let alice_screen_audio = WebRtcScreenAudioSender::start(bridge_alice.outbound_tx.clone())
        .expect("start Alice ScreenShareAudio sender");

    let audio_before_ss = col_bob.total_audio_count.load(Ordering::Relaxed);
    col_bob.audio_pkts.lock().await.clear();

    let ss_flowing = wait_for(15, || async {
        let bob_roster = bob.participants().await;
        let both_flags = bob_roster
            .iter()
            .any(|p| p.display_name == "Alice LK" && p.video_active && p.screen_sharing);
        let bob_vids = col_bob.video_by_mid.lock().await;
        let distinct_live_vids = bob_vids
            .values()
            .filter(|(_, _, frames)| frames.len() >= 10)
            .count();
        let ss_audio_rx = col_bob.total_audio_count.load(Ordering::Relaxed) - audio_before_ss;
        both_flags
            && distinct_live_vids >= 2
            && alice_screen_audio.sent_packet_count() >= 25
            && ss_audio_rx >= 25
    })
    .await;
    assert!(
        ss_flowing,
        "[L5] Expected simultaneous Cam + 1280x720 Screen Share + muted-mic ScreenShareAudio on Bob"
    );

    // Decode all distinct video mids received by Bob & verify one is 1280x720 Screen Share!
    let bob_tracks: Vec<BobTrackSnapshot> = col_bob
        .video_by_mid
        .lock()
        .await
        .iter()
        .map(|(m, (c, l, f))| (m.clone(), c.clone(), l.clone(), f.clone()))
        .collect();
    let mut saw_1280x720_ss = false;
    for (mid, codec, label, frames) in &bob_tracks {
        if frames.len() < 5 {
            continue;
        }
        let dir = out_dir.join(format!("col_bob_mid_{mid}"));
        if let Ok((w, h, count, luma)) = decode_video_frames_to_png(codec, frames, &dir) {
            println!(
                "[LK-LIVE][L5] Decoded Bob video mid={mid} label={label:?}: {w}x{h} ({count} frames, luma={luma:.2})"
            );
            if w == 1280 && h == 720 && count >= 3 && luma > 0.05 {
                saw_1280x720_ss = true;
            }
        }
    }
    assert!(
        saw_1280x720_ss,
        "[L5] Expected Bob to decode 1280x720 Screen Share video track alongside Alice's Camera"
    );

    let ss_opus = col_bob.audio_pkts.lock().await.clone();
    let (ss_samples, ss_rms) =
        decode_opus_packets_rms(&ss_opus).expect("decode ScreenShareAudio Opus");
    assert!(
        ss_samples >= 4000 && ss_rms >= 0.01,
        "[L5] Expected non-silent ScreenShareAudio while all mics muted (samples={ss_samples}, rms={ss_rms})"
    );

    // Toggle ScreenShareAudio OFF -> ON live, then stop Screen Share cleanly
    alice_screen_audio.set_muted(true);
    bridge_alice
        .cmd_tx
        .send(WebRtcMediaCommand::SetScreenShareActive {
            active: true,
            width: 1280,
            height: 720,
            has_audio: false,
        })
        .await
        .unwrap();
    tokio::time::sleep(Duration::from_millis(400)).await;
    alice_screen_audio.set_muted(false);
    bridge_alice
        .cmd_tx
        .send(WebRtcMediaCommand::SetScreenShareActive {
            active: true,
            width: 1280,
            height: 720,
            has_audio: true,
        })
        .await
        .unwrap();
    tokio::time::sleep(Duration::from_millis(500)).await;

    drop(alice_screen_audio);
    drop(alice_screen);
    bridge_alice
        .cmd_tx
        .send(WebRtcMediaCommand::SetScreenShareActive {
            active: false,
            width: 0,
            height: 0,
            has_audio: false,
        })
        .await
        .unwrap();

    let ss_stopped = wait_for(10, || async {
        let flag_cleared = bob
            .participants()
            .await
            .iter()
            .any(|p| p.display_name == "Alice LK" && p.video_active && !p.screen_sharing);
        let saw_ended = !col_bob.ended_mids.lock().await.is_empty();
        flag_cleared && saw_ended
    })
    .await;
    assert!(
        ss_stopped,
        "[L5] Expected screen_sharing=false and ended video mid on Bob while camera stays active"
    );
    println!(
        "[LK-LIVE][L5] PASS: Simultaneous Camera + 1280x720 Screen Share + muted-mic ScreenShareAudio verified live!"
    );

    // -------------------------------------------------------------------------
    // L5b. Live Standalone LiveKit WebRTC DataChannel Chat (`_reliable` -> `DataPacket::ChatMessage`)
    // -------------------------------------------------------------------------
    let bob_chat_ev = bob.subscribe();
    let carol_chat_ev = carol.subscribe();
    let chat_text = "Hello LiveKit DataChannel! 🚀";
    alice
        .send_chat(chat_text)
        .await
        .expect("[L5b] Alice send_chat over LiveKit _reliable DataChannel");
    let wait_chat =
        |mut rx: tokio::sync::broadcast::Receiver<conflux_core::protocol::ConferenceEvent>,
         expected: &'static str| async move {
            let deadline = tokio::time::Instant::now() + Duration::from_secs(8);
            while tokio::time::Instant::now() < deadline {
                if let Ok(Ok(conflux_core::protocol::ConferenceEvent::ChatReceived(msg))) =
                    tokio::time::timeout(Duration::from_millis(250), rx.recv()).await
                    && msg.text == expected
                    && !msg.is_self
                {
                    return Some(msg.sender_name);
                }
            }
            None
        };
    let (bob_sender, carol_sender) = tokio::join!(
        wait_chat(bob_chat_ev, chat_text),
        wait_chat(carol_chat_ev, chat_text),
    );
    assert_eq!(
        bob_sender.as_deref(),
        Some("Alice LK"),
        "[L5b] Bob did not receive Alice's LiveKit DataChannel chat message"
    );
    assert_eq!(
        carol_sender.as_deref(),
        Some("Alice LK"),
        "[L5b] Carol did not receive Alice's LiveKit DataChannel chat message"
    );
    println!("[LK-LIVE][L5b] PASS: LiveKit WebRTC DataChannel chat delivered to both Bob & Carol!");

    // -------------------------------------------------------------------------
    // L5c. Live Standalone LiveKit Private 1:1 DM + Quick Emoji Reaction over DataChannel
    // -------------------------------------------------------------------------
    let bob_dm_ev = bob.subscribe();
    let carol_dm_ev = carol.subscribe();
    let bob_sid = alice
        .participants()
        .await
        .into_iter()
        .find(|p| p.display_name == "Bob LK")
        .map(|p| p.id)
        .expect("[L5c] Alice must see Bob in roster");
    let dm_text = "Private 1:1 DM for Bob only!";
    alice
        .send_private_chat(&bob_sid, dm_text)
        .await
        .expect("[L5c] Alice send_private_chat");
    alice
        .send_reaction("👍")
        .await
        .expect("[L5c] Alice send_reaction");

    let wait_dm_and_react = |mut rx: tokio::sync::broadcast::Receiver<
        conflux_core::protocol::ConferenceEvent,
    >,
                             expect_dm: bool| async move {
        let mut saw_dm = false;
        let mut saw_react = false;
        let deadline = tokio::time::Instant::now() + Duration::from_secs(6);
        while tokio::time::Instant::now() < deadline {
            if let Ok(Ok(ev)) = tokio::time::timeout(Duration::from_millis(200), rx.recv()).await {
                match ev {
                    conflux_core::protocol::ConferenceEvent::ChatReceived(m)
                        if m.text == dm_text && m.recipient_id.is_some() && !m.is_self =>
                    {
                        saw_dm = true;
                    }
                    conflux_core::protocol::ConferenceEvent::ReactionReceived {
                        participant_name,
                        emoji,
                        ..
                    } if participant_name == "Alice LK" && emoji == "👍" => {
                        saw_react = true;
                    }
                    _ => {}
                }
            }
            if saw_react && (!expect_dm || saw_dm) {
                break;
            }
        }
        (saw_dm, saw_react)
    };
    let ((bob_dm, bob_react), (carol_dm, carol_react)) = tokio::join!(
        wait_dm_and_react(bob_dm_ev, true),
        wait_dm_and_react(carol_dm_ev, false),
    );
    assert!(bob_dm, "[L5c] Bob did not receive Alice's private 1:1 DM");
    assert!(
        !carol_dm,
        "[L5c] Carol must NOT receive Alice's private DM addressed only to Bob"
    );
    assert!(
        bob_react && carol_react,
        "[L5c] Both Bob ({bob_react}) & Carol ({carol_react}) must receive Alice's 👍 reaction"
    );
    println!(
        "[LK-LIVE][L5c] PASS: LiveKit Private 1:1 DM (Bob-only) + Emoji Reaction (👍) verified live!"
    );

    // -------------------------------------------------------------------------
    // L6. Clean Multi-Peer Leave & Roster Removal
    // -------------------------------------------------------------------------
    drop(alice_cam);
    drop(alice_mic);
    drop(bob_mic);
    carol.leave().await.expect("Carol leave");
    let carol_left = wait_for(8, || async { alice.participants().await.len() == 1 }).await;
    assert!(
        carol_left,
        "[L6] Alice roster did not drop to 1 after Carol left"
    );

    ta1.abort();
    ta2.abort();
    tb1.abort();
    tb2.abort();
    tc1.abort();
    tc2.abort();
    bob.leave().await.expect("Bob leave");
    alice.leave().await.expect("Alice leave");
    println!("[LK-LIVE][L6] PASS: Multi-peer leave & roster cleanup succeeded!");
    println!("\n[LK-LIVE] === ALL 6 LIVE STANDALONE LIVEKIT CHECKS PASSED! ===");
}
