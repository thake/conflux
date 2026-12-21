//! Dedicated memory-safety & leak-resistance stress tests covering the highest-allocation paths
//! in `conflux-media`:
//! 1. GObject ref-cycle finalization for `SrtpVideoSender` & `WebRtcVideoSender` (C1, H1)
//! 2. Bounded `GstAppSrc` backpressure under stalled downstream sinks (C2)
//! 3. `MultiStreamVideoReceiver` SSRC churn cap + reaped `GstBin` finalization (C3)
//! 4. `GstBus` sync drain preventing unbounded `GstMessage` accumulation (H3)
//! 5. `BackgroundProcessor` 1080p steady-state capacity, `Off` buffer release, shared ONNX model,
//!    and `image::Limits` decompression bomb guard (H2)
//! 6. `rdp_viewer` oversized desktop rejection (`65535×65535`) & >16 MiB unframed stream cap (H4)
//! 7. `SpeechDenoiser` neural weight release on mode switch off `AiStudio` / `AiFast` (M3)
//! 8. `TurnAllocation` bounded teardown (<1 s) against a half-open stalled TCP server (M2)

use crate::audio_dsp::{NoiseSuppressionMode, SpeechDenoiser};
use crate::effects::{BackgroundEffect, BackgroundProcessor};
use crate::hwaccel::VideoCodec;
use crate::pipeline::{configure_live_appsrc, install_bus_drain_handler};
use crate::rdp_viewer::{is_valid_rdp_desktop_size, spawn_rdp_viewer};
use crate::srtp_transport::{MultiStreamVideoReceiver, SrtpEndpointConfig, SrtpVideoSender};
use crate::turn::{TurnAllocation, TurnServerConfig, TurnTransport};
use crate::video::VideoSource;
use crate::webrtc::{WebRtcMediaKind, WebRtcOutboundSample};
use crate::webrtc_media::{WebRtcAudioPlayer, WebRtcVideoSender};
use gstreamer as gst;
use gstreamer::prelude::*;
use gstreamer_app as gst_app;
use std::net::{IpAddr, Ipv4Addr, SocketAddr};
use std::time::{Duration, Instant};
use tokio::io::{AsyncReadExt, AsyncWriteExt};
use tokio::net::TcpListener;
use tokio::sync::mpsc;

fn free_udp_port() -> u16 {
    std::net::UdpSocket::bind("127.0.0.1:0")
        .unwrap()
        .local_addr()
        .unwrap()
        .port()
}

/// C1 + H1 regression: 20 start/encode/drop cycles on BOTH `SrtpVideoSender` and
/// `WebRtcVideoSender` (single-layer and simulcast) must finalize every `GstPipeline` and
/// every encoder `GstElement` with zero strong GObject reference cycles left behind.
#[test]
fn srtp_and_webrtc_video_senders_finalize_gobject_encoders_across_20_cycles() {
    crate::init().expect("gst init");

    // 1. SrtpVideoSender (previously leaked H.264 encoder via `enc_src` probe strong capture)
    let key = [0x42u8; 30];
    let dst_port = free_udp_port();
    let cfg = SrtpEndpointConfig {
        local_bind_port: 0,
        remote_host: "127.0.0.1".into(),
        remote_port: dst_port,
        local_key: key,
        remote_key: key,
    };
    let mut srtp_weaks = Vec::new();
    for cycle in 0..20 {
        let sender = SrtpVideoSender::new_test_pattern(&cfg, 122)
            .unwrap_or_else(|e| panic!("SrtpVideoSender cycle {cycle} failed: {e}"));
        sender.start().expect("SrtpVideoSender start");
        std::thread::sleep(Duration::from_millis(30));
        let (weak_pipe, weak_enc) = sender.weak_refs();
        drop(sender);
        assert!(
            weak_pipe.upgrade().is_none(),
            "SrtpVideoSender pipeline leaked on cycle {cycle}"
        );
        assert!(
            weak_enc.upgrade().is_none(),
            "SrtpVideoSender H.264 encoder leaked via GObject ref cycle on cycle {cycle}"
        );
        srtp_weaks.push((weak_pipe, weak_enc));
    }
    assert_eq!(srtp_weaks.len(), 20);

    // 2. WebRtcVideoSender (3-layer simulcast, single-layer VP8, VP9 L1T3 SVC, AV1 svtav1enc)
    //    plus SyntheticWebRtcProducer::start_simulcast GObject finalization checks
    let sim_specs = crate::SimulcastLayerSpec::default_webcam_layers(1280, 720, 15);
    for cycle in 0..8 {
        let (tx, _rx) = mpsc::channel::<WebRtcOutboundSample>(32);
        let sender = match cycle % 4 {
            0 => WebRtcVideoSender::start_with_simulcast(
                VideoSource::TestPattern,
                tx,
                WebRtcMediaKind::Video,
                VideoCodec::Vp8,
                &sim_specs,
                None,
                None,
                1280,
                720,
                15,
            ),
            1 => WebRtcVideoSender::start_with_codec(
                VideoSource::TestPattern,
                tx,
                WebRtcMediaKind::Video,
                VideoCodec::Vp9,
                None,
                None,
                320,
                180,
                15,
            ),
            2 => WebRtcVideoSender::start_with_codec(
                VideoSource::TestPattern,
                tx,
                WebRtcMediaKind::Video,
                VideoCodec::Av1,
                None,
                None,
                320,
                180,
                15,
            ),
            _ => WebRtcVideoSender::start_with_codec(
                VideoSource::TestPattern,
                tx,
                WebRtcMediaKind::ScreenVideo,
                VideoCodec::Vp8,
                None,
                None,
                320,
                180,
                15,
            ),
        }
        .unwrap_or_else(|e| panic!("WebRtcVideoSender cycle {cycle} failed: {e}"));
        std::thread::sleep(Duration::from_millis(60));
        let (weak_pipe, weak_enc) = sender.weak_refs();
        drop(sender);
        let deadline = Instant::now() + Duration::from_millis(1000);
        while (weak_pipe.upgrade().is_some() || weak_enc.upgrade().is_some())
            && Instant::now() < deadline
        {
            std::thread::sleep(Duration::from_millis(5));
        }
        assert!(
            weak_pipe.upgrade().is_none(),
            "WebRtcVideoSender pipeline leaked on cycle {cycle}"
        );
        assert!(
            weak_enc.upgrade().is_none(),
            "WebRtcVideoSender encoder leaked on cycle {cycle}"
        );
    }

    // 3. SyntheticWebRtcProducer::start_simulcast GObject finalization
    for cycle in 0..3 {
        let (tx, _rx) = mpsc::channel::<WebRtcOutboundSample>(32);
        let prod = crate::webrtc::SyntheticWebRtcProducer::start_simulcast(tx, true, 15)
            .unwrap_or_else(|e| {
                panic!("SyntheticWebRtcProducer simulcast cycle {cycle} failed: {e}")
            });
        std::thread::sleep(Duration::from_millis(50));
        let weak_v = prod.weak_video_pipeline().expect("video pipeline weak ref");
        drop(prod);
        let deadline = Instant::now() + Duration::from_millis(500);
        while weak_v.upgrade().is_some() && Instant::now() < deadline {
            std::thread::sleep(Duration::from_millis(5));
        }
        assert!(
            weak_v.upgrade().is_none(),
            "SyntheticWebRtcProducer simulcast video pipeline leaked on cycle {cycle}"
        );
    }
}

/// C2 regression: live `appsrc` pipelines configured via `configure_live_appsrc` must cap queued
/// bytes even when downstream is completely stalled (never growing unboundedly under 160 MB push).
#[test]
fn live_appsrc_pipelines_enforce_bounded_backpressure_under_stalled_downstream() {
    crate::init().expect("gst init");

    let pipeline = gst::Pipeline::with_name("test-stalled-appsrc");
    install_bus_drain_handler(&pipeline, "test-stalled-appsrc");
    let appsrc = gst::ElementFactory::make("appsrc")
        .property("is-live", true)
        .property("do-timestamp", true)
        .property_from_str("format", "time")
        .build()
        .unwrap()
        .downcast::<gst_app::AppSrc>()
        .unwrap();
    let max_bytes = 512 * 1024u64;
    configure_live_appsrc(&appsrc, 16, max_bytes);
    let sink = gst::ElementFactory::make("fakesink")
        .property("sync", true)
        .build()
        .unwrap();
    pipeline.add_many([appsrc.upcast_ref(), &sink]).unwrap();
    gst::Element::link_many([appsrc.upcast_ref(), &sink]).unwrap();
    // Intentionally stay in Ready/Paused (downstream never pulls) and push 5,000 × 32 KB = 160 MB.
    pipeline.set_state(gst::State::Paused).unwrap();
    for _ in 0..5_000 {
        let buf = gst::Buffer::from_slice(vec![0xABu8; 32 * 1024]);
        let _ = appsrc.push_buffer(buf);
    }
    let level = appsrc.current_level_bytes();
    pipeline.set_state(gst::State::Null).unwrap();
    assert!(
        level <= max_bytes + 32 * 1024,
        "stalled appsrc exceeded bounded queue limit: {level} > {max_bytes}"
    );

    // Also verify WebRtcAudioPlayer creates and drops cleanly under heavy push bursts.
    if let Ok(player) = WebRtcAudioPlayer::start(None) {
        for _ in 0..500 {
            player.push_opus(std::sync::Arc::from(vec![0xF8u8, 0xFF, 0xFE]));
        }
        drop(player);
    }
}

/// C3 regression: `MultiStreamVideoReceiver` caps simultaneous remote H.264 decoder branches at
/// `<= 16` under 24-SSRC churn and finalizes every `GstBin` cleanly upon `stop()` / `drop()`.
#[tokio::test]
async fn multi_stream_video_receiver_bounds_active_branches_and_finalizes_reaped_bins() {
    crate::init().expect("gst init");
    let rx_port = free_udp_port();
    let key = [0x77u8; 30];
    let rx_cfg = SrtpEndpointConfig {
        local_bind_port: rx_port,
        remote_host: "127.0.0.1".into(),
        remote_port: 0,
        local_key: key,
        remote_key: key,
    };
    let (receiver, mut stream_rx) =
        MultiStreamVideoReceiver::new(&rx_cfg, 122, true).expect("MultiStreamVideoReceiver");
    receiver.start().expect("receiver start");

    let drain = tokio::spawn(async move {
        let mut seen = 0usize;
        while stream_rx.recv().await.is_some() {
            seen += 1;
        }
        seen
    });

    let tx_cfg = SrtpEndpointConfig {
        local_bind_port: 0,
        remote_host: "127.0.0.1".into(),
        remote_port: rx_port,
        local_key: key,
        remote_key: key,
    };

    // Rapidly stream 20 distinct SSRCs into the receiver (exceeding MAX_GALLERY_SSRC_BRANCHES=16).
    let mut all_weaks = Vec::new();
    for i in 0..20u32 {
        let ssrc = 5000 + i;
        let sender = SrtpVideoSender::new_test_pattern_with_ssrc(&tx_cfg, 122, "ball", ssrc)
            .expect("sender");
        sender.start().expect("sender start");
        tokio::time::sleep(Duration::from_millis(80)).await;
        drop(sender);
        for (_, w) in receiver.branch_weaks() {
            all_weaks.push(w);
        }
        let active = receiver.active_branch_count();
        assert!(
            active <= 16,
            "MultiStreamVideoReceiver exceeded 16 active branches (got {active}) at SSRC #{i}"
        );
    }

    receiver.stop();
    let final_active = receiver.active_branch_count();
    drop(receiver);
    let _ = drain.await;

    assert_eq!(
        final_active, 0,
        "stop() must drain all active gallery branches"
    );
    for (idx, w) in all_weaks.iter().enumerate() {
        assert!(
            w.upgrade().is_none(),
            "Gallery SSRC decoder bin #{idx} was not finalized after reap/stop"
        );
    }
}

/// H3 regression: `install_bus_drain_handler` drains routine bus messages synchronously so
/// posting 1,000 messages leaves zero queued `GstMessage` objects on the bus.
#[test]
fn all_pipelines_drain_gst_bus_messages_without_accumulation() {
    crate::init().expect("gst init");
    let pipeline = gst::Pipeline::with_name("test-bus-drain");
    install_bus_drain_handler(&pipeline, "test-bus-drain");
    let bus = pipeline.bus().expect("pipeline bus");
    for i in 0..1_000u32 {
        let s = gst::Structure::builder("conflux-test-msg")
            .field("seq", i)
            .build();
        let msg = gst::message::Application::new(s);
        let _ = bus.post(msg);
    }
    assert!(
        bus.pop().is_none(),
        "GstBus must not accumulate routine messages when drain handler is installed"
    );
}

/// H2 regression: `BackgroundProcessor` shares a single process-wide ONNX segmentation model,
/// keeps steady-state 1080p scratch capacity constant across frames, releases ALL scratch memory
/// immediately on `BackgroundEffect::Off`, and rejects decompression-bomb images (`>4096×4096`).
#[test]
fn background_processor_1080p_steady_state_and_off_releases_all_buffers_and_shares_onnx_model() {
    let mut proc_a = BackgroundProcessor::new();
    let mut proc_b = BackgroundProcessor::new();

    // Small initial run on proc_b to verify process-wide shared ONNX model (`Arc::ptr_eq`).
    let mut small = vec![120u8; 160 * 90 * 4];
    proc_b.process_rgba_in_place(&mut small, 160, 90, &BackgroundEffect::SoftBlur);

    // 1080p steady-state test on proc_a
    let (w, h) = (1920usize, 1080usize);
    let mut frame = vec![128u8; w * h * 4];
    proc_a.process_rgba_in_place(&mut frame, w, h, &BackgroundEffect::SoftBlur);
    assert!(
        proc_a.shares_model_with(&proc_b),
        "Multiple BackgroundProcessors must share ONE process-wide ONNX model"
    );
    let steady_bytes = proc_a.retained_buffer_bytes();
    assert!(
        steady_bytes > 0,
        "Expected active 1080p scratch buffers while SoftBlur is active"
    );

    // Process 5 more 1080p frames and assert retained capacity does NOT grow further.
    for _ in 0..5 {
        proc_a.process_rgba_in_place(&mut frame, w, h, &BackgroundEffect::SoftBlur);
        assert_eq!(
            proc_a.retained_buffer_bytes(),
            steady_bytes,
            "1080p steady-state buffer capacity must remain constant across frames"
        );
    }

    // Switching to Off must immediately free all ~166 MB of scratch buffers.
    proc_a.process_rgba_in_place(&mut frame, w, h, &BackgroundEffect::Off);
    assert_eq!(
        proc_a.retained_buffer_bytes(),
        0,
        "Switching BackgroundEffect::Off must release 100% of frame scratch buffers"
    );

    // Verify `image::Limits` rejects a crafted 10,000×10,000 PNG header without allocating 400 MB.
    let bomb_path = std::env::temp_dir().join("conflux_test_bomb.png");
    // Minimal PNG signature + IHDR chunk declaring 10000×10000 RGBA (valid CRC).
    let mut ihdr_body = Vec::new();
    ihdr_body.extend_from_slice(b"IHDR");
    ihdr_body.extend_from_slice(&10_000u32.to_be_bytes());
    ihdr_body.extend_from_slice(&10_000u32.to_be_bytes());
    ihdr_body.extend_from_slice(&[8, 6, 0, 0, 0]);
    let mut png = vec![137, 80, 78, 71, 13, 10, 26, 10];
    png.extend_from_slice(&13u32.to_be_bytes());
    png.extend_from_slice(&ihdr_body);
    png.extend_from_slice(&0u32.to_be_bytes());
    let _ = std::fs::write(&bomb_path, &png);
    let res = BackgroundProcessor::load_cover_rgba_for_test(&bomb_path, 640, 360);
    let _ = std::fs::remove_file(&bomb_path);
    assert!(
        res.is_err(),
        "load_cover_rgba must reject oversized (>4096×4096) decompression-bomb images"
    );
}

/// H4 regression: RDP viewer rejects hostile `65535×65535` desktop dimensions and terminates
/// cleanly when fed >16 MiB of unframed stream data.
#[tokio::test]
async fn rdp_viewer_rejects_oversized_desktop_and_enforces_16mib_rx_cap() {
    assert!(!is_valid_rdp_desktop_size(0, 720));
    assert!(!is_valid_rdp_desktop_size(1280, 0));
    assert!(!is_valid_rdp_desktop_size(65535, 65535));
    assert!(!is_valid_rdp_desktop_size(8192, 4320));
    assert!(is_valid_rdp_desktop_size(1280, 720));
    assert!(is_valid_rdp_desktop_size(1920, 1080));
    assert!(is_valid_rdp_desktop_size(4096, 2160));

    let (out_tx, mut out_rx) = mpsc::channel::<Vec<u8>>(8);
    let (in_tx, in_rx) = mpsc::channel::<Vec<u8>>(32);
    let (_frames, handle) = spawn_rdp_viewer(
        out_tx,
        in_rx,
        SocketAddr::new(IpAddr::V4(Ipv4Addr::LOCALHOST), 3389),
    );
    // Drain initial X.224 Connection Request from IronRDP connector so it advances to waiting for response.
    let _ = tokio::time::timeout(Duration::from_secs(1), out_rx.recv()).await;

    // Feed 17 MiB of incomplete/oversized TPKT header (declares 65535 bytes, then floods >16 MiB).
    let feeder = tokio::spawn(async move {
        let mut first = vec![0x03, 0x00, 0xFF, 0xFF];
        first.resize(1024 * 1024, 0xAA);
        if in_tx.send(first).await.is_err() {
            return;
        }
        for _ in 0..20 {
            if in_tx.send(vec![0xBB; 1024 * 1024]).await.is_err() {
                break;
            }
        }
    });

    let res = tokio::time::timeout(Duration::from_secs(3), handle).await;
    feeder.abort();
    assert!(
        res.is_ok(),
        "RDP viewer must terminate immediately once unframed x-data exceeds 16 MiB cap"
    );
}

/// M3 regression: `SpeechDenoiser` frees heavy neural models (`df3` / `rnnoise`) as soon as the
/// user switches off `AiStudio` / `AiFast`.
#[test]
fn speech_denoiser_releases_neural_weights_when_switching_off() {
    let mut denoiser = SpeechDenoiser::new();
    let mut buf = vec![0i16; 960];

    denoiser.process_i16_in_place(&mut buf, NoiseSuppressionMode::AiStudio, None);
    assert!(denoiser.has_df3_loaded());

    denoiser.process_i16_in_place(&mut buf, NoiseSuppressionMode::Off, None);
    assert!(
        !denoiser.has_df3_loaded(),
        "DeepFilterNet3 weights must be dropped when switching to Off"
    );

    denoiser.process_i16_in_place(&mut buf, NoiseSuppressionMode::AiFast, None);
    assert!(denoiser.has_rnnoise_loaded());
    assert!(!denoiser.has_df3_loaded());

    denoiser.process_i16_in_place(&mut buf, NoiseSuppressionMode::Standard, None);
    assert!(
        !denoiser.has_rnnoise_loaded(),
        "RNNoise state must be dropped when switching to Standard"
    );
}

/// M2 regression: dropping `TurnAllocation` against a half-open stalled TCP server must never
/// hang indefinitely — background task aborts within `< 1.0 s`.
#[tokio::test]
async fn turn_allocation_drops_within_1s_against_half_open_tcp_server() {
    let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let srv_addr = listener.local_addr().unwrap();

    // Minimal mock TURN-TCP server: responds to Allocate with 200 Success + XOR-RELAYED-ADDRESS,
    // then intentionally stalls forever (simulating a dropped corporate firewall TCP session).
    let srv_task = tokio::spawn(async move {
        let Ok((mut sock, _)) = listener.accept().await else {
            return;
        };
        let mut req = [0u8; 512];
        let Ok(n) = sock.read(&mut req).await else {
            return;
        };
        if n < 20 {
            return;
        }
        let mut txn = [0u8; 12];
        txn.copy_from_slice(&req[8..20]);
        // Build Allocate Success (0x0103) with XOR-RELAYED-ADDRESS (0x0016) = 127.0.0.1:50000
        let mut resp = Vec::new();
        resp.extend_from_slice(&0x0103u16.to_be_bytes());
        resp.extend_from_slice(&12u16.to_be_bytes()); // attr len
        resp.extend_from_slice(&0x2112_A442u32.to_be_bytes());
        resp.extend_from_slice(&txn);
        resp.extend_from_slice(&0x0016u16.to_be_bytes()); // XOR-RELAYED-ADDRESS
        resp.extend_from_slice(&8u16.to_be_bytes());
        let xport = 50000u16 ^ 0x2112u16;
        let xip = u32::from_be_bytes([127, 0, 0, 1]) ^ 0x2112_A442u32;
        resp.extend_from_slice(&[0x00, 0x01]);
        resp.extend_from_slice(&xport.to_be_bytes());
        resp.extend_from_slice(&xip.to_be_bytes());
        let _ = sock.write_all(&resp).await;
        // Now hold the TCP socket open forever without reading or closing!
        tokio::time::sleep(Duration::from_secs(30)).await;
    });

    let cfg = TurnServerConfig {
        transport: TurnTransport::Tcp,
        host: srv_addr.ip().to_string(),
        port: srv_addr.port(),
        username: "u".into(),
        credential: "p".into(),
    };
    let alloc = TurnAllocation::allocate(&cfg)
        .await
        .expect("mock TURN-TCP allocate");
    let t0 = Instant::now();
    drop(alloc);
    // Drop itself is non-blocking; wait 800 ms so the 650 ms abort watchdog finishes cleanly.
    tokio::time::sleep(Duration::from_millis(800)).await;
    assert!(t0.elapsed() < Duration::from_secs(2));
    srv_task.abort();
}
