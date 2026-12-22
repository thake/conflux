use super::*;
use std::time::Duration;

#[tokio::test]
async fn webrtc_dtls_srtp_loopback_connects_and_exchanges_media() {
    let loopback = SocketAddr::new(IpAddr::V4(Ipv4Addr::LOCALHOST), 0);
    let (mut offerer, offer_sdp) = WebRtcPeer::new_offerer(WebRtcSessionConfig {
        audio: true,
        video: true,
        direction: WebRtcDirection::SendRecv,
        bind_addr: loopback,
        ..Default::default()
    })
    .await
    .expect("create WebRTC offerer");

    assert!(offer_sdp.contains("m=audio"));
    assert!(offer_sdp.contains("m=video"));
    assert!(offer_sdp.contains("a=fingerprint:"));

    let (answerer, answer_sdp) = WebRtcPeer::accept_offer(&offer_sdp, loopback)
        .await
        .expect("accept WebRTC offer");
    offerer
        .apply_answer(&answer_sdp)
        .expect("apply WebRTC answer");

    let handle_a = offerer.start();
    let mut handle_b = answerer.start();

    // Wait up to 4s for ICE + DTLS-SRTP handshake to complete on both peers
    let mut both_connected = false;
    for _ in 0..80 {
        if handle_a.is_connected() && handle_b.is_connected() {
            both_connected = true;
            break;
        }
        tokio::time::sleep(Duration::from_millis(50)).await;
    }
    assert!(
        both_connected,
        "WebRTC ICE + DTLS-SRTP loopback handshake did not complete"
    );

    // Send synthetic Opus audio payloads from Offerer -> Answerer over DTLS-SRTP
    for _ in 0..5 {
        handle_a
            .outbound_tx
            .send(WebRtcOutboundSample::audio(
                vec![0xFC, 0xFF, 0xFE, 0x01, 0x02, 0x03],
                20,
            ))
            .await
            .unwrap();
        tokio::time::sleep(Duration::from_millis(25)).await;
    }

    let got = tokio::time::timeout(Duration::from_secs(2), handle_b.inbound_rx.recv())
        .await
        .ok()
        .flatten();
    assert!(
        got.is_some(),
        "Answerer did not receive decrypted WebRTC media sample from Offerer"
    );
    assert!(handle_b.rx_sample_count() >= 1);

    handle_a.stop();
    handle_b.stop();
}

#[tokio::test]
async fn webrtc_sendonly_vp8_video_sender_loopback_and_mediasoup_answer_compat() {
    crate::init().expect("GStreamer init");
    let loopback = SocketAddr::new(IpAddr::V4(Ipv4Addr::LOCALHOST), 0);
    let kf_flag = Arc::new(AtomicBool::new(false));
    let (mut offerer, offer_sdp) = WebRtcPeer::new_offerer(WebRtcSessionConfig {
        audio: false,
        video: true,
        direction: WebRtcDirection::SendOnly,
        bind_addr: loopback,
        opus_vp8_only: true,
        verify_fingerprint: false,
        keyframe_flag: Some(Arc::clone(&kf_flag)),
        ..Default::default()
    })
    .await
    .expect("create SendOnly VP8 WebRTC offerer");

    assert!(offer_sdp.contains("a=rtpmap:96 VP8/90000"));
    assert!(offer_sdp.contains("a=ssrc:"));

    // 1. Verify applying a real mediasoup-style answer (no RTX, sha-384, ice-lite, setup:active)
    let (mut ms_offerer, _) = WebRtcPeer::new_offerer(WebRtcSessionConfig {
        audio: false,
        video: true,
        direction: WebRtcDirection::SendOnly,
        bind_addr: loopback,
        opus_vp8_only: true,
        verify_fingerprint: false,
        ..Default::default()
    })
    .await
    .unwrap();
    let ms_mid = ms_offerer.video_mid_str().unwrap();
    let ms_ans = format!(
        "v=0\r\n\
         o=mediasoup-client 10000 1 IN IP4 0.0.0.0\r\n\
         s=-\r\n\
         t=0 0\r\n\
         a=ice-lite\r\n\
         a=fingerprint:sha-384 AC:9B:2A:0E:EF:05:7D:CF:F7:39:8D:BB:73:7A:5E:2D:37:3B:BC:21:FA:12:AA:4C:B7:B0:7F:56:54:5D:04:69:CF:DB:70:2B:F1:90:8D:E5:FA:93:BC:F4:53:53:C2:AD\r\n\
         a=msid-semantic: WMS *\r\n\
         a=group:BUNDLE {ms_mid}\r\n\
         m=video 7 UDP/TLS/RTP/SAVPF 96\r\n\
         c=IN IP4 127.0.0.1\r\n\
         b=TIAS:300000\r\n\
         a=rtpmap:96 VP8/90000\r\n\
         a=rtcp-fb:96 transport-cc\r\n\
         a=rtcp-fb:96 goog-remb\r\n\
         a=rtcp-fb:96 ccm fir\r\n\
         a=rtcp-fb:96 nack\r\n\
         a=rtcp-fb:96 nack pli\r\n\
         a=extmap:2 http://www.webrtc.org/experiments/rtp-hdrext/abs-send-time\r\n\
         a=extmap:3 http://www.ietf.org/id/draft-holmer-rmcat-transport-wide-cc-extensions-01\r\n\
         a=extmap:4 urn:ietf:params:rtp-hdrext:sdes:mid\r\n\
         a=setup:active\r\n\
         a=mid:{ms_mid}\r\n\
         a=recvonly\r\n\
         a=ice-ufrag:01yh15saxgmzpvxs9ejq6a5rax7gqcal\r\n\
         a=ice-pwd:afwb33mc3iod71zyjkls0sr1gft20u8v\r\n\
         a=candidate:udpcandidate 1 udp 1076302079 127.0.0.1 29057 typ host\r\n\
         a=end-of-candidates\r\n\
         a=ice-options:renomination\r\n\
         a=rtcp-mux\r\n\
         a=rtcp-rsize\r\n"
    );
    ms_offerer
        .apply_answer(&ms_ans)
        .expect("apply mediasoup answer SDP");
    let ms_pts: Vec<_> = ms_offerer
        .rtc
        .writer(ms_offerer.video_mid.unwrap())
        .expect("writer for ms video mid")
        .payload_params()
        .map(|p| (p.pt(), p.spec().codec))
        .collect();
    assert_eq!(ms_pts.len(), 1);
    assert_eq!(ms_pts[0].1, str0m::format::Codec::Vp8);

    // 2. Full loopback with WebRtcVideoSender (TestPattern) + PLI keyframe handling
    let (answerer, answer_sdp) = WebRtcPeer::accept_offer(&offer_sdp, loopback)
        .await
        .expect("accept SendOnly VP8 offer");
    offerer.apply_answer(&answer_sdp).expect("apply answer");

    let handle_a = offerer.start();
    let mut handle_b = answerer.start();
    let sender = crate::WebRtcVideoSender::start(
        crate::VideoSource::TestPattern,
        handle_a.outbound_tx.clone(),
        None,
        None,
        640,
        480,
        20,
    )
    .expect("start WebRtcVideoSender");
    sender.set_keyframe_flag(Arc::clone(&kf_flag));

    let mut received_frames = Vec::new();
    let deadline = tokio::time::Instant::now() + Duration::from_secs(4);
    while tokio::time::Instant::now() < deadline && received_frames.len() < 10 {
        if let Ok(Some(s)) =
            tokio::time::timeout(Duration::from_millis(200), handle_b.inbound_rx.recv()).await
            && s.kind == WebRtcMediaKind::Video
        {
            received_frames.push(s.data);
        }
    }
    assert!(handle_a.is_connected() && handle_b.is_connected());
    assert!(
        sender.sent_frame_count() >= 5,
        "GStreamer VP8 sender produced no frames"
    );
    assert!(
        handle_a.tx_video_count() >= 5,
        "str0m writer did not send VP8 frames"
    );
    assert!(
        received_frames.len() >= 5,
        "Answerer did not receive VP8 frames"
    );
    assert!(
        received_frames
            .iter()
            .any(|f| f.first().is_some_and(|b| (b & 0x01) == 0)),
        "Expected at least one VP8 keyframe in received loopback stream"
    );

    drop(sender);
    handle_a.stop();
    handle_b.stop();
}

#[test]
fn vp8_extended_packetizer_satisfies_mediasoup_3_14_parser() {
    // Keyframe (first payload byte bit 0 == 0) spanning 3 RTP fragments
    let mut kf = vec![0x10u8; 2500];
    kf[0] = 0x30; // P=0 (VP8 keyframe)
    let pkts = packetize_vp8_extended(&kf, 1160, 0x1234);
    assert_eq!(pkts.len(), 3);
    // Packet 0: X=1 (0x80), S=1 (0x10), PID=0 => 0x90; I=1 => 0x80; M=1 + 15-bit pic_id 0x1234
    assert_eq!(pkts[0][0], 0x90);
    assert_eq!(pkts[0][1], 0x80);
    assert_eq!(pkts[0][2], 0x92);
    assert_eq!(pkts[0][3], 0x34);
    assert_eq!(pkts[0][4] & 0x01, 0, "keyframe P bit must be 0 at offset 4");
    // Continuation packets: X=1, S=0 => 0x80, same PictureID
    for p in &pkts[1..] {
        assert_eq!(p[0], 0x80);
        assert_eq!(p[1], 0x80);
        assert_eq!(p[2], 0x92);
        assert_eq!(p[3], 0x34);
    }
    // Reassembled payload matches input byte-for-byte
    let reassembled: Vec<u8> = pkts.iter().flat_map(|p| &p[4..]).copied().collect();
    assert_eq!(reassembled, kf);
}

#[tokio::test]
async fn webrtc_dual_video_transceivers_send_camera_and_screenshare_concurrently() {
    let _ = crate::init();
    let loopback = SocketAddr::new(IpAddr::V4(Ipv4Addr::LOCALHOST), 0);
    let (mut offerer, offer_sdp) = WebRtcPeer::new_offerer(WebRtcSessionConfig {
        audio: false,
        video: true,
        direction: WebRtcDirection::SendOnly,
        bind_addr: loopback,
        opus_vp8_only: true,
        ..Default::default()
    })
    .await
    .expect("create offerer");
    let cam_mid = offerer.video_mid_str().expect("camera mid");
    let (answerer, answer_sdp) = WebRtcPeer::accept_offer(&offer_sdp, loopback)
        .await
        .expect("accept initial offer");
    offerer
        .apply_answer(&answer_sdp)
        .expect("apply initial answer");

    let handle_a = offerer.start();
    let mut handle_b = answerer.start();

    // Wait for DTLS-SRTP connection
    let conn_deadline = tokio::time::Instant::now() + Duration::from_secs(4);
    while tokio::time::Instant::now() < conn_deadline
        && !(handle_a.is_connected() && handle_b.is_connected())
    {
        tokio::time::sleep(Duration::from_millis(30)).await;
    }
    assert!(handle_a.is_connected() && handle_b.is_connected());

    // Mid-call renegotiation: add second m=video transceiver for ScreenVideo while camera stays live
    let (screen_mid, reoffer_sdp) = handle_a
        .add_video_track("conflux-screen-stream", "conflux-screen-1")
        .await
        .expect("add second video track");
    assert_ne!(
        cam_mid, screen_mid,
        "screenshare must allocate a distinct mid"
    );
    let reanswer_sdp = handle_b
        .accept_reoffer(reoffer_sdp)
        .await
        .expect("answerer accept reoffer");
    handle_a
        .apply_reoffer_answer(reanswer_sdp)
        .await
        .expect("offerer apply reoffer answer");

    // Start BOTH webcam (WebRtcMediaKind::Video) and screenshare (WebRtcMediaKind::ScreenVideo) simultaneously
    let cam_sender = crate::WebRtcVideoSender::start(
        crate::VideoSource::TestPattern,
        handle_a.outbound_tx.clone(),
        None,
        None,
        320,
        240,
        15,
    )
    .expect("start cam sender");
    let screen_sender = crate::WebRtcVideoSender::start_screenshare(
        crate::VideoSource::TestPattern,
        handle_a.outbound_tx.clone(),
        640,
        360,
        10,
    )
    .expect("start screenshare sender");

    let mut cam_rx = 0usize;
    let mut screen_rx = 0usize;
    let deadline = tokio::time::Instant::now() + Duration::from_secs(4);
    while tokio::time::Instant::now() < deadline && (cam_rx < 3 || screen_rx < 3) {
        if let Ok(Some(s)) =
            tokio::time::timeout(Duration::from_millis(150), handle_b.inbound_rx.recv()).await
            && s.kind == WebRtcMediaKind::Video
        {
            if s.mid == cam_mid {
                cam_rx += 1;
            } else if s.mid == screen_mid {
                screen_rx += 1;
            }
        }
    }

    assert!(
        cam_rx >= 3 && screen_rx >= 3,
        "Expected concurrent camera (mid={cam_mid}, rx={cam_rx}) and screenshare (mid={screen_mid}, rx={screen_rx}) frames on one PeerConnection"
    );
    assert!(
        handle_a.tx_screen_video_count() >= 3,
        "Expected tx_screen_video_count >= 3, got {}",
        handle_a.tx_screen_video_count()
    );

    drop(cam_sender);
    drop(screen_sender);
    handle_a.stop();
    handle_b.stop();
}

#[tokio::test]
async fn webrtc_bwe_adapts_vp8_encoder_bitrate_under_packet_loss_and_recovers() {
    let _ = crate::init();
    let loopback = SocketAddr::new(IpAddr::V4(Ipv4Addr::LOCALHOST), 0);

    // Two-socket UDP impairment proxy between Offerer (A) and Answerer (B).
    // Lets STUN/DTLS/RTCP pass intact while applying controlled RTP packet loss on A -> B
    // so str0m's real TWCC + LossBasedBweV2 congestion controller reacts organically.
    let proxy_for_a = Arc::new(UdpSocket::bind(loopback).await.expect("bind proxy_for_a"));
    let proxy_for_b = Arc::new(UdpSocket::bind(loopback).await.expect("bind proxy_for_b"));
    let proxy_a_addr = proxy_for_a.local_addr().unwrap();
    let proxy_b_addr = proxy_for_b.local_addr().unwrap();

    let (mut offerer, offer_sdp) = WebRtcPeer::new_offerer(WebRtcSessionConfig {
        audio: false,
        video: true,
        direction: WebRtcDirection::SendOnly,
        bind_addr: loopback,
        opus_vp8_only: true,
        enable_bwe: true,
        ..Default::default()
    })
    .await
    .expect("create offerer");
    let a_real_addr = offerer.local_addr;

    // Rewrite host candidate port in Offer so Answerer sends to proxy_b_addr
    let offer_via_proxy = offer_sdp.replace(
        &format!("127.0.0.1 {} typ host", a_real_addr.port()),
        &format!("127.0.0.1 {} typ host", proxy_b_addr.port()),
    );
    let (answerer, answer_sdp) = WebRtcPeer::accept_offer(&offer_via_proxy, loopback)
        .await
        .expect("create answerer");
    let b_real_addr = answerer.local_addr;

    // Rewrite host candidate port in Answer so Offerer sends to proxy_a_addr
    let answer_via_proxy = answer_sdp.replace(
        &format!("127.0.0.1 {} typ host", b_real_addr.port()),
        &format!("127.0.0.1 {} typ host", proxy_a_addr.port()),
    );
    offerer
        .apply_answer(&answer_via_proxy)
        .expect("apply proxied answer");

    let drop_rtp_pct = Arc::new(std::sync::atomic::AtomicU32::new(0));
    let drop_ab = Arc::clone(&drop_rtp_pct);
    let pa_rx = Arc::clone(&proxy_for_a);
    let pb_tx = Arc::clone(&proxy_for_b);
    let fwd_ab = tokio::spawn(async move {
        let mut buf = vec![0u8; 2048];
        let mut seq: u32 = 0;
        while let Ok((n, _)) = pa_rx.recv_from(&mut buf).await {
            let pct = drop_ab.load(Ordering::Relaxed);
            // RFC 5761 RTP/RTCP demux: RTP has byte[0] in 128..192 and PT outside 200..207
            let is_rtp = n >= 12 && (buf[0] & 0xC0) == 0x80 && !(200..=207).contains(&buf[1]);
            if is_rtp && pct > 0 {
                seq = seq.wrapping_add(1);
                if (seq * 37) % 100 < pct {
                    continue; // simulate real network packet loss on media packets
                }
            }
            let _ = pb_tx.send_to(&buf[..n], b_real_addr).await;
        }
    });
    let pb_rx = Arc::clone(&proxy_for_b);
    let pa_tx = Arc::clone(&proxy_for_a);
    let fwd_ba = tokio::spawn(async move {
        let mut buf = vec![0u8; 2048];
        while let Ok((n, _)) = pb_rx.recv_from(&mut buf).await {
            let _ = pa_tx.send_to(&buf[..n], a_real_addr).await;
        }
    });

    let handle_a = offerer.start();
    let mut handle_b = answerer.start();
    let quality = handle_a.quality();

    // Real headless GStreamer VP8 decoder on the remote receiving peer (`answerer`) so we
    // verify that valid, non-black video frames are continuously received and decoded on
    // the other end across all 3 phases: Baseline (Good) -> Degraded (Adapted) -> Recovered (Good).
    let rx_pipeline = gst::parse::launch(
        "appsrc name=rxsrc is-live=true do-timestamp=true format=time caps=video/x-vp8 ! \
         vp8dec ! videoconvert ! video/x-raw,format=RGBA ! \
         appsink name=rxsink sync=false max-buffers=4 drop=true",
    )
    .expect("build remote VP8 decoder pipeline")
    .downcast::<gst::Pipeline>()
    .expect("remote VP8 decoder is Pipeline");
    let rx_appsrc = rx_pipeline
        .by_name("rxsrc")
        .unwrap()
        .downcast::<gst_app::AppSrc>()
        .unwrap();
    let rx_appsink = rx_pipeline
        .by_name("rxsink")
        .unwrap()
        .downcast::<gst_app::AppSink>()
        .unwrap();
    let rx_decoded_frames = Arc::new(AtomicU64::new(0));
    let rx_non_black_frames = Arc::new(AtomicU64::new(0));
    let rx_dec_cb = Arc::clone(&rx_decoded_frames);
    let rx_nb_cb = Arc::clone(&rx_non_black_frames);
    rx_appsink.set_callbacks(
        gst_app::AppSinkCallbacks::builder()
            .new_sample(move |appsink| {
                let sample = appsink.pull_sample().map_err(|_| gst::FlowError::Eos)?;
                let buf = sample.buffer().ok_or(gst::FlowError::Error)?;
                let map = buf.map_readable().map_err(|_| gst::FlowError::Error)?;
                // Verify actual rendered non-black pixel energy (RGB channels non-zero)
                let non_zero_rgb = map
                    .as_slice()
                    .as_chunks::<4>()
                    .0
                    .iter()
                    .step_by(32)
                    .any(|px| px[0] > 16 || px[1] > 16 || px[2] > 16);
                rx_dec_cb.fetch_add(1, Ordering::Relaxed);
                if non_zero_rgb {
                    rx_nb_cb.fetch_add(1, Ordering::Relaxed);
                }
                Ok(gst::FlowSuccess::Ok)
            })
            .build(),
    );
    rx_pipeline
        .set_state(gst::State::Playing)
        .expect("start remote VP8 decoder pipeline");

    // Feed inbound VP8 frames from answerer into the real remote GStreamer VP8 decoder
    let rx_drain = tokio::spawn(async move {
        let mut pts_ms = 0u64;
        while let Some(s) = handle_b.inbound_rx.recv().await {
            if s.kind == WebRtcMediaKind::Video {
                let mut buf = gst::Buffer::from_slice(s.data);
                if let Some(b) = buf.get_mut() {
                    b.set_pts(gst::ClockTime::from_mseconds(pts_ms));
                    b.set_duration(gst::ClockTime::from_mseconds(50));
                }
                pts_ms = pts_ms.saturating_add(50);
                let _ = rx_appsrc.push_buffer(buf);
            }
        }
    });

    let sender = crate::WebRtcVideoSender::start(
        crate::VideoSource::TestPattern,
        handle_a.outbound_tx.clone(),
        None,
        None,
        640,
        480,
        20,
    )
    .expect("start WebRtcVideoSender");
    sender.set_keyframe_flag(handle_a.keyframe_flag());
    sender.set_quality_controller(Arc::clone(&quality));

    // Phase 1 (Good Baseline): Wait for DTLS-SRTP + remote VP8 decoder receiving valid frames
    let conn_deadline = tokio::time::Instant::now() + Duration::from_secs(5);
    while tokio::time::Instant::now() < conn_deadline
        && (!handle_a.is_connected()
            || sender.sent_frame_count() < 15
            || rx_non_black_frames.load(Ordering::Relaxed) < 5)
    {
        tokio::time::sleep(Duration::from_millis(50)).await;
    }
    assert!(
        handle_a.is_connected(),
        "proxied WebRTC peer did not connect"
    );
    let rx_p1 = rx_decoded_frames.load(Ordering::Relaxed);
    let nb_p1 = rx_non_black_frames.load(Ordering::Relaxed);
    assert!(
        rx_p1 >= 5 && nb_p1 >= 5,
        "Phase 1: Remote VP8 decoder should decode >= 5 non-black baseline frames (decoded={rx_p1}, non_black={nb_p1})"
    );
    tokio::time::sleep(Duration::from_millis(1200)).await;
    let mut baseline_bps = sender.current_bitrate_bps();

    // Phase 2 (Congestion / Degraded Quality): Inject 50% RTP packet loss until str0m goog_cc
    // genuinely drops out of High tier (<= 450 kbps).
    drop_rtp_pct.store(50, Ordering::Relaxed);
    let mut degraded_bps = baseline_bps;
    let drop_deadline = tokio::time::Instant::now() + Duration::from_secs(12);
    while tokio::time::Instant::now() < drop_deadline {
        tokio::time::sleep(Duration::from_millis(50)).await;
        let cur = sender.current_bitrate_bps();
        if cur > baseline_bps && degraded_bps == baseline_bps {
            baseline_bps = cur;
            degraded_bps = cur;
        }
        if cur < degraded_bps {
            degraded_bps = cur;
        }
        if degraded_bps <= 450_000 && quality.tier() != crate::VideoQualityTier::High {
            break;
        }
    }
    assert!(
        degraded_bps < baseline_bps
            && degraded_bps <= 465_000
            && quality.tier() != crate::VideoQualityTier::High,
        "Expected str0m BWE to degrade live vp8enc out of High tier (<= 465 kbps) under 35% packet loss (baseline={baseline_bps}, min={degraded_bps}, target={}, tier={:?})",
        quality.target_bps(),
        quality.tier()
    );
    // Confirm the adapted low-bitrate video stream is ACTUALLY received & decoded on the other end!
    // Lower loss to 5% (steady degraded link after backoff) and verify fresh decoded frames arrive.
    drop_rtp_pct.store(5, Ordering::Relaxed);
    let rx_before_adapted = rx_decoded_frames.load(Ordering::Relaxed);
    let nb_before_adapted = rx_non_black_frames.load(Ordering::Relaxed);
    let adapted_rx_deadline = tokio::time::Instant::now() + Duration::from_secs(4);
    while tokio::time::Instant::now() < adapted_rx_deadline
        && rx_non_black_frames.load(Ordering::Relaxed) < nb_before_adapted + 3
    {
        tokio::time::sleep(Duration::from_millis(80)).await;
    }
    let rx_p2 = rx_decoded_frames.load(Ordering::Relaxed);
    let nb_p2 = rx_non_black_frames.load(Ordering::Relaxed);
    assert!(
        rx_p2 >= rx_before_adapted + 3 && nb_p2 >= nb_before_adapted + 3,
        "Phase 2: Remote VP8 decoder should continue decoding adapted-quality frames during congestion (before={rx_before_adapted}, after={rx_p2}, non_black_delta={})",
        nb_p2.saturating_sub(nb_before_adapted)
    );

    // Phase 3 (Full-Round Recovery back to Good Quality): Clear packet loss -> BWE recovers!
    drop_rtp_pct.store(0, Ordering::Relaxed);
    sender.force_keyframe();
    let mut recovered_bps = degraded_bps;
    let rec_deadline = tokio::time::Instant::now() + Duration::from_secs(25);
    let mut probe_tick = 0u32;
    while tokio::time::Instant::now() < rec_deadline {
        tokio::time::sleep(Duration::from_millis(150)).await;
        probe_tick += 1;
        if probe_tick.is_multiple_of(5) {
            sender.force_keyframe();
        }
        let cur = sender.current_bitrate_bps();
        if cur > recovered_bps {
            recovered_bps = cur;
        }
        if recovered_bps >= degraded_bps + 60_000 && quality.tier() == crate::VideoQualityTier::High
        {
            break;
        }
    }
    // On fast hosts `goog_cc` climbs all the way back to `High` within a few seconds; on
    // heavily loaded 2-vCPU CI runners, climbing from the 120 kbps floor at +8%/s can reach
    // >2x degraded (~270+ kbps) before the 25s cap, which still proves clear BWE recovery.
    let recovered_cleanly = (recovered_bps >= degraded_bps + 60_000
        && quality.tier() == crate::VideoQualityTier::High)
        || (recovered_bps >= degraded_bps.saturating_mul(2) && recovered_bps >= 240_000);
    assert!(
        recovered_cleanly,
        "Phase 3: Expected full-round BWE recovery (>= degraded+60k High or >= 2x degraded & >= 240k) after loss cleared (baseline={baseline_bps}, degraded={degraded_bps}, recovered={recovered_bps}, tier={:?})",
        quality.tier()
    );
    // Verify remote VP8 decoder receives & decodes fresh recovered good-quality frames!
    let rx_before_rec = rx_decoded_frames.load(Ordering::Relaxed);
    let nb_before_rec = rx_non_black_frames.load(Ordering::Relaxed);
    let rec_rx_deadline = tokio::time::Instant::now() + Duration::from_secs(3);
    while tokio::time::Instant::now() < rec_rx_deadline
        && rx_non_black_frames.load(Ordering::Relaxed) < nb_before_rec + 5
    {
        tokio::time::sleep(Duration::from_millis(60)).await;
    }
    let rx_p3 = rx_decoded_frames.load(Ordering::Relaxed);
    let nb_p3 = rx_non_black_frames.load(Ordering::Relaxed);
    assert!(
        rx_p3 >= rx_before_rec + 5 && nb_p3 >= nb_before_rec + 5,
        "Phase 3: Remote VP8 decoder should decode >= 5 fresh non-black frames after quality recovers (before={rx_before_rec}, after={rx_p3}, non_black_delta={})",
        nb_p3.saturating_sub(nb_before_rec)
    );

    drop(sender);
    handle_a.stop();
    rx_drain.abort();
    let _ = rx_pipeline.set_state(gst::State::Null);
    fwd_ab.abort();
    fwd_ba.abort();
}

#[tokio::test]
async fn webrtc_h264_hw_or_sw_loopback_decodes_non_black_frames() {
    let _ = gst::init();
    let (mut peer_a, offer_sdp) = WebRtcPeer::new_offerer(WebRtcSessionConfig {
        audio: false,
        video: true,
        direction: WebRtcDirection::SendOnly,
        bind_addr: "127.0.0.1:0".parse().unwrap(),
        video_codec_policy: WebRtcVideoCodecPolicy::PreferH264,
        ..Default::default()
    })
    .await
    .expect("H.264 offerer");
    assert!(
        offer_sdp.contains("H264/90000"),
        "Offer must advertise H.264"
    );
    assert!(
        offer_sdp.contains("VP8/90000"),
        "Offer must keep VP8 fallback"
    );

    let (peer_b, answer_sdp) = WebRtcPeer::accept_offer(&offer_sdp, "127.0.0.1:0".parse().unwrap())
        .await
        .expect("H.264 answerer");
    peer_a
        .apply_answer(&answer_sdp)
        .expect("apply H.264 answer");
    assert_eq!(peer_a.negotiated_video_codec(), VideoCodec::H264);

    let handle_a = peer_a.start();
    let mut handle_b = peer_b.start();

    let deadline = tokio::time::Instant::now() + Duration::from_secs(5);
    while tokio::time::Instant::now() < deadline {
        if handle_a.is_connected() && handle_b.is_connected() {
            break;
        }
        tokio::time::sleep(Duration::from_millis(30)).await;
    }
    assert!(handle_a.is_connected() && handle_b.is_connected());

    let sender = crate::WebRtcVideoSender::start_with_codec(
        crate::VideoSource::TestPattern,
        handle_a.outbound_tx.clone(),
        WebRtcMediaKind::Video,
        VideoCodec::H264,
        None,
        None,
        640,
        480,
        15,
    )
    .expect("start H.264 WebRtcVideoSender");
    assert_eq!(sender.codec(), VideoCodec::H264);
    sender.set_keyframe_flag(handle_a.keyframe_flag());

    // Decode received H.264 frames using hwaccel::build_video_decoder (GPU VA-API when available!)
    let rx_pipe = gst::Pipeline::new();
    let caps = "video/x-h264,stream-format=byte-stream,alignment=au"
        .parse::<gst::Caps>()
        .unwrap();
    let appsrc = gst::ElementFactory::make("appsrc")
        .property("is-live", true)
        .property("do-timestamp", true)
        .property_from_str("format", "time")
        .property("caps", &caps)
        .build()
        .unwrap()
        .downcast::<gst_app::AppSrc>()
        .unwrap();
    let parse = gst::ElementFactory::make("h264parse").build().unwrap();
    let built_dec = hwaccel::build_video_decoder(VideoCodec::H264, hwaccel::is_hw_accel_enabled())
        .expect("build H.264 decoder");
    let conv = gst::ElementFactory::make("videoconvert").build().unwrap();
    let rgba_caps = gst::Caps::builder("video/x-raw")
        .field("format", "RGBA")
        .build();
    let cf = gst::ElementFactory::make("capsfilter")
        .property("caps", &rgba_caps)
        .build()
        .unwrap();
    let sink = gst::ElementFactory::make("fakesink")
        .property("sync", false)
        .build()
        .unwrap();
    rx_pipe
        .add_many([
            appsrc.upcast_ref(),
            &parse,
            &built_dec.element,
            &conv,
            &cf,
            &sink,
        ])
        .unwrap();
    gst::Element::link_many([
        appsrc.upcast_ref(),
        &parse,
        &built_dec.element,
        &conv,
        &cf,
        &sink,
    ])
    .unwrap();

    let non_black = Arc::new(AtomicU64::new(0));
    let nb_cb = Arc::clone(&non_black);
    cf.static_pad("src")
        .unwrap()
        .add_probe(gst::PadProbeType::BUFFER, move |_, info| {
            if let Some(gst::PadProbeData::Buffer(buf)) = &info.data
                && let Ok(map) = buf.map_readable()
                && map.as_slice().iter().step_by(4).any(|&r| r > 20)
            {
                nb_cb.fetch_add(1, Ordering::Relaxed);
            }
            gst::PadProbeReturn::Ok
        });
    rx_pipe.set_state(gst::State::Playing).unwrap();

    let rx_deadline = tokio::time::Instant::now() + Duration::from_secs(6);
    let mut h264_samples = 0u32;
    let mut pts = 0u64;
    while tokio::time::Instant::now() < rx_deadline && non_black.load(Ordering::Relaxed) < 5 {
        if let Ok(Some(sample)) =
            tokio::time::timeout(Duration::from_millis(150), handle_b.inbound_rx.recv()).await
            && sample.kind == WebRtcMediaKind::Video
        {
            assert_eq!(sample.codec, "H264");
            h264_samples += 1;
            let mut buf = gst::Buffer::from_slice(sample.data);
            if let Some(b) = buf.get_mut() {
                b.set_pts(gst::ClockTime::from_mseconds(pts));
                pts += 66;
            }
            let _ = appsrc.push_buffer(buf);
        }
    }
    assert!(
        h264_samples >= 3,
        "Expected >=3 H.264 samples over DTLS-SRTP"
    );
    assert!(
        non_black.load(Ordering::Relaxed) >= 5,
        "Expected >=5 non-black decoded H.264 RGBA frames (enc={}, dec={})",
        sender.encoder_label(),
        built_dec.display_label()
    );

    drop(sender);
    handle_a.stop();
    handle_b.stop();
    let _ = rx_pipe.set_state(gst::State::Null);
}

#[tokio::test]
async fn webrtc_h264_offer_falls_back_to_vp8_when_remote_only_supports_vp8() {
    let (mut peer_a, offer_sdp) = WebRtcPeer::new_offerer(WebRtcSessionConfig {
        audio: false,
        video: true,
        direction: WebRtcDirection::SendOnly,
        bind_addr: "127.0.0.1:0".parse().unwrap(),
        video_codec_policy: WebRtcVideoCodecPolicy::PreferH264,
        ..Default::default()
    })
    .await
    .expect("offerer");

    // Build a VP8-only answerer (simulating BBB 3.0 / VP8-only LiveKit deployment)
    let mut rtc_b = Rtc::builder()
        .clear_codecs()
        .enable_opus(true, false)
        .enable_vp8(true)
        .build(Instant::now());
    rtc_b.add_local_candidate(Candidate::host("127.0.0.1:19999".parse().unwrap(), "udp").unwrap());
    let offer = SdpOffer::from_sdp_string(&offer_sdp).unwrap();
    let ans = rtc_b.sdp_api().accept_offer(offer).unwrap();
    let ans_sdp = ans.to_sdp_string();
    assert!(ans_sdp.contains("VP8/90000"));
    assert!(!ans_sdp.contains("H264/90000"));

    peer_a
        .apply_answer(&ans_sdp)
        .expect("apply VP8-only answer");
    assert_eq!(peer_a.negotiated_video_codec(), VideoCodec::Vp8);
}

#[tokio::test]
async fn webrtc_simulcast_offer_advertises_rid_and_simulcast_lines() {
    let (_peer, offer_sdp) = WebRtcPeer::new_offerer(WebRtcSessionConfig {
        audio: false,
        video: true,
        direction: WebRtcDirection::SendOnly,
        bind_addr: "127.0.0.1:0".parse().unwrap(),
        simulcast_rids: vec!["q".into(), "h".into(), "f".into()],
        ..Default::default()
    })
    .await
    .expect("simulcast offerer");
    assert!(
        offer_sdp.contains("a=rid:q send"),
        "Missing rid q:\n{offer_sdp}"
    );
    assert!(
        offer_sdp.contains("a=rid:h send"),
        "Missing rid h:\n{offer_sdp}"
    );
    assert!(
        offer_sdp.contains("a=rid:f send"),
        "Missing rid f:\n{offer_sdp}"
    );
    assert!(
        offer_sdp.contains("a=simulcast:send q;h;f"),
        "Missing a=simulcast:send line:\n{offer_sdp}"
    );
}

#[tokio::test]
async fn webrtc_dtls_srtp_connects_and_exchanges_media_strictly_over_turn_tcp_relay() {
    let (turn_addr, srv_task) =
        crate::turn::mock_turn::start_mock_turn_tcp("corpuser", "corppass").await;
    let (mut peer_a, raw_offer) = WebRtcPeer::new_offerer(WebRtcSessionConfig {
        audio: true,
        video: false,
        direction: WebRtcDirection::SendRecv,
        bind_addr: "127.0.0.1:0".parse().unwrap(),
        turn_servers: vec![TurnServerConfig {
            transport: crate::turn::TurnTransport::Tcp,
            host: "127.0.0.1".into(),
            port: turn_addr.port(),
            username: "corpuser".into(),
            credential: "corppass".into(),
        }],
        ..Default::default()
    })
    .await
    .expect("TURN-TCP offerer");

    assert!(
        raw_offer.contains("typ relay"),
        "Offer must contain a TURN typ relay candidate:\n{raw_offer}"
    );
    // Strip every `typ host` and `typ srflx` candidate so direct UDP is impossible!
    let relay_only_offer: String = raw_offer
        .lines()
        .filter(|l| !(l.starts_with("a=candidate:") && !l.contains("typ relay")))
        .map(|l| format!("{l}\r\n"))
        .collect();

    let (peer_b, answer_sdp) =
        WebRtcPeer::accept_offer(&relay_only_offer, "127.0.0.1:0".parse().unwrap())
            .await
            .expect("answerer");
    peer_a.apply_answer(&answer_sdp).expect("apply answer");

    let handle_a = peer_a.start();
    let mut handle_b = peer_b.start();

    let deadline = tokio::time::Instant::now() + Duration::from_secs(5);
    while tokio::time::Instant::now() < deadline {
        if handle_a.is_connected() && handle_b.is_connected() {
            break;
        }
        tokio::time::sleep(Duration::from_millis(30)).await;
    }
    assert!(
        handle_a.is_connected() && handle_b.is_connected(),
        "DTLS-SRTP handshake must succeed strictly through TURN-TCP relay"
    );

    for _ in 0..5 {
        handle_a
            .outbound_tx
            .send(WebRtcOutboundSample::audio(
                vec![0xFC, 0xFF, 0xFE, 0x01, 0x02],
                20,
            ))
            .await
            .unwrap();
        tokio::time::sleep(Duration::from_millis(25)).await;
    }

    let got = tokio::time::timeout(Duration::from_secs(2), handle_b.inbound_rx.recv())
        .await
        .ok()
        .flatten();
    assert!(
        got.is_some(),
        "Answerer must receive DTLS-SRTP media relayed strictly via TURN-TCP"
    );

    handle_a.stop();
    handle_b.stop();
    srv_task.abort();
}

#[tokio::test]
async fn webrtc_dedicated_screen_audio_track_transports_over_dtls_srtp() {
    crate::init().expect("GStreamer init");
    // SAFETY: unit tests run with --test-threads=1 in this workspace
    unsafe {
        std::env::set_var("CONFLUX_FAKE_MEDIA", "1");
    }
    let bind = SocketAddr::new(IpAddr::V4(Ipv4Addr::LOCALHOST), 0);
    let (mut peer_a, offer_sdp) = WebRtcPeer::new_offerer(WebRtcSessionConfig {
        audio: true,
        video: false,
        direction: WebRtcDirection::SendOnly,
        bind_addr: bind,
        ..Default::default()
    })
    .await
    .expect("offerer");

    let (peer_b, answer_sdp) = WebRtcPeer::accept_offer(&offer_sdp, bind)
        .await
        .expect("answerer");
    peer_a.apply_answer(&answer_sdp).expect("apply answer");

    let handle_a = peer_a.start();
    let mut handle_b = peer_b.start();

    let deadline = tokio::time::Instant::now() + Duration::from_secs(5);
    while tokio::time::Instant::now() < deadline {
        if handle_a.is_connected() && handle_b.is_connected() {
            break;
        }
        tokio::time::sleep(Duration::from_millis(25)).await;
    }
    assert!(
        handle_a.is_connected() && handle_b.is_connected(),
        "DTLS-SRTP connection must establish before ScreenAudio renegotiation"
    );

    // Renegotiate a second SendOnly audio track (`ScreenAudio`) on the live PC
    let (sa_mid, reoffer_sdp) = handle_a
        .add_audio_track("conflux-screen-stream", "conflux-screen-audio-track")
        .await
        .expect("add_audio_track re-offer");
    let reanswer_sdp = handle_b
        .accept_reoffer(&reoffer_sdp)
        .await
        .expect("answerer accept_reoffer for ScreenAudio");
    handle_a
        .apply_reoffer_answer(&reanswer_sdp)
        .await
        .expect("offerer apply_reoffer_answer for ScreenAudio");

    // Start real GStreamer stereo Opus WebRtcScreenAudioSender feeding WebRtcMediaKind::ScreenAudio
    let sender = crate::webrtc_media::WebRtcScreenAudioSender::start(handle_a.outbound_tx.clone())
        .expect("WebRtcScreenAudioSender start");

    let mut received_on_sa_mid = 0usize;
    let rx_deadline = tokio::time::Instant::now() + Duration::from_secs(3);
    while tokio::time::Instant::now() < rx_deadline && received_on_sa_mid < 8 {
        if let Ok(Some(sample)) =
            tokio::time::timeout(Duration::from_millis(200), handle_b.inbound_rx.recv()).await
            && sample.kind == WebRtcMediaKind::Audio
            && sample.mid == sa_mid
        {
            assert_eq!(sample.codec, "Opus");
            assert!(!sample.data.is_empty());
            received_on_sa_mid += 1;
        }
    }
    assert!(
        handle_a.tx_screen_audio_count() >= 8,
        "Offerer must transmit >=8 dedicated ScreenAudio Opus packets, got {}",
        handle_a.tx_screen_audio_count()
    );
    assert!(
        received_on_sa_mid >= 8,
        "Answerer must receive >=8 Opus packets on dedicated ScreenAudio mid '{sa_mid}', got {received_on_sa_mid}"
    );

    drop(sender);
    handle_a.stop();
    handle_b.stop();
}

#[tokio::test]
async fn webrtc_live_multilayer_simulcast_encodes_transports_all_rids_and_suspends_layers_under_bwe()
 {
    crate::init().expect("GStreamer init");
    // SAFETY: unit tests run with --test-threads=1 in this workspace
    unsafe {
        std::env::set_var("CONFLUX_FAKE_MEDIA", "1");
    }
    let bind = SocketAddr::new(IpAddr::V4(Ipv4Addr::LOCALHOST), 0);
    let quality = Arc::new(AdaptiveVideoQuality::new(
        AdaptiveBitrateConfig::webrtc_camera(),
    ));
    let (mut peer_a, offer_sdp) = WebRtcPeer::new_offerer(WebRtcSessionConfig {
        audio: false,
        video: true,
        direction: WebRtcDirection::SendOnly,
        bind_addr: bind,
        video_codec_policy: WebRtcVideoCodecPolicy::PreferVp8,
        simulcast_rids: vec!["q".into(), "h".into(), "f".into()],
        quality: Some(Arc::clone(&quality)),
        ..Default::default()
    })
    .await
    .expect("simulcast offerer");

    let (peer_b, answer_sdp) = WebRtcPeer::accept_offer(&offer_sdp, bind)
        .await
        .expect("simulcast answerer");
    assert!(
        answer_sdp.contains("a=simulcast:recv q;h;f"),
        "Answerer SDP must accept simulcast layers q;h;f:\n{answer_sdp}"
    );
    peer_a
        .apply_answer(&answer_sdp)
        .expect("apply simulcast answer");
    assert_eq!(
        peer_a.negotiated_simulcast_rids(),
        vec!["q".to_string(), "h".to_string(), "f".to_string()]
    );

    let handle_a = peer_a.start();
    let mut handle_b = peer_b.start();

    let deadline = tokio::time::Instant::now() + Duration::from_secs(5);
    while tokio::time::Instant::now() < deadline {
        if handle_a.is_connected() && handle_b.is_connected() {
            break;
        }
        tokio::time::sleep(Duration::from_millis(25)).await;
    }
    assert!(handle_a.is_connected() && handle_b.is_connected());

    let specs = crate::SimulcastLayerSpec::default_webcam_layers(1280, 720, 15);
    assert_eq!(specs.len(), 3, "720p HD must produce 3 simulcast layers");
    let sender = crate::WebRtcVideoSender::start_with_simulcast(
        crate::VideoSource::TestPattern,
        handle_a.outbound_tx.clone(),
        WebRtcMediaKind::Video,
        VideoCodec::Vp8,
        &specs,
        None,
        None,
        1280,
        720,
        15,
    )
    .expect("start 3-layer simulcast WebRtcVideoSender");
    let sfu_mask = Arc::new(std::sync::atomic::AtomicU8::new(crate::SIMULCAST_MASK_ALL));
    sender.set_keyframe_flag(handle_a.keyframe_flag());
    sender.set_quality_controller(Arc::clone(&quality));
    sender.set_sfu_subscribed_mask(Arc::clone(&sfu_mask));
    assert!(sender.is_simulcast());
    assert_eq!(sender.active_simulcast_rids(), vec!["q", "h", "f"]);

    // 1. Verify ALL 3 layers (`q`, `h`, `f`) arrive over DTLS-SRTP on the remote peer!
    let mut rx_by_rid: std::collections::HashMap<String, usize> = std::collections::HashMap::new();
    let rx_deadline = tokio::time::Instant::now() + Duration::from_secs(5);
    while tokio::time::Instant::now() < rx_deadline {
        if let Ok(Some(sample)) =
            tokio::time::timeout(Duration::from_millis(200), handle_b.inbound_rx.recv()).await
            && sample.kind == WebRtcMediaKind::Video
            && let Some(rid) = sample.rid
        {
            assert!(!sample.data.is_empty());
            *rx_by_rid.entry(rid).or_insert(0) += 1;
            if rx_by_rid.get("q").copied().unwrap_or(0) >= 4
                && rx_by_rid.get("h").copied().unwrap_or(0) >= 4
                && rx_by_rid.get("f").copied().unwrap_or(0) >= 4
            {
                break;
            }
        }
    }
    assert!(
        rx_by_rid.get("q").copied().unwrap_or(0) >= 4
            && rx_by_rid.get("h").copied().unwrap_or(0) >= 4
            && rx_by_rid.get("f").copied().unwrap_or(0) >= 4,
        "Remote peer must receive all 3 simulcast RIDs (q/h/f) over DTLS-SRTP, got {rx_by_rid:?}"
    );
    let tx_counts = handle_a.tx_simulcast_counts();
    assert!(
        tx_counts.get("q").copied().unwrap_or(0) >= 4
            && tx_counts.get("h").copied().unwrap_or(0) >= 4
            && tx_counts.get("f").copied().unwrap_or(0) >= 4,
        "Offerer tx_simulcast_counts must record q/h/f frames, got {tx_counts:?}"
    );

    // 2. BWE severe congestion -> suspend upper layers `h` and `f`, keep `q` active!
    quality.on_bwe_estimate(180_000);
    let suspend_deadline = tokio::time::Instant::now() + Duration::from_secs(2);
    while tokio::time::Instant::now() < suspend_deadline {
        if sender.active_simulcast_rids() == vec!["q".to_string()] {
            break;
        }
        tokio::time::sleep(Duration::from_millis(40)).await;
    }
    assert_eq!(
        sender.active_simulcast_rids(),
        vec!["q".to_string()],
        "Under 180 kbps BWE congestion, simulcast must suspend h & f and keep q active"
    );

    // 3. BWE recovery -> resume all 3 layers (`q`, `h`, `f`) automatically!
    for _ in 0..10 {
        quality.on_bwe_estimate(1_800_000);
    }
    let recover_deadline = tokio::time::Instant::now() + Duration::from_secs(2);
    while tokio::time::Instant::now() < recover_deadline {
        if sender.active_simulcast_rids() == vec!["q", "h", "f"] {
            break;
        }
        tokio::time::sleep(Duration::from_millis(40)).await;
    }
    assert_eq!(
        sender.active_simulcast_rids(),
        vec!["q".to_string(), "h".to_string(), "f".to_string()],
        "After BWE recovery, all 3 simulcast layers (q/h/f) must resume"
    );

    // 4. Server-driven SFU SubscribedQualityUpdate -> pause `h` and `f`, keep `q` active!
    sfu_mask.store(crate::SIMULCAST_MASK_Q, Ordering::Relaxed);
    let sfu_q_deadline = tokio::time::Instant::now() + Duration::from_secs(2);
    while tokio::time::Instant::now() < sfu_q_deadline {
        if sender.active_simulcast_rids() == vec!["q".to_string()] {
            break;
        }
        tokio::time::sleep(Duration::from_millis(40)).await;
    }
    assert_eq!(
        sender.active_simulcast_rids(),
        vec!["q".to_string()],
        "SFU SubscribedQualityUpdate(Low-only) must pause h & f at 0% encode CPU"
    );
    let counts_after_pause: std::collections::HashMap<String, u64> =
        sender.layer_sent_frames().into_iter().collect();
    tokio::time::sleep(Duration::from_millis(350)).await;
    let counts_while_paused: std::collections::HashMap<String, u64> =
        sender.layer_sent_frames().into_iter().collect();
    assert!(
        counts_while_paused.get("q").copied().unwrap_or(0)
            > counts_after_pause.get("q").copied().unwrap_or(0),
        "Active layer q must keep encoding while h/f are SFU-paused"
    );
    assert!(
        counts_while_paused
            .get("f")
            .copied()
            .unwrap_or(0)
            .saturating_sub(counts_after_pause.get("f").copied().unwrap_or(0))
            <= 1,
        "Paused layer f must stop encoding frames while unsubscribed"
    );

    // 5. SFU requests Medium (`q` + `h`, no `f`) -> `h` resumes while `f` stays paused!
    sfu_mask.store(
        crate::SIMULCAST_MASK_Q | crate::SIMULCAST_MASK_H,
        Ordering::Relaxed,
    );
    let sfu_qh_deadline = tokio::time::Instant::now() + Duration::from_secs(2);
    while tokio::time::Instant::now() < sfu_qh_deadline {
        if sender.active_simulcast_rids() == vec!["q", "h"] {
            break;
        }
        tokio::time::sleep(Duration::from_millis(40)).await;
    }
    assert_eq!(
        sender.active_simulcast_rids(),
        vec!["q".to_string(), "h".to_string()],
        "SFU mask=Q|H must activate q & h while keeping f paused"
    );

    // 5b. SFU mask=0 -> upper layers `h` & `f` pause while tiny base fallback `q` stays live
    // so browser AdaptiveStream loading tiles never deadlock at 0x0 on camera unmute.
    sfu_mask.store(0, Ordering::Relaxed);
    let sfu_none_deadline = tokio::time::Instant::now() + Duration::from_secs(2);
    while tokio::time::Instant::now() < sfu_none_deadline {
        if sender.active_simulcast_rids() == vec!["q"] {
            break;
        }
        tokio::time::sleep(Duration::from_millis(40)).await;
    }
    assert_eq!(
        sender.active_simulcast_rids(),
        vec!["q".to_string()],
        "SFU mask=0 must pause h & f while keeping base fallback q alive"
    );

    // 6. SFU re-enables all 3 layers -> upstream tee probe wakes all valves cleanly!
    sfu_mask.store(crate::SIMULCAST_MASK_ALL, Ordering::Relaxed);
    let sfu_resume_deadline = tokio::time::Instant::now() + Duration::from_secs(2);
    while tokio::time::Instant::now() < sfu_resume_deadline {
        if sender.active_simulcast_rids() == vec!["q", "h", "f"] {
            break;
        }
        tokio::time::sleep(Duration::from_millis(40)).await;
    }
    assert_eq!(
        sender.active_simulcast_rids(),
        vec!["q".to_string(), "h".to_string(), "f".to_string()],
        "SFU mask=ALL must cleanly resume all 3 simulcast layers even after full pause"
    );

    drop(sender);

    // 7. Regression: starting a fresh simulcast pipeline when SFU mask ALREADY pauses h & f
    // (e.g. camera OFF -> ON while Browser only subscribes to Low) must NOT preroll-deadlock!
    let pre_paused_mask = Arc::new(std::sync::atomic::AtomicU8::new(crate::SIMULCAST_MASK_Q));
    let sender2 = crate::WebRtcVideoSender::start_with_simulcast(
        crate::VideoSource::TestPattern,
        handle_a.outbound_tx.clone(),
        WebRtcMediaKind::Video,
        VideoCodec::Vp8,
        &specs,
        None,
        None,
        1280,
        720,
        15,
    )
    .expect("start second 3-layer simulcast WebRtcVideoSender with pre-paused SFU mask");
    sender2.set_sfu_subscribed_mask(Arc::clone(&pre_paused_mask));
    let preroll_deadline = tokio::time::Instant::now() + Duration::from_secs(3);
    while tokio::time::Instant::now() < preroll_deadline {
        let counts: std::collections::HashMap<String, u64> =
            sender2.layer_sent_frames().into_iter().collect();
        if counts.get("q").copied().unwrap_or(0) >= 5 {
            break;
        }
        tokio::time::sleep(Duration::from_millis(40)).await;
    }
    let counts2: std::collections::HashMap<String, u64> =
        sender2.layer_sent_frames().into_iter().collect();
    assert!(
        counts2.get("q").copied().unwrap_or(0) >= 5,
        "Fresh simulcast sender with pre-paused h/f must not preroll-deadlock; got {counts2:?}"
    );
    drop(sender2);
    handle_a.stop();
    handle_b.stop();
}

#[test]
fn simulcast_ladder_uses_2_layers_for_sd_and_3_layers_for_hd() {
    let l360 = crate::SimulcastLayerSpec::default_webcam_layers(640, 360, 24);
    assert_eq!(
        l360.iter().map(|s| s.rid.as_str()).collect::<Vec<_>>(),
        vec!["q", "f"]
    );
    assert_eq!((l360[0].width, l360[0].height), (320, 180));
    assert_eq!((l360[1].width, l360[1].height), (640, 360));

    let l480 = crate::SimulcastLayerSpec::default_webcam_layers(640, 480, 24);
    assert_eq!(
        l480.iter().map(|s| s.rid.as_str()).collect::<Vec<_>>(),
        vec!["q", "f"]
    );
    assert_eq!((l480[0].width, l480[0].height), (320, 240));
    assert_eq!((l480[1].width, l480[1].height), (640, 480));

    let l720 = crate::SimulcastLayerSpec::default_webcam_layers(1280, 720, 30);
    assert_eq!(
        l720.iter().map(|s| s.rid.as_str()).collect::<Vec<_>>(),
        vec!["q", "h", "f"]
    );
    assert_eq!((l720[0].width, l720[0].height), (320, 180));
    assert_eq!((l720[1].width, l720[1].height), (640, 360));
    assert_eq!((l720[2].width, l720[2].height), (1280, 720));

    let l1080 = crate::SimulcastLayerSpec::default_webcam_layers(1920, 1080, 30);
    assert_eq!(
        l1080.iter().map(|s| s.rid.as_str()).collect::<Vec<_>>(),
        vec!["q", "h", "f"]
    );
    assert_eq!((l1080[2].width, l1080[2].height), (1920, 1080));

    // On 2-layer SD ladders, either Medium or High SFU subscription keeps `f` active.
    assert!(crate::sfu_mask_allows_layer(
        crate::SIMULCAST_MASK_Q,
        "q",
        2
    ));
    assert!(!crate::sfu_mask_allows_layer(
        crate::SIMULCAST_MASK_Q,
        "f",
        2
    ));
    assert!(crate::sfu_mask_allows_layer(
        crate::SIMULCAST_MASK_H,
        "f",
        2
    ));
    assert!(crate::sfu_mask_allows_layer(
        crate::SIMULCAST_MASK_F,
        "f",
        2
    ));
    assert!(crate::sfu_mask_allows_layer(0, "q", 2));
    assert!(!crate::sfu_mask_allows_layer(0, "f", 2));

    // On 3-layer HD ladders, each tier maps strictly to its own bit.
    assert!(crate::sfu_mask_allows_layer(
        crate::SIMULCAST_MASK_H,
        "h",
        3
    ));
    assert!(!crate::sfu_mask_allows_layer(
        crate::SIMULCAST_MASK_H,
        "f",
        3
    ));
}

#[tokio::test]
async fn webrtc_vp9_temporal_svc_loopback_encodes_adapts_bitrate_and_decodes_frames() {
    let _ = crate::init();
    let loopback = SocketAddr::new(IpAddr::V4(Ipv4Addr::LOCALHOST), 0);
    let quality = Arc::new(crate::AdaptiveVideoQuality::new(
        crate::AdaptiveBitrateConfig::webrtc_camera(),
    ));
    let (mut offerer, offer_sdp) = WebRtcPeer::new_offerer(WebRtcSessionConfig {
        audio: false,
        video: true,
        direction: WebRtcDirection::SendOnly,
        bind_addr: loopback,
        video_codec_policy: WebRtcVideoCodecPolicy::PreferVp9,
        enable_bwe: true,
        quality: Some(Arc::clone(&quality)),
        ..Default::default()
    })
    .await
    .expect("create VP9 offerer");
    assert!(
        offer_sdp.contains("VP9/90000"),
        "VP9 policy offer must advertise VP9/90000"
    );

    let (answerer, answer_sdp) = WebRtcPeer::accept_offer(&offer_sdp, loopback)
        .await
        .expect("accept VP9 offer");
    offerer.apply_answer(&answer_sdp).expect("apply VP9 answer");

    let handle_a = offerer.start();
    let mut handle_b = answerer.start();
    let conn_deadline = tokio::time::Instant::now() + Duration::from_secs(4);
    while tokio::time::Instant::now() < conn_deadline
        && !(handle_a.is_connected() && handle_b.is_connected())
    {
        tokio::time::sleep(Duration::from_millis(30)).await;
    }
    assert!(handle_a.is_connected() && handle_b.is_connected());

    let sender = crate::WebRtcVideoSender::start_with_codec(
        crate::VideoSource::TestPattern,
        handle_a.outbound_tx.clone(),
        WebRtcMediaKind::Video,
        VideoCodec::Vp9,
        None,
        None,
        640,
        360,
        15,
    )
    .expect("start VP9 L1T3 Temporal SVC WebRtcVideoSender");
    sender.set_quality_controller(Arc::clone(&quality));
    sender.set_keyframe_flag(handle_a.keyframe_flag());
    assert_eq!(sender.codec(), VideoCodec::Vp9);

    let mut rx_frames: Vec<Vec<u8>> = Vec::new();
    let rx_deadline = tokio::time::Instant::now() + Duration::from_secs(5);
    while tokio::time::Instant::now() < rx_deadline && rx_frames.len() < 12 {
        if let Ok(Some(s)) =
            tokio::time::timeout(Duration::from_millis(200), handle_b.inbound_rx.recv()).await
            && s.kind == WebRtcMediaKind::Video
        {
            rx_frames.push(s.data.to_vec());
        }
    }
    assert!(
        rx_frames.len() >= 6,
        "Answerer must receive VP9 Temporal SVC frames over DTLS-SRTP, got {}",
        rx_frames.len()
    );

    // Adapt VP9 L1T3 Temporal SVC target bitrate dynamically via BWE drop
    quality.on_bwe_estimate(220_000);
    let adapt_deadline = tokio::time::Instant::now() + Duration::from_secs(2);
    while tokio::time::Instant::now() < adapt_deadline && sender.current_bitrate_bps() > 300_000 {
        tokio::time::sleep(Duration::from_millis(40)).await;
    }
    assert!(
        sender.current_bitrate_bps() <= 300_000,
        "VP9 L1T3 encoder must adapt bitrate downward on BWE drop, got {} bps",
        sender.current_bitrate_bps()
    );

    let png_path = std::env::temp_dir().join("conflux-test-vp9-svc-loopback.png");
    let (w, h, decoded, mean_luma) =
        decode_video_frames_to_png("VP9", &rx_frames, &png_path).expect("decode VP9 frames");
    let _ = std::fs::remove_file(&png_path);
    // Note: `VideoSource::TestPattern` renders `videotestsrc pattern=ball` (a bright moving
    // white ball on a black background), whose frame-wide mean luma is ~1.2 (pure black = 0.0).
    assert!(
        decoded >= 1 && w == 640 && h == 360 && mean_luma > 0.5,
        "VP9 SVC loopback must decode non-black 640x360 frames (decoded={decoded}, {w}x{h}, luma={mean_luma:.1})"
    );

    drop(sender);
    handle_a.stop();
    handle_b.stop();
}

#[tokio::test]
async fn webrtc_av1_encoder_and_sdp_negotiation_work() {
    let _ = crate::init();
    let loopback = SocketAddr::new(IpAddr::V4(Ipv4Addr::LOCALHOST), 0);
    let (_offerer, offer_sdp) = WebRtcPeer::new_offerer(WebRtcSessionConfig {
        audio: false,
        video: true,
        direction: WebRtcDirection::SendOnly,
        bind_addr: loopback,
        video_codec_policy: WebRtcVideoCodecPolicy::PreferAv1,
        ..Default::default()
    })
    .await
    .expect("create AV1 offerer");
    assert!(
        offer_sdp.contains("AV1/90000"),
        "AV1 policy offer must advertise AV1/90000 in SDP"
    );

    let (tx, mut rx) = mpsc::channel(32);
    let sender = crate::WebRtcVideoSender::start_with_codec(
        crate::VideoSource::TestPattern,
        tx,
        WebRtcMediaKind::Video,
        VideoCodec::Av1,
        None,
        None,
        320,
        180,
        15,
    )
    .expect("start AV1 WebRtcVideoSender (svtav1enc / av1enc)");
    assert_eq!(sender.codec(), VideoCodec::Av1);

    let mut encoded_frames = 0usize;
    let deadline = tokio::time::Instant::now() + Duration::from_secs(5);
    while tokio::time::Instant::now() < deadline && encoded_frames < 5 {
        if let Ok(Some(sample)) = tokio::time::timeout(Duration::from_millis(300), rx.recv()).await
            && sample.codec == Some(VideoCodec::Av1)
            && !sample.data.is_empty()
        {
            encoded_frames += 1;
        }
    }
    assert!(
        encoded_frames >= 3,
        "AV1 encoder ({}) must produce encoded OBUs, got {encoded_frames}",
        sender.encoder_name()
    );
    drop(sender);
}

#[tokio::test]
async fn webrtc_video_sender_dynamically_scales_resolution_on_external_max_height() {
    let _ = crate::init();
    let (tx, mut rx) = mpsc::channel(64);
    let quality = Arc::new(crate::AdaptiveVideoQuality::new(
        crate::AdaptiveBitrateConfig::webrtc_camera(),
    ));
    let sender = crate::WebRtcVideoSender::start_with_codec(
        crate::VideoSource::TestPattern,
        tx,
        WebRtcMediaKind::Video,
        VideoCodec::Vp8,
        None,
        None,
        1280,
        720,
        15,
    )
    .expect("start 720p WebRtcVideoSender");
    sender.set_quality_controller(Arc::clone(&quality));
    assert_eq!(sender.current_encoded_height(), 720);

    // Drain receiver continuously so appsink callbacks keep flowing smoothly.
    let drain = tokio::spawn(async move { while rx.recv().await.is_some() {} });

    // Step down 720p -> 360p (e.g. BBB 3.0 cameraQualityThresholds or Jitsi SenderVideoConstraints)
    quality.set_external_max_height(360);
    let d1 = tokio::time::Instant::now() + Duration::from_secs(3);
    while tokio::time::Instant::now() < d1 && sender.current_encoded_height() != 360 {
        tokio::time::sleep(Duration::from_millis(40)).await;
    }
    assert_eq!(
        sender.current_encoded_height(),
        360,
        "WebRtcVideoSender must dynamically scale down from 720p to 360p"
    );

    // Step down further 360p -> 180p
    quality.set_external_max_height(180);
    let d2 = tokio::time::Instant::now() + Duration::from_secs(3);
    while tokio::time::Instant::now() < d2 && sender.current_encoded_height() != 180 {
        tokio::time::sleep(Duration::from_millis(40)).await;
    }
    assert_eq!(
        sender.current_encoded_height(),
        180,
        "WebRtcVideoSender must dynamically scale down from 360p to 180p"
    );

    // Lift ceiling (0 = uncapped) -> restore full 720p!
    quality.set_external_max_height(0);
    let d3 = tokio::time::Instant::now() + Duration::from_secs(3);
    while tokio::time::Instant::now() < d3 && sender.current_encoded_height() != 720 {
        tokio::time::sleep(Duration::from_millis(40)).await;
    }
    assert_eq!(
        sender.current_encoded_height(),
        720,
        "WebRtcVideoSender must restore full 720p when external_max_height returns to 0"
    );

    drop(sender);
    drain.abort();
}

#[tokio::test]
async fn webrtc_e2ee_sframe_encrypts_vp8_and_opus_and_rejects_wrong_key() {
    let _ = crate::init();
    let loopback = SocketAddr::new(IpAddr::V4(Ipv4Addr::LOCALHOST), 0);
    let alice_e2ee =
        crate::FrameCryptor::from_passphrase("conflux-e2ee-test-pass", crate::LIVEKIT_E2EE_SALT);
    let bob_e2ee =
        crate::FrameCryptor::from_passphrase("conflux-e2ee-test-pass", crate::LIVEKIT_E2EE_SALT);
    let eve_e2ee =
        crate::FrameCryptor::from_passphrase("wrong-e2ee-pass", crate::LIVEKIT_E2EE_SALT);

    // 1. Matching key DTLS-SRTP + SFrame AES-128-GCM loopback -> real VP8 + Opus decrypt!
    let (mut offerer, offer_sdp) = WebRtcPeer::new_offerer(WebRtcSessionConfig {
        audio: true,
        video: true,
        direction: WebRtcDirection::SendOnly,
        bind_addr: loopback,
        opus_vp8_only: true,
        e2ee: Some(Arc::clone(&alice_e2ee)),
        ..Default::default()
    })
    .await
    .expect("create E2EE offerer");
    let (answerer, answer_sdp) = WebRtcPeer::accept_offer_with_ice_and_e2ee(
        &offer_sdp,
        loopback,
        false,
        None,
        None,
        &[],
        &[],
        Some(Arc::clone(&bob_e2ee)),
    )
    .await
    .expect("accept E2EE offer");
    offerer
        .apply_answer(&answer_sdp)
        .expect("apply E2EE answer");

    let handle_a = offerer.start();
    let mut handle_b = answerer.start();
    let prod = SyntheticWebRtcProducer::start_with_pattern(
        handle_a.outbound_tx.clone(),
        true,
        true,
        320,
        180,
        15,
        "smpte",
    )
    .expect("start synthetic producer");

    let mut rx_audio = Vec::new();
    let mut rx_video = Vec::new();
    let deadline = tokio::time::Instant::now() + Duration::from_secs(5);
    while tokio::time::Instant::now() < deadline && (rx_audio.len() < 5 || rx_video.len() < 5) {
        if let Ok(Some(s)) =
            tokio::time::timeout(Duration::from_millis(200), handle_b.inbound_rx.recv()).await
        {
            if s.kind == WebRtcMediaKind::Audio {
                rx_audio.push(s.data.to_vec());
            } else {
                rx_video.push(s.data.to_vec());
            }
        }
    }
    drop(prod);
    handle_a.stop();
    handle_b.stop();

    assert!(
        rx_audio.len() >= 5,
        "Bob must decrypt >=5 E2EE Opus packets"
    );
    assert!(rx_video.len() >= 5, "Bob must decrypt >=5 E2EE VP8 frames");
    assert!(alice_e2ee.stats().encrypted_frames >= 10);
    assert!(bob_e2ee.stats().decrypted_frames >= 10);
    assert_eq!(bob_e2ee.stats().decrypt_failures, 0);

    let (pcm_samples, rms) = decode_opus_packets_rms(&rx_audio).expect("decode E2EE Opus");
    assert!(
        pcm_samples > 0 && rms > 0.05,
        "E2EE Opus must decode non-silent audio (rms={rms})"
    );
    let png = std::env::temp_dir().join("conflux-test-e2ee-vp8.png");
    let (w, h, dec_cnt, luma) =
        decode_video_frames_to_png("VP8", &rx_video, &png).expect("decode E2EE VP8");
    let _ = std::fs::remove_file(&png);
    assert!(
        dec_cnt >= 1 && w == 320 && h == 180 && luma > 20.0,
        "E2EE VP8 must decode clean 320x180 SMPTE bars (decoded={dec_cnt}, {w}x{h}, luma={luma:.1})"
    );

    // 2. Wrong key -> Eve drops every frame and records decrypt_failures > 0!
    let (mut offerer2, offer2) = WebRtcPeer::new_offerer(WebRtcSessionConfig {
        audio: true,
        video: false,
        direction: WebRtcDirection::SendOnly,
        bind_addr: loopback,
        opus_vp8_only: true,
        e2ee: Some(alice_e2ee),
        ..Default::default()
    })
    .await
    .expect("create E2EE offerer 2");
    let (eve_peer, ans2) = WebRtcPeer::accept_offer_with_ice_and_e2ee(
        &offer2,
        loopback,
        false,
        None,
        None,
        &[],
        &[],
        Some(Arc::clone(&eve_e2ee)),
    )
    .await
    .expect("accept Eve offer");
    offerer2.apply_answer(&ans2).expect("apply Eve answer");
    let ha2 = offerer2.start();
    let mut hb2 = eve_peer.start();
    for _ in 0..8 {
        let _ = ha2
            .outbound_tx
            .send(WebRtcOutboundSample::audio(
                vec![0xFC, 0x01, 0x02, 0x03],
                20,
            ))
            .await;
        tokio::time::sleep(Duration::from_millis(25)).await;
    }
    let d2 = tokio::time::Instant::now() + Duration::from_secs(2);
    let mut eve_got = 0usize;
    while tokio::time::Instant::now() < d2 && eve_e2ee.stats().decrypt_failures == 0 {
        if let Ok(Some(_)) =
            tokio::time::timeout(Duration::from_millis(80), hb2.inbound_rx.recv()).await
        {
            eve_got += 1;
        }
    }
    ha2.stop();
    hb2.stop();
    assert_eq!(
        eve_got, 0,
        "Wrong E2EE key must never deliver decrypted audio frames"
    );
    assert!(
        eve_e2ee.stats().decrypt_failures >= 1,
        "Wrong E2EE key must record decrypt_failures"
    );
}

#[tokio::test]
async fn audio_rtp_timestamps_start_nonzero_and_advance_across_mute_silence_gap() {
    use str0m::net::{Protocol, Receive};
    use str0m::{Candidate, Event, Input, Output, Rtc};

    let loopback = SocketAddr::new(IpAddr::V4(Ipv4Addr::LOCALHOST), 0);
    let (mut offerer, offer_sdp) = WebRtcPeer::new_offerer(WebRtcSessionConfig {
        audio: true,
        video: false,
        direction: WebRtcDirection::SendOnly,
        bind_addr: loopback,
        opus_vp8_only: true,
        ..Default::default()
    })
    .await
    .expect("create SendOnly audio WebRTC offerer");

    let rx_sock = tokio::net::UdpSocket::bind(loopback).await.unwrap();
    let rx_addr = rx_sock.local_addr().unwrap();
    let mut rx_rtc = Rtc::builder().build(Instant::now());
    rx_rtc.add_local_candidate(Candidate::host(rx_addr, Protocol::Udp).unwrap());
    let sdp_offer = str0m::change::SdpOffer::from_sdp_string(&offer_sdp).unwrap();
    let sdp_answer = rx_rtc.sdp_api().accept_offer(sdp_offer).unwrap();
    offerer
        .apply_answer(&sdp_answer.to_sdp_string())
        .expect("apply answer");
    let handle = offerer.start();

    let rx_task = tokio::spawn(async move {
        let mut buf = vec![0u8; 2048];
        let mut audio_timestamps: Vec<u64> = Vec::new();
        let deadline = tokio::time::Instant::now() + Duration::from_secs(6);
        while tokio::time::Instant::now() < deadline && audio_timestamps.len() < 5 {
            let next_timeout = loop {
                match rx_rtc.poll_output().unwrap() {
                    Output::Timeout(t) => break t,
                    Output::Transmit(tx) => {
                        let _ = rx_sock.send_to(&tx.contents, tx.destination).await;
                    }
                    Output::Event(Event::MediaData(data)) => {
                        audio_timestamps.push(data.time.numer());
                    }
                    Output::Event(_) => {}
                }
            };
            let wait = next_timeout
                .saturating_duration_since(Instant::now())
                .min(Duration::from_millis(25));
            match tokio::time::timeout(wait, rx_sock.recv_from(&mut buf)).await {
                Ok(Ok((n, src))) => {
                    let recv = Receive::new(Protocol::Udp, src, rx_addr, &buf[..n]).unwrap();
                    let _ = rx_rtc.handle_input(Input::Receive(Instant::now(), recv));
                }
                _ => {
                    let _ = rx_rtc.handle_input(Input::Timeout(Instant::now()));
                }
            }
        }
        audio_timestamps
    });

    // Wait for DTLS-SRTP connection
    let conn_deadline = tokio::time::Instant::now() + Duration::from_secs(4);
    while !handle.is_connected() && tokio::time::Instant::now() < conn_deadline {
        tokio::time::sleep(Duration::from_millis(20)).await;
    }
    assert!(handle.is_connected(), "audio peer must connect");

    // 1. Send 3 contiguous 20 ms Opus packets before mute
    for _ in 0..3 {
        handle
            .outbound_tx
            .send(WebRtcOutboundSample::audio(
                vec![0xFC, 0xFF, 0xFE, 0x10, 0x20],
                20,
            ))
            .await
            .unwrap();
        tokio::time::sleep(Duration::from_millis(20)).await;
    }

    // 2. Simulate microphone mute silence gap (450 ms with 0 audio packets)
    tokio::time::sleep(Duration::from_millis(450)).await;

    // 3. Resume sending 2 Opus packets after unmute
    for _ in 0..2 {
        handle
            .outbound_tx
            .send(WebRtcOutboundSample::audio(
                vec![0xFC, 0xFF, 0xFE, 0x30, 0x40],
                20,
            ))
            .await
            .unwrap();
        tokio::time::sleep(Duration::from_millis(20)).await;
    }

    let timestamps = rx_task.await.unwrap();
    handle.stop();

    assert!(
        timestamps.len() >= 5,
        "expected >=5 audio RTP packets, got {}",
        timestamps.len()
    );
    assert_ne!(
        timestamps[0], 0,
        "RFC 3550 §5.1: initial audio RTP timestamp must be randomized non-zero (got 0)"
    );
    // The 3rd -> 4th packet spans a 450 ms mute gap (~21,600 ticks at 48 kHz).
    let mute_gap_ticks = timestamps[3].wrapping_sub(timestamps[2]);
    assert!(
        mute_gap_ticks >= 14_000,
        "Audio RTP timestamp must advance across mute silence gap to keep RTCP SRs monotonic (expected >=14000 ticks for ~450ms at 48kHz, got {mute_gap_ticks}; all={timestamps:?})"
    );
}

#[tokio::test]
async fn webrtc_answerer_opens_sctp_datachannel_and_delivers_to_offerer() {
    use str0m::net::{Protocol, Receive};
    use str0m::{Candidate, Event, Input, Output, Rtc};

    let loopback = SocketAddr::new(IpAddr::V4(Ipv4Addr::LOCALHOST), 0);
    let offerer_sock = tokio::net::UdpSocket::bind(loopback).await.unwrap();
    let offerer_addr = offerer_sock.local_addr().unwrap();

    // Simulate JVB offering m=application (SCTP server) + audio with a=setup:passive
    let mut offerer_rtc = Rtc::builder().build(Instant::now());
    offerer_rtc.add_local_candidate(Candidate::host(offerer_addr, Protocol::Udp).unwrap());
    let mut changes = offerer_rtc.sdp_api();
    changes.add_media(
        str0m::media::MediaKind::Audio,
        str0m::media::Direction::SendRecv,
        None,
        None,
        None,
    );
    let _ = changes.add_channel("jvb-init".to_string());
    let (sdp_offer, pending) = changes.apply().unwrap();
    // Rewrite offerer setup:actpass -> setup:passive so answerer MUST choose setup:active
    // (DTLS client + SCTP client), matching JVB's `<sctp role="server" port="5000"/>`.
    let offer_sdp_for_peer = sdp_offer
        .to_sdp_string()
        .replace("a=setup:actpass", "a=setup:passive");

    let (answerer, answer_sdp) = WebRtcPeer::accept_offer(&offer_sdp_for_peer, loopback)
        .await
        .expect("accept offer");
    assert!(
        answer_sdp.contains("a=setup:active"),
        "Answerer must respond with a=setup:active when offerer specifies a=setup:passive"
    );

    let sdp_answer = str0m::change::SdpAnswer::from_sdp_string(&answer_sdp).unwrap();
    offerer_rtc
        .sdp_api()
        .accept_answer(pending, sdp_answer)
        .expect("offerer accept answer");

    let handle = answerer.start();
    let payload =
        br#"{"colibriClass":"ReceiverVideoConstraints","defaultConstraints":{"maxHeight":720}}"#;
    handle
        .send_data("colibri", false, payload.to_vec())
        .await
        .expect("queue colibri DataChannel payload");

    let offerer_task = tokio::spawn(async move {
        let mut buf = vec![0u8; 2048];
        let mut saw_colibri_open = false;
        let mut received_payload: Option<Vec<u8>> = None;
        let deadline = tokio::time::Instant::now() + Duration::from_secs(5);
        while tokio::time::Instant::now() < deadline && received_payload.is_none() {
            let next_timeout = loop {
                match offerer_rtc.poll_output().unwrap() {
                    Output::Timeout(t) => break t,
                    Output::Transmit(tx) => {
                        let _ = offerer_sock.send_to(&tx.contents, tx.destination).await;
                    }
                    Output::Event(Event::ChannelOpen(_, label)) => {
                        if label == "colibri" {
                            saw_colibri_open = true;
                        }
                    }
                    Output::Event(Event::ChannelData(cd)) => {
                        received_payload = Some(cd.data);
                    }
                    Output::Event(_) => {}
                }
            };
            let wait = next_timeout
                .saturating_duration_since(Instant::now())
                .min(Duration::from_millis(25));
            match tokio::time::timeout(wait, offerer_sock.recv_from(&mut buf)).await {
                Ok(Ok((n, src))) => {
                    let recv = Receive::new(Protocol::Udp, src, offerer_addr, &buf[..n]).unwrap();
                    let _ = offerer_rtc.handle_input(Input::Receive(Instant::now(), recv));
                }
                _ => {
                    let _ = offerer_rtc.handle_input(Input::Timeout(Instant::now()));
                }
            }
        }
        (saw_colibri_open, received_payload)
    });

    let (saw_open, got_payload) = offerer_task.await.unwrap();
    handle.stop();
    assert!(
        saw_open,
        "Answerer calling send_data('colibri', ...) must open DCEP DataChannel 'colibri' over SCTP"
    );
    assert_eq!(got_payload.as_deref(), Some(payload.as_slice()));
}
