use super::*;
use std::time::Duration;

#[test]
fn srtp_video_sender_dynamically_scales_resolution_and_bitrate_on_ms_rtp_vsr() {
    let _ = conflux_media::init();
    // Force software x264enc for the in-place resolution step-down/restore assertion so
    // this test deterministically exercises live 720p -> 240p -> 720p caps renegotiation
    // even on hosts with VA-API GPUs, then restore the global hw-accel setting on drop.
    struct RestoreHw(bool);
    impl Drop for RestoreHw {
        fn drop(&mut self) {
            conflux_media::hwaccel::set_hw_accel_enabled(self.0);
        }
    }
    let _restore = RestoreHw(conflux_media::hwaccel::is_hw_accel_enabled());
    conflux_media::hwaccel::set_hw_accel_enabled(false);

    let udp = std::net::UdpSocket::bind("127.0.0.1:0").expect("bind dummy udp sink");
    let port = udp.local_addr().unwrap().port();
    let cfg = SrtpEndpointConfig {
        local_bind_port: 0,
        remote_host: "127.0.0.1".to_string(),
        remote_port: port,
        local_key: [0x11u8; 30],
        remote_key: [0x22u8; 30],
    };
    let src = gst::ElementFactory::make("videotestsrc")
        .property("is-live", true)
        .build()
        .expect("videotestsrc");
    let sender = SrtpVideoSender::new_inner(
        src,
        &cfg,
        122,
        false,
        false,
        None,
        Some(1005),
        1280,
        720,
        15,
        1_200_000,
    )
    .expect("create SrtpVideoSender");
    let quality = Arc::new(AdaptiveVideoQuality::new(
        AdaptiveBitrateConfig::sfb_camera(),
    ));
    sender.set_quality_controller(Arc::clone(&quality));
    sender.start().expect("start SrtpVideoSender");
    assert_eq!(sender.current_encoded_height(), 720);

    // Simulate inbound [MS-RTP] VSR demanding max 424x240 @ 240 kbps
    quality.on_rtcp_feedback(conflux_rtc::RtcpVideoFeedback::MsRtpVsr {
        max_bitrate_bps: 240_000,
        max_width: 424,
        max_height: 240,
    });
    let deadline = std::time::Instant::now() + Duration::from_secs(4);
    while std::time::Instant::now() < deadline
        && (sender.current_encoded_height() != 240 || sender.current_bitrate_bps() > 260_000)
    {
        std::thread::sleep(Duration::from_millis(50));
    }
    assert_eq!(
        sender.current_encoded_height(),
        240,
        "SrtpVideoSender must dynamically step down resolution to 240p on [MS-RTP] VSR"
    );
    assert!(
        sender.current_bitrate_bps() <= 260_000,
        "SrtpVideoSender must dynamically cap bitrate to VSR ceiling, got {} bps",
        sender.current_bitrate_bps()
    );

    // Lift VSR height cap -> restore full 720p cleanly without restarting pipeline
    quality.set_external_max_height(0);
    let restore_deadline = std::time::Instant::now() + Duration::from_secs(4);
    while std::time::Instant::now() < restore_deadline && sender.current_encoded_height() != 720 {
        std::thread::sleep(Duration::from_millis(50));
    }
    assert_eq!(
        sender.current_encoded_height(),
        720,
        "SrtpVideoSender must restore 720p when [MS-RTP] VSR height cap is lifted"
    );

    sender.stop();
    drop(udp);
}

#[test]
fn srtp_loopback_udpsrc_binds_127_0_0_1_without_wildcard_port_collision() {
    let _ = conflux_media::init();
    // Reserve an ephemeral port on a distinct non-127.0.0.1 IP (127.0.0.2 on Linux loopback),
    // mirroring libnice holding an interface-specific IP on the same UDP port number.
    // A wildcard 0.0.0.0 bind on that port MUST fail with EADDRINUSE, whereas our loopback-pinned
    // `udpsrc` (`address="127.0.0.1"`) MUST bind and start cleanly.
    let other_ip_sock = std::net::UdpSocket::bind("127.0.0.2:0").expect("bind 127.0.0.2:0");
    let shared_port = other_ip_sock.local_addr().unwrap().port();
    assert!(
        std::net::UdpSocket::bind(("0.0.0.0", shared_port)).is_err(),
        "expected wildcard 0.0.0.0:{shared_port} bind to collide with 127.0.0.2:{shared_port}"
    );

    let dummy_sink = std::net::UdpSocket::bind("127.0.0.1:0").expect("bind dummy sink");
    let cfg = SrtpEndpointConfig {
        local_bind_port: shared_port,
        remote_host: "127.0.0.1".to_string(),
        remote_port: dummy_sink.local_addr().unwrap().port(),
        local_key: [0x33u8; 30],
        remote_key: [0x44u8; 30],
    };
    let audio = SrtpAudioTransport::new(&cfg, true).expect("create SrtpAudioTransport");
    audio
        .start()
        .expect("SrtpAudioTransport udpsrc must bind 127.0.0.1 without colliding on 0.0.0.0");
    audio.stop();
    drop(other_ip_sock);
}
