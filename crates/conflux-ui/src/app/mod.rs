mod background_rules;
mod breakout_assign;
mod breakout_templates;
mod breakouts;
mod conference_events;
mod context;
mod device_hotplug;
mod layout_shortcuts;
pub(crate) mod media_bridge;
mod meeting_controls;
mod polling;
mod polls_composer;
mod prejoin_wiring;
mod presentation_controls;
mod session_actions;
pub(crate) mod settings_wiring;
mod vbss;
mod window_hooks;

use crate::chat::{MAX_CHAT_ROWS, append_chat_row_capped, make_system_divider};
use crate::config::UserSettings;
use crate::i18n::tr;
use crate::meeting_view::MeetingView;
use crate::prejoin_view::{
    LobbyView, PassphraseMode, PreJoinView, SaveRoomDialog, detect_url_passphrase_mode,
    error_requests_passcode,
};
use crate::session_machine::{SessionInput, SessionMachine};
use crate::settings_dialog::SettingsDialog;
#[cfg(any(debug_assertions, feature = "test-harness"))]
use crate::snapshots::spawn_snapshot_capture;
use crate::state::{LayoutMode, MediaState, UiMsg};
use crate::theme::{
    AppearanceMode, DockStyle, StatusKind, apply_appearance, load_app_css, set_dock_btn_state,
    set_header_status,
};
use context::{AppContext, HeaderWidgets};
use gtk4::glib;
use gtk4::prelude::*;
use gtk4::{Application, ApplicationWindow, HeaderBar, Stack, StackTransitionType};
use std::cell::{Cell, RefCell};
use std::collections::HashMap;
use std::rc::Rc;
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use tokio::sync::Mutex;

#[allow(clippy::too_many_arguments)]
pub fn build_ui(
    app: &Application,
    rt: Arc<tokio::runtime::Runtime>,
    initial_url: Option<String>,
    self_test: bool,
    media_e2e_test: bool,
    bbb_e2e_test: bool,
    ux_regression_test: bool,
    snapshot_dir: Option<std::path::PathBuf>,
) {
    load_app_css();
    let persist_settings = !self_test
        && !media_e2e_test
        && !bbb_e2e_test
        && !ux_regression_test
        && snapshot_dir.is_none();
    let loaded_settings = if persist_settings {
        UserSettings::load()
    } else {
        UserSettings::default()
    };
    crate::i18n::init_from_setting(&loaded_settings.language);
    conflux_media::set_hw_accel_enabled(loaded_settings.hardware_acceleration);
    conflux_media::set_global_segmentation_quality(conflux_media::SegmentationQuality::from_key(
        &loaded_settings.segmentation_quality,
    ));
    conflux_media::set_camera_resolution_preset(conflux_media::CameraResolutionPreset::from_key(
        &loaded_settings.camera_resolution,
    ));
    conflux_media::set_user_video_codec_policy(
        conflux_media::WebRtcVideoCodecPolicy::from_setting_key(
            &loaded_settings.video_codec_preference,
        ),
    );

    let (win_w, win_h) = crate::desktop_env::clamp_window_size_to_monitor(1180, 740, 760, 540);
    let window = ApplicationWindow::builder()
        .application(app)
        .title(tr("app.title"))
        .default_width(win_w)
        .default_height(win_h)
        .build();
    crate::video_paintable::bind_window_frame_clock(&window);

    // Register desktop actions (`app.present` for notification click-to-focus, `app.open-url`
    // for single-instance URI handler links clicked while Conflux is already open).
    if app.lookup_action("present").is_none() {
        let present_act = gtk4::gio::SimpleAction::new("present", None);
        let win_p = window.downgrade();
        present_act.connect_activate(move |_, _| {
            if let Some(w) = win_p.upgrade() {
                w.present();
            }
        });
        app.add_action(&present_act);
    }
    if app.lookup_action("quit").is_none() {
        let quit_act = gtk4::gio::SimpleAction::new("quit", None);
        let win_q = window.downgrade();
        quit_act.connect_activate(move |_, _| {
            if let Some(w) = win_q.upgrade() {
                w.close();
            }
        });
        app.add_action(&quit_act);
        settings_wiring::shortcuts::sync_quit_accelerator(app, &loaded_settings.shortcuts);
    }

    let header_bar = HeaderBar::new();
    header_bar.add_css_class("compact-header");

    // GNOME Settings-style Preferences Dialog (sidebar navigation with 7 categorized pages)
    let settings = SettingsDialog::new(&window, &loaded_settings);
    let initial_appearance = AppearanceMode::from_key(&loaded_settings.appearance);
    let header = HeaderWidgets::new(&header_bar, &loaded_settings, &settings.window);
    window.set_titlebar(Some(&header_bar));

    let stack = Stack::builder()
        .transition_type(StackTransitionType::Crossfade)
        .hhomogeneous(false)
        .vhomogeneous(false)
        .build();
    window.set_child(Some(&stack));

    // Only show View layout switcher & protocol badge when in an active meeting, and clear default button focus ring
    {
        let layout_btn_vis = header.layout_btn.clone();
        let protocol_badge_vis = header.protocol_badge.clone();
        let e2ee_badge_vis = header.e2ee_badge.clone();
        let window_focus = window.downgrade();
        stack.connect_visible_child_name_notify(move |s| {
            let in_meeting = s.visible_child_name().as_deref() == Some("meeting");
            layout_btn_vis.set_visible(in_meeting);
            if !in_meeting {
                protocol_badge_vis.set_visible(false);
                e2ee_badge_vis.set_visible(false);
            } else if !protocol_badge_vis.text().is_empty() {
                protocol_badge_vis.set_visible(true);
            }
            if in_meeting && let Some(win) = window_focus.upgrade() {
                GtkWindowExt::set_focus(&win, None::<&gtk4::Widget>);
            }
        });
    }

    // --- 1. Join Screen ("Green Room" two-column layout inside ScrolledWindow for narrow/laptop viewports) ---
    let prejoin = PreJoinView::new(&loaded_settings, initial_url);
    let prejoin_scroll = gtk4::ScrolledWindow::builder()
        .hscrollbar_policy(gtk4::PolicyType::Automatic)
        .vscrollbar_policy(gtk4::PolicyType::Automatic)
        .hexpand(true)
        .vexpand(true)
        .child(&prejoin.root)
        .build();
    stack.add_named(&prejoin_scroll, Some("join"));
    let active_passphrase_mode = Rc::new(Cell::new(detect_url_passphrase_mode(
        &prejoin.url_entry.text(),
    )));
    let save_room = SaveRoomDialog::new(&window);

    // Apply initial Appearance mode (default Auto: OS theme on Pre-Join/Settings + Dark call shell in Meeting)
    let active_appearance = Rc::new(RefCell::new(initial_appearance));
    {
        let main_w: gtk4::Window = window.clone().upcast();
        apply_appearance(
            initial_appearance,
            false,
            &[&main_w, &settings.window, &save_room.window],
        );
    }

    // --- 2. Lobby Screen ---
    let lobby = LobbyView::new();
    stack.add_named(&lobby.root, Some("lobby"));

    // --- 3. Active Meeting Screen ---
    let meeting = MeetingView::new(&header.hide_self_check, &header.enlarge_self_check);
    stack.add_named(&meeting.root, Some("meeting"));
    stack.set_visible_child_name("join");
    header_bar.pack_start(&meeting.presenter_dock_btn);
    header_bar.pack_end(&meeting.breakout_active_label);

    let initial_layout = LayoutMode::from_key(&loaded_settings.default_layout);
    match initial_layout {
        LayoutMode::Gallery => header.gallery_mode_btn.set_active(true),
        LayoutMode::Speaker => header.speaker_mode_btn.set_active(true),
        LayoutMode::TopStrip => header.top_strip_btn.set_active(true),
        LayoutMode::StripLeft => header.strip_left_btn.set_active(true),
        LayoutMode::SideBySide => header.side_by_side_btn.set_active(true),
        LayoutMode::Focus => header.focus_mode_btn.set_active(true),
    }
    header
        .hide_self_check
        .set_active(loaded_settings.hide_self_view);
    header
        .enlarge_self_check
        .set_active(loaded_settings.enlarge_self_view);
    header
        .hide_non_video_check
        .set_active(loaded_settings.hide_non_video);
    header
        .hide_whiteboard_check
        .set_active(loaded_settings.hide_whiteboard);

    let initial_selected_mic = settings.initial_selected_mic.clone();
    let initial_selected_speaker = settings.initial_selected_speaker.clone();
    let initial_selected_camera = settings.initial_selected_camera.clone();
    let initial_bg_effect = settings.initial_bg_effect.clone();
    let initial_audio_dsp = settings.initial_audio_dsp.clone();

    let media = Rc::new(RefCell::new(MediaState::with_settings(
        loaded_settings,
        persist_settings,
        initial_layout,
        initial_selected_mic,
        initial_selected_speaker,
        initial_selected_camera,
        initial_bg_effect,
        initial_audio_dsp,
    )));
    media.borrow_mut().stage_pager_slot = Some(meeting.stage_pager_slot.clone());

    {
        let main_w: gtk4::Window = window.clone().upcast();
        let sw_t = settings.window.clone();
        let dlg_t = save_room.window.clone();
        let app_mode = Rc::clone(&active_appearance);
        let media_app_vis = Rc::downgrade(&media);
        let stack_portal = stack.downgrade();
        let main_w_p = main_w.downgrade();
        let sw_p = sw_t.downgrade();
        let dlg_p = dlg_t.downgrade();
        let app_mode_p = Rc::clone(&active_appearance);
        let media_p = Rc::downgrade(&media);
        crate::desktop_env::start_portal_color_scheme_watcher(move |_| {
            let Some(mw) = main_w_p.upgrade() else {
                return;
            };
            let in_meeting = stack_portal
                .upgrade()
                .and_then(|s| s.visible_child_name())
                .as_deref()
                == Some("meeting");
            let mut extra: Vec<gtk4::Window> = Vec::new();
            if let Some(sw) = sw_p.upgrade() {
                extra.push(sw);
            }
            if let Some(dlg) = dlg_p.upgrade() {
                extra.push(dlg);
            }
            if let Some(m_rc) = media_p.upgrade() {
                let m = m_rc.borrow();
                if let Some(ref w) = m.popout_window {
                    extra.push(w.clone());
                }
                if let Some(ref pw) = m.presenter_window {
                    extra.push(pw.window().clone());
                }
            }
            let mut wins: Vec<&gtk4::Window> = vec![&mw];
            wins.extend(extra.iter());
            apply_appearance(*app_mode_p.borrow(), in_meeting, &wins);
        });
        // Single-instance URI activation (`app.open-url`): populate Pre-Join URL entry & focus.
        if app.lookup_action("open-url").is_none() {
            let open_act = gtk4::gio::SimpleAction::new("open-url", Some(glib::VariantTy::STRING));
            let url_entry_w = prejoin.url_entry.downgrade();
            let win_u = window.downgrade();
            open_act.connect_activate(move |_, param| {
                if let Some(url) = param.and_then(|v| v.str())
                    && !url.trim().is_empty()
                    && let Some(entry) = url_entry_w.upgrade()
                {
                    entry.set_text(url.trim());
                }
                if let Some(w) = win_u.upgrade() {
                    w.present();
                }
            });
            app.add_action(&open_act);
        }
        stack.connect_visible_child_name_notify(move |s| {
            let in_meeting = s.visible_child_name().as_deref() == Some("meeting");
            let mut extra: Vec<gtk4::Window> = Vec::new();
            if let Some(m_rc) = media_app_vis.upgrade() {
                let m = m_rc.borrow();
                if let Some(ref w) = m.popout_window {
                    extra.push(w.clone());
                }
                if let Some(ref pw) = m.presenter_window {
                    extra.push(pw.window().clone());
                }
            }
            let mut wins: Vec<&gtk4::Window> = vec![&main_w, &sw_t, &dlg_t];
            wins.extend(extra.iter());
            apply_appearance(*app_mode.borrow(), in_meeting, &wins);
        });
    }

    {
        let e2ee_badge_vis = header.e2ee_badge.clone();
        let controls_wrap_vis = meeting.controls_wrap.clone();
        let breakout_lbl_vis = meeting.breakout_active_label.clone();
        let media_e2ee_vis = Rc::downgrade(&media);
        stack.connect_visible_child_name_notify(move |s| {
            let in_meeting = s.visible_child_name().as_deref() == Some("meeting");
            if in_meeting {
                controls_wrap_vis.set_visible(true);
            } else {
                breakout_lbl_vis.set_visible(false);
            }
            let e2ee_active = in_meeting
                && media_e2ee_vis.upgrade().is_some_and(|m| {
                    m.borrow()
                        .webrtc_e2ee
                        .as_ref()
                        .is_some_and(|c| c.is_enabled())
                });
            e2ee_badge_vis.set_visible(e2ee_active);
        });
    }

    let (ui_tx, ui_rx) = async_channel::bounded::<UiMsg>(512);

    let ctx = Rc::new(AppContext {
        app: app.clone(),
        window: window.clone(),
        stack,
        rt,
        ui_tx,
        media,
        header,
        settings,
        prejoin,
        save_room,
        lobby,
        meeting,
        active_appearance,
        active_passphrase_mode,
        join_in_flight: Rc::new(Cell::new(false)),
        editing_room_id: Rc::new(RefCell::new(None)),
        capturing_shortcut: Rc::new(RefCell::new(None)),
        rebuild_rooms_fn: RefCell::new(None),
        sfb_client: Arc::new(std::sync::Mutex::new(None)),
        active_backend: Arc::new(Mutex::new(None)),
        parked_main_backend: Arc::new(Mutex::new(None)),
        in_breakout_mode: Arc::new(AtomicBool::new(false)),
        main_event_task: Arc::new(Mutex::new(None)),
        breakout_event_task: Arc::new(Mutex::new(None)),
        raised_state: Rc::new(RefCell::new(false)),
        programmatic_layout: Rc::new(Cell::new(false)),
        active_breakouts: Arc::new(Mutex::new(None)),
        active_breakout_rooms: Rc::new(RefCell::new(Vec::new())),
        breakout_plan: Rc::new(RefCell::new(
            breakout_assign::BreakoutAssignmentPlan::default(),
        )),
        breakout_room_names: Rc::new(RefCell::new(Vec::new())),
        breakout_template_ids: Rc::new(RefCell::new(Vec::new())),
        programmatic_breakout_tpl: Rc::new(Cell::new(false)),
        active_polls: Arc::new(Mutex::new(None)),
        current_poll_id: Rc::new(RefCell::new(None)),
        chat_recipients: Rc::new(RefCell::new(vec![(None, tr("chat.everyone"))])),
        can_moderate: Rc::new(Cell::new(false)),
        can_assign_presenter: Rc::new(Cell::new(false)),
        can_whiteboard_draw: Rc::new(Cell::new(false)),
        can_breakout_control: Rc::new(Cell::new(false)),
        can_breakout_duration: Rc::new(Cell::new(false)),
        can_breakout_free_join: Rc::new(Cell::new(false)),
        can_breakout_broadcast: Rc::new(Cell::new(false)),
        main_room_breakout_caps: Rc::new(Cell::new((false, false, false, false, false))),
        main_room_self_participant_id: Rc::new(RefCell::new(None)),
        can_audio: Rc::new(Cell::new(true)),
        can_video: Rc::new(Cell::new(true)),
        can_screenshare: Rc::new(Cell::new(true)),
        main_session_scope: Rc::new(RefCell::new(None)),
        active_slide_for_draw: Rc::new(RefCell::new(None)),
        wb_color_idx: Rc::new(Cell::new(0)),
        reaction_toast_gen: Rc::new(Cell::new(0)),
        probe_gen: Arc::new(AtomicU64::new(0)),
        nice_ice: Arc::new(Mutex::new(None)),
        app_sharing_offer: Arc::new(Mutex::new(None)),
        sharer_frame_rx: Arc::new(Mutex::new(None)),
        active_video_msis: Arc::new(Mutex::new(HashMap::new())),
        slot_labels: Arc::new(Mutex::new(HashMap::new())),
        vsr_task: Arc::new(Mutex::new(None)),
        av_neg_task: Arc::new(std::sync::Mutex::new(None)),
        av_act_task: Arc::new(std::sync::Mutex::new(None)),
        as_init_task: Arc::new(std::sync::Mutex::new(None)),
        pending_leave_task: Arc::new(std::sync::Mutex::new(None)),
        webrtc_start_task: Arc::new(std::sync::Mutex::new(None)),
        webrtc_start_gen: Arc::new(AtomicU64::new(0)),
        screencast_gen: Arc::new(AtomicU64::new(0)),
        portal_session_gen: Arc::new(AtomicU64::new(0)),
        vbss_gen: Arc::new(AtomicU64::new(0)),
        screencast_request_in_flight: Rc::new(Cell::new(None)),
        session_gen: Arc::new(AtomicU64::new(0)),
        breakout_gen: Arc::new(AtomicU64::new(0)),
        session_sm: RefCell::new(SessionMachine::new()),
        latest_presentation: Rc::new(RefCell::new(None)),
        presentation_render_pending: Rc::new(Cell::new(false)),
        auto_prejoin_mic: snapshot_dir.is_none(),
        device_hotplug_watcher: RefCell::new(None),
        programmatic_bg_sync: Rc::new(Cell::new(false)),
        active_conference_url: Rc::new(RefCell::new(None)),
    });

    // Populate audio/video device dropdowns asynchronously off the GTK main thread, and start
    // the live PipeWire / PulseAudio / V4L2 device hot-plug monitor (skipped during deterministic
    // headless test/snapshot runs so host USB changes never interfere with automated tests).
    if persist_settings {
        let tx_init = ctx.ui_tx.clone();
        std::thread::Builder::new()
            .name("conflux-device-init".into())
            .spawn(move || {
                let snap = conflux_media::DeviceSnapshot::capture_now();
                let _ = tx_init.send_blocking(UiMsg::DevicesInitialized(snap));
            })
            .ok();
        let tx_dev = ctx.ui_tx.clone();
        *ctx.device_hotplug_watcher.borrow_mut() =
            Some(conflux_media::DeviceHotplugWatcher::start(move |snap| {
                let _ = tx_dev.try_send(UiMsg::DevicesChanged(snap));
            }));
    }
    if (persist_settings || snapshot_dir.is_some()) && conflux_media::is_hw_accel_enabled() {
        let bg_active = !matches!(
            conflux_media::BackgroundEffect::from_key(
                &ctx.media.borrow().settings.background_effect
            ),
            conflux_media::BackgroundEffect::Off
        );
        settings_wiring::segmentation_ui::spawn_gpu_probe_refresh(ctx.ui_tx.clone(), bg_active);
    }

    // Sort & filter Participants list by actionable priority + direct metadata matching
    // (skipping avatar initials and hidden moderator popover menu labels).
    {
        let media_sort = Rc::clone(&ctx.media);
        ctx.meeting.participants_list.set_sort_func(move |a, b| {
            let m = media_sort.borrow();
            let key = |row: &gtk4::ListBoxRow| -> (u8, String) {
                let id = row.widget_name();
                let (name, status, in_lobby) = m
                    .participant_meta
                    .get(id.as_str())
                    .cloned()
                    .unwrap_or_default();
                let rank = if in_lobby {
                    0
                } else if m.raised_hands.contains(id.as_str()) {
                    1
                } else if status.contains("Moderator") || status.contains("Presenter") {
                    2
                } else {
                    3
                };
                (rank, name.to_ascii_lowercase())
            };
            let ka = key(a);
            let kb = key(b);
            match ka.cmp(&kb) {
                std::cmp::Ordering::Less => gtk4::Ordering::Smaller,
                std::cmp::Ordering::Equal => gtk4::Ordering::Equal,
                std::cmp::Ordering::Greater => gtk4::Ordering::Larger,
            }
        });
        let media_filter = Rc::clone(&ctx.media);
        let search_filter = ctx.meeting.participants_search.clone();
        ctx.meeting.participants_list.set_filter_func(move |row| {
            let query = search_filter.text().trim().to_ascii_lowercase();
            if query.is_empty() {
                return true;
            }
            let id = row.widget_name();
            let m = media_filter.borrow();
            if let Some((name, status, _)) = m.participant_meta.get(id.as_str()) {
                name.to_ascii_lowercase().contains(&query)
                    || status.to_ascii_lowercase().contains(&query)
            } else {
                false
            }
        });
    }

    // Wire all UI sub-modules
    settings_wiring::wire_settings(&ctx);
    polling::spawn_polling_timers(&ctx, snapshot_dir.is_some());
    prejoin_wiring::wire_prejoin(&ctx);
    layout_shortcuts::wire_layout_and_shortcuts(&ctx);
    breakout_templates::wire_breakout_templates_and_options(&ctx);
    polls_composer::wire_poll_composer(&ctx);
    presentation_controls::wire_presentation_controls(&ctx);
    meeting_controls::wire_meeting_controls(&ctx);
    session_actions::wire_session_actions(&ctx);

    // Keep the Pre-Join microphone level bar always live on the Join screen (skipped during
    // deterministic headless snapshot captures).
    if snapshot_dir.is_none() {
        ctx.ensure_prejoin_mic_monitor();
        let ctx_mic = Rc::downgrade(&ctx);
        ctx.stack.connect_visible_child_name_notify(move |s| {
            if s.visible_child_name().as_deref() == Some("join")
                && let Some(c) = ctx_mic.upgrade()
            {
                c.ensure_prejoin_mic_monitor();
            }
        });
    }

    // Main GTK event loop dispatcher
    {
        let ctx = Rc::clone(&ctx);
        glib::spawn_future_local(async move {
            while let Ok(mut raw_msg) = ui_rx.recv().await {
                let mut drop_stale = false;
                let msg = loop {
                    match raw_msg {
                        UiMsg::SessionScoped { session_gen, msg } => {
                            if session_gen != ctx.session_gen.load(Ordering::SeqCst) {
                                drop_stale = true;
                                break UiMsg::SessionScoped { session_gen, msg };
                            }
                            raw_msg = *msg;
                        }
                        UiMsg::MediaScoped {
                            session_gen,
                            webrtc_gen,
                            msg,
                        } => {
                            if session_gen != ctx.session_gen.load(Ordering::SeqCst)
                                || webrtc_gen != ctx.webrtc_start_gen.load(Ordering::SeqCst)
                            {
                                drop_stale = true;
                                break UiMsg::MediaScoped {
                                    session_gen,
                                    webrtc_gen,
                                    msg,
                                };
                            }
                            raw_msg = *msg;
                        }
                        UiMsg::BreakoutScoped {
                            session_gen,
                            breakout_gen,
                            msg,
                        } => {
                            if session_gen != ctx.session_gen.load(Ordering::SeqCst)
                                || breakout_gen != ctx.breakout_gen.load(Ordering::SeqCst)
                            {
                                drop_stale = true;
                                break UiMsg::BreakoutScoped {
                                    session_gen,
                                    breakout_gen,
                                    msg,
                                };
                            }
                            raw_msg = *msg;
                        }
                        other => break other,
                    }
                };
                if drop_stale {
                    // Close any stale WebRTC bridge and offload stale media/GStreamer resource
                    // drops to a blocking thread so `set_state(Null)` never runs on the GTK4 main loop.
                    ctx.rt.spawn_blocking(move || {
                        let mut cur = msg;
                        loop {
                            match cur {
                                UiMsg::SessionScoped { msg: inner, .. }
                                | UiMsg::MediaScoped { msg: inner, .. }
                                | UiMsg::BreakoutScoped { msg: inner, .. } => cur = *inner,
                                UiMsg::WebRtcMediaReady { bridge, .. } => {
                                    let _ = bridge
                                        .cmd_tx
                                        .try_send(conflux_core::WebRtcMediaCommand::Close);
                                    break;
                                }
                                other => {
                                    drop(other);
                                    break;
                                }
                            }
                        }
                    });
                    continue;
                }
                match msg {
                    UiMsg::SessionScoped { .. }
                    | UiMsg::MediaScoped { .. }
                    | UiMsg::BreakoutScoped { .. } => {}
                    UiMsg::Quit => {
                        ctx.ui_tx.close();
                        if let Some(watcher) = ctx.device_hotplug_watcher.borrow_mut().take() {
                            ctx.rt.spawn_blocking(move || drop(watcher));
                        }
                        ctx.teardown_media();
                        let pw = ctx.media.borrow_mut().presenter_window.take();
                        if let Some(pw) = pw {
                            pw.destroy();
                        }
                        ctx.settings.window.set_hide_on_close(false);
                        ctx.settings.window.destroy();
                        ctx.save_room.window.set_hide_on_close(false);
                        ctx.save_room.window.destroy();
                        ctx.window.close();
                        ctx.app.quit();
                        break;
                    }
                    UiMsg::CapabilitiesUpdated(caps) => {
                        ctx.apply_capabilities(&caps, true);
                        breakout_templates::rebuild_breakout_room_name_rows(&ctx);
                        breakout_assign::rebuild_breakout_assignment_panel(&ctx);
                    }
                    UiMsg::ProtocolBadge(text) => {
                        ctx.header.protocol_badge.set_text(&text);
                        if ctx.stack.visible_child_name().as_deref() == Some("meeting") {
                            ctx.header.protocol_badge.set_visible(!text.is_empty());
                        }
                    }
                    UiMsg::Conference(ev) => {
                        conference_events::handle_conference_event(&ctx, ev);
                    }
                    UiMsg::ProbeResult { probe_gen, result } => {
                        if probe_gen == ctx.probe_gen.load(Ordering::SeqCst)
                            && !ctx.join_in_flight.get()
                            && ctx.stack.visible_child_name().as_deref() == Some("join")
                        {
                            match result {
                                Ok(summary) => {
                                    crate::prejoin_view::set_join_status_info(
                                        &ctx.prejoin.join_status,
                                        &summary,
                                    );
                                }
                                Err(err) => {
                                    let safe = conflux_common::redact_url_secrets(&err);
                                    crate::prejoin_view::set_join_status_error(
                                        &ctx.prejoin.join_status,
                                        &format!("Probe failed: {safe}"),
                                    );
                                }
                            }
                        }
                    }
                    UiMsg::JoinError(err) => {
                        let safe_err = conflux_common::redact_url_secrets(&err);
                        let err = safe_err;
                        let cur_gen = ctx.session_gen.load(Ordering::SeqCst);
                        let _ = ctx.drive_session(SessionInput::JoinFailed {
                            session_gen: cur_gen,
                        });
                        let already_tried_passcode = ctx.active_passphrase_mode.get()
                            == PassphraseMode::Passcode
                            && !ctx.prejoin.e2ee_entry.text().trim().is_empty();
                        ctx.teardown_media();
                        ctx.cleanup_session_on_exit(true, false);
                        *ctx.latest_presentation.borrow_mut() = None;
                        ctx.stack.set_visible_child_name("join");
                        ctx.ensure_prejoin_mic_monitor();
                        ctx.header.layout_btn.set_visible(false);
                        ctx.header.protocol_badge.set_visible(false);
                        ctx.header.protocol_badge.set_text("");
                        set_header_status(
                            &ctx.header.status_pill,
                            &ctx.header.status_dot,
                            &ctx.header.status_badge,
                            StatusKind::Off,
                            "Error",
                            &err,
                        );
                        if error_requests_passcode(&err) {
                            ctx.active_passphrase_mode.set(PassphraseMode::Passcode);
                            ctx.prejoin
                                .passphrase_label
                                .set_text(&tr("prejoin.passcode_required"));
                            ctx.prejoin
                                .e2ee_entry
                                .set_placeholder_text(Some(&tr("prejoin.passcode_placeholder")));
                            ctx.prejoin.e2ee_active_hint.set_visible(false);
                            ctx.prejoin.passphrase_box.set_visible(true);
                            if already_tried_passcode {
                                ctx.prejoin.e2ee_entry.set_text("");
                                crate::prejoin_view::set_join_status_error(
                                    &ctx.prejoin.join_status,
                                    "Incorrect passcode — please try again.",
                                );
                            } else {
                                crate::prejoin_view::set_join_status_info(
                                    &ctx.prejoin.join_status,
                                    &tr("prejoin.passcode_detected_hint"),
                                );
                            }
                            ctx.prejoin.e2ee_entry.grab_focus();
                        } else {
                            crate::prejoin_view::set_join_status_error(
                                &ctx.prejoin.join_status,
                                &format!("Join failed: {err}"),
                            );
                        }
                    }
                    UiMsg::MediaStatus(text) => {
                        if ctx.stack.visible_child_name().as_deref() != Some("meeting") {
                            continue;
                        }
                        ctx.media.borrow_mut().last_media_detail = text.clone();
                        ctx.header.status_pill.set_tooltip_text(Some(&text));
                    }
                    UiMsg::DevicesInitialized(snapshot) => {
                        device_hotplug::handle_devices_initialized(&ctx, snapshot);
                    }
                    UiMsg::DevicesChanged(snapshot) => {
                        device_hotplug::handle_devices_changed(&ctx, snapshot);
                    }
                    UiMsg::GpuCapabilitiesReady {
                        video_summary,
                        effects_gpu,
                    } => {
                        let summary = if conflux_media::is_hw_accel_enabled() {
                            video_summary
                        } else {
                            "Disabled (Software CPU)".to_string()
                        };
                        ctx.settings
                            .hw_accel_hint
                            .set_text(&format!("GPU: {summary}"));
                        let seg_lbl = if !conflux_media::is_hw_accel_enabled() {
                            settings_wiring::segmentation_ui::format_gpu_status_label_nonblocking()
                        } else if let Some(name) = effects_gpu.as_deref() {
                            settings_wiring::segmentation_ui::format_gpu_status_label_from_adapter(
                                Some(name),
                            )
                        } else {
                            settings_wiring::segmentation_ui::format_gpu_status_label_nonblocking()
                        };
                        ctx.settings.bg_adv.seg_gpu_status_lbl.set_text(&seg_lbl);
                    }
                    UiMsg::SwitchToBreakoutRoom {
                        room_name,
                        join_url,
                    } => {
                        breakouts::handle_switch_to_breakout_room(&ctx, room_name, join_url);
                    }
                    UiMsg::ReturnToMainRoom => {
                        breakouts::handle_return_to_main_room(&ctx);
                    }
                    UiMsg::ScreenCastEndedExternally(sc_gen) => {
                        if ctx.stack.visible_child_name().as_deref() == Some("meeting")
                            && sc_gen == ctx.screencast_gen.load(Ordering::SeqCst)
                        {
                            let _ = ctx.stop_local_screen_share();
                        }
                    }
                    UiMsg::PortalScreenCastClosed(portal_gen) => {
                        if ctx.stack.visible_child_name().as_deref() == Some("meeting")
                            && portal_gen == ctx.portal_session_gen.load(Ordering::SeqCst)
                        {
                            let _ = ctx.stop_local_screen_share();
                        }
                    }
                    m @ (UiMsg::GalleryStreamAdded(_)
                    | UiMsg::GalleryStreamAnnounced { .. }
                    | UiMsg::GalleryStreamLabeledAdded { .. }
                    | UiMsg::GalleryStreamRemoved(_)
                    | UiMsg::WebRtcMediaReady { .. }
                    | UiMsg::WebRtcMediaFailed { .. }
                    | UiMsg::WebRtcSimulcastChanged(_)
                    | UiMsg::WebRtcVideoCodecChanged(_)
                    | UiMsg::WebRtcSpeakers(_)
                    | UiMsg::RdpScreenFrameReady { .. }
                    | UiMsg::VbssMediaReady { .. }
                    | UiMsg::RdpScreenStopped
                    | UiMsg::SrtpAudioReady { .. }
                    | UiMsg::SrtpVideoReady { .. }
                    | UiMsg::ScreenCastReady(_)
                    | UiMsg::ScreenShareCodecRestarted { .. }) => {
                        media_bridge::handle_media_msg(&ctx, m);
                    }
                    UiMsg::ChatSendFailed { text, error } => {
                        if ctx.stack.visible_child_name().as_deref() != Some("meeting") {
                            continue;
                        }
                        let current = ctx
                            .meeting
                            .chat_buffer
                            .text(
                                &ctx.meeting.chat_buffer.start_iter(),
                                &ctx.meeting.chat_buffer.end_iter(),
                                false,
                            )
                            .to_string();
                        if current.trim().is_empty() {
                            ctx.meeting.chat_buffer.set_text(&text);
                        }
                        let now_hhmm = jiff::Zoned::now().strftime("%H:%M").to_string();
                        let safe = conflux_common::redact_url_secrets(&error);
                        append_chat_row_capped(
                            &ctx.meeting.chat_list,
                            &make_system_divider(
                                &format!("Message failed to send: {safe}"),
                                &now_hhmm,
                            ),
                            MAX_CHAT_ROWS,
                        );
                        let scroll_c = ctx.meeting.chat_scroll.clone();
                        glib::idle_add_local_once(move || {
                            let adj = scroll_c.vadjustment();
                            adj.set_value(adj.upper() - adj.page_size());
                        });
                    }
                    UiMsg::RaiseHandFailed { reverted_to, error } => {
                        if ctx.stack.visible_child_name().as_deref() != Some("meeting") {
                            continue;
                        }
                        *ctx.raised_state.borrow_mut() = reverted_to;
                        ctx.meeting
                            .local_preview_hand_badge
                            .set_visible(reverted_to);
                        if reverted_to {
                            set_dock_btn_state(
                                &ctx.meeting.raise_hand_btn,
                                "conflux-hand-symbolic",
                                &tr("dock.lower_hand"),
                                DockStyle::Active,
                            );
                        } else {
                            set_dock_btn_state(
                                &ctx.meeting.raise_hand_btn,
                                "conflux-hand-symbolic",
                                &tr("dock.raise_hand"),
                                DockStyle::Normal,
                            );
                        }
                        let safe = conflux_common::redact_url_secrets(&error);
                        ctx.show_toast(&format!("Raise hand failed: {safe}"), 4);
                    }
                    UiMsg::ActionErrorToast(msg) | UiMsg::ActionStatusToast(msg) => {
                        if ctx.stack.visible_child_name().as_deref() != Some("meeting") {
                            continue;
                        }
                        ctx.show_toast(&conflux_common::redact_url_secrets(&msg), 4);
                    }
                    UiMsg::BreakoutBroadcastFailed { text, error } => {
                        if ctx.stack.visible_child_name().as_deref() != Some("meeting") {
                            continue;
                        }
                        if ctx
                            .meeting
                            .breakout_broadcast_entry
                            .text()
                            .trim()
                            .is_empty()
                        {
                            ctx.meeting.breakout_broadcast_entry.set_text(&text);
                        }
                        let safe = conflux_common::redact_url_secrets(&error);
                        ctx.show_toast(&format!("Broadcast failed: {safe}"), 4);
                    }
                    UiMsg::PollCreateFailed {
                        question,
                        options,
                        error,
                    } => {
                        if ctx.stack.visible_child_name().as_deref() != Some("meeting") {
                            continue;
                        }
                        if ctx.meeting.poll_question_entry.text().trim().is_empty() {
                            ctx.meeting.poll_question_entry.set_text(&question);
                        }
                        // Restore custom poll options if the composer is currently blank so
                        // the presenter doesn't lose drafted choices on a transient error.
                        let existing = polls_composer::collect_custom_poll_option_texts(
                            &ctx.meeting.poll_custom_options_list,
                        );
                        if existing.iter().all(|s| s.trim().is_empty()) && options.len() >= 2 {
                            let is_default_yn = options.len() == 2
                                && options[0] == tr("polls.yes")
                                && options[1] == tr("polls.no");
                            if !is_default_yn {
                                while let Some(c) =
                                    ctx.meeting.poll_custom_options_list.first_child()
                                {
                                    ctx.meeting.poll_custom_options_list.remove(&c);
                                }
                                for opt in &options {
                                    polls_composer::append_poll_option_row(&ctx, opt);
                                }
                                ctx.meeting.poll_options_expander.set_expanded(true);
                                polls_composer::sync_poll_start_button_label(&ctx);
                            }
                        }
                        let safe = conflux_common::redact_url_secrets(&error);
                        ctx.show_toast(&format!("Failed to start poll: {safe}"), 4);
                    }
                }
            }
        });
    }

    window.present();

    #[cfg(any(debug_assertions, feature = "test-harness"))]
    {
        if self_test || media_e2e_test || bbb_e2e_test || ux_regression_test {
            let harness_handles = ctx.to_test_harness_handles();
            if self_test {
                crate::test_harness::spawn_self_test(harness_handles.clone());
            }
            if media_e2e_test {
                crate::test_harness::spawn_media_e2e_test(harness_handles.clone());
            }
            if bbb_e2e_test {
                crate::test_harness::spawn_bbb_e2e_test(harness_handles.clone());
            }
            if ux_regression_test {
                crate::test_harness::spawn_ux_regression_test(harness_handles);
            }
        }

        if let Some(dir) = snapshot_dir {
            spawn_snapshot_capture(ctx.to_snapshot_widgets(), dir);
        }
    }
    #[cfg(not(any(debug_assertions, feature = "test-harness")))]
    let _ = (
        self_test,
        media_e2e_test,
        bbb_e2e_test,
        ux_regression_test,
        snapshot_dir,
    );
}
