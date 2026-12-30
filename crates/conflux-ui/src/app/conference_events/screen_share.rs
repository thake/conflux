use super::*;

pub(super) fn handle_screen_share_started(
    ctx: &Rc<AppContext>,
    presenter_id: String,
    presenter_name: String,
) {
    let chat_list = ctx.meeting.chat_list.clone();
    let media = Rc::clone(&ctx.media);
    let name_entry = ctx.prejoin.name_entry.clone();
    let presenter_dock = ctx.meeting.presenter_dock_btn.clone();
    let rt = Arc::clone(&ctx.rt);
    let share_btn = ctx.meeting.share_btn.clone();
    let status_pill = ctx.header.status_pill.clone();
    if let Some(sfb_c) = ctx.active_sfb_client()
        && sfb_c.try_read().ok().is_some_and(|c| c.is_vbss_enabled())
        && !presenter_id.starts_with('/')
    {
        // On VbSS-enabled SfB 2019/SE servers, ignore synthetic `"presenter"` events from
        // `conversation.activeModalities`; wait for the authoritative `rel="applicationSharer"`
        // event carrying the participant URI.
        return;
    }
    status_pill.set_tooltip_text(Some(&format!("{presenter_name} is sharing their screen")));
    let local_name = {
        let raw = name_entry.text().trim().to_string();
        if !raw.is_empty() {
            raw
        } else {
            let m = media.borrow();
            let n = m.local_display_name.trim();
            if n.is_empty() {
                UserSettings::default().display_name
            } else {
                n.to_string()
            }
        }
    };
    let is_self_presenter = {
        let m = media.borrow();
        match m.self_participant_id.as_deref() {
            Some(sid) if !presenter_id.is_empty() => sid == presenter_id.as_str(),
            _ => presenter_name.trim().eq_ignore_ascii_case(&local_name),
        }
    };
    let remote_takeover = {
        let m = media.borrow();
        (m.screencast.is_some()
            || m.screen_capture.is_some()
            || m.webrtc_screen_tx.is_some()
            || m.vbss_video_tx.is_some()
            || m.fake_screen_sharing)
            && !is_self_presenter
            && presenter_name != "Presenter"
    };
    if remote_takeover {
        info!(%presenter_name, "Another participant took over screen sharing — stopping local share and switching to viewer");
        let (pw_to_hide, webrtc_cmd_tx, unfs) = {
            let mut m = media.borrow_mut();
            ctx.screencast_gen
                .fetch_add(1, std::sync::atomic::Ordering::SeqCst);
            ctx.portal_session_gen
                .fetch_add(1, std::sync::atomic::Ordering::SeqCst);
            m.share_placement_gen = m.share_placement_gen.wrapping_add(1);
            m.auto_unfullscreen_placement_gen = None;
            if let Some(h) = m.rdp_task.take() {
                h.abort();
            }
            if let Ok(mut g) = ctx.as_init_task.lock()
                && let Some(h) = g.take()
            {
                h.abort();
            }
            super::super::vbss::clear_vbss_state(&mut m, &rt, &ctx.vbss_gen);
            m.stop_screen_audio_async(&rt);
            m.fake_screen_sharing = false;
            m.stop_screenshare_pipelines_async(&rt);
            if !m.stage_is_whiteboard {
                m.rdp_active = false;
            }
            let unfs = std::mem::replace(&mut m.auto_fullscreened_for_share, false);
            (m.presenter_window.clone(), m.webrtc_cmd_tx.clone(), unfs)
        };
        if let Some(cmd_tx) = webrtc_cmd_tx {
            let _ = cmd_tx.try_send(conflux_core::WebRtcMediaCommand::SetScreenShareActive {
                active: false,
                width: 0,
                height: 0,
                has_audio: false,
            });
        }
        crate::presenter_window::restore_main_window_if_hidden(&media, &ctx.window);
        if unfs {
            ctx.window.unfullscreen();
        }
        if let Some(pw) = pw_to_hide {
            pw.hide();
        }
        presenter_dock.set_visible(false);
        set_dock_btn_state(
            &share_btn,
            "screen-shared-symbolic",
            &tr("dock.share"),
            DockStyle::Normal,
        );
        status_pill.set_tooltip_text(Some(&format!("Viewing {presenter_name}'s screen")));
    }
    if let Some(sfb_c) = ctx.active_sfb_client()
        && !is_self_presenter
    {
        let now_hhmm = jiff::Zoned::now().strftime("%H:%M").to_string();
        append_chat_row_capped(
            &chat_list,
            &make_system_divider(&format!("{presenter_name} started sharing"), &now_hhmm),
            MAX_CHAT_ROWS,
        );
        super::super::vbss::spawn_sfb_screen_viewer(ctx, sfb_c, presenter_id, remote_takeover);
    }
}

pub(super) fn handle_screen_share_stopped(ctx: &Rc<AppContext>, presenter_id: String) {
    let chat_list = ctx.meeting.chat_list.clone();
    let media = Rc::clone(&ctx.media);
    let presenter_dock_for_loop = ctx.meeting.presenter_dock_btn.clone();
    let share_btn_for_loop = ctx.meeting.share_btn.clone();
    let stage_container = ctx.meeting.stage_container.clone();
    let video_picture = ctx.meeting.video_picture.clone();
    let local_preview_for_loop = ctx.meeting.local_preview_frame.clone();
    let layout_btn_for_loop = ctx.header.layout_btn.clone();
    let is_sfb = ctx.active_sfb_client().is_some();
    if is_sfb {
        let now_hhmm = jiff::Zoned::now().strftime("%H:%M").to_string();
        append_chat_row_capped(
            &chat_list,
            &make_system_divider("Screen sharing stopped", &now_hhmm),
            MAX_CHAT_ROWS,
        );
    }
    let (stopped_local, restored_layout) = {
        let mut m = media.borrow_mut();
        let is_local_presenter = presenter_id.is_empty()
            || m.self_participant_id.as_deref() == Some(presenter_id.as_str());
        let stopped_local = if is_local_presenter {
            ctx.screencast_gen
                .fetch_add(1, std::sync::atomic::Ordering::SeqCst);
            ctx.portal_session_gen
                .fetch_add(1, std::sync::atomic::Ordering::SeqCst);
            m.share_placement_gen = m.share_placement_gen.wrapping_add(1);
            m.auto_unfullscreen_placement_gen = None;
            let was_rdp_sharing = m.screen_capture.is_some();
            if was_rdp_sharing && let Some(h) = m.rdp_task.take() {
                h.abort();
            }
            let had_vbss = m.vbss_video_tx.is_some();
            let had_pipes = m.stop_screenshare_pipelines_async(&ctx.rt);
            let had_fake = std::mem::replace(&mut m.fake_screen_sharing, false);
            m.stop_screen_audio_async(&ctx.rt);
            let stopped = was_rdp_sharing || had_pipes || had_vbss || had_fake;
            if stopped && let Some(ref cmd_tx) = m.webrtc_cmd_tx {
                let _ = cmd_tx.try_send(conflux_core::WebRtcMediaCommand::SetScreenShareActive {
                    active: false,
                    width: 0,
                    height: 0,
                    has_audio: false,
                });
            }
            stopped
        } else {
            false
        };
        // Only clear remote screen-share tiles when a remote presenter stopped (or when
        // `presenter_id` is empty and we were NOT stopping a local share — otherwise
        // stopping our own share in a multi-sharer room would wipe concurrent remote shares!).
        let restored = if !is_local_presenter || (presenter_id.is_empty() && !stopped_local) {
            let target_name = if !presenter_id.is_empty() {
                m.roster_participants
                    .iter()
                    .find(|(id, _)| id == &presenter_id)
                    .map(|(_, name)| name.clone())
            } else {
                None
            };
            if let Some(name) = target_name.as_deref() {
                let expected_label = format!("{name} (Screen Share)");
                let has_exact_match = m.remote_tiles.iter().any(|t| {
                    crate::state::is_screen_share_tile(t.ssrc, &t.label)
                        && t.label.eq_ignore_ascii_case(&expected_label)
                });
                if has_exact_match {
                    m.remote_tiles.retain(|t| {
                        !(crate::state::is_screen_share_tile(t.ssrc, &t.label)
                            && t.label.eq_ignore_ascii_case(&expected_label))
                    });
                } else {
                    // Named presenter's tile was already removed by GalleryStreamRemoved
                    // (or used a generic label): never wipe other named presenters' shares!
                    m.remote_tiles.retain(|t| {
                        !(crate::state::is_screen_share_tile(t.ssrc, &t.label)
                            && t.label.eq_ignore_ascii_case("Screen Share"))
                    });
                }
            } else if !presenter_id.is_empty() && m.webrtc_cmd_tx.is_some() {
                // Unmatched non-empty `presenter_id` on a WebRTC-managed call (e.g. BBB 4.0
                // LiveKit GraphQL sending an old stream ID after LiveKit already delivered the
                // next presenter's named track): only clear generic `"Screen Share"` tiles and
                // let `GalleryStreamRemoved` own named remote track teardown.
                m.remote_tiles.retain(|t| {
                    !(crate::state::is_screen_share_tile(t.ssrc, &t.label)
                        && t.label.eq_ignore_ascii_case("Screen Share"))
                });
            } else {
                m.remote_tiles
                    .retain(|t| !crate::state::is_screen_share_tile(t.ssrc, &t.label));
            }
            let active_ssrcs: std::collections::HashSet<u32> =
                m.remote_tiles.iter().map(|t| t.ssrc).collect();
            m.pinned_ssrcs.retain(|s| active_ssrcs.contains(s));
            m.maybe_restore_layout_after_screenshare()
        } else {
            None
        };
        (stopped_local, restored)
    };
    if let Some(prev) = restored_layout {
        ctx.sync_layout_radio(prev);
    }
    if stopped_local {
        // Restore main window BEFORE unfullscreening or hiding `PresenterWindow` so Wayland
        // always processes `unfullscreen()` on a mapped surface and `connect_hide` sees
        // `main_window_hidden_for_share == false` and releases `main_window_hold_guard`.
        crate::presenter_window::restore_main_window_if_hidden(&media, &ctx.window);
        if std::mem::replace(&mut media.borrow_mut().auto_fullscreened_for_share, false) {
            ctx.window.unfullscreen();
        }
        let pw = media.borrow().presenter_window.clone();
        if let Some(pw) = pw {
            pw.hide();
        }
        presenter_dock_for_loop.set_visible(false);
        set_dock_btn_state(
            &share_btn_for_loop,
            "screen-shared-symbolic",
            &tr("dock.share"),
            DockStyle::Normal,
        );
        ctx.header
            .status_pill
            .set_tooltip_text(Some("Connected to meeting"));
    }
    let has_popout = {
        let m = media.borrow();
        m.popout_window.is_some() || m.screen_popped_out
    };
    if has_popout {
        sync_popout_window(
            &stage_container,
            &video_picture,
            &local_preview_for_loop,
            &media,
            &layout_btn_for_loop,
            &ctx.header.popout_screen_check,
        );
    } else {
        rebuild_stage(
            &stage_container,
            &video_picture,
            &local_preview_for_loop,
            &media,
            &layout_btn_for_loop,
        );
    }
    ctx.sync_whiteboard_toolbar_visibility();
    if is_sfb {
        crate::app::vbss::handle_rdp_screen_stopped(ctx);
    }
}
