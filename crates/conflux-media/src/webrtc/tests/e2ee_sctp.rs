use super::*;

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
            && let Some((_, data, _)) = s.as_media()
        {
            if s.kind == WebRtcMediaKind::Audio {
                rx_audio.push(data.to_vec());
            } else {
                rx_video.push(data.to_vec());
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
