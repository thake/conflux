//! Live End-to-End Encryption (SFrame AES-128-GCM) Interop & Tamper/Wrong-Key Rejection Suite
//!
//! Runs 3 concurrent real Conflux peers (Alice + Bob with matching passphrase, Eve with wrong
//! passphrase) through REAL Docker SFU servers to prove:
//!   1. SFUs (LiveKit & Jitsi JVB) cleanly route SFrame-encrypted Opus (1B TOC) + VP8 (10B/3B)
//!   2. Authorized peer (Bob) decrypts and decodes real Opus audio (RMS > 0.01) & VP8 video PNGs
//!   3. Unauthorized peer (Eve, wrong key) gets `decrypt_failures > 0`, `decrypted_frames == 0`,
//!      and zero decoded audio/video frames
//!   4. Mid-call HKDF key ratchet (`key_index: 0 -> 1`) seamlessly continues streaming to Bob

#![allow(dead_code, unused_imports)]

use conflux_core::{MeetingBackend, WebRtcMediaCommand};
use conflux_media::webrtc::{
    SyntheticWebRtcProducer, WebRtcInboundSample, WebRtcMediaKind, decode_opus_packets_rms,
    decode_video_frames_to_png,
};
use std::collections::HashMap;
use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::time::Duration;
use tokio::sync::Mutex;

type VideoFrameMap = HashMap<String, (String, Vec<Vec<u8>>)>;

#[derive(Default)]
struct E2eeCollector {
    audio: Mutex<Vec<Vec<u8>>>,
    video: Mutex<VideoFrameMap>,
}

impl E2eeCollector {
    fn spawn(
        mut rx: tokio::sync::broadcast::Receiver<WebRtcInboundSample>,
    ) -> (Arc<Self>, tokio::task::JoinHandle<()>) {
        let this = Arc::new(Self::default());
        let bg = Arc::clone(&this);
        let task = tokio::spawn(async move {
            loop {
                match rx.recv().await {
                    Ok(s) => {
                        let conflux_media::webrtc::WebRtcInboundPayload::Media {
                            codec, data, ..
                        } = s.payload
                        else {
                            continue;
                        };
                        match s.kind {
                            WebRtcMediaKind::Audio | WebRtcMediaKind::ScreenAudio => {
                                let mut a = bg.audio.lock().await;
                                if a.len() < 200 {
                                    a.push(data.to_vec());
                                }
                            }
                            WebRtcMediaKind::Video | WebRtcMediaKind::ScreenVideo => {
                                let mut v = bg.video.lock().await;
                                let entry = v
                                    .entry(s.mid.clone())
                                    .or_insert_with(|| (codec, Vec::new()));
                                if entry.1.len() < 80 {
                                    entry.1.push(data.to_vec());
                                }
                            }
                        }
                    }
                    Err(tokio::sync::broadcast::error::RecvError::Lagged(_)) => continue,
                    Err(tokio::sync::broadcast::error::RecvError::Closed) => break,
                }
            }
        });
        (this, task)
    }

    async fn clear(&self) {
        self.audio.lock().await.clear();
        self.video.lock().await.clear();
    }

    async fn decoded_audio_rms(&self) -> (usize, f64) {
        let pkts = self.audio.lock().await.clone();
        if pkts.is_empty() {
            return (0, 0.0);
        }
        let (_, rms) = decode_opus_packets_rms(&pkts).unwrap_or((0, 0.0));
        (pkts.len(), rms)
    }

    async fn decoded_video_count(&self, out_dir: &Path, tag: &str) -> usize {
        let snap = self.video.lock().await.clone();
        let mut best = 0usize;
        for (idx, (mid, (codec, frames))) in snap.iter().enumerate() {
            if frames.is_empty() {
                continue;
            }
            let safe: String = format!("{tag}_{idx}_{mid}")
                .chars()
                .map(|c| if c.is_ascii_alphanumeric() { c } else { '_' })
                .collect();
            let png = out_dir.join(format!("{safe}.png"));
            if let Ok((w, h, n, _)) = decode_video_frames_to_png(codec, frames, &png)
                && w > 0
                && h > 0
            {
                best = best.max(n);
            }
        }
        best
    }
}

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
        tokio::time::sleep(Duration::from_millis(150)).await;
    }
    pred().await
}

fn init_env(tag: &str) -> PathBuf {
    let _ = tracing_subscriber::fmt()
        .with_env_filter(
            tracing_subscriber::EnvFilter::try_from_default_env().unwrap_or_else(|_| {
                "info,conflux_livekit=info,conflux_jitsi=info,conflux_matrix=info,conflux_core=info,conflux_media=warn".into()
            }),
        )
        .try_init();
    conflux_media::init().expect("GStreamer init");
    let dir = std::env::temp_dir().join(format!("conflux-e2ee-{tag}"));
    let _ = std::fs::remove_dir_all(&dir);
    std::fs::create_dir_all(&dir).expect("create out_dir");
    dir
}

#[cfg(feature = "protocol-livekit")]
mod livekit_e2ee {
    use super::*;
    use base64::Engine as _;
    use conflux_livekit::backend::LiveKitBackend;
    use hmac::{Hmac, Mac};
    use sha2::Sha256;
    use std::time::{SystemTime, UNIX_EPOCH};

    fn mint_jwt(key: &str, secret: &str, room: &str, id: &str, name: &str) -> String {
        let now = SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .unwrap()
            .as_secs();
        let b64 = base64::engine::general_purpose::URL_SAFE_NO_PAD;
        let h = b64
            .encode(serde_json::to_vec(&serde_json::json!({"alg":"HS256","typ":"JWT"})).unwrap());
        let c = b64.encode(
            serde_json::to_vec(&serde_json::json!({
                "iss": key, "sub": id, "name": name,
                "nbf": now.saturating_sub(30), "iat": now, "exp": now + 3600,
                "video": {
                    "roomJoin": true, "room": room,
                    "canPublish": true, "canSubscribe": true, "canPublishData": true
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
    async fn live_standalone_livekit_e2ee_sframe_interop_e2e() {
        let out_dir = init_env("livekit");
        let ws = std::env::var("CONFLUX_LIVE_LIVEKIT_WS")
            .unwrap_or_else(|_| "wss://localhost:9443/livekit".into());
        let key = std::env::var("CONFLUX_LIVE_LIVEKIT_KEY").unwrap_or_else(|_| "bbb".into());
        let secret = std::env::var("CONFLUX_LIVE_LIVEKIT_SECRET")
            .unwrap_or_else(|_| "conflux-bbb4-livekit-secret-0123456789abcdef".into());
        let room = format!(
            "conflux-lk-e2ee-{}",
            SystemTime::now()
                .duration_since(UNIX_EPOCH)
                .unwrap()
                .as_millis()
        );

        let url_a = format!(
            "{ws}/rtc?access_token={}",
            mint_jwt(&key, &secret, &room, "alice", "Alice E2EE")
        );
        let url_b = format!(
            "{ws}/rtc?access_token={}",
            mint_jwt(&key, &secret, &room, "bob", "Bob E2EE")
        );
        let url_e = format!(
            "{ws}/rtc?access_token={}",
            mint_jwt(&key, &secret, &room, "eve", "Eve WrongKey")
        );

        let mut alice = LiveKitBackend::new();
        let mut bob = LiveKitBackend::new();
        let mut eve = LiveKitBackend::new();
        conflux_media::set_global_e2ee_passphrase(Some("conflux-live-e2ee-2026".into()));
        alice.join(&url_a, "Alice E2EE").await.expect("Alice join");
        bob.join(&url_b, "Bob E2EE").await.expect("Bob join");
        conflux_media::set_global_e2ee_passphrase(Some("wrong-eavesdropper-key".into()));
        eve.join(&url_e, "Eve WrongKey").await.expect("Eve join");
        conflux_media::set_global_e2ee_passphrase(None);

        let bridge_a = alice.start_webrtc_media().await.unwrap().unwrap();
        let bridge_b = bob.start_webrtc_media().await.unwrap().unwrap();
        let bridge_e = eve.start_webrtc_media().await.unwrap().unwrap();

        let e2ee_a = bridge_a.e2ee.clone().expect("Alice E2EE cryptor");
        let e2ee_b = bridge_b.e2ee.clone().expect("Bob E2EE cryptor");
        let e2ee_e = bridge_e.e2ee.clone().expect("Eve E2EE cryptor");

        let (_col_a, ta) = E2eeCollector::spawn(bridge_a.inbound_rx);
        let (col_b, tb) = E2eeCollector::spawn(bridge_b.inbound_rx);
        let (col_e, te) = E2eeCollector::spawn(bridge_e.inbound_rx);

        // Alice streams SFrame-encrypted Opus + 1280x720 ScreenShare matching negotiated codec
        let mut prod_a =
            SyntheticWebRtcProducer::start(bridge_a.outbound_tx.clone(), true, false, 640, 480, 15)
                .expect("Alice audio");
        let codec_a = *bridge_a.negotiated_video_codec.borrow();
        let ss_a = conflux_media::WebRtcVideoSender::start_with_codec(
            conflux_media::VideoSource::TestPattern,
            bridge_a.outbound_tx.clone(),
            WebRtcMediaKind::ScreenVideo,
            codec_a,
            None,
            None,
            1280,
            720,
            15,
        )
        .expect("Alice screen");
        ss_a.set_keyframe_flag(Arc::clone(&bridge_a.screen_keyframe_requested));
        let _ = bridge_a
            .cmd_tx
            .send(WebRtcMediaCommand::SetMicMuted(false))
            .await;
        let _ = bridge_a
            .cmd_tx
            .send(WebRtcMediaCommand::SetScreenShareActive {
                active: true,
                width: 1280,
                height: 720,
                has_audio: false,
            })
            .await;

        let ok = wait_for(15, || async {
            let (a_cnt, rms) = col_b.decoded_audio_rms().await;
            let v_cnt = col_b.decoded_video_count(&out_dir, "lk_bob").await;
            let st_b = e2ee_b.stats();
            let st_e = e2ee_e.stats();
            a_cnt >= 15
                && rms > 0.01
                && v_cnt >= 5
                && st_b.decrypted_frames >= 20
                && st_e.decrypt_failures >= 10
        })
        .await;
        let (b_aud, b_rms) = col_b.decoded_audio_rms().await;
        let b_vid = col_b.decoded_video_count(&out_dir, "lk_bob").await;
        let (e_aud, _) = col_e.decoded_audio_rms().await;
        let e_vid = col_e.decoded_video_count(&out_dir, "lk_eve").await;
        let (sa, sb, se) = (e2ee_a.stats(), e2ee_b.stats(), e2ee_e.stats());
        println!(
            "[LIVEKIT-E2EE][P1] alice={sa:?}\n  bob={sb:?} (aud={b_aud} rms={b_rms:.3} vid={b_vid})\n  eve={se:?} (aud={e_aud} vid={e_vid})"
        );
        assert!(ok, "[LIVEKIT-E2EE][P1] E2EE live SFU verification failed");
        assert_eq!(sb.decrypt_failures, 0, "Bob must have 0 decrypt failures");
        assert_eq!(
            se.decrypted_frames, 0,
            "Eve with wrong key must decrypt 0 frames"
        );
        assert_eq!(e_aud, 0, "Eve must receive 0 audio frames");
        assert_eq!(e_vid, 0, "Eve must decode 0 video frames");

        // Phase 2: Live mid-call HKDF key ratchet (key_index 0 -> 1) -> Bob auto-ratchets!
        let new_idx = e2ee_a.ratchet_active_key();
        assert_eq!(new_idx, 1);
        col_b.clear().await;
        bridge_a
            .screen_keyframe_requested
            .store(true, std::sync::atomic::Ordering::Relaxed);
        let dec_before = e2ee_b.stats().decrypted_frames;
        let ratchet_ok = wait_for(12, || async {
            e2ee_b.stats().decrypted_frames >= dec_before + 15
                && col_b.decoded_video_count(&out_dir, "lk_bob_ratchet").await >= 3
        })
        .await;
        println!(
            "[LIVEKIT-E2EE][P2] Post-ratchet key_index={new_idx}: bob={:?}",
            e2ee_b.stats()
        );
        assert!(
            ratchet_ok && e2ee_b.stats().decrypt_failures == 0,
            "[LIVEKIT-E2EE][P2] Bob failed to auto-ratchet live encrypted stream"
        );

        drop(ss_a);
        prod_a.stop();
        let _ = bridge_a.cmd_tx.send(WebRtcMediaCommand::Close).await;
        let _ = bridge_b.cmd_tx.send(WebRtcMediaCommand::Close).await;
        let _ = bridge_e.cmd_tx.send(WebRtcMediaCommand::Close).await;
        ta.abort();
        tb.abort();
        te.abort();
        let _ = alice.leave().await;
        let _ = bob.leave().await;
        let _ = eve.leave().await;
        println!(
            "[LIVEKIT-E2EE] === PASS: Live LiveKit SFrame E2EE + Ratchet + Wrong-Key Rejection verified! ==="
        );
    }
}

#[cfg(feature = "protocol-jitsi")]
mod jitsi_e2ee {
    use super::*;
    use conflux_jitsi::backend::JitsiBackend;
    use conflux_media::{SimulcastLayerSpec, VideoSource, WebRtcVideoSender};

    #[tokio::test]
    #[ignore = "requires live Docker Jitsi stack (`./docker/jitsi-ctl.sh up`)"]
    async fn live_jitsi_e2ee_sframe_interop_e2e() {
        let out_dir = init_env("jitsi");
        let url = std::env::var("CONFLUX_LIVE_JITSI_URL").unwrap_or_else(|_| {
            format!(
                "https://localhost:8444/conflux-jitsi-e2ee-{}",
                jiff::Timestamp::now().as_millisecond()
            )
        });

        let mut alice = JitsiBackend::new().expect("Alice Jitsi");
        let mut bob = JitsiBackend::new().expect("Bob Jitsi");
        let mut eve = JitsiBackend::new().expect("Eve Jitsi");
        alice.join(&url, "Alice E2EE").await.expect("Alice join");
        bob.join(&url, "Bob E2EE").await.expect("Bob join");
        eve.join(&url, "Eve WrongKey").await.expect("Eve join");
        assert!(
            wait_for(12, || async {
                alice.participants().await.len() >= 2 && bob.participants().await.len() >= 2
            })
            .await,
            "[JITSI-E2EE] Roster sync timed out"
        );

        conflux_media::set_global_e2ee_passphrase(Some("conflux-jitsi-e2ee-2026".into()));
        let bridge_a = alice.start_webrtc_media().await.unwrap().unwrap();
        let bridge_b = bob.start_webrtc_media().await.unwrap().unwrap();
        conflux_media::set_global_e2ee_passphrase(Some("wrong-jitsi-key".into()));
        let bridge_e = eve.start_webrtc_media().await.unwrap().unwrap();
        conflux_media::set_global_e2ee_passphrase(None);

        let e2ee_a = bridge_a.e2ee.clone().expect("Alice E2EE");
        let e2ee_b = bridge_b.e2ee.clone().expect("Bob E2EE");
        let e2ee_e = bridge_e.e2ee.clone().expect("Eve E2EE");

        let (_col_a, ta) = E2eeCollector::spawn(bridge_a.inbound_rx);
        let (col_b, tb) = E2eeCollector::spawn(bridge_b.inbound_rx);
        let (col_e, te) = E2eeCollector::spawn(bridge_e.inbound_rx);

        assert!(
            wait_for(10, || async {
                !bridge_a.negotiated_simulcast_rids.borrow().is_empty()
            })
            .await,
            "[JITSI-E2EE] Timed out waiting for Jicofo session-initiate SDP negotiation"
        );
        let mut aud_a =
            SyntheticWebRtcProducer::start(bridge_a.outbound_tx.clone(), true, false, 640, 480, 15)
                .expect("Alice audio");
        let negotiated_codec = *bridge_a.negotiated_video_codec.borrow();
        let sim_specs = SimulcastLayerSpec::default_webcam_layers(1280, 720, 20);
        let cam_a = WebRtcVideoSender::start_with_simulcast(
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
        .expect("Alice cam");
        println!(
            "[JITSI-E2EE] Alice negotiated JVB codec={negotiated_codec:?} encoder={}",
            cam_a.encoder_name()
        );
        cam_a.set_keyframe_flag(Arc::clone(&bridge_a.keyframe_requested));
        cam_a.set_quality_controller(Arc::clone(&bridge_a.quality));
        cam_a.set_sfu_subscribed_mask(Arc::clone(&bridge_a.sfu_subscribed_simulcast_mask));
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

        let ok = wait_for(18, || async {
            let (a_cnt, rms) = col_b.decoded_audio_rms().await;
            let v_cnt = col_b.decoded_video_count(&out_dir, "jitsi_bob").await;
            let st_b = e2ee_b.stats();
            let st_e = e2ee_e.stats();
            a_cnt >= 15
                && rms > 0.01
                && v_cnt >= 5
                && st_b.decrypted_frames >= 20
                && st_e.decrypt_failures >= 10
        })
        .await;
        let (b_aud, b_rms) = col_b.decoded_audio_rms().await;
        let b_vid = col_b.decoded_video_count(&out_dir, "jitsi_bob").await;
        let (e_aud, _) = col_e.decoded_audio_rms().await;
        let e_vid = col_e.decoded_video_count(&out_dir, "jitsi_eve").await;
        println!(
            "[JITSI-E2EE] alice={:?}\n  bob={:?} (aud={b_aud} rms={b_rms:.3} vid={b_vid})\n  eve={:?} (aud={e_aud} vid={e_vid})",
            e2ee_a.stats(),
            e2ee_b.stats(),
            e2ee_e.stats()
        );
        assert!(ok, "[JITSI-E2EE] Live JVB SFrame E2EE verification failed");
        assert_eq!(e2ee_b.stats().decrypt_failures, 0);
        assert_eq!(e2ee_e.stats().decrypted_frames, 0);
        assert_eq!(e_aud, 0);
        assert_eq!(e_vid, 0);

        drop(cam_a);
        aud_a.stop();
        let _ = bridge_a.cmd_tx.send(WebRtcMediaCommand::Close).await;
        let _ = bridge_b.cmd_tx.send(WebRtcMediaCommand::Close).await;
        let _ = bridge_e.cmd_tx.send(WebRtcMediaCommand::Close).await;
        ta.abort();
        tb.abort();
        te.abort();
        let _ = alice.leave().await;
        let _ = bob.leave().await;
        let _ = eve.leave().await;
        println!(
            "[JITSI-E2EE] === PASS: Live Jitsi JVB SFrame E2EE + Wrong-Key Rejection verified! ==="
        );
    }
}

#[cfg(feature = "protocol-matrix")]
mod matrix_e2ee {
    use super::*;
    use conflux_matrix::backend::MatrixBackend;

    #[tokio::test]
    #[ignore = "requires live Docker MatrixRTC stack (`./docker/matrix-ctl.sh up`)"]
    async fn live_matrix_e2ee_sframe_interop_e2e() {
        let out_dir = init_env("matrix");
        let room_url = std::env::var("CONFLUX_LIVE_MATRIX_URL").unwrap_or_else(|_| {
            format!(
                "matrix://localhost:8445/conflux-matrix-e2ee-{}",
                jiff::Timestamp::now().as_millisecond()
            )
        });

        let mut alice = MatrixBackend::new().expect("Alice Matrix");
        let mut bob = MatrixBackend::new().expect("Bob Matrix");
        let mut eve = MatrixBackend::new().expect("Eve Matrix");
        conflux_media::set_global_e2ee_passphrase(Some("conflux-matrix-e2ee-2026".into()));
        alice
            .join(&room_url, "Alice E2EE")
            .await
            .expect("Alice join");
        bob.join(&room_url, "Bob E2EE").await.expect("Bob join");
        conflux_media::set_global_e2ee_passphrase(Some("wrong-matrix-key".into()));
        eve.join(&room_url, "Eve WrongKey").await.expect("Eve join");
        conflux_media::set_global_e2ee_passphrase(None);
        assert!(
            wait_for(12, || async {
                alice.participants().await.len() >= 2 && bob.participants().await.len() >= 2
            })
            .await,
            "[MATRIX-E2EE] Roster sync timed out"
        );

        let bridge_a = alice.start_webrtc_media().await.unwrap().unwrap();
        let bridge_b = bob.start_webrtc_media().await.unwrap().unwrap();
        let bridge_e = eve.start_webrtc_media().await.unwrap().unwrap();

        let e2ee_a = bridge_a.e2ee.clone().expect("Alice E2EE");
        let e2ee_b = bridge_b.e2ee.clone().expect("Bob E2EE");
        let e2ee_e = bridge_e.e2ee.clone().expect("Eve E2EE");

        let (_col_a, ta) = E2eeCollector::spawn(bridge_a.inbound_rx);
        let (col_b, tb) = E2eeCollector::spawn(bridge_b.inbound_rx);
        let (col_e, te) = E2eeCollector::spawn(bridge_e.inbound_rx);

        let mut prod_a =
            SyntheticWebRtcProducer::start(bridge_a.outbound_tx.clone(), true, false, 640, 480, 15)
                .expect("Alice audio");
        let codec_a = *bridge_a.negotiated_video_codec.borrow();
        let ss_a = conflux_media::WebRtcVideoSender::start_with_codec(
            conflux_media::VideoSource::TestPattern,
            bridge_a.outbound_tx.clone(),
            WebRtcMediaKind::ScreenVideo,
            codec_a,
            None,
            None,
            1280,
            720,
            15,
        )
        .expect("Alice screen");
        ss_a.set_keyframe_flag(Arc::clone(&bridge_a.screen_keyframe_requested));
        let _ = bridge_a
            .cmd_tx
            .send(WebRtcMediaCommand::SetMicMuted(false))
            .await;
        let _ = bridge_a
            .cmd_tx
            .send(WebRtcMediaCommand::SetScreenShareActive {
                active: true,
                width: 1280,
                height: 720,
                has_audio: false,
            })
            .await;

        let ok = wait_for(15, || async {
            let (a_cnt, rms) = col_b.decoded_audio_rms().await;
            let v_cnt = col_b.decoded_video_count(&out_dir, "matrix_bob").await;
            let st_b = e2ee_b.stats();
            let st_e = e2ee_e.stats();
            a_cnt >= 15
                && rms > 0.01
                && v_cnt >= 5
                && st_b.decrypted_frames >= 20
                && st_e.decrypt_failures >= 10
        })
        .await;
        let (b_aud, b_rms) = col_b.decoded_audio_rms().await;
        let b_vid = col_b.decoded_video_count(&out_dir, "matrix_bob").await;
        let (e_aud, _) = col_e.decoded_audio_rms().await;
        let e_vid = col_e.decoded_video_count(&out_dir, "matrix_eve").await;
        println!(
            "[MATRIX-E2EE] alice={:?}\n  bob={:?} (aud={b_aud} rms={b_rms:.3} vid={b_vid})\n  eve={:?} (aud={e_aud} vid={e_vid})",
            e2ee_a.stats(),
            e2ee_b.stats(),
            e2ee_e.stats()
        );
        assert!(
            ok,
            "[MATRIX-E2EE] Live MatrixRTC SFrame E2EE verification failed"
        );
        assert_eq!(e2ee_b.stats().decrypt_failures, 0);
        assert_eq!(e2ee_e.stats().decrypted_frames, 0);
        assert_eq!(e_aud, 0);
        assert_eq!(e_vid, 0);

        drop(ss_a);
        prod_a.stop();
        let _ = bridge_a.cmd_tx.send(WebRtcMediaCommand::Close).await;
        let _ = bridge_b.cmd_tx.send(WebRtcMediaCommand::Close).await;
        let _ = bridge_e.cmd_tx.send(WebRtcMediaCommand::Close).await;
        ta.abort();
        tb.abort();
        te.abort();
        let _ = alice.leave().await;
        let _ = bob.leave().await;
        let _ = eve.leave().await;
        println!(
            "[MATRIX-E2EE] === PASS: Live MatrixRTC SFrame E2EE + Wrong-Key Rejection verified! ==="
        );
    }
}

#[cfg(feature = "protocol-bbb")]
mod bbb4_e2ee {
    use super::*;
    use conflux_bbb::backend::BbbBackend;

    fn create_bbb4_join_url(meeting_id: &str, name: &str, role: &str) -> String {
        let script = PathBuf::from(env!("CARGO_MANIFEST_DIR"))
            .parent()
            .unwrap()
            .parent()
            .unwrap()
            .join("docker/bbb-ctl.sh");
        let out = std::process::Command::new(&script)
            .args(["create-join", "v4", meeting_id, name, role])
            .output()
            .expect("invoke docker/bbb-ctl.sh create-join v4");
        assert!(
            out.status.success(),
            "docker/bbb-ctl.sh create-join v4 failed: {}",
            String::from_utf8_lossy(&out.stderr)
        );
        String::from_utf8_lossy(&out.stdout).trim().to_string()
    }

    #[tokio::test]
    #[ignore = "requires live Docker BBB 4.0 stack (`./docker/bbb-ctl.sh up v4`)"]
    async fn live_bbb4_e2ee_sframe_interop_e2e() {
        let out_dir = init_env("bbb4");
        let meeting_id = format!(
            "conflux-bbb4-e2ee-{}",
            jiff::Timestamp::now().as_millisecond()
        );
        let url_a = std::env::var("CONFLUX_BBB4_ALICE_URL")
            .unwrap_or_else(|_| create_bbb4_join_url(&meeting_id, "Alice E2EE", "MODERATOR"));
        let url_b = std::env::var("CONFLUX_BBB4_BOB_URL")
            .unwrap_or_else(|_| create_bbb4_join_url(&meeting_id, "Bob E2EE", "VIEWER"));
        let url_e = std::env::var("CONFLUX_BBB4_EVE_URL")
            .unwrap_or_else(|_| create_bbb4_join_url(&meeting_id, "Eve WrongKey", "VIEWER"));

        let mut alice = BbbBackend::new().expect("Alice BBB4");
        let mut bob = BbbBackend::new().expect("Bob BBB4");
        let mut eve = BbbBackend::new().expect("Eve BBB4");
        alice
            .join(&url_a, "Alice E2EE")
            .await
            .expect("Alice BBB4 join");
        bob.join(&url_b, "Bob E2EE").await.expect("Bob BBB4 join");
        eve.join(&url_e, "Eve WrongKey")
            .await
            .expect("Eve BBB4 join");

        assert!(
            wait_for(15, || async {
                alice.participants().await.len() >= 2 && bob.participants().await.len() >= 2
            })
            .await,
            "[BBB4-E2EE] Roster sync timed out"
        );

        // BbbBackend connects its LiveKitSession inside `start_webrtc_media()`, which reads
        // the process-wide E2EE passphrase (`LIVEKIT_E2EE_SALT`).
        conflux_media::set_global_e2ee_passphrase(Some("conflux-bbb4-e2ee-2026".into()));
        let bridge_a = alice.start_webrtc_media().await.unwrap().unwrap();
        let bridge_b = bob.start_webrtc_media().await.unwrap().unwrap();
        conflux_media::set_global_e2ee_passphrase(Some("wrong-bbb4-key".into()));
        let bridge_e = eve.start_webrtc_media().await.unwrap().unwrap();
        conflux_media::set_global_e2ee_passphrase(None);

        let e2ee_a = bridge_a.e2ee.clone().expect("Alice BBB4 E2EE");
        let e2ee_b = bridge_b.e2ee.clone().expect("Bob BBB4 E2EE");
        let e2ee_e = bridge_e.e2ee.clone().expect("Eve BBB4 E2EE");

        let (_col_a, ta) = E2eeCollector::spawn(bridge_a.inbound_rx);
        let (col_b, tb) = E2eeCollector::spawn(bridge_b.inbound_rx);
        let (col_e, te) = E2eeCollector::spawn(bridge_e.inbound_rx);

        let mut prod_a =
            SyntheticWebRtcProducer::start(bridge_a.outbound_tx.clone(), true, false, 640, 480, 15)
                .expect("Alice audio");
        let codec_a = *bridge_a.negotiated_video_codec.borrow();
        let ss_a = conflux_media::WebRtcVideoSender::start_with_codec(
            conflux_media::VideoSource::TestPattern,
            bridge_a.outbound_tx.clone(),
            WebRtcMediaKind::ScreenVideo,
            codec_a,
            None,
            None,
            1280,
            720,
            15,
        )
        .expect("Alice screen");
        ss_a.set_keyframe_flag(Arc::clone(&bridge_a.screen_keyframe_requested));
        let _ = bridge_a
            .cmd_tx
            .send(WebRtcMediaCommand::SetMicMuted(false))
            .await;
        let _ = bridge_a
            .cmd_tx
            .send(WebRtcMediaCommand::SetScreenShareActive {
                active: true,
                width: 1280,
                height: 720,
                has_audio: false,
            })
            .await;

        let ok = wait_for(18, || async {
            let (a_cnt, rms) = col_b.decoded_audio_rms().await;
            let v_cnt = col_b.decoded_video_count(&out_dir, "bbb4_bob").await;
            let st_b = e2ee_b.stats();
            let st_e = e2ee_e.stats();
            a_cnt >= 15
                && rms > 0.01
                && v_cnt >= 5
                && st_b.decrypted_frames >= 20
                && st_e.decrypt_failures >= 10
        })
        .await;
        let (b_aud, b_rms) = col_b.decoded_audio_rms().await;
        let b_vid = col_b.decoded_video_count(&out_dir, "bbb4_bob").await;
        let (e_aud, _) = col_e.decoded_audio_rms().await;
        let e_vid = col_e.decoded_video_count(&out_dir, "bbb4_eve").await;
        println!(
            "[BBB4-E2EE] Phase 1 (key #0):\n  alice={:?}\n  bob={:?} (aud={b_aud} rms={b_rms:.3} vid={b_vid})\n  eve={:?} (aud={e_aud} vid={e_vid})",
            e2ee_a.stats(),
            e2ee_b.stats(),
            e2ee_e.stats()
        );
        assert!(
            ok,
            "[BBB4-E2EE] Live BBB 4.0 SFrame E2EE verification failed"
        );
        assert_eq!(e2ee_b.stats().decrypt_failures, 0);
        assert_eq!(e2ee_e.stats().decrypted_frames, 0);
        assert_eq!(e_aud, 0);
        assert_eq!(e_vid, 0);

        // Phase 2: Mid-call HKDF key ratchet (key_index 0 -> 1); Bob auto-ratchets RX without
        // mutating Bob's separated local TX key_index (`SEC-02`).
        let new_idx = e2ee_a.ratchet_active_key();
        assert_eq!(new_idx, 1);
        col_b.clear().await;
        bridge_a
            .screen_keyframe_requested
            .store(true, std::sync::atomic::Ordering::Relaxed);
        let dec_before = e2ee_b.stats().decrypted_frames;
        let ratchet_ok = wait_for(12, || async {
            let (a_cnt, rms) = col_b.decoded_audio_rms().await;
            let v_cnt = col_b
                .decoded_video_count(&out_dir, "bbb4_bob_ratchet")
                .await;
            e2ee_b.stats().decrypted_frames >= dec_before + 15
                && a_cnt >= 10
                && rms > 0.01
                && v_cnt >= 3
        })
        .await;
        println!(
            "[BBB4-E2EE] Phase 2 (ratchet key #{new_idx}): bob={:?}",
            e2ee_b.stats()
        );
        assert!(
            ratchet_ok && e2ee_b.stats().decrypt_failures == 0,
            "[BBB4-E2EE] Live HKDF key ratchet failed on Bob"
        );

        drop(ss_a);
        prod_a.stop();
        let _ = bridge_a.cmd_tx.send(WebRtcMediaCommand::Close).await;
        let _ = bridge_b.cmd_tx.send(WebRtcMediaCommand::Close).await;
        let _ = bridge_e.cmd_tx.send(WebRtcMediaCommand::Close).await;
        ta.abort();
        tb.abort();
        te.abort();
        let _ = alice.leave().await;
        let _ = bob.leave().await;
        let _ = eve.leave().await;
        println!(
            "[BBB4-E2EE] === PASS: Live BBB 4.0 LiveKit SFrame E2EE + Ratchet + Wrong-Key Rejection verified! ==="
        );
    }
}
