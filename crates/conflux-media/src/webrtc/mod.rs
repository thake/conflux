//! Standard WebRTC (ICE + DTLS-SRTP + SDP Offer/Answer + Opus/VP8/H.264) transport
//! powered by pure-Rust [`str0m`].
//!
//! Used by modern WebRTC-based conferencing backends (BigBlueButton 3.0+ `bbb-webrtc-sfu` /
//! LiveKit, and future Jitsi / Matrix / WebRTC protocols) with zero extra C `-dev` dependencies.

use crate::error::{MediaError, Result};
use crate::hwaccel::{self, VideoCodec};
use crate::quality::{AdaptiveBitrateConfig, AdaptiveVideoQuality};
use crate::turn::{TurnAllocation, TurnServerConfig};
use gstreamer as gst;
use gstreamer::prelude::*;
use gstreamer_app as gst_app;
use std::collections::HashSet;
use std::net::{IpAddr, Ipv4Addr, SocketAddr, UdpSocket as StdUdpSocket};
use std::path::Path;
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, AtomicU8, AtomicU64, Ordering};
use std::time::{Duration, Instant};
use str0m::bwe::{Bitrate, BweKind};
use str0m::change::{SdpAnswer, SdpOffer, SdpPendingOffer};
use str0m::channel::ChannelId;
use str0m::media::{
    Direction, KeyframeRequestKind, MediaKind, Mid, Rid, Rids, Simulcast, SimulcastLayer,
};
use str0m::net::Receive;
use str0m::rtp::{RtpWrite, SeqNo};
use str0m::{Candidate, Event, Input, Output, Rtc};
use tokio::net::UdpSocket;
use tokio::sync::{mpsc, oneshot};
use tracing::{debug, info, warn};

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum WebRtcDirection {
    SendRecv,
    SendOnly,
    RecvOnly,
}

impl WebRtcDirection {
    fn to_str0m(self) -> Direction {
        match self {
            Self::SendRecv => Direction::SendRecv,
            Self::SendOnly => Direction::SendOnly,
            Self::RecvOnly => Direction::RecvOnly,
        }
    }
}

/// Video codec preference policy for WebRTC SDP offers and send-capable answers.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum WebRtcVideoCodecPolicy {
    /// Automatically prefer the best verified hardware-encodable video codec (`H264` > `Vp9` >
    /// `Vp8` > `Av1`) when hardware acceleration is enabled, with full fallback codecs; falls back
    /// to `Vp8` first when hardware acceleration is disabled or unavailable.
    #[default]
    Auto,
    /// Offer/answer H.264 Constrained Baseline (`packetization-mode=1`) first, then VP8 and VP9.
    PreferH264,
    /// Offer/answer VP8 first, then H.264 Constrained Baseline and VP9.
    PreferVp8,
    /// Offer/answer VP9 (with 3-layer Temporal SVC `L1T3`) first, then H.264, VP8, and AV1.
    PreferVp9,
    /// Offer/answer AV1 first, then VP9, H.264, and VP8.
    PreferAv1,
    /// Offer strictly Opus + VP8 only (legacy compatibility mode).
    Vp8Only,
}

impl WebRtcVideoCodecPolicy {
    /// Ordered codec policies exposed in the Settings UI dropdown (`Auto` + explicit overrides).
    pub const ALL_SETTING_POLICIES: [Self; 5] = [
        Self::Auto,
        Self::PreferH264,
        Self::PreferVp8,
        Self::PreferVp9,
        Self::PreferAv1,
    ];

    /// Converts a preferred [`VideoCodec`] into its corresponding codec preference policy while
    /// retaining fallback codecs in the SDP.
    pub fn from_preferred_codec(codec: VideoCodec) -> Self {
        match codec {
            VideoCodec::H264 => Self::PreferH264,
            VideoCodec::Vp9 => Self::PreferVp9,
            VideoCodec::Av1 => Self::PreferAv1,
            VideoCodec::Vp8 => Self::PreferVp8,
        }
    }

    /// Parses a persisted UI settings key (`"auto"`, `"h264"`, `"vp8"`, `"vp9"`, `"av1"`).
    pub fn from_setting_key(key: &str) -> Self {
        match key.trim().to_ascii_lowercase().as_str() {
            "h264" | "h.264" => Self::PreferH264,
            "vp8" => Self::PreferVp8,
            "vp9" | "vp9-svc" => Self::PreferVp9,
            "av1" => Self::PreferAv1,
            _ => Self::Auto,
        }
    }

    /// Returns the canonical persisted UI settings key for this codec policy.
    pub fn as_setting_key(self) -> &'static str {
        match self {
            Self::Auto => "auto",
            Self::PreferH264 => "h264",
            Self::PreferVp8 | Self::Vp8Only => "vp8",
            Self::PreferVp9 => "vp9",
            Self::PreferAv1 => "av1",
        }
    }

    pub(crate) fn as_u8(self) -> u8 {
        match self {
            Self::Auto => 0,
            Self::PreferH264 => 1,
            Self::PreferVp8 => 2,
            Self::PreferVp9 => 3,
            Self::PreferAv1 => 4,
            Self::Vp8Only => 5,
        }
    }

    pub(crate) fn from_u8(v: u8) -> Self {
        match v {
            1 => Self::PreferH264,
            2 => Self::PreferVp8,
            3 => Self::PreferVp9,
            4 => Self::PreferAv1,
            5 => Self::Vp8Only,
            _ => Self::Auto,
        }
    }
}

#[derive(Debug, Clone)]
pub struct WebRtcSessionConfig {
    pub audio: bool,
    /// Optional dedicated screen-share audio transceiver offered upfront (e.g. BBB 3.0 SFU
    /// dedicated screen-share PeerConnection with `hasAudio: true`).
    pub screen_audio: bool,
    pub video: bool,
    /// Optional second video transceiver (e.g. CMS Web Bridge 3 `Extended` presentation stream
    /// or dedicated BBB 3.0 SFU screen-share PeerConnection) offered upfront in the initial SDP.
    pub screen_video: bool,
    /// Optional explicit SDP direction for `screen_video` (defaults to `direction` when `None`).
    pub screen_video_direction: Option<WebRtcDirection>,
    pub direction: WebRtcDirection,
    /// Bind address for the local UDP ICE socket (use `127.0.0.1:0` for loopback tests,
    /// `0.0.0.0:0` for real network sessions).
    pub bind_addr: SocketAddr,
    /// Optional explicit SDP `a=msid:<stream_id> <track_id>` for audio (used by LiveKit `AddTrack.cid`).
    pub audio_stream_id: Option<String>,
    pub audio_track_id: Option<String>,
    /// Optional explicit SDP `a=msid:<stream_id> <track_id>` for video (used by LiveKit `AddTrack.cid`).
    pub video_stream_id: Option<String>,
    pub video_track_id: Option<String>,
    /// Restrict offered codecs to Opus (audio) + VP8 (video) when `video_codec_policy == Auto`.
    pub opus_vp8_only: bool,
    /// Video codec preference policy (H.264 / VP8 / VP9) for hardware-accelerated negotiation.
    pub video_codec_policy: WebRtcVideoCodecPolicy,
    /// Optional simulcast send RIDs (e.g. `["q", "h"]`) advertised via RFC 8851/8853 `a=simulcast:send`.
    pub simulcast_rids: Vec<String>,
    /// Verify remote DTLS certificate fingerprint against SDP `a=fingerprint:` (defaults to `true`).
    /// Set to `false` only when interoperating with SFUs (e.g. mediasoup `bbb-webrtc-sfu`) that
    /// advertise `sha-384` / `sha-512` fingerprints unsupported by `str0m` 0.26.
    pub verify_fingerprint: bool,
    /// Optional shared flag set whenever the remote peer/SFU requests a camera video keyframe (RTCP PLI/FIR).
    pub keyframe_flag: Option<Arc<AtomicBool>>,
    /// Optional separate flag set whenever the remote peer/SFU requests a screen-share keyframe (RTCP PLI/FIR)
    /// so concurrent webcam and screen-share encoders never steal each other's PLI requests.
    pub screen_keyframe_flag: Option<Arc<AtomicBool>>,
    /// Enable `str0m` send-side bandwidth estimation (`goog_cc` TWCC + REMB) for automatic video adaptation.
    pub enable_bwe: bool,
    /// Use RFC 7741 extended 15-bit PictureID VP8 packetizer via `DirectApi` (required by
    /// mediasoup 3.14 / BigBlueButton 3.0 SFU; defaults to `true`). Set to `false` to use
    /// `str0m`'s standard `Writer::write` VP8 packetizer (e.g. Cisco Meeting Server MCU).
    pub extended_vp8_descriptor: bool,
    /// Optional shared adaptive video quality controller updated by `Event::EgressBitrateEstimate`.
    pub quality: Option<Arc<AdaptiveVideoQuality>>,
    /// Optional shared LiveKit `SubscribedQualityUpdate` spatial layer bitmask so `str0m` TWCC
    /// sustains probing only for layers the SFU currently subscribes to (zero wasted padding when
    /// upper layers are SFU-paused, and instant recovery when an upper layer resumes).
    pub sfu_subscribed_mask: Option<Arc<AtomicU8>>,
    /// Optional STUN/TURN server UDP addresses queried via RFC 5389 Binding Request on the peer's
    /// bound UDP socket to gather a `typ srflx` (public NAT) ICE candidate before offering.
    pub stun_servers: Vec<SocketAddr>,
    /// Optional RFC 5766/8656 TURN relay servers (UDP, TCP, or `turns:` TLS on port 443) used to
    /// gather a `typ relay` candidate for corporate firewalls and symmetric NATs.
    pub turn_servers: Vec<TurnServerConfig>,
    /// Optional SCTP WebRTC DataChannel labels to negotiate in the SDP offer (e.g. `["_reliable"]`
    /// for LiveKit data-channel chat/reactions or `["bridge-channel"]` for Jitsi Colibri).
    pub data_channels: Vec<String>,
    /// Optional frame-level WebRTC End-to-End Encryption (SFrame / LiveKit / Jitsi AES-128-GCM).
    pub e2ee: Option<crate::e2ee::SharedFrameCryptor>,
}

impl Default for WebRtcSessionConfig {
    fn default() -> Self {
        Self {
            audio: true,
            screen_audio: false,
            video: true,
            screen_video: false,
            screen_video_direction: None,
            direction: WebRtcDirection::SendRecv,
            bind_addr: SocketAddr::new(IpAddr::V4(Ipv4Addr::UNSPECIFIED), 0),
            audio_stream_id: None,
            audio_track_id: None,
            video_stream_id: None,
            video_track_id: None,
            opus_vp8_only: false,
            video_codec_policy: WebRtcVideoCodecPolicy::Auto,
            simulcast_rids: Vec::new(),
            verify_fingerprint: true,
            keyframe_flag: None,
            screen_keyframe_flag: None,
            enable_bwe: true,
            extended_vp8_descriptor: true,
            quality: None,
            sfu_subscribed_mask: None,
            stun_servers: Vec::new(),
            turn_servers: Vec::new(),
            data_channels: Vec::new(),
            e2ee: None,
        }
    }
}

#[derive(Debug, Clone)]
pub struct WebRtcDataMessage {
    pub label: String,
    pub binary: bool,
    pub data: Vec<u8>,
}

/// Zero-extra-copy outbound media payload supporting both uniquely owned `Vec<u8>` buffers
/// (moved directly from live GStreamer senders and E2EE encryption into `str0m::writer::write`
/// with zero intermediate copies) and shared `Arc<[u8]>` buffers (shared across headless bots).
#[derive(Debug, Clone)]
pub enum OutboundPayload {
    Owned(Vec<u8>),
    Shared(Arc<[u8]>),
}

impl OutboundPayload {
    #[inline]
    pub fn as_slice(&self) -> &[u8] {
        match self {
            Self::Owned(v) => v.as_slice(),
            Self::Shared(a) => a.as_ref(),
        }
    }

    #[inline]
    pub fn into_vec(self) -> Vec<u8> {
        match self {
            Self::Owned(v) => v,
            Self::Shared(a) => a.to_vec(),
        }
    }

    #[inline]
    pub fn len(&self) -> usize {
        self.as_slice().len()
    }

    #[inline]
    pub fn is_empty(&self) -> bool {
        self.as_slice().is_empty()
    }
}

impl std::ops::Deref for OutboundPayload {
    type Target = [u8];

    #[inline]
    fn deref(&self) -> &Self::Target {
        self.as_slice()
    }
}

impl AsRef<[u8]> for OutboundPayload {
    #[inline]
    fn as_ref(&self) -> &[u8] {
        self.as_slice()
    }
}

impl From<Vec<u8>> for OutboundPayload {
    #[inline]
    fn from(v: Vec<u8>) -> Self {
        Self::Owned(v)
    }
}

impl From<Arc<[u8]>> for OutboundPayload {
    #[inline]
    fn from(a: Arc<[u8]>) -> Self {
        Self::Shared(a)
    }
}

#[derive(Debug, Clone)]
pub struct WebRtcOutboundSample {
    pub kind: WebRtcMediaKind,
    pub data: OutboundPayload,
    pub duration_ms: u32,
    /// Optional monotonic 90 kHz RTP presentation timestamp offset from sender start so dynamic
    /// FPS adaptation, 15/30 fps cadences, and simulcast layer resume never drift from wall-clock.
    pub rtp_pts_90k: Option<u64>,
    /// Encoded video codec (`None` for audio or legacy tests that use the peer's first video PT).
    pub codec: Option<VideoCodec>,
    /// Optional simulcast layer RID (e.g. `"q"`, `"h"`, `"f"`).
    pub rid: Option<String>,
}

impl WebRtcOutboundSample {
    pub fn audio(data: impl Into<OutboundPayload>, duration_ms: u32) -> Self {
        Self {
            kind: WebRtcMediaKind::Audio,
            data: data.into(),
            duration_ms,
            rtp_pts_90k: None,
            codec: None,
            rid: None,
        }
    }

    pub fn screen_audio(data: impl Into<OutboundPayload>, duration_ms: u32) -> Self {
        Self {
            kind: WebRtcMediaKind::ScreenAudio,
            data: data.into(),
            duration_ms,
            rtp_pts_90k: None,
            codec: None,
            rid: None,
        }
    }

    pub fn video(
        kind: WebRtcMediaKind,
        codec: VideoCodec,
        data: impl Into<OutboundPayload>,
        duration_ms: u32,
    ) -> Self {
        Self {
            kind,
            data: data.into(),
            duration_ms,
            rtp_pts_90k: None,
            codec: Some(codec),
            rid: None,
        }
    }

    pub fn video_with_pts(
        kind: WebRtcMediaKind,
        codec: VideoCodec,
        data: impl Into<OutboundPayload>,
        duration_ms: u32,
        rtp_pts_90k: u64,
    ) -> Self {
        Self {
            kind,
            data: data.into(),
            duration_ms,
            rtp_pts_90k: Some(rtp_pts_90k),
            codec: Some(codec),
            rid: None,
        }
    }

    pub fn video_with_rid(
        kind: WebRtcMediaKind,
        codec: VideoCodec,
        rid: impl Into<String>,
        data: impl Into<OutboundPayload>,
        duration_ms: u32,
    ) -> Self {
        Self {
            kind,
            data: data.into(),
            duration_ms,
            rtp_pts_90k: None,
            codec: Some(codec),
            rid: Some(rid.into()),
        }
    }

    pub fn video_with_rid_and_pts(
        kind: WebRtcMediaKind,
        codec: VideoCodec,
        rid: impl Into<String>,
        data: impl Into<OutboundPayload>,
        duration_ms: u32,
        rtp_pts_90k: u64,
    ) -> Self {
        Self {
            kind,
            data: data.into(),
            duration_ms,
            rtp_pts_90k: Some(rtp_pts_90k),
            codec: Some(codec),
            rid: Some(rid.into()),
        }
    }
}

/// Typed payload carried by [`WebRtcInboundSample`], making live media frames,
/// standby stream announcements, and stream-ended tombstones mutually exclusive at compile time.
#[derive(Debug, Clone)]
pub enum WebRtcInboundPayload {
    /// Live encoded media packet (Opus audio or VP8/VP9/H.264/AV1 video).
    Media {
        /// Optional RFC 8851/8853 Simulcast RTP Stream ID (`"q"`, `"h"`, `"f"`).
        rid: Option<String>,
        codec: String,
        data: Arc<[u8]>,
    },
    /// Stream availability announcement before media frames flow (e.g. off-page BBB 3.0 SFU
    /// webcams so Gallery/Filmstrip paging can expose every page without spawning idle decoders).
    Announced,
    /// Stream-ended tombstone so UI layers cleanly close decoders/audio players and remove tiles.
    Ended,
}

#[derive(Debug, Clone)]
pub struct WebRtcInboundSample {
    pub kind: WebRtcMediaKind,
    pub mid: String,
    /// Optional human-readable tile label (e.g. participant display name or `"Screen Share"`).
    pub label: Option<String>,
    pub payload: WebRtcInboundPayload,
}

impl WebRtcInboundSample {
    /// Constructs a live inbound media frame sample.
    pub fn media(
        kind: WebRtcMediaKind,
        mid: impl Into<String>,
        rid: Option<String>,
        codec: impl Into<String>,
        data: Arc<[u8]>,
        label: Option<String>,
    ) -> Self {
        Self {
            kind,
            mid: mid.into(),
            label,
            payload: WebRtcInboundPayload::Media {
                rid,
                codec: codec.into(),
                data,
            },
        }
    }

    /// Announces an available remote camera stream before media frames flow.
    pub fn video_announced(mid: impl Into<String>, label: impl Into<String>) -> Self {
        Self {
            kind: WebRtcMediaKind::Video,
            mid: mid.into(),
            label: Some(label.into()),
            payload: WebRtcInboundPayload::Announced,
        }
    }

    /// Creates a stream-ended tombstone sample so UI layers remove stale remote video tiles cleanly.
    pub fn video_ended(mid: impl Into<String>) -> Self {
        Self {
            kind: WebRtcMediaKind::Video,
            mid: mid.into(),
            label: None,
            payload: WebRtcInboundPayload::Ended,
        }
    }

    /// Creates a stream-ended tombstone sample so UI layers close departed remote audio players cleanly.
    pub fn audio_ended(mid: impl Into<String>) -> Self {
        Self {
            kind: WebRtcMediaKind::Audio,
            mid: mid.into(),
            label: None,
            payload: WebRtcInboundPayload::Ended,
        }
    }

    /// Returns `true` when this sample is a stream-ended tombstone.
    pub fn is_ended(&self) -> bool {
        matches!(self.payload, WebRtcInboundPayload::Ended)
    }

    /// Returns `true` when this sample is a standby stream availability announcement.
    pub fn is_video_announcement(&self) -> bool {
        matches!(self.payload, WebRtcInboundPayload::Announced)
    }

    /// Borrows `(codec, data, rid)` when this sample carries a live encoded media frame.
    pub fn as_media(&self) -> Option<InboundMediaRef<'_>> {
        match &self.payload {
            WebRtcInboundPayload::Media { rid, codec, data } => {
                Some((codec.as_str(), data, rid.as_deref()))
            }
            WebRtcInboundPayload::Announced | WebRtcInboundPayload::Ended => None,
        }
    }
}

/// Borrowed view of a live [`WebRtcInboundPayload::Media`] frame: `(codec, data, rid)`.
pub type InboundMediaRef<'a> = (&'a str, &'a Arc<[u8]>, Option<&'a str>);

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum WebRtcMediaKind {
    Audio,
    ScreenAudio,
    Video,
    ScreenVideo,
}

pub struct WebRtcPeer {
    rtc: Rtc,
    socket: UdpSocket,
    local_addr: SocketAddr,
    turn_relay: Option<TurnAllocation>,
    pending_offer: Option<SdpPendingOffer>,
    audio_mid: Option<Mid>,
    screen_audio_mid: Option<Mid>,
    video_mid: Option<Mid>,
    screen_video_mid: Option<Mid>,
    keyframe_flag: Arc<AtomicBool>,
    screen_keyframe_flag: Arc<AtomicBool>,
    bwe_enabled: bool,
    extended_vp8_descriptor: bool,
    quality: Arc<AdaptiveVideoQuality>,
    sfu_subscribed_mask: Option<Arc<AtomicU8>>,
    negotiated_video_codec: Arc<AtomicU8>,
    negotiated_codec_tx: tokio::sync::watch::Sender<VideoCodec>,
    negotiated_simulcast_tx: tokio::sync::watch::Sender<Vec<String>>,
    e2ee: Option<crate::e2ee::SharedFrameCryptor>,
    allow_non_sha256_dtls_fallback: bool,
}

enum WebRtcControl {
    AddRemoteCandidate(String),
    AcceptReoffer {
        offer_sdp: String,
        reply: oneshot::Sender<Result<String>>,
    },
    AddAudioTrack {
        stream_id: String,
        track_id: String,
        reply: oneshot::Sender<Result<(String, String)>>,
    },
    AddVideoTrack {
        stream_id: String,
        track_id: String,
        reply: oneshot::Sender<Result<(String, String)>>,
    },
    ApplyAnswer {
        answer_sdp: String,
        reply: oneshot::Sender<Result<()>>,
    },
    SetMediaDirection {
        mid: String,
        direction: WebRtcDirection,
        reply: oneshot::Sender<Result<String>>,
    },
    SetActiveVideoMid(String),
    RequestRemoteKeyframes,
    SendData {
        label: String,
        binary: bool,
        data: Vec<u8>,
    },
    /// Triggers `str0m` graceful teardown (`rtc.disconnect()`), draining queued RTCP BYE and
    /// DTLS `close_notify` UDP packets before exiting the pump loop.
    Disconnect {
        reply: oneshot::Sender<()>,
    },
}

pub struct WebRtcHandle {
    pub local_addr: SocketAddr,
    pub outbound_tx: mpsc::Sender<WebRtcOutboundSample>,
    pub inbound_rx: mpsc::Receiver<WebRtcInboundSample>,
    pub inbound_data_rx: mpsc::Receiver<WebRtcDataMessage>,
    control_tx: mpsc::Sender<WebRtcControl>,
    connected: Arc<AtomicBool>,
    ice_disconnected: Arc<AtomicBool>,
    started_at: Instant,
    last_rx_elapsed_ms: Arc<AtomicU64>,
    rx_samples: Arc<AtomicU64>,
    rx_audio_samples: Arc<AtomicU64>,
    rx_video_samples: Arc<AtomicU64>,
    tx_audio_samples: Arc<AtomicU64>,
    tx_screen_audio_samples: Arc<AtomicU64>,
    tx_video_samples: Arc<AtomicU64>,
    tx_screen_video_samples: Arc<AtomicU64>,
    tx_simulcast_by_rid: Arc<std::sync::Mutex<std::collections::HashMap<String, u64>>>,
    keyframe_requested: Arc<AtomicBool>,
    screen_keyframe_requested: Arc<AtomicBool>,
    quality: Arc<AdaptiveVideoQuality>,
    negotiated_video_codec: Arc<AtomicU8>,
    negotiated_codec_rx: tokio::sync::watch::Receiver<VideoCodec>,
    negotiated_simulcast_rx: tokio::sync::watch::Receiver<Vec<String>>,
    task: tokio::task::JoinHandle<()>,
}

impl WebRtcHandle {
    pub fn is_connected(&self) -> bool {
        self.connected.load(Ordering::Relaxed)
    }

    /// Returns `true` when ICE has transitioned to `Disconnected` (network blackout/path loss).
    pub fn is_ice_disconnected(&self) -> bool {
        self.ice_disconnected.load(Ordering::Relaxed)
    }

    pub fn ice_disconnected_flag(&self) -> Arc<AtomicBool> {
        Arc::clone(&self.ice_disconnected)
    }

    /// Milliseconds elapsed since the last inbound UDP/SRTP packet arrived (0 before first packet).
    pub fn idle_rx_ms(&self) -> u64 {
        let last = self.last_rx_elapsed_ms.load(Ordering::Relaxed);
        if last == 0 {
            return 0;
        }
        let now_ms = self.started_at.elapsed().as_millis() as u64;
        now_ms.saturating_sub(last)
    }

    /// Requests fresh keyframes (RTCP PLI) on all active remote video `mid`s to unfreeze stalled decoders.
    pub async fn request_remote_keyframes(&self) {
        let _ = self
            .control_tx
            .send(WebRtcControl::RequestRemoteKeyframes)
            .await;
    }

    pub fn rx_sample_count(&self) -> u64 {
        self.rx_samples.load(Ordering::Relaxed)
    }

    pub fn rx_audio_count(&self) -> u64 {
        self.rx_audio_samples.load(Ordering::Relaxed)
    }

    pub fn rx_video_count(&self) -> u64 {
        self.rx_video_samples.load(Ordering::Relaxed)
    }

    pub fn tx_audio_count(&self) -> u64 {
        self.tx_audio_samples.load(Ordering::Relaxed)
    }

    pub fn tx_screen_audio_count(&self) -> u64 {
        self.tx_screen_audio_samples.load(Ordering::Relaxed)
    }

    pub fn tx_video_count(&self) -> u64 {
        self.tx_video_samples.load(Ordering::Relaxed)
    }

    pub fn tx_video_counter(&self) -> Arc<AtomicU64> {
        Arc::clone(&self.tx_video_samples)
    }

    pub fn tx_screen_video_count(&self) -> u64 {
        self.tx_screen_video_samples.load(Ordering::Relaxed)
    }

    /// Returns transmitted video frame counts grouped by simulcast RID (`"q"`, `"h"`, `"f"`).
    pub fn tx_simulcast_counts(&self) -> std::collections::HashMap<String, u64> {
        self.tx_simulcast_by_rid
            .lock()
            .map(|m| m.clone())
            .unwrap_or_default()
    }

    pub fn connected_flag(&self) -> Arc<AtomicBool> {
        Arc::clone(&self.connected)
    }

    pub fn keyframe_flag(&self) -> Arc<AtomicBool> {
        Arc::clone(&self.keyframe_requested)
    }

    pub fn screen_keyframe_flag(&self) -> Arc<AtomicBool> {
        Arc::clone(&self.screen_keyframe_requested)
    }

    pub fn quality(&self) -> Arc<AdaptiveVideoQuality> {
        Arc::clone(&self.quality)
    }

    /// Returns the video codec negotiated via SDP with the remote peer/SFU (`H264`, `VP8`, `VP9`).
    pub fn negotiated_video_codec(&self) -> VideoCodec {
        VideoCodec::from_u8(self.negotiated_video_codec.load(Ordering::Relaxed))
    }

    /// Subscribes to live changes in the SDP-negotiated outbound video codec.
    pub fn subscribe_video_codec(&self) -> tokio::sync::watch::Receiver<VideoCodec> {
        self.negotiated_codec_rx.clone()
    }

    /// Returns the simulcast send RIDs accepted by the remote peer/SFU (empty if non-simulcast).
    pub fn negotiated_simulcast_rids(&self) -> Vec<String> {
        self.negotiated_simulcast_rx.borrow().clone()
    }

    /// Subscribes to live updates of SDP-negotiated outbound simulcast RIDs (`["q", "h", "f"]`).
    pub fn subscribe_simulcast_rids(&self) -> tokio::sync::watch::Receiver<Vec<String>> {
        self.negotiated_simulcast_rx.clone()
    }

    /// Feeds a Trickle ICE candidate (`candidate:...` or `a=candidate:...`) to the running peer.
    pub async fn add_remote_candidate(&self, candidate_sdp: impl Into<String>) -> Result<()> {
        self.control_tx
            .send(WebRtcControl::AddRemoteCandidate(candidate_sdp.into()))
            .await
            .map_err(|_| MediaError::Pipeline("WebRTC peer task is not running".into()))
    }

    /// Applies a mid-call SDP re-offer (e.g. LiveKit subscriber track addition) and returns the new SDP answer.
    pub async fn accept_reoffer(&self, offer_sdp: impl Into<String>) -> Result<String> {
        let (tx, rx) = oneshot::channel();
        self.control_tx
            .send(WebRtcControl::AcceptReoffer {
                offer_sdp: offer_sdp.into(),
                reply: tx,
            })
            .await
            .map_err(|_| MediaError::Pipeline("WebRTC peer task is not running".into()))?;
        rx.await.map_err(|_| {
            MediaError::Pipeline("WebRTC peer closed before answering re-offer".into())
        })?
    }

    /// Adds a new outbound `SendOnly` audio track on the existing connected PeerConnection
    /// (e.g. LiveKit `ScreenShareAudio` renegotiation without dropping ICE/DTLS or mic audio)
    /// and returns `(mid, offer_sdp)`. Follow up with [`Self::apply_reoffer_answer`].
    pub async fn add_audio_track(
        &self,
        stream_id: impl Into<String>,
        track_id: impl Into<String>,
    ) -> Result<(String, String)> {
        let (tx, rx) = oneshot::channel();
        self.control_tx
            .send(WebRtcControl::AddAudioTrack {
                stream_id: stream_id.into(),
                track_id: track_id.into(),
                reply: tx,
            })
            .await
            .map_err(|_| MediaError::Pipeline("WebRTC peer task is not running".into()))?;
        rx.await.map_err(|_| {
            MediaError::Pipeline("WebRTC peer closed before creating audio re-offer".into())
        })?
    }

    /// Adds a new outbound `SendOnly` video track on the existing connected PeerConnection
    /// (e.g. LiveKit ScreenShare renegotiation without dropping ICE/DTLS or audio) and returns
    /// `(mid, offer_sdp)`. Follow up with [`Self::apply_reoffer_answer`].
    pub async fn add_video_track(
        &self,
        stream_id: impl Into<String>,
        track_id: impl Into<String>,
    ) -> Result<(String, String)> {
        let (tx, rx) = oneshot::channel();
        self.control_tx
            .send(WebRtcControl::AddVideoTrack {
                stream_id: stream_id.into(),
                track_id: track_id.into(),
                reply: tx,
            })
            .await
            .map_err(|_| MediaError::Pipeline("WebRTC peer task is not running".into()))?;
        rx.await.map_err(|_| {
            MediaError::Pipeline("WebRTC peer closed before creating re-offer".into())
        })?
    }

    /// Applies the remote SDP answer to a mid-call offer created by [`Self::add_video_track`].
    pub async fn apply_reoffer_answer(&self, answer_sdp: impl Into<String>) -> Result<()> {
        let (tx, rx) = oneshot::channel();
        self.control_tx
            .send(WebRtcControl::ApplyAnswer {
                answer_sdp: answer_sdp.into(),
                reply: tx,
            })
            .await
            .map_err(|_| MediaError::Pipeline("WebRTC peer task is not running".into()))?;
        rx.await
            .map_err(|_| MediaError::Pipeline("WebRTC peer closed before applying answer".into()))?
    }

    /// Switches which outbound video `mid` receives frames pushed to [`Self::outbound_tx`].
    pub async fn set_active_video_mid(&self, mid: impl Into<String>) -> Result<()> {
        self.control_tx
            .send(WebRtcControl::SetActiveVideoMid(mid.into()))
            .await
            .map_err(|_| MediaError::Pipeline("WebRTC peer task is not running".into()))
    }

    /// Sends a WebRTC SCTP DataChannel message on `label` (queues until `ChannelOpen` if SCTP
    /// is still completing its handshake).
    pub async fn send_data(
        &self,
        label: impl Into<String>,
        binary: bool,
        data: Vec<u8>,
    ) -> Result<()> {
        self.control_tx
            .send(WebRtcControl::SendData {
                label: label.into(),
                binary,
                data,
            })
            .await
            .map_err(|_| MediaError::Pipeline("WebRTC peer task is not running".into()))
    }

    /// Updates an existing transceiver's SDP direction (e.g. toggling CMS Extended presentation
    /// between `RecvOnly` and `SendRecv`) and returns the new SDP re-offer. Follow up with
    /// [`Self::apply_reoffer_answer`].
    pub async fn set_media_direction(
        &self,
        mid: impl Into<String>,
        direction: WebRtcDirection,
    ) -> Result<String> {
        let (tx, rx) = oneshot::channel();
        self.control_tx
            .send(WebRtcControl::SetMediaDirection {
                mid: mid.into(),
                direction,
                reply: tx,
            })
            .await
            .map_err(|_| MediaError::Pipeline("WebRTC peer task is not running".into()))?;
        rx.await.map_err(|_| {
            MediaError::Pipeline("WebRTC peer closed before updating direction".into())
        })?
    }

    /// Gracefully shuts down the WebRTC peer by sending RTCP BYE and a DTLS `close_notify`
    /// alert (matching Chrome/BoringSSL teardown) before stopping the pump task.
    pub async fn stop_graceful(&self) {
        let (tx, rx) = oneshot::channel();
        if self
            .control_tx
            .try_send(WebRtcControl::Disconnect { reply: tx })
            .is_ok()
        {
            let _ = tokio::time::timeout(Duration::from_millis(80), rx).await;
        }
        self.task.abort();
    }

    pub fn stop(&self) {
        self.task.abort();
    }
}

impl Drop for WebRtcHandle {
    fn drop(&mut self) {
        self.task.abort();
    }
}

mod codec_plan;
mod peer;
mod peer_loop;
mod synthetic;
#[cfg(test)]
mod tests;

pub use codec_plan::{
    livekit_simulcast_codec_plan, offer_requests_local_video_send, resolve_answer_codec_policy,
    resolve_offer_codec_policy,
};
pub(crate) use peer::enlarge_udp_socket_buffers;
pub use peer::{
    effective_video_codec_policy_override, env_video_codec_policy, set_user_video_codec_policy,
    user_video_codec_policy,
};
#[cfg(test)]
pub(crate) use synthetic::packetize_vp8_extended;
pub use synthetic::{SyntheticWebRtcProducer, decode_opus_packets_rms, decode_video_frames_to_png};
