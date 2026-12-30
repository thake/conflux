use crate::config::UserSettings;
use crate::presenter_window::PresenterWindow;
use conflux_media::{
    AdaptiveVideoQuality, AudioPipeline, MicLevelMonitor, MultiStreamVideoReceiver, RdpFrame,
    RemoteVideoStream, ScreenAudioCapture, ScreenCaptureSource, ScreenCastSession,
    SharedAudioProcessing, SharedBackgroundEffect, SrtpAudioTransport, SrtpVideoReceiver,
    SrtpVideoSender, VideoPipeline, WebRtcMicSender, WebRtcScreenAudioSender, WebRtcVideoSender,
};
use conflux_sfb::{AppSharingRole, NiceIceSession, SrtpKeyMaterial};
use gtk4::Window;
use gtk4::prelude::*;
use std::collections::HashMap;
use std::rc::Rc;
use tracing::{error, info};

mod device_switch;
mod pinning;
mod roster;
mod types;
#[cfg(any(debug_assertions, feature = "test-harness"))]
pub(crate) use device_switch::hot_switch_audio_devices;
pub(crate) use device_switch::{hot_switch_audio_devices_selective, hot_switch_camera_device};
pub(crate) use types::{LayoutMode, PipCorner, RemoteTileData, is_screen_share_tile};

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
    DevicesChanged(conflux_media::DeviceSnapshot),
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
    ScreenCastEndedExternally(u64),
    PortalScreenCastClosed(u64),
    ScreenShareCodecRestarted {
        screencast_gen: u64,
        result: Result<WebRtcVideoSender, String>,
    },
    GalleryStreamAdded(RemoteVideoStream),
    GalleryStreamAnnounced {
        ssrc: u32,
        mid: String,
        label: String,
    },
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
        vbss_gen: u64,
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
    ActionStatusToast(String),
    BreakoutBroadcastFailed {
        text: String,
        error: String,
    },
    PollCreateFailed {
        question: String,
        options: Vec<String>,
        error: String,
    },
    SessionScoped {
        session_gen: u64,
        msg: Box<UiMsg>,
    },
    MediaScoped {
        session_gen: u64,
        webrtc_gen: u64,
        msg: Box<UiMsg>,
    },
    BreakoutScoped {
        session_gen: u64,
        breakout_gen: u64,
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
    pub(crate) can_audio: bool,
    pub(crate) has_unread_poll: bool,
    pub(crate) voted_poll_option: Option<(String, u32)>,
    pub(crate) webrtc_mic_wanted_muted: bool,
    pub(crate) layout_mode: LayoutMode,
    /// Layout active before a remote screen share automatically switched Gallery -> Speaker,
    /// restored cleanly once all remote screen shares end (unless the user manually switched).
    pub(crate) layout_before_auto_screenshare: Option<LayoutMode>,
    pub(crate) stage_page: usize,
    pub(crate) pinned_ssrcs: Vec<u32>,
    pub(crate) hide_self_view: bool,
    pub(crate) self_enlarge_check: Option<gtk4::glib::WeakRef<gtk4::CheckButton>>,
    pub(crate) self_hide_check: Option<gtk4::glib::WeakRef<gtk4::CheckButton>>,
    pub(crate) self_hand_badge: Option<gtk4::glib::WeakRef<gtk4::Label>>,
    pub(crate) self_reaction_badge: Option<gtk4::glib::WeakRef<gtk4::Label>>,
    pub(crate) self_mute_badge: Option<gtk4::glib::WeakRef<gtk4::Image>>,
    pub(crate) whiteboard_draw_bar: Option<gtk4::glib::WeakRef<gtk4::Box>>,
    pub(crate) docked_self_tile: Option<gtk4::glib::WeakRef<gtk4::Overlay>>,
    pub(crate) self_speaking_active: bool,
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
    pub(crate) screen_capture: Option<ScreenCaptureSource>,
    pub(crate) fake_screen_sharing: bool,
    pub(crate) selected_mic: Option<String>,
    pub(crate) selected_speaker: Option<String>,
    pub(crate) selected_camera: Option<String>,
    pub(crate) audio_endpoint: Option<(u16, u16, [u8; 30])>,
    pub(crate) prejoin_join_muted: bool,
    pub(crate) prejoin_cam_wanted: bool,
    pub(crate) unread_chat_count: usize,
    /// Weak reference to the oldest unread `ListBoxRow` appended while Chat was hidden/unmapped.
    pub(crate) first_unread_chat_row: Option<gtk4::glib::WeakRef<gtk4::Widget>>,
    /// True when `apply_share_started_window_mode` moved Conflux fullscreen onto a 2nd monitor.
    pub(crate) auto_fullscreened_for_share: bool,
    /// Monotonic generation cancelling stale 2nd-monitor maximize/unfullscreen callbacks whenever
    /// sharing restarts, stops, enters minimal mode, or the user toggles fullscreen manually.
    pub(crate) share_placement_gen: u64,
    /// Placement generation expecting a programmatic `unfullscreen()` transition on the 2nd
    /// monitor so `fullscreen_check` toggling off does not self-cancel the follow-up `maximize()`.
    pub(crate) auto_unfullscreen_placement_gen: Option<u64>,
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
    /// True when `mic_monitor` was started automatically as a raw Pre-Join level meter (so
    /// clicking Settings → Audio "Test Mic" upgrades it to DSP testing instead of turning it off).
    pub(crate) mic_monitor_is_auto_prejoin: bool,
    pub(crate) screen_zoom: f64,
    pub(crate) rdp_resolution: Option<(u32, u32)>,
    pub(crate) ptt_active: bool,
    pub(crate) typing_users: HashMap<String, std::time::Instant>,
    pub(crate) raised_hands: std::collections::HashSet<String>,
    pub(crate) muted_participants: std::collections::HashSet<String>,
    /// Active participant reaction badges displayed in the top-left corner of video/avatar tiles.
    /// Keyed by participant ID (or `"name:<lowercased>"` fallback); value is `(display_name, emoji,
    /// expires_at, from_roster)`.
    pub(crate) active_reactions: HashMap<String, (String, String, std::time::Instant, bool)>,
    pub(crate) last_typing_sent: Option<std::time::Instant>,
    pub(crate) last_media_detail: String,
    pub(crate) settings: UserSettings,
    pub(crate) persist_settings: bool,
    pub(crate) background_effect: SharedBackgroundEffect,
    pub(crate) audio_dsp: SharedAudioProcessing,
    pub(crate) webrtc_aec_clock: Option<conflux_media::WebRtcAecClock>,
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
    /// Declared AFTER `screen_capture`, `vbss_video_tx`, and `webrtc_screen_tx` so even default
    /// struct drop tears down every PipeWire GStreamer pipeline BEFORE closing the portal FD.
    pub(crate) screencast: Option<ScreenCastSession>,
    pub(crate) webrtc_screen_audio_mode: conflux_core::ScreenAudioMode,
    pub(crate) webrtc_screenshare_fps: u32,
    pub(crate) webrtc_screen_audio_tx: Option<WebRtcScreenAudioSender>,
    pub(crate) screen_audio_capture: Option<ScreenAudioCapture>,
    pub(crate) screen_audio_active: bool,
    pub(crate) webrtc_video_codec: conflux_media::VideoCodec,
    pub(crate) webrtc_simulcast_rids: Vec<String>,
    pub(crate) last_viewport_reports: HashMap<String, (u32, u32, bool, u32)>,
    pub(crate) last_stage_page_capacity: usize,
    pub(crate) last_stage_grid_cols: usize,
    pub(crate) last_stage_grid_item_count: usize,
    pub(crate) last_stage_has_strip: bool,
    /// Last rendered `(has_strip, eff_horizontal_strip_h, eff_vertical_strip_w)` for PiP clearance.
    pub(crate) last_rendered_pip_strip: (bool, i32, i32),
    /// User-resized horizontal filmstrip height in Speaker (bottom) and Top Strip modes.
    pub(crate) horizontal_strip_height: i32,
    /// User-resized vertical filmstrip width in Strip Right (Side-by-Side) mode.
    pub(crate) right_strip_width: i32,
    /// True while a mouse button or touch is currently held down on the stage container.
    pub(crate) stage_pointer_pressed: bool,
    /// True while a filmstrip Paned drag/settle is active (suppresses 1s polling rebuild races).
    pub(crate) strip_drag_pending: bool,
    /// True while the user is actively dragging the Self-View PiP overlay across the stage.
    pub(crate) pip_drag_active: bool,
    /// Persistent slot in the bottom action-button row where stage pagination renders.
    pub(crate) stage_pager_slot: Option<gtk4::Box>,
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
        if let Some(pw) = self.presenter_window.take() {
            pw.destroy();
        }
        if let Some(h) = self.vbss_vsr_task.take() {
            h.abort();
        }
        if let Some(h) = self.rdp_task.take() {
            h.abort();
        }
        if let Some(h) = self.webrtc_rx_task.take() {
            h.abort();
        }
        if let Some(h) = self.webrtc_speakers_task.take() {
            h.abort();
        }
    }
}

impl MediaState {
    /// Builds [`MediaState`] populated from persisted [`UserSettings`] and resolved initial
    /// hardware/DSP/layout choices (single constructor shared by interactive startup and tests).
    #[allow(clippy::too_many_arguments)]
    pub(crate) fn with_settings(
        settings: UserSettings,
        persist_settings: bool,
        initial_layout: LayoutMode,
        selected_mic: Option<String>,
        selected_speaker: Option<String>,
        selected_camera: Option<String>,
        initial_bg_effect: conflux_media::BackgroundEffect,
        initial_audio_dsp: conflux_media::AudioProcessingConfig,
    ) -> Self {
        let mut m = Self::new_headless();
        m.local_display_name = settings.display_name.clone();
        m.webrtc_mic_wanted_muted = settings.join_muted;
        m.layout_mode = initial_layout;
        m.hide_self_view = settings.hide_self_view;
        m.hide_non_video = settings.hide_non_video;
        m.hide_whiteboard = settings.hide_whiteboard;
        m.selected_mic = selected_mic;
        m.selected_speaker = selected_speaker;
        m.selected_camera = selected_camera;
        m.prejoin_join_muted = settings.join_muted;
        m.background_effect = conflux_media::new_shared_background_effect(initial_bg_effect);
        m.audio_dsp = conflux_media::new_shared_audio_processing(initial_audio_dsp);
        m.settings = settings;
        m.persist_settings = persist_settings;
        m
    }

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
            can_audio: true,
            has_unread_poll: false,
            voted_poll_option: None,
            webrtc_mic_wanted_muted: true,
            layout_mode: LayoutMode::Gallery,
            layout_before_auto_screenshare: None,
            stage_page: 0,
            pinned_ssrcs: Vec::new(),
            hide_self_view: false,
            self_enlarge_check: None,
            self_hide_check: None,
            self_hand_badge: None,
            self_reaction_badge: None,
            self_mute_badge: None,
            whiteboard_draw_bar: None,
            docked_self_tile: None,
            self_speaking_active: false,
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
            screen_capture: None,
            fake_screen_sharing: false,
            selected_mic: None,
            selected_speaker: None,
            selected_camera: None,
            audio_endpoint: None,
            prejoin_join_muted: true,
            prejoin_cam_wanted: false,
            unread_chat_count: 0,
            first_unread_chat_row: None,
            auto_fullscreened_for_share: false,
            share_placement_gen: 0,
            auto_unfullscreen_placement_gen: None,
            active_speaker_name: None,
            recent_speakers: std::collections::VecDeque::new(),
            main_window_hidden_for_share: false,
            main_window_hold_guard: None,
            connected_since: None,
            prejoin_video: None,
            mic_monitor: None,
            mic_monitor_is_auto_prejoin: false,
            screen_zoom: 1.0,
            rdp_resolution: None,
            ptt_active: false,
            typing_users: HashMap::new(),
            raised_hands: std::collections::HashSet::new(),
            muted_participants: std::collections::HashSet::new(),
            active_reactions: HashMap::new(),
            last_typing_sent: None,
            last_media_detail: "Not connected".into(),
            background_effect: conflux_media::new_shared_background_effect(
                conflux_media::BackgroundEffect::Off,
            ),
            audio_dsp: conflux_media::new_shared_audio_processing(
                conflux_media::AudioProcessingConfig::default(),
            ),
            webrtc_aec_clock: None,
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
            screencast: None,
            webrtc_screen_audio_mode: conflux_core::ScreenAudioMode::DedicatedTrack,
            webrtc_screenshare_fps: 15,
            webrtc_screen_audio_tx: None,
            screen_audio_capture: None,
            screen_audio_active: false,
            webrtc_video_codec: conflux_media::VideoCodec::Vp8,
            webrtc_simulcast_rids: Vec::new(),
            last_viewport_reports: HashMap::new(),
            last_stage_page_capacity: 0,
            last_stage_grid_cols: 0,
            last_stage_grid_item_count: 0,
            last_stage_has_strip: false,
            last_rendered_pip_strip: (false, 0, 0),
            horizontal_strip_height: crate::stage::DEFAULT_HORIZONTAL_STRIP_HEIGHT,
            right_strip_width: crate::stage::DEFAULT_RIGHT_STRIP_WIDTH,
            stage_pointer_pressed: false,
            strip_drag_pending: false,
            pip_drag_active: false,
            stage_pager_slot: None,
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
        if !self.can_audio {
            return false;
        }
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
    pub(crate) fn should_dock_self_view(&self, has_paintable: bool) -> bool {
        has_paintable
            && !self.hide_self_view
            && self.settings.enlarge_self_view
            && self.layout_mode != LayoutMode::Focus
    }

    pub(crate) fn should_show_floating_self_pip(&self) -> bool {
        !self.hide_self_view
            && !(self.settings.enlarge_self_view && self.layout_mode != LayoutMode::Focus)
    }

    /// Extracts all active local screen-share GStreamer/PipeWire handles and drops them on a
    /// Tokio blocking worker thread (tearing down GStreamer pipelines BEFORE closing the
    /// `ScreenCastSession` PipeWire portal fd) so `pipewiresrc` / `vp8enc` `set_state(Null)`
    /// can NEVER block or deadlock the GTK4 Wayland main thread.
    pub(crate) fn stop_screenshare_pipelines_async(
        &mut self,
        rt: &tokio::runtime::Runtime,
    ) -> bool {
        let webrtc_tx = self.webrtc_screen_tx.take();
        let screen_cap = self.screen_capture.take();
        let vbss_tx = self.vbss_video_tx.take();
        let screencast = self.screencast.take();
        let had_any = webrtc_tx.is_some()
            || screen_cap.is_some()
            || vbss_tx.is_some()
            || screencast.is_some();
        if had_any {
            rt.spawn_blocking(move || {
                drop(webrtc_tx);
                drop(screen_cap);
                drop(vbss_tx);
                drop(screencast);
            });
        }
        had_any
    }

    pub(crate) fn stop_screen_audio(&mut self) {
        let was_active = self.screen_audio_active;
        self.webrtc_screen_audio_tx = None;
        self.screen_audio_capture = None;
        self.screen_audio_active = false;
        if was_active {
            self.sync_webrtc_server_mic_mute();
        }
    }

    /// Stops screen-audio capture/sender pipelines and offloads GStreamer `set_state(Null)`
    /// teardown to `rt.spawn_blocking` so the GTK4 main loop never stalls.
    pub(crate) fn stop_screen_audio_async(&mut self, rt: &tokio::runtime::Runtime) {
        let was_active = self.screen_audio_active;
        let tx = self.webrtc_screen_audio_tx.take();
        let cap = self.screen_audio_capture.take();
        self.screen_audio_active = false;
        if was_active {
            self.sync_webrtc_server_mic_mute();
        }
        if tx.is_some() || cap.is_some() {
            rt.spawn_blocking(move || {
                drop(tx);
                drop(cap);
            });
        }
    }

    /// Clears pre-join camera preview, settings test camera, and mic monitor immediately on `self`
    /// and drops their GStreamer pipelines (including any ONNX/Vulkan segmenter worker or looping
    /// video background thread) on a Tokio blocking worker so Join/Connected transitions never
    /// stall the GTK4 main loop.
    pub(crate) fn drain_prejoin_and_test_pipelines_async(&mut self, rt: &tokio::runtime::Runtime) {
        let prejoin_video = self.prejoin_video.take();
        let settings_test_video = self.settings_test_video.take();
        let mic_monitor = self.mic_monitor.take();
        self.mic_monitor_is_auto_prejoin = false;
        if prejoin_video.is_some() || settings_test_video.is_some() || mic_monitor.is_some() {
            rt.spawn_blocking(move || {
                drop(prejoin_video);
                drop(settings_test_video);
                drop(mic_monitor);
            });
        }
    }

    /// Computes scaled outbound screen-share dimensions from the active portal session
    /// (preferring native `portal_size` over legacy RDP-clamped `(width, height)`).
    pub(crate) fn active_screencast_dimensions(&self) -> (u32, u32) {
        self.screencast
            .as_ref()
            .map(|sc| {
                let (raw_w, raw_h) = match sc.portal_size {
                    Some((pw, ph)) if pw > 0 && ph > 0 => (pw as u32, ph as u32),
                    _ => (u32::from(sc.width), u32::from(sc.height)),
                };
                let (sw, sh) = crate::app::media_bridge::screencast::scale_screenshare_dimensions(
                    raw_w, raw_h,
                );
                (sw as u32, sh as u32)
            })
            .unwrap_or((1280, 720))
    }

    /// Clears all non-screenshare live GStreamer pipelines (including webcam AI segmenter &
    /// video-background threads) immediately on `self` and drops them on a Tokio blocking worker
    /// so `teardown_media` and window close never stall the GTK4 main thread.
    pub(crate) fn drain_media_pipelines_async(&mut self, rt: &tokio::runtime::Runtime) {
        let audio = self.audio.take();
        let mic_monitor = self.mic_monitor.take();
        self.mic_monitor_is_auto_prejoin = false;
        let settings_test_video = self.settings_test_video.take();
        let srtp_audio = self.srtp_audio.take();
        let srtp_video_tx = self.srtp_video_tx.take();
        let srtp_video_rx = self.srtp_video_rx.take();
        let video = self.video.take();
        let prejoin_video = self.prejoin_video.take();
        let webrtc_mic = self.webrtc_mic.take();
        let webrtc_video_tx = self.webrtc_video_tx.take();
        let screen_audio_tx = self.webrtc_screen_audio_tx.take();
        let screen_audio_cap = self.screen_audio_capture.take();
        self.screen_audio_active = false;
        let has_any = audio.is_some()
            || mic_monitor.is_some()
            || settings_test_video.is_some()
            || srtp_audio.is_some()
            || srtp_video_tx.is_some()
            || srtp_video_rx.is_some()
            || video.is_some()
            || prejoin_video.is_some()
            || webrtc_mic.is_some()
            || webrtc_video_tx.is_some()
            || screen_audio_tx.is_some()
            || screen_audio_cap.is_some();
        if has_any {
            rt.spawn_blocking(move || {
                drop(audio);
                drop(mic_monitor);
                drop(settings_test_video);
                drop(srtp_audio);
                drop(srtp_video_tx);
                drop(srtp_video_rx);
                drop(video);
                drop(prejoin_video);
                drop(webrtc_mic);
                drop(webrtc_video_tx);
                drop(screen_audio_tx);
                drop(screen_audio_cap);
            });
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
            let (sw, sh) = self.active_screencast_dimensions();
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
    #[cfg(any(debug_assertions, feature = "test-harness"))]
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

    /// Records `names` (most prominent speaker first) at the front of `recent_speakers` (capped at
    /// 16). Returns `true` only when the resulting speaker order actually changed so steady-state
    /// LiveKit `SpeakersChanged` heartbeats — including multi-speaker overlap — never allocate or
    /// trigger redundant Presenter Companion widget rebuilds.
    pub(crate) fn record_recent_speakers<S: AsRef<str>>(&mut self, names: &[S]) -> bool {
        let mut deduped: Vec<&str> = Vec::new();
        for raw in names {
            let trimmed = raw.as_ref().trim();
            if !trimmed.is_empty() && !deduped.iter().any(|e| e.eq_ignore_ascii_case(trimmed)) {
                deduped.push(trimmed);
            }
        }
        if deduped.is_empty() {
            return false;
        }
        let unchanged = self.recent_speakers.len() >= deduped.len()
            && deduped
                .iter()
                .zip(self.recent_speakers.iter())
                .all(|(n, existing)| existing.eq_ignore_ascii_case(n));
        if unchanged {
            return false;
        }
        for trimmed in deduped.into_iter().rev() {
            self.recent_speakers
                .retain(|existing| !existing.eq_ignore_ascii_case(trimmed));
            self.recent_speakers.push_front(trimmed.to_string());
        }
        while self.recent_speakers.len() > 16 {
            self.recent_speakers.pop_back();
        }
        true
    }
}

#[cfg(test)]
mod tests;
