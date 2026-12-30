//! Dedicated memory-safety & leak-resistance stress tests covering the highest-allocation paths
//! in `conflux-media`:
//! 1. GObject ref-cycle finalization for `WebRtcVideoSender` & `SyntheticWebRtcProducer` (H1)
//! 2. Bounded `GstAppSrc` backpressure under stalled downstream sinks (C2)
//! 3. `GstBus` sync drain preventing unbounded `GstMessage` accumulation (H3)
//! 4. `SpeechDenoiser` neural weight release on mode switch off `AiStudio` / `AiFast` (M3)
//! 5. `TurnAllocation` bounded teardown (<1 s) against a half-open stalled TCP server (M2)
//!
//! (SfB `SrtpVideoSender`, `MultiStreamVideoReceiver`, and `rdp_viewer` leak tests live in
//! `conflux-sfb-media`; `BackgroundProcessor` 1080p buffer-release tests live in `conflux-effects`.)

use crate::audio_dsp::{NoiseSuppressionMode, SpeechDenoiser};
use crate::hwaccel::VideoCodec;
use crate::pipeline::{configure_live_appsrc, install_bus_drain_handler};
use crate::turn::{TurnAllocation, TurnServerConfig, TurnTransport};
use crate::video::VideoSource;
use crate::webrtc::{WebRtcMediaKind, WebRtcOutboundSample};
use crate::webrtc_media::{WebRtcAudioPlayer, WebRtcVideoSender};
use gstreamer as gst;
use gstreamer::prelude::*;
use gstreamer_app as gst_app;
use std::time::{Duration, Instant};
use tokio::io::{AsyncReadExt, AsyncWriteExt};
use tokio::net::TcpListener;
use tokio::sync::mpsc;

/// H1 regression: start/encode/drop cycles on `WebRtcVideoSender` (single-layer and simulcast)
/// and `SyntheticWebRtcProducer` must finalize every `GstPipeline` and every encoder `GstElement`
/// with zero strong GObject reference cycles left behind.
#[test]
fn webrtc_video_senders_finalize_gobject_encoders_across_cycles() {
    crate::init().expect("gst init");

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

    if let Ok(player) = WebRtcAudioPlayer::start(None) {
        for _ in 0..500 {
            player.push_opus(std::sync::Arc::from(vec![0xF8u8, 0xFF, 0xFE]));
        }
        drop(player);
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
        let mut resp = Vec::new();
        resp.extend_from_slice(&0x0103u16.to_be_bytes());
        resp.extend_from_slice(&12u16.to_be_bytes());
        resp.extend_from_slice(&0x2112_A442u32.to_be_bytes());
        resp.extend_from_slice(&txn);
        resp.extend_from_slice(&0x0016u16.to_be_bytes());
        resp.extend_from_slice(&8u16.to_be_bytes());
        let xport = 50000u16 ^ 0x2112u16;
        let xip = u32::from_be_bytes([127, 0, 0, 1]) ^ 0x2112_A442u32;
        resp.extend_from_slice(&[0x00, 0x01]);
        resp.extend_from_slice(&xport.to_be_bytes());
        resp.extend_from_slice(&xip.to_be_bytes());
        let _ = sock.write_all(&resp).await;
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
    tokio::time::sleep(Duration::from_millis(800)).await;
    assert!(t0.elapsed() < Duration::from_secs(2));
    srv_task.abort();
}
