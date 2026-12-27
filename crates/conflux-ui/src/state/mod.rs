use crate::config::UserSettings;
use crate::presenter_window::PresenterWindow;
use conflux_media::{
    AdaptiveVideoQuality, AudioPipeline, MicLevelMonitor, MultiStreamVideoReceiver, RdpFrame,
    RemoteVideoStream, ScreenAudioCapture, ScreenCaptureSource, ScreenCastSession,
    SharedAudioProcessing, SharedBackgroundEffect, SrtpAudioTransport, SrtpEndpointConfig,
    SrtpVideoReceiver, SrtpVideoSender, VideoPipeline, WebRtcMicSender, WebRtcScreenAudioSender,
    WebRtcVideoSender,
};
use conflux_sfb::{AppSharingRole, NiceIceSession, SrtpKeyMaterial};
use gtk4::gdk;
use gtk4::prelude::*;
use gtk4::{Overlay, Picture, Window};
use std::collections::HashMap;
use std::rc::Rc;
use tracing::{error, info};

/// Returns `true` when a remote gallery tile represents a screen-share stream rather than a
/// participant webcam (covers primary `0x5353_0001` as well as additional concurrent SFU shares).
pub(crate) fn is_screen_share_tile(ssrc: u32, label: &str) -> bool {
    ssrc == 0x5353_0001 || label == "Screen Share" || label.ends_with("(Screen Share)")
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum LayoutMode {
    Gallery,
    Speaker,
    TopStrip,
    SideBySide,
    Focus,
}

impl LayoutMode {
    pub(crate) fn label(self) -> String {
        match self {
            LayoutMode::Gallery => crate::i18n::tr("view.gallery"),
            LayoutMode::Speaker => crate::i18n::tr("view.speaker"),
            LayoutMode::TopStrip => crate::i18n::tr("view.top_strip"),
            LayoutMode::SideBySide => crate::i18n::tr("view.side_by_side"),
            LayoutMode::Focus => crate::i18n::tr("view.focus"),
        }
    }

    pub(crate) fn as_key(self) -> &'static str {
        match self {
            LayoutMode::Gallery => "gallery",
            LayoutMode::Speaker => "speaker",
            LayoutMode::TopStrip => "top_strip",
            LayoutMode::SideBySide => "side_by_side",
            LayoutMode::Focus => "focus",
        }
    }

    pub(crate) fn from_key(key: &str) -> Self {
        match key {
            "speaker" => LayoutMode::Speaker,
            "top_strip" => LayoutMode::TopStrip,
            "side_by_side" => LayoutMode::SideBySide,
            "focus" => LayoutMode::Focus,
            _ => LayoutMode::Gallery,
        }
    }
}

#[derive(Clone)]
pub(crate) struct RemoteTileData {
    pub(crate) ssrc: u32,
    /// Optional WebRTC SDP `mid` (set for LiveKit / BBB / CMS WebRTC tracks so the stage
    /// can report rendered tile dimensions for receive-side simulcast / Adaptive Stream).
    pub(crate) mid: Option<String>,
    pub(crate) label: String,
    pub(crate) paintable: gdk::Paintable,
}

#[derive(Debug)]
pub(crate) enum UiMsg {
    ProbeResult {
        probe_gen: u64,
        result: Result<String, String>,
    },
    JoinError(String),
    Conference(conflux_core::ConferenceEvent),
    CapabilitiesUpdated(conflux_core::Capabilities),
    ProtocolBadge(String),
    MediaStatus(String),
    SrtpAudioReady {
        local_rx_port: u16,
        remote_tx_port: u16,
        remote_key: [u8; 30],
        local_ssrc: u32,
    },
    SrtpVideoReady {
        local_rx_port: u16,
        remote_tx_port: u16,
        remote_key: [u8; 30],
        payload_type: u8,
        local_ssrc: u32,
        video_quality: Option<std::sync::Arc<AdaptiveVideoQuality>>,
    },
    ScreenCastReady(Result<ScreenCastSession, String>),
    ScreenCastEndedExternally,
    GalleryStreamAdded(RemoteVideoStream),
    GalleryStreamLabeledAdded {
        stream: RemoteVideoStream,
        mid: Option<String>,
        label: String,
    },
    GalleryStreamRemoved(u32),
    SwitchToBreakoutRoom {
        room_name: String,
        join_url: String,
    },
    ReturnToMainRoom,
    WebRtcMediaReady {
        start_gen: u64,
        bridge: conflux_core::ConferenceMediaBridge,
    },
    WebRtcMediaFailed {
        start_gen: u64,
    },
    WebRtcVideoCodecChanged(conflux_media::VideoCodec),
    WebRtcSimulcastChanged(Vec<String>),
    WebRtcSpeakers(Vec<String>),
    RdpScreenFrameReady {
        slot: std::sync::Arc<std::sync::Mutex<Option<RdpFrame>>>,
        pending: std::sync::Arc<std::sync::atomic::AtomicBool>,
    },
    VbssMediaReady {
        role: AppSharingRole,
        local_rx_port: u16,
        remote_tx_port: u16,
        local_key: [u8; 30],
        remote_key: [u8; 30],
        payload_type: u8,
        local_ssrc: u32,
        vsr_task: Option<AbortOnDropTask>,
        video_quality: Option<std::sync::Arc<AdaptiveVideoQuality>>,
    },
    RdpScreenStopped,
    ChatSendFailed {
        text: String,
        error: String,
    },
    RaiseHandFailed {
        reverted_to: bool,
        error: String,
    },
    ActionErrorToast(String),
    BreakoutBroadcastFailed {
        text: String,
        error: String,
    },
    PollCreateFailed {
        question: String,
        error: String,
    },
    SessionScoped {
        session_gen: u64,
        msg: Box<UiMsg>,
    },
    Quit,
}

/// RAII wrapper that aborts a spawned `JoinHandle` if dropped before being explicitly taken
/// (e.g., when a stale `UiMsg::SessionScoped` containing `VbssMediaReady` is discarded).
#[derive(Debug)]
pub(crate) struct AbortOnDropTask(Option<tokio::task::JoinHandle<()>>);

impl AbortOnDropTask {
    pub(crate) fn new(handle: tokio::task::JoinHandle<()>) -> Self {
        Self(Some(handle))
    }

    pub(crate) fn into_handle(mut self) -> tokio::task::JoinHandle<()> {
        self.0.take().expect("AbortOnDropTask handle already taken")
    }
}

impl Drop for AbortOnDropTask {
    fn drop(&mut self) {
        if let Some(h) = self.0.take() {
            h.abort();
        }
    }
}

pub(crate) struct BreakoutTimerEntry {
    pub(crate) participant_count: usize,
    pub(crate) deadline: Option<std::time::Instant>,
    pub(crate) duration_secs: u32,
    pub(crate) meta_label: gtk4::Label,
}

pub(crate) fn format_breakout_countdown(remaining_secs: u64) -> String {
    let hours = remaining_secs / 3600;
    let mins = (remaining_secs % 3600) / 60;
    let secs = remaining_secs % 60;
    if hours > 0 {
        format!("{hours}:{mins:02}:{secs:02}")
    } else {
        format!("{mins:02}:{secs:02}")
    }
}

pub(crate) struct VbssSessionSlot {
    pub(crate) nice: NiceIceSession,
    pub(crate) role: AppSharingRole,
    pub(crate) local_key: SrtpKeyMaterial,
    pub(crate) target_msi: Option<u32>,
}

pub(crate) struct MediaState {
    pub(crate) audio: Option<AudioPipeline>,
    pub(crate) srtp_audio: Option<SrtpAudioTransport>,
    pub(crate) srtp_video_rx: Option<MultiStreamVideoReceiver>,
    pub(crate) remote_tiles: Vec<RemoteTileData>,
    pub(crate) roster_participants: Vec<(String, String)>,
    pub(crate) participant_meta: HashMap<String, (String, String, bool)>,
    pub(crate) self_participant_id: Option<String>,
    pub(crate) local_display_name: String,
    pub(crate) has_unread_poll: bool,
    pub(crate) webrtc_mic_wanted_muted: bool,
    pub(crate) layout_mode: LayoutMode,
    pub(crate) pinned_ssrcs: Vec<u32>,
    pub(crate) hide_self_view: bool,
    pub(crate) hide_non_video: bool,
    pub(crate) hide_whiteboard: bool,
    pub(crate) screen_popped_out: bool,
    pub(crate) popout_window: Option<Window>,
    pub(crate) presenter_window: Option<Rc<PresenterWindow>>,
    pub(crate) srtp_video_tx: Option<SrtpVideoSender>,
    pub(crate) srtp_video_quality: Option<std::sync::Arc<AdaptiveVideoQuality>>,
    pub(crate) video_tx_port: Option<u16>,
    pub(crate) video_payload_type: u32,
    pub(crate) local_audio_ssrc: Option<u32>,
    pub(crate) local_video_ssrc: Option<u32>,
    pub(crate) sdp_version: u32,
    pub(crate) av_started: bool,
    pub(crate) app_sharing_started: bool,
    pub(crate) rdp_active: bool,
    pub(crate) rdp_task: Option<tokio::task::JoinHandle<()>>,
    pub(crate) vbss_video_tx: Option<SrtpVideoSender>,
    pub(crate) vbss_video_rx: Option<SrtpVideoReceiver>,
    pub(crate) vbss_vsr_task: Option<tokio::task::JoinHandle<()>>,
    pub(crate) vbss_slot: std::sync::Arc<tokio::sync::Mutex<Option<VbssSessionSlot>>>,
    pub(crate) local_audio_port: u16,
    pub(crate) local_srtp_key: SrtpKeyMaterial,
    pub(crate) local_video_srtp_key: SrtpKeyMaterial,
    pub(crate) video: Option<VideoPipeline>,
    pub(crate) screencast: Option<ScreenCastSession>,
    pub(crate) screen_capture: Option<ScreenCaptureSource>,
    pub(crate) fake_screen_sharing: bool,
    pub(crate) selected_mic: Option<String>,
    pub(crate) selected_speaker: Option<String>,
    pub(crate) selected_camera: Option<String>,
    pub(crate) audio_endpoint: Option<(u16, u16, [u8; 30])>,
    pub(crate) prejoin_join_muted: bool,
    pub(crate) prejoin_cam_wanted: bool,
    pub(crate) unread_chat_count: usize,
    pub(crate) active_speaker_name: Option<String>,
    /// Most-recently-active speakers (MRU front, bounded) so Minimal Presenter Mode keeps recent
    /// speakers visible even between speech bursts.
    pub(crate) recent_speakers: std::collections::VecDeque<String>,
    /// True when the main meeting window was auto-hidden upon starting a full-monitor screen share.
    pub(crate) main_window_hidden_for_share: bool,
    /// Keeps the `gtk4::Application` alive while `main_window` is hidden during full-monitor share.
    pub(crate) main_window_hold_guard: Option<gtk4::gio::ApplicationHoldGuard>,
    pub(crate) connected_since: Option<std::time::Instant>,
    pub(crate) prejoin_video: Option<VideoPipeline>,
    pub(crate) mic_monitor: Option<MicLevelMonitor>,
    pub(crate) screen_zoom: f64,
    pub(crate) rdp_resolution: Option<(u32, u32)>,
    pub(crate) ptt_active: bool,
    pub(crate) typing_users: HashMap<String, std::time::Instant>,
    pub(crate) raised_hands: std::collections::HashSet<String>,
    pub(crate) last_typing_sent: Option<std::time::Instant>,
    pub(crate) last_media_detail: String,
    pub(crate) settings: UserSettings,
    pub(crate) persist_settings: bool,
    pub(crate) background_effect: SharedBackgroundEffect,
    pub(crate) audio_dsp: SharedAudioProcessing,
    pub(crate) webrtc_echo_probe: Option<String>,
    pub(crate) webrtc_outbound_tx:
        Option<tokio::sync::mpsc::Sender<conflux_media::webrtc::WebRtcOutboundSample>>,
    pub(crate) webrtc_cmd_tx: Option<tokio::sync::mpsc::Sender<conflux_core::WebRtcMediaCommand>>,
    pub(crate) webrtc_keyframe_flag: Option<std::sync::Arc<std::sync::atomic::AtomicBool>>,
    pub(crate) webrtc_screen_keyframe_flag: Option<std::sync::Arc<std::sync::atomic::AtomicBool>>,
    pub(crate) webrtc_quality: Option<std::sync::Arc<AdaptiveVideoQuality>>,
    /// Dedicated HD bitrate controller for outbound screen share so webcam room-size thresholds
    /// (e.g. BBB 3.0 `cameraQualityThresholds`) never throttle shared desktop video to Low.
    pub(crate) webrtc_screen_quality: Option<std::sync::Arc<AdaptiveVideoQuality>>,
    pub(crate) webrtc_sfu_subscribed_mask: Option<std::sync::Arc<std::sync::atomic::AtomicU8>>,
    pub(crate) webrtc_e2ee: Option<conflux_media::SharedFrameCryptor>,
    pub(crate) notification_test_log: Vec<String>,
    pub(crate) webrtc_mic: Option<WebRtcMicSender>,
    pub(crate) webrtc_video_tx: Option<WebRtcVideoSender>,
    pub(crate) webrtc_screen_tx: Option<WebRtcVideoSender>,
    pub(crate) webrtc_screen_audio_mode: conflux_core::ScreenAudioMode,
    pub(crate) webrtc_screen_audio_tx: Option<WebRtcScreenAudioSender>,
    pub(crate) screen_audio_capture: Option<ScreenAudioCapture>,
    pub(crate) screen_audio_active: bool,
    pub(crate) webrtc_video_codec: conflux_media::VideoCodec,
    pub(crate) webrtc_simulcast_rids: Vec<String>,
    pub(crate) last_viewport_reports: HashMap<String, (u32, u32, bool, u32)>,
    pub(crate) webrtc_audio_rx_packets: std::sync::Arc<std::sync::atomic::AtomicU64>,
    pub(crate) webrtc_speaker_muted: std::sync::Arc<std::sync::atomic::AtomicBool>,
    pub(crate) webrtc_speaker_dev_tx: Option<tokio::sync::watch::Sender<Option<String>>>,
    pub(crate) webrtc_rx_task: Option<tokio::task::JoinHandle<()>>,
    pub(crate) webrtc_speakers_task: Option<tokio::task::JoinHandle<()>>,
    pub(crate) webrtc_media_started: bool,
    pub(crate) webrtc_media_pending: bool,
    pub(crate) stage_is_whiteboard: bool,
    pub(crate) breakout_timers: Vec<BreakoutTimerEntry>,
    pub(crate) breakout_active_name: Option<String>,
    pub(crate) breakout_active_deadline: Option<std::time::Instant>,
    /// Isolated video test pipeline for Settings -> "Test Local Video" (never touches meeting stage).
    pub(crate) settings_test_video: Option<VideoPipeline>,
    /// True while signaling or media is actively reconnecting (pauses timer overwrites & notification spam).
    pub(crate) is_reconnecting: bool,
    /// Preserves a server-sent disconnect reason (e.g., CMS `removedByHost`) across an immediate `Left`.
    pub(crate) last_disconnect_error: Option<String>,
    /// Prevents repeating the E2EE passphrase-mismatch banner every second.
    pub(crate) e2ee_mismatch_warned: bool,
    /// Active desktop session screen-sleep / suspend inhibition cookie (`gtk4::Application::inhibit`).
    pub(crate) inhibit_cookie: Option<u32>,
    /// Logical guard tracking whether screen-sleep / suspend inhibition is currently held for an active call.
    pub(crate) inhibit_active: bool,
}

impl Drop for MediaState {
    fn drop(&mut self) {
        if let Some(pop) = self.popout_window.take() {
            pop.set_child(None::<&gtk4::Widget>);
            pop.destroy();
        }
        if let Some(h) = self.vbss_vsr_task.take() {
            h.abort();
        }
        if let Some(h) = self.rdp_task.take() {
            h.abort();
        }
    }
}

impl MediaState {
    pub(crate) fn new_headless() -> Self {
        Self {
            audio: None,
            srtp_audio: None,
            srtp_video_rx: None,
            remote_tiles: Vec::new(),
            roster_participants: Vec::new(),
            participant_meta: HashMap::new(),
            self_participant_id: None,
            local_display_name: String::new(),
            has_unread_poll: false,
            webrtc_mic_wanted_muted: true,
            layout_mode: LayoutMode::Gallery,
            pinned_ssrcs: Vec::new(),
            hide_self_view: false,
            hide_non_video: false,
            hide_whiteboard: false,
            screen_popped_out: false,
            popout_window: None,
            presenter_window: None,
            srtp_video_tx: None,
            srtp_video_quality: None,
            video_tx_port: None,
            video_payload_type: 96,
            local_audio_ssrc: None,
            local_video_ssrc: None,
            sdp_version: 0,
            av_started: false,
            app_sharing_started: false,
            rdp_active: false,
            rdp_task: None,
            vbss_video_tx: None,
            vbss_video_rx: None,
            vbss_vsr_task: None,
            vbss_slot: std::sync::Arc::new(tokio::sync::Mutex::new(None)),
            local_audio_port: 54300,
            local_srtp_key: SrtpKeyMaterial::generate(),
            local_video_srtp_key: SrtpKeyMaterial::generate(),
            video: None,
            screencast: None,
            screen_capture: None,
            fake_screen_sharing: false,
            selected_mic: None,
            selected_speaker: None,
            selected_camera: None,
            audio_endpoint: None,
            prejoin_join_muted: true,
            prejoin_cam_wanted: false,
            unread_chat_count: 0,
            active_speaker_name: None,
            recent_speakers: std::collections::VecDeque::new(),
            main_window_hidden_for_share: false,
            main_window_hold_guard: None,
            connected_since: None,
            prejoin_video: None,
            mic_monitor: None,
            screen_zoom: 1.0,
            rdp_resolution: None,
            ptt_active: false,
            typing_users: HashMap::new(),
            raised_hands: std::collections::HashSet::new(),
            last_typing_sent: None,
            last_media_detail: "Not connected".into(),
            background_effect: conflux_media::new_shared_background_effect(
                conflux_media::BackgroundEffect::Off,
            ),
            audio_dsp: conflux_media::new_shared_audio_processing(
                conflux_media::AudioProcessingConfig::default(),
            ),
            webrtc_echo_probe: None,
            settings: UserSettings::default(),
            persist_settings: false,
            webrtc_outbound_tx: None,
            webrtc_cmd_tx: None,
            webrtc_keyframe_flag: None,
            webrtc_screen_keyframe_flag: None,
            webrtc_quality: None,
            webrtc_screen_quality: None,
            webrtc_sfu_subscribed_mask: None,
            webrtc_e2ee: None,
            notification_test_log: Vec::new(),
            webrtc_mic: None,
            webrtc_video_tx: None,
            webrtc_screen_tx: None,
            webrtc_screen_audio_mode: conflux_core::ScreenAudioMode::DedicatedTrack,
            webrtc_screen_audio_tx: None,
            screen_audio_capture: None,
            screen_audio_active: false,
            webrtc_video_codec: conflux_media::VideoCodec::Vp8,
            webrtc_simulcast_rids: Vec::new(),
            last_viewport_reports: HashMap::new(),
            webrtc_audio_rx_packets: std::sync::Arc::new(std::sync::atomic::AtomicU64::new(0)),
            webrtc_speaker_muted: std::sync::Arc::new(std::sync::atomic::AtomicBool::new(false)),
            webrtc_speaker_dev_tx: None,
            webrtc_rx_task: None,
            webrtc_speakers_task: None,
            webrtc_media_started: false,
            webrtc_media_pending: false,
            stage_is_whiteboard: false,
            breakout_timers: Vec::new(),
            breakout_active_name: None,
            breakout_active_deadline: None,
            settings_test_video: None,
            is_reconnecting: false,
            last_disconnect_error: None,
            e2ee_mismatch_warned: false,
            inhibit_cookie: None,
            inhibit_active: false,
        }
    }

    /// Acquires desktop screen-sleep & suspend inhibition while an active call is running.
    ///
    /// Uses `gtk4::Application::inhibit(IDLE | SUSPEND)` which bridges automatically to
    /// `org.freedesktop.portal.Inhibit` on Wayland/Flatpak and `org.gnome.SessionManager` on X11.
    /// Idempotent: calling twice while already inhibited is a no-op.
    pub(crate) fn acquire_call_inhibit(
        &mut self,
        app: &gtk4::Application,
        window: &gtk4::ApplicationWindow,
    ) {
        if self.inhibit_active {
            return;
        }
        let cookie = app.inhibit(
            Some(window),
            gtk4::ApplicationInhibitFlags::IDLE | gtk4::ApplicationInhibitFlags::SUSPEND,
            Some("Active video conference in Conflux"),
        );
        self.inhibit_cookie = if cookie != 0 { Some(cookie) } else { None };
        self.inhibit_active = true;
        info!(
            cookie,
            "Acquired screen-sleep and suspend inhibition for active call"
        );
    }

    /// Releases any previously acquired screen-sleep & suspend inhibition.
    /// Idempotent: safe to call multiple times on leave, disconnect, or window close.
    pub(crate) fn release_call_inhibit(&mut self, app: &gtk4::Application) {
        if let Some(cookie) = self.inhibit_cookie.take() {
            app.uninhibit(cookie);
            info!(
                cookie,
                "Released screen-sleep and suspend inhibition after call"
            );
        }
        self.inhibit_active = false;
    }

    /// Starts desktop / system audio capture for the active screen share if enabled in settings.
    ///
    /// - Dedicated-track protocols (BBB 4.0 LiveKit, Standalone LiveKit, BBB 3.0 SFU): starts a
    ///   stereo 96 kbps Opus [`WebRtcScreenAudioSender`] pushing `WebRtcMediaKind::ScreenAudio`.
    /// - Single-audio-track protocols (CMS Web Bridge 3, SfB 2019 SRTP): attaches a live
    ///   [`ScreenAudioCapture`] to the post-DSP, post-mic-mute [`conflux_media::ScreenAudioMixer`].
    pub(crate) fn start_screen_audio(&mut self) -> bool {
        if !self.settings.share_screen_audio {
            self.stop_screen_audio();
            return false;
        }
        self.start_screen_audio_forced()
    }

    pub(crate) fn start_screen_audio_forced(&mut self) -> bool {
        self.stop_screen_audio();
        if let Some(outbound_tx) = self.webrtc_outbound_tx.clone() {
            match self.webrtc_screen_audio_mode {
                conflux_core::ScreenAudioMode::DedicatedTrack => {
                    match WebRtcScreenAudioSender::start(outbound_tx) {
                        Ok(sa) => {
                            self.webrtc_screen_audio_tx = Some(sa);
                            self.screen_audio_active = true;
                            info!("Started dedicated WebRTC screen-share audio sender");
                            return true;
                        }
                        Err(e) => {
                            error!(error = %e, "Failed to start WebRTC screen-share audio sender");
                        }
                    }
                }
                conflux_core::ScreenAudioMode::MixIntoMainAudio => {
                    if let Some(mixer) = self
                        .webrtc_mic
                        .as_ref()
                        .map(WebRtcMicSender::screen_audio_mixer)
                    {
                        match ScreenAudioCapture::start(mixer) {
                            Ok(cap) => {
                                self.screen_audio_capture = Some(cap);
                                self.screen_audio_active = true;
                                self.sync_webrtc_server_mic_mute();
                                info!("Started post-DSP WebRTC mixed screen-share audio capture");
                                return true;
                            }
                            Err(e) => {
                                error!(error = %e, "Failed to start mixed WebRTC screen-share audio");
                            }
                        }
                    }
                }
            }
        } else if let Some(ref srtp) = self.srtp_audio {
            match ScreenAudioCapture::start(srtp.screen_audio_mixer()) {
                Ok(cap) => {
                    self.screen_audio_capture = Some(cap);
                    self.screen_audio_active = true;
                    info!("Started post-DSP SRTP mixed screen-share audio capture");
                    return true;
                }
                Err(e) => {
                    error!(error = %e, "Failed to start SRTP screen-share audio capture");
                }
            }
        }
        false
    }

    /// Stops any active desktop / system audio capture pipeline and flushes the mixer.
    pub(crate) fn stop_screen_audio(&mut self) {
        let was_active = self.screen_audio_active;
        self.webrtc_screen_audio_tx = None;
        self.screen_audio_capture = None;
        self.screen_audio_active = false;
        if was_active {
            self.sync_webrtc_server_mic_mute();
        }
    }

    /// Syncs the effective server-side audio-mute state to the active WebRTC backend.
    ///
    /// For `MixIntoMainAudio` backends (such as CMS Web Bridge 3 MCU), desktop audio shares the
    /// `Main` audio channel with the microphone; keeping the server-side channel unmuted while
    /// `screen_audio_active` is `true` ensures the MCU forwards shared desktop audio even when the
    /// presenter's local microphone is silenced (`WebRtcMicSender::is_muted() == true`).
    pub(crate) fn sync_webrtc_server_mic_mute(&self) {
        let mic_muted = self
            .webrtc_mic
            .as_ref()
            .is_none_or(WebRtcMicSender::is_muted);
        let effective_server_muted = if self.screen_audio_active
            && self.webrtc_screen_audio_mode == conflux_core::ScreenAudioMode::MixIntoMainAudio
        {
            false
        } else {
            mic_muted
        };
        if let Some(ref cmd_tx) = self.webrtc_cmd_tx {
            let _ = cmd_tx.try_send(conflux_core::WebRtcMediaCommand::SetMicMuted(
                effective_server_muted,
            ));
        }
    }

    /// Toggles shared screen audio live mid-share (e.g. from the Presenter companion bar).
    /// Returns the new `active` (`!muted`) state.
    pub(crate) fn toggle_screen_audio(&mut self) -> bool {
        if let Some(ref sa) = self.webrtc_screen_audio_tx {
            let next_muted = !sa.is_muted();
            sa.set_muted(next_muted);
            self.screen_audio_active = !next_muted;
            return self.screen_audio_active;
        }
        if let Some(ref cap) = self.screen_audio_capture {
            let next_muted = !cap.is_muted();
            cap.set_muted(next_muted);
            self.screen_audio_active = !next_muted;
            self.sync_webrtc_server_mic_mute();
            return self.screen_audio_active;
        }
        // User started sharing without system audio and enabled it live from the Presenter bar
        let started = self.start_screen_audio_forced();
        if started
            && self.webrtc_screen_audio_mode == conflux_core::ScreenAudioMode::DedicatedTrack
            && let Some(ref cmd_tx) = self.webrtc_cmd_tx
        {
            let (sw, sh) = self
                .screencast
                .as_ref()
                .map(|s| (u32::from(s.width), u32::from(s.height)))
                .unwrap_or((1280, 720));
            let _ = cmd_tx.try_send(conflux_core::WebRtcMediaCommand::SetScreenShareActive {
                active: true,
                width: sw,
                height: sh,
                has_audio: true,
            });
        }
        started
    }

    /// Number of encoded screen-audio packets (dedicated track) or captured 48 kHz chunks (mixed mode).
    pub(crate) fn screen_audio_tx_packets(&self) -> u64 {
        if let Some(ref sa) = self.webrtc_screen_audio_tx {
            sa.sent_packet_count()
        } else if let Some(ref cap) = self.screen_audio_capture {
            cap.captured_chunk_count()
        } else {
            0
        }
    }

    /// Computes the active simulcast spatial layer ladder (`q`/`h`/`f`) for webcam capture when
    /// both `settings.simulcast_enabled` is on and the negotiated SFU session accepted >= 2 RIDs.
    pub(crate) fn desired_webcam_simulcast_specs(
        &self,
        width: i32,
        height: i32,
        fps: i32,
    ) -> Vec<conflux_media::SimulcastLayerSpec> {
        if !self.settings.simulcast_enabled
            || conflux_media::is_simulcast_env_disabled()
            || self.webrtc_simulcast_rids.len() < 2
        {
            return Vec::new();
        }
        let specs: Vec<_> =
            conflux_media::SimulcastLayerSpec::default_webcam_layers(width, height, fps)
                .into_iter()
                .filter(|s| self.webrtc_simulcast_rids.iter().any(|r| r == &s.rid))
                .collect();
        if specs.len() >= 2 { specs } else { Vec::new() }
    }
}

/// Hot-switches the active SRTP or WebRTC/LiveKit audio pipeline to the newly chosen
/// PipeWire mic/speaker without dropping the call, causing cross-device dropouts, or losing
/// recovery ability if a chosen device fails to open.
pub(crate) fn hot_switch_audio_devices_selective(
    m: &mut MediaState,
    switch_mic: bool,
    switch_speaker: bool,
) -> bool {
    let mut ok = true;
    // 1. WebRTC / LiveKit speaker hot-switch (never interrupts outbound mic)
    if switch_speaker && let Some(ref tx) = m.webrtc_speaker_dev_tx {
        let _ = tx.send(m.selected_speaker.clone());
        info!(speaker = ?m.selected_speaker, "Hot-switched WebRTC speaker device mid-call");
    }
    // 2. WebRTC / LiveKit mic hot-switch (never interrupts remote speaker playback, and still
    //    recovers even if a prior switch failed and left `webrtc_mic == None`!)
    if switch_mic && m.webrtc_outbound_tx.is_some() {
        let was_muted = if let Some(old_mic) = m.webrtc_mic.take() {
            let mu = old_mic.is_muted();
            drop(old_mic);
            m.webrtc_mic_wanted_muted = mu;
            mu
        } else {
            m.webrtc_mic_wanted_muted
        };
        if let Some(outbound_tx) = m.webrtc_outbound_tx.clone() {
            match WebRtcMicSender::start_with_dsp(
                outbound_tx,
                m.selected_mic.as_deref(),
                was_muted,
                std::sync::Arc::clone(&m.audio_dsp),
                m.webrtc_echo_probe.as_deref(),
            ) {
                Ok(new_mic) => {
                    info!(mic = ?m.selected_mic, "Hot-switched WebRTC mic device mid-call");
                    if let Some(old_cap) = m.screen_audio_capture.take() {
                        let was_sa_muted = old_cap.is_muted();
                        drop(old_cap);
                        if let Ok(new_cap) = ScreenAudioCapture::start(new_mic.screen_audio_mixer())
                        {
                            new_cap.set_muted(was_sa_muted);
                            m.screen_audio_capture = Some(new_cap);
                        }
                    }
                    m.webrtc_mic = Some(new_mic);
                }
                Err(e) => {
                    error!(error = %e, "Failed to restart WebRTC mic on new device");
                    ok = false;
                }
            }
        }
    }

    // 3. SfB SRTP audio hot-switch (still recovers if `srtp_audio` previously failed to open)
    let Some((local_rx_port, remote_tx_port, remote_key)) = m.audio_endpoint else {
        return ok;
    };
    let (mic_muted, spk_muted) = if let Some(old) = m.srtp_audio.take() {
        let mm = old.is_muted();
        let sm = old.is_speaker_muted();
        drop(old);
        m.webrtc_mic_wanted_muted = mm;
        (mm, sm)
    } else {
        (m.webrtc_mic_wanted_muted, false)
    };

    let cfg = SrtpEndpointConfig {
        local_bind_port: local_rx_port,
        remote_host: "127.0.0.1".into(),
        remote_port: remote_tx_port,
        local_key: m.local_srtp_key.raw,
        remote_key,
    };
    match SrtpAudioTransport::new_with_devices_dsp_and_ssrc(
        &cfg,
        false,
        m.selected_mic.as_deref(),
        m.selected_speaker.as_deref(),
        std::sync::Arc::clone(&m.audio_dsp),
        m.local_audio_ssrc,
    ) {
        Ok(mut transport) => {
            transport.set_muted(mic_muted);
            transport.set_speaker_muted(spk_muted);
            if let Err(e) = transport.start() {
                error!(error = %e, "Failed to restart SRTP audio on new device");
                ok = false;
            } else {
                info!(
                    mic = ?m.selected_mic,
                    speaker = ?m.selected_speaker,
                    "Hot-switched SRTP audio device mid-call"
                );
                if let Some(old_cap) = m.screen_audio_capture.take() {
                    let was_sa_muted = old_cap.is_muted();
                    drop(old_cap);
                    if let Ok(new_cap) = ScreenAudioCapture::start(transport.screen_audio_mixer()) {
                        new_cap.set_muted(was_sa_muted);
                        m.screen_audio_capture = Some(new_cap);
                    }
                }
                m.srtp_audio = Some(transport);
            }
        }
        Err(e) => {
            error!(error = %e, "Failed to re-init SRTP audio on new device");
            ok = false;
        }
    }
    ok
}

pub(crate) fn hot_switch_audio_devices(m: &mut MediaState) {
    let _ = hot_switch_audio_devices_selective(m, true, true);
}

/// Hot-switches the active live webcam sender (SRTP or WebRTC/LiveKit) to the newly chosen
/// V4L2/PipeWire camera mid-call. Returns `false` if a previously active camera failed to reopen.
pub(crate) fn hot_switch_camera_device(
    m: &mut MediaState,
    local_preview_picture: &Picture,
    local_preview_frame: &Overlay,
) -> bool {
    // 1. WebRTC / LiveKit webcam hot-switch (independent of active screen share!)
    if m.webrtc_video_tx.is_some()
        && let Some(outbound_tx) = m.webrtc_outbound_tx.clone()
    {
        m.webrtc_video_tx = None;
        let preset = conflux_media::camera_resolution_preset();
        let (cw, ch) = preset.dimensions();
        let cfps = preset.fps();
        let sim_specs = m.desired_webcam_simulcast_specs(cw, ch, cfps);
        match WebRtcVideoSender::start_with_simulcast(
            conflux_media::VideoSource::Webcam,
            outbound_tx,
            conflux_media::webrtc::WebRtcMediaKind::Video,
            m.webrtc_video_codec,
            &sim_specs,
            m.selected_camera.as_deref(),
            Some(std::sync::Arc::clone(&m.background_effect)),
            cw,
            ch,
            cfps,
        ) {
            Ok(vtx) => {
                if let Some(ref kf) = m.webrtc_keyframe_flag {
                    vtx.set_keyframe_flag(std::sync::Arc::clone(kf));
                }
                if let Some(ref q) = m.webrtc_quality {
                    vtx.set_quality_controller(std::sync::Arc::clone(q));
                }
                if let Some(ref mask) = m.webrtc_sfu_subscribed_mask {
                    vtx.set_sfu_subscribed_mask(std::sync::Arc::clone(mask));
                }
                if let Some(sink) = vtx.preview_sink_element() {
                    let paintable = sink.property::<gdk::Paintable>("paintable");
                    local_preview_picture.set_paintable(Some(&paintable));
                    local_preview_frame.set_visible(!m.hide_self_view);
                }
                info!(camera = ?m.selected_camera, "Hot-switched live WebRTC webcam mid-call");
                m.webrtc_video_tx = Some(vtx);
                return true;
            }
            Err(e) => {
                error!(error = %e, "Failed to restart WebRTC webcam on newly selected camera");
                local_preview_picture.set_paintable(None::<&gdk::Paintable>);
                local_preview_frame.set_visible(false);
                if let Some(ref cmd_tx) = m.webrtc_cmd_tx {
                    let _ = cmd_tx.try_send(conflux_core::WebRtcMediaCommand::SetCameraActive {
                        active: false,
                        width: 0,
                        height: 0,
                    });
                }
                return false;
            }
        }
    }

    // 2. SfB SRTP webcam hot-switch
    let Some(v_tx_port) = m.video_tx_port else {
        return true;
    };
    if m.srtp_video_tx.is_none() {
        return true;
    }
    m.srtp_video_tx = None;

    let vcfg = SrtpEndpointConfig {
        local_bind_port: 0,
        remote_host: "127.0.0.1".into(),
        remote_port: v_tx_port,
        local_key: m.local_video_srtp_key.raw,
        remote_key: m.local_video_srtp_key.raw,
    };
    match SrtpVideoSender::new_webcam_with_device_effect_and_ssrc(
        &vcfg,
        m.video_payload_type,
        true,
        m.selected_camera.as_deref(),
        Some(std::sync::Arc::clone(&m.background_effect)),
        m.local_video_ssrc,
    ) {
        Ok(tx) => {
            if let Some(sink) = tx.preview_sink_element() {
                let paintable = sink.property::<gdk::Paintable>("paintable");
                local_preview_picture.set_paintable(Some(&paintable));
                local_preview_frame.set_visible(!m.hide_self_view);
            }
            if let Some(ref q) = m.srtp_video_quality {
                tx.set_quality_controller(std::sync::Arc::clone(q));
            }
            if let Err(e) = tx.start() {
                error!(error = %e, "Failed to restart SRTP webcam on new camera");
                local_preview_picture.set_paintable(None::<&gdk::Paintable>);
                local_preview_frame.set_visible(false);
                false
            } else {
                info!(camera = ?m.selected_camera, "Hot-switched live webcam mid-call");
                m.srtp_video_tx = Some(tx);
                true
            }
        }
        Err(e) => {
            error!(error = %e, "Failed to open newly selected camera");
            local_preview_picture.set_paintable(None::<&gdk::Paintable>);
            local_preview_frame.set_visible(false);
            false
        }
    }
}

impl MediaState {
    pub(crate) fn record_recent_speaker(&mut self, name: &str) {
        let trimmed = name.trim();
        if trimmed.is_empty() {
            return;
        }
        self.recent_speakers
            .retain(|existing| !existing.eq_ignore_ascii_case(trimmed));
        self.recent_speakers.push_front(trimmed.to_string());
        while self.recent_speakers.len() > 16 {
            self.recent_speakers.pop_back();
        }
    }

    pub(crate) fn raised_hand_display_names(&self) -> Vec<String> {
        let mut names = Vec::new();
        for id in &self.raised_hands {
            if let Some((name, _, _)) = self.participant_meta.get(id) {
                names.push(name.clone());
            } else if let Some((_, name)) =
                self.roster_participants.iter().find(|(pid, _)| pid == id)
            {
                names.push(name.clone());
            }
        }
        names
    }

    pub(crate) fn restore_main_window_if_hidden(&mut self, main_window: &gtk4::ApplicationWindow) {
        self.main_window_hold_guard = None;
        if self.main_window_hidden_for_share {
            self.main_window_hidden_for_share = false;
            main_window.set_visible(true);
            main_window.present();
        }
    }
}

#[cfg(test)]
mod tests;
