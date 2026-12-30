//! Skype for Business Server 2019/SE media pipelines:
//! - SDES-SRTP (`AES_CM_128_HMAC_SHA1_80`) G.722 audio & `[MS-H264PF]` H.264-UC video / VbSS
//! - Multi-SSRC gallery demuxer & `[MS-RTP]` VSR encrypted RTCP bridge
//! - `[MS-RDPBCGR]` application/screen sharing viewer & server (`ironrdp` / `ironrdp-server`)
//!
//! Isolated in its own crate so pure WebRTC protocols (`conflux-{bbb,livekit,cms,jitsi,matrix}`)
//! and core `conflux-media` carry **zero** `ironrdp` or GStreamer `srtp*` dependencies.

pub mod rdp_sharer;
pub mod rdp_viewer;
pub mod srtp_transport;

pub use rdp_sharer::{ScreenCaptureSource, spawn_rdp_sharer};
pub use rdp_viewer::{RdpFrame, build_sfb_rdp_config, spawn_rdp_viewer};
pub use srtp_transport::{
    MS_RTP_VSR_SOURCE_ANY, MultiStreamVideoReceiver, RemoteVideoStream, SrtpAudioTransport,
    SrtpEndpointConfig, SrtpRtcpBridge, SrtpVideoReceiver, SrtpVideoSender, build_ms_rtp_vsr_rtcp,
    build_ms_rtp_vsr_rtcp_with_mode,
};

#[cfg(test)]
mod tests {
    use super::*;
    use conflux_media::hwaccel::{VideoCodec, build_video_encoder};
    use conflux_media::init;
    use conflux_rtc::{
        CameraResolutionPreset, RtcpVideoFeedback, VideoQualityTier, build_rtcp_receiver_report,
        build_rtcp_remb, camera_resolution_preset, parse_rtcp_video_feedback,
        set_camera_resolution_preset,
    };
    use gstreamer as gst;
    use gstreamer::prelude::*;
    use std::net::{IpAddr, Ipv4Addr, SocketAddr};
    use std::time::Duration;
    use tokio::sync::mpsc;

    fn pick_ephemeral_udp_port() -> u16 {
        std::net::UdpSocket::bind("127.0.0.1:0")
            .expect("bind ephemeral test UDP port")
            .local_addr()
            .unwrap()
            .port()
    }

    #[test]
    fn srtp_g722_audio_loopback_encrypts_and_decrypts() {
        init().expect("GStreamer init");
        let key = [0x42u8; 30];
        let port = pick_ephemeral_udp_port();
        let cfg = SrtpEndpointConfig {
            local_bind_port: port,
            remote_host: "127.0.0.1".into(),
            remote_port: port,
            local_key: key,
            remote_key: key,
        };
        let mut transport =
            SrtpAudioTransport::new(&cfg, true).expect("SRTP G.722 audio transport");
        transport.start().expect("SRTP audio starts");
        std::thread::sleep(Duration::from_millis(300));
        assert!(
            transport.rx_decoded_frames() > 0,
            "expected decrypted G.722 audio frames in loopback"
        );
        assert!(
            transport.is_local_speaking(),
            "audiotestsrc sine wave should trigger local VAD speaking indicator"
        );
        assert!(transport.local_mic_level() > 0.05);

        transport.set_muted(true);
        assert!(transport.is_muted());
        assert!(!transport.is_local_speaking());
        assert_eq!(transport.local_mic_level(), 0.0);

        transport.set_speaker_muted(true);
        assert!(transport.is_speaker_muted());
        transport.set_speaker_muted(false);
        assert!(!transport.is_speaker_muted());

        transport.stop();
    }

    #[test]
    fn srtp_h264_vbss_video_loopback_encrypts_and_decrypts() {
        init().expect("GStreamer init");
        let key = [0x24u8; 30];
        let port = pick_ephemeral_udp_port();
        let cfg = SrtpEndpointConfig {
            local_bind_port: port,
            remote_host: "127.0.0.1".into(),
            remote_port: port,
            local_key: key,
            remote_key: key,
        };
        let rx = SrtpVideoReceiver::new(&cfg, 122, true).expect("SRTP H.264 receiver");
        let src = gst::ElementFactory::make("videotestsrc")
            .property("is-live", true)
            .build()
            .unwrap();
        let tx = SrtpVideoSender::new(src, &cfg, 122).expect("SRTP H.264 sender");
        rx.start().expect("SRTP video rx starts");
        tx.start().expect("SRTP video tx starts");
        std::thread::sleep(Duration::from_millis(500));
        assert!(
            rx.rx_decoded_frames() >= 1,
            "expected at least 1 decoded H.264 frame through MS-H264PF PACSI loopback"
        );
        tx.stop();
        rx.stop();
    }

    #[test]
    fn srtcp_vsr_loopback_encrypts_and_decrypts() {
        init().expect("GStreamer init");
        let key = [0x33u8; 30];
        let port = pick_ephemeral_udp_port();
        let cfg = SrtpEndpointConfig {
            local_bind_port: port,
            remote_host: "127.0.0.1".into(),
            remote_port: port,
            local_key: key,
            remote_key: key,
        };
        let bridge = SrtpRtcpBridge::new(&cfg).expect("SRTCP VSR bridge");
        bridge.start().expect("SRTCP bridge starts");
        std::thread::sleep(Duration::from_millis(100));
        let vsr = build_ms_rtp_vsr_rtcp(1001, 1029, MS_RTP_VSR_SOURCE_ANY, 1, 122);
        assert_eq!(vsr.len(), 124);
        assert_eq!(vsr[0], 0x80);
        assert_eq!(vsr[1], 201);
        assert_eq!(u32::from_be_bytes([vsr[4], vsr[5], vsr[6], vsr[7]]), 1001);
        assert_eq!(vsr[8], 0x81);
        assert_eq!(vsr[9], 202);
        assert_eq!(vsr[24], 0x8F);
        assert_eq!(vsr[25], 206);
        assert_eq!(
            u32::from_be_bytes([vsr[28], vsr[29], vsr[30], vsr[31]]),
            1001
        );
        assert_eq!(
            u32::from_be_bytes([vsr[32], vsr[33], vsr[34], vsr[35]]),
            1029
        );
        assert_eq!(
            u32::from_be_bytes([vsr[40], vsr[41], vsr[42], vsr[43]]),
            MS_RTP_VSR_SOURCE_ANY
        );
        assert_eq!(u16::from_be_bytes([vsr[44], vsr[45]]), 1);
        assert_eq!(vsr[56], 122);

        // Verify parser roundtrip against `conflux-rtc::parse_rtcp_video_feedback`
        let parsed_vsr = parse_rtcp_video_feedback(&vsr);
        assert!(parsed_vsr.iter().any(|fb| matches!(
            fb,
            RtcpVideoFeedback::MsRtpVsr {
                max_bitrate_bps: 2_050_000,
                max_width: 1920,
                max_height: 1080,
            }
        )));
        assert!(parsed_vsr.contains(&RtcpVideoFeedback::KeyframeRequest));

        let vsr_slot2 = build_ms_rtp_vsr_rtcp(1101, 4928, 88123, 7, 122);
        assert_eq!(
            u32::from_be_bytes([vsr_slot2[28], vsr_slot2[29], vsr_slot2[30], vsr_slot2[31]]),
            1101
        );
        assert_eq!(
            u32::from_be_bytes([vsr_slot2[32], vsr_slot2[33], vsr_slot2[34], vsr_slot2[35]]),
            4928
        );
        assert_eq!(
            u32::from_be_bytes([vsr_slot2[40], vsr_slot2[41], vsr_slot2[42], vsr_slot2[43]]),
            88123
        );
        assert_eq!(u16::from_be_bytes([vsr_slot2[44], vsr_slot2[45]]), 7);
        for _ in 0..20 {
            bridge.send_rtcp(&vsr);
            if bridge.rx_decrypted_count() >= 1 {
                break;
            }
            std::thread::sleep(Duration::from_millis(100));
        }
        assert!(
            bridge.rx_decrypted_count() >= 1,
            "expected at least 1 decrypted SRTCP VSR packet in loopback"
        );
        bridge.stop();
    }

    #[test]
    fn srtp_multi_ssrc_gallery_receiver_demuxes_two_streams() {
        init().expect("GStreamer init");
        let key = [0x55u8; 30];
        let port = pick_ephemeral_udp_port();
        let cfg = SrtpEndpointConfig {
            local_bind_port: port,
            remote_host: "127.0.0.1".into(),
            remote_port: port,
            local_key: key,
            remote_key: key,
        };
        let (rx, mut stream_rx) =
            MultiStreamVideoReceiver::new(&cfg, 122, true).expect("MultiStreamVideoReceiver");
        rx.start().expect("gallery rx starts");

        let make_sender = |ssrc: u32| -> gst::Pipeline {
            let p = gst::Pipeline::new();
            let src = gst::ElementFactory::make("videotestsrc")
                .property("is-live", true)
                .build()
                .unwrap();
            let caps = gst::Caps::builder("video/x-raw")
                .field("width", 160i32)
                .field("height", 120i32)
                .field("framerate", gst::Fraction::new(15, 1))
                .build();
            let cf = gst::ElementFactory::make("capsfilter")
                .property("caps", &caps)
                .build()
                .unwrap();
            let enc = build_video_encoder(VideoCodec::H264, 400_000, 10, false)
                .expect("SW H.264 encoder for gallery test")
                .element;
            let pay = gst::ElementFactory::make("rtph264pay")
                .property("pt", 122u32)
                .property("ssrc", ssrc)
                .property("config-interval", 1i32)
                .build()
                .unwrap();
            let srtp = gst::ElementFactory::make("srtpenc")
                .property("key", gst::Buffer::from_slice(key))
                .property("mki", gst::Buffer::from_slice([1u8]))
                .property_from_str("rtp-cipher", "aes-128-icm")
                .property_from_str("rtp-auth", "hmac-sha1-80")
                .build()
                .unwrap();
            let sink = gst::ElementFactory::make("udpsink")
                .property("host", "127.0.0.1")
                .property("port", i32::from(port))
                .property("sync", false)
                .property("async", false)
                .build()
                .unwrap();
            p.add_many([&src, &cf, &enc, &pay, &srtp, &sink]).unwrap();
            gst::Element::link_many([&src, &cf, &enc, &pay]).unwrap();
            pay.link_pads(Some("src"), &srtp, Some("rtp_sink_0"))
                .unwrap();
            srtp.link_pads(Some("rtp_src_0"), &sink, Some("sink"))
                .unwrap();
            p.set_state(gst::State::Playing).unwrap();
            p
        };

        let s1 = make_sender(2001);
        let s2 = make_sender(2002);

        let mut seen = std::collections::HashSet::new();
        let deadline = std::time::Instant::now() + Duration::from_secs(3);
        while seen.len() < 2 && std::time::Instant::now() < deadline {
            while let Ok(st) = stream_rx.try_recv() {
                seen.insert(st.ssrc);
            }
            std::thread::sleep(Duration::from_millis(50));
        }

        let _ = s1.set_state(gst::State::Null);
        let _ = s2.set_state(gst::State::Null);
        let frames = rx.rx_decoded_frames();
        rx.stop();

        assert!(seen.contains(&2001), "missing SSRC 2001, got {seen:?}");
        assert!(seen.contains(&2002), "missing SSRC 2002, got {seen:?}");
        assert!(
            frames >= 2,
            "expected >=2 decoded gallery frames, got {frames}"
        );
    }

    #[test]
    fn sfb_srtp_video_adapts_x264_bitrate_on_encrypted_rtcp_loss_remb_and_vsr() {
        init().expect("GStreamer init");
        let video_key = [0x61u8; 30];
        let rtcp_key_a = [0x62u8; 30];
        let rtcp_key_b = [0x63u8; 30];

        let vid_rx_port = pick_ephemeral_udp_port();
        let rtcp_a_port = pick_ephemeral_udp_port();
        let rtcp_b_port = pick_ephemeral_udp_port();

        let video_cfg = SrtpEndpointConfig {
            local_bind_port: vid_rx_port,
            remote_host: "127.0.0.1".into(),
            remote_port: vid_rx_port,
            local_key: video_key,
            remote_key: video_key,
        };
        let rx = SrtpVideoReceiver::new(&video_cfg, 122, true).expect("SrtpVideoReceiver");
        let tx = SrtpVideoSender::new_test_pattern(&video_cfg, 122).expect("SrtpVideoSender");

        let rtcp_a_cfg = SrtpEndpointConfig {
            local_bind_port: rtcp_a_port,
            remote_host: "127.0.0.1".into(),
            remote_port: rtcp_b_port,
            local_key: rtcp_key_a,
            remote_key: rtcp_key_b,
        };
        let rtcp_b_cfg = SrtpEndpointConfig {
            local_bind_port: rtcp_b_port,
            remote_host: "127.0.0.1".into(),
            remote_port: rtcp_a_port,
            local_key: rtcp_key_b,
            remote_key: rtcp_key_a,
        };
        let rtcp_sender = SrtpRtcpBridge::new(&rtcp_a_cfg).expect("sender SRTCP bridge");
        let rtcp_remote = SrtpRtcpBridge::new(&rtcp_b_cfg).expect("remote SRTCP bridge");
        let quality = rtcp_sender.quality();
        tx.set_quality_controller(std::sync::Arc::clone(&quality));

        rtcp_sender.start().expect("rtcp_sender start");
        rtcp_remote.start().expect("rtcp_remote start");
        rx.start().expect("video rx start");
        tx.start().expect("video tx start");

        let p1_deadline = std::time::Instant::now() + Duration::from_secs(3);
        while std::time::Instant::now() < p1_deadline && rx.rx_decoded_frames() < 3 {
            std::thread::sleep(Duration::from_millis(50));
        }
        let baseline = tx.current_bitrate_bps();
        assert_eq!(baseline, 600_000);
        assert!(rx.rx_decoded_frames() >= 3);

        let rr_loss = build_rtcp_receiver_report(9001, 1001, 64, 40, 1500);
        for _ in 0..3 {
            rtcp_remote.send_rtcp(&rr_loss);
            std::thread::sleep(Duration::from_millis(120));
        }
        let deadline = std::time::Instant::now() + Duration::from_secs(3);
        while std::time::Instant::now() < deadline && tx.current_bitrate_bps() >= baseline {
            std::thread::sleep(Duration::from_millis(50));
        }
        let after_loss = tx.current_bitrate_bps();
        assert!(after_loss < baseline);

        let rr_clean = build_rtcp_receiver_report(9001, 1001, 0, 40, 100);
        for _ in 0..12 {
            rtcp_remote.send_rtcp(&rr_clean);
            std::thread::sleep(Duration::from_millis(80));
        }
        let deadline = std::time::Instant::now() + Duration::from_secs(3);
        while std::time::Instant::now() < deadline
            && (tx.current_bitrate_bps() <= baseline || quality.tier() != VideoQualityTier::High)
        {
            std::thread::sleep(Duration::from_millis(50));
        }
        assert!(tx.current_bitrate_bps() > baseline && quality.tier() == VideoQualityTier::High);

        let remb_low = build_rtcp_remb(9001, 1001, 160_000);
        rtcp_remote.send_rtcp(&remb_low);
        let deadline = std::time::Instant::now() + Duration::from_secs(3);
        while std::time::Instant::now() < deadline && tx.current_bitrate_bps() > 140_000 {
            std::thread::sleep(Duration::from_millis(50));
        }
        assert!(tx.current_bitrate_bps() <= 140_000);

        let remb_high = build_rtcp_remb(9001, 1001, 1_500_000);
        for _ in 0..8 {
            rtcp_remote.send_rtcp(&remb_high);
            std::thread::sleep(Duration::from_millis(80));
        }
        let deadline = std::time::Instant::now() + Duration::from_secs(3);
        while std::time::Instant::now() < deadline
            && (tx.current_bitrate_bps() < 400_000 || quality.tier() != VideoQualityTier::High)
        {
            std::thread::sleep(Duration::from_millis(50));
        }
        assert!(tx.current_bitrate_bps() >= 400_000 && quality.tier() == VideoQualityTier::High);

        tx.stop();
        rx.stop();
        rtcp_sender.stop();
        rtcp_remote.stop();
    }

    #[test]
    fn outbound_camera_1080p_srtp_encodes_and_decodes_cleanly() {
        init().expect("gst init");
        let key = [0x6Au8; 30];
        let rx_port = pick_ephemeral_udp_port();
        let video_cfg = SrtpEndpointConfig {
            local_bind_port: rx_port,
            remote_host: "127.0.0.1".into(),
            remote_port: rx_port,
            local_key: key,
            remote_key: key,
        };
        let rx = SrtpVideoReceiver::new(&video_cfg, 122, true).expect("SRTP 1080p video receiver");
        rx.start().expect("start SRTP receiver");

        let prev_preset = camera_resolution_preset();
        set_camera_resolution_preset(CameraResolutionPreset::P1080);
        let tx = SrtpVideoSender::new_test_pattern_named(&video_cfg, 122, "smpte")
            .expect("start SfB 1080p SRTP H.264 sender");
        tx.start().expect("start SfB 1080p SRTP sender");
        let deadline = std::time::Instant::now() + Duration::from_secs(6);
        while std::time::Instant::now() < deadline && rx.rx_decoded_frames() < 3 {
            std::thread::sleep(Duration::from_millis(50));
        }
        let decoded = rx.rx_decoded_frames();
        tx.stop();
        rx.stop();
        set_camera_resolution_preset(prev_preset);
        assert!(
            decoded >= 3,
            "SfB 2019 1080p Full HD SRTP H.264 loopback should decode >= 3 frames, got {decoded}"
        );
    }

    /// C1 regression: 20 start/encode/drop cycles on `SrtpVideoSender` must finalize every
    /// `GstPipeline` and H.264 encoder `GstElement` with zero strong GObject reference cycles.
    #[test]
    fn srtp_video_sender_finalizes_gobject_encoders_across_20_cycles() {
        init().expect("gst init");
        let key = [0x42u8; 30];
        let dst_port = pick_ephemeral_udp_port();
        let cfg = SrtpEndpointConfig {
            local_bind_port: 0,
            remote_host: "127.0.0.1".into(),
            remote_port: dst_port,
            local_key: key,
            remote_key: key,
        };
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
        }
    }

    /// C3 regression: `MultiStreamVideoReceiver` caps simultaneous remote H.264 decoder branches
    /// at `<= 16` under 20-SSRC churn and finalizes every `GstBin` cleanly upon `stop()`/`drop()`.
    #[tokio::test]
    async fn multi_stream_video_receiver_bounds_active_branches_and_finalizes_reaped_bins() {
        init().expect("gst init");
        let rx_port = pick_ephemeral_udp_port();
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

    /// H4 regression: RDP viewer rejects hostile `65535×65535` desktop dimensions and terminates
    /// cleanly when fed >16 MiB of unframed stream data.
    #[tokio::test]
    async fn rdp_viewer_rejects_oversized_desktop_and_enforces_16mib_rx_cap() {
        assert!(!rdp_viewer::is_valid_rdp_desktop_size(0, 720));
        assert!(!rdp_viewer::is_valid_rdp_desktop_size(1280, 0));
        assert!(!rdp_viewer::is_valid_rdp_desktop_size(65535, 65535));
        assert!(!rdp_viewer::is_valid_rdp_desktop_size(8192, 4320));
        assert!(rdp_viewer::is_valid_rdp_desktop_size(1280, 720));
        assert!(rdp_viewer::is_valid_rdp_desktop_size(1920, 1080));
        assert!(rdp_viewer::is_valid_rdp_desktop_size(4096, 2160));

        let (out_tx, mut out_rx) = mpsc::channel::<Vec<u8>>(8);
        let (in_tx, in_rx) = mpsc::channel::<Vec<u8>>(32);
        let (_frames, handle) = spawn_rdp_viewer(
            out_tx,
            in_rx,
            SocketAddr::new(IpAddr::V4(Ipv4Addr::LOCALHOST), 3389),
        );
        let _ = tokio::time::timeout(Duration::from_secs(1), out_rx.recv()).await;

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

    #[test]
    fn screen_audio_mixer_injects_into_sfb_srtp_even_when_mic_muted() {
        init().expect("GStreamer init");
        // SAFETY: unit tests run with --test-threads=1 in this workspace
        unsafe {
            std::env::set_var("CONFLUX_FAKE_MEDIA", "1");
        }
        let key = [0x5Au8; 30];
        let port = pick_ephemeral_udp_port();
        let cfg = SrtpEndpointConfig {
            local_bind_port: port,
            remote_host: "127.0.0.1".into(),
            remote_port: port,
            local_key: key,
            remote_key: key,
        };
        let mut transport = SrtpAudioTransport::new(&cfg, true).expect("SrtpAudioTransport");
        transport.start().expect("start SRTP loopback");
        transport.set_muted(true);
        std::thread::sleep(Duration::from_millis(350));
        let muted_peak = transport.rx_last_peak_abs();
        assert!(
            muted_peak < 100,
            "Muted SRTP audio without screen audio should be near-silent, got peak={muted_peak}"
        );

        let cap = conflux_media::ScreenAudioCapture::start(transport.screen_audio_mixer())
            .expect("ScreenAudioCapture start");
        let mut active_peak = 0u32;
        for _ in 0..20 {
            std::thread::sleep(Duration::from_millis(50));
            active_peak = active_peak.max(transport.rx_last_peak_abs());
            if active_peak > 2_000 {
                break;
            }
        }
        assert!(
            active_peak > 2_000,
            "Decrypted G.722 SRTP loopback must carry strong screen-share audio even with mic muted (peak={active_peak})"
        );
        drop(cap);
        transport.stop();
    }
}
