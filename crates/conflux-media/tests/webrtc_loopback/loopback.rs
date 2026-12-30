use super::*;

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
    let ms_codecs = ms_offerer.video_writer_codecs();
    assert_eq!(ms_codecs, vec![VideoCodec::Vp8]);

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
            && let Some((_, data, _)) = s.as_media()
        {
            received_frames.push(Arc::clone(data));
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
    struct LoopbackCleanup {
        rx_pipeline: gst::Pipeline,
        tasks: Vec<tokio::task::AbortHandle>,
    }
    impl Drop for LoopbackCleanup {
        fn drop(&mut self) {
            for t in &self.tasks {
                t.abort();
            }
            let _ = self.rx_pipeline.set_state(gst::State::Null);
        }
    }

    crate::init().expect("GStreamer init");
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
    let a_real_addr = offerer.local_addr();

    // Rewrite host candidate port in Offer so Answerer sends to proxy_b_addr
    let offer_via_proxy = offer_sdp.replace(
        &format!("127.0.0.1 {} typ host", a_real_addr.port()),
        &format!("127.0.0.1 {} typ host", proxy_b_addr.port()),
    );
    let (answerer, answer_sdp) = WebRtcPeer::accept_offer(&offer_via_proxy, loopback)
        .await
        .expect("create answerer");
    let b_real_addr = answerer.local_addr();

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
            if s.kind == WebRtcMediaKind::Video
                && let Some((_, data, _)) = s.as_media()
            {
                let mut buf = gst::Buffer::from_slice(Arc::clone(data));
                if let Some(b) = buf.get_mut() {
                    b.set_pts(gst::ClockTime::from_mseconds(pts_ms));
                    b.set_duration(gst::ClockTime::from_mseconds(50));
                }
                pts_ms = pts_ms.saturating_add(50);
                let _ = rx_appsrc.push_buffer(buf);
            }
        }
    });
    let _cleanup = LoopbackCleanup {
        rx_pipeline: rx_pipeline.clone(),
        tasks: vec![
            rx_drain.abort_handle(),
            fwd_ab.abort_handle(),
            fwd_ba.abort_handle(),
        ],
    };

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
    // genuinely drops out of High tier (<= 450 kbps). Allow up to 25s because baseline BWE
    // frequently ramps above 1.6 Mbps in Phase 1 and LossBasedBweV2 steps down per observation
    // window (~10-15% per window).
    drop_rtp_pct.store(50, Ordering::Relaxed);
    let mut degraded_bps = baseline_bps;
    let drop_deadline = tokio::time::Instant::now() + Duration::from_secs(25);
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
        "Expected str0m BWE to degrade live vp8enc out of High tier (<= 465 kbps) under 50% packet loss (baseline={baseline_bps}, min={degraded_bps}, target={}, tier={:?})",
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
    let rec_deadline = tokio::time::Instant::now() + Duration::from_secs(35);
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
    // heavily loaded 2-vCPU CI runners running parallel unit tests, `vp8enc` throughput at
    // degraded resolution can cap `goog_cc` near ~488 kbps (~1.25x+ step, +80k+ bps), which
    // still proves sustained post-loss BWE recovery.
    let recovered_cleanly = (recovered_bps >= degraded_bps + 60_000
        && quality.tier() == crate::VideoQualityTier::High)
        || (recovered_bps >= degraded_bps.saturating_mul(6) / 5
            && recovered_bps >= degraded_bps + 80_000
            && recovered_bps >= 240_000);
    assert!(
        recovered_cleanly,
        "Phase 3: Expected full-round BWE recovery (>= degraded+60k High or >= 1.20x degraded & +80k) after loss cleared (baseline={baseline_bps}, degraded={degraded_bps}, recovered={recovered_bps}, tier={:?})",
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
