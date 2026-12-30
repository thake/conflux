//! Protocol-blind UI event handler for [`conflux_media::NativeMediaEvent`].

use super::*;
use conflux_media::NativeMediaEvent;

pub(super) fn handle_native_media_event(ctx: &Rc<AppContext>, ev: NativeMediaEvent) {
    let stack = &ctx.stack;
    match ev {
        NativeMediaEvent::AudioStarted { mic_muted } => {
            if stack.visible_child_name().as_deref() != Some("meeting") {
                return;
            }
            let mic_lbl = tr(if mic_muted { "dock.muted" } else { "dock.mic" });
            set_dock_btn_state(
                &ctx.meeting.mic_btn,
                if mic_muted {
                    "microphone-disabled-symbolic"
                } else {
                    "audio-input-microphone-symbolic"
                },
                &mic_lbl,
                if mic_muted {
                    DockStyle::Danger
                } else {
                    DockStyle::Normal
                },
            );
            let m = ctx.media.borrow();
            if let Some(ref pw) = m.presenter_window {
                pw.sync_control_states(&m);
            }
        }
        NativeMediaEvent::VideoReady { want_camera } => {
            if stack.visible_child_name().as_deref() != Some("meeting") {
                return;
            }
            if want_camera && ctx.can_video.get() {
                ctx.meeting.cam_btn.emit_clicked();
            }
        }
        NativeMediaEvent::LocalVideoPreview(sink) => {
            if stack.visible_child_name().as_deref() != Some("meeting") {
                return;
            }
            let paintable = crate::video_paintable::coalesce_video_paintable(
                sink.property::<gdk::Paintable>("paintable"),
            );
            ctx.meeting
                .local_preview_picture
                .set_paintable(Some(&paintable));
            let (show_floating, need_stage_sync) = {
                let m = ctx.media.borrow();
                crate::meeting_view::sync_docked_self_paintable(&m, Some(&paintable));
                (
                    m.should_show_floating_self_pip(),
                    m.settings.enlarge_self_view,
                )
            };
            ctx.meeting.local_preview_frame.set_visible(show_floating);
            if need_stage_sync {
                ctx.rebuild_stage();
            }
        }
        NativeMediaEvent::LocalVideoStopped => {
            ctx.meeting
                .local_preview_picture
                .set_paintable(None::<&gdk::Paintable>);
            ctx.meeting.local_preview_frame.set_visible(false);
            let need_stage_sync = {
                let m = ctx.media.borrow();
                crate::meeting_view::sync_docked_self_paintable(&m, None);
                if let Some(ref pw) = m.presenter_window {
                    pw.sync_control_states(&m);
                }
                m.settings.enlarge_self_view || m.docked_self_tile.is_some()
            };
            set_dock_btn_state(
                &ctx.meeting.cam_btn,
                "camera-disabled-symbolic",
                &tr("dock.camera"),
                DockStyle::Danger,
            );
            if need_stage_sync {
                ctx.rebuild_stage();
            }
        }
        NativeMediaEvent::RemoteVideoAdded {
            stream_id,
            label,
            sink,
        } => {
            if stack.visible_child_name().as_deref() != Some("meeting") {
                return;
            }
            let (added, switched_to_speaker) = {
                let mut m = ctx.media.borrow_mut();
                if m.remote_tiles.iter().any(|t| t.ssrc == stream_id) {
                    (false, None)
                } else {
                    let paintable = crate::video_paintable::coalesce_video_paintable(
                        sink.property::<gdk::Paintable>("paintable"),
                    );
                    let is_share = crate::state::is_screen_share_tile(stream_id, &label);
                    m.remote_tiles.push(RemoteTileData {
                        ssrc: stream_id,
                        mid: None,
                        label: label.clone(),
                        paintable,
                    });
                    info!(
                        ssrc = stream_id,
                        %label,
                        tiles = m.remote_tiles.len(),
                        "Added remote native video tile to Gallery View"
                    );
                    let switched = if is_share {
                        m.auto_pin_screenshare_tile(stream_id)
                    } else {
                        None
                    };
                    (true, switched)
                }
            };
            if let Some(target_layout) = switched_to_speaker {
                ctx.sync_layout_radio(target_layout);
            }
            if added {
                let has_popout = {
                    let m = ctx.media.borrow();
                    m.popout_window.is_some() || m.screen_popped_out
                };
                if has_popout {
                    sync_popout_window(
                        &ctx.meeting.stage_container,
                        &ctx.meeting.video_picture,
                        &ctx.meeting.local_preview_frame,
                        &ctx.media,
                        &ctx.header.layout_btn,
                        &ctx.header.popout_screen_check,
                    );
                } else {
                    ctx.rebuild_stage();
                }
                ctx.sync_whiteboard_toolbar_visibility();
            }
        }
        NativeMediaEvent::RemoteVideoRemoved { stream_id } => {
            let (removed, restored_layout) = {
                let mut m = ctx.media.borrow_mut();
                let before = m.remote_tiles.len();
                m.remote_tiles.retain(|t| t.ssrc != stream_id);
                m.pinned_ssrcs.retain(|&s| s != stream_id);
                let removed = m.remote_tiles.len() != before;
                let restored = if removed {
                    m.maybe_restore_layout_after_screenshare()
                } else {
                    None
                };
                (removed, restored)
            };
            if let Some(prev) = restored_layout {
                ctx.sync_layout_radio(prev);
            }
            if removed {
                ctx.rebuild_stage();
                ctx.sync_whiteboard_toolbar_visibility();
            }
        }
        NativeMediaEvent::ScreenShareFrameReady { slot, pending } => {
            pending.store(false, std::sync::atomic::Ordering::Release);
            let Some(frame) = slot.lock().ok().and_then(|mut g| g.take()) else {
                return;
            };
            if stack.visible_child_name().as_deref() != Some("meeting") {
                return;
            }
            let Some(stride_u32) = frame.width.checked_mul(4) else {
                return;
            };
            let stride = stride_u32 as usize;
            let Some(expected_bytes) = stride.checked_mul(frame.height as usize) else {
                return;
            };
            if frame.width == 0 || frame.height == 0 || frame.rgba.len() < expected_bytes {
                return;
            }
            let bytes = glib::Bytes::from_owned(frame.rgba);
            let tex = gdk::MemoryTexture::new(
                frame.width as i32,
                frame.height as i32,
                gdk::MemoryFormat::R8g8b8a8,
                &bytes,
                stride,
            );
            ctx.meeting.video_picture.set_paintable(Some(&tex));
            let (became_active, switched_layout) = {
                let mut m = ctx.media.borrow_mut();
                m.stage_content_resolution = Some((frame.width, frame.height));
                if !m.stage_content_active || m.stage_is_whiteboard {
                    m.stage_content_active = true;
                    m.stage_is_whiteboard = false;
                    let switched = if !m.screen_popped_out && m.layout_mode == LayoutMode::Gallery {
                        let target = m.settings.pinned_layout_mode();
                        m.layout_before_auto_screenshare
                            .get_or_insert(LayoutMode::Gallery);
                        m.layout_mode = target;
                        Some(target)
                    } else {
                        None
                    };
                    (true, switched)
                } else {
                    (false, None)
                }
            };
            if became_active {
                if let Some(target_layout) = switched_layout {
                    ctx.sync_layout_radio(target_layout);
                }
                ctx.header
                    .status_pill
                    .set_tooltip_text(Some("Viewing remote screen share"));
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
        }
        NativeMediaEvent::ScreenShareSinkReady(sink) => {
            if stack.visible_child_name().as_deref() != Some("meeting") {
                return;
            }
            let paintable = crate::video_paintable::coalesce_video_paintable(
                sink.property::<gdk::Paintable>("paintable"),
            );
            ctx.meeting.video_picture.set_paintable(Some(&paintable));
            let switched_layout = {
                let mut m = ctx.media.borrow_mut();
                m.stage_content_active = true;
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
        NativeMediaEvent::ScreenShareLocalStarted {
            is_monitor,
            position,
            portal_size,
            tooltip,
            status_notice,
        } => {
            if stack.visible_child_name().as_deref() != Some("meeting") {
                return;
            }
            let cleared_remote = {
                let mut m = ctx.media.borrow_mut();
                let was_remote = m.stage_content_active && !m.stage_is_whiteboard;
                if was_remote {
                    m.stage_content_active = false;
                    m.screen_popped_out = false;
                    m.stage_content_resolution = None;
                    m.screen_zoom = 1.0;
                }
                if let Some(ref native) = m.native_media {
                    m.screen_audio_active = native.telemetry().screen_audio_active;
                }
                was_remote
            };
            if cleared_remote {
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
                &tr("dock.stop_share"),
                DockStyle::Danger,
            );
            ctx.header.status_pill.set_tooltip_text(Some(&tooltip));
            if std::env::var("CONFLUX_FAKE_MEDIA").is_ok() {
                crate::presenter_window::show_presenter_window_deferred(&ctx.media, false);
            } else {
                ctx.apply_share_started_window_mode(is_monitor, position, portal_size);
            }
            if let Some(msg) = status_notice {
                if let Some(ref pw) = ctx.media.borrow().presenter_window {
                    pw.set_status_notice(&msg);
                }
                ctx.show_toast(&msg, 5);
            }
        }
        NativeMediaEvent::ScreenShareStopped { stopped_local } => {
            if stack.visible_child_name().as_deref() != Some("meeting") {
                return;
            }
            let (cleared_stage, restored_layout, pw_to_hide, unfs) = {
                let mut m = ctx.media.borrow_mut();
                let mut unfs = false;
                if stopped_local {
                    ctx.screencast_gen
                        .fetch_add(1, std::sync::atomic::Ordering::SeqCst);
                    ctx.portal_session_gen
                        .fetch_add(1, std::sync::atomic::Ordering::SeqCst);
                    m.share_placement_gen = m.share_placement_gen.wrapping_add(1);
                    m.auto_unfullscreen_placement_gen = None;
                    m.fake_screen_sharing = false;
                    m.screen_audio_active = false;
                    unfs = std::mem::replace(&mut m.auto_fullscreened_for_share, false);
                }
                let cleared = if !m.stage_is_whiteboard && m.stage_content_active {
                    m.stage_content_active = false;
                    m.screen_popped_out = false;
                    m.stage_content_resolution = None;
                    m.screen_zoom = 1.0;
                    true
                } else {
                    false
                };
                let restored = if cleared {
                    m.maybe_restore_layout_after_screenshare()
                } else {
                    None
                };
                (
                    cleared,
                    restored,
                    stopped_local.then(|| m.presenter_window.clone()).flatten(),
                    unfs,
                )
            };
            if let Some(prev) = restored_layout {
                ctx.sync_layout_radio(prev);
            }
            if stopped_local {
                crate::presenter_window::restore_main_window_if_hidden(&ctx.media, &ctx.window);
                if unfs {
                    ctx.window.unfullscreen();
                }
                if let Some(pw) = pw_to_hide {
                    pw.hide();
                }
                ctx.meeting.presenter_dock_btn.set_visible(false);
                set_dock_btn_state(
                    &ctx.meeting.share_btn,
                    "screen-shared-symbolic",
                    &tr("dock.share"),
                    DockStyle::Normal,
                );
                ctx.header
                    .status_pill
                    .set_tooltip_text(Some("Connected to meeting"));
            }
            if cleared_stage {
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
                ctx.sync_whiteboard_toolbar_visibility();
            }
        }
        NativeMediaEvent::ScreenShareFailed(reason) => {
            if stack.visible_child_name().as_deref() != Some("meeting") {
                return;
            }
            let _ = ctx.stop_local_screen_share();
            ctx.show_toast(&format!("Screen share failed: {reason}"), 5);
        }
        NativeMediaEvent::LocalAudioMuted(muted) => {
            if stack.visible_child_name().as_deref() != Some("meeting") {
                return;
            }
            if muted {
                {
                    let mut m = ctx.media.borrow_mut();
                    m.ptt_active = false;
                    m.prejoin_join_muted = true;
                    m.screen_audio_active = false;
                    if let Some(ref pw) = m.presenter_window {
                        pw.sync_control_states(&m);
                    }
                }
                set_dock_btn_state(
                    &ctx.meeting.mic_btn,
                    "microphone-disabled-symbolic",
                    &tr("dock.muted"),
                    DockStyle::Danger,
                );
            }
        }
        NativeMediaEvent::SystemNotice(text) => {
            if stack.visible_child_name().as_deref() != Some("meeting") {
                return;
            }
            let now_hhmm = jiff::Zoned::now().strftime("%H:%M").to_string();
            append_chat_row_capped(
                &ctx.meeting.chat_list,
                &make_system_divider(&text, &now_hhmm),
                MAX_CHAT_ROWS,
            );
        }
        NativeMediaEvent::MediaStatus(text) => {
            if stack.visible_child_name().as_deref() != Some("meeting") {
                return;
            }
            ctx.media.borrow_mut().last_media_detail = text.clone();
            ctx.header.status_pill.set_tooltip_text(Some(&text));
        }
        NativeMediaEvent::StatusTooltip(text) => {
            if stack.visible_child_name().as_deref() != Some("meeting") {
                return;
            }
            ctx.header.status_pill.set_tooltip_text(Some(&text));
        }
    }
}
