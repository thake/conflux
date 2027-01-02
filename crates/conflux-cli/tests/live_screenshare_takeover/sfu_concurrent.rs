use crate::{ScreenCollector, init_test_env, wait_for};
use conflux_core::{MeetingBackend, WebRtcMediaCommand};
use conflux_media::webrtc::{SyntheticWebRtcProducer, WebRtcMediaKind};
use std::collections::HashSet;
use std::sync::Arc;

#[cfg(feature = "protocol-livekit")]
mod livekit_takeover {
    use super::*;
    use base64::Engine as _;
    use conflux_livekit::backend::LiveKitBackend;
    use hmac::{Hmac, Mac};
    use sha2::Sha256;
    use std::time::{SystemTime, UNIX_EPOCH};

    fn mint_jwt(key: &str, secret: &str, room: &str, identity: &str, name: &str) -> String {
        let now = SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .unwrap()
            .as_secs();
        let b64 = base64::engine::general_purpose::URL_SAFE_NO_PAD;
        let h = b64
            .encode(serde_json::to_vec(&serde_json::json!({"alg":"HS256","typ":"JWT"})).unwrap());
        let c = b64.encode(
            serde_json::to_vec(&serde_json::json!({
                "iss": key,
                "sub": identity,
                "name": name,
                "nbf": now.saturating_sub(30),
                "iat": now,
                "exp": now + 3600,
                "video": {
                    "roomJoin": true,
                    "room": room,
                    "canPublish": true,
                    "canSubscribe": true,
                    "canPublishData": true,
                }
            }))
            .unwrap(),
        );
        let input = format!("{h}.{c}");
        let mut mac = Hmac::<Sha256>::new_from_slice(secret.as_bytes()).unwrap();
        mac.update(input.as_bytes());
        format!("{input}.{}", b64.encode(mac.finalize().into_bytes()))
    }

    #[tokio::test]
    #[ignore = "requires live Docker LiveKit stack (`./docker/bbb-ctl.sh up v4`)"]
    async fn live_standalone_livekit_concurrent_screenshare_e2e() {
        let out_dir = init_test_env("LIVEKIT-TAKEOVER");
        let ws = std::env::var("CONFLUX_LIVE_LIVEKIT_WS")
            .unwrap_or_else(|_| "wss://localhost:9443/livekit".into());
        let key = std::env::var("CONFLUX_LIVE_LIVEKIT_KEY").unwrap_or_else(|_| "bbb".into());
        let secret = std::env::var("CONFLUX_LIVE_LIVEKIT_SECRET")
            .unwrap_or_else(|_| "conflux-bbb4-livekit-secret-0123456789abcdef".into());
        let room = format!(
            "conflux-lk-takeover-{}",
            SystemTime::now()
                .duration_since(UNIX_EPOCH)
                .unwrap()
                .as_millis()
        );
        let url_a = format!(
            "{ws}/rtc?access_token={}",
            mint_jwt(&key, &secret, &room, "alice", "Alice LK")
        );
        let url_b = format!(
            "{ws}/rtc?access_token={}",
            mint_jwt(&key, &secret, &room, "bob", "Bob LK")
        );

        let mut alice = LiveKitBackend::new();
        let mut bob = LiveKitBackend::new();
        alice.join(&url_a, "Alice LK").await.expect("Alice join");
        bob.join(&url_b, "Bob LK").await.expect("Bob join");

        let bridge_a = alice
            .start_webrtc_media()
            .await
            .expect("Alice media")
            .unwrap();
        let bridge_b = bob.start_webrtc_media().await.expect("Bob media").unwrap();
        let (col_a, ta) = ScreenCollector::spawn(bridge_a.inbound_rx);
        let (col_b, tb) = ScreenCollector::spawn(bridge_b.inbound_rx);

        // Phase 1: Alice starts 1280x720 screen share -> Bob decodes Alice's screen share
        let mut prod_a = SyntheticWebRtcProducer::start_screenshare_with_pattern(
            bridge_a.outbound_tx.clone(),
            1280,
            720,
            15,
            "smpte",
        )
        .expect("Alice screen prod");
        bridge_a
            .cmd_tx
            .send(WebRtcMediaCommand::SetScreenShareActive {
                active: true,
                width: 1280,
                height: 720,
                has_audio: false,
            })
            .await
            .unwrap();
        let p1_ok = wait_for(15, || async {
            col_b
                .decode_tracks(&out_dir, "lk_p1_bob")
                .await
                .iter()
                .any(|(_, _, w, _, n)| *w >= 640 && *n >= 5)
        })
        .await;
        let p1_tracks = col_b.decode_tracks(&out_dir, "lk_p1_bob").await;
        println!("[LIVEKIT-TAKEOVER][P1] Bob decoded Alice's screen: {p1_tracks:?}");
        assert!(
            p1_ok,
            "[LIVEKIT-TAKEOVER][P1] Bob failed to decode Alice's screen share"
        );
        let alice_mid_on_bob = p1_tracks[0].0.clone();

        // Phase 2: CONCURRENT — Bob starts sharing WHILE Alice is STILL sharing!
        let mut prod_b = SyntheticWebRtcProducer::start_screenshare_with_pattern(
            bridge_b.outbound_tx.clone(),
            1280,
            720,
            15,
            "ball",
        )
        .expect("Bob screen prod");
        bridge_b
            .cmd_tx
            .send(WebRtcMediaCommand::SetScreenShareActive {
                active: true,
                width: 1280,
                height: 720,
                has_audio: false,
            })
            .await
            .unwrap();
        let bob_rx_before = col_b
            .snapshot_counts()
            .await
            .get(&alice_mid_on_bob)
            .copied()
            .unwrap_or(0);
        let p2_ok = wait_for(15, || async {
            let a_tracks = col_a.decode_tracks(&out_dir, "lk_p2_alice").await;
            let got_bob = a_tracks.iter().any(|(_, _, w, _, n)| *w >= 640 && *n >= 5);
            let alice_still_flowing = col_b
                .snapshot_counts()
                .await
                .get(&alice_mid_on_bob)
                .copied()
                .unwrap_or(0)
                >= bob_rx_before + 10;
            got_bob && alice_still_flowing
        })
        .await;
        let p2_alice_tracks = col_a.decode_tracks(&out_dir, "lk_p2_alice").await;
        let bob_rx_after = col_b
            .snapshot_counts()
            .await
            .get(&alice_mid_on_bob)
            .copied()
            .unwrap_or(0);
        println!(
            "[LIVEKIT-TAKEOVER][P2] Concurrent proven! Alice decoded Bob={p2_alice_tracks:?}, Bob's rx from Alice grew {bob_rx_before} -> {bob_rx_after}"
        );
        assert!(
            p2_ok,
            "[LIVEKIT-TAKEOVER][P2] Expected concurrent screen shares on LiveKit SFU"
        );
        let bob_mid_on_alice = p2_alice_tracks[0].0.clone();

        // Phase 3: Alice stops sharing -> Bob sees ended tombstone while Bob's share keeps flowing!
        prod_a.stop();
        bridge_a
            .cmd_tx
            .send(WebRtcMediaCommand::SetScreenShareActive {
                active: false,
                width: 0,
                height: 0,
                has_audio: false,
            })
            .await
            .unwrap();
        let alice_rx_before_stop = col_a
            .snapshot_counts()
            .await
            .get(&bob_mid_on_alice)
            .copied()
            .unwrap_or(0);
        let p3_ok = wait_for(12, || async {
            let ended = !col_b.ended_mids.lock().await.is_empty();
            let bob_keeps_flowing = col_a
                .snapshot_counts()
                .await
                .get(&bob_mid_on_alice)
                .copied()
                .unwrap_or(0)
                >= alice_rx_before_stop + 10;
            ended && bob_keeps_flowing
        })
        .await;
        println!(
            "[LIVEKIT-TAKEOVER][P3] Alice stopped: bob_ended={:?}, Alice rx from Bob grew {} -> {:?}",
            col_b.ended_mids.lock().await,
            alice_rx_before_stop,
            col_a.snapshot_counts().await.get(&bob_mid_on_alice)
        );
        assert!(
            p3_ok,
            "[LIVEKIT-TAKEOVER][P3] Expected Alice's stop to emit ended tombstone while Bob's share continues"
        );

        prod_b.stop();
        let _ = bridge_a.cmd_tx.send(WebRtcMediaCommand::Close).await;
        let _ = bridge_b.cmd_tx.send(WebRtcMediaCommand::Close).await;
        ta.abort();
        tb.abort();
        let _ = alice.leave().await;
        let _ = bob.leave().await;
        println!("[LIVEKIT-TAKEOVER] === PASS: Concurrent multi-sharer LiveKit SFU verified! ===");
    }
}

#[cfg(feature = "protocol-jitsi")]
mod jitsi_takeover {
    use super::*;
    use conflux_jitsi::backend::JitsiBackend;
    use conflux_media::{SimulcastLayerSpec, VideoCodec, VideoSource, WebRtcVideoSender};

    #[tokio::test]
    #[ignore = "requires live Docker Jitsi stack (`./docker/jitsi-ctl.sh up`)"]
    async fn live_jitsi_screenshare_takeover_e2e() {
        let out_dir = init_test_env("JITSI-TAKEOVER");
        let url = std::env::var("CONFLUX_LIVE_JITSI_URL").unwrap_or_else(|_| {
            format!(
                "https://localhost:8444/conflux-jitsi-takeover-{}",
                jiff::Timestamp::now().as_millisecond()
            )
        });

        let mut alice = JitsiBackend::new().expect("Alice JitsiBackend");
        let mut bob = JitsiBackend::new().expect("Bob JitsiBackend");
        alice.join(&url, "Alice Jitsi").await.expect("Alice join");
        bob.join(&url, "Bob Jitsi").await.expect("Bob join");
        assert!(
            wait_for(12, || async {
                !alice.participants().await.is_empty() && !bob.participants().await.is_empty()
            })
            .await,
            "[JITSI-TAKEOVER] Roster sync timed out"
        );

        let bridge_a = alice
            .start_webrtc_media()
            .await
            .expect("Alice media")
            .unwrap();
        let bridge_b = bob.start_webrtc_media().await.expect("Bob media").unwrap();
        let (col_a, ta) = ScreenCollector::spawn(bridge_a.inbound_rx);
        let (col_b, tb) = ScreenCollector::spawn(bridge_b.inbound_rx);

        // Wait for Jicofo Jingle session-initiate & codec negotiation to settle
        let _ = wait_for(8, || async {
            !bridge_a.negotiated_simulcast_rids.borrow().is_empty()
                && !bridge_b.negotiated_simulcast_rids.borrow().is_empty()
        })
        .await;
        let codec_a = *bridge_a.negotiated_video_codec.borrow();
        let codec_b = *bridge_b.negotiated_video_codec.borrow();

        let sim_specs = SimulcastLayerSpec::default_webcam_layers(1280, 720, 20);
        let mut aud_a =
            SyntheticWebRtcProducer::start(bridge_a.outbound_tx.clone(), true, false, 640, 480, 15)
                .expect("Alice audio");
        let cam_a = WebRtcVideoSender::start_with_simulcast(
            VideoSource::TestPattern,
            bridge_a.outbound_tx.clone(),
            WebRtcMediaKind::Video,
            codec_a,
            &sim_specs,
            None,
            None,
            1280,
            720,
            20,
        )
        .expect("Alice simulcast cam");
        cam_a.set_keyframe_flag(Arc::clone(&bridge_a.keyframe_requested));
        cam_a.set_quality_controller(Arc::clone(&bridge_a.quality));
        cam_a.set_sfu_subscribed_mask(Arc::clone(&bridge_a.sfu_subscribed_simulcast_mask));

        let mut aud_b =
            SyntheticWebRtcProducer::start(bridge_b.outbound_tx.clone(), true, false, 640, 480, 15)
                .expect("Bob audio");
        let cam_b = WebRtcVideoSender::start_with_simulcast(
            VideoSource::TestPattern,
            bridge_b.outbound_tx.clone(),
            WebRtcMediaKind::Video,
            codec_b,
            &sim_specs,
            None,
            None,
            1280,
            720,
            20,
        )
        .expect("Bob simulcast cam");
        cam_b.set_keyframe_flag(Arc::clone(&bridge_b.keyframe_requested));
        cam_b.set_quality_controller(Arc::clone(&bridge_b.quality));
        cam_b.set_sfu_subscribed_mask(Arc::clone(&bridge_b.sfu_subscribed_simulcast_mask));

        let _ = bridge_a
            .cmd_tx
            .send(WebRtcMediaCommand::SetMicMuted(false))
            .await;
        let _ = bridge_b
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
        let _ = bridge_b
            .cmd_tx
            .send(WebRtcMediaCommand::SetCameraActive {
                active: true,
                width: 1280,
                height: 720,
            })
            .await;

        let baseline_ok = wait_for(15, || async {
            !col_a.snapshot_counts().await.is_empty() && !col_b.snapshot_counts().await.is_empty()
        })
        .await;
        let snap_a = col_a.snapshot_counts().await;
        let snap_b = col_b.snapshot_counts().await;
        println!(
            "[JITSI-TAKEOVER][Baseline] col_a={snap_a:?}, col_b={snap_b:?}, cam_a_layers={:?}, cam_b_layers={:?}, rids_a={:?}, rids_b={:?}",
            cam_a.layer_sent_frames(),
            cam_b.layer_sent_frames(),
            bridge_a.negotiated_simulcast_rids.borrow(),
            bridge_b.negotiated_simulcast_rids.borrow(),
        );
        assert!(
            baseline_ok,
            "[JITSI-TAKEOVER] Baseline bidirectional JVB webcams did not arrive (col_a={snap_a:?}, col_b={snap_b:?})"
        );
        let baseline_mids_b: HashSet<String> = snap_b.keys().cloned().collect();
        let baseline_mids_a: HashSet<String> = snap_a.keys().cloned().collect();

        // Phase 1: Alice starts 1280x720 screen share via Jingle `source-add`
        let _ = bridge_a
            .cmd_tx
            .send(WebRtcMediaCommand::SetScreenShareActive {
                active: true,
                width: 1280,
                height: 720,
                has_audio: false,
            })
            .await;
        let screen_a = WebRtcVideoSender::start_with_codec(
            VideoSource::TestPattern,
            bridge_a.outbound_tx.clone(),
            WebRtcMediaKind::ScreenVideo,
            codec_a,
            None,
            None,
            1280,
            720,
            15,
        )
        .expect("Alice screen sender");
        screen_a.set_keyframe_flag(Arc::clone(&bridge_a.screen_keyframe_requested));

        let p1_ok = wait_for(15, || async {
            col_b
                .decode_tracks(&out_dir, "jitsi_p1_bob")
                .await
                .iter()
                .any(|(mid, _, w, _, n)| !baseline_mids_b.contains(mid) && *w >= 640 && *n >= 5)
        })
        .await;
        let p1_tracks = col_b.decode_tracks(&out_dir, "jitsi_p1_bob").await;
        println!(
            "[JITSI-TAKEOVER][P1] Bob decoded tracks (baseline={baseline_mids_b:?}): {p1_tracks:?}"
        );
        assert!(
            p1_ok,
            "[JITSI-TAKEOVER][P1] Bob did not decode Alice's Jitsi screen share"
        );
        let alice_ss_mid = p1_tracks
            .iter()
            .find(|(mid, _, w, _, n)| !baseline_mids_b.contains(mid) && *w >= 640 && *n >= 5)
            .unwrap()
            .0
            .clone();

        // Phase 2: WHILE Alice is still sharing, Bob starts 1280x720 screen share!
        let _ = bridge_b
            .cmd_tx
            .send(WebRtcMediaCommand::SetScreenShareActive {
                active: true,
                width: 1280,
                height: 720,
                has_audio: false,
            })
            .await;
        let screen_b = WebRtcVideoSender::start_with_codec(
            VideoSource::TestPattern,
            bridge_b.outbound_tx.clone(),
            WebRtcMediaKind::ScreenVideo,
            codec_b,
            None,
            None,
            1280,
            720,
            15,
        )
        .expect("Bob screen sender");
        screen_b.set_keyframe_flag(Arc::clone(&bridge_b.screen_keyframe_requested));

        let bob_rx_alice_before = col_b
            .snapshot_counts()
            .await
            .get(&alice_ss_mid)
            .copied()
            .unwrap_or(0);
        let p2_ok = wait_for(18, || async {
            col_a
                .decode_tracks(&out_dir, "jitsi_p2_alice")
                .await
                .iter()
                .any(|(mid, _, w, _, n)| !baseline_mids_a.contains(mid) && *w >= 640 && *n >= 5)
        })
        .await;
        let p2_alice_tracks = col_a.decode_tracks(&out_dir, "jitsi_p2_alice").await;
        let bob_rx_alice_after = col_b
            .snapshot_counts()
            .await
            .get(&alice_ss_mid)
            .copied()
            .unwrap_or(0);
        let bob_ended_during_p2 = col_b.ended_mids.lock().await.clone();
        println!(
            "[JITSI-TAKEOVER][P2] Alice decoded Bob's tracks={p2_alice_tracks:?}; Bob rx from Alice SS grew {bob_rx_alice_before} -> {bob_rx_alice_after}; bob_ended={bob_ended_during_p2:?}"
        );
        assert!(
            p2_ok,
            "[JITSI-TAKEOVER][P2] Alice did not decode Bob's simultaneous Jitsi screen share"
        );
        let bob_ss_mid = p2_alice_tracks
            .iter()
            .find(|(mid, _, w, _, n)| !baseline_mids_a.contains(mid) && *w >= 640 && *n >= 5)
            .unwrap()
            .0
            .clone();

        // Phase 3: Alice stops sharing -> Bob sees ended tombstone while Bob's share keeps flowing!
        drop(screen_a);
        let _ = bridge_a
            .cmd_tx
            .send(WebRtcMediaCommand::SetScreenShareActive {
                active: false,
                width: 0,
                height: 0,
                has_audio: false,
            })
            .await;
        let alice_rx_bob_before = col_a
            .snapshot_counts()
            .await
            .get(&bob_ss_mid)
            .copied()
            .unwrap_or(0);
        let p3_ok = wait_for(12, || async {
            let ended = !col_b.ended_mids.lock().await.is_empty();
            let bob_continues = col_a
                .snapshot_counts()
                .await
                .get(&bob_ss_mid)
                .copied()
                .unwrap_or(0)
                >= alice_rx_bob_before + 10;
            ended && bob_continues
        })
        .await;
        println!(
            "[JITSI-TAKEOVER][P3] Alice stopped: bob_ended={:?}, Alice rx from Bob SS grew {} -> {:?}",
            col_b.ended_mids.lock().await,
            alice_rx_bob_before,
            col_a.snapshot_counts().await.get(&bob_ss_mid)
        );
        assert!(
            p3_ok,
            "[JITSI-TAKEOVER][P3] Expected Alice's stop to emit ended while Bob's Jitsi screen share keeps flowing"
        );

        drop(screen_b);
        drop(cam_a);
        drop(cam_b);
        aud_a.stop();
        aud_b.stop();
        let _ = bridge_a.cmd_tx.send(WebRtcMediaCommand::Close).await;
        let _ = bridge_b.cmd_tx.send(WebRtcMediaCommand::Close).await;
        ta.abort();
        tb.abort();
        let _ = alice.leave().await;
        let _ = bob.leave().await;
        println!(
            "[JITSI-TAKEOVER] === PASS: Live Jitsi JVB simultaneous screen share verified! ==="
        );
    }
}

#[cfg(feature = "protocol-matrix")]
mod matrix_takeover {
    use super::*;
    use conflux_matrix::backend::MatrixBackend;
    use conflux_media::{VideoSource, WebRtcVideoSender};

    #[tokio::test]
    #[ignore = "requires live Docker MatrixRTC stack (`./docker/matrix-ctl.sh up`)"]
    async fn live_matrix_concurrent_screenshare_e2e() {
        let out_dir = init_test_env("MATRIX-TAKEOVER");
        let room_url = std::env::var("CONFLUX_LIVE_MATRIX_URL").unwrap_or_else(|_| {
            format!(
                "matrix://localhost:8445/conflux-matrix-takeover-{}",
                jiff::Timestamp::now().as_millisecond()
            )
        });

        let mut alice = MatrixBackend::new().expect("Alice MatrixBackend");
        let mut bob = MatrixBackend::new().expect("Bob MatrixBackend");
        alice
            .join(&room_url, "Alice Matrix")
            .await
            .expect("Alice join");
        bob.join(&room_url, "Bob Matrix").await.expect("Bob join");
        assert!(
            wait_for(12, || async {
                !alice.participants().await.is_empty() && !bob.participants().await.is_empty()
            })
            .await,
            "[MATRIX-TAKEOVER] Roster sync timed out"
        );

        let bridge_a = alice
            .start_webrtc_media()
            .await
            .expect("Alice media")
            .unwrap();
        let bridge_b = bob.start_webrtc_media().await.expect("Bob media").unwrap();
        let (col_a, ta) = ScreenCollector::spawn(bridge_a.inbound_rx);
        let (col_b, tb) = ScreenCollector::spawn(bridge_b.inbound_rx);
        let codec_a = *bridge_a.negotiated_video_codec.borrow();
        let codec_b = *bridge_b.negotiated_video_codec.borrow();

        // Phase 1: Alice starts 1280x720 screen share -> Bob decodes Alice's screen share
        let _ = bridge_a
            .cmd_tx
            .send(WebRtcMediaCommand::SetScreenShareActive {
                active: true,
                width: 1280,
                height: 720,
                has_audio: false,
            })
            .await;
        let screen_a = WebRtcVideoSender::start_with_simulcast(
            VideoSource::TestPattern,
            bridge_a.outbound_tx.clone(),
            WebRtcMediaKind::ScreenVideo,
            codec_a,
            &[],
            None,
            None,
            1280,
            720,
            12,
        )
        .expect("Alice screen sender");
        screen_a.set_keyframe_flag(Arc::clone(&bridge_a.screen_keyframe_requested));

        let p1_ok = wait_for(15, || async {
            col_b
                .decode_tracks(&out_dir, "matrix_p1_bob")
                .await
                .iter()
                .any(|(_, _, w, _, n)| *w >= 640 && *n >= 5)
        })
        .await;
        let p1_tracks = col_b.decode_tracks(&out_dir, "matrix_p1_bob").await;
        println!("[MATRIX-TAKEOVER][P1] Bob decoded Alice's screen: {p1_tracks:?}");
        assert!(
            p1_ok,
            "[MATRIX-TAKEOVER][P1] Bob did not decode Alice's MatrixRTC screen share"
        );
        let alice_mid_on_bob = p1_tracks[0].0.clone();

        // Phase 2: CONCURRENT — Bob starts sharing WHILE Alice is STILL sharing!
        let _ = bridge_b
            .cmd_tx
            .send(WebRtcMediaCommand::SetScreenShareActive {
                active: true,
                width: 1280,
                height: 720,
                has_audio: false,
            })
            .await;
        let screen_b = WebRtcVideoSender::start_with_simulcast(
            VideoSource::TestPattern,
            bridge_b.outbound_tx.clone(),
            WebRtcMediaKind::ScreenVideo,
            codec_b,
            &[],
            None,
            None,
            1280,
            720,
            12,
        )
        .expect("Bob screen sender");
        screen_b.set_keyframe_flag(Arc::clone(&bridge_b.screen_keyframe_requested));

        let bob_rx_before = col_b
            .snapshot_counts()
            .await
            .get(&alice_mid_on_bob)
            .copied()
            .unwrap_or(0);
        let p2_ok = wait_for(15, || async {
            let got_bob = col_a
                .decode_tracks(&out_dir, "matrix_p2_alice")
                .await
                .iter()
                .any(|(_, _, w, _, n)| *w >= 640 && *n >= 5);
            let alice_flowing = col_b
                .snapshot_counts()
                .await
                .get(&alice_mid_on_bob)
                .copied()
                .unwrap_or(0)
                >= bob_rx_before + 10;
            got_bob && alice_flowing
        })
        .await;
        let p2_alice_tracks = col_a.decode_tracks(&out_dir, "matrix_p2_alice").await;
        let bob_rx_after = col_b
            .snapshot_counts()
            .await
            .get(&alice_mid_on_bob)
            .copied()
            .unwrap_or(0);
        println!(
            "[MATRIX-TAKEOVER][P2] Concurrent proven! Alice decoded Bob={p2_alice_tracks:?}, Bob rx from Alice grew {bob_rx_before} -> {bob_rx_after}"
        );
        assert!(
            p2_ok,
            "[MATRIX-TAKEOVER][P2] Expected concurrent screen shares on MatrixRTC LiveKit SFU"
        );
        let bob_mid_on_alice = p2_alice_tracks[0].0.clone();

        // Phase 3: Alice stops sharing -> Bob sees ended tombstone while Bob's share keeps flowing!
        drop(screen_a);
        let _ = bridge_a
            .cmd_tx
            .send(WebRtcMediaCommand::SetScreenShareActive {
                active: false,
                width: 0,
                height: 0,
                has_audio: false,
            })
            .await;
        let alice_rx_before = col_a
            .snapshot_counts()
            .await
            .get(&bob_mid_on_alice)
            .copied()
            .unwrap_or(0);
        let p3_ok = wait_for(12, || async {
            let ended = !col_b.ended_mids.lock().await.is_empty();
            let bob_flowing = col_a
                .snapshot_counts()
                .await
                .get(&bob_mid_on_alice)
                .copied()
                .unwrap_or(0)
                >= alice_rx_before + 10;
            ended && bob_flowing
        })
        .await;
        println!(
            "[MATRIX-TAKEOVER][P3] Alice stopped: bob_ended={:?}, Alice rx from Bob grew {} -> {:?}",
            col_b.ended_mids.lock().await,
            alice_rx_before,
            col_a.snapshot_counts().await.get(&bob_mid_on_alice)
        );
        assert!(
            p3_ok,
            "[MATRIX-TAKEOVER][P3] Expected Alice's stop to emit ended while Bob's share continues"
        );

        drop(screen_b);
        let _ = bridge_a.cmd_tx.send(WebRtcMediaCommand::Close).await;
        let _ = bridge_b.cmd_tx.send(WebRtcMediaCommand::Close).await;
        ta.abort();
        tb.abort();
        let _ = alice.leave().await;
        let _ = bob.leave().await;
        println!("[MATRIX-TAKEOVER] === PASS: Concurrent multi-sharer MatrixRTC SFU verified! ===");
    }
}
