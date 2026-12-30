use super::*;

struct PipelineNullGuard(gst::Pipeline);

impl Drop for PipelineNullGuard {
    fn drop(&mut self) {
        let _ = self.0.set_state(gst::State::Null);
    }
}

#[tokio::test]
async fn webrtc_h264_hw_or_sw_loopback_decodes_non_black_frames() {
    crate::init().expect("GStreamer init");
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
    crate::pipeline::configure_live_appsrc(&appsrc, 16, 4 * 1024 * 1024);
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
    let _rx_guard = PipelineNullGuard(rx_pipe.clone());

    let rx_deadline = tokio::time::Instant::now() + Duration::from_secs(6);
    let mut h264_samples = 0u32;
    let mut pts = 0u64;
    while tokio::time::Instant::now() < rx_deadline && non_black.load(Ordering::Relaxed) < 5 {
        if let Ok(Some(sample)) =
            tokio::time::timeout(Duration::from_millis(150), handle_b.inbound_rx.recv()).await
            && sample.kind == WebRtcMediaKind::Video
            && let Some((codec, data, _)) = sample.as_media()
        {
            assert_eq!(codec, "H264");
            h264_samples += 1;
            let mut buf = gst::Buffer::from_slice(Arc::clone(data));
            if let Some(b) = buf.get_mut() {
                b.set_pts(gst::ClockTime::from_mseconds(pts));
                pts += 66;
            }
            let _ = appsrc.push_buffer(buf);
        }
    }
    let sender_enc_label = sender.encoder_label().to_string();
    let built_dec_label = built_dec.display_label();
    let _ = appsrc.end_of_stream();
    drop(sender);
    handle_a.stop();
    handle_b.stop();
    drop(_rx_guard);

    assert!(
        h264_samples >= 3,
        "Expected >=3 H.264 samples over DTLS-SRTP"
    );
    assert!(
        non_black.load(Ordering::Relaxed) >= 5,
        "Expected >=5 non-black decoded H.264 RGBA frames (enc={}, dec={})",
        sender_enc_label,
        built_dec_label
    );
}

#[tokio::test]
async fn webrtc_h264_offer_falls_back_to_vp8_when_remote_only_supports_vp8() {
    crate::init().expect("GStreamer init");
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
    crate::init().expect("GStreamer init");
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
            && let Some((codec, data, _)) = sample.as_media()
        {
            assert_eq!(codec, "Opus");
            assert!(!data.is_empty());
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
