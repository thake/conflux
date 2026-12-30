use super::context::AppContext;
use crate::chat::{MAX_CHAT_ROWS, append_chat_row_capped, make_system_divider};
use crate::stage::{rebuild_stage, sync_popout_window};
use crate::state::{LayoutMode, MediaState, UiMsg, VbssSessionSlot};
use crate::theme::{DockStyle, set_dock_btn_state};
use conflux_core::{ConferenceEvent, activate_vbss_bridge, start_vbss_negotiation_rw};
use conflux_media::{
    AdaptiveVideoQuality, RdpFrame, ScreenCastSession, SrtpEndpointConfig, SrtpVideoReceiver,
    SrtpVideoSender,
};
use conflux_sfb::{AppSharingRole, MeetingClient, SrtpKeyMaterial};
use gtk4::gdk;
use gtk4::glib;
use gtk4::prelude::*;
use std::rc::Rc;
use std::sync::Arc;
use std::sync::atomic::Ordering;
use tokio::sync::RwLock;
use tracing::{error, info};

/// Handles `UiMsg::ScreenCastReady(Ok(sc))` when the active SfB session uses VbSS (`RTCASMCU`).
/// Returns `true` if handled (consuming `sc`), or `false` to fall through to Legacy RDP.
pub(crate) fn try_start_vbss_screencast(
    ctx: &Rc<AppContext>,
    sc: &mut Option<ScreenCastSession>,
) -> bool {
    let Some(c) = ctx.active_sfb_client() else {
        return false;
    };
    if !c.try_read().ok().is_some_and(|cl| cl.is_vbss_enabled()) {
        return false;
    }
    let Some(sc) = sc.take() else {
        return false;
    };
    let (share_w, share_h) = (sc.width, sc.height);
    let (sc_is_monitor, sc_pos, sc_size) = (sc.is_monitor, sc.position, sc.portal_size);
    let cleared_rdp = {
        let mut m = ctx.media.borrow_mut();
        if let Some(h) = m.rdp_task.take() {
            h.abort();
        }
        clear_vbss_state(&mut m, &ctx.rt, &ctx.vbss_gen);
        let was_rdp = m.rdp_active;
        m.rdp_active = false;
        if was_rdp {
            m.screen_popped_out = false;
            m.rdp_resolution = None;
            m.screen_zoom = 1.0;
        }
        m.screencast = Some(sc);
        m.start_screen_audio();
        was_rdp
    };
    if cleared_rdp {
        ctx.meeting
            .video_picture
            .set_paintable(None::<&gdk::Paintable>);
        ctx.header.popout_screen_check.set_active(false);
        sync_popout_window(
            &ctx.meeting.stage_container,
            &ctx.meeting.video_picture,
            &ctx.meeting.local_preview_frame,
            &ctx.media,
            &ctx.header.layout_btn,
            &ctx.header.popout_screen_check,
        );
    }
    ctx.meeting.presenter_dock_btn.set_visible(true);
    set_dock_btn_state(
        &ctx.meeting.share_btn,
        "screen-shared-symbolic",
        &crate::i18n::tr("dock.stop_share"),
        DockStyle::Danger,
    );
    ctx.header
        .status_pill
        .set_tooltip_text(Some(&format!("Sharing screen ({share_w}x{share_h})")));
    ctx.apply_share_started_window_mode(sc_is_monitor, sc_pos, sc_size);
    spawn_sfb_screen_sharer(ctx, c, None, true);
    true
}

/// Starts a synthetic `CONFLUX_FAKE_MEDIA=1` VbSS share when on a VbSS-enabled SfB server.
pub(crate) fn try_start_fake_vbss_share(ctx: &Rc<AppContext>) -> bool {
    let Some(c) = ctx.active_sfb_client() else {
        return false;
    };
    if !c.try_read().ok().is_some_and(|cl| cl.is_vbss_enabled()) {
        return false;
    }
    {
        let mut m = ctx.media.borrow_mut();
        m.fake_screen_sharing = true;
        m.start_screen_audio();
    }
    ctx.meeting.presenter_dock_btn.set_visible(true);
    set_dock_btn_state(
        &ctx.meeting.share_btn,
        "screen-shared-symbolic",
        &crate::i18n::tr("dock.stop_share"),
        DockStyle::Danger,
    );
    ctx.header
        .status_pill
        .set_tooltip_text(Some("Sharing screen over VbSS (640x360)"));
    crate::presenter_window::show_presenter_window_deferred(&ctx.media, false);
    spawn_sfb_screen_sharer(ctx, c, None, false);
    true
}

/// Drops all active VbSS pipelines/tasks and moves `NiceIceSession` + GStreamer pipeline drops
/// onto a Tokio blocking worker thread so neither the GTK4 main loop nor Tokio workers ever block
/// waiting on GStreamer `set_state(Null)` or libnice's GLib mainloop thread.
pub(crate) fn clear_vbss_state(
    m: &mut MediaState,
    rt: &tokio::runtime::Runtime,
    vbss_gen: &std::sync::atomic::AtomicU64,
) {
    vbss_gen.fetch_add(1, Ordering::SeqCst);
    let old_tx = m.vbss_video_tx.take();
    let old_rx = m.vbss_video_rx.take();
    if let Some(h) = m.vbss_vsr_task.take() {
        h.abort();
    }
    let old_slot = std::mem::replace(&mut m.vbss_slot, Arc::new(tokio::sync::Mutex::new(None)));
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

/// Tears down an active SfB screen share (VbSS or Legacy RDP) and restores the Gallery layout.
pub(crate) fn handle_rdp_screen_stopped(ctx: &Rc<AppContext>) {
    if ctx.stack.visible_child_name().as_deref() != Some("meeting") {
        return;
    }
    let (popout_to_close, pw_to_hide, should_restore_main, should_unfullscreen, restored_layout) = {
        let mut m = ctx.media.borrow_mut();
        ctx.screencast_gen.fetch_add(1, Ordering::SeqCst);
        ctx.portal_session_gen.fetch_add(1, Ordering::SeqCst);
        m.share_placement_gen = m.share_placement_gen.wrapping_add(1);
        m.auto_unfullscreen_placement_gen = None;
        m.rdp_active = false;
        m.rdp_resolution = None;
        m.screen_zoom = 1.0;
        m.screen_popped_out = false;
        m.fake_screen_sharing = false;
        m.stop_screen_audio_async(&ctx.rt);
        m.stop_screenshare_pipelines_async(&ctx.rt);
        if let Some(h) = m.rdp_task.take() {
            h.abort();
        }
        if let Ok(mut g) = ctx.as_init_task.lock()
            && let Some(h) = g.take()
        {
            h.abort();
        }
        clear_vbss_state(&mut m, &ctx.rt, &ctx.vbss_gen);
        let should_restore = m.take_restore_main_window();
        let should_unfs = std::mem::replace(&mut m.auto_fullscreened_for_share, false);
        let restored = m.maybe_restore_layout_after_screenshare();
        (
            m.popout_window.take(),
            m.presenter_window.clone(),
            should_restore,
            should_unfs,
            restored,
        )
    };
    if let Some(prev) = restored_layout {
        ctx.sync_layout_radio(prev);
    }
    if should_restore_main {
        ctx.window.set_visible(true);
        ctx.window.present();
        crate::stage::sync_remote_video_viewports(&ctx.meeting.stage_container, &ctx.media);
    }
    if should_unfullscreen {
        ctx.window.unfullscreen();
    }
    if let Some(pw) = pw_to_hide {
        pw.hide();
    }
    ctx.meeting.presenter_dock_btn.set_visible(false);
    ctx.header.popout_screen_check.set_active(false);
    if let Some(w) = popout_to_close {
        w.set_child(None::<&gtk4::Widget>);
        w.destroy();
    }
    set_dock_btn_state(
        &ctx.meeting.share_btn,
        "screen-shared-symbolic",
        &crate::i18n::tr("dock.share"),
        DockStyle::Normal,
    );
    let offer_slot = Arc::clone(&ctx.app_sharing_offer);
    ctx.rt.spawn(async move {
        *offer_slot.lock().await = None;
    });
    ctx.meeting
        .video_picture
        .set_paintable(None::<&gdk::Paintable>);
    rebuild_stage(
        &ctx.meeting.stage_container,
        &ctx.meeting.video_picture,
        &ctx.meeting.local_preview_frame,
        &ctx.media,
        &ctx.header.layout_btn,
    );
    ctx.sync_whiteboard_toolbar_visibility();
    ctx.header
        .status_pill
        .set_tooltip_text(Some("Connected to meeting"));
}

/// Recovers the UI cleanly when a server rejects or fails a local screen-share / takeover attempt
/// (e.g. SfB `applicationSharingInvitation state=Failed` or HTTP 403/409). Tears down any active
/// or pending local capture, hides the Presenter Companion, resets the Share button, and surfaces
/// a clear toast + chat divider so the user is never left stuck in "Sharing Screen".
pub(crate) fn handle_screen_share_failed(ctx: &Rc<AppContext>, reason: &str) {
    if ctx.stack.visible_child_name().as_deref() != Some("meeting") {
        return;
    }
    let (pw_to_hide, webrtc_cmd_tx, should_restore_main, should_unfullscreen) = {
        let mut m = ctx.media.borrow_mut();
        ctx.screencast_gen.fetch_add(1, Ordering::SeqCst);
        ctx.portal_session_gen.fetch_add(1, Ordering::SeqCst);
        m.share_placement_gen = m.share_placement_gen.wrapping_add(1);
        m.auto_unfullscreen_placement_gen = None;
        m.fake_screen_sharing = false;
        m.stop_screen_audio_async(&ctx.rt);
        m.stop_screenshare_pipelines_async(&ctx.rt);
        let should_restore = m.take_restore_main_window();
        let should_unfs = std::mem::replace(&mut m.auto_fullscreened_for_share, false);
        if let Some(h) = m.rdp_task.take() {
            h.abort();
        }
        if let Ok(mut g) = ctx.as_init_task.lock()
            && let Some(h) = g.take()
        {
            h.abort();
        }
        clear_vbss_state(&mut m, &ctx.rt, &ctx.vbss_gen);
        (
            m.presenter_window.clone(),
            m.webrtc_cmd_tx.clone(),
            should_restore,
            should_unfs,
        )
    };
    if should_restore_main {
        ctx.window.set_visible(true);
        ctx.window.present();
        crate::stage::sync_remote_video_viewports(&ctx.meeting.stage_container, &ctx.media);
    }
    if should_unfullscreen {
        ctx.window.unfullscreen();
    }
    if let Some(cmd_tx) = webrtc_cmd_tx {
        let _ = cmd_tx.try_send(conflux_core::WebRtcMediaCommand::SetScreenShareActive {
            active: false,
            width: 0,
            height: 0,
            has_audio: false,
        });
    }
    if let Some(pw) = pw_to_hide {
        pw.hide();
    }
    ctx.meeting.presenter_dock_btn.set_visible(false);
    set_dock_btn_state(
        &ctx.meeting.share_btn,
        "screen-shared-symbolic",
        &crate::i18n::tr("dock.share"),
        DockStyle::Normal,
    );
    let offer_slot = Arc::clone(&ctx.app_sharing_offer);
    ctx.rt.spawn(async move {
        *offer_slot.lock().await = None;
    });
    let msg = format!("Screen share could not start: {reason}");
    ctx.header.status_pill.set_tooltip_text(Some(&msg));
    let toast_gen = ctx.reaction_toast_gen.get().wrapping_add(1);
    ctx.reaction_toast_gen.set(toast_gen);
    ctx.meeting.reaction_toast_label.set_text(&msg);
    ctx.meeting.reaction_toast_label.set_visible(true);
    let toast_w = ctx.meeting.reaction_toast_label.downgrade();
    let gen_ref = Rc::clone(&ctx.reaction_toast_gen);
    glib::timeout_add_seconds_local_once(5, move || {
        if gen_ref.get() == toast_gen
            && let Some(lbl) = toast_w.upgrade()
        {
            lbl.set_visible(false);
        }
    });
    let now_hhmm = jiff::Zoned::now().strftime("%H:%M").to_string();
    append_chat_row_capped(
        &ctx.meeting.chat_list,
        &make_system_divider(&msg, &now_hhmm),
        MAX_CHAT_ROWS,
    );
    rebuild_stage(
        &ctx.meeting.stage_container,
        &ctx.meeting.video_picture,
        &ctx.meeting.local_preview_frame,
        &ctx.media,
        &ctx.header.layout_btn,
    );
}

/// Joins an active SfB screen share as Viewer using VbSS (`RTCASMCU`) when the server
/// advertises `videoBasedScreenSharing: Enabled`, or Legacy RDP (`x-data`) otherwise.
pub(crate) fn spawn_sfb_screen_viewer(
    ctx: &Rc<AppContext>,
    sfb_c: Arc<RwLock<MeetingClient>>,
    presenter_id: String,
    remote_takeover: bool,
) {
    let offer_slot = Arc::clone(&ctx.app_sharing_offer);
    let vbss_slot = Arc::clone(&ctx.media.borrow().vbss_slot);
    ctx.rt.spawn(async move {
        if sfb_c.read().await.vbss_enabled().await {
            // Real SfB 2019/SE always delivers `rel="applicationSharer"` with the
            // exact participant URI (`/ucwa/.../participants/...`) needed to query
            // `applicationSharingSourceId`. Ignore synthetic `"presenter"` events
            // from `conversation.activeModalities` so they never race ahead without MSI.
            if !presenter_id.starts_with('/') {
                return;
            }
            // Hold `vbss_slot` across MSI discovery + `addScreenSharing` so concurrent
            // `ScreenShareStarted` events never send duplicate invites (409 Conflict)
            // and `ApplicationSharingNegotiated` always observes the populated slot.
            let mut guard = vbss_slot.lock().await;
            if remote_takeover && let Some(old_slot) = guard.take() {
                let _ = tokio::task::spawn_blocking(move || drop(old_slot)).await;
            }
            if guard.is_none() {
                let target_msi = sfb_c
                    .read()
                    .await
                    .fetch_participant_appsharing_msi(&presenter_id)
                    .await
                    .ok()
                    .flatten();
                let local_key = SrtpKeyMaterial::generate();
                match start_vbss_negotiation_rw(
                    &sfb_c,
                    None,
                    &local_key.to_sdp_inline_base64(),
                    AppSharingRole::Viewer,
                )
                .await
                {
                    Ok(nice) => {
                        info!(
                            ?target_msi,
                            "GTK4 sent VbSS addScreenSharing VIEWER offer on ScreenShareStarted"
                        );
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
            && let Ok(o) = sfb_c.read().await.start_application_sharing().await
        {
            info!("GTK4 sent addApplicationSharing viewer offer on ScreenShareStarted");
            *offer_slot.lock().await = Some(o);
        }
    });
}

/// Initiates an outbound SfB screen share as Sharer using VbSS (`RTCASMCU`) or Legacy RDP.
pub(crate) fn spawn_sfb_screen_sharer(
    ctx: &Rc<AppContext>,
    sfb_c: Arc<RwLock<MeetingClient>>,
    rdp_source: Option<(tokio::sync::mpsc::Receiver<RdpFrame>, u16, u16)>,
    stop_prior_first: bool,
) {
    let offer_slot = Arc::clone(&ctx.app_sharing_offer);
    let rx_slot = Arc::clone(&ctx.sharer_frame_rx);
    let vbss_slot = Arc::clone(&ctx.media.borrow().vbss_slot);
    let tx = ctx.ui_tx.clone();
    let session_gen = ctx.session_gen.load(Ordering::SeqCst);
    let task = ctx.rt.spawn(async move {
        if stop_prior_first {
            let _ = sfb_c.read().await.stop_application_sharing().await;
            tokio::time::sleep(std::time::Duration::from_millis(300)).await;
        }
        if sfb_c.read().await.vbss_enabled().await {
            let mut guard = vbss_slot.lock().await;
            let local_key = SrtpKeyMaterial::generate();
            match start_vbss_negotiation_rw(
                &sfb_c,
                None,
                &local_key.to_sdp_inline_base64(),
                AppSharingRole::Sharer,
            )
            .await
            {
                Ok(nice) => {
                    info!("GTK4 sent VbSS addScreenSharing SHARER offer");
                    *guard = Some(VbssSessionSlot {
                        nice,
                        role: AppSharingRole::Sharer,
                        local_key,
                        target_msi: None,
                    });
                    let _ = tx
                        .send(UiMsg::SessionScoped {
                            session_gen,
                            msg: Box::new(UiMsg::MediaStatus("Sharing Screen (VbSS)".into())),
                        })
                        .await;
                }
                Err(e) => {
                    error!(error = %e, "Failed to start VbSS screen sharing");
                    let _ = tx
                        .send(UiMsg::SessionScoped {
                            session_gen,
                            msg: Box::new(UiMsg::Conference(ConferenceEvent::ScreenShareFailed {
                                reason: e.to_string(),
                            })),
                        })
                        .await;
                }
            }
            return;
        }
        if let Some(src) = rdp_source {
            *rx_slot.lock().await = Some(src);
        }
        match sfb_c
            .read()
            .await
            .start_application_sharing_with_role(AppSharingRole::Sharer)
            .await
        {
            Ok(offer) => {
                info!("GTK4 sent addApplicationSharing SHARER offer (Legacy RDP)");
                *offer_slot.lock().await = Some(offer);
                let _ = tx
                    .send(UiMsg::SessionScoped {
                        session_gen,
                        msg: Box::new(UiMsg::MediaStatus("Sharing Screen (RDP)".into())),
                    })
                    .await;
            }
            Err(e) => {
                error!(error = %e, "Failed to start RDP screen sharing");
                *rx_slot.lock().await = None;
                let _ = tx
                    .send(UiMsg::SessionScoped {
                        session_gen,
                        msg: Box::new(UiMsg::Conference(ConferenceEvent::ScreenShareFailed {
                            reason: e.to_string(),
                        })),
                    })
                    .await;
            }
        }
    });
    if let Ok(mut g) = ctx.as_init_task.lock()
        && let Some(prev) = g.replace(task)
    {
        prev.abort();
    }
}

/// Activates the `libnice` VbSS RTP/RTCP bridge when `RTCASMCU` answers with `m=video`.
pub(crate) fn spawn_vbss_answer_activation(ctx: &Rc<AppContext>, sdp_answer: String) {
    let vbss_slot = Arc::clone(&ctx.media.borrow().vbss_slot);
    let tx = ctx.ui_tx.clone();
    let session_gen = ctx.session_gen.load(Ordering::SeqCst);
    let vbss_gen = ctx.vbss_gen.load(Ordering::SeqCst);
    ctx.rt.spawn(async move {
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
            let _ = tx
                .send(UiMsg::SessionScoped {
                    session_gen,
                    msg: Box::new(UiMsg::VbssMediaReady {
                        vbss_gen,
                        role,
                        local_rx_port: res.video.local_rx_port,
                        remote_tx_port: res.video.remote_tx_port,
                        local_key,
                        remote_key: res.video.remote_key,
                        payload_type: res.video.payload_type,
                        local_ssrc: res.video.local_ssrc,
                        vsr_task: res.vsr_task.map(crate::state::AbortOnDropTask::new),
                        video_quality: res.video_quality,
                    }),
                })
                .await;
        }
    });
}

#[allow(clippy::too_many_arguments)]
pub(crate) fn handle_vbss_media_ready(
    ctx: &Rc<AppContext>,
    vbss_gen: u64,
    role: AppSharingRole,
    local_rx_port: u16,
    remote_tx_port: u16,
    local_key: [u8; 30],
    remote_key: [u8; 30],
    payload_type: u8,
    local_ssrc: u32,
    vsr_task: Option<tokio::task::JoinHandle<()>>,
    video_quality: Option<Arc<AdaptiveVideoQuality>>,
) {
    if vbss_gen != ctx.vbss_gen.load(Ordering::SeqCst)
        || ctx.stack.visible_child_name().as_deref() != Some("meeting")
    {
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
                    let paintable = crate::video_paintable::coalesce_video_paintable(
                        rx.sink_element().property::<gdk::Paintable>("paintable"),
                    );
                    if let Err(e) = rx.start() {
                        error!(error = %e, "Failed to start VbSS screen-share receiver");
                        if let Some(h) = vsr_task {
                            h.abort();
                        }
                        return;
                    }
                    ctx.meeting.video_picture.set_paintable(Some(&paintable));
                    let switched_layout = {
                        let mut m = ctx.media.borrow_mut();
                        if let Some(prev) = m.vbss_vsr_task.replace_or_clear(vsr_task) {
                            prev.abort();
                        }
                        m.vbss_video_rx = Some(rx);
                        m.rdp_active = true;
                        m.stage_is_whiteboard = false;
                        if !m.screen_popped_out && m.layout_mode == LayoutMode::Gallery {
                            let target = m.settings.pinned_layout_mode();
                            m.layout_before_auto_screenshare
                                .get_or_insert(LayoutMode::Gallery);
                            m.layout_mode = target;
                            Some(target)
                        } else {
                            None
                        }
                    };
                    if let Some(target_layout) = switched_layout {
                        ctx.sync_layout_radio(target_layout);
                    }
                    ctx.header
                        .status_pill
                        .set_tooltip_text(Some("Viewing remote screen share (VbSS)"));
                    sync_popout_window(
                        &ctx.meeting.stage_container,
                        &ctx.meeting.video_picture,
                        &ctx.meeting.local_preview_frame,
                        &ctx.media,
                        &ctx.header.layout_btn,
                        &ctx.header.popout_screen_check,
                    );
                    ctx.sync_whiteboard_toolbar_visibility();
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
            let mut m = ctx.media.borrow_mut();
            // Stale Sharer ICE activation arriving after local Stop Share or remote presenter
            // takeover: drop cleanly without clobbering any active remote viewer or surfacing a
            // spurious failure toast.
            if !m.fake_screen_sharing && m.screencast.is_none() {
                if let Some(h) = vsr_task {
                    h.abort();
                }
                return;
            }
            if let Some(prev) = m.vbss_vsr_task.replace_or_clear(vsr_task) {
                prev.abort();
            }
            let tx_res = if m.fake_screen_sharing {
                SrtpVideoSender::new_test_pattern_with_ssrc(
                    &cfg,
                    u32::from(payload_type),
                    "smpte",
                    local_ssrc,
                )
            } else if let Some(ref sc) = m.screencast {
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
            let mut sender_err: Option<String> = None;
            match tx_res {
                Ok(tx) => {
                    if let Some(q) = video_quality {
                        tx.set_quality_controller(q);
                    }
                    if let Err(e) = tx.start() {
                        if let Some(h) = m.vbss_vsr_task.take() {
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
                        m.vbss_video_tx = Some(tx);
                    }
                }
                Err(e) => {
                    if let Some(h) = m.vbss_vsr_task.take() {
                        h.abort();
                    }
                    error!(error = %e, "Failed to create VbSS screen-share sender");
                    sender_err = Some(e.to_string());
                }
            }
            if let Some(err_msg) = sender_err {
                drop(m);
                if let Some(client) = ctx.active_sfb_client() {
                    ctx.rt.spawn(async move {
                        let _ = client.read().await.stop_application_sharing().await;
                    });
                }
                handle_screen_share_failed(ctx, &err_msg);
            }
        }
    }
}

trait OptionReplaceExt<T> {
    fn replace_or_clear(&mut self, next: Option<T>) -> Option<T>;
}

impl<T> OptionReplaceExt<T> for Option<T> {
    fn replace_or_clear(&mut self, next: Option<T>) -> Option<T> {
        std::mem::replace(self, next)
    }
}
