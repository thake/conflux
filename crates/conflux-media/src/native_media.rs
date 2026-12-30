//! Protocol-blind native media session contract for backends whose media pipelines run
//! directly on GStreamer transports (rather than exchanging encoded packets via
//! `conflux_core::ConferenceMediaBridge`).
//!
//! Keeps `conflux-ui` completely decoupled from protocol-specific transports, keys, ICE
//! agents, and screen-sharing engines while preserving zero-copy GStreamer sink paintables,
//! live device hot-switching, adaptive quality telemetry, and coalesced RGBA screen frames.

use crate::audio_dsp::SharedAudioProcessing;
use crate::effects::SharedBackgroundEffect;
use crate::screenshare::ScreenCastSession;
use conflux_rtc::AdaptiveVideoQuality;
use gstreamer as gst;
use std::sync::atomic::AtomicBool;
use std::sync::{Arc, Mutex};
use tokio::sync::mpsc;

/// Raw RGBA screen-share frame delivered via a coalesced slot so high-FPS streams never
/// back up the UI event loop.
#[derive(Debug)]
pub struct NativeMediaFrame {
    pub width: u32,
    pub height: u32,
    pub rgba: Vec<u8>,
}

/// Configuration supplied by the UI when activating a native media session on entering a call.
pub struct NativeMediaStartConfig {
    pub mic_device: Option<String>,
    pub speaker_device: Option<String>,
    pub camera_device: Option<String>,
    pub initial_mic_muted: bool,
    pub initial_speaker_muted: bool,
    pub initial_camera_wanted: bool,
    pub audio_dsp: SharedAudioProcessing,
    pub background_effect: SharedBackgroundEffect,
    pub can_audio: bool,
    pub can_video: bool,
    pub self_participant_id: Option<String>,
    pub local_display_name: String,
}

/// Protocol-agnostic events emitted by a running [`NativeMediaSession`] toward the UI.
#[derive(Debug)]
pub enum NativeMediaEvent {
    /// Local/remote audio pipeline started with the given initial microphone mute state.
    AudioStarted { mic_muted: bool },
    /// Remote video receiver is ready; `want_camera` requests starting the local camera.
    VideoReady { want_camera: bool },
    /// Local camera preview `gtk4paintablesink` element became available.
    LocalVideoPreview(gst::Element),
    /// Local camera stopped (e.g., error or remote stop).
    LocalVideoStopped,
    /// A new remote participant video stream is decoding onto `sink`.
    RemoteVideoAdded {
        stream_id: u32,
        label: String,
        sink: gst::Element,
    },
    /// A remote participant video stream ended.
    RemoteVideoRemoved { stream_id: u32 },
    /// A new coalesced pixel-based remote screen-share frame is ready in `slot`.
    ScreenShareFrameReady {
        slot: Arc<Mutex<Option<NativeMediaFrame>>>,
        pending: Arc<AtomicBool>,
    },
    /// A GStreamer-decoded remote screen-share stream is rendering onto `sink`.
    ScreenShareSinkReady(gst::Element),
    /// Outbound local screen sharing started successfully.
    ScreenShareLocalStarted {
        is_monitor: bool,
        position: Option<(i32, i32)>,
        portal_size: Option<(i32, i32)>,
        tooltip: String,
        status_notice: Option<String>,
    },
    /// Active screen share (local or remote) ended.
    ScreenShareStopped { stopped_local: bool },
    /// Starting or maintaining a local screen share failed.
    ScreenShareFailed(String),
    /// Local microphone mute state was changed by the server/host.
    LocalAudioMuted(bool),
    /// Informational system chat divider message.
    SystemNotice(String),
    /// Compact media status string (e.g. `"Connected (ICE / ...)"`).
    MediaStatus(String),
    /// Detailed tooltip for the connection status pill.
    StatusTooltip(String),
}

/// Snapshot of live audio, video, and screen-share telemetry for diagnostics & UI meters.
#[derive(Debug, Clone, Default)]
pub struct NativeMediaTelemetry {
    pub audio_active: bool,
    pub mic_muted: bool,
    pub speaker_muted: bool,
    pub local_speaking: bool,
    pub local_mic_level: f64,
    pub clipping_recently: bool,
    pub audio_stats_summary: String,
    pub audio_dsp_stats: Option<Arc<crate::AudioDspStats>>,
    pub camera_active: bool,
    pub tx_video_encoder_label: Option<String>,
    pub tx_video_bitrate_bps: Option<u32>,
    pub screen_sharing_local: bool,
    pub screen_share_label: Option<String>,
    pub screen_audio_active: bool,
    pub screen_audio_tx_packets: u64,
    pub rx_audio_frames: u64,
    pub rx_video_frames: u64,
    pub rx_screen_video_frames: u64,
    pub tx_video_quality: Option<Arc<AdaptiveVideoQuality>>,
}

/// Protocol-agnostic controller for backends that manage native GStreamer media pipelines
/// directly instead of routing encoded packets through `ConferenceMediaBridge`.
pub trait NativeMediaSession: Send + Sync {
    /// Starts media negotiation & transports for the active meeting (never called in Lobby).
    fn start(
        &self,
        rt: &tokio::runtime::Handle,
        cfg: NativeMediaStartConfig,
    ) -> mpsc::Receiver<NativeMediaEvent>;

    /// Updates local audio/video capability permissions mid-call.
    fn update_capabilities(&self, can_audio: bool, can_video: bool);

    /// Updates the resolved self participant ID and display name for self-vs-remote matching.
    fn update_self_identity(&self, self_id: Option<String>, display_name: String);

    /// Sets local microphone mute state; returns `true` if applied to an active audio transport.
    fn set_mic_muted(&self, muted: bool) -> bool;

    /// Sets local speaker mute state.
    fn set_speaker_muted(&self, muted: bool);

    /// Toggles local camera transmission. Returns `Ok(Some(preview_sink))` when started,
    /// `Ok(None)` when stopped, or `Err(msg)` if camera activation failed.
    fn set_camera_active(
        &self,
        rt: &tokio::runtime::Handle,
        active: bool,
        camera_device: Option<String>,
        effect: SharedBackgroundEffect,
    ) -> std::result::Result<Option<gst::Element>, String>;

    /// Hot-switches microphone and/or speaker devices mid-call.
    fn switch_audio_devices(
        &self,
        mic_device: Option<String>,
        speaker_device: Option<String>,
        switch_mic: bool,
        switch_speaker: bool,
    ) -> bool;

    /// Hot-switches the active camera device mid-call. Returns `Ok(Some(preview_sink))` on success,
    /// `Ok(None)` if no camera was active, or `Err(msg)` on failure.
    fn switch_camera_device(
        &self,
        camera_device: Option<String>,
        effect: SharedBackgroundEffect,
    ) -> std::result::Result<Option<gst::Element>, String>;

    /// Starts local screen sharing from a portal/X11 [`ScreenCastSession`].
    fn start_screenshare(
        &self,
        rt: &tokio::runtime::Handle,
        sc: ScreenCastSession,
        share_audio: bool,
        on_external_end: Box<dyn FnOnce() + Send + 'static>,
    ) -> std::result::Result<(), String>;

    /// Starts a synthetic test-pattern local screen share (used in headless `CONFLUX_FAKE_MEDIA` tests).
    fn start_fake_screenshare(
        &self,
        rt: &tokio::runtime::Handle,
        share_audio: bool,
    ) -> std::result::Result<(), String>;

    /// Stops any active local screen share.
    fn stop_screenshare(&self, rt: &tokio::runtime::Handle);

    /// Toggles desktop screen-share audio live mid-share (starting capture if not yet active).
    /// Returns the resulting `active` (`!muted`) state.
    fn toggle_screen_audio(&self) -> bool;

    /// Returns a lock-free/lightweight snapshot of active audio/video/screen telemetry.
    fn telemetry(&self) -> NativeMediaTelemetry;

    /// Tears down all active media pipelines & ICE agents while keeping the signaling session
    /// alive (used when transitioning to Lobby or Breakout rooms).
    fn teardown_media(&self, rt: &tokio::runtime::Handle);

    /// Full unconditional teardown on Leave or application exit.
    fn shutdown(&self, rt: &tokio::runtime::Handle);
}

/// Type-erased wrapper returned via `conflux_core::MeetingBackend::native_media_controller()`
/// so `conflux-core` stays free of GStreamer dependencies while `conflux-ui` downcasts to
/// [`NativeMediaController`] with zero protocol imports.
#[derive(Clone)]
pub struct NativeMediaController(pub Arc<dyn NativeMediaSession>);

impl NativeMediaController {
    pub fn new(session: Arc<dyn NativeMediaSession>) -> Self {
        Self(session)
    }

    pub fn session(&self) -> Arc<dyn NativeMediaSession> {
        Arc::clone(&self.0)
    }
}
