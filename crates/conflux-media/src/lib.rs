//! Protocol-independent GStreamer audio/video capture, encoding, decoding, hardware-acceleration
//! probing, DeepFilterNet3/RNNoise DSP, Wayland/X11 screen sharing, and WebRTC media pipelines.
//!
//! Pure-Rust WebRTC/TURN/E2EE lives in [`conflux_rtc`], AI background segmentation & Vulkan
//! shaders live in [`conflux_effects`], and Skype for Business SDES-SRTP/RDP lives separately in
//! `conflux-sfb-media`. This crate re-exports the core RTC and effects APIs for ergonomic UI/CLI
//! integration while keeping zero `ironrdp` dependencies.
//!
//! # Media Invariants
//! - **Hardware acceleration must remain disableable:** Every GStreamer VA-API/NVENC/V4L2 path
//!   must gracefully fall back to software codecs when `--no-hw-accel` or Settings disables it.
//! - **Protocol-independent effects & privacy:** DeepFilterNet3/RNNoise audio DSP (`audio_dsp`)
//!   and AI background blur/presets (`conflux_effects`) operate purely on local frames before
//!   encoding. Local meeting recording is strictly forbidden (privacy & legal invariant).

pub mod audio;
pub mod audio_cues;
pub mod audio_dsp;
pub mod devices;
pub mod error;
pub mod hwaccel;
pub mod native_media;
pub mod pipeline;
pub mod platform;
pub mod screen_audio;
pub mod screenshare;
pub mod synthetic;
pub mod video;
pub mod webrtc_media;

pub use conflux_effects as effects;
pub use conflux_rtc::{e2ee, quality, turn};
pub use gstreamer as gst;

/// Unified WebRTC signaling & GStreamer synthetic-producer re-exports.
pub mod webrtc {
    pub use crate::synthetic::{
        SyntheticWebRtcProducer, decode_opus_packets_rms, decode_video_frames_to_png,
    };
    pub use conflux_rtc::webrtc::*;
}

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
pub use conflux_effects::{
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
pub use conflux_rtc::{
    AdaptiveBitrateConfig, AdaptiveVideoQuality, CameraResolutionPreset, E2eeKeyMaterial,
    E2eeMediaCodec, E2eeStatsSnapshot, FrameCryptor, JITSI_E2EE_SALT, LIVEKIT_E2EE_SALT, RtcError,
    RtcpVideoFeedback, SIMULCAST_MASK_ALL, SIMULCAST_MASK_F, SIMULCAST_MASK_H, SIMULCAST_MASK_Q,
    SharedFrameCryptor, SimulcastLayerSpec, TurnAllocation, TurnServerConfig, TurnTransport,
    VideoQualityTier, WebRtcVideoCodecPolicy, build_rtcp_receiver_report, build_rtcp_remb,
    camera_resolution_preset, codec_runtime_support, effective_video_codec_policy_override,
    env_video_codec_policy, global_e2ee_passphrase, global_frame_cryptor,
    is_simulcast_env_disabled, livekit_simulcast_codec_plan, parse_rtcp_video_feedback,
    set_camera_resolution_preset, set_global_e2ee_passphrase, set_user_video_codec_policy,
    sfu_mask_allows_layer, user_video_codec_policy,
};
pub use devices::{
    DeviceHotplugWatcher, DeviceReconcileResult, DeviceSnapshot, MediaDeviceInfo,
    list_audio_inputs, list_audio_outputs, list_cameras, list_devices, reconcile_device_selection,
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
pub use native_media::{
    NativeMediaController, NativeMediaEvent, NativeMediaFrame, NativeMediaSession,
    NativeMediaStartConfig, NativeMediaTelemetry,
};
pub use screen_audio::{ScreenAudioCapture, ScreenAudioMixer};
pub use screenshare::{
    ScreenCastSession, compute_share_dimensions, request_wayland_screencast,
    request_wayland_screencast_with_parent, request_wayland_screencast_with_parent_and_x11_rect,
};
pub use video::{VideoPipeline, VideoSource};
pub use webrtc_media::{
    WebRtcAecClock, WebRtcAudioPlayer, WebRtcMicSender, WebRtcScreenAudioSender,
    WebRtcVideoDecoderTile, WebRtcVideoSender,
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

/// Initializes GStreamer once for the process and registers the runtime hardware/software
/// codec-support probe with [`conflux_rtc`].
pub fn init() -> Result<()> {
    gstreamer::init()?;
    hwaccel::ensure_rtc_codec_support_registered();
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;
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

    #[test]
    fn outbound_camera_resolutions_720p_and_1080p_simulcast_encode_cleanly() {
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

        // 2. Real GStreamer 1080p Full HD WebRTC outbound encoding (3-layer simulcast)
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
    }
}
