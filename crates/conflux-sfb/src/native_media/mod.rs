//! Skype for Business 2019/SE implementation of [`conflux_media::NativeMediaSession`].
//!
//! Owns the full native SfB media lifecycle — UCWA MRAS/ICE negotiation, SDES-SRTP G.722 audio,
//! multiplexed `[MS-H264PF]` gallery video, `[MS-RTP]` VSR RTCP feedback, VbSS (`RTCASMCU`),
//! and legacy `[MS-RDPBCGR]` IronRDP screen sharing — completely inside `conflux-sfb` so
//! `conflux-ui` never touches SfB transports, SRTP keys, ICE agents, or VbSS/RDP logic.

mod av;
mod screenshare;

use crate::{MeetingClient, MeetingEvent, SfbMediaSession, SrtpKeyMaterial};
use conflux_media::{
    AudioProcessingConfig, NativeMediaEvent, NativeMediaSession, NativeMediaStartConfig,
    NativeMediaTelemetry, ScreenAudioCapture, ScreenCastSession, SharedAudioProcessing,
    SharedBackgroundEffect, new_shared_audio_processing, new_shared_background_effect,
};
use conflux_rtc::AdaptiveVideoQuality;
use conflux_sfb_media::{
    MultiStreamVideoReceiver, ScreenCaptureSource, SrtpAudioTransport, SrtpVideoReceiver,
    SrtpVideoSender,
};
use screenshare::VbssSessionSlot;
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::sync::{Arc, Mutex};
use tokio::sync::{RwLock, mpsc};
use tokio::task::JoinHandle;
use tracing::{error, info, warn};

pub(crate) struct SfbNativeState {
    pub(crate) active: bool,
    pub(crate) media_gen: u64,
    pub(crate) event_tx: Option<mpsc::Sender<NativeMediaEvent>>,
    pub(crate) mic_device: Option<String>,
    pub(crate) speaker_device: Option<String>,
    pub(crate) camera_device: Option<String>,
    pub(crate) wanted_mic_muted: bool,
    pub(crate) wanted_speaker_muted: bool,
    pub(crate) wanted_camera: bool,
    pub(crate) can_audio: bool,
    pub(crate) can_video: bool,
    pub(crate) self_participant_id: Option<String>,
    pub(crate) local_display_name: String,
    pub(crate) audio_dsp: SharedAudioProcessing,
    pub(crate) background_effect: SharedBackgroundEffect,

    // SRTP A/V state
    pub(crate) av_started: bool,
    pub(crate) local_srtp_key: SrtpKeyMaterial,
    pub(crate) local_video_srtp_key: SrtpKeyMaterial,
    pub(crate) audio_endpoint: Option<(u16, u16, [u8; 30])>,
    pub(crate) local_audio_ssrc: Option<u32>,
    pub(crate) srtp_audio: Option<SrtpAudioTransport>,
    pub(crate) video_tx_port: Option<u16>,
    pub(crate) video_payload_type: u32,
    pub(crate) local_video_ssrc: Option<u32>,
    pub(crate) sdp_version: u32,
    pub(crate) srtp_video_rx: Option<MultiStreamVideoReceiver>,
    pub(crate) srtp_video_tx: Option<SrtpVideoSender>,
    pub(crate) srtp_video_quality: Option<Arc<AdaptiveVideoQuality>>,
    pub(crate) rx_stream_task: Option<JoinHandle<()>>,

    // Screen sharing (VbSS + Legacy RDP)
    pub(crate) screencast: Option<ScreenCastSession>,
    pub(crate) screen_capture: Option<ScreenCaptureSource>,
    pub(crate) screen_audio_capture: Option<ScreenAudioCapture>,
    pub(crate) rdp_task: Option<JoinHandle<()>>,
    pub(crate) vbss_video_tx: Option<SrtpVideoSender>,
    pub(crate) vbss_video_rx: Option<SrtpVideoReceiver>,
    pub(crate) vbss_vsr_task: Option<JoinHandle<()>>,
    pub(crate) vbss_slot: Arc<tokio::sync::Mutex<Option<VbssSessionSlot>>>,
    pub(crate) fake_screen_sharing: bool,
    pub(crate) share_audio_wanted: bool,
    pub(crate) is_self_sharing: bool,
    pub(crate) screen_share_active_remote: bool,
    pub(crate) pending_remote_screenshare: Option<(String, String)>,
}

impl Default for SfbNativeState {
    fn default() -> Self {
        Self {
            active: false,
            media_gen: 0,
            event_tx: None,
            mic_device: None,
            speaker_device: None,
            camera_device: None,
            wanted_mic_muted: false,
            wanted_speaker_muted: false,
            wanted_camera: false,
            can_audio: true,
            can_video: true,
            self_participant_id: None,
            local_display_name: String::new(),
            audio_dsp: new_shared_audio_processing(AudioProcessingConfig::default()),
            background_effect: new_shared_background_effect(Default::default()),
            av_started: false,
            local_srtp_key: SrtpKeyMaterial::generate(),
            local_video_srtp_key: SrtpKeyMaterial::generate(),
            audio_endpoint: None,
            local_audio_ssrc: None,
            srtp_audio: None,
            video_tx_port: None,
            video_payload_type: 122,
            local_video_ssrc: None,
            sdp_version: 0,
            srtp_video_rx: None,
            srtp_video_tx: None,
            srtp_video_quality: None,
            rx_stream_task: None,
            screencast: None,
            screen_capture: None,
            screen_audio_capture: None,
            rdp_task: None,
            vbss_video_tx: None,
            vbss_video_rx: None,
            vbss_vsr_task: None,
            vbss_slot: Arc::new(tokio::sync::Mutex::new(None)),
            fake_screen_sharing: false,
            share_audio_wanted: false,
            is_self_sharing: false,
            screen_share_active_remote: false,
            pending_remote_screenshare: None,
        }
    }
}

impl SfbNativeState {
    pub(crate) fn send_event(&self, ev: NativeMediaEvent) {
        if let Some(ref tx) = self.event_tx {
            let _ = tx.try_send(ev);
        }
    }

    pub(crate) fn start_screen_audio(&mut self, share_audio: bool) {
        if !share_audio {
            return;
        }
        if let Some(old) = self.screen_audio_capture.take() {
            drop(old);
        }
        if let Some(ref srtp) = self.srtp_audio {
            match ScreenAudioCapture::start(srtp.screen_audio_mixer()) {
                Ok(cap) => {
                    info!("Started post-DSP SRTP mixed screen-share audio capture");
                    self.screen_audio_capture = Some(cap);
                }
                Err(e) => error!(error = %e, "Failed to start SRTP screen-share audio capture"),
            }
        }
    }

    pub(crate) fn stop_screen_audio_async(&mut self, rt: &tokio::runtime::Handle) {
        if let Some(cap) = self.screen_audio_capture.take() {
            rt.spawn_blocking(move || drop(cap));
        }
    }

    pub(crate) fn stop_screenshare_pipelines_async(&mut self, rt: &tokio::runtime::Handle) -> bool {
        let cap = self.screen_capture.take();
        let sc = self.screencast.take();
        let vbss_tx = self.vbss_video_tx.take();
        let had_any = cap.is_some() || sc.is_some() || vbss_tx.is_some();
        if had_any {
            rt.spawn_blocking(move || {
                drop(cap);
                drop(vbss_tx);
                drop(sc);
            });
        }
        had_any
    }
}

/// Complete native media session for Skype for Business Server 2019/SE.
pub struct SfbNativeMediaSession {
    pub(crate) client: Arc<RwLock<MeetingClient>>,
    pub(crate) sfb_media: Arc<SfbMediaSession>,
    pub(crate) state: Arc<Mutex<SfbNativeState>>,
    pub(crate) media_gen_atomic: Arc<AtomicU64>,
    pub(crate) closed: Arc<AtomicBool>,
    event_task: Mutex<Option<JoinHandle<()>>>,
}

impl SfbNativeMediaSession {
    /// Creates a new SfB native media session and subscribes to `client`'s event stream
    /// immediately (before `join()`) so participant video MSI announcements and media
    /// negotiation answers are never missed.
    pub fn new(
        client: Arc<RwLock<MeetingClient>>,
        mut sfb_rx: tokio::sync::broadcast::Receiver<MeetingEvent>,
    ) -> Arc<Self> {
        let session = Arc::new(Self {
            client,
            sfb_media: Arc::new(SfbMediaSession::new()),
            state: Arc::new(Mutex::new(SfbNativeState::default())),
            media_gen_atomic: Arc::new(AtomicU64::new(0)),
            closed: Arc::new(AtomicBool::new(false)),
            event_task: Mutex::new(None),
        });
        let sess_bg = Arc::clone(&session);
        let handle = tokio::spawn(async move {
            let rt = tokio::runtime::Handle::current();
            loop {
                if sess_bg.closed.load(Ordering::Relaxed) {
                    break;
                }
                match sfb_rx.recv().await {
                    Ok(MeetingEvent::LocalParticipantUpdated { participant_id, .. }) => {
                        if let Ok(mut st) = sess_bg.state.lock() {
                            st.self_participant_id = Some(participant_id);
                        }
                    }
                    Ok(MeetingEvent::ParticipantVideoChanged {
                        display_name,
                        video_msi,
                        active,
                        ..
                    }) => {
                        if let Some(msi) = video_msi {
                            let name = display_name.unwrap_or_else(|| format!("MSI {msi}"));
                            let mut guard = sess_bg.sfb_media.active_video_msis.lock().await;
                            if active {
                                guard.insert(msi, name);
                            } else {
                                guard.remove(&msi);
                            }
                        }
                    }
                    Ok(MeetingEvent::LocalAudioMuted(muted)) => {
                        let event_tx = {
                            let mut st = sess_bg.state.lock().unwrap_or_else(|e| {
                                warn!("SfB native media state mutex was poisoned; recovering");
                                e.into_inner()
                            });
                            if muted {
                                st.wanted_mic_muted = true;
                                if let Some(ref mut srtp) = st.srtp_audio {
                                    srtp.set_muted(true);
                                }
                                st.stop_screen_audio_async(&rt);
                            }
                            st.active.then(|| st.event_tx.clone()).flatten()
                        };
                        if let Some(tx) = event_tx {
                            let _ = tx.send(NativeMediaEvent::LocalAudioMuted(muted)).await;
                        }
                    }
                    Ok(MeetingEvent::AudioVideoNegotiated { sdp_answer }) => {
                        av::handle_audio_video_negotiated(&sess_bg, &rt, sdp_answer);
                    }
                    Ok(MeetingEvent::ApplicationSharingNegotiated { sdp_answer }) => {
                        screenshare::handle_application_sharing_negotiated(
                            &sess_bg, &rt, sdp_answer,
                        );
                    }
                    Ok(MeetingEvent::ScreenShareStarted {
                        presenter_id,
                        presenter_name,
                    }) => {
                        screenshare::handle_screen_share_started(
                            &sess_bg,
                            &rt,
                            presenter_id,
                            presenter_name,
                        );
                    }
                    Ok(MeetingEvent::ScreenShareStopped { presenter_id }) => {
                        screenshare::handle_screen_share_stopped(&sess_bg, &rt, presenter_id);
                    }
                    Ok(MeetingEvent::ScreenShareFailed { reason }) => {
                        screenshare::handle_screen_share_failed(&sess_bg, &rt, reason);
                    }
                    Ok(_) => {}
                    Err(tokio::sync::broadcast::error::RecvError::Lagged(skipped)) => {
                        warn!(skipped, "SfB native media event subscriber lagged");
                    }
                    Err(tokio::sync::broadcast::error::RecvError::Closed) => break,
                }
            }
        });
        if let Ok(mut g) = session.event_task.lock() {
            *g = Some(handle);
        }
        session
    }

    pub(crate) fn clear_vbss_state(&self, st: &mut SfbNativeState, rt: &tokio::runtime::Handle) {
        self.sfb_media.bump_vbss_gen();
        let old_tx = st.vbss_video_tx.take();
        let old_rx = st.vbss_video_rx.take();
        if let Some(h) = st.vbss_vsr_task.take() {
            h.abort();
        }
        let old_slot =
            std::mem::replace(&mut st.vbss_slot, Arc::new(tokio::sync::Mutex::new(None)));
        if old_tx.is_some() || old_rx.is_some() {
            rt.spawn_blocking(move || {
                drop(old_tx);
                drop(old_rx);
            });
        }
        rt.spawn(async move {
            let taken = old_slot.lock().await.take();
            if let Some(slot) = taken {
                let _ = tokio::task::spawn_blocking(move || drop(slot)).await;
            }
        });
    }

    fn teardown_internal(&self, rt: &tokio::runtime::Handle, full_shutdown: bool) {
        let next_gen = self.media_gen_atomic.fetch_add(1, Ordering::SeqCst) + 1;
        let (srtp_audio, srtp_vtx, srtp_vrx, rdp_task, rx_task) = {
            let Ok(mut st) = self.state.lock() else {
                return;
            };
            st.active = false;
            st.media_gen = next_gen;
            st.av_started = false;
            st.event_tx = None;
            st.fake_screen_sharing = false;
            st.is_self_sharing = false;
            st.screen_share_active_remote = false;
            st.pending_remote_screenshare = None;
            st.stop_screen_audio_async(rt);
            st.stop_screenshare_pipelines_async(rt);
            self.clear_vbss_state(&mut st, rt);
            st.audio_endpoint = None;
            st.local_audio_ssrc = None;
            st.video_tx_port = None;
            st.local_video_ssrc = None;
            st.srtp_video_quality = None;
            st.sdp_version = 0;
            (
                st.srtp_audio.take(),
                st.srtp_video_tx.take(),
                st.srtp_video_rx.take(),
                st.rdp_task.take(),
                st.rx_stream_task.take(),
            )
        };
        if let Some(h) = rdp_task {
            h.abort();
        }
        if let Some(h) = rx_task {
            h.abort();
        }
        self.sfb_media.abort_sync_tasks();
        if srtp_audio.is_some() || srtp_vtx.is_some() || srtp_vrx.is_some() {
            rt.spawn_blocking(move || {
                drop(srtp_audio);
                drop(srtp_vtx);
                drop(srtp_vrx);
            });
        }
        let sfb_media = Arc::clone(&self.sfb_media);
        let gen_atomic = Arc::clone(&self.media_gen_atomic);
        if full_shutdown {
            self.closed.store(true, Ordering::SeqCst);
            if let Ok(mut g) = self.event_task.lock()
                && let Some(h) = g.take()
            {
                h.abort();
            }
            rt.spawn(async move {
                sfb_media.shutdown_on_exit().await;
            });
        } else {
            rt.spawn(async move {
                let _ = sfb_media
                    .teardown_media_if_owner(|| gen_atomic.load(Ordering::SeqCst) == next_gen)
                    .await;
            });
        }
    }
}

impl Drop for SfbNativeMediaSession {
    fn drop(&mut self) {
        self.closed.store(true, Ordering::SeqCst);
        if let Ok(mut g) = self.event_task.lock()
            && let Some(h) = g.take()
        {
            h.abort();
        }
    }
}

impl NativeMediaSession for SfbNativeMediaSession {
    fn start(
        &self,
        rt: &tokio::runtime::Handle,
        cfg: NativeMediaStartConfig,
    ) -> mpsc::Receiver<NativeMediaEvent> {
        let (tx, rx) = mpsc::channel(128);
        let my_gen = self.media_gen_atomic.fetch_add(1, Ordering::SeqCst) + 1;
        let (local_key_b64, local_vkey_b64, pending_share) = {
            let mut st = self.state.lock().unwrap_or_else(|e| {
                warn!("SfB native media state mutex was poisoned during start; recovering");
                e.into_inner()
            });
            st.active = true;
            st.media_gen = my_gen;
            st.event_tx = Some(tx);
            st.mic_device = cfg.mic_device;
            st.speaker_device = cfg.speaker_device;
            st.camera_device = cfg.camera_device;
            st.wanted_mic_muted = cfg.initial_mic_muted;
            st.wanted_speaker_muted = cfg.initial_speaker_muted;
            st.wanted_camera = cfg.initial_camera_wanted;
            st.audio_dsp = cfg.audio_dsp;
            st.background_effect = cfg.background_effect;
            st.can_audio = cfg.can_audio;
            st.can_video = cfg.can_video;
            if cfg.self_participant_id.is_some() {
                st.self_participant_id = cfg.self_participant_id;
            }
            st.local_display_name = cfg.local_display_name;
            st.local_srtp_key = SrtpKeyMaterial::generate();
            st.local_video_srtp_key = SrtpKeyMaterial::generate();
            st.av_started = true;
            let pending_share = st.pending_remote_screenshare.take();
            (
                st.local_srtp_key.to_sdp_inline_base64(),
                st.local_video_srtp_key.to_sdp_inline_base64(),
                pending_share,
            )
        };
        av::spawn_av_negotiation(self, rt, my_gen, local_key_b64, local_vkey_b64);
        screenshare::spawn_initial_appsharing_viewer(self, rt, my_gen);
        if let Some((presenter_id, presenter_name)) = pending_share {
            screenshare::handle_screen_share_started(self, rt, presenter_id, presenter_name);
        }
        rx
    }

    fn update_capabilities(&self, can_audio: bool, can_video: bool) {
        if let Ok(mut st) = self.state.lock() {
            st.can_audio = can_audio;
            st.can_video = can_video;
            if !can_audio {
                if let Some(ref mut srtp) = st.srtp_audio {
                    srtp.set_muted(true);
                }
                st.screen_audio_capture = None;
            }
        }
    }

    fn update_self_identity(&self, self_id: Option<String>, display_name: String) {
        if let Ok(mut st) = self.state.lock() {
            if self_id.is_some() {
                st.self_participant_id = self_id;
            }
            if !display_name.trim().is_empty() {
                st.local_display_name = display_name;
            }
        }
    }

    fn set_mic_muted(&self, muted: bool) -> bool {
        let Ok(mut st) = self.state.lock() else {
            return false;
        };
        st.wanted_mic_muted = muted;
        let can_audio = st.can_audio;
        if let Some(ref mut srtp) = st.srtp_audio {
            srtp.set_muted(muted || !can_audio);
            true
        } else {
            false
        }
    }

    fn set_speaker_muted(&self, muted: bool) {
        if let Ok(mut st) = self.state.lock() {
            st.wanted_speaker_muted = muted;
            if let Some(ref mut srtp) = st.srtp_audio {
                srtp.set_speaker_muted(muted);
            }
        }
    }

    fn set_camera_active(
        &self,
        rt: &tokio::runtime::Handle,
        active: bool,
        camera_device: Option<String>,
        effect: SharedBackgroundEffect,
    ) -> std::result::Result<Option<gstreamer::Element>, String> {
        av::set_camera_active_inner(self, rt, active, camera_device, effect)
    }

    fn switch_audio_devices(
        &self,
        mic_device: Option<String>,
        speaker_device: Option<String>,
        switch_mic: bool,
        switch_speaker: bool,
    ) -> bool {
        av::switch_audio_devices_inner(self, mic_device, speaker_device, switch_mic, switch_speaker)
    }

    fn switch_camera_device(
        &self,
        camera_device: Option<String>,
        effect: SharedBackgroundEffect,
    ) -> std::result::Result<Option<gstreamer::Element>, String> {
        av::switch_camera_device_inner(self, camera_device, effect)
    }

    fn start_screenshare(
        &self,
        rt: &tokio::runtime::Handle,
        sc: ScreenCastSession,
        share_audio: bool,
        on_external_end: Box<dyn FnOnce() + Send + 'static>,
    ) -> std::result::Result<(), String> {
        screenshare::start_screenshare_inner(self, rt, sc, share_audio, on_external_end)
    }

    fn start_fake_screenshare(
        &self,
        rt: &tokio::runtime::Handle,
        share_audio: bool,
    ) -> std::result::Result<(), String> {
        screenshare::start_fake_screenshare_inner(self, rt, share_audio)
    }

    fn stop_screenshare(&self, rt: &tokio::runtime::Handle) {
        screenshare::stop_screenshare_inner(self, rt);
    }

    fn toggle_screen_audio(&self) -> bool {
        let Ok(mut st) = self.state.lock() else {
            return false;
        };
        if let Some(ref cap) = st.screen_audio_capture {
            let next_muted = !cap.is_muted();
            cap.set_muted(next_muted);
            return !next_muted;
        }
        if !st.can_audio {
            return false;
        }
        st.start_screen_audio(true);
        st.screen_audio_capture
            .as_ref()
            .is_some_and(|c| !c.is_muted())
    }

    fn telemetry(&self) -> NativeMediaTelemetry {
        let Ok(st) = self.state.lock() else {
            return NativeMediaTelemetry::default();
        };
        let screen_sharing_local = st.is_self_sharing
            || st.vbss_video_tx.is_some()
            || st.screen_capture.is_some()
            || st.fake_screen_sharing;
        let screen_share_label = if st.vbss_video_tx.is_some() {
            Some("Sharing your screen (VbSS)".to_string())
        } else if st.screen_capture.is_some() || st.fake_screen_sharing {
            Some("Sharing your screen (16bpp RLE)".to_string())
        } else {
            None
        };
        let mut t = NativeMediaTelemetry {
            camera_active: st.srtp_video_tx.is_some(),
            tx_video_encoder_label: st.srtp_video_tx.as_ref().map(|s| {
                format!(
                    "H.264 ({}, {})",
                    s.encoder_name(),
                    if s.is_hardware_encoder() {
                        "GPU"
                    } else {
                        "CPU"
                    }
                )
            }),
            tx_video_bitrate_bps: st
                .srtp_video_tx
                .as_ref()
                .map(SrtpVideoSender::current_bitrate_bps),
            screen_sharing_local,
            screen_share_label,
            screen_audio_active: st
                .screen_audio_capture
                .as_ref()
                .is_some_and(|c| !c.is_muted()),
            screen_audio_tx_packets: st
                .screen_audio_capture
                .as_ref()
                .map_or(0, ScreenAudioCapture::captured_chunk_count),
            rx_video_frames: st
                .srtp_video_rx
                .as_ref()
                .map_or(0, MultiStreamVideoReceiver::rx_decoded_frames),
            rx_screen_video_frames: st
                .vbss_video_rx
                .as_ref()
                .map_or(0, SrtpVideoReceiver::rx_decoded_frames),
            tx_video_quality: st.srtp_video_quality.clone(),
            ..Default::default()
        };
        if let Some(ref a) = st.srtp_audio {
            t.audio_active = true;
            t.mic_muted = a.is_muted();
            t.speaker_muted = a.is_speaker_muted();
            t.local_speaking = a.is_local_speaking();
            t.local_mic_level = a.local_mic_level();
            t.clipping_recently = !a.is_muted() && a.dsp_stats().is_clipping_recently(3_000);
            t.audio_dsp_stats = Some(a.dsp_stats());
            t.rx_audio_frames = a.rx_decoded_frames();
            let clip_note = if t.clipping_recently {
                " · ⚠ Clipping (soft-limited)"
            } else {
                ""
            };
            t.audio_stats_summary = format!(
                "Audio: G.722 · {} frames rx · AEC/NS: {}{clip_note}",
                a.rx_decoded_frames(),
                if a.aec_enabled() { "On" } else { "Off" }
            );
        } else {
            t.mic_muted = true;
            t.audio_stats_summary = "Audio: Idle".to_string();
        }
        t
    }

    fn teardown_media(&self, rt: &tokio::runtime::Handle) {
        self.teardown_internal(rt, false);
    }

    fn shutdown(&self, rt: &tokio::runtime::Handle) {
        self.teardown_internal(rt, true);
    }
}

#[cfg(test)]
mod tests {
    use conflux_core::MeetingBackend;
    use conflux_media::NativeMediaController;

    #[tokio::test]
    async fn sfb_backend_exposes_opaque_native_media_controller_with_idle_telemetry() {
        let backend = crate::SfbBackend::new().expect("SfbBackend::new");
        let ctrl = backend
            .native_media_controller()
            .expect("media feature must expose NativeMediaController")
            .downcast::<NativeMediaController>()
            .expect("must downcast to conflux_media::NativeMediaController");
        let session = ctrl.session();
        let t = session.telemetry();
        assert!(!t.audio_active);
        assert!(t.mic_muted);
        assert!(!t.camera_active);
        assert!(!t.screen_sharing_local);
        assert_eq!(t.audio_stats_summary, "Audio: Idle");

        let rt = tokio::runtime::Handle::current();
        session.teardown_media(&rt);
        session.shutdown(&rt);
    }

    #[tokio::test]
    async fn sfb_native_media_session_handles_poisoned_state_mutex_without_panicking() {
        use super::{NativeMediaSession, SfbNativeMediaSession};
        use conflux_media::{
            AudioProcessingConfig, NativeMediaStartConfig, new_shared_audio_processing,
            new_shared_background_effect,
        };
        use std::sync::Arc;
        use tokio::sync::{RwLock, broadcast};

        let client = Arc::new(RwLock::new(
            crate::MeetingClient::new().expect("MeetingClient::new"),
        ));
        let (tx, rx) = broadcast::channel(16);
        let session = SfbNativeMediaSession::new(client, rx);

        // Poison the inner `state` mutex intentionally from another thread.
        let state_arc = Arc::clone(&session.state);
        let _ = std::thread::spawn(move || {
            let _guard = state_arc.lock().unwrap();
            panic!("intentional mutex poison for test");
        })
        .join();
        assert!(session.state.is_poisoned(), "state mutex must be poisoned");

        // Trigger LocalAudioMuted through the broadcast channel (line 229) and wait for
        // `start()` (line 391) — neither may panic on a poisoned mutex.
        let _ = tx.send(crate::MeetingEvent::LocalAudioMuted(true));
        tokio::task::yield_now().await;

        let rt = tokio::runtime::Handle::current();
        let cfg = NativeMediaStartConfig {
            mic_device: None,
            speaker_device: None,
            camera_device: None,
            initial_mic_muted: false,
            initial_speaker_muted: false,
            initial_camera_wanted: false,
            audio_dsp: new_shared_audio_processing(AudioProcessingConfig::default()),
            background_effect: new_shared_background_effect(Default::default()),
            can_audio: true,
            can_video: true,
            self_participant_id: None,
            local_display_name: "Test User".into(),
        };
        let _rx = session.start(&rt, cfg);

        // Also send LocalAudioMuted while active and verify telemetry/teardown stay panic-free.
        let _ = tx.send(crate::MeetingEvent::LocalAudioMuted(true));
        tokio::task::yield_now().await;

        let _ = session.telemetry();
        session.teardown_media(&rt);
        session.shutdown(&rt);
    }

    #[tokio::test]
    async fn pre_start_screen_share_started_replays_when_session_starts_and_clears_on_stop() {
        use super::{NativeMediaEvent, NativeMediaSession, SfbNativeMediaSession};
        use conflux_media::{
            AudioProcessingConfig, NativeMediaStartConfig, new_shared_audio_processing,
            new_shared_background_effect,
        };
        use std::sync::Arc;
        use std::time::Duration;
        use tokio::sync::{RwLock, broadcast};

        let make_cfg = || NativeMediaStartConfig {
            mic_device: None,
            speaker_device: None,
            camera_device: None,
            initial_mic_muted: false,
            initial_speaker_muted: false,
            initial_camera_wanted: false,
            audio_dsp: new_shared_audio_processing(AudioProcessingConfig::default()),
            background_effect: new_shared_background_effect(Default::default()),
            can_audio: true,
            can_video: true,
            self_participant_id: Some("/ucwa/self".into()),
            local_display_name: "Local User".into(),
        };

        // Case 1: ScreenShareStarted arrives BEFORE session.start() -> must replay on start()
        let client = Arc::new(RwLock::new(
            crate::MeetingClient::new().expect("MeetingClient::new"),
        ));
        let (tx, rx) = broadcast::channel(16);
        let session = SfbNativeMediaSession::new(client, rx);
        let _ = tx.send(crate::MeetingEvent::ScreenShareStarted {
            presenter_id: "/ucwa/participants/alice".into(),
            presenter_name: "Alice Presenter".into(),
        });
        tokio::time::sleep(Duration::from_millis(30)).await;

        let rt = tokio::runtime::Handle::current();
        let mut ev_rx = session.start(&rt, make_cfg());
        let mut saw_notice = false;
        let deadline = tokio::time::Instant::now() + Duration::from_millis(500);
        while tokio::time::Instant::now() < deadline {
            match tokio::time::timeout(Duration::from_millis(100), ev_rx.recv()).await {
                Ok(Some(NativeMediaEvent::SystemNotice(msg)))
                    if msg.contains("Alice Presenter started sharing") =>
                {
                    saw_notice = true;
                    break;
                }
                Ok(Some(_)) => continue,
                _ => break,
            }
        }
        session.teardown_media(&rt);
        session.shutdown(&rt);
        assert!(
            saw_notice,
            "ScreenShareStarted arriving before NativeMediaSession::start() must replay once active"
        );

        // Case 2: ScreenShareStarted followed by ScreenShareStopped BEFORE start() -> must NOT replay
        let client2 = Arc::new(RwLock::new(
            crate::MeetingClient::new().expect("MeetingClient::new"),
        ));
        let (tx2, rx2) = broadcast::channel(16);
        let session2 = SfbNativeMediaSession::new(client2, rx2);
        let _ = tx2.send(crate::MeetingEvent::ScreenShareStarted {
            presenter_id: "/ucwa/participants/bob".into(),
            presenter_name: "Bob Presenter".into(),
        });
        let _ = tx2.send(crate::MeetingEvent::ScreenShareStopped {
            presenter_id: "/ucwa/participants/bob".into(),
        });
        tokio::time::sleep(Duration::from_millis(30)).await;
        let mut ev_rx2 = session2.start(&rt, make_cfg());
        let mut saw_stale = false;
        let deadline2 = tokio::time::Instant::now() + Duration::from_millis(200);
        while tokio::time::Instant::now() < deadline2 {
            match tokio::time::timeout(Duration::from_millis(50), ev_rx2.recv()).await {
                Ok(Some(NativeMediaEvent::SystemNotice(msg)))
                    if msg.contains("Bob Presenter started sharing") =>
                {
                    saw_stale = true;
                    break;
                }
                Ok(Some(_)) => continue,
                _ => break,
            }
        }
        session2.teardown_media(&rt);
        session2.shutdown(&rt);
        assert!(
            !saw_stale,
            "Stopped pre-start screen share must not replay after start()"
        );
    }
}
