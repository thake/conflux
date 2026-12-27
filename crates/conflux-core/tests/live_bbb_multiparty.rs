//! Multi-Participant & Media Toggle State-Machine Integration Suite for BigBlueButton 3.0 & 4.0.
//!
//! Spawns 3–4 concurrent pure-Rust Conflux clients (`BbbBackend::start_webrtc_media()`) in the same
//! real BBB 3.0 (`bbb-webrtc-sfu` / mediasoup + FreeSWITCH) or BBB 4.0 (`LiveKit`) room and exercises:
//!   1. 3-participant concurrent audio + webcam (no screenshare)
//!   2. Audio mute/unmute cycling (`unmuted -> muted -> unmuted`) without dropping video
//!   3. Video toggle cycling (`ON -> OFF -> ON -> OFF -> ON`, no screenshare)
//!   4. Screen share WITH active camera (`Cam ON -> Start SS -> Stop SS -> Cam ON`)
//!   5. Screen share WITHOUT camera (`Cam OFF -> Start SS #1 -> Stop SS -> Start SS #2`)
//!   6. Mid-call participant leave + late joiner discovering already-active Audio + Cam + Screen Share
//!
//! Run via: `./docker/bbb-ctl.sh multiparty [v3|v4|all]`

#![cfg(feature = "protocol-bbb")]

use conflux_core::bbb_backend::BbbBackend;
use conflux_core::{ConferenceEvent, MeetingBackend, WebRtcMediaCommand};
use conflux_media::webrtc::{
    SyntheticWebRtcProducer, WebRtcMediaKind, WebRtcOutboundSample, decode_opus_packets_rms,
    decode_video_frames_to_png,
};
use std::collections::HashMap;
use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::time::Duration;
use tokio::sync::{Mutex, mpsc};

type VideoBuckets = HashMap<String, (String, Vec<Vec<u8>>)>;

struct TestPeer {
    name: String,
    backend: BbbBackend,
    cmd_tx: mpsc::Sender<WebRtcMediaCommand>,
    outbound_tx: mpsc::Sender<WebRtcOutboundSample>,
    audio_producer: Option<SyntheticWebRtcProducer>,
    video_producer: Option<SyntheticWebRtcProducer>,
    screen_producer: Option<SyntheticWebRtcProducer>,
    rx_audio: Arc<Mutex<Vec<Vec<u8>>>>,
    rx_video: Arc<Mutex<VideoBuckets>>,
    ended_keys: Arc<Mutex<Vec<String>>>,
    collector: tokio::task::JoinHandle<()>,
}

#[derive(Debug)]
struct DecodedTrack {
    key: String,
    width: u32,
    height: u32,
    decoded_frames: usize,
    mean_luma: f64,
}

impl TestPeer {
    async fn join(url: &str, name: &str) -> Self {
        let mut backend = BbbBackend::new().expect("BbbBackend::new");
        let mut events = backend.subscribe();
        backend
            .join(url, name)
            .await
            .unwrap_or_else(|e| panic!("[{name}] join failed: {e}"));

        let mut media_ready = false;
        let deadline = tokio::time::Instant::now() + Duration::from_secs(15);
        while tokio::time::Instant::now() < deadline {
            if let Ok(Ok(ConferenceEvent::ServerInfo {
                media_ready: ready, ..
            })) = tokio::time::timeout(Duration::from_millis(250), events.recv()).await
                && ready
                && (backend.inner().livekit_connection_info().await.is_ok()
                    || backend.inner().screenshare_context().await.is_some())
            {
                media_ready = true;
                break;
            }
        }
        assert!(
            media_ready,
            "[{name}] BBB media bridge did not become ready"
        );

        let bridge = backend
            .start_webrtc_media()
            .await
            .unwrap_or_else(|e| panic!("[{name}] start_webrtc_media failed: {e}"))
            .expect("expected ConferenceMediaBridge");

        let rx_audio = Arc::new(Mutex::new(Vec::new()));
        let rx_video = Arc::new(Mutex::new(HashMap::new()));
        let ended_keys = Arc::new(Mutex::new(Vec::new()));
        let rx_a = Arc::clone(&rx_audio);
        let rx_v = Arc::clone(&rx_video);
        let ended_bg = Arc::clone(&ended_keys);
        let mut inbound_rx = bridge.inbound_rx;
        let collector = tokio::spawn(async move {
            loop {
                let sample = match inbound_rx.recv().await {
                    Ok(s) => s,
                    Err(tokio::sync::broadcast::error::RecvError::Lagged(_)) => continue,
                    Err(tokio::sync::broadcast::error::RecvError::Closed) => break,
                };
                if sample.is_ended() {
                    let key = sample.label.unwrap_or(sample.mid);
                    ended_bg.lock().await.push(key);
                    continue;
                }
                let Some((codec, data, _)) = sample.as_media() else {
                    continue;
                };
                match sample.kind {
                    WebRtcMediaKind::Audio | WebRtcMediaKind::ScreenAudio => {
                        let mut g = rx_a.lock().await;
                        if g.len() < 400 {
                            g.push(data.to_vec());
                        }
                    }
                    WebRtcMediaKind::Video | WebRtcMediaKind::ScreenVideo => {
                        let key = sample
                            .label
                            .clone()
                            .unwrap_or_else(|| format!("mid_{}", sample.mid));
                        let mut g = rx_v.lock().await;
                        let entry = g
                            .entry(key)
                            .or_insert_with(|| (codec.to_string(), Vec::new()));
                        if entry.1.len() < 120 {
                            entry.1.push(data.to_vec());
                        }
                    }
                }
            }
        });

        Self {
            name: name.to_string(),
            backend,
            cmd_tx: bridge.cmd_tx,
            outbound_tx: bridge.outbound_tx,
            audio_producer: None,
            video_producer: None,
            screen_producer: None,
            rx_audio,
            rx_video,
            ended_keys,
            collector,
        }
    }

    async fn set_mic(&mut self, unmuted: bool) {
        if unmuted && self.audio_producer.is_none() {
            let prod =
                SyntheticWebRtcProducer::start(self.outbound_tx.clone(), true, false, 640, 480, 20)
                    .expect("audio producer");
            self.audio_producer = Some(prod);
        }
        let _ = self
            .cmd_tx
            .send(WebRtcMediaCommand::SetMicMuted(!unmuted))
            .await;
    }

    async fn set_camera(&mut self, active: bool, pattern: &str) {
        if let Some(mut p) = self.video_producer.take() {
            p.stop();
        }
        if active {
            let prod = SyntheticWebRtcProducer::start_with_pattern(
                self.outbound_tx.clone(),
                false,
                true,
                640,
                480,
                20,
                pattern,
            )
            .expect("camera producer");
            self.video_producer = Some(prod);
        }
        let _ = self
            .cmd_tx
            .send(WebRtcMediaCommand::SetCameraActive {
                active,
                width: if active { 640 } else { 0 },
                height: if active { 480 } else { 0 },
            })
            .await;
    }

    async fn set_screenshare(&mut self, active: bool, pattern: &str) {
        if let Some(mut p) = self.screen_producer.take() {
            p.stop();
        }
        if active {
            let prod = SyntheticWebRtcProducer::start_screenshare_with_pattern(
                self.outbound_tx.clone(),
                1280,
                720,
                15,
                pattern,
            )
            .expect("screenshare producer");
            self.screen_producer = Some(prod);
        }
        let _ = self
            .cmd_tx
            .send(WebRtcMediaCommand::SetScreenShareActive {
                active,
                width: if active { 1280 } else { 0 },
                height: if active { 720 } else { 0 },
                has_audio: false,
            })
            .await;
    }

    async fn reset_rx(&self) {
        self.rx_audio.lock().await.clear();
        self.rx_video.lock().await.clear();
        self.ended_keys.lock().await.clear();
    }

    async fn decode_audio_rms(&self) -> (usize, f64) {
        let pkts = self.rx_audio.lock().await.clone();
        if pkts.is_empty() {
            return (0, 0.0);
        }
        let (_, rms) = decode_opus_packets_rms(&pkts).unwrap_or((0, 0.0));
        (pkts.len(), rms)
    }

    async fn decode_video_tracks(&self, out_dir: &Path, tag: &str) -> Vec<DecodedTrack> {
        let tracks = self.rx_video.lock().await.clone();
        let mut out = Vec::new();
        for (idx, (key, (codec, frames))) in tracks.iter().enumerate() {
            if frames.is_empty() {
                continue;
            }
            let safe: String = format!("{}_{}_{}_{}", tag, self.name, idx, key)
                .chars()
                .map(|c| {
                    if c.is_ascii_alphanumeric() || c == '_' || c == '-' {
                        c
                    } else {
                        '_'
                    }
                })
                .collect();
            let png = out_dir.join(format!("{safe}.png"));
            if let Ok((w, h, n_dec, luma)) = decode_video_frames_to_png(codec, frames, &png)
                && n_dec > 0
                && w > 0
                && h > 0
            {
                out.push(DecodedTrack {
                    key: key.clone(),
                    width: w,
                    height: h,
                    decoded_frames: n_dec,
                    mean_luma: luma,
                });
            }
        }
        out
    }

    async fn leave(mut self) {
        if let Some(mut p) = self.screen_producer.take() {
            p.stop();
        }
        if let Some(mut p) = self.video_producer.take() {
            p.stop();
        }
        if let Some(mut p) = self.audio_producer.take() {
            p.stop();
        }
        self.collector.abort();
        let _ = self.cmd_tx.send(WebRtcMediaCommand::Close).await;
        tokio::time::sleep(Duration::from_millis(250)).await;
        let _ = self.backend.leave().await;
    }
}

fn has_live_track_matching(tracks: &[DecodedTrack], needle: &str) -> bool {
    let n = needle.to_ascii_lowercase();
    tracks.iter().any(|t| {
        t.key.to_ascii_lowercase().contains(&n) && t.decoded_frames > 0 && t.mean_luma > 3.0
    })
}

fn has_live_screenshare(tracks: &[DecodedTrack]) -> bool {
    tracks.iter().any(|t| {
        let k = t.key.to_ascii_lowercase();
        (k.contains("screen") || t.width >= 1000) && t.decoded_frames > 0 && t.mean_luma > 3.0
    })
}

#[tokio::test]
#[ignore]
async fn live_bbb_multiparty_toggle_matrix() {
    let _ = tracing_subscriber::fmt()
        .with_env_filter(
            tracing_subscriber::EnvFilter::try_from_default_env().unwrap_or_else(|_| {
                "info,conflux_bbb=info,conflux_core=info,conflux_media=info".into()
            }),
        )
        .try_init();

    conflux_media::init().expect("GStreamer init");

    let url_alice = std::env::var("CONFLUX_MP_URL_ALICE").expect("set CONFLUX_MP_URL_ALICE");
    let url_bob = std::env::var("CONFLUX_MP_URL_BOB").expect("set CONFLUX_MP_URL_BOB");
    let url_carol = std::env::var("CONFLUX_MP_URL_CAROL").expect("set CONFLUX_MP_URL_CAROL");
    let url_dave = std::env::var("CONFLUX_MP_URL_DAVE").expect("set CONFLUX_MP_URL_DAVE");
    let out_dir = PathBuf::from(
        std::env::var("CONFLUX_MP_OUT_DIR").unwrap_or_else(|_| "/tmp/conflux-multiparty".into()),
    );
    let _ = std::fs::create_dir_all(&out_dir);

    println!("\n[MP] === SCENARIO 1: 3-Participant Concurrent Audio + Video (NO screenshare) ===");
    let mut alice = TestPeer::join(&url_alice, "Alice").await;
    let mut bob = TestPeer::join(&url_bob, "Bob").await;
    let mut carol = TestPeer::join(&url_carol, "Carol").await;

    alice.set_mic(true).await;
    bob.set_mic(true).await;
    carol.set_mic(true).await;
    alice.set_camera(true, "smpte").await;
    bob.set_camera(true, "checkers-8").await;
    carol.set_camera(true, "circular").await;

    tokio::time::sleep(Duration::from_secs(6)).await;

    for (peer, expected_peers) in [
        (&alice, ["Bob", "Carol"]),
        (&bob, ["Alice", "Carol"]),
        (&carol, ["Alice", "Bob"]),
    ] {
        let (a_pkts, a_rms) = peer.decode_audio_rms().await;
        let v_tracks = peer.decode_video_tracks(&out_dir, "s1").await;
        println!(
            "[MP][S1] {} RX: audio=({} pkts, rms={:.4}) video={:?}",
            peer.name, a_pkts, a_rms, v_tracks
        );
        assert!(
            a_pkts >= 20 && a_rms > 0.005,
            "[S1] {} expected non-silent audio, got pkts={} rms={:.4}",
            peer.name,
            a_pkts,
            a_rms
        );
        for exp in expected_peers {
            assert!(
                has_live_track_matching(&v_tracks, exp),
                "[S1] {} missing decoded webcam from {exp}! got={v_tracks:?}",
                peer.name
            );
        }
    }
    println!("[MP][S1] PASS: All 3 participants decoded audio + both remote webcams!");

    println!(
        "\n[MP] === SCENARIO 2: Audio Mute/Unmute Toggle Cycle (ON -> OFF -> ON) w/ Video Active ==="
    );
    alice.set_mic(false).await;
    tokio::time::sleep(Duration::from_millis(1500)).await;
    alice.set_mic(true).await;
    bob.reset_rx().await;
    carol.reset_rx().await;
    tokio::time::sleep(Duration::from_secs(4)).await;

    for peer in [&bob, &carol] {
        let (a_pkts, a_rms) = peer.decode_audio_rms().await;
        let v_tracks = peer.decode_video_tracks(&out_dir, "s2").await;
        println!(
            "[MP][S2] {} RX after Alice mic toggle: audio=({} pkts, rms={:.4}) video={:?}",
            peer.name, a_pkts, a_rms, v_tracks
        );
        assert!(
            a_pkts >= 20 && a_rms > 0.005,
            "[S2] {} expected fresh non-silent audio after Alice unmute",
            peer.name
        );
        assert!(
            has_live_track_matching(&v_tracks, "Alice"),
            "[S2] {} lost Alice's webcam during audio mute/unmute cycle! got={v_tracks:?}",
            peer.name
        );
    }
    println!("[MP][S2] PASS: Audio mute/unmute cycle preserved live audio & video!");

    println!(
        "\n[MP] === SCENARIO 3: Video Toggle Cycle (ON -> OFF -> ON -> OFF -> ON, NO screenshare) ==="
    );
    for cycle in 1..=2 {
        alice.set_camera(false, "smpte").await;
        tokio::time::sleep(Duration::from_millis(2200)).await;
        bob.reset_rx().await;
        carol.reset_rx().await;
        tokio::time::sleep(Duration::from_millis(1500)).await;
        for peer in [&bob, &carol] {
            let v_off = peer
                .decode_video_tracks(&out_dir, &format!("s3_off_{cycle}"))
                .await;
            assert!(
                !has_live_track_matching(&v_off, "Alice"),
                "[S3 cycle {cycle}] {} still received frames from Alice while camera was OFF! got={v_off:?}",
                peer.name
            );
        }

        alice.set_camera(true, "smpte").await;
        bob.reset_rx().await;
        carol.reset_rx().await;
        tokio::time::sleep(Duration::from_secs(5)).await;
        for peer in [&bob, &carol] {
            let v_on = peer
                .decode_video_tracks(&out_dir, &format!("s3_on_{cycle}"))
                .await;
            println!(
                "[MP][S3 cycle {cycle}] {} RX after Alice cam re-enable: {:?}",
                peer.name, v_on
            );
            assert!(
                has_live_track_matching(&v_on, "Alice"),
                "[S3 cycle {cycle}] {} did NOT decode Alice's re-enabled camera! got={v_on:?}",
                peer.name
            );
        }
    }
    println!("[MP][S3] PASS: 2x Camera OFF -> ON cycles recovered cleanly for all receivers!");

    println!(
        "\n[MP] === SCENARIO 4: Screen Share WITH Active Camera (Cam ON -> Start SS -> Stop SS -> Cam ON) ==="
    );
    alice.set_screenshare(true, "smpte").await;
    bob.reset_rx().await;
    carol.reset_rx().await;
    tokio::time::sleep(Duration::from_secs(6)).await;

    for peer in [&bob, &carol] {
        let v_ss = peer.decode_video_tracks(&out_dir, "s4_ss").await;
        println!(
            "[MP][S4] {} RX during Alice SS (from Cam ON): {:?}",
            peer.name, v_ss
        );
        assert!(
            has_live_screenshare(&v_ss),
            "[S4] {} did NOT decode Alice's Screen Share! got={v_ss:?}",
            peer.name
        );
    }

    alice.set_screenshare(false, "smpte").await;
    tokio::time::sleep(Duration::from_millis(1800)).await;
    alice.set_camera(true, "smpte").await;
    bob.reset_rx().await;
    carol.reset_rx().await;
    tokio::time::sleep(Duration::from_secs(5)).await;

    for peer in [&bob, &carol] {
        let v_restored = peer.decode_video_tracks(&out_dir, "s4_cam_restored").await;
        println!(
            "[MP][S4] {} RX after Alice Stop SS -> Cam ON: {:?}",
            peer.name, v_restored
        );
        assert!(
            has_live_track_matching(&v_restored, "Alice"),
            "[S4] {} did NOT decode Alice's restored webcam after Stop SS! got={v_restored:?}",
            peer.name
        );
    }
    println!("[MP][S4] PASS: Cam ON -> Screen Share -> Stop SS -> Cam ON worked cleanly!");

    println!(
        "\n[MP] === SCENARIO 5: Screen Share WITHOUT Camera (Cam OFF -> SS #1 -> Stop -> SS #2) ==="
    );
    bob.set_camera(false, "checkers-8").await;
    tokio::time::sleep(Duration::from_millis(1800)).await;

    for ss_round in 1..=2 {
        bob.set_screenshare(true, "smpte").await;
        alice.reset_rx().await;
        carol.reset_rx().await;
        tokio::time::sleep(Duration::from_secs(6)).await;
        for peer in [&alice, &carol] {
            let v_ss = peer
                .decode_video_tracks(&out_dir, &format!("s5_ss_{ss_round}"))
                .await;
            println!(
                "[MP][S5 round {ss_round}] {} RX during Bob SS (Cam OFF): {:?}",
                peer.name, v_ss
            );
            assert!(
                has_live_screenshare(&v_ss),
                "[S5 round {ss_round}] {} did NOT decode Bob's Screen Share! got={v_ss:?}",
                peer.name
            );
        }
        if ss_round == 1 {
            bob.set_screenshare(false, "smpte").await;
            tokio::time::sleep(Duration::from_millis(2200)).await;
        }
    }
    println!("[MP][S5] PASS: Cam OFF -> SS #1 -> Stop -> SS #2 worked cleanly!");

    println!(
        "\n[MP] === SCENARIO 6: Mid-Call Leave (Carol) + Late Joiner (Dave) w/ Active Cam + SS + Audio ==="
    );
    carol.leave().await;
    tokio::time::sleep(Duration::from_millis(1500)).await;

    let dave = TestPeer::join(&url_dave, "Dave").await;
    tokio::time::sleep(Duration::from_secs(6)).await;

    let (d_pkts, d_rms) = dave.decode_audio_rms().await;
    let d_tracks = dave.decode_video_tracks(&out_dir, "s6_dave").await;
    println!(
        "[MP][S6] Late-joiner Dave RX: audio=({} pkts, rms={:.4}) video={:?}",
        d_pkts, d_rms, d_tracks
    );
    assert!(
        d_pkts >= 20 && d_rms > 0.005,
        "[S6] Late-joiner Dave expected live Opus audio, got pkts={} rms={:.4}",
        d_pkts,
        d_rms
    );
    assert!(
        has_live_track_matching(&d_tracks, "Alice"),
        "[S6] Late-joiner Dave did NOT decode Alice's active webcam! got={d_tracks:?}"
    );
    assert!(
        has_live_screenshare(&d_tracks),
        "[S6] Late-joiner Dave did NOT decode Bob's active Screen Share! got={d_tracks:?}"
    );
    println!(
        "[MP][S6] PASS: Late-joiner Dave discovered & decoded active Audio + Alice Cam + Bob Screen Share!"
    );

    // Clean teardown
    dave.leave().await;
    bob.leave().await;
    alice.leave().await;
    println!("\n[MP] === ALL 6 MULTI-PARTICIPANT & TOGGLE SCENARIOS PASSED! ===");
}

/// Scriptable Conflux peer driven by `docker/verify-conflux-multiparty.mjs` for the
/// 4-participant mixed Official Browser (x2) + Conflux Rust (x2) test.
#[tokio::test]
#[ignore]
async fn live_bbb_mp_browser_peer() {
    let _ = tracing_subscriber::fmt()
        .with_env_filter(
            tracing_subscriber::EnvFilter::try_from_default_env().unwrap_or_else(|_| {
                "info,conflux_bbb=info,conflux_core=info,conflux_media=info".into()
            }),
        )
        .try_init();

    conflux_media::init().expect("GStreamer init");

    let url = std::env::var("CONFLUX_PEER_URL").expect("set CONFLUX_PEER_URL");
    let name = std::env::var("CONFLUX_PEER_NAME").unwrap_or_else(|_| "Conflux Peer".into());
    let pattern = std::env::var("CONFLUX_PEER_PATTERN").unwrap_or_else(|_| "smpte".into());
    let ctrl_dir = PathBuf::from(std::env::var("CONFLUX_PEER_DIR").expect("set CONFLUX_PEER_DIR"));
    let _ = std::fs::create_dir_all(&ctrl_dir);
    let status_file = ctrl_dir.join("status.txt");
    let cmd_file = ctrl_dir.join("cmd.txt");

    let mut peer = TestPeer::join(&url, &name).await;
    peer.set_mic(true).await;
    peer.set_camera(true, &pattern).await;
    let _ = std::fs::write(&status_file, "CAM_ON");

    let mut last_cmd = String::new();
    let deadline = tokio::time::Instant::now() + Duration::from_secs(120);
    while tokio::time::Instant::now() < deadline {
        if let Ok(cmd) = std::fs::read_to_string(&cmd_file) {
            let cmd = cmd.trim().to_string();
            if !cmd.is_empty() && cmd != last_cmd {
                last_cmd = cmd.clone();
                match cmd.as_str() {
                    "CAM_OFF" => {
                        peer.set_camera(false, &pattern).await;
                        let _ = std::fs::write(&status_file, "CAM_OFF");
                    }
                    "CAM_ON" => {
                        peer.set_camera(true, &pattern).await;
                        let _ = std::fs::write(&status_file, "CAM_ON");
                    }
                    "SS_ON" => {
                        peer.set_screenshare(true, "smpte").await;
                        let _ = std::fs::write(&status_file, "SS_ON");
                    }
                    "SS_OFF" => {
                        peer.set_screenshare(false, "smpte").await;
                        let _ = std::fs::write(&status_file, "SS_OFF");
                    }
                    "RESET_RX" => {
                        peer.reset_rx().await;
                        let _ = std::fs::write(&status_file, "RX_RESET");
                    }
                    "DONE" => break,
                    _ => {}
                }
            }
        }
        tokio::time::sleep(Duration::from_millis(150)).await;
    }

    let (a_pkts, a_rms) = peer.decode_audio_rms().await;
    let v_tracks = peer.decode_video_tracks(&ctrl_dir, "rx").await;
    let esc = |s: &str| s.replace('\\', "\\\\").replace('"', "\\\"");
    let items: Vec<String> = v_tracks
        .iter()
        .map(|t| {
            format!(
                r#"{{"key":"{}","width":{},"height":{},"decodedFrames":{},"meanLuma":{:.2}}}"#,
                esc(&t.key),
                t.width,
                t.height,
                t.decoded_frames,
                t.mean_luma
            )
        })
        .collect();
    let json = format!(
        r#"{{"name":"{}","audioPackets":{},"audioRms":{:.5},"videoTracks":[{}]}}"#,
        esc(&name),
        a_pkts,
        a_rms,
        items.join(",")
    );
    let _ = std::fs::write(ctrl_dir.join("result.json"), &json);
    peer.leave().await;
    let _ = std::fs::write(&status_file, "EXITED");
}
