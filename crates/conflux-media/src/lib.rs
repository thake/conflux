//! Protocol-independent GStreamer + `str0m` WebRTC media, DSP, E2EE, and RFC 5766/8656 TURN engine.
//!
//! # Media Invariants
//! - **RTP timestamp continuity (`RtpTimestampClock`):** Seed outbound RTP timestamps with a
//!   non-zero random offset (RFC 3550) and advance across mute/pause gaps using monotonic
//!   wall-clock deltas so SFUs and remote jitter buffers never stall or jump backwards.
//! - **Answerer DCEP data channels:** Open client-initiated SCTP channels via DCEP
//!   (`create_data_channel`) without pre-allocating colliding stream IDs so JVB/LiveKit data
//!   channels interoperate cleanly.
//! - **Hardware acceleration must remain disableable:** Every GStreamer VA-API/NVENC/V4L2 path
//!   must gracefully fall back to software codecs when `--no-hw-accel` or Settings disables it.
//! - **Protocol-independent effects & privacy:** DeepFilterNet3/RNNoise audio DSP (`audio_dsp`)
//!   and MediaPipe background blur/presets (`effects`) operate purely on local frames before
//!   encoding. Local meeting recording is strictly forbidden (privacy & legal invariant).
//! - **RFC 5766/8656 TURN (`turn.rs`):** Standard WebRTC TURN-UDP/TCP/TLS lives here; Microsoft
//!   SfB 2019 `[MS-TURN]` lives separately in `conflux-sfb::turn`.

pub mod audio;
pub mod audio_dsp;
pub mod devices;
pub mod e2ee;
pub mod effects;
pub mod error;
pub mod hwaccel;
pub(crate) mod pipeline;
pub mod platform;
pub mod quality;
pub mod rdp_sharer;
pub mod rdp_viewer;
pub mod screen_audio;
pub mod screenshare;
pub mod srtp_transport;
pub mod turn;
pub mod video;
pub mod webrtc;
pub mod webrtc_media;

#[cfg(test)]
mod memory_safety_tests;

pub use audio::{
    AudioPipeline, MicLevelMonitor, NotificationSound, play_notification_chime, play_sound_cue,
    play_test_chime,
};
pub use audio_dsp::{
    AudioDspStats, AudioProcessingConfig, NoiseSuppressionMode, SharedAudioProcessing,
    SpeechDenoiser, is_external_processed_audio_source, new_shared_audio_processing,
};
pub use devices::{
    DeviceHotplugWatcher, DeviceReconcileResult, DeviceSnapshot, MediaDeviceInfo,
    list_audio_inputs, list_audio_outputs, list_cameras, list_devices, reconcile_device_selection,
};
pub use e2ee::{
    E2eeKeyMaterial, E2eeMediaCodec, E2eeStatsSnapshot, FrameCryptor, JITSI_E2EE_SALT,
    LIVEKIT_E2EE_SALT, SharedFrameCryptor, global_e2ee_passphrase, global_frame_cryptor,
    set_global_e2ee_passphrase,
};
pub use effects::{
    BackgroundEffect, BackgroundPreset, BackgroundProcessor, MAX_BACKGROUND_IMAGE_BYTES,
    MAX_BACKGROUND_VIDEO_BYTES, RVM_MODEL_EXPECTED_BYTES, RVM_MODEL_LICENSE_URL, RVM_MODEL_SHA256,
    RVM_MODEL_URL, SegmentationQuality, SharedBackgroundEffect, SharedSegmentationQuality,
    active_effects_gpu_adapter_name, delete_rvm_model, download_rvm_model,
    global_segmentation_quality, is_rvm_model_installed, load_background_thumbnail_rgba,
    load_background_video_thumbnail_rgba, model_cache_dir, new_shared_background_effect,
    new_shared_segmentation_quality, rvm_model_path, set_global_segmentation_quality,
    sha256_file_hex, try_cached_effects_gpu_adapter_name, validate_background_image,
    validate_background_video,
};
pub use error::{MediaError, Result};
pub use hwaccel::{
    BuiltVideoDecoder, BuiltVideoEncoder, HwAccelCapabilities, VideoCodec, active_summary_label,
    build_video_decoder, build_video_encoder, force_disable_hw_accel, has_av1_decode_support,
    has_av1_encode_support, has_av1_support, has_h264_decode_support, has_h264_encode_support,
    has_h264_support, is_hw_accel_enabled, is_hw_accel_force_disabled, preferred_auto_video_codec,
    preferred_hw_encode_codec, probe_capabilities, set_hw_accel_enabled, should_prefer_h264_encode,
    try_cached_active_summary_label,
};
pub use quality::{
    AdaptiveBitrateConfig, AdaptiveVideoQuality, CameraResolutionPreset, RtcpVideoFeedback,
    VideoQualityTier, build_rtcp_receiver_report, build_rtcp_remb, camera_resolution_preset,
    parse_rtcp_video_feedback, set_camera_resolution_preset,
};
pub use rdp_sharer::{ScreenCaptureSource, spawn_rdp_sharer};
pub use rdp_viewer::{RdpFrame, build_sfb_rdp_config, spawn_rdp_viewer};
pub use screen_audio::{ScreenAudioCapture, ScreenAudioMixer};
pub use screenshare::{
    ScreenCastSession, compute_share_dimensions, request_wayland_screencast,
    request_wayland_screencast_with_parent, request_wayland_screencast_with_parent_and_x11_rect,
};
pub use srtp_transport::{
    MS_RTP_VSR_SOURCE_ANY, MultiStreamVideoReceiver, RemoteVideoStream, SrtpAudioTransport,
    SrtpEndpointConfig, SrtpRtcpBridge, SrtpVideoReceiver, SrtpVideoSender, build_ms_rtp_vsr_rtcp,
    build_ms_rtp_vsr_rtcp_with_mode,
};
pub use turn::{TurnAllocation, TurnServerConfig, TurnTransport};
pub use video::{VideoPipeline, VideoSource};
pub use webrtc::{
    WebRtcVideoCodecPolicy, effective_video_codec_policy_override, env_video_codec_policy,
    livekit_simulcast_codec_plan, set_user_video_codec_policy, user_video_codec_policy,
};
pub use webrtc_media::{
    SIMULCAST_MASK_ALL, SIMULCAST_MASK_F, SIMULCAST_MASK_H, SIMULCAST_MASK_Q, SimulcastLayerSpec,
    WebRtcAecClock, WebRtcAudioPlayer, WebRtcMicSender, WebRtcScreenAudioSender,
    WebRtcVideoDecoderTile, WebRtcVideoSender, is_simulcast_env_disabled, sfu_mask_allows_layer,
};

/// Summary of required and optional GStreamer runtime plugins for WebRTC, GTK4, and SfB media.
#[derive(Debug, Clone, Default)]
pub struct PluginDiagnostics {
    pub missing_required: Vec<&'static str>,
    pub missing_optional: Vec<&'static str>,
}

impl PluginDiagnostics {
    /// Returns a human-readable warning banner if any core GStreamer plugins are missing.
    pub fn warning_banner(&self) -> Option<String> {
        if self.missing_required.is_empty() {
            return None;
        }
        Some(format!(
            "Missing GStreamer plugins: {} (install GStreamer base/good/bad and GTK4 paintable plugins for your distribution)",
            self.missing_required.join(", ")
        ))
    }
}

/// Checks whether the GStreamer elements needed for WebRTC audio/video, GTK4 rendering,
/// and optional Skype for Business SRTP/G.722 media are installed on this machine.
/// Call after [`init`].
pub fn check_runtime_plugins() -> PluginDiagnostics {
    let mut diag = PluginDiagnostics::default();
    let core_required = [
        "opusenc",
        "opusdec",
        "opusparse",
        "vp8enc",
        "vp8dec",
        "videoconvert",
        "videoscale",
        "videorate",
        "gtk4paintablesink",
    ];
    for name in core_required {
        if gstreamer::ElementFactory::find(name).is_none() {
            diag.missing_required.push(name);
        }
    }
    if gstreamer::ElementFactory::find("avdec_h264").is_none()
        && gstreamer::ElementFactory::find("openh264dec").is_none()
    {
        diag.missing_optional.push("avdec_h264|openh264dec");
    }
    if gstreamer::ElementFactory::find("openh264enc").is_none()
        && gstreamer::ElementFactory::find("x264enc").is_none()
    {
        diag.missing_optional.push("openh264enc|x264enc");
    }
    // Optional Skype for Business SRTP/G.722 elements (not required on Fedora/openSUSE for WebRTC)
    for name in ["srtpenc", "srtpdec", "avenc_g722", "avdec_g722"] {
        if gstreamer::ElementFactory::find(name).is_none() {
            diag.missing_optional.push(name);
        }
    }
    for &name in platform::optional_platform_plugins() {
        if gstreamer::ElementFactory::find(name).is_none() {
            diag.missing_optional.push(name);
        }
    }
    diag
}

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
    fn checks_runtime_gstreamer_plugins_cleanly() {
        init().expect("GStreamer init");
        let diag = check_runtime_plugins();
        assert!(
            diag.missing_required.is_empty(),
            "missing required GStreamer plugins in test environment: {:?}",
            diag.missing_required
        );
        assert_eq!(diag.warning_banner(), None);
    }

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
        std::thread::sleep(std::time::Duration::from_millis(300));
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
        std::thread::sleep(std::time::Duration::from_millis(100));
        let vsr = build_ms_rtp_vsr_rtcp(1001, 1029, MS_RTP_VSR_SOURCE_ANY, 1, 122);
        assert_eq!(vsr.len(), 124);
        // Verify RFC 3550 Compound RTCP layout: RR (0..8) + SDES (8..24) + PSFB VSR (24..124)
        assert_eq!(vsr[0], 0x80); // RR V=2, RC=0
        assert_eq!(vsr[1], 201); // PT=201 (RR)
        assert_eq!(u32::from_be_bytes([vsr[4], vsr[5], vsr[6], vsr[7]]), 1001);
        assert_eq!(vsr[8], 0x81); // SDES V=2, SC=1
        assert_eq!(vsr[9], 202); // PT=202 (SDES)
        assert_eq!(vsr[24], 0x8F); // PSFB V=2, FMT=15 (AFB)
        assert_eq!(vsr[25], 206); // PT=206 (PSFB)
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
        assert_eq!(u16::from_be_bytes([vsr[44], vsr[45]]), 1); // request_id
        assert_eq!(vsr[56], 122); // X-H264UC payload type
        // Verify multi-slot Gallery VSR targeting a specific participant MSI on slot 2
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
            std::thread::sleep(std::time::Duration::from_millis(100));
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

        let alloc_port = || {
            let s = std::net::UdpSocket::bind("127.0.0.1:0").unwrap();
            s.local_addr().unwrap().port()
        };
        let vid_rx_port = alloc_port();
        let rtcp_a_port = alloc_port();
        let rtcp_b_port = alloc_port();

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

        // Phase 1 (Good Baseline): Confirm initial bitrate and remote H.264 decoding
        let p1_deadline = std::time::Instant::now() + std::time::Duration::from_secs(3);
        while std::time::Instant::now() < p1_deadline && rx.rx_decoded_frames() < 3 {
            std::thread::sleep(std::time::Duration::from_millis(50));
        }
        let baseline = tx.current_bitrate_bps();
        assert_eq!(baseline, 600_000);
        let rx_p1 = rx.rx_decoded_frames();
        assert!(
            rx_p1 >= 3,
            "Phase 1: Remote SfB H.264 receiver should decode >= 3 baseline frames (got {rx_p1})"
        );

        // Phase 2 (Degraded Quality): Remote SfB peer/MCU sends encrypted RTCP RRs with 25% loss
        let rr_loss = build_rtcp_receiver_report(9001, 1001, 64, 40, 1500);
        for _ in 0..3 {
            rtcp_remote.send_rtcp(&rr_loss);
            std::thread::sleep(std::time::Duration::from_millis(120));
        }
        let deadline = std::time::Instant::now() + std::time::Duration::from_secs(3);
        while std::time::Instant::now() < deadline && tx.current_bitrate_bps() >= baseline {
            std::thread::sleep(std::time::Duration::from_millis(50));
        }
        let after_loss = tx.current_bitrate_bps();
        assert!(
            after_loss < baseline,
            "Phase 2: Expected live SfB x264enc bitrate to drop on encrypted RTCP 25% loss (baseline={baseline}, after_loss={after_loss})"
        );
        // Verify remote H.264 receiver actively decodes NEW frames at the adapted degraded bitrate
        let rx_before_p2 = rx.rx_decoded_frames();
        let p2_rx_deadline = std::time::Instant::now() + std::time::Duration::from_secs(3);
        while std::time::Instant::now() < p2_rx_deadline
            && rx.rx_decoded_frames() < rx_before_p2 + 3
        {
            std::thread::sleep(std::time::Duration::from_millis(50));
        }
        let rx_p2 = rx.rx_decoded_frames();
        assert!(
            rx_p2 >= rx_before_p2 + 3,
            "Phase 2: Remote SfB H.264 receiver should decode >= 3 new frames at degraded bitrate (before={rx_before_p2}, after={rx_p2})"
        );

        // Phase 3 (Full-Round Recovery back to Good Quality): Clean 0% loss Receiver Reports
        let rr_clean = build_rtcp_receiver_report(9001, 1001, 0, 40, 100);
        for _ in 0..12 {
            rtcp_remote.send_rtcp(&rr_clean);
            std::thread::sleep(std::time::Duration::from_millis(80));
        }
        let deadline = std::time::Instant::now() + std::time::Duration::from_secs(3);
        while std::time::Instant::now() < deadline
            && (tx.current_bitrate_bps() <= baseline || quality.tier() != VideoQualityTier::High)
        {
            std::thread::sleep(std::time::Duration::from_millis(50));
        }
        let recovered = tx.current_bitrate_bps();
        assert!(
            recovered > baseline && quality.tier() == VideoQualityTier::High,
            "Phase 3: Expected live SfB x264enc bitrate to recover to High quality above baseline (baseline={baseline}, recovered={recovered}, tier={:?})",
            quality.tier()
        );
        let rx_before_p3 = rx.rx_decoded_frames();
        let p3_rx_deadline = std::time::Instant::now() + std::time::Duration::from_secs(3);
        while std::time::Instant::now() < p3_rx_deadline
            && rx.rx_decoded_frames() < rx_before_p3 + 3
        {
            std::thread::sleep(std::time::Duration::from_millis(50));
        }
        let rx_p3 = rx.rx_decoded_frames();
        assert!(
            rx_p3 >= rx_before_p3 + 3,
            "Phase 3: Remote SfB H.264 receiver should decode >= 3 new frames at recovered good quality (before={rx_before_p3}, after={rx_p3})"
        );

        // Phase 4 (Encrypted REMB Cap -> Degraded): Immediately throttles x264enc <= 140 kbps
        let remb_low = build_rtcp_remb(9001, 1001, 160_000);
        rtcp_remote.send_rtcp(&remb_low);
        let deadline = std::time::Instant::now() + std::time::Duration::from_secs(3);
        while std::time::Instant::now() < deadline && tx.current_bitrate_bps() > 140_000 {
            std::thread::sleep(std::time::Duration::from_millis(50));
        }
        let after_remb = tx.current_bitrate_bps();
        assert!(
            after_remb <= 140_000,
            "Phase 4: Expected encrypted REMB to cap SfB x264enc bitrate <= 140 kbps, got {after_remb}"
        );
        let rx_before_p4 = rx.rx_decoded_frames();
        let p4_rx_deadline = std::time::Instant::now() + std::time::Duration::from_secs(3);
        while std::time::Instant::now() < p4_rx_deadline
            && rx.rx_decoded_frames() < rx_before_p4 + 3
        {
            std::thread::sleep(std::time::Duration::from_millis(50));
        }
        let rx_p4 = rx.rx_decoded_frames();
        assert!(
            rx_p4 >= rx_before_p4 + 3,
            "Phase 4: Remote SfB H.264 receiver should keep decoding under REMB cap (before={rx_before_p4}, after={rx_p4})"
        );

        // Phase 5 (REMB Lifted -> Full-Round Recovery back to High Quality)
        let remb_high = build_rtcp_remb(9001, 1001, 1_500_000);
        for _ in 0..8 {
            rtcp_remote.send_rtcp(&remb_high);
            std::thread::sleep(std::time::Duration::from_millis(80));
        }
        let deadline = std::time::Instant::now() + std::time::Duration::from_secs(3);
        while std::time::Instant::now() < deadline
            && (tx.current_bitrate_bps() < 400_000 || quality.tier() != VideoQualityTier::High)
        {
            std::thread::sleep(std::time::Duration::from_millis(50));
        }
        let after_remb_recovery = tx.current_bitrate_bps();
        assert!(
            after_remb_recovery >= 400_000 && quality.tier() == VideoQualityTier::High,
            "Phase 5: Expected SfB x264enc to recover back to High (>=400 kbps) after REMB lifted (got {after_remb_recovery}, tier={:?})",
            quality.tier()
        );
        let rx_before_p5 = rx.rx_decoded_frames();
        let p5_rx_deadline = std::time::Instant::now() + std::time::Duration::from_secs(3);
        while std::time::Instant::now() < p5_rx_deadline
            && rx.rx_decoded_frames() < rx_before_p5 + 3
        {
            std::thread::sleep(std::time::Duration::from_millis(50));
        }
        let rx_p5 = rx.rx_decoded_frames();
        assert!(
            rx_p5 >= rx_before_p5 + 3,
            "Phase 5: Remote SfB H.264 receiver should decode >= 3 new frames after REMB recovery (before={rx_before_p5}, after={rx_p5})"
        );

        tx.stop();
        rx.stop();
        rtcp_sender.stop();
        rtcp_remote.stop();
    }

    #[test]
    fn outbound_camera_resolutions_720p_and_1080p_srtp_and_simulcast_encode_cleanly() {
        init().expect("gst init");

        // 1. Verify 720p HD & 1080p Full HD simulcast layer ladders match LiveKit VideoPresets
        let l720 = SimulcastLayerSpec::default_webcam_layers(1280, 720, 30);
        assert_eq!(
            l720.iter()
                .map(|s| (s.rid.as_str(), s.width, s.height))
                .collect::<Vec<_>>(),
            vec![("q", 320, 180), ("h", 640, 360), ("f", 1280, 720)]
        );
        let l1080 = SimulcastLayerSpec::default_webcam_layers(1920, 1080, 30);
        assert_eq!(
            l1080
                .iter()
                .map(|s| (s.rid.as_str(), s.width, s.height))
                .collect::<Vec<_>>(),
            vec![("q", 480, 270), ("h", 960, 540), ("f", 1920, 1080)]
        );

        // 2. Real GStreamer 1080p Full HD WebRTC outbound encoding (single-layer + 3-layer simulcast)
        let rt = tokio::runtime::Runtime::new().unwrap();
        let (tx_1080, mut rx_1080) = tokio::sync::mpsc::channel(64);
        let sender_1080 = WebRtcVideoSender::start_with_simulcast(
            VideoSource::TestPattern,
            tx_1080,
            webrtc::WebRtcMediaKind::Video,
            VideoCodec::Vp8,
            &l1080,
            None,
            None,
            1920,
            1080,
            30,
        )
        .expect("start 1080p Full HD 3-layer simulcast WebRtcVideoSender");
        let seen_rids = rt.block_on(async {
            let mut rids = std::collections::HashSet::new();
            let deadline = tokio::time::Instant::now() + std::time::Duration::from_secs(6);
            while tokio::time::Instant::now() < deadline && rids.len() < 3 {
                if let Ok(Some(sample)) =
                    tokio::time::timeout(std::time::Duration::from_millis(250), rx_1080.recv())
                        .await
                    && let Some(rid) = sample.rid
                {
                    rids.insert(rid);
                }
            }
            rids
        });
        drop(sender_1080);
        assert!(
            seen_rids.contains("q") && seen_rids.contains("h") && seen_rids.contains("f"),
            "1080p Full HD simulcast must emit q/h/f frames, got {seen_rids:?}"
        );

        // 3. Real GStreamer SfB 2019 SDES-SRTP H.264 1080p Full HD encode -> decrypt loopback
        let key = [0x6Au8; 30];
        let rx_port = std::net::UdpSocket::bind("127.0.0.1:0")
            .unwrap()
            .local_addr()
            .unwrap()
            .port();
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
        let deadline = std::time::Instant::now() + std::time::Duration::from_secs(6);
        while std::time::Instant::now() < deadline && rx.rx_decoded_frames() < 3 {
            std::thread::sleep(std::time::Duration::from_millis(50));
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
}
