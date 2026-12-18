pub mod audio;
pub mod devices;
pub mod error;
pub mod rdp_sharer;
pub mod rdp_viewer;
pub mod screenshare;
pub mod srtp_transport;
pub mod video;

pub use audio::{play_notification_chime, play_test_chime, AudioPipeline, MicLevelMonitor};
pub use devices::{list_audio_inputs, list_audio_outputs, list_cameras, list_devices, MediaDeviceInfo};
pub use error::{MediaError, Result};
pub use rdp_sharer::{spawn_rdp_sharer, ScreenCaptureSource};
pub use rdp_viewer::{build_sfb_rdp_config, spawn_rdp_viewer, RdpFrame};
pub use screenshare::{compute_share_dimensions, request_wayland_screencast, ScreenCastSession};
pub use srtp_transport::{
    build_ms_rtp_vsr_rtcp, MultiStreamVideoReceiver, RemoteVideoStream, SrtpAudioTransport,
    SrtpEndpointConfig, SrtpRtcpBridge, SrtpVideoReceiver, SrtpVideoSender, MS_RTP_VSR_SOURCE_ANY,
};
pub use video::{VideoPipeline, VideoSource};

/// Initializes GStreamer once for the process.
pub fn init() -> Result<()> {
    gstreamer::init()?;
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;
    use gstreamer as gst;
    use gstreamer::prelude::*;

    #[test]
    fn initializes_gstreamer_and_builds_audio_and_test_video_pipelines() {
        init().expect("GStreamer init");
        let devices = list_devices();
        let _ = devices.len();

        let mut audio = AudioPipeline::new().expect("AudioPipeline should construct");
        assert!(audio.is_muted());
        audio.set_muted(false);
        assert!(!audio.is_muted());
        audio.set_muted(true);
        assert!(audio.is_muted());
        audio.stop();

        let video = VideoPipeline::new(VideoSource::TestPattern)
            .expect("VideoPipeline(TestPattern) with gtk4paintablesink should construct");
        assert_eq!(video.sink_element().name(), "gtk4-video-sink");
        video.stop();
    }

    #[test]
    fn srtp_g722_audio_loopback_encrypts_and_decrypts() {
        init().expect("GStreamer init");
        let key = [0x42u8; 30];
        let cfg = SrtpEndpointConfig {
            local_bind_port: 54100,
            remote_host: "127.0.0.1".into(),
            remote_port: 54100,
            local_key: key,
            remote_key: key,
        };
        let transport = SrtpAudioTransport::new(&cfg, true).expect("SRTP G.722 audio transport");
        transport.start().expect("SRTP audio starts");
        std::thread::sleep(std::time::Duration::from_millis(250));
        transport.stop();
    }

    #[test]
    fn srtp_h264_vbss_video_loopback_encrypts_and_decrypts() {
        init().expect("GStreamer init");
        let key = [0x24u8; 30];
        let cfg = SrtpEndpointConfig {
            local_bind_port: 54102,
            remote_host: "127.0.0.1".into(),
            remote_port: 54102,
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
        std::thread::sleep(std::time::Duration::from_millis(500));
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
        let cfg = SrtpEndpointConfig {
            local_bind_port: 54104,
            remote_host: "127.0.0.1".into(),
            remote_port: 54104,
            local_key: key,
            remote_key: key,
        };
        let bridge = SrtpRtcpBridge::new(&cfg).expect("SRTCP VSR bridge");
        bridge.start().expect("SRTCP bridge starts");
        std::thread::sleep(std::time::Duration::from_millis(100));
        let vsr = build_ms_rtp_vsr_rtcp(1001, 1029, MS_RTP_VSR_SOURCE_ANY, 1, 122);
        assert_eq!(vsr.len(), 124);
        bridge.send_rtcp(&vsr);
        std::thread::sleep(std::time::Duration::from_millis(250));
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
        let port = 54110u16;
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
            let enc = gst::ElementFactory::make("x264enc")
                .property_from_str("tune", "zerolatency")
                .property("key-int-max", 10u32)
                .build()
                .unwrap();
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
            pay.link_pads(Some("src"), &srtp, Some("rtp_sink_0")).unwrap();
            srtp.link_pads(Some("rtp_src_0"), &sink, Some("sink")).unwrap();
            p.set_state(gst::State::Playing).unwrap();
            p
        };

        let s1 = make_sender(2001);
        let s2 = make_sender(2002);

        let mut seen = std::collections::HashSet::new();
        let deadline = std::time::Instant::now() + std::time::Duration::from_secs(3);
        while seen.len() < 2 && std::time::Instant::now() < deadline {
            while let Ok(st) = stream_rx.try_recv() {
                seen.insert(st.ssrc);
            }
            std::thread::sleep(std::time::Duration::from_millis(50));
        }

        let _ = s1.set_state(gst::State::Null);
        let _ = s2.set_state(gst::State::Null);
        let frames = rx.rx_decoded_frames();
        rx.stop();

        assert!(seen.contains(&2001), "missing SSRC 2001, got {seen:?}");
        assert!(seen.contains(&2002), "missing SSRC 2002, got {seen:?}");
        assert!(frames >= 2, "expected >=2 decoded gallery frames, got {frames}");
    }
}
