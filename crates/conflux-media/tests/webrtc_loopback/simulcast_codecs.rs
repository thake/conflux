use super::*;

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
            && let Some((_, data, Some(rid))) = sample.as_media()
        {
            assert!(!data.is_empty());
            *rx_by_rid.entry(rid.to_string()).or_insert(0) += 1;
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
            && let Some((_, data, _)) = s.as_media()
        {
            rx_frames.push(data.to_vec());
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
async fn webrtc_vp9_three_layer_simulcast_with_l1t3_temporal_svc_encodes_all_spatial_layers() {
    let _ = crate::init();
    let (tx, mut rx) = mpsc::channel(128);
    let specs = crate::SimulcastLayerSpec::default_webcam_layers(1280, 720, 15);
    assert_eq!(
        specs.len(),
        3,
        "720p ladder must have 3 spatial layers (q/h/f)"
    );

    let sender = crate::WebRtcVideoSender::start_with_simulcast(
        crate::VideoSource::TestPattern,
        tx,
        WebRtcMediaKind::Video,
        VideoCodec::Vp9,
        &specs,
        None,
        None,
        1280,
        720,
        15,
    )
    .expect("start 3-layer VP9 simulcast + L1T3 sender");
    assert_eq!(sender.codec(), VideoCodec::Vp9);
    assert_eq!(sender.simulcast_layer_specs().len(), 3);

    let mut seen_rids = std::collections::HashSet::new();
    let deadline = tokio::time::Instant::now() + Duration::from_secs(6);
    while tokio::time::Instant::now() < deadline && seen_rids.len() < 3 {
        if let Ok(Some(sample)) = tokio::time::timeout(Duration::from_millis(250), rx.recv()).await
            && sample.codec == Some(VideoCodec::Vp9)
            && !sample.data.is_empty()
            && let Some(rid) = sample.rid
        {
            seen_rids.insert(rid);
        }
    }
    assert!(
        seen_rids.contains("q") && seen_rids.contains("h") && seen_rids.contains("f"),
        "VP9 3-layer simulcast + L1T3 must emit frames for all 3 spatial RIDs (q/h/f), saw {seen_rids:?}"
    );
    drop(sender);
}

#[tokio::test]
async fn webrtc_answerer_prefers_hw_codec_on_sendrecv_and_falls_back_cleanly() {
    crate::init().expect("GStreamer init");
    let loopback = SocketAddr::new(IpAddr::V4(Ipv4Addr::LOCALHOST), 0);

    // 1. Remote offerer (like Jitsi Jicofo) offers VP8 first, then H.264 + VP9 on `sendrecv`.
    let (_offerer_vp8_first, offer_sdp) = WebRtcPeer::new_offerer(WebRtcSessionConfig {
        audio: true,
        video: true,
        direction: WebRtcDirection::SendRecv,
        bind_addr: loopback,
        video_codec_policy: WebRtcVideoCodecPolicy::PreferVp8,
        ..Default::default()
    })
    .await
    .expect("create VP8-first sendrecv offerer");

    // Answerer preferring H.264 must negotiate H.264 first while keeping VP8/VP9 fallbacks.
    let (ans_h264, answer_h264_sdp) = WebRtcPeer::accept_offer_with_policy_inner(
        &offer_sdp,
        loopback,
        false,
        None,
        None,
        &[],
        &[],
        None,
        false,
        WebRtcVideoCodecPolicy::PreferH264,
    )
    .await
    .expect("accept sendrecv offer with PreferH264");
    assert_eq!(ans_h264.negotiated_video_codec(), VideoCodec::H264);
    assert!(
        answer_h264_sdp.contains("H264/90000") && answer_h264_sdp.contains("VP8/90000"),
        "H.264-preferred answer must retain VP8 fallback in SDP"
    );

    // Same VP8-first offer answered with PreferVp9 must negotiate VP9.
    let (ans_vp9, _) = WebRtcPeer::accept_offer_with_policy_inner(
        &offer_sdp,
        loopback,
        false,
        None,
        None,
        &[],
        &[],
        None,
        false,
        WebRtcVideoCodecPolicy::PreferVp9,
    )
    .await
    .expect("accept sendrecv offer with PreferVp9");
    assert_eq!(ans_vp9.negotiated_video_codec(), VideoCodec::Vp9);

    // 2. Remote VP8-only offer answered with PreferH264 must fall back seamlessly to VP8.
    let (_offerer_vp8_only, vp8_only_sdp) = WebRtcPeer::new_offerer(WebRtcSessionConfig {
        audio: true,
        video: true,
        direction: WebRtcDirection::SendRecv,
        bind_addr: loopback,
        video_codec_policy: WebRtcVideoCodecPolicy::Vp8Only,
        ..Default::default()
    })
    .await
    .expect("create Vp8Only sendrecv offerer");
    let (ans_fallback, _) = WebRtcPeer::accept_offer_with_policy_inner(
        &vp8_only_sdp,
        loopback,
        false,
        None,
        None,
        &[],
        &[],
        None,
        false,
        WebRtcVideoCodecPolicy::PreferH264,
    )
    .await
    .expect("accept Vp8Only offer with PreferH264 fallback");
    assert_eq!(ans_fallback.negotiated_video_codec(), VideoCodec::Vp8);

    // 3. Remote SendOnly offer (e.g. LiveKit subscriber / BBB3 viewer) must NOT override remote
    // sender codec priority when local peer is receive-only.
    let (mut offerer_vp9_sendonly, vp9_sendonly_sdp) =
        WebRtcPeer::new_offerer(WebRtcSessionConfig {
            audio: false,
            video: true,
            direction: WebRtcDirection::SendOnly,
            bind_addr: loopback,
            video_codec_policy: WebRtcVideoCodecPolicy::PreferVp9,
            ..Default::default()
        })
        .await
        .expect("create VP9 SendOnly offerer");
    let (_ans_recvonly, recvonly_ans_sdp) = WebRtcPeer::accept_offer_with_policy_inner(
        &vp9_sendonly_sdp,
        loopback,
        false,
        None,
        None,
        &[],
        &[],
        None,
        false,
        WebRtcVideoCodecPolicy::PreferH264,
    )
    .await
    .expect("accept SendOnly offer");
    offerer_vp9_sendonly
        .apply_answer(&recvonly_ans_sdp)
        .expect("apply recvonly answer");
    assert_eq!(
        offerer_vp9_sendonly.negotiated_video_codec(),
        VideoCodec::Vp9
    );
}
