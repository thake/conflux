//! SfB VbSS (`RTCASMCU`) & Legacy RDP (`[MS-RDPBCGR]` over SRTP X-DATA) screen sharing
//! sharer and viewer lifecycle owned completely inside `conflux-sfb`.

use super::SfbNativeMediaSession;
use crate::{
    AppSharingRole, NiceIceSession, SharerFrameSource, SrtpKeyMaterial, activate_vbss_bridge,
    run_appsharing_session, start_vbss_negotiation_rw,
};
use conflux_media::{NativeMediaEvent, NativeMediaFrame, ScreenCastSession};
use conflux_sfb_media::{
    RdpFrame, ScreenCaptureSource, SrtpEndpointConfig, SrtpVideoReceiver, SrtpVideoSender,
};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex};
use tracing::{error, info};

/// Active SfB VbSS (`RTCASMCU`) libnice session waiting for or bound to an SDP answer.
pub(crate) struct VbssSessionSlot {
    pub(crate) nice: NiceIceSession,
    pub(crate) role: AppSharingRole,
    pub(crate) local_key: SrtpKeyMaterial,
    pub(crate) target_msi: Option<u32>,
}

/// Sends an initial Legacy RDP viewer offer on connect (skipped for VbSS servers which connect
/// on demand when `ScreenShareStarted` arrives or the user clicks Share).
pub(super) fn spawn_initial_appsharing_viewer(
    session: &SfbNativeMediaSession,
    rt: &tokio::runtime::Handle,
    my_gen: u64,
) {
    let client = Arc::clone(&session.client);
    let offer_slot = Arc::clone(&session.sfb_media.app_sharing_offer);
    let gen_atomic = Arc::clone(&session.media_gen_atomic);
    let handle = rt.spawn(async move {
        tokio::time::sleep(std::time::Duration::from_millis(600)).await;
        if gen_atomic.load(Ordering::SeqCst) != my_gen {
            return;
        }
        if client.read().await.vbss_enabled().await {
            return;
        }
        if gen_atomic.load(Ordering::SeqCst) != my_gen {
            return;
        }
        match client.read().await.start_application_sharing().await {
            Ok(o) => {
                if gen_atomic.load(Ordering::SeqCst) == my_gen {
                    info!("Sent initial addApplicationSharing viewer offer");
                    *offer_slot.lock().await = Some(o);
                }
            }
            Err(e) => {
                info!(error = %e, "addApplicationSharing not started on initial connect (will retry on ScreenShareStarted)");
            }
        }
    });
    session.sfb_media.replace_as_init_task(handle);
}

pub(super) fn start_screenshare_inner(
    session: &SfbNativeMediaSession,
    rt: &tokio::runtime::Handle,
    sc: ScreenCastSession,
    share_audio: bool,
    on_external_end: Box<dyn FnOnce() + Send + 'static>,
) -> std::result::Result<(), String> {
    let is_vbss = session
        .client
        .try_read()
        .ok()
        .is_some_and(|c| c.is_vbss_enabled());
    let (share_w, share_h) = (sc.width, sc.height);
    let (sc_is_monitor, sc_pos, sc_size) = (sc.is_monitor, sc.position, sc.portal_size);

    if is_vbss {
        {
            let mut st = session
                .state
                .lock()
                .map_err(|_| "media lock poisoned".to_string())?;
            if let Some(h) = st.rdp_task.take() {
                h.abort();
            }
            session.clear_vbss_state(&mut st, rt);
            st.screen_share_active_remote = false;
            st.is_self_sharing = true;
            st.share_audio_wanted = share_audio;
            st.screencast = Some(sc);
            st.start_screen_audio(share_audio);
            st.send_event(NativeMediaEvent::ScreenShareLocalStarted {
                is_monitor: sc_is_monitor,
                position: sc_pos,
                portal_size: sc_size,
                tooltip: format!("Sharing screen ({share_w}x{share_h})"),
                status_notice: None,
            });
        }
        // Keep external-end callback unused for VbSS PipeWire until VbSS sender starts?
        // Portal closed receiver in UI handles GNOME top-bar Stop; drop unused callback safely.
        drop(on_external_end);
        spawn_sharer_offer(session, rt, None, true);
        return Ok(());
    }

    // Legacy RDP (`x-data`) capture pipeline
    let cap_res = if sc.is_x11 {
        ScreenCaptureSource::new_x11(share_w, share_h, sc.x11_crop_bounds())
    } else {
        ScreenCaptureSource::new_pipewire(sc.raw_fd(), sc.node_id, share_w, share_h)
    };
    let (cap, frame_rx) = cap_res.map_err(|e| e.to_string())?;
    cap.set_portal_fd_owner(sc.owned_fd());
    cap.set_on_stream_ended(on_external_end);
    {
        let mut st = session
            .state
            .lock()
            .map_err(|_| "media lock poisoned".to_string())?;
        if let Some(h) = st.rdp_task.take() {
            h.abort();
        }
        st.stop_screenshare_pipelines_async(rt);
        st.screen_share_active_remote = false;
        st.is_self_sharing = true;
        st.share_audio_wanted = share_audio;
        st.screen_capture = Some(cap);
        st.screencast = Some(sc);
        st.start_screen_audio(share_audio);
        st.send_event(NativeMediaEvent::ScreenShareLocalStarted {
            is_monitor: sc_is_monitor,
            position: sc_pos,
            portal_size: sc_size,
            tooltip: format!("Sharing screen ({share_w}x{share_h})"),
            status_notice: None,
        });
    }
    spawn_sharer_offer(session, rt, Some((frame_rx, share_w, share_h)), true);
    Ok(())
}

pub(super) fn start_fake_screenshare_inner(
    session: &SfbNativeMediaSession,
    rt: &tokio::runtime::Handle,
    share_audio: bool,
) -> std::result::Result<(), String> {
    let is_vbss = session
        .client
        .try_read()
        .ok()
        .is_some_and(|c| c.is_vbss_enabled());
    if is_vbss {
        {
            let mut st = session
                .state
                .lock()
                .map_err(|_| "media lock poisoned".to_string())?;
            st.fake_screen_sharing = true;
            st.is_self_sharing = true;
            st.share_audio_wanted = share_audio;
            st.start_screen_audio(share_audio);
            st.send_event(NativeMediaEvent::ScreenShareLocalStarted {
                is_monitor: false,
                position: None,
                portal_size: None,
                tooltip: "Sharing screen over VbSS (640x360)".into(),
                status_notice: None,
            });
        }
        spawn_sharer_offer(session, rt, None, false);
        return Ok(());
    }
    let (cap, frame_rx) =
        ScreenCaptureSource::new_test_pattern("smpte", 640, 360).map_err(|e| e.to_string())?;
    {
        let mut st = session
            .state
            .lock()
            .map_err(|_| "media lock poisoned".to_string())?;
        st.stop_screenshare_pipelines_async(rt);
        st.fake_screen_sharing = true;
        st.is_self_sharing = true;
        st.share_audio_wanted = share_audio;
        st.screen_capture = Some(cap);
        st.start_screen_audio(share_audio);
        st.send_event(NativeMediaEvent::ScreenShareLocalStarted {
            is_monitor: false,
            position: None,
            portal_size: None,
            tooltip: "Sharing screen (640x360)".into(),
            status_notice: None,
        });
    }
    spawn_sharer_offer(session, rt, Some((frame_rx, 640, 360)), false);
    Ok(())
}

pub(super) fn stop_screenshare_inner(session: &SfbNativeMediaSession, rt: &tokio::runtime::Handle) {
    {
        let Ok(mut st) = session.state.lock() else {
            return;
        };
        st.fake_screen_sharing = false;
        st.is_self_sharing = false;
        st.stop_screen_audio_async(rt);
        st.stop_screenshare_pipelines_async(rt);
        if let Some(h) = st.rdp_task.take() {
            h.abort();
        }
        session.clear_vbss_state(&mut st, rt);
    }
    session.sfb_media.abort_as_init_task();
    let offer_slot = Arc::clone(&session.sfb_media.app_sharing_offer);
    let rx_slot = Arc::clone(&session.sfb_media.sharer_frame_rx);
    let client = Arc::clone(&session.client);
    rt.spawn(async move {
        *offer_slot.lock().await = None;
        *rx_slot.lock().await = None;
        let _ = client.read().await.stop_application_sharing().await;
    });
}

fn spawn_sharer_offer(
    session: &SfbNativeMediaSession,
    rt: &tokio::runtime::Handle,
    rdp_source: Option<(tokio::sync::mpsc::Receiver<RdpFrame>, u16, u16)>,
    stop_prior_first: bool,
) {
    let client = Arc::clone(&session.client);
    let offer_slot = Arc::clone(&session.sfb_media.app_sharing_offer);
    let rx_slot = Arc::clone(&session.sfb_media.sharer_frame_rx);
    let vbss_slot = session
        .state
        .lock()
        .map(|s| Arc::clone(&s.vbss_slot))
        .unwrap_or_else(|_| Arc::new(tokio::sync::Mutex::new(None)));
    let state = Arc::clone(&session.state);

    let task = rt.spawn(async move {
        if stop_prior_first {
            let _ = client.read().await.stop_application_sharing().await;
            tokio::time::sleep(std::time::Duration::from_millis(300)).await;
        }
        if client.read().await.vbss_enabled().await {
            let mut guard = vbss_slot.lock().await;
            let local_key = SrtpKeyMaterial::generate();
            match start_vbss_negotiation_rw(
                &client,
                None,
                &local_key.to_sdp_inline_base64(),
                AppSharingRole::Sharer,
            )
            .await
            {
                Ok(nice) => {
                    info!("Sent VbSS addScreenSharing SHARER offer");
                    *guard = Some(VbssSessionSlot {
                        nice,
                        role: AppSharingRole::Sharer,
                        local_key,
                        target_msi: None,
                    });
                    if let Ok(st) = state.lock() {
                        st.send_event(NativeMediaEvent::MediaStatus(
                            "Sharing Screen (VbSS)".into(),
                        ));
                    }
                }
                Err(e) => {
                    error!(error = %e, "Failed to start VbSS screen sharing");
                    if let Ok(st) = state.lock() {
                        st.send_event(NativeMediaEvent::ScreenShareFailed(e.to_string()));
                    }
                }
            }
            return;
        }
        if let Some(src) = rdp_source {
            *rx_slot.lock().await = Some(src);
        }
        match client
            .read()
            .await
            .start_application_sharing_with_role(AppSharingRole::Sharer)
            .await
        {
            Ok(offer) => {
                info!("Sent addApplicationSharing SHARER offer (Legacy RDP)");
                *offer_slot.lock().await = Some(offer);
                if let Ok(st) = state.lock() {
                    st.send_event(NativeMediaEvent::MediaStatus("Sharing Screen (RDP)".into()));
                }
            }
            Err(e) => {
                error!(error = %e, "Failed to start RDP screen sharing");
                *rx_slot.lock().await = None;
                if let Ok(st) = state.lock() {
                    st.send_event(NativeMediaEvent::ScreenShareFailed(e.to_string()));
                }
            }
        }
    });
    session.sfb_media.replace_as_init_task(task);
}

pub(super) fn handle_screen_share_started(
    session: &SfbNativeMediaSession,
    rt: &tokio::runtime::Handle,
    presenter_id: String,
    presenter_name: String,
) {
    let is_vbss_sync = session
        .client
        .try_read()
        .ok()
        .is_some_and(|c| c.is_vbss_enabled());
    if is_vbss_sync && !presenter_id.starts_with('/') {
        return;
    }

    let (is_self_presenter, remote_takeover, vbss_slot) = {
        let Ok(mut st) = session.state.lock() else {
            return;
        };
        if !st.active {
            // Buffer pre-start remote screen shares (e.g. joining a meeting where a presenter is
            // already sharing before the UI transitions to Connected and calls `start()`).
            st.pending_remote_screenshare = Some((presenter_id, presenter_name));
            return;
        }
        st.pending_remote_screenshare = None;
        let is_self = match st.self_participant_id.as_deref() {
            Some(sid) if !presenter_id.is_empty() => sid == presenter_id.as_str(),
            _ => {
                !st.local_display_name.is_empty()
                    && presenter_name
                        .trim()
                        .eq_ignore_ascii_case(st.local_display_name.trim())
            }
        };
        let takeover = (st.screencast.is_some()
            || st.screen_capture.is_some()
            || st.vbss_video_tx.is_some()
            || st.fake_screen_sharing
            || st.is_self_sharing)
            && !is_self
            && presenter_name != "Presenter";
        if takeover {
            info!(
                %presenter_name,
                "Another participant took over SfB screen sharing — stopping local share and switching to viewer"
            );
            if let Some(h) = st.rdp_task.take() {
                h.abort();
            }
            session.sfb_media.abort_as_init_task();
            session.clear_vbss_state(&mut st, rt);
            st.stop_screen_audio_async(rt);
            st.fake_screen_sharing = false;
            st.is_self_sharing = false;
            st.stop_screenshare_pipelines_async(rt);
            st.send_event(NativeMediaEvent::ScreenShareStopped {
                stopped_local: true,
            });
        }
        if !is_self {
            st.send_event(NativeMediaEvent::SystemNotice(format!(
                "{presenter_name} started sharing"
            )));
            st.send_event(NativeMediaEvent::StatusTooltip(format!(
                "Viewing {presenter_name}'s screen"
            )));
        }
        (is_self, takeover, Arc::clone(&st.vbss_slot))
    };

    if is_self_presenter {
        return;
    }

    // Spawn viewer offer (VbSS or Legacy RDP)
    let client = Arc::clone(&session.client);
    let offer_slot = Arc::clone(&session.sfb_media.app_sharing_offer);
    rt.spawn(async move {
        if client.read().await.vbss_enabled().await {
            if !presenter_id.starts_with('/') {
                return;
            }
            let mut guard = vbss_slot.lock().await;
            if remote_takeover && let Some(old_slot) = guard.take() {
                let _ = tokio::task::spawn_blocking(move || drop(old_slot)).await;
            }
            if guard.is_none() {
                let target_msi = client
                    .read()
                    .await
                    .fetch_participant_appsharing_msi(&presenter_id)
                    .await
                    .ok()
                    .flatten();
                let local_key = SrtpKeyMaterial::generate();
                match start_vbss_negotiation_rw(
                    &client,
                    None,
                    &local_key.to_sdp_inline_base64(),
                    AppSharingRole::Viewer,
                )
                .await
                {
                    Ok(nice) => {
                        info!(?target_msi, "Sent VbSS addScreenSharing VIEWER offer");
                        *guard = Some(VbssSessionSlot {
                            nice,
                            role: AppSharingRole::Viewer,
                            local_key,
                            target_msi,
                        });
                    }
                    Err(e) => error!(error = %e, "Failed to start VbSS screen share viewer"),
                }
            }
            return;
        }
        if remote_takeover {
            *offer_slot.lock().await = None;
        }
        if offer_slot.lock().await.is_none()
            && let Ok(o) = client.read().await.start_application_sharing().await
        {
            info!("Sent addApplicationSharing viewer offer on ScreenShareStarted");
            *offer_slot.lock().await = Some(o);
        }
    });
}

pub(super) fn handle_screen_share_stopped(
    session: &Arc<SfbNativeMediaSession>,
    rt: &tokio::runtime::Handle,
    presenter_id: String,
) {
    let stopped_local = {
        let Ok(mut st) = session.state.lock() else {
            return;
        };
        st.pending_remote_screenshare = None;
        if !st.active {
            return;
        }
        st.send_event(NativeMediaEvent::SystemNotice(
            "Screen sharing stopped".into(),
        ));
        let is_local_presenter = presenter_id.is_empty()
            || st.self_participant_id.as_deref() == Some(presenter_id.as_str());
        let stopped_local = if is_local_presenter {
            let was_sharing = st.screen_capture.is_some()
                || st.vbss_video_tx.is_some()
                || st.fake_screen_sharing
                || st.is_self_sharing;
            if let Some(h) = st.rdp_task.take() {
                h.abort();
            }
            st.fake_screen_sharing = false;
            st.is_self_sharing = false;
            st.stop_screen_audio_async(rt);
            st.stop_screenshare_pipelines_async(rt);
            was_sharing
        } else {
            false
        };
        if let Some(h) = st.rdp_task.take() {
            h.abort();
        }
        st.screen_share_active_remote = false;
        session.sfb_media.abort_as_init_task();
        session.clear_vbss_state(&mut st, rt);
        st.send_event(NativeMediaEvent::ScreenShareStopped { stopped_local });
        stopped_local
    };
    let _ = stopped_local;
    let offer_slot = Arc::clone(&session.sfb_media.app_sharing_offer);
    rt.spawn(async move {
        *offer_slot.lock().await = None;
    });
}

pub(super) fn handle_screen_share_failed(
    session: &Arc<SfbNativeMediaSession>,
    rt: &tokio::runtime::Handle,
    reason: String,
) {
    {
        let Ok(mut st) = session.state.lock() else {
            return;
        };
        if !st.active {
            return;
        }
        st.fake_screen_sharing = false;
        st.is_self_sharing = false;
        st.stop_screen_audio_async(rt);
        st.stop_screenshare_pipelines_async(rt);
        if let Some(h) = st.rdp_task.take() {
            h.abort();
        }
        session.sfb_media.abort_as_init_task();
        session.clear_vbss_state(&mut st, rt);
        st.send_event(NativeMediaEvent::ScreenShareFailed(reason));
    }
    let offer_slot = Arc::clone(&session.sfb_media.app_sharing_offer);
    rt.spawn(async move {
        *offer_slot.lock().await = None;
    });
}

pub(super) fn handle_application_sharing_negotiated(
    session: &Arc<SfbNativeMediaSession>,
    rt: &tokio::runtime::Handle,
    sdp_answer: String,
) {
    if sdp_answer.contains("m=video ") {
        let (active, already_running, vbss_slot) = {
            let Ok(st) = session.state.lock() else {
                return;
            };
            (
                st.active,
                st.vbss_video_rx.is_some() || st.vbss_video_tx.is_some(),
                Arc::clone(&st.vbss_slot),
            )
        };
        if !active || already_running {
            return;
        }
        let vbss_gen = session.sfb_media.current_vbss_gen();
        let sess = Arc::clone(session);
        let rt_inner = rt.clone();
        rt.spawn(async move {
            let mut guard = vbss_slot.lock().await;
            let Some(slot) = guard.as_mut() else {
                error!("VbSS ApplicationSharingNegotiated arrived without local VbSS session");
                return;
            };
            let role = slot.role;
            let local_key = slot.local_key.raw;
            let target_msi = slot.target_msi;
            if let Some(res) = activate_vbss_bridge(
                &mut slot.nice,
                &sdp_answer,
                local_key,
                role,
                target_msi,
                54500,
            )
            .await
            {
                activate_vbss_media(
                    &sess,
                    &rt_inner,
                    vbss_gen,
                    role,
                    res.video.local_rx_port,
                    res.video.remote_tx_port,
                    local_key,
                    res.video.remote_key,
                    res.video.payload_type,
                    res.video.local_ssrc,
                    res.vsr_task,
                    res.video_quality,
                );
            }
        });
        return;
    }

    // Legacy RDP (`x-data`)
    let (active, already_running, my_gen, tx_opt) = {
        let Ok(st) = session.state.lock() else {
            return;
        };
        (
            st.active,
            st.rdp_task.is_some(),
            st.media_gen,
            st.event_tx.clone(),
        )
    };
    if !active || already_running {
        return;
    }
    let client = Arc::clone(&session.client);
    let offer_slot = Arc::clone(&session.sfb_media.app_sharing_offer);
    let rx_slot = Arc::clone(&session.sfb_media.sharer_frame_rx);
    let gen_atomic = Arc::clone(&session.media_gen_atomic);

    let handle = rt.spawn(async move {
        let Some(offer) = offer_slot.lock().await.clone() else {
            error!("ApplicationSharingNegotiated without local offer");
            return;
        };
        let sharer_src = if offer.role == AppSharingRole::Sharer {
            rx_slot
                .lock()
                .await
                .take()
                .map(|(frame_rx, width, height)| SharerFrameSource {
                    frame_rx,
                    width,
                    height,
                })
        } else {
            None
        };
        let (viewer_tx, mut viewer_rx) = tokio::sync::mpsc::channel::<RdpFrame>(8);
        let latest_slot: Arc<Mutex<Option<NativeMediaFrame>>> = Arc::new(Mutex::new(None));
        let pending_flag = Arc::new(AtomicBool::new(false));
        let tx_fwd = tx_opt.clone();
        let gen_fwd = Arc::clone(&gen_atomic);
        let fwd = tokio::spawn(async move {
            while let Some(frame) = viewer_rx.recv().await {
                if gen_fwd.load(Ordering::SeqCst) != my_gen {
                    break;
                }
                if let Ok(mut g) = latest_slot.lock() {
                    *g = Some(NativeMediaFrame {
                        width: frame.width,
                        height: frame.height,
                        rgba: frame.rgba,
                    });
                }
                if !pending_flag.swap(true, Ordering::AcqRel)
                    && let Some(ref tx) = tx_fwd
                    && tx
                        .send(NativeMediaEvent::ScreenShareFrameReady {
                            slot: Arc::clone(&latest_slot),
                            pending: Arc::clone(&pending_flag),
                        })
                        .await
                        .is_err()
                {
                    break;
                }
            }
        });
        if let Err(e) =
            run_appsharing_session(client, offer, &sdp_answer, sharer_src, Some(viewer_tx)).await
        {
            error!(error = %e, "ApplicationSharing session failed");
        }
        fwd.abort();
        if gen_atomic.load(Ordering::SeqCst) == my_gen
            && let Some(ref tx) = tx_opt
        {
            let _ = tx
                .send(NativeMediaEvent::ScreenShareStopped {
                    stopped_local: false,
                })
                .await;
        }
    });
    if let Ok(mut st) = session.state.lock() {
        st.rdp_task = Some(handle);
    }
}

#[allow(clippy::too_many_arguments)]
fn activate_vbss_media(
    session: &Arc<SfbNativeMediaSession>,
    rt: &tokio::runtime::Handle,
    vbss_gen: u64,
    role: AppSharingRole,
    local_rx_port: u16,
    remote_tx_port: u16,
    local_key: [u8; 30],
    remote_key: [u8; 30],
    payload_type: u8,
    local_ssrc: u32,
    vsr_task: Option<tokio::task::JoinHandle<()>>,
    video_quality: Option<Arc<conflux_rtc::AdaptiveVideoQuality>>,
) {
    if vbss_gen != session.sfb_media.current_vbss_gen() {
        if let Some(h) = vsr_task {
            h.abort();
        }
        return;
    }
    let cfg = SrtpEndpointConfig {
        local_bind_port: local_rx_port,
        remote_host: "127.0.0.1".into(),
        remote_port: remote_tx_port,
        local_key,
        remote_key,
    };
    match role {
        AppSharingRole::Viewer => {
            match SrtpVideoReceiver::new(&cfg, i32::from(payload_type), false) {
                Ok(rx) => {
                    let sink = rx.sink_element().clone();
                    if let Err(e) = rx.start() {
                        error!(error = %e, "Failed to start VbSS screen-share receiver");
                        if let Some(h) = vsr_task {
                            h.abort();
                        }
                        return;
                    }
                    let Ok(mut st) = session.state.lock() else {
                        if let Some(h) = vsr_task {
                            h.abort();
                        }
                        return;
                    };
                    if !st.active || vbss_gen != session.sfb_media.current_vbss_gen() {
                        if let Some(h) = vsr_task {
                            h.abort();
                        }
                        rt.spawn_blocking(move || drop(rx));
                        return;
                    }
                    if let Some(prev) = std::mem::replace(&mut st.vbss_vsr_task, vsr_task) {
                        prev.abort();
                    }
                    st.vbss_video_rx = Some(rx);
                    st.screen_share_active_remote = true;
                    st.send_event(NativeMediaEvent::ScreenShareSinkReady(sink));
                    st.send_event(NativeMediaEvent::StatusTooltip(
                        "Viewing remote screen share (VbSS)".into(),
                    ));
                }
                Err(e) => {
                    error!(error = %e, "Failed to create VbSS screen-share receiver");
                    if let Some(h) = vsr_task {
                        h.abort();
                    }
                }
            }
        }
        AppSharingRole::Sharer => {
            let mut sender_err: Option<String> = None;
            {
                let Ok(mut st) = session.state.lock() else {
                    if let Some(h) = vsr_task {
                        h.abort();
                    }
                    return;
                };
                if !st.active || (!st.fake_screen_sharing && st.screencast.is_none()) {
                    if let Some(h) = vsr_task {
                        h.abort();
                    }
                    return;
                }
                if let Some(prev) = std::mem::replace(&mut st.vbss_vsr_task, vsr_task) {
                    prev.abort();
                }
                let tx_res = if st.fake_screen_sharing {
                    SrtpVideoSender::new_test_pattern_with_ssrc(
                        &cfg,
                        u32::from(payload_type),
                        "smpte",
                        local_ssrc,
                    )
                } else if let Some(ref sc) = st.screencast {
                    if sc.is_x11 {
                        SrtpVideoSender::new_x11_with_preview_and_size(
                            &cfg,
                            u32::from(payload_type),
                            false,
                            Some(local_ssrc),
                            i32::from(sc.width),
                            i32::from(sc.height),
                            sc.x11_crop_bounds(),
                        )
                    } else {
                        let res = SrtpVideoSender::new_pipewire_node_with_preview_and_size(
                            sc.raw_fd(),
                            sc.node_id,
                            &cfg,
                            u32::from(payload_type),
                            false,
                            Some(local_ssrc),
                            i32::from(sc.width),
                            i32::from(sc.height),
                        );
                        if let Ok(ref tx) = res {
                            tx.set_portal_fd_owner(sc.owned_fd());
                        }
                        res
                    }
                } else {
                    unreachable!("checked above")
                };
                match tx_res {
                    Ok(tx) => {
                        if let Some(q) = video_quality {
                            tx.set_quality_controller(q);
                        }
                        if let Err(e) = tx.start() {
                            if let Some(h) = st.vbss_vsr_task.take() {
                                h.abort();
                            }
                            error!(error = %e, "Failed to start VbSS screen-share sender");
                            sender_err = Some(e.to_string());
                        } else {
                            info!(
                                pt = payload_type,
                                ssrc = local_ssrc,
                                "Started live VbSS SRTP screen share sender"
                            );
                            st.vbss_video_tx = Some(tx);
                        }
                    }
                    Err(e) => {
                        if let Some(h) = st.vbss_vsr_task.take() {
                            h.abort();
                        }
                        error!(error = %e, "Failed to create VbSS screen-share sender");
                        sender_err = Some(e.to_string());
                    }
                }
            }
            if let Some(err_msg) = sender_err {
                let client = Arc::clone(&session.client);
                rt.spawn(async move {
                    let _ = client.read().await.stop_application_sharing().await;
                });
                handle_screen_share_failed(session, rt, err_msg);
            }
        }
    }
}
