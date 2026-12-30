//! Pure-Rust WebRTC (`str0m`), RFC 5766/8656 TURN, SFrame E2EE, adaptive bitrate/quality,
//! and simulcast negotiation engine with **zero** GStreamer, `wgpu`, `ironrdp`, or GTK4
//! dependencies.
//!
//! # Invariants
//! - **RTP timestamp continuity (`RtpTimestampClock`):** Seed outbound RTP timestamps with a
//!   non-zero random offset (RFC 3550) and advance across mute/pause gaps using monotonic
//!   wall-clock deltas so SFUs and remote jitter buffers never stall or jump backwards.
//! - **Answerer DCEP data channels:** Open client-initiated SCTP channels via DCEP
//!   (`create_data_channel`) without pre-allocating colliding stream IDs so JVB/LiveKit data
//!   channels interoperate cleanly.
//! - **Hardware acceleration must remain disableable:** Global `--no-hw-accel` / Settings state
//!   lives here and is shared by `conflux-media`, `conflux-effects`, and `conflux-sfb-media`.
//! - **RFC 5766/8656 TURN (`turn`):** Standard WebRTC TURN-UDP/TCP/TLS lives here; Microsoft
//!   SfB 2019 `[MS-TURN]` lives separately in `conflux-sfb::turn`.

pub mod codec;
pub mod e2ee;
pub mod error;
pub mod quality;
pub mod simulcast;
pub mod turn;
pub mod webrtc;

pub use codec::{
    CodecRuntimeSupport, HwAccelCapabilities, VideoCodec, codec_runtime_support,
    force_disable_hw_accel, is_hw_accel_enabled, is_hw_accel_force_disabled,
    preferred_hw_encode_codec, register_codec_support_provider, set_hw_accel_enabled,
};
pub use e2ee::{
    E2eeKeyMaterial, E2eeMediaCodec, E2eeStatsSnapshot, FrameCryptor, JITSI_E2EE_SALT,
    LIVEKIT_E2EE_SALT, SharedFrameCryptor, global_e2ee_passphrase, global_frame_cryptor,
    set_global_e2ee_passphrase,
};
pub use error::{Result, RtcError};
pub use quality::{
    AdaptiveBitrateConfig, AdaptiveVideoQuality, CameraResolutionPreset, RtcpVideoFeedback,
    VideoQualityTier, build_rtcp_receiver_report, build_rtcp_remb, camera_resolution_preset,
    parse_rtcp_video_feedback, set_camera_resolution_preset,
};
pub use simulcast::{
    SIMULCAST_MASK_ALL, SIMULCAST_MASK_F, SIMULCAST_MASK_H, SIMULCAST_MASK_Q, SimulcastLayerSpec,
    is_simulcast_env_disabled, sfu_mask_allows_layer,
};
pub use turn::{TurnAllocation, TurnServerConfig, TurnTransport};
pub use webrtc::{
    WebRtcVideoCodecPolicy, effective_video_codec_policy_override, env_video_codec_policy,
    livekit_simulcast_codec_plan, set_user_video_codec_policy, user_video_codec_policy,
};
