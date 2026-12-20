use crate::config::UserSettings;
use crate::presenter_window::PresenterWindow;
use conflux_media::{
    AdaptiveVideoQuality, AudioPipeline, MicLevelMonitor, MultiStreamVideoReceiver, RdpFrame,
    RemoteVideoStream, ScreenCaptureSource, ScreenCastSession, SharedAudioProcessing,
    SharedBackgroundEffect, SrtpAudioTransport, SrtpEndpointConfig, SrtpVideoSender, VideoPipeline,
    WebRtcMicSender, WebRtcVideoSender,
};
use conflux_sfb::{MeetingEvent, SrtpKeyMaterial};
use gtk4::gdk;
use gtk4::prelude::*;
use gtk4::{Overlay, Picture, Window};
use std::collections::HashMap;
use std::rc::Rc;
use tracing::{error, info};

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
    pub(crate) label: String,
    pub(crate) paintable: gdk::Paintable,
}

#[derive(Debug)]
pub(crate) enum UiMsg {
    ProbeResult(Result<String, String>),
    JoinError(String),
    Meeting(MeetingEvent),
    Conference(conflux_core::ConferenceEvent),
    CapabilitiesUpdated(conflux_core::Capabilities),
    ProtocolBadge(String),
    MediaStatus(String),
    SrtpAudioReady {
        local_rx_port: u16,
        remote_tx_port: u16,
        remote_key: [u8; 30],
    },
    SrtpVideoReady {
        local_rx_port: u16,
        remote_tx_port: u16,
        remote_key: [u8; 30],
        payload_type: u8,
        video_quality: Option<std::sync::Arc<AdaptiveVideoQuality>>,
    },
    ScreenCastReady(Result<ScreenCastSession, String>),
    GalleryStreamAdded(RemoteVideoStream),
    GalleryStreamLabeledAdded {
        stream: RemoteVideoStream,
        label: String,
    },
    GalleryStreamRemoved(u32),
    SwitchToBreakoutRoom {
        room_name: String,
        join_url: String,
    },
    ReturnToMainRoom,
    WebRtcMediaReady(conflux_core::ConferenceMediaBridge),
    WebRtcMediaFailed,
    WebRtcVideoCodecChanged(conflux_media::VideoCodec),
    WebRtcSpeakers(Vec<String>),
    RdpScreenFrameReady {
        slot: std::sync::Arc<std::sync::Mutex<Option<RdpFrame>>>,
        pending: std::sync::Arc<std::sync::atomic::AtomicBool>,
    },
    RdpScreenStopped,
    Quit,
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

pub(crate) struct MediaState {
    pub(crate) audio: Option<AudioPipeline>,
    pub(crate) srtp_audio: Option<SrtpAudioTransport>,
    pub(crate) srtp_video_rx: Option<MultiStreamVideoReceiver>,
    pub(crate) remote_tiles: Vec<RemoteTileData>,
    pub(crate) roster_participants: Vec<(String, String)>,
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
    pub(crate) sdp_version: u32,
    pub(crate) av_started: bool,
    pub(crate) app_sharing_started: bool,
    pub(crate) rdp_active: bool,
    pub(crate) rdp_task: Option<tokio::task::JoinHandle<()>>,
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
    pub(crate) webrtc_quality: Option<std::sync::Arc<AdaptiveVideoQuality>>,
    pub(crate) webrtc_mic: Option<WebRtcMicSender>,
    pub(crate) webrtc_video_tx: Option<WebRtcVideoSender>,
    pub(crate) webrtc_screen_tx: Option<WebRtcVideoSender>,
    pub(crate) webrtc_video_codec: conflux_media::VideoCodec,
    pub(crate) webrtc_audio_rx_packets: std::sync::Arc<std::sync::atomic::AtomicU64>,
    pub(crate) webrtc_speaker_muted: std::sync::Arc<std::sync::atomic::AtomicBool>,
    pub(crate) webrtc_speaker_dev_tx: Option<tokio::sync::watch::Sender<Option<String>>>,
    pub(crate) webrtc_rx_task: Option<tokio::task::JoinHandle<()>>,
    pub(crate) webrtc_speakers_task: Option<tokio::task::JoinHandle<()>>,
    pub(crate) webrtc_media_started: bool,
    pub(crate) stage_is_whiteboard: bool,
    pub(crate) breakout_timers: Vec<BreakoutTimerEntry>,
    pub(crate) breakout_active_name: Option<String>,
    pub(crate) breakout_active_deadline: Option<std::time::Instant>,
}

/// Hot-switches the active SRTP or WebRTC/LiveKit audio pipeline to the newly chosen
/// PipeWire mic/speaker without dropping the call or losing mute state.
pub(crate) fn hot_switch_audio_devices(m: &mut MediaState) {
    // 1. WebRTC / LiveKit audio hot-switch (mic & speaker)
    if let Some(ref tx) = m.webrtc_speaker_dev_tx {
        let _ = tx.send(m.selected_speaker.clone());
        info!(speaker = ?m.selected_speaker, "Hot-switched WebRTC speaker device mid-call");
    }
    if let Some(old_mic) = m.webrtc_mic.take() {
        let was_muted = old_mic.is_muted();
        drop(old_mic);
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
                    m.webrtc_mic = Some(new_mic);
                }
                Err(e) => error!(error = %e, "Failed to restart WebRTC mic on new device"),
            }
        }
    }

    // 2. SfB SRTP audio hot-switch
    let Some((local_rx_port, remote_tx_port, remote_key)) = m.audio_endpoint else {
        return;
    };
    let Some(old) = m.srtp_audio.take() else {
        return;
    };
    let mic_muted = old.is_muted();
    let spk_muted = old.is_speaker_muted();
    drop(old);

    let cfg = SrtpEndpointConfig {
        local_bind_port: local_rx_port,
        remote_host: "127.0.0.1".into(),
        remote_port: remote_tx_port,
        local_key: m.local_srtp_key.raw,
        remote_key,
    };
    match SrtpAudioTransport::new_with_devices_and_dsp(
        &cfg,
        false,
        m.selected_mic.as_deref(),
        m.selected_speaker.as_deref(),
        std::sync::Arc::clone(&m.audio_dsp),
    ) {
        Ok(mut transport) => {
            transport.set_muted(mic_muted);
            transport.set_speaker_muted(spk_muted);
            if let Err(e) = transport.start() {
                error!(error = %e, "Failed to restart SRTP audio on new device");
            } else {
                info!(
                    mic = ?m.selected_mic,
                    speaker = ?m.selected_speaker,
                    "Hot-switched SRTP audio device mid-call"
                );
                m.srtp_audio = Some(transport);
            }
        }
        Err(e) => error!(error = %e, "Failed to re-init SRTP audio on new device"),
    }
}

/// Hot-switches the active live webcam sender (SRTP or WebRTC/LiveKit) to the newly chosen
/// V4L2/PipeWire camera mid-call.
pub(crate) fn hot_switch_camera_device(
    m: &mut MediaState,
    local_preview_picture: &Picture,
    local_preview_frame: &Overlay,
) {
    // 1. WebRTC / LiveKit webcam hot-switch (independent of active screen share!)
    if m.webrtc_video_tx.is_some()
        && let Some(outbound_tx) = m.webrtc_outbound_tx.clone()
    {
        m.webrtc_video_tx = None;
        match WebRtcVideoSender::start_with_codec(
            conflux_media::VideoSource::Webcam,
            outbound_tx,
            conflux_media::webrtc::WebRtcMediaKind::Video,
            m.webrtc_video_codec,
            m.selected_camera.as_deref(),
            Some(std::sync::Arc::clone(&m.background_effect)),
            640,
            480,
            20,
        ) {
            Ok(vtx) => {
                if let Some(ref kf) = m.webrtc_keyframe_flag {
                    vtx.set_keyframe_flag(std::sync::Arc::clone(kf));
                }
                if let Some(ref q) = m.webrtc_quality {
                    vtx.set_quality_controller(std::sync::Arc::clone(q));
                }
                if let Some(sink) = vtx.preview_sink_element() {
                    let paintable = sink.property::<gdk::Paintable>("paintable");
                    local_preview_picture.set_paintable(Some(&paintable));
                    local_preview_frame.set_visible(!m.hide_self_view);
                }
                info!(camera = ?m.selected_camera, "Hot-switched live WebRTC webcam mid-call");
                m.webrtc_video_tx = Some(vtx);
            }
            Err(e) => {
                error!(error = %e, "Failed to restart WebRTC webcam on newly selected camera");
                local_preview_picture.set_paintable(None::<&gdk::Paintable>);
                local_preview_frame.set_visible(false);
            }
        }
        return;
    }

    // 2. SfB SRTP webcam hot-switch
    let Some(v_tx_port) = m.video_tx_port else {
        return;
    };
    if m.srtp_video_tx.is_none() {
        return;
    }
    m.srtp_video_tx = None;

    let vcfg = SrtpEndpointConfig {
        local_bind_port: 0,
        remote_host: "127.0.0.1".into(),
        remote_port: v_tx_port,
        local_key: m.local_video_srtp_key.raw,
        remote_key: m.local_video_srtp_key.raw,
    };
    match SrtpVideoSender::new_webcam_with_device_and_effect(
        &vcfg,
        m.video_payload_type,
        true,
        m.selected_camera.as_deref(),
        Some(std::sync::Arc::clone(&m.background_effect)),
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
            } else {
                info!(camera = ?m.selected_camera, "Hot-switched live webcam mid-call");
                m.srtp_video_tx = Some(tx);
            }
        }
        Err(e) => {
            error!(error = %e, "Failed to open newly selected camera");
            local_preview_picture.set_paintable(None::<&gdk::Paintable>);
            local_preview_frame.set_visible(false);
        }
    }
}

#[cfg(test)]
mod tests {
    use super::format_breakout_countdown;

    #[test]
    fn formats_breakout_countdown_mm_ss_and_hh_mm_ss() {
        assert_eq!(format_breakout_countdown(0), "00:00");
        assert_eq!(format_breakout_countdown(5), "00:05");
        assert_eq!(format_breakout_countdown(899), "14:59");
        assert_eq!(format_breakout_countdown(900), "15:00");
        assert_eq!(format_breakout_countdown(3661), "1:01:01");
    }
}
