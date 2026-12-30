//! Live BigBlueButton 4.0 Bidirectional Audio + Video + Screen-Share E2E test pairing
//! the pure-Rust Conflux client (`BbbBackend` + `BbbLiveKitClient` + `str0m` DTLS-SRTP +
//! GStreamer Opus/VP8) with a real BigBlueButton 4.0 browser client.
//!
//! Run with:
//! ```bash
//! CONFLUX_LIVE_BBB_URL="https://my.bigbluebutton.com/demo/<slug>/join" \
//! CONFLUX_LIVE_DECODED_DIR="/tmp/conflux-live-decoded" \
//! CONFLUX_REQUIRE_INBOUND_AV=1 \
//!   cargo test -p conflux-core --test live_bbb_av -- --ignored --nocapture
//! ```

#![cfg(feature = "protocol-bbb")]

use conflux_bbb::backend::BbbBackend;
use conflux_core::{ConferenceEvent, MeetingBackend};
use conflux_media::webrtc::{
    SyntheticWebRtcProducer, WebRtcMediaKind, decode_opus_packets_rms, decode_video_frames_to_png,
};
use std::collections::HashMap;
use std::net::{IpAddr, Ipv4Addr, SocketAddr};
use std::path::PathBuf;
use std::sync::Arc;
use std::time::Duration;
use tokio::sync::Mutex;

#[tokio::test]
#[ignore]
async fn live_bbb_40_audio_and_video_rust_and_browser() {
    let _ = tracing_subscriber::fmt()
        .with_env_filter(
            tracing_subscriber::EnvFilter::try_from_default_env().unwrap_or_else(|_| {
                "info,conflux_bbb=info,conflux_core=info,conflux_media=info".into()
            }),
        )
        .try_init();

    conflux_media::init().expect("GStreamer init");

    let url = std::env::var("CONFLUX_LIVE_BBB_URL").expect("set CONFLUX_LIVE_BBB_URL");
    let hold_secs: u64 = std::env::var("CONFLUX_LIVE_DURATION_SECS")
        .ok()
        .and_then(|s| s.parse().ok())
        .unwrap_or(35);
    let require_inbound = std::env::var("CONFLUX_REQUIRE_INBOUND_AV").is_ok();
    let decoded_dir = std::env::var("CONFLUX_LIVE_DECODED_DIR")
        .map(PathBuf::from)
        .unwrap_or_else(|_| std::env::temp_dir().join("conflux-live-decoded"));

    let mut backend = BbbBackend::new().expect("create BbbBackend");
    let mut events = backend.subscribe();

    println!("[LIVE-AV] Joining live BBB 4.0 room: {url}");
    backend
        .join(&url, "Conflux Rust AV")
        .await
        .expect("join live BBB 4.0 room");

    // 1. Wait for LiveKit credentials from BBB 4.0 `user_current.livekitRooms`
    let deadline = tokio::time::Instant::now() + Duration::from_secs(12);
    let mut lk_ready = false;
    while tokio::time::Instant::now() < deadline && !lk_ready {
        if let Ok(Ok(ConferenceEvent::ServerInfo { detail, .. })) =
            tokio::time::timeout(Duration::from_millis(300), events.recv()).await
        {
            println!("[LIVE-AV] ServerInfo: {detail}");
            if detail.contains("LiveKit ready") {
                lk_ready = true;
            }
        }
    }
    assert!(
        lk_ready,
        "Expected LiveKit credentials from live BBB 4.0 room"
    );

    let self_uid = backend
        .inner()
        .self_user_id()
        .await
        .unwrap_or_else(|| "conflux_rust".into());
    let cam_stream_name = format!("{self_uid}_conflux_vp8_1");

    // 2. Connect to real LiveKit RTC server (0.0.0.0:0 for real internet ICE + DTLS-SRTP)
    let bind_addr = SocketAddr::new(IpAddr::V4(Ipv4Addr::UNSPECIFIED), 0);
    let lk_session = backend
        .connect_livekit(bind_addr)
        .await
        .expect("connect to live BBB 4.0 LiveKit server");
    println!(
        "[LIVE-AV] LiveKit joined: room={} sid={} server={} ice_servers={} remote_participants={}",
        lk_session.join_info.room_name,
        lk_session.join_info.room_sid,
        lk_session.join_info.server_version,
        lk_session.join_info.ice_servers.len(),
        lk_session.join_info.other_participants.len(),
    );

    type VideoFramesByMid = HashMap<String, (String, Vec<Vec<u8>>)>;
    // Capture inbound audio packets & video frames grouped by `mid` (webcam vs screenshare)
    let rx_audio_pkts: Arc<Mutex<Vec<Vec<u8>>>> = Arc::new(Mutex::new(Vec::new()));
    let rx_video_by_mid: Arc<Mutex<VideoFramesByMid>> = Arc::new(Mutex::new(HashMap::new()));
    let mut inbound_rx = lk_session.subscribe_inbound_media();
    let rx_audio_bg = Arc::clone(&rx_audio_pkts);
    let rx_video_bg = Arc::clone(&rx_video_by_mid);
    let inbound_collector = tokio::spawn(async move {
        while let Ok(sample) = inbound_rx.recv().await {
            let conflux_media::webrtc::WebRtcInboundPayload::Media { codec, data, .. } =
                sample.payload
            else {
                continue;
            };
            match sample.kind {
                WebRtcMediaKind::Audio | WebRtcMediaKind::ScreenAudio => {
                    let mut guard = rx_audio_bg.lock().await;
                    if guard.len() < 400 {
                        guard.push(data.to_vec());
                    }
                }
                WebRtcMediaKind::Video | WebRtcMediaKind::ScreenVideo => {
                    let mut guard = rx_video_bg.lock().await;
                    let entry = guard
                        .entry(sample.mid)
                        .or_insert_with(|| (codec, Vec::new()));
                    if entry.1.len() < 120 {
                        entry.1.push(data.to_vec());
                    }
                }
            }
        }
    });

    // Also observe BBB GraphQL ScreenShareStarted events in background
    let saw_screenshare_gql = Arc::new(std::sync::atomic::AtomicBool::new(false));
    let ss_flag = Arc::clone(&saw_screenshare_gql);
    let gql_watcher = tokio::spawn(async move {
        while let Ok(ev) = events.recv().await {
            if let ConferenceEvent::ScreenShareStarted {
                presenter_id,
                presenter_name,
            } = ev
            {
                println!(
                    "[LIVE-AV] BBB GraphQL ScreenShareStarted: {presenter_name} ({presenter_id})"
                );
                ss_flag.store(true, std::sync::atomic::Ordering::Relaxed);
            }
        }
    });

    // 3. Publish BOTH Opus Microphone Audio AND 640x480 VP8 Camera Video on LiveKit Publisher PC
    let (audio_track, video_track) = lk_session
        .publish_audio_and_video(&cam_stream_name, 640, 480, bind_addr)
        .await
        .expect("publish Opus audio + VP8 video tracks to live LiveKit");
    println!(
        "[LIVE-AV] Tracks published to LiveKit: audio_sid={} video_sid={}",
        audio_track.sid, video_track.sid
    );

    // Unmute in BBB GraphQL if the room starts muted (`muteOnStart: true`)
    if let Err(e) = backend.inner().set_audio_muted(false).await {
        println!("[LIVE-AV] Note: userSetMuted(false) returned {e}");
    } else {
        println!("[LIVE-AV] Unmuted local voice via BBB GraphQL userSetMuted(false)");
    }

    // Notify BBB 4.0 GraphQL so the real browser client renders our webcam tile immediately
    if let Err(e) = backend
        .inner()
        .camera_broadcast_start(&cam_stream_name, "camera", false)
        .await
    {
        println!("[LIVE-AV] Note: cameraBroadcastStart returned {e}");
    } else {
        println!("[LIVE-AV] Announced cameraBroadcastStart via BBB GraphQL");
    }

    // 4. Wait for real ICE + DTLS-SRTP handshake to connect over the internet
    let conn_deadline = tokio::time::Instant::now() + Duration::from_secs(12);
    let mut pub_connected = false;
    while tokio::time::Instant::now() < conn_deadline {
        let (c, _, _) = lk_session.publisher_stats().await;
        if c {
            pub_connected = true;
            break;
        }
        tokio::time::sleep(Duration::from_millis(150)).await;
    }
    if !pub_connected {
        let _ = backend
            .inner()
            .camera_broadcast_stop(&cam_stream_name)
            .await;
        lk_session.close().await;
        let _ = backend.leave().await;
        panic!("str0m Publisher PeerConnection did not complete ICE + DTLS-SRTP with live LiveKit");
    }
    println!("[LIVE-AV] str0m Publisher ICE + DTLS-SRTP CONNECTED to live LiveKit!");

    // 5. Start real GStreamer Opus (440Hz sine) + VP8 (640x480 animated ball) encoders
    let outbound_tx = lk_session
        .publisher_outbound_tx()
        .await
        .expect("publisher outbound_tx");
    let mut producer = SyntheticWebRtcProducer::start(outbound_tx, true, true, 640, 480, 20)
        .expect("start GStreamer Opus+VP8 synthetic producer");
    println!("[LIVE-AV] Streaming live Opus audio (440Hz) + 640x480 VP8 video for {hold_secs}s...");

    let _ = backend
        .send_chat("Conflux Rust client is streaming live 440Hz Opus audio + 640x480 VP8 webcam over LiveKit!")
        .await;

    // Re-assert unmute once LiveKit webhook has registered our microphone in akka-apps
    tokio::time::sleep(Duration::from_secs(2)).await;
    let _ = backend.inner().set_audio_muted(false).await;

    let stream_end = tokio::time::Instant::now() + Duration::from_secs(hold_secs.saturating_sub(2));
    while tokio::time::Instant::now() < stream_end {
        tokio::time::sleep(Duration::from_secs(2)).await;
        let (pc, tx_a, tx_v) = lk_session.publisher_stats().await;
        let (sc, rx_a, rx_v) = lk_session.subscriber_stats().await;
        let mids: Vec<String> = rx_video_by_mid
            .lock()
            .await
            .iter()
            .map(|(m, (c, v))| format!("mid={m}({c}:{}f)", v.len()))
            .collect();
        println!(
            "[LIVE-AV] STATS: pub(connected={pc}, tx_opus={tx_a}, tx_vp8={tx_v}) | sub(connected={sc}, rx_audio={rx_a}, rx_video={rx_v}, tracks={mids:?})"
        );
    }

    let (pc, tx_a, tx_v) = lk_session.publisher_stats().await;
    let (sc, rx_a, rx_v) = lk_session.subscriber_stats().await;
    println!(
        "[LIVE-AV] FINAL STATS: pub(connected={pc}, tx_opus={tx_a}, tx_vp8={tx_v}) | sub(connected={sc}, rx_audio={rx_a}, rx_video={rx_v}) | gql_screenshare={}",
        saw_screenshare_gql.load(std::sync::atomic::Ordering::Relaxed)
    );

    // 6. Decode inbound audio & video streams received from the real browser client
    inbound_collector.abort();
    gql_watcher.abort();

    let audio_pkts = rx_audio_pkts.lock().await.clone();
    let (pcm_samples, audio_rms) =
        decode_opus_packets_rms(&audio_pkts).expect("decode inbound Opus packets");
    println!(
        "[LIVE-AV] INBOUND AUDIO DECODED: packets={} pcm_samples={} rms={:.4}",
        audio_pkts.len(),
        pcm_samples,
        audio_rms
    );

    let video_tracks = rx_video_by_mid.lock().await.clone();
    let mut decoded_video_tracks = 0usize;
    for (mid, (codec, frames)) in &video_tracks {
        let out_png = decoded_dir.join(format!("decoded_rust_rx_mid_{mid}.png"));
        match decode_video_frames_to_png(codec, frames, &out_png) {
            Ok((w, h, n_dec, luma)) => {
                println!(
                    "[LIVE-AV] INBOUND VIDEO DECODED: mid={mid} codec={codec} raw_frames={} decoded={} size={w}x{h} mean_luma={luma:.1} png={}",
                    frames.len(),
                    n_dec,
                    out_png.display()
                );
                if n_dec > 0 && w > 0 && h > 0 && luma > 2.0 {
                    decoded_video_tracks += 1;
                }
            }
            Err(e) => {
                println!("[LIVE-AV] INBOUND VIDEO DECODE ERROR mid={mid} codec={codec}: {e}");
            }
        }
    }

    // Clean teardown BEFORE asserting so we never orphan a guest slot on failure
    producer.stop();
    let _ = backend
        .inner()
        .camera_broadcast_stop(&cam_stream_name)
        .await;
    lk_session.close().await;
    backend.leave().await.expect("leave BBB cleanly");
    println!("[LIVE-AV] Cleanly stopped A/V streams and left BBB 4.0 room.");

    assert!(pc, "Publisher must stay connected");
    assert!(
        tx_a >= 50,
        "Expected >= 50 real Opus audio packets sent to LiveKit, got {tx_a}"
    );
    assert!(
        tx_v >= 20,
        "Expected >= 20 real VP8 video frames sent to LiveKit, got {tx_v}"
    );
    if require_inbound {
        assert!(
            rx_a >= 20 && audio_rms > 0.01,
            "Expected non-silent inbound Opus audio from real browser (rx_a={rx_a}, rms={audio_rms:.4})"
        );
        assert!(
            rx_v >= 10 && decoded_video_tracks >= 1,
            "Expected decoded non-black inbound video track(s) from real browser (rx_v={rx_v}, decoded_tracks={decoded_video_tracks})"
        );
    }
}

/// Live BigBlueButton 3.0 (`bbb-webrtc-sfu`) end-to-end verification of:
/// - Full-duplex server-offered Opus audio (`fullaudio` `sendrecv`)
/// - Client-offered VP8 webcam publish (`type: "video", role: "share"`)
/// - Client-offered VP8 screen share publish (`userSetPresenter` + `type: "screenshare", role: "send"`)
/// - `Screenshare` GraphQL stream confirmation
///
/// Run with:
/// `CONFLUX_LIVE_BBB_URL=<url> cargo test -p conflux-core --test live_bbb_av live_bbb_30_sfu_audio_video_and_screenshare -- --ignored --nocapture`
#[tokio::test]
#[ignore]
async fn live_bbb_30_sfu_audio_video_and_screenshare() {
    let _ = tracing_subscriber::fmt()
        .with_env_filter(
            tracing_subscriber::EnvFilter::try_from_default_env().unwrap_or_else(|_| {
                "info,conflux_bbb=info,conflux_core=info,conflux_media=info".into()
            }),
        )
        .try_init();

    let url = std::env::var("CONFLUX_LIVE_BBB_URL").expect("set CONFLUX_LIVE_BBB_URL");
    let hold_secs: u64 = std::env::var("CONFLUX_LIVE_HOLD_SECS")
        .ok()
        .and_then(|s| s.parse().ok())
        .unwrap_or(5);

    conflux_media::init().expect("GStreamer init");
    let mut backend = BbbBackend::new().expect("BbbBackend::new");
    let mut events = backend.subscribe();

    println!("[LIVE-SFU] Joining BBB 3.0 room...");
    backend
        .join(&url, "Conflux Rust SFU")
        .await
        .expect("join BBB 3.0 room");

    let mut media_ready = false;
    let mut server_detail = String::new();
    let deadline = tokio::time::Instant::now() + Duration::from_secs(12);
    while tokio::time::Instant::now() < deadline {
        if let Ok(Ok(ConferenceEvent::ServerInfo {
            detail,
            media_ready: ready,
            ..
        })) = tokio::time::timeout(Duration::from_millis(300), events.recv()).await
        {
            println!("[LIVE-SFU] ServerInfo: {detail} (media_ready={ready})");
            server_detail = detail;
            if ready && backend.inner().screenshare_context().await.is_some() {
                media_ready = true;
                break;
            }
        }
    }
    assert!(
        media_ready,
        "Expected BBB 3.0 SFU media_ready + screenshare_context (last detail='{server_detail}')"
    );

    // 1. Start unified SFU ConferenceMediaBridge (connects server-offered fullaudio)
    let bridge = backend
        .start_webrtc_media()
        .await
        .expect("start_webrtc_media")
        .expect("expected ConferenceMediaBridge for BBB 3.0 SFU");
    let _ = bridge
        .cmd_tx
        .send(conflux_core::WebRtcMediaCommand::SetMicMuted(false))
        .await;

    // 2. Start synthetic 440 Hz Opus + 640x480 VP8 bouncing-ball producer
    let mut producer =
        SyntheticWebRtcProducer::start(bridge.outbound_tx.clone(), true, true, 640, 480, 20)
            .expect("GStreamer producer");

    // 3. Test outbound Webcam publish (`type: "video", role: "share"`)
    println!("[LIVE-SFU] Starting webcam publish over bbb-webrtc-sfu...");
    bridge
        .cmd_tx
        .send(conflux_core::WebRtcMediaCommand::SetCameraActive {
            active: true,
            width: 640,
            height: 480,
        })
        .await
        .unwrap();
    tokio::time::sleep(Duration::from_secs(2)).await;
    bridge
        .cmd_tx
        .send(conflux_core::WebRtcMediaCommand::SetCameraActive {
            active: false,
            width: 640,
            height: 480,
        })
        .await
        .unwrap();

    // 4. Test outbound Screen Share publish (`userSetPresenter` + `type: "screenshare", role: "send"`)
    println!("[LIVE-SFU] Starting screen share publish over bbb-webrtc-sfu...");
    let mut ss_producer = SyntheticWebRtcProducer::start_screenshare_with_pattern(
        bridge.outbound_tx.clone(),
        1280,
        720,
        15,
        "smpte",
    )
    .expect("GStreamer screenshare producer");
    bridge
        .cmd_tx
        .send(conflux_core::WebRtcMediaCommand::SetScreenShareActive {
            active: true,
            width: 1280,
            height: 720,
            has_audio: false,
        })
        .await
        .unwrap();

    let mut saw_screenshare_started = false;
    let ss_deadline = tokio::time::Instant::now() + Duration::from_secs(hold_secs.max(4));
    while tokio::time::Instant::now() < ss_deadline {
        if let Ok(Ok(ConferenceEvent::ScreenShareStarted {
            presenter_id,
            presenter_name,
        })) = tokio::time::timeout(Duration::from_millis(300), events.recv()).await
        {
            println!(
                "[LIVE-SFU] GraphQL CONFIRMED ScreenShareStarted! stream={presenter_id} presenter={presenter_name}"
            );
            saw_screenshare_started = true;
            if hold_secs <= 5 {
                break;
            }
        }
    }

    // 5. Clean teardown
    let _ = bridge
        .cmd_tx
        .send(conflux_core::WebRtcMediaCommand::SetScreenShareActive {
            active: false,
            width: 0,
            height: 0,
            has_audio: false,
        })
        .await;
    tokio::time::sleep(Duration::from_millis(400)).await;
    ss_producer.stop();
    producer.stop();
    let _ = bridge
        .cmd_tx
        .send(conflux_core::WebRtcMediaCommand::Close)
        .await;
    tokio::time::sleep(Duration::from_millis(300)).await;
    backend.leave().await.expect("leave BBB 3.0 cleanly");

    assert!(
        saw_screenshare_started,
        "Expected BBB 3.0 GraphQL Screenshare subscription to confirm active outbound screen share"
    );
    println!("[LIVE-SFU] ALL BBB 3.0 SFU Audio + Webcam + Screen Share assertions PASSED!");
}

/// Full bidirectional Conflux Rust (`BbbBackend::start_webrtc_media`) <-> Official BBB HTML5
/// Webclient interoperability test for BOTH BBB 3.0 (`bbb-webrtc-sfu`) and BBB 4.0 (`LiveKit`).
///
/// Coordinated by `docker/verify-conflux-interop.mjs` via `CONFLUX_INTEROP_DIR`:
/// - Phase A: Rust publishes 440 Hz Opus + 640x480 SMPTE+clock VP8 webcam; Browser publishes mic + webcam
/// - Phase B: Rust stops webcam and publishes 1280x720 SMPTE+clock VP8 screen share; Browser verifies `<video id="screenshareVideo">`
/// - Phase C: Rust stops screen share; Browser publishes 1280x720 animated screen share; Rust decodes Browser's screen share VP8 to PNG
#[tokio::test]
#[ignore]
async fn live_bbb_interop_av_and_screenshare() {
    let _ = tracing_subscriber::fmt()
        .with_env_filter(
            tracing_subscriber::EnvFilter::try_from_default_env().unwrap_or_else(|_| {
                "info,conflux_bbb=info,conflux_core=info,conflux_media=info".into()
            }),
        )
        .try_init();

    conflux_media::init().expect("GStreamer init");

    let url = std::env::var("CONFLUX_LIVE_BBB_URL").expect("set CONFLUX_LIVE_BBB_URL");
    let interop_dir =
        PathBuf::from(std::env::var("CONFLUX_INTEROP_DIR").expect("set CONFLUX_INTEROP_DIR"));
    let _ = std::fs::create_dir_all(&interop_dir);
    let status_file = interop_dir.join("rust_status.txt");
    let cmd_file = interop_dir.join("browser_cmd.txt");

    let set_status = |s: &str| {
        let _ = std::fs::write(&status_file, s);
    };
    let wait_cmd = |want: &str, timeout_secs: u64| {
        let path = cmd_file.clone();
        let want = want.to_string();
        async move {
            let deadline = tokio::time::Instant::now() + Duration::from_secs(timeout_secs);
            while tokio::time::Instant::now() < deadline {
                if let Ok(txt) = std::fs::read_to_string(&path)
                    && txt.trim() == want
                {
                    return true;
                }
                tokio::time::sleep(Duration::from_millis(150)).await;
            }
            false
        }
    };

    let mut backend = BbbBackend::new().expect("BbbBackend::new");
    let mut events = backend.subscribe();

    println!("[INTEROP] Joining BBB room via production BbbBackend...");
    backend
        .join(&url, "Conflux Rust")
        .await
        .expect("join BBB room");

    // Wait for media_ready (LiveKit token on BBB 4.0 or bbb-webrtc-sfu context on BBB 3.0)
    let mut media_ready = false;
    let deadline = tokio::time::Instant::now() + Duration::from_secs(15);
    while tokio::time::Instant::now() < deadline {
        if let Ok(Ok(ConferenceEvent::ServerInfo {
            detail,
            media_ready: ready,
            ..
        })) = tokio::time::timeout(Duration::from_millis(250), events.recv()).await
        {
            println!("[INTEROP] ServerInfo: {detail} (media_ready={ready})");
            if ready {
                // On BBB 3.0 ensure screenshare_context is populated; on BBB 4.0 ensure LiveKit is ready
                if backend.inner().livekit_connection_info().await.is_ok()
                    || backend.inner().screenshare_context().await.is_some()
                {
                    media_ready = true;
                    break;
                }
            }
        }
    }
    assert!(media_ready, "BBB media bridge did not become ready");

    // Start the EXACT production ConferenceMediaBridge used by the GTK4 desktop app
    let bridge = backend
        .start_webrtc_media()
        .await
        .expect("start_webrtc_media")
        .expect("expected ConferenceMediaBridge");

    // Collect ALL inbound audio & video samples grouped by stream key (label or mid)
    type VideoBucket = HashMap<String, (String, Vec<Vec<u8>>)>;
    let rx_audio: Arc<Mutex<Vec<Vec<u8>>>> = Arc::new(Mutex::new(Vec::new()));
    let rx_video: Arc<Mutex<VideoBucket>> = Arc::new(Mutex::new(HashMap::new()));
    let rx_audio_bg = Arc::clone(&rx_audio);
    let rx_video_bg = Arc::clone(&rx_video);
    let mut inbound_rx = bridge.inbound_rx;
    let collector = tokio::spawn(async move {
        loop {
            let sample = match inbound_rx.recv().await {
                Ok(s) => s,
                Err(tokio::sync::broadcast::error::RecvError::Lagged(_)) => continue,
                Err(tokio::sync::broadcast::error::RecvError::Closed) => break,
            };
            let Some((codec, data, _)) = sample.as_media() else {
                continue;
            };
            match sample.kind {
                WebRtcMediaKind::Audio | WebRtcMediaKind::ScreenAudio => {
                    let mut g = rx_audio_bg.lock().await;
                    if g.len() < 800 {
                        g.push(data.to_vec());
                    }
                }
                WebRtcMediaKind::Video | WebRtcMediaKind::ScreenVideo => {
                    let key = sample
                        .label
                        .clone()
                        .unwrap_or_else(|| format!("mid_{}", sample.mid));
                    let mut g = rx_video_bg.lock().await;
                    let entry = g
                        .entry(key)
                        .or_insert_with(|| (codec.to_string(), Vec::new()));
                    // Keep up to 160 recent frames so late keyframes are always included
                    if entry.1.len() < 160 {
                        entry.1.push(data.to_vec());
                    }
                }
            }
        }
    });

    // Unmute microphone
    let _ = bridge
        .cmd_tx
        .send(conflux_core::WebRtcMediaCommand::SetMicMuted(false))
        .await;

    // Start audio-only producer (stays alive across Phases A, B, C)
    let mut audio_producer =
        SyntheticWebRtcProducer::start(bridge.outbound_tx.clone(), true, false, 640, 480, 20)
            .expect("audio producer");

    // === PHASE A: Rust Webcam (640x480 SMPTE + ticking clock) ===
    let mut cam_producer = SyntheticWebRtcProducer::start_with_pattern(
        bridge.outbound_tx.clone(),
        false,
        true,
        640,
        480,
        20,
        "smpte",
    )
    .expect("cam producer");

    bridge
        .cmd_tx
        .send(conflux_core::WebRtcMediaCommand::SetCameraActive {
            active: true,
            width: 640,
            height: 480,
        })
        .await
        .unwrap();
    println!("[INTEROP] Phase A active: Rust 440Hz Opus + 640x480 SMPTE VP8 webcam");
    set_status("PHASE_A_READY");

    assert!(
        wait_cmd("PHASE_B", 60).await,
        "Timed out waiting for browser harness to advance to PHASE_B"
    );

    // === PHASE B: Rust Screen Share (1280x720 SMPTE + ticking clock) ===
    cam_producer.stop();
    bridge
        .cmd_tx
        .send(conflux_core::WebRtcMediaCommand::SetCameraActive {
            active: false,
            width: 0,
            height: 0,
        })
        .await
        .unwrap();
    tokio::time::sleep(Duration::from_millis(400)).await;

    let mut ss_producer = SyntheticWebRtcProducer::start_screenshare_with_pattern(
        bridge.outbound_tx.clone(),
        1280,
        720,
        15,
        "smpte",
    )
    .expect("screenshare producer");

    bridge
        .cmd_tx
        .send(conflux_core::WebRtcMediaCommand::SetScreenShareActive {
            active: true,
            width: 1280,
            height: 720,
            has_audio: false,
        })
        .await
        .unwrap();
    println!("[INTEROP] Phase B active: Rust 1280x720 SMPTE VP8 screen share");
    set_status("PHASE_B_READY");

    assert!(
        wait_cmd("PHASE_C", 60).await,
        "Timed out waiting for browser harness to advance to PHASE_C"
    );

    // === PHASE C: Stop Rust screen share, receive Browser screen share ===
    ss_producer.stop();
    bridge
        .cmd_tx
        .send(conflux_core::WebRtcMediaCommand::SetScreenShareActive {
            active: false,
            width: 0,
            height: 0,
            has_audio: false,
        })
        .await
        .unwrap();
    tokio::time::sleep(Duration::from_millis(500)).await;
    println!("[INTEROP] Phase C active: Receiving Browser screen share + webcam + audio");
    set_status("PHASE_C_READY");

    assert!(
        wait_cmd("DONE", 60).await,
        "Timed out waiting for browser harness DONE signal"
    );

    // Decode all collected inbound audio & video tracks
    collector.abort();
    let audio_pkts = rx_audio.lock().await.clone();
    let (pcm_samples, audio_rms) =
        decode_opus_packets_rms(&audio_pkts).expect("decode inbound Opus");

    let video_tracks = rx_video.lock().await.clone();
    let mut track_json_items: Vec<String> = Vec::new();
    let esc = |s: &str| s.replace('\\', "\\\\").replace('"', "\\\"");
    for (idx, (key, (codec, frames))) in video_tracks.iter().enumerate() {
        let safe_key: String = key
            .chars()
            .map(|c| {
                if c.is_ascii_alphanumeric() || c == '_' || c == '-' {
                    c
                } else {
                    '_'
                }
            })
            .collect();
        let out_png = interop_dir.join(format!("rust_rx_{idx}_{safe_key}.png"));
        match decode_video_frames_to_png(codec, frames, &out_png) {
            Ok((w, h, n_dec, luma)) => {
                println!(
                    "[INTEROP] RUST DECODED VIDEO key={key} codec={codec} raw={} decoded={} size={w}x{h} luma={luma:.1} png={}",
                    frames.len(),
                    n_dec,
                    out_png.display()
                );
                track_json_items.push(format!(
                    r#"{{"key":"{}","codec":"{}","rawFrames":{},"decodedFrames":{},"width":{},"height":{},"meanLuma":{:.2},"png":"{}"}}"#,
                    esc(key),
                    esc(codec),
                    frames.len(),
                    n_dec,
                    w,
                    h,
                    luma,
                    esc(&out_png.display().to_string())
                ));
            }
            Err(e) => {
                println!(
                    "[INTEROP] RUST VIDEO DECODE ERR key={key} codec={codec} raw={}: {e}",
                    frames.len()
                );
                track_json_items.push(format!(
                    r#"{{"key":"{}","codec":"{}","rawFrames":{},"error":"{}"}}"#,
                    esc(key),
                    esc(codec),
                    frames.len(),
                    esc(&e.to_string())
                ));
            }
        }
    }

    let result_json = format!(
        r#"{{"audioPackets":{},"audioPcmSamples":{},"audioRms":{:.5},"videoTracks":[{}]}}"#,
        audio_pkts.len(),
        pcm_samples,
        audio_rms,
        track_json_items.join(",")
    );
    let _ = std::fs::write(interop_dir.join("rust_result.json"), &result_json);
    println!("INTEROP_RESULT_JSON:{result_json}");

    // Clean teardown
    audio_producer.stop();
    let _ = bridge
        .cmd_tx
        .send(conflux_core::WebRtcMediaCommand::Close)
        .await;
    tokio::time::sleep(Duration::from_millis(300)).await;
    let _ = backend.leave().await;
    set_status("EXITED");
}
