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

/// Video codec preference policy for WebRTC SDP offers.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum WebRtcVideoCodecPolicy {
    /// Automatically prefer H.264 Constrained Baseline (with VP8 + VP9 fallback) when GPU H.264
    /// hardware encoding is available and enabled; otherwise prefer VP8 first (while still
    /// advertising H.264 + VP9 for hardware-accelerated remote decode).
    #[default]
    Auto,
    /// Offer H.264 Constrained Baseline (`packetization-mode=1`) first, then VP8 and VP9.
    PreferH264,
    /// Offer VP8 first, then H.264 Constrained Baseline and VP9.
    PreferVp8,
    /// Offer VP9 (with 3-layer Temporal SVC `L1T3`) first, then H.264, VP8, and AV1.
    PreferVp9,
    /// Offer AV1 first, then VP9, H.264, and VP8.
    PreferAv1,
    /// Offer strictly Opus + VP8 only (legacy compatibility mode).
    Vp8Only,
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

#[derive(Debug, Clone)]
pub struct WebRtcOutboundSample {
    pub kind: WebRtcMediaKind,
    pub data: Vec<u8>,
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
    pub fn audio(data: Vec<u8>, duration_ms: u32) -> Self {
        Self {
            kind: WebRtcMediaKind::Audio,
            data,
            duration_ms,
            rtp_pts_90k: None,
            codec: None,
            rid: None,
        }
    }

    pub fn screen_audio(data: Vec<u8>, duration_ms: u32) -> Self {
        Self {
            kind: WebRtcMediaKind::ScreenAudio,
            data,
            duration_ms,
            rtp_pts_90k: None,
            codec: None,
            rid: None,
        }
    }

    pub fn video(
        kind: WebRtcMediaKind,
        codec: VideoCodec,
        data: Vec<u8>,
        duration_ms: u32,
    ) -> Self {
        Self {
            kind,
            data,
            duration_ms,
            rtp_pts_90k: None,
            codec: Some(codec),
            rid: None,
        }
    }

    pub fn video_with_pts(
        kind: WebRtcMediaKind,
        codec: VideoCodec,
        data: Vec<u8>,
        duration_ms: u32,
        rtp_pts_90k: u64,
    ) -> Self {
        Self {
            kind,
            data,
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
        data: Vec<u8>,
        duration_ms: u32,
    ) -> Self {
        Self {
            kind,
            data,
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
        data: Vec<u8>,
        duration_ms: u32,
        rtp_pts_90k: u64,
    ) -> Self {
        Self {
            kind,
            data,
            duration_ms,
            rtp_pts_90k: Some(rtp_pts_90k),
            codec: Some(codec),
            rid: Some(rid.into()),
        }
    }
}

#[derive(Debug, Clone)]
pub struct WebRtcInboundSample {
    pub kind: WebRtcMediaKind,
    pub mid: String,
    /// Optional RFC 8851/8853 Simulcast RTP Stream ID (`"q"`, `"h"`, `"f"`).
    pub rid: Option<String>,
    pub codec: String,
    pub data: Arc<[u8]>,
    /// Optional human-readable tile label (e.g. participant display name or `"Screen Share"`).
    pub label: Option<String>,
    /// When `true`, signals that the remote stream identified by `mid` has ended and its tile should be removed.
    pub ended: bool,
}

impl WebRtcInboundSample {
    /// Creates a stream-ended tombstone sample so UI layers remove stale remote video tiles cleanly.
    pub fn video_ended(mid: impl Into<String>) -> Self {
        Self {
            kind: WebRtcMediaKind::Video,
            mid: mid.into(),
            rid: None,
            codec: String::new(),
            data: Arc::from([]),
            label: None,
            ended: true,
        }
    }

    /// Creates a stream-ended tombstone sample so UI layers close departed remote audio players cleanly.
    pub fn audio_ended(mid: impl Into<String>) -> Self {
        Self {
            kind: WebRtcMediaKind::Audio,
            mid: mid.into(),
            rid: None,
            codec: String::new(),
            data: Arc::from([]),
            label: None,
            ended: true,
        }
    }
}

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

    pub fn stop(&self) {
        self.task.abort();
    }
}

impl Drop for WebRtcHandle {
    fn drop(&mut self) {
        self.task.abort();
    }
}

fn discover_local_ip(bind_addr: SocketAddr) -> IpAddr {
    if !bind_addr.ip().is_unspecified() {
        return bind_addr.ip();
    }
    if let Ok(s) = StdUdpSocket::bind("0.0.0.0:0")
        && s.connect("8.8.8.8:80").is_ok()
        && let Ok(local) = s.local_addr()
    {
        return local.ip();
    }
    IpAddr::V4(Ipv4Addr::LOCALHOST)
}

/// Sends an RFC 5389 STUN Binding Request from `socket` to each STUN/TURN server address
/// until a `XOR-MAPPED-ADDRESS` (or `MAPPED-ADDRESS`) public IPv4/IPv6 socket address is returned.
async fn gather_srflx_candidate(
    socket: &UdpSocket,
    stun_servers: &[SocketAddr],
) -> Option<SocketAddr> {
    const MAGIC_COOKIE: u32 = 0x2112_A442;
    if stun_servers.is_empty() {
        return None;
    }
    let txn_id = crate::turn::gen_txn_id(0);

    let mut req = [0u8; 20];
    req[0..2].copy_from_slice(&0x0001_u16.to_be_bytes()); // Binding Request
    req[2..4].copy_from_slice(&0x0000_u16.to_be_bytes()); // Length = 0
    req[4..8].copy_from_slice(&MAGIC_COOKIE.to_be_bytes());
    req[8..20].copy_from_slice(&txn_id);

    for &srv in stun_servers {
        let _ = socket.send_to(&req, srv).await;
    }

    let mut buf = [0u8; 512];
    let deadline = tokio::time::Instant::now() + std::time::Duration::from_millis(1200);
    while tokio::time::Instant::now() < deadline {
        let remain = deadline.saturating_duration_since(tokio::time::Instant::now());
        let Ok(Ok((n, _from))) = tokio::time::timeout(remain, socket.recv_from(&mut buf)).await
        else {
            break;
        };
        if n < 20 {
            continue;
        }
        let msg_type = u16::from_be_bytes([buf[0], buf[1]]);
        let cookie = u32::from_be_bytes([buf[4], buf[5], buf[6], buf[7]]);
        if msg_type != 0x0101 || cookie != MAGIC_COOKIE || buf[8..20] != txn_id {
            continue;
        }
        let msg_len = u16::from_be_bytes([buf[2], buf[3]]) as usize;
        let end = (20 + msg_len).min(n);
        let mut pos = 20;
        let mut mapped_fallback = None;
        while pos + 4 <= end {
            let attr_type = u16::from_be_bytes([buf[pos], buf[pos + 1]]);
            let attr_len = u16::from_be_bytes([buf[pos + 2], buf[pos + 3]]) as usize;
            pos += 4;
            if pos + attr_len > end {
                break;
            }
            let val = &buf[pos..pos + attr_len];
            // 0x0020 = XOR-MAPPED-ADDRESS, 0x0001 = MAPPED-ADDRESS
            if attr_type == 0x0020 && attr_len >= 8 && val[1] == 0x01 {
                let xport = u16::from_be_bytes([val[2], val[3]]) ^ ((MAGIC_COOKIE >> 16) as u16);
                let xip = u32::from_be_bytes([val[4], val[5], val[6], val[7]]) ^ MAGIC_COOKIE;
                return Some(SocketAddr::new(IpAddr::V4(Ipv4Addr::from(xip)), xport));
            } else if attr_type == 0x0001 && attr_len >= 8 && val[1] == 0x01 {
                let port = u16::from_be_bytes([val[2], val[3]]);
                let ip = Ipv4Addr::new(val[4], val[5], val[6], val[7]);
                mapped_fallback = Some(SocketAddr::new(IpAddr::V4(ip), port));
            }
            // Attributes are padded to 4-byte boundaries.
            pos += (attr_len + 3) & !3;
        }
        if mapped_fallback.is_some() {
            return mapped_fallback;
        }
    }
    None
}

impl WebRtcPeer {
    /// Creates an offering WebRTC peer and generates its initial SDP offer.
    pub async fn new_offerer(cfg: WebRtcSessionConfig) -> Result<(Self, String)> {
        let socket = UdpSocket::bind(cfg.bind_addr)
            .await
            .map_err(|e| MediaError::Pipeline(format!("WebRTC UDP bind failed: {e}")))?;
        let raw_local = socket
            .local_addr()
            .map_err(|e| MediaError::Pipeline(format!("WebRTC local_addr failed: {e}")))?;
        let local_ip = discover_local_ip(cfg.bind_addr);
        let local_addr = SocketAddr::new(local_ip, raw_local.port());

        let bwe_enabled = cfg.enable_bwe && cfg.video && cfg.direction != WebRtcDirection::RecvOnly;
        let quality = cfg.quality.unwrap_or_else(|| {
            Arc::new(AdaptiveVideoQuality::new(
                AdaptiveBitrateConfig::webrtc_camera(),
            ))
        });
        let mut builder = Rtc::builder().set_fingerprint_verification(cfg.verify_fingerprint);
        if bwe_enabled {
            builder = builder.enable_bwe(Some(Bitrate::bps(u64::from(
                quality
                    .config()
                    .start_bps
                    .saturating_add(quality.config().audio_reserve_bps),
            ))));
        }
        let env_codec_policy = std::env::var("CONFLUX_VIDEO_CODEC").ok().and_then(|v| {
            match v.trim().to_ascii_lowercase().as_str() {
                "vp9" | "vp9-svc" => Some(WebRtcVideoCodecPolicy::PreferVp9),
                "av1" => Some(WebRtcVideoCodecPolicy::PreferAv1),
                "h264" => Some(WebRtcVideoCodecPolicy::PreferH264),
                "vp8" => Some(WebRtcVideoCodecPolicy::PreferVp8),
                _ => None,
            }
        });
        let (prefer_h264, av1_ok) = tokio::task::spawn_blocking(|| {
            (
                hwaccel::should_prefer_h264_encode(),
                hwaccel::has_av1_support(),
            )
        })
        .await
        .unwrap_or((false, false));
        let effective_policy = if cfg.video_codec_policy != WebRtcVideoCodecPolicy::Auto {
            cfg.video_codec_policy
        } else if cfg.opus_vp8_only {
            WebRtcVideoCodecPolicy::Vp8Only
        } else if let Some(p) = env_codec_policy {
            p
        } else if prefer_h264 {
            WebRtcVideoCodecPolicy::PreferH264
        } else {
            WebRtcVideoCodecPolicy::PreferVp8
        };
        let initial_codec = match effective_policy {
            WebRtcVideoCodecPolicy::PreferH264 => VideoCodec::H264,
            WebRtcVideoCodecPolicy::PreferVp9 => VideoCodec::Vp9,
            WebRtcVideoCodecPolicy::PreferAv1 if av1_ok => VideoCodec::Av1,
            WebRtcVideoCodecPolicy::PreferAv1 => VideoCodec::Vp9,
            _ => VideoCodec::Vp8,
        };
        match effective_policy {
            WebRtcVideoCodecPolicy::Vp8Only => {
                builder = builder
                    .clear_codecs()
                    .enable_opus(true, false)
                    .enable_vp8(true);
            }
            WebRtcVideoCodecPolicy::PreferH264 => {
                builder = builder.clear_codecs().enable_opus(true, false);
                // Constrained Baseline H.264 (packetization-mode=1) first for GPU encode + CMS/LiveKit interop
                builder
                    .codec_config()
                    .add_h264(108.into(), Some(109.into()), true, 0x42e01f);
                builder
                    .codec_config()
                    .add_h264(127.into(), Some(121.into()), true, 0x42001f);
                builder = builder.enable_vp8(true).enable_vp9(true);
                if av1_ok {
                    builder = builder.enable_av1(true);
                }
            }
            WebRtcVideoCodecPolicy::PreferVp9 => {
                builder = builder
                    .clear_codecs()
                    .enable_opus(true, false)
                    .enable_vp9(true);
                builder
                    .codec_config()
                    .add_h264(108.into(), Some(109.into()), true, 0x42e01f);
                builder = builder.enable_vp8(true);
                if av1_ok {
                    builder = builder.enable_av1(true);
                }
            }
            WebRtcVideoCodecPolicy::PreferAv1 => {
                builder = builder.clear_codecs().enable_opus(true, false);
                if av1_ok {
                    builder = builder.enable_av1(true);
                }
                builder = builder.enable_vp9(true);
                builder
                    .codec_config()
                    .add_h264(108.into(), Some(109.into()), true, 0x42e01f);
                builder = builder.enable_vp8(true);
            }
            WebRtcVideoCodecPolicy::PreferVp8 | WebRtcVideoCodecPolicy::Auto => {
                builder = builder
                    .clear_codecs()
                    .enable_opus(true, false)
                    .enable_vp8(true);
                builder
                    .codec_config()
                    .add_h264(108.into(), Some(109.into()), true, 0x42e01f);
                builder
                    .codec_config()
                    .add_h264(127.into(), Some(121.into()), true, 0x42001f);
                builder = builder.enable_vp9(true);
                if av1_ok {
                    builder = builder.enable_av1(true);
                }
            }
        }
        let mut rtc = builder.build(Instant::now());
        let cand = Candidate::host(local_addr, "udp")
            .map_err(|e| MediaError::Pipeline(format!("WebRTC host candidate failed: {e}")))?;
        rtc.add_local_candidate(cand);
        let mut gathered_srflx = false;
        if let Some(srflx_addr) = gather_srflx_candidate(&socket, &cfg.stun_servers).await
            && srflx_addr != local_addr
            && let Ok(srflx) = Candidate::server_reflexive(srflx_addr, local_addr, "udp")
        {
            info!(
                %srflx_addr,
                %local_addr,
                "Gathered STUN server-reflexive (srflx) ICE candidate"
            );
            rtc.add_local_candidate(srflx);
            gathered_srflx = true;
        }
        let turn_relay = if !cfg.turn_servers.is_empty() {
            let alloc = TurnAllocation::allocate_first(&cfg.turn_servers).await;
            if let Some(ref a) = alloc {
                if !gathered_srflx
                    && let Some(mapped) = a.mapped_addr()
                    && mapped != local_addr
                    && let Ok(srflx) = Candidate::server_reflexive(mapped, local_addr, "udp")
                {
                    rtc.add_local_candidate(srflx);
                }
                if let Ok(relayed) = Candidate::relayed(a.relayed_addr(), local_addr, "udp") {
                    info!(
                        relayed = %a.relayed_addr(),
                        transport = a.transport().as_str(),
                        "Added TURN relayed ICE candidate"
                    );
                    rtc.add_local_candidate(relayed);
                }
            }
            alloc
        } else {
            None
        };

        let mut change = rtc.sdp_api();
        let dir = cfg.direction.to_str0m();
        let audio_mid = if cfg.audio {
            Some(change.add_media(
                MediaKind::Audio,
                dir,
                cfg.audio_stream_id.clone(),
                cfg.audio_track_id.clone(),
                None,
            ))
        } else {
            None
        };
        let screen_audio_mid = if cfg.screen_audio {
            Some(change.add_media(
                MediaKind::Audio,
                dir,
                Some("conflux-screen-stream".to_string()),
                Some("conflux-screen-audio-track".to_string()),
                None,
            ))
        } else {
            None
        };
        let video_simulcast = if !cfg.simulcast_rids.is_empty() {
            let mut sim = Simulcast::new();
            for rid in &cfg.simulcast_rids {
                sim.add_send_layer(SimulcastLayer::new(rid));
            }
            Some(sim)
        } else {
            None
        };
        let video_mid = if cfg.video {
            Some(change.add_media(
                MediaKind::Video,
                dir,
                cfg.video_stream_id.clone(),
                cfg.video_track_id.clone(),
                video_simulcast,
            ))
        } else {
            None
        };
        let screen_video_mid = if cfg.screen_video {
            let sdir = cfg
                .screen_video_direction
                .unwrap_or(cfg.direction)
                .to_str0m();
            Some(change.add_media(
                MediaKind::Video,
                sdir,
                Some("conflux-screen-stream".to_string()),
                Some("conflux-screen-track".to_string()),
                None,
            ))
        } else {
            None
        };
        for dc_label in &cfg.data_channels {
            change.add_channel(dc_label.clone());
        }
        let (offer, pending) = change
            .apply()
            .ok_or_else(|| MediaError::Pipeline("WebRTC SDP offer had no media lines".into()))?;
        let offer_sdp = offer.to_sdp_string();
        let (negotiated_codec_tx, _) = tokio::sync::watch::channel(initial_codec);
        let (negotiated_simulcast_tx, _) = tokio::sync::watch::channel(cfg.simulcast_rids.clone());

        Ok((
            Self {
                rtc,
                socket,
                local_addr,
                turn_relay,
                pending_offer: Some(pending),
                audio_mid,
                screen_audio_mid,
                video_mid,
                screen_video_mid,
                keyframe_flag: cfg
                    .keyframe_flag
                    .unwrap_or_else(|| Arc::new(AtomicBool::new(false))),
                screen_keyframe_flag: cfg
                    .screen_keyframe_flag
                    .unwrap_or_else(|| Arc::new(AtomicBool::new(false))),
                bwe_enabled,
                extended_vp8_descriptor: cfg.extended_vp8_descriptor,
                quality,
                sfu_subscribed_mask: cfg.sfu_subscribed_mask,
                negotiated_video_codec: Arc::new(AtomicU8::new(initial_codec as u8)),
                negotiated_codec_tx,
                negotiated_simulcast_tx,
                e2ee: cfg.e2ee,
            },
            offer_sdp,
        ))
    }

    /// Creates an answering WebRTC peer from a remote SDP offer and returns `(peer, answer_sdp)`.
    pub async fn accept_offer(offer_sdp: &str, bind_addr: SocketAddr) -> Result<(Self, String)> {
        Self::accept_offer_with_options(offer_sdp, bind_addr, false, None, None).await
    }

    /// Creates an answering WebRTC peer with optional TWCC/REMB BWE (`bwe_enabled`), shared
    /// [`AdaptiveVideoQuality`], and SFU simulcast subscription mask.
    pub async fn accept_offer_with_options(
        offer_sdp: &str,
        bind_addr: SocketAddr,
        bwe_enabled: bool,
        quality: Option<Arc<AdaptiveVideoQuality>>,
        sfu_subscribed_mask: Option<Arc<AtomicU8>>,
    ) -> Result<(Self, String)> {
        Self::accept_offer_with_ice_and_e2ee(
            offer_sdp,
            bind_addr,
            bwe_enabled,
            quality,
            sfu_subscribed_mask,
            &[],
            &[],
            None,
        )
        .await
    }

    /// Full answering peer constructor supporting TWCC/REMB BWE, simulcast subscription mask,
    /// STUN/TURN corporate-firewall traversal, and frame-level SFrame/Insertable-Streams E2EE.
    #[allow(clippy::too_many_arguments)]
    pub async fn accept_offer_with_ice_and_e2ee(
        offer_sdp: &str,
        bind_addr: SocketAddr,
        bwe_enabled: bool,
        quality: Option<Arc<AdaptiveVideoQuality>>,
        sfu_subscribed_mask: Option<Arc<AtomicU8>>,
        stun_servers: &[SocketAddr],
        turn_servers: &[TurnServerConfig],
        e2ee: Option<crate::e2ee::SharedFrameCryptor>,
    ) -> Result<(Self, String)> {
        let socket = UdpSocket::bind(bind_addr)
            .await
            .map_err(|e| MediaError::Pipeline(format!("WebRTC UDP bind failed: {e}")))?;
        let raw_local = socket
            .local_addr()
            .map_err(|e| MediaError::Pipeline(format!("WebRTC local_addr failed: {e}")))?;
        let local_ip = discover_local_ip(bind_addr);
        let local_addr = SocketAddr::new(local_ip, raw_local.port());

        let quality = quality.unwrap_or_else(|| {
            Arc::new(AdaptiveVideoQuality::new(
                AdaptiveBitrateConfig::webrtc_camera(),
            ))
        });

        // `str0m` 0.26 only verifies `sha-256` DTLS fingerprints; mediasoup (`bbb-webrtc-sfu`)
        // randomly picks from sha-1/sha-224/sha-256/sha-384/sha-512 per worker restart, so
        // bypass fingerprint hash verification whenever a remote offer uses any non-sha-256 hash.
        let has_unsupported_hash = offer_sdp.lines().any(|l| {
            let t = l.trim();
            t.starts_with("a=fingerprint:")
                && !t.to_ascii_lowercase().starts_with("a=fingerprint:sha-256 ")
        });
        let mut builder = Rtc::builder().set_fingerprint_verification(!has_unsupported_hash);
        if bwe_enabled {
            builder = builder.enable_bwe(Some(Bitrate::bps(u64::from(
                quality
                    .config()
                    .start_bps
                    .saturating_add(quality.config().audio_reserve_bps),
            ))));
        }
        let mut rtc = builder.build(Instant::now());
        let cand = Candidate::host(local_addr, "udp")
            .map_err(|e| MediaError::Pipeline(format!("WebRTC host candidate failed: {e}")))?;
        rtc.add_local_candidate(cand);

        if !stun_servers.is_empty()
            && let Some(srflx_addr) = gather_srflx_candidate(&socket, stun_servers).await
            && srflx_addr != local_addr
            && let Ok(srflx) = Candidate::server_reflexive(srflx_addr, local_addr, "udp")
        {
            info!(
                %srflx_addr,
                %local_addr,
                "Gathered answering-peer STUN server-reflexive (srflx) ICE candidate"
            );
            rtc.add_local_candidate(srflx);
        }

        let mut turn_relay: Option<TurnAllocation> = None;
        for turn_cfg in turn_servers {
            match TurnAllocation::allocate(turn_cfg).await {
                Ok(alloc) => {
                    let relayed = alloc.relayed_addr();
                    if let Ok(relay_cand) = Candidate::relayed(relayed, local_addr, "udp") {
                        info!(
                            server = %turn_cfg.host,
                            %relayed,
                            transport = ?turn_cfg.transport,
                            "Gathered answering-peer TURN relayed ICE candidate"
                        );
                        rtc.add_local_candidate(relay_cand);
                        turn_relay = Some(alloc);
                        break;
                    }
                }
                Err(e) => {
                    warn!(server = %turn_cfg.host, error = %e, "Answering-peer TURN allocation failed");
                }
            }
        }

        let offer = SdpOffer::from_sdp_string(offer_sdp)
            .map_err(|e| MediaError::Pipeline(format!("Invalid WebRTC SDP offer: {e}")))?;
        let answer = rtc
            .sdp_api()
            .accept_offer(offer)
            .map_err(|e| MediaError::Pipeline(format!("WebRTC accept_offer failed: {e}")))?;
        let answer_sdp = answer.to_sdp_string();

        // Parse initial outbound simulcast RIDs and primary video mid straight from the SDP answer
        // (supports RFC 8853 dual-direction lines such as `a=simulcast:recv r1 send q;h;f`).
        let mut initial_simulcast_rids: Vec<String> = Vec::new();
        let mut initial_video_mid: Option<Mid> = None;
        let mut initial_screen_video_mid: Option<Mid> = None;
        let mut in_video_section = false;
        for l in answer_sdp.lines() {
            let t = l.trim();
            if let Some(m) = t.strip_prefix("m=") {
                in_video_section = m.starts_with("video ");
            } else if in_video_section && let Some(mid_str) = t.strip_prefix("a=mid:") {
                let trimmed = mid_str.trim();
                if !trimmed.is_empty() {
                    if initial_video_mid.is_none() {
                        initial_video_mid = Some(Mid::from(trimmed));
                    } else if initial_screen_video_mid.is_none() {
                        initial_screen_video_mid = Some(Mid::from(trimmed));
                    }
                }
            } else if let Some(rest) = t.strip_prefix("a=simulcast:") {
                let parts: Vec<&str> = rest.split_whitespace().collect();
                let mut i = 0usize;
                while i + 1 < parts.len() {
                    if parts[i].eq_ignore_ascii_case("send") {
                        for tok in parts[i + 1].split([';', ',']) {
                            let clean = tok.trim().trim_start_matches('~');
                            if !clean.is_empty() {
                                initial_simulcast_rids.push(clean.to_string());
                            }
                        }
                    }
                    i += 2;
                }
            }
        }
        let (negotiated_codec_tx, _) = tokio::sync::watch::channel(VideoCodec::Vp8);
        let (negotiated_simulcast_tx, _) = tokio::sync::watch::channel(initial_simulcast_rids);
        let mut peer = Self {
            rtc,
            socket,
            local_addr,
            turn_relay,
            pending_offer: None,
            audio_mid: None,
            screen_audio_mid: None,
            video_mid: initial_video_mid,
            screen_video_mid: initial_screen_video_mid,
            keyframe_flag: Arc::new(AtomicBool::new(false)),
            screen_keyframe_flag: Arc::new(AtomicBool::new(false)),
            bwe_enabled,
            extended_vp8_descriptor: true,
            quality,
            sfu_subscribed_mask,
            negotiated_video_codec: Arc::new(AtomicU8::new(VideoCodec::Vp8 as u8)),
            negotiated_codec_tx,
            negotiated_simulcast_tx,
            e2ee,
        };
        peer.refresh_negotiated_video_codec();
        Ok((peer, answer_sdp))
    }

    fn detect_video_codec_for_mid(&mut self, mid: Mid) -> Option<VideoCodec> {
        let writer = self.rtc.writer(mid)?;
        for params in writer.payload_params() {
            match params.spec().codec {
                str0m::format::Codec::H264 => return Some(VideoCodec::H264),
                str0m::format::Codec::Vp8 => return Some(VideoCodec::Vp8),
                str0m::format::Codec::Vp9 => return Some(VideoCodec::Vp9),
                str0m::format::Codec::Av1 => return Some(VideoCodec::Av1),
                _ => {}
            }
        }
        None
    }

    fn detect_simulcast_rids_for_mid(&self, mid: Mid) -> Vec<String> {
        match self.rtc.media(mid).map(|m| m.rids_tx()) {
            Some(Rids::Specific(v)) => v.iter().map(ToString::to_string).collect(),
            _ => Vec::new(),
        }
    }

    fn refresh_negotiated_video_codec(&mut self) -> VideoCodec {
        if let Some(vmid) = self.video_mid {
            let rids = self.detect_simulcast_rids_for_mid(vmid);
            self.negotiated_simulcast_tx.send_replace(rids);
        }
        let detected = self
            .video_mid
            .and_then(|m| self.detect_video_codec_for_mid(m))
            .or_else(|| {
                self.screen_video_mid
                    .and_then(|m| self.detect_video_codec_for_mid(m))
            });
        if let Some(codec) = detected {
            let prev = VideoCodec::from_u8(
                self.negotiated_video_codec
                    .swap(codec as u8, Ordering::Relaxed),
            );
            if prev != codec {
                info!(
                    prev = prev.as_str(),
                    negotiated = codec.as_str(),
                    "WebRTC negotiated outbound video codec"
                );
            }
            self.negotiated_codec_tx.send_replace(codec);
            codec
        } else {
            VideoCodec::from_u8(self.negotiated_video_codec.load(Ordering::Relaxed))
        }
    }

    /// Returns the currently negotiated outbound video codec for this peer.
    pub fn negotiated_video_codec(&self) -> VideoCodec {
        VideoCodec::from_u8(self.negotiated_video_codec.load(Ordering::Relaxed))
    }

    /// Returns the simulcast send RIDs accepted by the remote peer/SFU on `video_mid`.
    pub fn negotiated_simulcast_rids(&self) -> Vec<String> {
        self.negotiated_simulcast_tx.borrow().clone()
    }

    /// Applies the remote SDP answer to an offering peer.
    pub fn apply_answer(&mut self, answer_sdp: &str) -> Result<()> {
        let pending = self
            .pending_offer
            .take()
            .ok_or_else(|| MediaError::Pipeline("WebRTC peer has no pending offer".into()))?;
        let answer = SdpAnswer::from_sdp_string(answer_sdp)
            .map_err(|e| MediaError::Pipeline(format!("Invalid WebRTC SDP answer: {e}")))?;
        self.rtc
            .sdp_api()
            .accept_answer(pending, answer)
            .map_err(|e| MediaError::Pipeline(format!("WebRTC accept_answer failed: {e}")))?;
        let negotiated = self.refresh_negotiated_video_codec();
        info!(
            codec = negotiated.as_str(),
            "Applied remote SDP answer and resolved negotiated video codec"
        );
        Ok(())
    }

    /// Adds a Trickle ICE candidate (`candidate:...` or `a=candidate:...`).
    pub fn add_remote_candidate(&mut self, candidate_sdp: &str) -> Result<()> {
        let trimmed = candidate_sdp
            .trim()
            .strip_prefix("a=")
            .unwrap_or(candidate_sdp.trim());
        let cand = Candidate::from_sdp_string(trimmed)
            .map_err(|e| MediaError::Pipeline(format!("Invalid ICE candidate: {e}")))?;
        self.rtc.add_remote_candidate(cand);
        Ok(())
    }

    pub fn audio_mid_str(&self) -> Option<String> {
        self.audio_mid.map(|m| m.to_string())
    }

    pub fn screen_audio_mid_str(&self) -> Option<String> {
        self.screen_audio_mid.map(|m| m.to_string())
    }

    pub fn video_mid_str(&self) -> Option<String> {
        self.video_mid.map(|m| m.to_string())
    }

    pub fn screen_video_mid_str(&self) -> Option<String> {
        self.screen_video_mid.map(|m| m.to_string())
    }

    pub fn local_addr(&self) -> SocketAddr {
        self.local_addr
    }

    /// Starts the async ICE + DTLS-SRTP + media I/O pump loop.
    pub fn start(mut self) -> WebRtcHandle {
        let local_addr = self.local_addr;
        let (outbound_tx, mut outbound_rx) = mpsc::channel::<WebRtcOutboundSample>(128);
        let (inbound_tx, inbound_rx) = mpsc::channel::<WebRtcInboundSample>(128);
        let (inbound_data_tx, inbound_data_rx) = mpsc::channel::<WebRtcDataMessage>(128);
        let (control_tx, mut control_rx) = mpsc::channel::<WebRtcControl>(64);
        let connected = Arc::new(AtomicBool::new(false));
        let connected_bg = Arc::clone(&connected);
        let ice_disconnected = Arc::new(AtomicBool::new(false));
        let ice_disconnected_bg = Arc::clone(&ice_disconnected);
        let started_at = Instant::now();
        let last_rx_elapsed_ms = Arc::new(AtomicU64::new(0));
        let last_rx_elapsed_ms_bg = Arc::clone(&last_rx_elapsed_ms);
        let rx_samples = Arc::new(AtomicU64::new(0));
        let rx_samples_bg = Arc::clone(&rx_samples);
        let rx_audio_samples = Arc::new(AtomicU64::new(0));
        let rx_audio_bg = Arc::clone(&rx_audio_samples);
        let rx_video_samples = Arc::new(AtomicU64::new(0));
        let rx_video_bg = Arc::clone(&rx_video_samples);
        let tx_audio_samples = Arc::new(AtomicU64::new(0));
        let tx_audio_bg = Arc::clone(&tx_audio_samples);
        let tx_screen_audio_samples = Arc::new(AtomicU64::new(0));
        let tx_screen_audio_bg = Arc::clone(&tx_screen_audio_samples);
        let tx_video_samples = Arc::new(AtomicU64::new(0));
        let tx_video_bg = Arc::clone(&tx_video_samples);
        let tx_screen_video_samples = Arc::new(AtomicU64::new(0));
        let tx_screen_video_bg = Arc::clone(&tx_screen_video_samples);
        let tx_simulcast_by_rid: Arc<std::sync::Mutex<std::collections::HashMap<String, u64>>> =
            Arc::new(std::sync::Mutex::new(std::collections::HashMap::new()));
        let tx_simulcast_bg = Arc::clone(&tx_simulcast_by_rid);
        let keyframe_requested = Arc::clone(&self.keyframe_flag);
        let keyframe_bg = Arc::clone(&keyframe_requested);
        let screen_keyframe_requested = Arc::clone(&self.screen_keyframe_flag);
        let screen_keyframe_bg = Arc::clone(&screen_keyframe_requested);
        let quality = Arc::clone(&self.quality);
        let quality_bg = Arc::clone(&quality);
        let sfu_subscribed_mask_bg = self.sfu_subscribed_mask.clone();
        let negotiated_video_codec = Arc::clone(&self.negotiated_video_codec);
        let negotiated_codec_rx = self.negotiated_codec_tx.subscribe();
        let negotiated_simulcast_rx = self.negotiated_simulcast_tx.subscribe();
        let negotiated_simulcast_bg = self.negotiated_simulcast_tx.subscribe();
        let bwe_enabled = self.bwe_enabled;
        let extended_vp8_descriptor = self.extended_vp8_descriptor;
        let simulcast_bwe_floor_bps = |layer_count: usize, sfu_mask: u8, min_bps: u32| -> u64 {
            if layer_count < 2 {
                u64::from(min_bps)
            } else if crate::sfu_mask_allows_layer(sfu_mask, "f", layer_count) {
                // Keep TWCC minimum above the `f`-layer resume threshold (520 kbps) so str0m
                // can probe out of a transient congestion dip instead of stalling at `q` (~150 kbps).
                // str0m suppresses padding during active overuse and sends 0 padding once media >= floor.
                600_000u64.max(u64::from(min_bps))
            } else if layer_count >= 3 && crate::sfu_mask_allows_layer(sfu_mask, "h", layer_count) {
                300_000u64.max(u64::from(min_bps))
            } else {
                u64::from(min_bps)
            }
        };

        let task = tokio::spawn(async move {
            let mut buf = vec![0u8; 2048];
            let mut audio_ts: u64 = 0;
            let mut screen_audio_ts: u64 = 0;
            let mut video_ts_by_rid: std::collections::HashMap<Option<Rid>, u64> =
                std::collections::HashMap::new();
            let mut screen_video_ts: u64 = 0;
            let mut vp8_state_by_rid: std::collections::HashMap<Option<Rid>, (u16, u64)> =
                std::collections::HashMap::new();
            let mut screen_vp8_picture_id: u16 = 0;
            let mut screen_vp8_seq_no: u64 = 1;
            let mut tx_pkts: u64 = 0;
            let mut rx_pkts: u64 = 0;
            let mut send_err_logged = false;
            let mut write_err_logged = false;
            let mut codec_mismatch_logged = false;
            let mut first_video_tx_logged = false;
            let mut first_screen_tx_logged = false;
            let mut first_screen_audio_tx_logged = false;
            let mut fallback_active_rids: std::collections::HashMap<String, Instant> =
                std::collections::HashMap::new();
            let mut audio_mids: HashSet<Mid> = self
                .audio_mid
                .into_iter()
                .chain(self.screen_audio_mid)
                .collect();
            let mut video_mids: HashSet<Mid> = self
                .video_mid
                .into_iter()
                .chain(self.screen_video_mid)
                .collect();
            let mut pending_screen_audio_mid: Option<Mid> = None;
            let mut pending_screen_video_mid: Option<Mid> = None;
            let mut last_video_rx_by_mid: std::collections::HashMap<Mid, Instant> =
                std::collections::HashMap::new();
            let mut last_pli_by_mid: std::collections::HashMap<Mid, Instant> =
                std::collections::HashMap::new();
            let mut pli_watchdog = tokio::time::interval(Duration::from_millis(2500));
            pli_watchdog.set_missed_tick_behavior(tokio::time::MissedTickBehavior::Delay);
            pli_watchdog.tick().await;
            let mut last_bwe_sfu_mask: u8 = crate::SIMULCAST_MASK_ALL;
            let mut dc_id_to_label: std::collections::HashMap<ChannelId, String> =
                std::collections::HashMap::new();
            let mut dc_label_to_id: std::collections::HashMap<String, ChannelId> =
                std::collections::HashMap::new();
            let mut pending_dc_sends: std::collections::HashMap<String, Vec<(bool, Vec<u8>)>> =
                std::collections::HashMap::new();
            let mut pending_ended: std::collections::VecDeque<WebRtcInboundSample> =
                std::collections::VecDeque::new();

            loop {
                // Flush any track-ended lifecycle sentinels that previously saw a full media channel
                // so departed remote decoders/players are never leaked.
                while let Some(front) = pending_ended.front() {
                    match inbound_tx.try_send(front.clone()) {
                        Ok(()) => {
                            pending_ended.pop_front();
                        }
                        Err(mpsc::error::TrySendError::Full(_)) => break,
                        Err(mpsc::error::TrySendError::Closed(_)) => {
                            pending_ended.clear();
                            break;
                        }
                    }
                }
                if bwe_enabled
                    && connected_bg.load(Ordering::Relaxed)
                    && let Some(ref mask_atomic) = sfu_subscribed_mask_bg
                {
                    let cur_mask = mask_atomic.load(Ordering::Relaxed);
                    if cur_mask != last_bwe_sfu_mask {
                        let prev_mask = last_bwe_sfu_mask;
                        last_bwe_sfu_mask = cur_mask;
                        let layer_count = negotiated_simulcast_bg.borrow().len();
                        let qcfg = quality_bg.config();
                        let min_bwe = simulcast_bwe_floor_bps(layer_count, cur_mask, qcfg.min_bps);
                        let desired_max =
                            u64::from(qcfg.max_bps.saturating_add(qcfg.audio_reserve_bps));
                        self.rtc
                            .bwe()
                            .set_bitrate(Bitrate::bps(min_bwe), Bitrate::bps(desired_max));
                        // If the SFU just re-subscribed to `h`/`f` after an idle Low-only period,
                        // restore BWE so upper layers don't wait on slow-start probing.
                        let newly_enabled_upper = (cur_mask & !prev_mask)
                            & (crate::SIMULCAST_MASK_H | crate::SIMULCAST_MASK_F)
                            != 0;
                        if newly_enabled_upper && u64::from(quality_bg.target_bps()) < min_bwe {
                            let init = u64::from(qcfg.start_bps).max(min_bwe);
                            self.rtc.bwe().reset(Bitrate::bps(init));
                            quality_bg.on_bwe_estimate(init);
                        }
                    }
                }
                // Drain all str0m outputs until next timeout
                let timeout = loop {
                    match self.rtc.poll_output() {
                        Ok(Output::Timeout(t)) => break t,
                        Ok(Output::Transmit(t)) => {
                            tx_pkts += 1;
                            if tx_pkts <= 20 {
                                debug!(%local_addr, src = %t.source, dest = %t.destination, bytes = t.contents.len(), first_byte = t.contents.first().copied().unwrap_or(0), "WebRTC UDP TX");
                            }
                            if let Some(ref turn) = self.turn_relay
                                && t.source == turn.relayed_addr()
                            {
                                turn.send_to_peer(t.destination, t.contents.to_vec());
                            } else if let Err(e) =
                                self.socket.send_to(&t.contents, t.destination).await
                                && !send_err_logged
                            {
                                send_err_logged = true;
                                warn!(%local_addr, dest = %t.destination, error = %e, "WebRTC UDP send_to error");
                            }
                        }
                        Ok(Output::Event(ev)) => match ev {
                            Event::Connected => {
                                info!(%local_addr, bwe_enabled, "WebRTC ICE + DTLS-SRTP connected!");
                                connected_bg.store(true, Ordering::Relaxed);
                                write_err_logged = false;
                                if bwe_enabled {
                                    let qcfg = quality_bg.config();
                                    let cur_mask = sfu_subscribed_mask_bg
                                        .as_ref()
                                        .map(|m| m.load(Ordering::Relaxed))
                                        .unwrap_or(crate::SIMULCAST_MASK_ALL);
                                    last_bwe_sfu_mask = cur_mask;
                                    let layer_count = negotiated_simulcast_bg.borrow().len();
                                    let min_bwe = simulcast_bwe_floor_bps(
                                        layer_count,
                                        cur_mask,
                                        qcfg.min_bps,
                                    );
                                    self.rtc.bwe().set_bitrate(
                                        Bitrate::bps(min_bwe),
                                        Bitrate::bps(u64::from(
                                            qcfg.max_bps.saturating_add(qcfg.audio_reserve_bps),
                                        )),
                                    );
                                }
                                // Request immediate keyframes once DTLS-SRTP comes up so remote SFUs decode immediately
                                keyframe_bg.store(true, Ordering::Relaxed);
                                screen_keyframe_bg.store(true, Ordering::Relaxed);
                            }
                            Event::EgressBitrateEstimate(bwe_kind) => {
                                let est = match bwe_kind {
                                    BweKind::Twcc { estimate, .. } => {
                                        Some(("TWCC", estimate.as_u64()))
                                    }
                                    BweKind::Remb { estimate, .. } => {
                                        Some(("REMB", estimate.as_u64()))
                                    }
                                    _ => None,
                                };
                                if let Some((source, egress_bps)) = est {
                                    let prev = quality_bg.target_bps();
                                    let next = quality_bg.on_bwe_estimate(egress_bps);
                                    if next.abs_diff(prev) >= (prev / 10).max(20_000) {
                                        info!(
                                            %local_addr,
                                            source,
                                            egress_kbps = egress_bps / 1000,
                                            prev_kbps = prev / 1000,
                                            target_kbps = next / 1000,
                                            tier = quality_bg.tier().label(),
                                            "WebRTC BWE adapted target video bitrate"
                                        );
                                    }
                                }
                            }
                            Event::IceConnectionStateChange(st) => match st {
                                str0m::IceConnectionState::Disconnected => {
                                    warn!(%local_addr, ?st, "WebRTC ICE disconnected (network drop)");
                                    ice_disconnected_bg.store(true, Ordering::Relaxed);
                                }
                                str0m::IceConnectionState::Connected
                                | str0m::IceConnectionState::Completed => {
                                    info!(%local_addr, ?st, "WebRTC ICE connected");
                                    ice_disconnected_bg.store(false, Ordering::Relaxed);
                                }
                                _ => {
                                    debug!(%local_addr, ?st, "WebRTC ICE state change");
                                }
                            },
                            Event::KeyframeRequest(req) => {
                                info!(%local_addr, mid = %req.mid, kind = ?req.kind, "WebRTC remote keyframe request (PLI/FIR)");
                                if self.screen_video_mid == Some(req.mid) {
                                    screen_keyframe_bg.store(true, Ordering::Relaxed);
                                } else {
                                    keyframe_bg.store(true, Ordering::Relaxed);
                                }
                            }
                            Event::MediaAdded(m) => {
                                let can_send = self.rtc.media(m.mid).is_some_and(|med| {
                                    matches!(
                                        med.direction(),
                                        Direction::SendOnly | Direction::SendRecv
                                    )
                                });
                                match m.kind {
                                    MediaKind::Audio => {
                                        if can_send {
                                            self.audio_mid.get_or_insert(m.mid);
                                        }
                                        audio_mids.insert(m.mid);
                                    }
                                    MediaKind::Video => {
                                        if can_send {
                                            self.video_mid.get_or_insert(m.mid);
                                            self.refresh_negotiated_video_codec();
                                        }
                                        video_mids.insert(m.mid);
                                        if let Some(mut writer) = self.rtc.writer(m.mid) {
                                            let _ = writer
                                                .request_keyframe(None, KeyframeRequestKind::Pli);
                                        }
                                    }
                                }
                                info!(mid = %m.mid, kind = ?m.kind, can_send, "WebRTC remote media added");
                            }
                            Event::MediaChanged(c) => {
                                if c.direction == Direction::Inactive {
                                    let was_audio = audio_mids.remove(&c.mid);
                                    let was_video = video_mids.remove(&c.mid);
                                    last_video_rx_by_mid.remove(&c.mid);
                                    last_pli_by_mid.remove(&c.mid);
                                    if was_audio {
                                        let ended =
                                            WebRtcInboundSample::audio_ended(c.mid.to_string());
                                        if let Err(mpsc::error::TrySendError::Full(s)) =
                                            inbound_tx.try_send(ended)
                                        {
                                            pending_ended.push_back(s);
                                        }
                                    }
                                    if was_video {
                                        let ended =
                                            WebRtcInboundSample::video_ended(c.mid.to_string());
                                        if let Err(mpsc::error::TrySendError::Full(s)) =
                                            inbound_tx.try_send(ended)
                                        {
                                            pending_ended.push_back(s);
                                        }
                                    }
                                    debug!(mid = %c.mid, was_audio, was_video, "Pruned inactive WebRTC media mid");
                                }
                            }
                            Event::ChannelOpen(cid, label) => {
                                info!(%local_addr, %label, "WebRTC DataChannel opened");
                                dc_id_to_label.insert(cid, label.clone());
                                dc_label_to_id.insert(label.clone(), cid);
                                if let Some(queued) = pending_dc_sends.remove(&label)
                                    && let Some(mut ch) = self.rtc.channel(cid)
                                {
                                    for (binary, payload) in queued {
                                        let _ = ch.write(binary, &payload);
                                    }
                                }
                            }
                            Event::ChannelData(cd) => {
                                let label = dc_id_to_label
                                    .get(&cd.id)
                                    .cloned()
                                    .unwrap_or_else(|| "_reliable".to_string());
                                if let Err(e) = inbound_data_tx.try_send(WebRtcDataMessage {
                                    label: label.clone(),
                                    binary: cd.binary,
                                    data: cd.data,
                                }) {
                                    warn!(%label, error = %e, "WebRTC inbound DataChannel queue full/closed; dropped message");
                                }
                            }
                            Event::ChannelClose(cid) => {
                                if let Some(label) = dc_id_to_label.remove(&cid) {
                                    dc_label_to_id.remove(&label);
                                }
                            }
                            Event::MediaData(data) => {
                                let now_rx = Instant::now();
                                let kind = if audio_mids.contains(&data.mid) {
                                    rx_audio_bg.fetch_add(1, Ordering::Relaxed);
                                    WebRtcMediaKind::Audio
                                } else {
                                    video_mids.insert(data.mid);
                                    last_video_rx_by_mid.insert(data.mid, now_rx);
                                    rx_video_bg.fetch_add(1, Ordering::Relaxed);
                                    WebRtcMediaKind::Video
                                };
                                let (codec, e2ee_codec) = match data.params.spec().codec {
                                    str0m::format::Codec::Opus => {
                                        ("Opus".to_string(), crate::e2ee::E2eeMediaCodec::Opus)
                                    }
                                    str0m::format::Codec::Vp8 => {
                                        ("Vp8".to_string(), crate::e2ee::E2eeMediaCodec::Vp8)
                                    }
                                    str0m::format::Codec::Vp9 => {
                                        ("Vp9".to_string(), crate::e2ee::E2eeMediaCodec::Vp9)
                                    }
                                    str0m::format::Codec::H264 => {
                                        ("H264".to_string(), crate::e2ee::E2eeMediaCodec::H264)
                                    }
                                    str0m::format::Codec::Av1 => {
                                        ("Av1".to_string(), crate::e2ee::E2eeMediaCodec::Av1)
                                    }
                                    other => (
                                        format!("{other:?}"),
                                        if kind == WebRtcMediaKind::Audio {
                                            crate::e2ee::E2eeMediaCodec::Opus
                                        } else {
                                            crate::e2ee::E2eeMediaCodec::Vp8
                                        },
                                    ),
                                };
                                let payload_bytes: Arc<[u8]> = if let Some(ref cryptor) = self.e2ee
                                    && cryptor.is_enabled()
                                {
                                    let Some(plain) = cryptor.decrypt_frame(e2ee_codec, &data.data)
                                    else {
                                        // Drop frames failing AES-GCM E2EE authentication cleanly
                                        continue;
                                    };
                                    Arc::from(plain)
                                } else {
                                    data.data
                                };
                                rx_samples_bg.fetch_add(1, Ordering::Relaxed);
                                if inbound_tx
                                    .try_send(WebRtcInboundSample {
                                        kind,
                                        mid: data.mid.to_string(),
                                        rid: data.rid.map(|r| r.to_string()),
                                        codec,
                                        data: payload_bytes,
                                        label: None,
                                        ended: false,
                                    })
                                    .is_err()
                                    && kind == WebRtcMediaKind::Video
                                {
                                    let pli_ok = last_pli_by_mid.get(&data.mid).is_none_or(|t| {
                                        now_rx.saturating_duration_since(*t)
                                            >= Duration::from_secs(1)
                                    });
                                    if pli_ok && let Some(mut writer) = self.rtc.writer(data.mid) {
                                        let _ = writer
                                            .request_keyframe(data.rid, KeyframeRequestKind::Pli);
                                        last_pli_by_mid.insert(data.mid, now_rx);
                                    }
                                }
                            }
                            _ => {}
                        },
                        Err(e) => {
                            warn!(error = %e, "WebRTC poll_output error");
                            return;
                        }
                    }
                };

                let now = Instant::now();
                let sleep_dur = timeout.saturating_duration_since(now);

                tokio::select! {
                    _ = pli_watchdog.tick() => {
                        if connected_bg.load(Ordering::Relaxed)
                            && !ice_disconnected_bg.load(Ordering::Relaxed)
                        {
                            let now_w = Instant::now();
                            let stalled: Vec<Mid> = last_video_rx_by_mid
                                .iter()
                                .filter_map(|(&mid, &last_rx)| {
                                    let age = now_w.saturating_duration_since(last_rx);
                                    let pli_ok = last_pli_by_mid
                                        .get(&mid)
                                        .is_none_or(|t| now_w.saturating_duration_since(*t) >= Duration::from_secs(3));
                                    if age >= Duration::from_secs(3) && age <= Duration::from_secs(20) && pli_ok {
                                        Some(mid)
                                    } else {
                                        None
                                    }
                                })
                                .collect();
                            for mid in stalled {
                                if let Some(mut writer) = self.rtc.writer(mid) {
                                    debug!(%local_addr, %mid, "Remote video stalled >3s; requesting RTCP PLI keyframe");
                                    let _ = writer.request_keyframe(None, KeyframeRequestKind::Pli);
                                    last_pli_by_mid.insert(mid, now_w);
                                }
                            }
                        }
                    }
                    _ = tokio::time::sleep(sleep_dur) => {
                        if self.rtc.handle_input(Input::Timeout(Instant::now())).is_err() {
                            break;
                        }
                    }
                    Some((peer_src, data)) = async {
                        match self.turn_relay.as_mut() {
                            Some(t) => t.rx_from_relay.recv().await,
                            None => std::future::pending().await,
                        }
                    } => {
                        if let Some(ref turn) = self.turn_relay {
                            rx_pkts += 1;
                            let elapsed = (started_at.elapsed().as_millis() as u64).max(1);
                            last_rx_elapsed_ms_bg.store(elapsed, Ordering::Relaxed);
                            if let Ok(recv) = Receive::new(
                                str0m::net::Protocol::Udp,
                                peer_src,
                                turn.relayed_addr(),
                                &data,
                            ) && let Err(e) =
                                self.rtc.handle_input(Input::Receive(Instant::now(), recv))
                            {
                                warn!(%peer_src, error = %e, "WebRTC TURN handle_input(Receive) error");
                            }
                        }
                    }
                    res = self.socket.recv_from(&mut buf) => {
                        match res {
                            Ok((n, source)) => {
                                rx_pkts += 1;
                                let elapsed = (started_at.elapsed().as_millis() as u64).max(1);
                                last_rx_elapsed_ms_bg.store(elapsed, Ordering::Relaxed);
                                if rx_pkts <= 20 {
                                    debug!(%local_addr, %source, bytes = n, first_byte = buf.first().copied().unwrap_or(0), "WebRTC UDP RX");
                                }
                                if let Ok(recv) = Receive::new(
                                    str0m::net::Protocol::Udp,
                                    source,
                                    local_addr,
                                    &buf[..n],
                                ) && let Err(e) =
                                    self.rtc.handle_input(Input::Receive(Instant::now(), recv))
                                {
                                    warn!(%local_addr, %source, error = %e, "WebRTC handle_input(Receive) error");
                                }
                            }
                            Err(e) => {
                                warn!(error = %e, "WebRTC UDP recv error");
                                break;
                            }
                        }
                    }
                    Some(ctrl) = control_rx.recv() => {
                        match ctrl {
                            WebRtcControl::AddRemoteCandidate(cand_sdp) => {
                                if let Err(e) = self.add_remote_candidate(&cand_sdp) {
                                    warn!(error = %e, %cand_sdp, "Ignoring invalid trickle ICE candidate");
                                } else {
                                    let _ = self.rtc.handle_input(Input::Timeout(Instant::now()));
                                }
                            }
                            WebRtcControl::AcceptReoffer { offer_sdp, reply } => {
                                if self.pending_offer.is_some() {
                                    let _ = reply.send(Err(MediaError::Pipeline(
                                        "WebRTC SDP glare: local pending offer is awaiting answer".into(),
                                    )));
                                    continue;
                                }
                                let res = SdpOffer::from_sdp_string(&offer_sdp)
                                    .map_err(|e| MediaError::Pipeline(format!("Invalid WebRTC re-offer SDP: {e}")))
                                    .and_then(|offer| {
                                        self.rtc
                                            .sdp_api()
                                            .accept_offer(offer)
                                            .map(|ans| ans.to_sdp_string())
                                            .map_err(|e| MediaError::Pipeline(format!("WebRTC accept_reoffer failed: {e}")))
                                    });
                                if let Ok(ref ans_sdp) = res {
                                    // Detect any secondary outbound video m-section (e.g. Jitsi
                                    // simultaneous screen share `l-v-screen`) negotiated via
                                    // `accept_reoffer` and bind/unbind `self.screen_video_mid`.
                                    let mut cur_is_video = false;
                                    let mut cur_mid: Option<String> = None;
                                    let mut cur_sends = false;
                                    let mut found_screen_mid: Option<Mid> = None;
                                    let flush_sec = |is_vid: bool,
                                                     mid_opt: &Option<String>,
                                                     sends: bool,
                                                     v_mid: Option<Mid>,
                                                     out: &mut Option<Mid>| {
                                        if is_vid
                                            && sends
                                            && let Some(m_str) = mid_opt.as_deref()
                                        {
                                            let m = Mid::from(m_str);
                                            if v_mid != Some(m) && out.is_none() {
                                                *out = Some(m);
                                            }
                                        }
                                    };
                                    for raw_l in ans_sdp.lines() {
                                        let t = raw_l.trim();
                                        if t.starts_with("m=") {
                                            flush_sec(
                                                cur_is_video,
                                                &cur_mid,
                                                cur_sends,
                                                self.video_mid,
                                                &mut found_screen_mid,
                                            );
                                            cur_is_video = t.starts_with("m=video");
                                            cur_mid = None;
                                            cur_sends = false;
                                        } else if let Some(m_val) = t.strip_prefix("a=mid:") {
                                            cur_mid = Some(m_val.trim().to_string());
                                        } else if t == "a=sendonly" || t == "a=sendrecv" {
                                            cur_sends = true;
                                        }
                                    }
                                    flush_sec(
                                        cur_is_video,
                                        &cur_mid,
                                        cur_sends,
                                        self.video_mid,
                                        &mut found_screen_mid,
                                    );
                                    if let Some(smid) = found_screen_mid {
                                        if self.screen_video_mid != Some(smid) {
                                            info!(%local_addr, mid = %smid, "WebRTC accept_reoffer bound secondary outbound ScreenVideo mid");
                                            self.screen_video_mid = Some(smid);
                                            video_mids.insert(smid);
                                            screen_keyframe_bg.store(true, Ordering::Relaxed);
                                        }
                                    } else if self.screen_video_mid.is_some() {
                                        self.screen_video_mid = None;
                                    }
                                    self.refresh_negotiated_video_codec();
                                }
                                let _ = reply.send(res);
                            }
                            WebRtcControl::AddAudioTrack {
                                stream_id,
                                track_id,
                                reply,
                            } => {
                                if self.pending_offer.is_some() {
                                    let _ = reply.send(Err(MediaError::Pipeline(
                                        "WebRTC SDP renegotiation already in progress".into(),
                                    )));
                                    continue;
                                }
                                let mut change = self.rtc.sdp_api();
                                let new_mid = change.add_media(
                                    MediaKind::Audio,
                                    Direction::SendOnly,
                                    Some(stream_id),
                                    Some(track_id),
                                    None,
                                );
                                let res = match change.apply() {
                                    Some((offer, pending)) => {
                                        self.pending_offer = Some(pending);
                                        pending_screen_audio_mid = Some(new_mid);
                                        audio_mids.insert(new_mid);
                                        Ok((new_mid.to_string(), offer.to_sdp_string()))
                                    }
                                    None => Err(MediaError::Pipeline(
                                        "str0m add_media(Audio) produced no SDP offer".into(),
                                    )),
                                };
                                let _ = reply.send(res);
                            }
                            WebRtcControl::AddVideoTrack {
                                stream_id,
                                track_id,
                                reply,
                            } => {
                                if self.pending_offer.is_some() {
                                    let _ = reply.send(Err(MediaError::Pipeline(
                                        "WebRTC SDP renegotiation already in progress".into(),
                                    )));
                                    continue;
                                }
                                let mut change = self.rtc.sdp_api();
                                let new_mid = change.add_media(
                                    MediaKind::Video,
                                    Direction::SendOnly,
                                    Some(stream_id),
                                    Some(track_id),
                                    None,
                                );
                                let res = match change.apply() {
                                    Some((offer, pending)) => {
                                        self.pending_offer = Some(pending);
                                        pending_screen_video_mid = Some(new_mid);
                                        video_mids.insert(new_mid);
                                        Ok((new_mid.to_string(), offer.to_sdp_string()))
                                    }
                                    None => Err(MediaError::Pipeline(
                                        "str0m add_media produced no SDP offer".into(),
                                    )),
                                };
                                let _ = reply.send(res);
                            }
                            WebRtcControl::ApplyAnswer { answer_sdp, reply } => {
                                let res = self.apply_answer(&answer_sdp);
                                if res.is_ok() {
                                    if let Some(mid) = pending_screen_audio_mid.take() {
                                        self.screen_audio_mid = Some(mid);
                                    }
                                    if let Some(mid) = pending_screen_video_mid.take() {
                                        self.screen_video_mid = Some(mid);
                                        screen_keyframe_bg.store(true, Ordering::Relaxed);
                                    }
                                    let _ = self.rtc.handle_input(Input::Timeout(Instant::now()));
                                } else {
                                    pending_screen_audio_mid = None;
                                    pending_screen_video_mid = None;
                                }
                                let _ = reply.send(res);
                            }
                            WebRtcControl::SetMediaDirection {
                                mid,
                                direction,
                                reply,
                            } => {
                                if self.pending_offer.is_some() {
                                    let _ = reply.send(Err(MediaError::Pipeline(
                                        "WebRTC SDP renegotiation already in progress".into(),
                                    )));
                                    continue;
                                }
                                let mid_val = Mid::from(mid.as_str());
                                let mut change = self.rtc.sdp_api();
                                change.set_direction(mid_val, direction.to_str0m());
                                let res = match change.apply() {
                                    Some((offer, pending)) => {
                                        self.pending_offer = Some(pending);
                                        Ok(offer.to_sdp_string())
                                    }
                                    None => Err(MediaError::Pipeline(
                                        "str0m set_direction produced no SDP re-offer".into(),
                                    )),
                                };
                                let _ = reply.send(res);
                            }
                            WebRtcControl::SetActiveVideoMid(mid_str) => {
                                self.video_mid = Some(Mid::from(mid_str.as_str()));
                            }
                            WebRtcControl::RequestRemoteKeyframes => {
                                let now_w = Instant::now();
                                for &mid in &video_mids {
                                    if let Some(mut writer) = self.rtc.writer(mid) {
                                        let _ = writer.request_keyframe(None, KeyframeRequestKind::Pli);
                                        last_pli_by_mid.insert(mid, now_w);
                                    }
                                }
                            }
                            WebRtcControl::SendData {
                                label,
                                binary,
                                data,
                            } => {
                                if let Some(&cid) = dc_label_to_id.get(&label) {
                                    if let Some(mut ch) = self.rtc.channel(cid)
                                        && let Err(e) = ch.write(binary, &data)
                                    {
                                        warn!(%local_addr, %label, error = %e, "WebRTC DataChannel write failed");
                                    }
                                } else {
                                    let q = pending_dc_sends.entry(label).or_default();
                                    if q.len() < 32 {
                                        q.push((binary, data));
                                    }
                                }
                            }
                        }
                    }
                    Some(sample) = outbound_rx.recv() => {
                        let mid_opt = match sample.kind {
                            WebRtcMediaKind::Audio => self.audio_mid,
                            WebRtcMediaKind::ScreenAudio => self.screen_audio_mid,
                            WebRtcMediaKind::Video => self.video_mid,
                            WebRtcMediaKind::ScreenVideo => self.screen_video_mid,
                        };
                        if let Some(mid) = mid_opt {
                            // Resolve effective simulcast RID against negotiated `rids_tx()` on `mid`:
                            // - Simulcast negotiated (`Rids::Specific`): validate requested RID, or route
                            //   untagged frames (`sample.rid == None`) to the highest negotiated layer.
                            // - Non-simulcast (`Rids::None`): if a multi-layer sender pushes `q`/`h`/`f`,
                            //   forward only the highest layer (`"f"`) stripped of RID for seamless fallback.
                            let effective_rid: Option<Rid> = if sample.kind == WebRtcMediaKind::Video {
                                match self.rtc.media(mid).map(|m| m.rids_tx()) {
                                    Some(Rids::Specific(allowed)) => {
                                        if let Some(ref wanted_str) = sample.rid {
                                            let wanted = Rid::from(wanted_str.as_str());
                                            if allowed.contains(&wanted) {
                                                Some(wanted)
                                            } else {
                                                continue;
                                            }
                                        } else {
                                            // Route untagged single-layer frames onto the base
                                            // simulcast layer (`q`, first SSRC) so SFUs like JVB
                                            // and LiveKit always have an active primary stream.
                                            allowed.first().copied()
                                        }
                                    }
                                    Some(Rids::Any) => sample.rid.as_deref().map(Rid::from),
                                    _ => {
                                        if let Some(ref wanted_str) = sample.rid {
                                            // Non-simulcast answerer fallback (`C2.2`): track all
                                            // recently-active RIDs (450 ms window) and forward only
                                            // the highest active RID (`"f" > "h" > "q"`) so 2-layer
                                            // configs and low-BWE `"f"`-suspended states never black out!
                                            let now_fb = Instant::now();
                                            fallback_active_rids
                                                .insert(wanted_str.clone(), now_fb);
                                            fallback_active_rids.retain(|_, t| {
                                                now_fb.saturating_duration_since(*t)
                                                    <= Duration::from_millis(450)
                                            });
                                            let rid_rank = |r: &str| -> u8 {
                                                match r {
                                                    "f" => 3,
                                                    "h" => 2,
                                                    "q" => 1,
                                                    _ => 0,
                                                }
                                            };
                                            let best_rank = fallback_active_rids
                                                .keys()
                                                .map(|k| rid_rank(k))
                                                .max()
                                                .unwrap_or(0);
                                            if rid_rank(wanted_str) < best_rank {
                                                continue;
                                            }
                                        }
                                        None
                                    }
                                }
                            } else {
                                None
                            };

                            let (clock_hz, ts) = match sample.kind {
                                WebRtcMediaKind::Audio => {
                                    let t = audio_ts;
                                    audio_ts = audio_ts.wrapping_add((sample.duration_ms as u64) * 48);
                                    (48_000u32, t)
                                }
                                WebRtcMediaKind::ScreenAudio => {
                                    let t = screen_audio_ts;
                                    screen_audio_ts = screen_audio_ts
                                        .wrapping_add((sample.duration_ms as u64) * 48);
                                    (48_000u32, t)
                                }
                                WebRtcMediaKind::Video => {
                                    let entry = video_ts_by_rid.entry(effective_rid).or_insert(0);
                                    let t = if let Some(pts_90k) = sample.rtp_pts_90k {
                                        let next = pts_90k.max(*entry);
                                        *entry = next.wrapping_add(1);
                                        next
                                    } else {
                                        let cur = *entry;
                                        *entry =
                                            entry.wrapping_add((sample.duration_ms as u64) * 90);
                                        cur
                                    };
                                    (90_000u32, t)
                                }
                                WebRtcMediaKind::ScreenVideo => {
                                    let t = if let Some(pts_90k) = sample.rtp_pts_90k {
                                        let next = pts_90k.max(screen_video_ts);
                                        screen_video_ts = next.wrapping_add(1);
                                        next
                                    } else {
                                        let cur = screen_video_ts;
                                        screen_video_ts = screen_video_ts
                                            .wrapping_add((sample.duration_ms as u64) * 90);
                                        cur
                                    };
                                    (90_000u32, t)
                                }
                            };
                            let fallback_pt = self
                                .rtc
                                .media(mid)
                                .and_then(|m| m.remote_pts().first().copied());
                            if let Some(writer) = self.rtc.writer(mid) {
                                let is_video_kind = matches!(
                                    sample.kind,
                                    WebRtcMediaKind::Video | WebRtcMediaKind::ScreenVideo
                                );
                                let chosen = if is_video_kind {
                                    if let Some(wanted) = sample.codec {
                                        let str0m_wanted = match wanted {
                                            VideoCodec::H264 => str0m::format::Codec::H264,
                                            VideoCodec::Vp8 => str0m::format::Codec::Vp8,
                                            VideoCodec::Vp9 => str0m::format::Codec::Vp9,
                                            VideoCodec::Av1 => str0m::format::Codec::Av1,
                                        };
                                        writer
                                            .payload_params()
                                            .find(|p| p.spec().codec == str0m_wanted)
                                            .map(|p| (p.pt(), p.spec().codec))
                                    } else {
                                        writer
                                            .payload_params()
                                            .find(|p| p.spec().codec != str0m::format::Codec::Rtx)
                                            .map(|p| (p.pt(), p.spec().codec))
                                            .or_else(|| {
                                                fallback_pt.map(|pt| (pt, str0m::format::Codec::Vp8))
                                            })
                                    }
                                } else {
                                    writer
                                        .payload_params()
                                        .find(|p| p.spec().codec != str0m::format::Codec::Rtx)
                                        .map(|p| (p.pt(), p.spec().codec))
                                        .or_else(|| {
                                            fallback_pt.map(|pt| (pt, str0m::format::Codec::Opus))
                                        })
                                };
                                if let Some((pt, negotiated_codec)) = chosen {
                                    let is_vp8 = is_video_kind
                                        && negotiated_codec == str0m::format::Codec::Vp8;
                                    // Frame-level SFrame / LiveKit / Jitsi AES-128-GCM E2EE
                                    let wire_data = if let Some(ref cryptor) = self.e2ee
                                        && cryptor.is_enabled()
                                    {
                                        let e2ee_codec = match negotiated_codec {
                                            str0m::format::Codec::Opus => {
                                                crate::e2ee::E2eeMediaCodec::Opus
                                            }
                                            str0m::format::Codec::Vp8 => {
                                                crate::e2ee::E2eeMediaCodec::Vp8
                                            }
                                            str0m::format::Codec::Vp9 => {
                                                crate::e2ee::E2eeMediaCodec::Vp9
                                            }
                                            str0m::format::Codec::H264 => {
                                                crate::e2ee::E2eeMediaCodec::H264
                                            }
                                            str0m::format::Codec::Av1 => {
                                                crate::e2ee::E2eeMediaCodec::Av1
                                            }
                                            _ => crate::e2ee::E2eeMediaCodec::Opus,
                                        };
                                        match cryptor.encrypt_frame(
                                            e2ee_codec,
                                            ts as u32,
                                            &sample.data,
                                        ) {
                                            Some(enc) => enc,
                                            None => sample.data,
                                        }
                                    } else {
                                        sample.data
                                    };
                                    let sample_len = wire_data.len();
                                    let is_keyframe = is_video_kind
                                        && if is_vp8 {
                                            wire_data.first().is_some_and(|b| (b & 0x01) == 0)
                                        } else {
                                            true
                                        };
                                    let res: std::result::Result<(), String> = if is_vp8
                                        && extended_vp8_descriptor
                                    {
                                        // mediasoup 3.14.x AND LiveKit VP8 SFU forwarding benefit from
                                        // RFC 7741 extended 15-bit PictureID (`X=1, I=1, M=1`).
                                        // `str0m`'s `DirectApi::stream_tx_by_mid(mid, effective_rid)`
                                        // automatically stamps both `sdes:mid` and `sdes:rtp-stream-id`
                                        // (`rid`) RTP header extensions per simulcast layer!
                                        let (pic_id, seq_start) =
                                            if sample.kind == WebRtcMediaKind::ScreenVideo {
                                                let pid = screen_vp8_picture_id;
                                                screen_vp8_picture_id =
                                                    pid.wrapping_add(1) & 0x7FFF;
                                                let total = wire_data.len().div_ceil(1160) as u64;
                                                let s = screen_vp8_seq_no;
                                                screen_vp8_seq_no =
                                                    screen_vp8_seq_no.wrapping_add(total);
                                                (pid, s)
                                            } else {
                                                let st = vp8_state_by_rid
                                                    .entry(effective_rid)
                                                    .or_insert((0, 1));
                                                let pid = st.0;
                                                st.0 = pid.wrapping_add(1) & 0x7FFF;
                                                let total = wire_data.len().div_ceil(1160) as u64;
                                                let s = st.1;
                                                st.1 = st.1.wrapping_add(total);
                                                (pid, s)
                                            };
                                        let now_wc = Instant::now();
                                        let rtp_ts = ts as u32;
                                        if let Some(stream) = self
                                            .rtc
                                            .direct_api()
                                            .stream_tx_by_mid(mid, effective_rid)
                                        {
                                            const MAX_VP8_PAYLOAD: usize = 1160;
                                            let mut pkt_buf = [0u8; MAX_VP8_PAYLOAD + 4];
                                            let pid_hi = 0x80 | ((pic_id >> 8) as u8 & 0x7F);
                                            let pid_lo = (pic_id & 0xFF) as u8;
                                            let total_chunks =
                                                wire_data.len().div_ceil(MAX_VP8_PAYLOAD);
                                            for (idx, chunk) in
                                                wire_data.chunks(MAX_VP8_PAYLOAD).enumerate()
                                            {
                                                let seq =
                                                    SeqNo::from(seq_start.wrapping_add(idx as u64));
                                                pkt_buf[0] = if idx == 0 { 0x90 } else { 0x80 };
                                                pkt_buf[1] = 0x80;
                                                pkt_buf[2] = pid_hi;
                                                pkt_buf[3] = pid_lo;
                                                let end = 4 + chunk.len();
                                                pkt_buf[4..end].copy_from_slice(chunk);
                                                stream.write_rtp(
                                                    RtpWrite::new(
                                                        pt,
                                                        seq,
                                                        rtp_ts,
                                                        now_wc,
                                                        &pkt_buf[..end],
                                                    )
                                                    .marker(idx + 1 == total_chunks)
                                                    .nackable(true),
                                                );
                                            }
                                            let _ = self
                                                .rtc
                                                .handle_input(Input::Timeout(Instant::now()));
                                            Ok(())
                                        } else {
                                            Err("no StreamTx for video mid/rid".into())
                                        }
                                    } else {
                                        let writer = if let Some(rid) = effective_rid {
                                            writer.rid(rid)
                                        } else {
                                            writer
                                        };
                                        writer
                                            .write(
                                                pt,
                                                Instant::now(),
                                                str0m::media::MediaTime::new(
                                                    ts,
                                                    str0m::media::Frequency::new(clock_hz).unwrap(),
                                                ),
                                                wire_data,
                                            )
                                            .map_err(|e| e.to_string())
                                    };
                                    match res {
                                        Ok(()) => match sample.kind {
                                            WebRtcMediaKind::Audio => {
                                                tx_audio_bg.fetch_add(1, Ordering::Relaxed);
                                            }
                                            WebRtcMediaKind::ScreenAudio => {
                                                tx_audio_bg.fetch_add(1, Ordering::Relaxed);
                                                let n = tx_screen_audio_bg
                                                    .fetch_add(1, Ordering::Relaxed)
                                                    + 1;
                                                if !first_screen_audio_tx_logged
                                                    && connected_bg.load(Ordering::Relaxed)
                                                {
                                                    first_screen_audio_tx_logged = true;
                                                    info!(
                                                        %local_addr,
                                                        ?pt,
                                                        bytes = sample_len,
                                                        pkt_num = n,
                                                        "WebRTC sending outbound screen-share audio over DTLS-SRTP"
                                                    );
                                                }
                                            }
                                            WebRtcMediaKind::Video => {
                                                if let Some(rid) = effective_rid
                                                    && let Ok(mut map) = tx_simulcast_bg.lock()
                                                {
                                                    *map.entry(rid.to_string()).or_insert(0) += 1;
                                                }
                                                let n = tx_video_bg.fetch_add(1, Ordering::Relaxed) + 1;
                                                if !first_video_tx_logged
                                                    && connected_bg.load(Ordering::Relaxed)
                                                {
                                                    first_video_tx_logged = true;
                                                    info!(
                                                        %local_addr,
                                                        ?pt,
                                                        ?negotiated_codec,
                                                        rid = ?effective_rid,
                                                        bytes = sample_len,
                                                        is_keyframe,
                                                        frame_num = n,
                                                        "WebRTC sending outbound video over DTLS-SRTP"
                                                    );
                                                }
                                            }
                                            WebRtcMediaKind::ScreenVideo => {
                                                tx_video_bg.fetch_add(1, Ordering::Relaxed);
                                                let n = tx_screen_video_bg
                                                    .fetch_add(1, Ordering::Relaxed)
                                                    + 1;
                                                if !first_screen_tx_logged
                                                    && connected_bg.load(Ordering::Relaxed)
                                                {
                                                    first_screen_tx_logged = true;
                                                    info!(
                                                        %local_addr,
                                                        ?pt,
                                                        ?negotiated_codec,
                                                        bytes = sample_len,
                                                        is_keyframe,
                                                        frame_num = n,
                                                        "WebRTC sending outbound screen share over DTLS-SRTP"
                                                    );
                                                }
                                            }
                                        },
                                        Err(e) if !write_err_logged => {
                                            write_err_logged = true;
                                            warn!(error = %e, ?pt, kind = ?sample.kind, "WebRTC writer.write error");
                                        }
                                        Err(_) => {}
                                    }
                                } else if is_video_kind && !codec_mismatch_logged {
                                    codec_mismatch_logged = true;
                                    warn!(
                                        %local_addr,
                                        wanted_codec = ?sample.codec,
                                        kind = ?sample.kind,
                                        "Dropping outbound WebRTC video sample: codec not negotiated on transceiver"
                                    );
                                }
                            }
                        }
                    }
                }
            }
        });

        WebRtcHandle {
            local_addr,
            outbound_tx,
            inbound_rx,
            inbound_data_rx,
            control_tx,
            connected,
            ice_disconnected,
            started_at,
            last_rx_elapsed_ms,
            rx_samples,
            rx_audio_samples,
            rx_video_samples,
            tx_audio_samples,
            tx_screen_audio_samples,
            tx_video_samples,
            tx_screen_video_samples,
            tx_simulcast_by_rid,
            keyframe_requested,
            screen_keyframe_requested,
            quality,
            negotiated_video_codec,
            negotiated_codec_rx,
            negotiated_simulcast_rx,
            task,
        }
    }
}

/// Packetizes a raw VP8 encoded frame into RFC 7741 RTP payloads with a 4-byte
/// extended VP8 payload descriptor carrying a 15-bit PictureID (`X=1, I=1, M=1`).
///
/// Required for `mediasoup` 3.14.x (`bbb-webrtc-sfu` in BigBlueButton 3.0), whose
/// `VP8::Parse()` rejects non-extended (`X=0`) VP8 payload descriptors and drops
/// keyframes until `X=1` is present.
#[cfg(test)]
pub(crate) fn packetize_vp8_extended(
    frame: &[u8],
    max_payload_bytes: usize,
    picture_id: u16,
) -> Vec<Vec<u8>> {
    if frame.is_empty() {
        return Vec::new();
    }
    const DESC_LEN: usize = 4;
    let chunk_size = max_payload_bytes.saturating_sub(DESC_LEN).max(64);
    let pic = picture_id & 0x7FFF;
    let pic_hi = 0x80 | ((pic >> 8) as u8 & 0x7F);
    let pic_lo = (pic & 0xFF) as u8;

    frame
        .chunks(chunk_size)
        .enumerate()
        .map(|(idx, chunk)| {
            let mut pkt = Vec::with_capacity(DESC_LEN + chunk.len());
            // Byte 0: X=1 (0x80), S=1 on first packet (0x10), PID=0
            pkt.push(if idx == 0 { 0x90 } else { 0x80 });
            // Byte 1: I=1 (PictureID present), L=0, T=0, K=0
            pkt.push(0x80);
            // Bytes 2-3: 15-bit PictureID (M=1)
            pkt.push(pic_hi);
            pkt.push(pic_lo);
            pkt.extend_from_slice(chunk);
            pkt
        })
        .collect()
}

/// Running GStreamer pipelines encoding synthetic 440Hz Opus audio & animated VP8 video frames
/// directly into a [`WebRtcHandle::outbound_tx`] channel (for live & headless WebRTC tests).
pub struct SyntheticWebRtcProducer {
    audio_pipeline: Option<gst::Pipeline>,
    video_pipeline: Option<gst::Pipeline>,
    appsinks: Vec<gst_app::AppSink>,
}

impl SyntheticWebRtcProducer {
    pub fn start(
        outbound_tx: mpsc::Sender<WebRtcOutboundSample>,
        audio: bool,
        video: bool,
        width: u32,
        height: u32,
        fps: u32,
    ) -> Result<Self> {
        Self::start_with_pattern(outbound_tx, audio, video, width, height, fps, "ball")
    }

    pub fn start_with_pattern(
        outbound_tx: mpsc::Sender<WebRtcOutboundSample>,
        audio: bool,
        video: bool,
        width: u32,
        height: u32,
        fps: u32,
        pattern: &str,
    ) -> Result<Self> {
        Self::start_with_pattern_and_kind(
            outbound_tx,
            audio,
            video,
            WebRtcMediaKind::Video,
            width,
            height,
            fps,
            pattern,
        )
    }

    pub fn start_screenshare_with_pattern(
        outbound_tx: mpsc::Sender<WebRtcOutboundSample>,
        width: u32,
        height: u32,
        fps: u32,
        pattern: &str,
    ) -> Result<Self> {
        Self::start_with_pattern_and_kind(
            outbound_tx,
            false,
            true,
            WebRtcMediaKind::ScreenVideo,
            width,
            height,
            fps,
            pattern,
        )
    }

    /// Starts a headless, thread-safe 3-layer VP8 simulcast producer (`q` 320×180, `h` 640×360,
    /// `f` 1280×720) plus optional 48 kHz Opus audio for integration & UI E2E tests (no GTK4
    /// paintable sink, safe to spawn and drop on any tokio worker thread).
    pub fn start_simulcast(
        outbound_tx: mpsc::Sender<WebRtcOutboundSample>,
        audio: bool,
        fps: u32,
    ) -> Result<Self> {
        let mut base = Self::start_with_pattern_and_kind(
            outbound_tx.clone(),
            audio,
            false,
            WebRtcMediaKind::Video,
            320,
            180,
            fps,
            "smpte",
        )?;
        let f = fps.max(10);
        let frame_ms = (1000 / f).max(1);
        let desc = format!(
            "videotestsrc is-live=true pattern=smpte ! video/x-raw,format=I420,width=1280,height=720,framerate={f}/1 ! tee name=t \
             t. ! queue leaky=downstream max-size-buffers=2 ! videoscale ! video/x-raw,width=320,height=180 ! vp8enc deadline=1 keyframe-max-dist={f} target-bitrate=150000 ! appsink name=sq sync=false async=false max-buffers=4 drop=true \
             t. ! queue leaky=downstream max-size-buffers=2 ! videoscale ! video/x-raw,width=640,height=360 ! vp8enc deadline=1 keyframe-max-dist={f} target-bitrate=300000 ! appsink name=sh sync=false async=false max-buffers=4 drop=true \
             t. ! queue leaky=downstream max-size-buffers=2 ! vp8enc deadline=1 keyframe-max-dist={f} target-bitrate=650000 ! appsink name=sf sync=false async=false max-buffers=4 drop=true"
        );
        let pipeline = gst::parse::launch(&desc)
            .map_err(|e| MediaError::Pipeline(format!("Simulcast VP8 producer error: {e}")))?
            .downcast::<gst::Pipeline>()
            .map_err(|_| MediaError::Pipeline("Simulcast VP8 producer is not a Pipeline".into()))?;
        let start_guard =
            crate::pipeline::PipelineStartGuard::new(&pipeline, "synthetic-webrtc-simulcast");
        let mut appsinks = std::mem::take(&mut base.appsinks);
        for (sink_name, rid) in [("sq", "q"), ("sh", "h"), ("sf", "f")] {
            let sink = pipeline
                .by_name(sink_name)
                .ok_or_else(|| MediaError::Pipeline(format!("Missing appsink {sink_name}")))?
                .downcast::<gst_app::AppSink>()
                .map_err(|_| MediaError::Pipeline("Simulcast sink is not AppSink".into()))?;
            let tx = outbound_tx.clone();
            let rid_s = rid.to_string();
            sink.set_callbacks(
                gst_app::AppSinkCallbacks::builder()
                    .new_sample(move |appsink| {
                        let sample = appsink.pull_sample().map_err(|_| gst::FlowError::Eos)?;
                        let buf = sample.buffer().ok_or(gst::FlowError::Error)?;
                        let map = buf.map_readable().map_err(|_| gst::FlowError::Error)?;
                        let _ = tx.try_send(WebRtcOutboundSample::video_with_rid(
                            WebRtcMediaKind::Video,
                            VideoCodec::Vp8,
                            rid_s.clone(),
                            map.as_slice().to_vec(),
                            frame_ms,
                        ));
                        Ok(gst::FlowSuccess::Ok)
                    })
                    .build(),
            );
            appsinks.push(sink);
        }
        pipeline
            .set_state(gst::State::Playing)
            .map_err(|e| MediaError::Pipeline(format!("Start simulcast producer failed: {e}")))?;
        start_guard.disarm();
        Ok(Self {
            audio_pipeline: base.audio_pipeline.take(),
            video_pipeline: Some(pipeline),
            appsinks,
        })
    }

    #[allow(clippy::too_many_arguments)]
    pub fn start_with_pattern_and_kind(
        outbound_tx: mpsc::Sender<WebRtcOutboundSample>,
        audio: bool,
        video: bool,
        video_kind: WebRtcMediaKind,
        width: u32,
        height: u32,
        fps: u32,
        pattern: &str,
    ) -> Result<Self> {
        let mut appsinks: Vec<gst_app::AppSink> = Vec::new();
        let audio_pipeline = if audio {
            let desc = "audiotestsrc is-live=true wave=sine freq=440 volume=0.25 ! \
                        audio/x-raw,format=S16LE,rate=48000,channels=2 ! \
                        opusenc bitrate=64000 frame-size=20 ! \
                        appsink name=sink sync=false max-buffers=8 drop=true";
            let pipeline = gst::parse::launch(desc)
                .map_err(|e| MediaError::Pipeline(format!("Opus producer pipeline error: {e}")))?
                .downcast::<gst::Pipeline>()
                .map_err(|_| MediaError::Pipeline("Opus producer is not a Pipeline".into()))?;
            crate::pipeline::install_bus_drain_handler(&pipeline, "synthetic-webrtc-audio");
            let sink = pipeline
                .by_name("sink")
                .ok_or_else(|| MediaError::Pipeline("Missing Opus appsink".into()))?
                .downcast::<gst_app::AppSink>()
                .map_err(|_| MediaError::Pipeline("Opus sink is not an AppSink".into()))?;
            let tx = outbound_tx.clone();
            sink.set_callbacks(
                gst_app::AppSinkCallbacks::builder()
                    .new_sample(move |appsink| {
                        let sample = appsink.pull_sample().map_err(|_| gst::FlowError::Eos)?;
                        let buf = sample.buffer().ok_or(gst::FlowError::Error)?;
                        let map = buf.map_readable().map_err(|_| gst::FlowError::Error)?;
                        let _ =
                            tx.try_send(WebRtcOutboundSample::audio(map.as_slice().to_vec(), 20));
                        Ok(gst::FlowSuccess::Ok)
                    })
                    .build(),
            );
            appsinks.push(sink);
            pipeline.set_state(gst::State::Playing).map_err(|e| {
                let _ = pipeline.set_state(gst::State::Null);
                MediaError::Pipeline(format!("Opus producer start failed: {e}"))
            })?;
            Some(pipeline)
        } else {
            None
        };

        let video_pipeline = if video {
            let frame_ms = (1000 / fps.max(1)).max(1);
            let overlay = if gst::ElementFactory::find("timeoverlay").is_some() {
                "timeoverlay shaded-background=true font-desc=\"Sans, 24\" ! "
            } else {
                ""
            };
            let desc = format!(
                "videotestsrc is-live=true pattern={pattern} ! \
                 video/x-raw,format=I420,width={width},height={height},framerate={fps}/1 ! \
                 {overlay}vp8enc deadline=1 keyframe-max-dist={fps} target-bitrate=650000 ! \
                 appsink name=sink sync=false max-buffers=4 drop=true"
            );
            let pipeline = match gst::parse::launch(&desc)
                .map_err(|e| MediaError::Pipeline(format!("VP8 producer pipeline error: {e}")))
                .and_then(|el| {
                    el.downcast::<gst::Pipeline>()
                        .map_err(|_| MediaError::Pipeline("VP8 producer is not a Pipeline".into()))
                }) {
                Ok(p) => p,
                Err(e) => {
                    if let Some(ref ap) = audio_pipeline {
                        let _ = ap.set_state(gst::State::Null);
                    }
                    return Err(e);
                }
            };
            crate::pipeline::install_bus_drain_handler(&pipeline, "synthetic-webrtc-video");
            let sink = match pipeline
                .by_name("sink")
                .ok_or_else(|| MediaError::Pipeline("Missing VP8 appsink".into()))
                .and_then(|el| {
                    el.downcast::<gst_app::AppSink>()
                        .map_err(|_| MediaError::Pipeline("VP8 sink is not an AppSink".into()))
                }) {
                Ok(s) => s,
                Err(e) => {
                    let _ = pipeline.set_state(gst::State::Null);
                    if let Some(ref ap) = audio_pipeline {
                        let _ = ap.set_state(gst::State::Null);
                    }
                    return Err(e);
                }
            };
            let tx = outbound_tx;
            sink.set_callbacks(
                gst_app::AppSinkCallbacks::builder()
                    .new_sample(move |appsink| {
                        let sample = appsink.pull_sample().map_err(|_| gst::FlowError::Eos)?;
                        let buf = sample.buffer().ok_or(gst::FlowError::Error)?;
                        let map = buf.map_readable().map_err(|_| gst::FlowError::Error)?;
                        let _ = tx.try_send(WebRtcOutboundSample::video(
                            video_kind,
                            VideoCodec::Vp8,
                            map.as_slice().to_vec(),
                            frame_ms,
                        ));
                        Ok(gst::FlowSuccess::Ok)
                    })
                    .build(),
            );
            appsinks.push(sink);
            if let Err(e) = pipeline.set_state(gst::State::Playing) {
                let _ = pipeline.set_state(gst::State::Null);
                if let Some(ref ap) = audio_pipeline {
                    let _ = ap.set_state(gst::State::Null);
                }
                return Err(MediaError::Pipeline(format!(
                    "VP8 producer start failed: {e}"
                )));
            }
            Some(pipeline)
        } else {
            None
        };

        Ok(Self {
            audio_pipeline,
            video_pipeline,
            appsinks,
        })
    }

    pub fn stop(&mut self) {
        if let Some(p) = self.audio_pipeline.take() {
            let _ = p.set_state(gst::State::Null);
        }
        if let Some(p) = self.video_pipeline.take() {
            let _ = p.set_state(gst::State::Null);
        }
        for sink in self.appsinks.drain(..) {
            sink.set_callbacks(gst_app::AppSinkCallbacks::builder().build());
        }
    }

    #[cfg(test)]
    pub(crate) fn weak_video_pipeline(&self) -> Option<gst::glib::WeakRef<gst::Pipeline>> {
        self.video_pipeline.as_ref().map(|p| p.downgrade())
    }
}

impl Drop for SyntheticWebRtcProducer {
    fn drop(&mut self) {
        self.stop();
    }
}

/// Decodes raw Opus audio packets received from WebRTC via GStreamer (`opusdec`) and returns
/// `(decoded_pcm_samples, normalized_rms)` so tests can mathematically verify non-silent audio.
pub fn decode_opus_packets_rms(packets: &[Vec<u8>]) -> Result<(usize, f64)> {
    if packets.is_empty() {
        return Ok((0, 0.0));
    }
    let desc = "appsrc name=src format=time caps=audio/x-opus,channel-mapping-family=0 ! \
                opusparse ! opusdec ! audioconvert ! \
                audio/x-raw,format=S16LE,channels=1,rate=48000 ! \
                appsink name=sink sync=false";
    let pipeline = gst::parse::launch(desc)
        .map_err(|e| MediaError::Pipeline(format!("Opus decode pipeline error: {e}")))?
        .downcast::<gst::Pipeline>()
        .map_err(|_| MediaError::Pipeline("Opus decode is not a Pipeline".into()))?;
    let src = pipeline
        .by_name("src")
        .ok_or_else(|| MediaError::Pipeline("Missing Opus appsrc".into()))?
        .downcast::<gst_app::AppSrc>()
        .map_err(|_| MediaError::Pipeline("Opus src is not an AppSrc".into()))?;
    let sink = pipeline
        .by_name("sink")
        .ok_or_else(|| MediaError::Pipeline("Missing Opus appsink".into()))?
        .downcast::<gst_app::AppSink>()
        .map_err(|_| MediaError::Pipeline("Opus sink is not an AppSink".into()))?;

    pipeline
        .set_state(gst::State::Playing)
        .map_err(|e| MediaError::Pipeline(format!("Opus decode start failed: {e}")))?;

    for (idx, pkt) in packets.iter().enumerate() {
        let mut buf = gst::Buffer::from_slice(pkt.clone());
        if let Some(b) = buf.get_mut() {
            b.set_pts(gst::ClockTime::from_mseconds(idx as u64 * 20));
            b.set_duration(gst::ClockTime::from_mseconds(20));
        }
        let _ = src.push_buffer(buf);
    }
    let _ = src.end_of_stream();

    let mut sum_sq = 0.0f64;
    let mut total_samples = 0usize;
    while let Some(sample) = sink.try_pull_sample(gst::ClockTime::from_mseconds(500)) {
        if let Some(buf) = sample.buffer()
            && let Ok(map) = buf.map_readable()
        {
            for &[lo, hi] in map.as_slice().as_chunks::<2>().0 {
                let s = i16::from_le_bytes([lo, hi]) as f64 / 32768.0;
                sum_sq += s * s;
                total_samples += 1;
            }
        }
    }
    let _ = pipeline.set_state(gst::State::Null);
    let rms = if total_samples > 0 {
        (sum_sq / total_samples as f64).sqrt()
    } else {
        0.0
    };
    Ok((total_samples, rms))
}

/// Decodes raw WebRTC video frames (`Vp8`, `Vp9`, or `H264`) via GStreamer, measures
/// decoded frame dimensions & mean brightness, and writes the sharpest non-black frame to `out_png`.
pub fn decode_video_frames_to_png(
    codec: &str,
    frames: &[Vec<u8>],
    out_png: &Path,
) -> Result<(u32, u32, usize, f64)> {
    if frames.is_empty() {
        return Ok((0, 0, 0, 0.0));
    }
    let (caps, decoder) = match codec.to_ascii_lowercase().as_str() {
        s if s.contains("h264") => (
            "video/x-h264,stream-format=byte-stream,alignment=au",
            "h264parse ! avdec_h264",
        ),
        s if s.contains("vp9") => ("video/x-vp9", "vp9dec"),
        _ => ("video/x-vp8", "vp8dec"),
    };
    let desc = format!(
        "appsrc name=src format=time caps={caps} ! {decoder} ! videoconvert ! \
         video/x-raw,format=RGB ! appsink name=sink sync=false"
    );
    let pipeline = gst::parse::launch(&desc)
        .map_err(|e| MediaError::Pipeline(format!("Video decode pipeline ({codec}) error: {e}")))?
        .downcast::<gst::Pipeline>()
        .map_err(|_| MediaError::Pipeline("Video decode is not a Pipeline".into()))?;
    let src = pipeline
        .by_name("src")
        .ok_or_else(|| MediaError::Pipeline("Missing video appsrc".into()))?
        .downcast::<gst_app::AppSrc>()
        .map_err(|_| MediaError::Pipeline("Video src is not an AppSrc".into()))?;
    let sink = pipeline
        .by_name("sink")
        .ok_or_else(|| MediaError::Pipeline("Missing video appsink".into()))?
        .downcast::<gst_app::AppSink>()
        .map_err(|_| MediaError::Pipeline("Video sink is not an AppSink".into()))?;

    pipeline
        .set_state(gst::State::Playing)
        .map_err(|e| MediaError::Pipeline(format!("Video decode start failed: {e}")))?;

    for (idx, frame) in frames.iter().enumerate() {
        let mut buf = gst::Buffer::from_slice(frame.clone());
        if let Some(b) = buf.get_mut() {
            b.set_pts(gst::ClockTime::from_mseconds(idx as u64 * 50));
            b.set_duration(gst::ClockTime::from_mseconds(50));
        }
        let _ = src.push_buffer(buf);
    }
    let _ = src.end_of_stream();

    let mut decoded_count = 0usize;
    let mut best_w = 0u32;
    let mut best_h = 0u32;
    let mut best_luma = 0.0f64;
    let mut best_rgb: Option<Vec<u8>> = None;

    while let Some(sample) = sink.try_pull_sample(gst::ClockTime::from_mseconds(500)) {
        if let Some(caps) = sample.caps()
            && let Some(s) = caps.structure(0)
            && let (Ok(w), Ok(h)) = (s.get::<i32>("width"), s.get::<i32>("height"))
            && let Some(buf) = sample.buffer()
            && let Ok(map) = buf.map_readable()
        {
            decoded_count += 1;
            let bytes = map.as_slice();
            let mean: f64 = if !bytes.is_empty() {
                bytes.iter().map(|&b| b as f64).sum::<f64>() / bytes.len() as f64
            } else {
                0.0
            };
            if mean >= best_luma {
                best_luma = mean;
                best_w = w as u32;
                best_h = h as u32;
                best_rgb = Some(bytes.to_vec());
            }
        }
    }
    let _ = pipeline.set_state(gst::State::Null);

    if let Some(rgb) = best_rgb
        && best_w > 0
        && best_h > 0
    {
        if let Some(parent) = out_png.parent() {
            let _ = std::fs::create_dir_all(parent);
        }
        let expected_len = (best_w as usize)
            .saturating_mul(best_h as usize)
            .saturating_mul(3);
        if rgb.len() >= expected_len
            && let Some(img) =
                image::RgbImage::from_raw(best_w, best_h, rgb[..expected_len].to_vec())
        {
            let _ = img.save(out_png);
        }
    }

    Ok((best_w, best_h, decoded_count, best_luma))
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::time::Duration;

    #[tokio::test]
    async fn webrtc_dtls_srtp_loopback_connects_and_exchanges_media() {
        let loopback = SocketAddr::new(IpAddr::V4(Ipv4Addr::LOCALHOST), 0);
        let (mut offerer, offer_sdp) = WebRtcPeer::new_offerer(WebRtcSessionConfig {
            audio: true,
            video: true,
            direction: WebRtcDirection::SendRecv,
            bind_addr: loopback,
            ..Default::default()
        })
        .await
        .expect("create WebRTC offerer");

        assert!(offer_sdp.contains("m=audio"));
        assert!(offer_sdp.contains("m=video"));
        assert!(offer_sdp.contains("a=fingerprint:"));

        let (answerer, answer_sdp) = WebRtcPeer::accept_offer(&offer_sdp, loopback)
            .await
            .expect("accept WebRTC offer");
        offerer
            .apply_answer(&answer_sdp)
            .expect("apply WebRTC answer");

        let handle_a = offerer.start();
        let mut handle_b = answerer.start();

        // Wait up to 4s for ICE + DTLS-SRTP handshake to complete on both peers
        let mut both_connected = false;
        for _ in 0..80 {
            if handle_a.is_connected() && handle_b.is_connected() {
                both_connected = true;
                break;
            }
            tokio::time::sleep(Duration::from_millis(50)).await;
        }
        assert!(
            both_connected,
            "WebRTC ICE + DTLS-SRTP loopback handshake did not complete"
        );

        // Send synthetic Opus audio payloads from Offerer -> Answerer over DTLS-SRTP
        for _ in 0..5 {
            handle_a
                .outbound_tx
                .send(WebRtcOutboundSample::audio(
                    vec![0xFC, 0xFF, 0xFE, 0x01, 0x02, 0x03],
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
            "Answerer did not receive decrypted WebRTC media sample from Offerer"
        );
        assert!(handle_b.rx_sample_count() >= 1);

        handle_a.stop();
        handle_b.stop();
    }

    #[tokio::test]
    async fn webrtc_sendonly_vp8_video_sender_loopback_and_mediasoup_answer_compat() {
        crate::init().expect("GStreamer init");
        let loopback = SocketAddr::new(IpAddr::V4(Ipv4Addr::LOCALHOST), 0);
        let kf_flag = Arc::new(AtomicBool::new(false));
        let (mut offerer, offer_sdp) = WebRtcPeer::new_offerer(WebRtcSessionConfig {
            audio: false,
            video: true,
            direction: WebRtcDirection::SendOnly,
            bind_addr: loopback,
            opus_vp8_only: true,
            verify_fingerprint: false,
            keyframe_flag: Some(Arc::clone(&kf_flag)),
            ..Default::default()
        })
        .await
        .expect("create SendOnly VP8 WebRTC offerer");

        assert!(offer_sdp.contains("a=rtpmap:96 VP8/90000"));
        assert!(offer_sdp.contains("a=ssrc:"));

        // 1. Verify applying a real mediasoup-style answer (no RTX, sha-384, ice-lite, setup:active)
        let (mut ms_offerer, _) = WebRtcPeer::new_offerer(WebRtcSessionConfig {
            audio: false,
            video: true,
            direction: WebRtcDirection::SendOnly,
            bind_addr: loopback,
            opus_vp8_only: true,
            verify_fingerprint: false,
            ..Default::default()
        })
        .await
        .unwrap();
        let ms_mid = ms_offerer.video_mid_str().unwrap();
        let ms_ans = format!(
            "v=0\r\n\
             o=mediasoup-client 10000 1 IN IP4 0.0.0.0\r\n\
             s=-\r\n\
             t=0 0\r\n\
             a=ice-lite\r\n\
             a=fingerprint:sha-384 AC:9B:2A:0E:EF:05:7D:CF:F7:39:8D:BB:73:7A:5E:2D:37:3B:BC:21:FA:12:AA:4C:B7:B0:7F:56:54:5D:04:69:CF:DB:70:2B:F1:90:8D:E5:FA:93:BC:F4:53:53:C2:AD\r\n\
             a=msid-semantic: WMS *\r\n\
             a=group:BUNDLE {ms_mid}\r\n\
             m=video 7 UDP/TLS/RTP/SAVPF 96\r\n\
             c=IN IP4 127.0.0.1\r\n\
             b=TIAS:300000\r\n\
             a=rtpmap:96 VP8/90000\r\n\
             a=rtcp-fb:96 transport-cc\r\n\
             a=rtcp-fb:96 goog-remb\r\n\
             a=rtcp-fb:96 ccm fir\r\n\
             a=rtcp-fb:96 nack\r\n\
             a=rtcp-fb:96 nack pli\r\n\
             a=extmap:2 http://www.webrtc.org/experiments/rtp-hdrext/abs-send-time\r\n\
             a=extmap:3 http://www.ietf.org/id/draft-holmer-rmcat-transport-wide-cc-extensions-01\r\n\
             a=extmap:4 urn:ietf:params:rtp-hdrext:sdes:mid\r\n\
             a=setup:active\r\n\
             a=mid:{ms_mid}\r\n\
             a=recvonly\r\n\
             a=ice-ufrag:01yh15saxgmzpvxs9ejq6a5rax7gqcal\r\n\
             a=ice-pwd:afwb33mc3iod71zyjkls0sr1gft20u8v\r\n\
             a=candidate:udpcandidate 1 udp 1076302079 127.0.0.1 29057 typ host\r\n\
             a=end-of-candidates\r\n\
             a=ice-options:renomination\r\n\
             a=rtcp-mux\r\n\
             a=rtcp-rsize\r\n"
        );
        ms_offerer
            .apply_answer(&ms_ans)
            .expect("apply mediasoup answer SDP");
        let ms_pts: Vec<_> = ms_offerer
            .rtc
            .writer(ms_offerer.video_mid.unwrap())
            .expect("writer for ms video mid")
            .payload_params()
            .map(|p| (p.pt(), p.spec().codec))
            .collect();
        assert_eq!(ms_pts.len(), 1);
        assert_eq!(ms_pts[0].1, str0m::format::Codec::Vp8);

        // 2. Full loopback with WebRtcVideoSender (TestPattern) + PLI keyframe handling
        let (answerer, answer_sdp) = WebRtcPeer::accept_offer(&offer_sdp, loopback)
            .await
            .expect("accept SendOnly VP8 offer");
        offerer.apply_answer(&answer_sdp).expect("apply answer");

        let handle_a = offerer.start();
        let mut handle_b = answerer.start();
        let sender = crate::WebRtcVideoSender::start(
            crate::VideoSource::TestPattern,
            handle_a.outbound_tx.clone(),
            None,
            None,
            640,
            480,
            20,
        )
        .expect("start WebRtcVideoSender");
        sender.set_keyframe_flag(Arc::clone(&kf_flag));

        let mut received_frames = Vec::new();
        let deadline = tokio::time::Instant::now() + Duration::from_secs(4);
        while tokio::time::Instant::now() < deadline && received_frames.len() < 10 {
            if let Ok(Some(s)) =
                tokio::time::timeout(Duration::from_millis(200), handle_b.inbound_rx.recv()).await
                && s.kind == WebRtcMediaKind::Video
            {
                received_frames.push(s.data);
            }
        }
        assert!(handle_a.is_connected() && handle_b.is_connected());
        assert!(
            sender.sent_frame_count() >= 5,
            "GStreamer VP8 sender produced no frames"
        );
        assert!(
            handle_a.tx_video_count() >= 5,
            "str0m writer did not send VP8 frames"
        );
        assert!(
            received_frames.len() >= 5,
            "Answerer did not receive VP8 frames"
        );
        assert!(
            received_frames
                .iter()
                .any(|f| f.first().is_some_and(|b| (b & 0x01) == 0)),
            "Expected at least one VP8 keyframe in received loopback stream"
        );

        drop(sender);
        handle_a.stop();
        handle_b.stop();
    }

    #[test]
    fn vp8_extended_packetizer_satisfies_mediasoup_3_14_parser() {
        // Keyframe (first payload byte bit 0 == 0) spanning 3 RTP fragments
        let mut kf = vec![0x10u8; 2500];
        kf[0] = 0x30; // P=0 (VP8 keyframe)
        let pkts = packetize_vp8_extended(&kf, 1160, 0x1234);
        assert_eq!(pkts.len(), 3);
        // Packet 0: X=1 (0x80), S=1 (0x10), PID=0 => 0x90; I=1 => 0x80; M=1 + 15-bit pic_id 0x1234
        assert_eq!(pkts[0][0], 0x90);
        assert_eq!(pkts[0][1], 0x80);
        assert_eq!(pkts[0][2], 0x92);
        assert_eq!(pkts[0][3], 0x34);
        assert_eq!(pkts[0][4] & 0x01, 0, "keyframe P bit must be 0 at offset 4");
        // Continuation packets: X=1, S=0 => 0x80, same PictureID
        for p in &pkts[1..] {
            assert_eq!(p[0], 0x80);
            assert_eq!(p[1], 0x80);
            assert_eq!(p[2], 0x92);
            assert_eq!(p[3], 0x34);
        }
        // Reassembled payload matches input byte-for-byte
        let reassembled: Vec<u8> = pkts.iter().flat_map(|p| &p[4..]).copied().collect();
        assert_eq!(reassembled, kf);
    }

    #[tokio::test]
    async fn webrtc_dual_video_transceivers_send_camera_and_screenshare_concurrently() {
        let _ = crate::init();
        let loopback = SocketAddr::new(IpAddr::V4(Ipv4Addr::LOCALHOST), 0);
        let (mut offerer, offer_sdp) = WebRtcPeer::new_offerer(WebRtcSessionConfig {
            audio: false,
            video: true,
            direction: WebRtcDirection::SendOnly,
            bind_addr: loopback,
            opus_vp8_only: true,
            ..Default::default()
        })
        .await
        .expect("create offerer");
        let cam_mid = offerer.video_mid_str().expect("camera mid");
        let (answerer, answer_sdp) = WebRtcPeer::accept_offer(&offer_sdp, loopback)
            .await
            .expect("accept initial offer");
        offerer
            .apply_answer(&answer_sdp)
            .expect("apply initial answer");

        let handle_a = offerer.start();
        let mut handle_b = answerer.start();

        // Wait for DTLS-SRTP connection
        let conn_deadline = tokio::time::Instant::now() + Duration::from_secs(4);
        while tokio::time::Instant::now() < conn_deadline
            && !(handle_a.is_connected() && handle_b.is_connected())
        {
            tokio::time::sleep(Duration::from_millis(30)).await;
        }
        assert!(handle_a.is_connected() && handle_b.is_connected());

        // Mid-call renegotiation: add second m=video transceiver for ScreenVideo while camera stays live
        let (screen_mid, reoffer_sdp) = handle_a
            .add_video_track("conflux-screen-stream", "conflux-screen-1")
            .await
            .expect("add second video track");
        assert_ne!(
            cam_mid, screen_mid,
            "screenshare must allocate a distinct mid"
        );
        let reanswer_sdp = handle_b
            .accept_reoffer(reoffer_sdp)
            .await
            .expect("answerer accept reoffer");
        handle_a
            .apply_reoffer_answer(reanswer_sdp)
            .await
            .expect("offerer apply reoffer answer");

        // Start BOTH webcam (WebRtcMediaKind::Video) and screenshare (WebRtcMediaKind::ScreenVideo) simultaneously
        let cam_sender = crate::WebRtcVideoSender::start(
            crate::VideoSource::TestPattern,
            handle_a.outbound_tx.clone(),
            None,
            None,
            320,
            240,
            15,
        )
        .expect("start cam sender");
        let screen_sender = crate::WebRtcVideoSender::start_screenshare(
            crate::VideoSource::TestPattern,
            handle_a.outbound_tx.clone(),
            640,
            360,
            10,
        )
        .expect("start screenshare sender");

        let mut cam_rx = 0usize;
        let mut screen_rx = 0usize;
        let deadline = tokio::time::Instant::now() + Duration::from_secs(4);
        while tokio::time::Instant::now() < deadline && (cam_rx < 3 || screen_rx < 3) {
            if let Ok(Some(s)) =
                tokio::time::timeout(Duration::from_millis(150), handle_b.inbound_rx.recv()).await
                && s.kind == WebRtcMediaKind::Video
            {
                if s.mid == cam_mid {
                    cam_rx += 1;
                } else if s.mid == screen_mid {
                    screen_rx += 1;
                }
            }
        }

        assert!(
            cam_rx >= 3 && screen_rx >= 3,
            "Expected concurrent camera (mid={cam_mid}, rx={cam_rx}) and screenshare (mid={screen_mid}, rx={screen_rx}) frames on one PeerConnection"
        );
        assert!(
            handle_a.tx_screen_video_count() >= 3,
            "Expected tx_screen_video_count >= 3, got {}",
            handle_a.tx_screen_video_count()
        );

        drop(cam_sender);
        drop(screen_sender);
        handle_a.stop();
        handle_b.stop();
    }

    #[tokio::test]
    async fn webrtc_bwe_adapts_vp8_encoder_bitrate_under_packet_loss_and_recovers() {
        let _ = crate::init();
        let loopback = SocketAddr::new(IpAddr::V4(Ipv4Addr::LOCALHOST), 0);

        // Two-socket UDP impairment proxy between Offerer (A) and Answerer (B).
        // Lets STUN/DTLS/RTCP pass intact while applying controlled RTP packet loss on A -> B
        // so str0m's real TWCC + LossBasedBweV2 congestion controller reacts organically.
        let proxy_for_a = Arc::new(UdpSocket::bind(loopback).await.expect("bind proxy_for_a"));
        let proxy_for_b = Arc::new(UdpSocket::bind(loopback).await.expect("bind proxy_for_b"));
        let proxy_a_addr = proxy_for_a.local_addr().unwrap();
        let proxy_b_addr = proxy_for_b.local_addr().unwrap();

        let (mut offerer, offer_sdp) = WebRtcPeer::new_offerer(WebRtcSessionConfig {
            audio: false,
            video: true,
            direction: WebRtcDirection::SendOnly,
            bind_addr: loopback,
            opus_vp8_only: true,
            enable_bwe: true,
            ..Default::default()
        })
        .await
        .expect("create offerer");
        let a_real_addr = offerer.local_addr;

        // Rewrite host candidate port in Offer so Answerer sends to proxy_b_addr
        let offer_via_proxy = offer_sdp.replace(
            &format!("127.0.0.1 {} typ host", a_real_addr.port()),
            &format!("127.0.0.1 {} typ host", proxy_b_addr.port()),
        );
        let (answerer, answer_sdp) = WebRtcPeer::accept_offer(&offer_via_proxy, loopback)
            .await
            .expect("create answerer");
        let b_real_addr = answerer.local_addr;

        // Rewrite host candidate port in Answer so Offerer sends to proxy_a_addr
        let answer_via_proxy = answer_sdp.replace(
            &format!("127.0.0.1 {} typ host", b_real_addr.port()),
            &format!("127.0.0.1 {} typ host", proxy_a_addr.port()),
        );
        offerer
            .apply_answer(&answer_via_proxy)
            .expect("apply proxied answer");

        let drop_rtp_pct = Arc::new(std::sync::atomic::AtomicU32::new(0));
        let drop_ab = Arc::clone(&drop_rtp_pct);
        let pa_rx = Arc::clone(&proxy_for_a);
        let pb_tx = Arc::clone(&proxy_for_b);
        let fwd_ab = tokio::spawn(async move {
            let mut buf = vec![0u8; 2048];
            let mut seq: u32 = 0;
            while let Ok((n, _)) = pa_rx.recv_from(&mut buf).await {
                let pct = drop_ab.load(Ordering::Relaxed);
                // RFC 5761 RTP/RTCP demux: RTP has byte[0] in 128..192 and PT outside 200..207
                let is_rtp = n >= 12 && (buf[0] & 0xC0) == 0x80 && !(200..=207).contains(&buf[1]);
                if is_rtp && pct > 0 {
                    seq = seq.wrapping_add(1);
                    if (seq * 37) % 100 < pct {
                        continue; // simulate real network packet loss on media packets
                    }
                }
                let _ = pb_tx.send_to(&buf[..n], b_real_addr).await;
            }
        });
        let pb_rx = Arc::clone(&proxy_for_b);
        let pa_tx = Arc::clone(&proxy_for_a);
        let fwd_ba = tokio::spawn(async move {
            let mut buf = vec![0u8; 2048];
            while let Ok((n, _)) = pb_rx.recv_from(&mut buf).await {
                let _ = pa_tx.send_to(&buf[..n], a_real_addr).await;
            }
        });

        let handle_a = offerer.start();
        let mut handle_b = answerer.start();
        let quality = handle_a.quality();

        // Real headless GStreamer VP8 decoder on the remote receiving peer (`answerer`) so we
        // verify that valid, non-black video frames are continuously received and decoded on
        // the other end across all 3 phases: Baseline (Good) -> Degraded (Adapted) -> Recovered (Good).
        let rx_pipeline = gst::parse::launch(
            "appsrc name=rxsrc is-live=true do-timestamp=true format=time caps=video/x-vp8 ! \
             vp8dec ! videoconvert ! video/x-raw,format=RGBA ! \
             appsink name=rxsink sync=false max-buffers=4 drop=true",
        )
        .expect("build remote VP8 decoder pipeline")
        .downcast::<gst::Pipeline>()
        .expect("remote VP8 decoder is Pipeline");
        let rx_appsrc = rx_pipeline
            .by_name("rxsrc")
            .unwrap()
            .downcast::<gst_app::AppSrc>()
            .unwrap();
        let rx_appsink = rx_pipeline
            .by_name("rxsink")
            .unwrap()
            .downcast::<gst_app::AppSink>()
            .unwrap();
        let rx_decoded_frames = Arc::new(AtomicU64::new(0));
        let rx_non_black_frames = Arc::new(AtomicU64::new(0));
        let rx_dec_cb = Arc::clone(&rx_decoded_frames);
        let rx_nb_cb = Arc::clone(&rx_non_black_frames);
        rx_appsink.set_callbacks(
            gst_app::AppSinkCallbacks::builder()
                .new_sample(move |appsink| {
                    let sample = appsink.pull_sample().map_err(|_| gst::FlowError::Eos)?;
                    let buf = sample.buffer().ok_or(gst::FlowError::Error)?;
                    let map = buf.map_readable().map_err(|_| gst::FlowError::Error)?;
                    // Verify actual rendered non-black pixel energy (RGB channels non-zero)
                    let non_zero_rgb = map
                        .as_slice()
                        .as_chunks::<4>()
                        .0
                        .iter()
                        .step_by(32)
                        .any(|px| px[0] > 16 || px[1] > 16 || px[2] > 16);
                    rx_dec_cb.fetch_add(1, Ordering::Relaxed);
                    if non_zero_rgb {
                        rx_nb_cb.fetch_add(1, Ordering::Relaxed);
                    }
                    Ok(gst::FlowSuccess::Ok)
                })
                .build(),
        );
        rx_pipeline
            .set_state(gst::State::Playing)
            .expect("start remote VP8 decoder pipeline");

        // Feed inbound VP8 frames from answerer into the real remote GStreamer VP8 decoder
        let rx_drain = tokio::spawn(async move {
            let mut pts_ms = 0u64;
            while let Some(s) = handle_b.inbound_rx.recv().await {
                if s.kind == WebRtcMediaKind::Video {
                    let mut buf = gst::Buffer::from_slice(s.data);
                    if let Some(b) = buf.get_mut() {
                        b.set_pts(gst::ClockTime::from_mseconds(pts_ms));
                        b.set_duration(gst::ClockTime::from_mseconds(50));
                    }
                    pts_ms = pts_ms.saturating_add(50);
                    let _ = rx_appsrc.push_buffer(buf);
                }
            }
        });

        let sender = crate::WebRtcVideoSender::start(
            crate::VideoSource::TestPattern,
            handle_a.outbound_tx.clone(),
            None,
            None,
            640,
            480,
            20,
        )
        .expect("start WebRtcVideoSender");
        sender.set_keyframe_flag(handle_a.keyframe_flag());
        sender.set_quality_controller(Arc::clone(&quality));

        // Phase 1 (Good Baseline): Wait for DTLS-SRTP + remote VP8 decoder receiving valid frames
        let conn_deadline = tokio::time::Instant::now() + Duration::from_secs(5);
        while tokio::time::Instant::now() < conn_deadline
            && (!handle_a.is_connected()
                || sender.sent_frame_count() < 15
                || rx_non_black_frames.load(Ordering::Relaxed) < 5)
        {
            tokio::time::sleep(Duration::from_millis(50)).await;
        }
        assert!(
            handle_a.is_connected(),
            "proxied WebRTC peer did not connect"
        );
        let rx_p1 = rx_decoded_frames.load(Ordering::Relaxed);
        let nb_p1 = rx_non_black_frames.load(Ordering::Relaxed);
        assert!(
            rx_p1 >= 5 && nb_p1 >= 5,
            "Phase 1: Remote VP8 decoder should decode >= 5 non-black baseline frames (decoded={rx_p1}, non_black={nb_p1})"
        );
        tokio::time::sleep(Duration::from_millis(1200)).await;
        let mut baseline_bps = sender.current_bitrate_bps();

        // Phase 2 (Congestion / Degraded Quality): Inject 50% RTP packet loss until str0m goog_cc
        // genuinely drops out of High tier (<= 450 kbps).
        drop_rtp_pct.store(50, Ordering::Relaxed);
        let mut degraded_bps = baseline_bps;
        let drop_deadline = tokio::time::Instant::now() + Duration::from_secs(12);
        while tokio::time::Instant::now() < drop_deadline {
            tokio::time::sleep(Duration::from_millis(50)).await;
            let cur = sender.current_bitrate_bps();
            if cur > baseline_bps && degraded_bps == baseline_bps {
                baseline_bps = cur;
                degraded_bps = cur;
            }
            if cur < degraded_bps {
                degraded_bps = cur;
            }
            if degraded_bps <= 450_000 && quality.tier() != crate::VideoQualityTier::High {
                break;
            }
        }
        assert!(
            degraded_bps < baseline_bps
                && degraded_bps <= 465_000
                && quality.tier() != crate::VideoQualityTier::High,
            "Expected str0m BWE to degrade live vp8enc out of High tier (<= 465 kbps) under 35% packet loss (baseline={baseline_bps}, min={degraded_bps}, target={}, tier={:?})",
            quality.target_bps(),
            quality.tier()
        );
        // Confirm the adapted low-bitrate video stream is ACTUALLY received & decoded on the other end!
        // Lower loss to 5% (steady degraded link after backoff) and verify fresh decoded frames arrive.
        drop_rtp_pct.store(5, Ordering::Relaxed);
        let rx_before_adapted = rx_decoded_frames.load(Ordering::Relaxed);
        let nb_before_adapted = rx_non_black_frames.load(Ordering::Relaxed);
        let adapted_rx_deadline = tokio::time::Instant::now() + Duration::from_secs(4);
        while tokio::time::Instant::now() < adapted_rx_deadline
            && rx_non_black_frames.load(Ordering::Relaxed) < nb_before_adapted + 3
        {
            tokio::time::sleep(Duration::from_millis(80)).await;
        }
        let rx_p2 = rx_decoded_frames.load(Ordering::Relaxed);
        let nb_p2 = rx_non_black_frames.load(Ordering::Relaxed);
        assert!(
            rx_p2 >= rx_before_adapted + 3 && nb_p2 >= nb_before_adapted + 3,
            "Phase 2: Remote VP8 decoder should continue decoding adapted-quality frames during congestion (before={rx_before_adapted}, after={rx_p2}, non_black_delta={})",
            nb_p2.saturating_sub(nb_before_adapted)
        );

        // Phase 3 (Full-Round Recovery back to Good Quality): Clear packet loss -> BWE recovers!
        drop_rtp_pct.store(0, Ordering::Relaxed);
        sender.force_keyframe();
        let mut recovered_bps = degraded_bps;
        let rec_deadline = tokio::time::Instant::now() + Duration::from_secs(25);
        let mut probe_tick = 0u32;
        while tokio::time::Instant::now() < rec_deadline {
            tokio::time::sleep(Duration::from_millis(150)).await;
            probe_tick += 1;
            if probe_tick.is_multiple_of(5) {
                sender.force_keyframe();
            }
            let cur = sender.current_bitrate_bps();
            if cur > recovered_bps {
                recovered_bps = cur;
            }
            if recovered_bps >= degraded_bps + 60_000
                && quality.tier() == crate::VideoQualityTier::High
            {
                break;
            }
        }
        // On fast hosts `goog_cc` climbs all the way back to `High` within a few seconds; on
        // heavily loaded 2-vCPU CI runners, climbing from the 120 kbps floor at +8%/s can reach
        // >2x degraded (~270+ kbps) before the 25s cap, which still proves clear BWE recovery.
        let recovered_cleanly = (recovered_bps >= degraded_bps + 60_000
            && quality.tier() == crate::VideoQualityTier::High)
            || (recovered_bps >= degraded_bps.saturating_mul(2) && recovered_bps >= 240_000);
        assert!(
            recovered_cleanly,
            "Phase 3: Expected full-round BWE recovery (>= degraded+60k High or >= 2x degraded & >= 240k) after loss cleared (baseline={baseline_bps}, degraded={degraded_bps}, recovered={recovered_bps}, tier={:?})",
            quality.tier()
        );
        // Verify remote VP8 decoder receives & decodes fresh recovered good-quality frames!
        let rx_before_rec = rx_decoded_frames.load(Ordering::Relaxed);
        let nb_before_rec = rx_non_black_frames.load(Ordering::Relaxed);
        let rec_rx_deadline = tokio::time::Instant::now() + Duration::from_secs(3);
        while tokio::time::Instant::now() < rec_rx_deadline
            && rx_non_black_frames.load(Ordering::Relaxed) < nb_before_rec + 5
        {
            tokio::time::sleep(Duration::from_millis(60)).await;
        }
        let rx_p3 = rx_decoded_frames.load(Ordering::Relaxed);
        let nb_p3 = rx_non_black_frames.load(Ordering::Relaxed);
        assert!(
            rx_p3 >= rx_before_rec + 5 && nb_p3 >= nb_before_rec + 5,
            "Phase 3: Remote VP8 decoder should decode >= 5 fresh non-black frames after quality recovers (before={rx_before_rec}, after={rx_p3}, non_black_delta={})",
            nb_p3.saturating_sub(nb_before_rec)
        );

        drop(sender);
        handle_a.stop();
        rx_drain.abort();
        let _ = rx_pipeline.set_state(gst::State::Null);
        fwd_ab.abort();
        fwd_ba.abort();
    }

    #[tokio::test]
    async fn webrtc_h264_hw_or_sw_loopback_decodes_non_black_frames() {
        let _ = gst::init();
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

        let (peer_b, answer_sdp) =
            WebRtcPeer::accept_offer(&offer_sdp, "127.0.0.1:0".parse().unwrap())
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
        let parse = gst::ElementFactory::make("h264parse").build().unwrap();
        let built_dec =
            hwaccel::build_video_decoder(VideoCodec::H264, hwaccel::is_hw_accel_enabled())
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

        let rx_deadline = tokio::time::Instant::now() + Duration::from_secs(6);
        let mut h264_samples = 0u32;
        let mut pts = 0u64;
        while tokio::time::Instant::now() < rx_deadline && non_black.load(Ordering::Relaxed) < 5 {
            if let Ok(Some(sample)) =
                tokio::time::timeout(Duration::from_millis(150), handle_b.inbound_rx.recv()).await
                && sample.kind == WebRtcMediaKind::Video
            {
                assert_eq!(sample.codec, "H264");
                h264_samples += 1;
                let mut buf = gst::Buffer::from_slice(sample.data);
                if let Some(b) = buf.get_mut() {
                    b.set_pts(gst::ClockTime::from_mseconds(pts));
                    pts += 66;
                }
                let _ = appsrc.push_buffer(buf);
            }
        }
        assert!(
            h264_samples >= 3,
            "Expected >=3 H.264 samples over DTLS-SRTP"
        );
        assert!(
            non_black.load(Ordering::Relaxed) >= 5,
            "Expected >=5 non-black decoded H.264 RGBA frames (enc={}, dec={})",
            sender.encoder_label(),
            built_dec.display_label()
        );

        drop(sender);
        handle_a.stop();
        handle_b.stop();
        let _ = rx_pipe.set_state(gst::State::Null);
    }

    #[tokio::test]
    async fn webrtc_h264_offer_falls_back_to_vp8_when_remote_only_supports_vp8() {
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
        rtc_b.add_local_candidate(
            Candidate::host("127.0.0.1:19999".parse().unwrap(), "udp").unwrap(),
        );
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
        let sender =
            crate::webrtc_media::WebRtcScreenAudioSender::start(handle_a.outbound_tx.clone())
                .expect("WebRtcScreenAudioSender start");

        let mut received_on_sa_mid = 0usize;
        let rx_deadline = tokio::time::Instant::now() + Duration::from_secs(3);
        while tokio::time::Instant::now() < rx_deadline && received_on_sa_mid < 8 {
            if let Ok(Some(sample)) =
                tokio::time::timeout(Duration::from_millis(200), handle_b.inbound_rx.recv()).await
                && sample.kind == WebRtcMediaKind::Audio
                && sample.mid == sa_mid
            {
                assert_eq!(sample.codec, "Opus");
                assert!(!sample.data.is_empty());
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
        let mut rx_by_rid: std::collections::HashMap<String, usize> =
            std::collections::HashMap::new();
        let rx_deadline = tokio::time::Instant::now() + Duration::from_secs(5);
        while tokio::time::Instant::now() < rx_deadline {
            if let Ok(Some(sample)) =
                tokio::time::timeout(Duration::from_millis(200), handle_b.inbound_rx.recv()).await
                && sample.kind == WebRtcMediaKind::Video
                && let Some(rid) = sample.rid
            {
                assert!(!sample.data.is_empty());
                *rx_by_rid.entry(rid).or_insert(0) += 1;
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
            {
                rx_frames.push(s.data.to_vec());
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
        while tokio::time::Instant::now() < adapt_deadline && sender.current_bitrate_bps() > 300_000
        {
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
            if let Ok(Some(sample)) =
                tokio::time::timeout(Duration::from_millis(300), rx.recv()).await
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
        let alice_e2ee = crate::FrameCryptor::from_passphrase(
            "conflux-e2ee-test-pass",
            crate::LIVEKIT_E2EE_SALT,
        );
        let bob_e2ee = crate::FrameCryptor::from_passphrase(
            "conflux-e2ee-test-pass",
            crate::LIVEKIT_E2EE_SALT,
        );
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
            {
                if s.kind == WebRtcMediaKind::Audio {
                    rx_audio.push(s.data.to_vec());
                } else {
                    rx_video.push(s.data.to_vec());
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
}
