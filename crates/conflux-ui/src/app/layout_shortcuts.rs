use super::context::AppContext;
use crate::chat::sync_drawer_ui;
use crate::i18n::tr;
use crate::shortcuts::{matches_binding_with_keycode, matches_key_only_with_keycode};
use crate::stage::{rebuild_stage, sync_popout_window};
use crate::state::LayoutMode;
use crate::theme::{DockStyle, set_dock_btn_state};
use gtk4::gdk;
use gtk4::glib;
use gtk4::prelude::*;
use gtk4::{CheckButton, EventControllerKey, TextView};
use std::rc::Rc;

pub(crate) fn wire_layout_and_shortcuts(ctx: &Rc<AppContext>) {
    let breakouts_dock_btn = ctx.meeting.breakouts_dock_btn.clone();
    let cam_btn = ctx.meeting.cam_btn.clone();
    let controls_wrap = ctx.meeting.controls_wrap.clone();
    let diagnostics_hud_check = ctx.header.diagnostics_hud_check.clone();
    let focus_mode_btn = ctx.header.focus_mode_btn.clone();
    let fullscreen_check = ctx.header.fullscreen_check.clone();
    let fullscreen_overlay_btn = ctx.meeting.fullscreen_overlay_btn.clone();
    let gallery_mode_btn = ctx.header.gallery_mode_btn.clone();
    let hide_non_video_check = ctx.header.hide_non_video_check.clone();
    let hide_self_check = ctx.header.hide_self_check.clone();
    let enlarge_self_check = ctx.header.enlarge_self_check.clone();
    let hide_whiteboard_check = ctx.header.hide_whiteboard_check.clone();
    let layout_btn = ctx.header.layout_btn.clone();
    let layout_popover = ctx.header.layout_popover.clone();
    let leave_btn = ctx.meeting.leave_btn.clone();
    let local_preview_frame = ctx.meeting.local_preview_frame.clone();
    let media = Rc::clone(&ctx.media);
    let mic_btn = ctx.meeting.mic_btn.clone();
    let people_dock_btn = ctx.meeting.people_dock_btn.clone();
    let polls_dock_btn = ctx.meeting.polls_dock_btn.clone();
    let popout_screen_check = ctx.header.popout_screen_check.clone();
    let programmatic_layout = Rc::clone(&ctx.programmatic_layout);
    let raise_hand_btn = ctx.meeting.raise_hand_btn.clone();
    let share_btn = ctx.meeting.share_btn.clone();
    let show_sidebar_check = ctx.header.show_sidebar_check.clone();
    let strip_left_btn = ctx.header.strip_left_btn.clone();
    let side_by_side_btn = ctx.header.side_by_side_btn.clone();
    let sidebar = ctx.meeting.sidebar.clone();
    let sidebar_close_btn = ctx.meeting.sidebar_close_btn.clone();
    let sidebar_dock_btn = ctx.meeting.sidebar_dock_btn.clone();
    let sidebar_stack = ctx.meeting.sidebar_stack.clone();
    let sidebar_title = ctx.meeting.sidebar_title.clone();
    let speaker_mode_btn = ctx.header.speaker_mode_btn.clone();
    let stack = ctx.stack.clone();
    let stage_container = ctx.meeting.stage_container.clone();
    let top_strip_btn = ctx.header.top_strip_btn.clone();
    let video_picture = ctx.meeting.video_picture.clone();
    let wb_draw_toggle_btn = ctx.meeting.wb_draw_toggle_btn.clone();
    let window = ctx.window.clone();

    // Initial stage render + Layout Switcher handlers
    rebuild_stage(
        &stage_container,
        &video_picture,
        &local_preview_frame,
        &media,
        &layout_btn,
    );
    let prog_layout_ref = Rc::clone(&programmatic_layout);
    let ctx_layout = Rc::downgrade(ctx);
    {
        let wire_layout = |btn: &CheckButton, mode: LayoutMode| {
            let media = Rc::clone(&media);
            let stage_container = stage_container.clone();
            let video_picture = video_picture.clone();
            let local_preview_frame = local_preview_frame.clone();
            let layout_btn = layout_btn.clone();
            let layout_popover = layout_popover.clone();
            let prog_flag = Rc::clone(&prog_layout_ref);
            let ctx_w = ctx_layout.clone();
            btn.connect_toggled(move |b| {
                if b.is_active() {
                    let is_programmatic = prog_flag.get();
                    {
                        let mut m = media.borrow_mut();
                        if m.layout_mode != mode {
                            m.stage_page = 0;
                        }
                        m.layout_mode = mode;
                        if !is_programmatic {
                            m.layout_before_auto_screenshare = None;
                            m.settings.default_layout = mode.as_key().to_string();
                            if m.persist_settings {
                                m.settings.save();
                            }
                        }
                    }
                    rebuild_stage(
                        &stage_container,
                        &video_picture,
                        &local_preview_frame,
                        &media,
                        &layout_btn,
                    );
                    if let Some(c) = ctx_w.upgrade() {
                        c.sync_whiteboard_toolbar_visibility();
                    }
                    if !is_programmatic {
                        layout_popover.popdown();
                    }
                }
            });
        };
        wire_layout(&gallery_mode_btn, LayoutMode::Gallery);
        wire_layout(&speaker_mode_btn, LayoutMode::Speaker);
        wire_layout(&top_strip_btn, LayoutMode::TopStrip);
        wire_layout(&strip_left_btn, LayoutMode::StripLeft);
        wire_layout(&side_by_side_btn, LayoutMode::SideBySide);
        wire_layout(&focus_mode_btn, LayoutMode::Focus);

        // Keep layout radio buttons in sync when stage.rs switches layout on click-to-pin
        let media_sync = Rc::clone(&media);
        let prog_sync = Rc::clone(&programmatic_layout);
        let g_btn = gallery_mode_btn.clone();
        let s_btn = speaker_mode_btn.clone();
        let t_btn = top_strip_btn.clone();
        let sl_btn = strip_left_btn.clone();
        let sb_btn = side_by_side_btn.clone();
        let f_btn = focus_mode_btn.clone();
        layout_popover.connect_show(move |_| {
            let mode = media_sync.borrow().layout_mode;
            prog_sync.set(true);
            match mode {
                LayoutMode::Gallery => g_btn.set_active(true),
                LayoutMode::Speaker => s_btn.set_active(true),
                LayoutMode::TopStrip => t_btn.set_active(true),
                LayoutMode::StripLeft => sl_btn.set_active(true),
                LayoutMode::SideBySide => sb_btn.set_active(true),
                LayoutMode::Focus => f_btn.set_active(true),
            }
            prog_sync.set(false);
        });
    }
    {
        let mut m = media.borrow_mut();
        m.self_enlarge_check = Some(enlarge_self_check.downgrade());
        m.self_hide_check = Some(hide_self_check.downgrade());
        m.self_hand_badge = Some(ctx.meeting.local_preview_hand_badge.downgrade());
        m.self_reaction_badge = Some(ctx.meeting.local_preview_reaction_badge.downgrade());
        m.self_mute_badge = Some(ctx.meeting.local_preview_mute_badge.downgrade());
        m.whiteboard_draw_bar = Some(ctx.meeting.whiteboard_draw_bar.downgrade());
    }
    {
        let media = Rc::clone(&media);
        let stage_c = stage_container.clone();
        let vid_c = video_picture.clone();
        let pip_c = local_preview_frame.clone();
        let lb_c = layout_btn.clone();
        enlarge_self_check.connect_toggled(move |b| {
            {
                let mut m = media.borrow_mut();
                m.settings.enlarge_self_view = b.is_active();
                if m.persist_settings {
                    m.settings.save();
                }
            }
            rebuild_stage(&stage_c, &vid_c, &pip_c, &media, &lb_c);
        });
    }
    {
        // Rebuild the stage whenever the local camera paintable changes while Enlarge Self-View
        // is docked (or was docked), so starting/stopping/hot-switching the webcam immediately
        // mounts/removes the in-grid/in-strip self-view tile.
        let media_p = Rc::clone(&media);
        let stage_p = stage_container.downgrade();
        let vid_p = video_picture.downgrade();
        let pip_p = local_preview_frame.downgrade();
        let lb_p = layout_btn.downgrade();
        ctx.meeting
            .local_preview_picture
            .connect_notify_local(Some("paintable"), move |_, _| {
                let (m_c, s_w, v_w, p_w, l_w) = (
                    Rc::clone(&media_p),
                    stage_p.clone(),
                    vid_p.clone(),
                    pip_p.clone(),
                    lb_p.clone(),
                );
                glib::idle_add_local_once(move || {
                    let needs_rebuild = {
                        let m = m_c.borrow();
                        m.settings.enlarge_self_view || m.docked_self_tile.is_some()
                    };
                    if needs_rebuild
                        && let (Some(s), Some(v), Some(p), Some(l)) =
                            (s_w.upgrade(), v_w.upgrade(), p_w.upgrade(), l_w.upgrade())
                    {
                        rebuild_stage(&s, &v, &p, &m_c, &l);
                    }
                });
            });
    }
    crate::stage::wire_self_pip_drag(
        &ctx.meeting.local_preview_clamp,
        &local_preview_frame,
        &stage_container,
        &media,
    );
    {
        let media = Rc::clone(&media);
        let local_preview_frame = local_preview_frame.clone();
        let stage_c = stage_container.clone();
        let vid_c = video_picture.clone();
        let lb_c = layout_btn.clone();
        hide_self_check.connect_toggled(move |b| {
            let hide = b.is_active();
            let (has_cam, show_floating) = {
                let mut m = media.borrow_mut();
                m.hide_self_view = hide;
                m.settings.hide_self_view = hide;
                if m.persist_settings {
                    m.settings.save();
                }
                let has_cam =
                    m.srtp_video_tx.is_some() || m.webrtc_video_tx.is_some() || m.video.is_some();
                (has_cam, m.should_show_floating_self_pip())
            };
            local_preview_frame.set_visible(has_cam && show_floating);
            rebuild_stage(&stage_c, &vid_c, &local_preview_frame, &media, &lb_c);
        });
    }
    {
        let media = Rc::clone(&media);
        let stage_container = stage_container.clone();
        let video_picture = video_picture.clone();
        let local_preview_frame = local_preview_frame.clone();
        let layout_btn = layout_btn.clone();
        hide_non_video_check.connect_toggled(move |b| {
            {
                let mut m = media.borrow_mut();
                m.hide_non_video = b.is_active();
                m.settings.hide_non_video = b.is_active();
                if m.persist_settings {
                    m.settings.save();
                }
            }
            rebuild_stage(
                &stage_container,
                &video_picture,
                &local_preview_frame,
                &media,
                &layout_btn,
            );
        });
    }
    {
        let media = Rc::clone(&media);
        let stage_container = stage_container.clone();
        let video_picture = video_picture.clone();
        let local_preview_frame = local_preview_frame.clone();
        let layout_btn = layout_btn.clone();
        let wb_draw_toggle_hb = wb_draw_toggle_btn.clone();
        let popout_check_hb = popout_screen_check.clone();
        let ctx_hb = Rc::downgrade(ctx);
        hide_whiteboard_check.connect_toggled(move |b| {
            let hide = b.is_active();
            {
                let mut m = media.borrow_mut();
                m.hide_whiteboard = hide;
                m.settings.hide_whiteboard = hide;
                if m.persist_settings {
                    m.settings.save();
                }
            }
            if hide {
                wb_draw_toggle_hb.set_active(false);
            }
            if let Some(c) = ctx_hb.upgrade() {
                c.sync_whiteboard_toolbar_visibility();
            }
            sync_popout_window(
                &stage_container,
                &video_picture,
                &local_preview_frame,
                &media,
                &layout_btn,
                &popout_check_hb,
            );
            rebuild_stage(
                &stage_container,
                &video_picture,
                &local_preview_frame,
                &media,
                &layout_btn,
            );
        });
    }
    {
        let sidebar = sidebar.clone();
        let sidebar_stack_c = sidebar_stack.clone();
        let sidebar_title_c = sidebar_title.clone();
        let chat_dock_c = sidebar_dock_btn.clone();
        let people_dock_c = people_dock_btn.clone();
        let breakouts_dock_c = breakouts_dock_btn.clone();
        let polls_dock_c = polls_dock_btn.clone();
        let more_btn_c = ctx.meeting.more_btn.clone();
        let chat_scroll_c = ctx.meeting.chat_scroll.clone();
        let chat_list_c = ctx.meeting.chat_list.clone();
        let media_c = Rc::clone(&media);
        show_sidebar_check.connect_toggled(move |b| {
            let open = b.is_active();
            let tab = sidebar_stack_c
                .visible_child_name()
                .map(|s| s.to_string())
                .unwrap_or_else(|| "chat".to_string());
            let (count, unread, first_unread_row, had_unread) = {
                let mut m = media_c.borrow_mut();
                let (first_unread, had_unread) = if open && tab == "chat" {
                    let had = m.unread_chat_count > 0;
                    m.unread_chat_count = 0;
                    if let Some(ref pw) = m.presenter_window {
                        pw.sync_control_states(&m);
                    }
                    (m.first_unread_chat_row.take(), had)
                } else {
                    (None, false)
                };
                (
                    m.participant_meta.len(),
                    m.unread_chat_count,
                    first_unread,
                    had_unread,
                )
            };
            sync_drawer_ui(
                &sidebar,
                &sidebar_stack_c,
                &sidebar_title_c,
                &chat_dock_c,
                &people_dock_c,
                open,
                &tab,
                count,
                unread,
            );
            if open && tab == "chat" {
                crate::chat::scroll_chat_on_open(
                    &chat_scroll_c,
                    &chat_list_c,
                    first_unread_row,
                    had_unread,
                );
            }
            // UX Fix #5: Keep Breakouts & Polls dock buttons cleanly synced with active sidebar tab
            set_dock_btn_state(
                &breakouts_dock_c,
                "view-grid-symbolic",
                &tr("dock.rooms"),
                if open && tab == "breakouts" {
                    DockStyle::Active
                } else {
                    DockStyle::Normal
                },
            );
            let has_unread_poll = {
                let mut m = media_c.borrow_mut();
                if open && tab == "polls" {
                    m.has_unread_poll = false;
                }
                m.has_unread_poll
            };
            if !has_unread_poll && !people_dock_c.has_css_class("dock-btn-unread") {
                more_btn_c.remove_css_class("dock-btn-unread");
            }
            let polls_lbl = if open && tab == "polls" {
                tr("dock.polls")
            } else if has_unread_poll {
                format!("{} •", tr("dock.polls"))
            } else {
                tr("dock.polls")
            };
            set_dock_btn_state(
                &polls_dock_c,
                "view-list-symbolic",
                &polls_lbl,
                if open && tab == "polls" {
                    DockStyle::Active
                } else if has_unread_poll {
                    DockStyle::Unread
                } else {
                    DockStyle::Normal
                },
            );
            if open && tab == "breakouts" {
                sidebar_title_c.set_text(&tr("sidebar.breakouts_title"));
            } else if open && tab == "polls" {
                sidebar_title_c.set_text(&tr("sidebar.polls_title"));
            }
        });
    }
    {
        let sidebar = sidebar.clone();
        let sidebar_stack_c = sidebar_stack.clone();
        let sidebar_title_c = sidebar_title.clone();
        let chat_dock_c = sidebar_dock_btn.clone();
        let people_dock_c = people_dock_btn.clone();
        let breakouts_dock_c = breakouts_dock_btn.clone();
        let polls_dock_c = polls_dock_btn.clone();
        let show_sidebar_c = show_sidebar_check.clone();
        let chat_scroll_c = ctx.meeting.chat_scroll.clone();
        let chat_list_c = ctx.meeting.chat_list.clone();
        let media_c = Rc::clone(&media);
        sidebar_dock_btn.connect_clicked(move |_| {
            let open = show_sidebar_c.is_active();
            let on_chat = sidebar_stack_c.visible_child_name().as_deref() == Some("chat");
            if open && on_chat {
                show_sidebar_c.set_active(false);
            } else {
                sidebar_stack_c.set_visible_child_name("chat");
                if !open {
                    show_sidebar_c.set_active(true);
                } else {
                    let (count, first_unread_row, had_unread) = {
                        let mut m = media_c.borrow_mut();
                        let had = m.unread_chat_count > 0;
                        m.unread_chat_count = 0;
                        if let Some(ref pw) = m.presenter_window {
                            pw.sync_control_states(&m);
                        }
                        (
                            m.participant_meta.len(),
                            m.first_unread_chat_row.take(),
                            had,
                        )
                    };
                    sync_drawer_ui(
                        &sidebar,
                        &sidebar_stack_c,
                        &sidebar_title_c,
                        &chat_dock_c,
                        &people_dock_c,
                        true,
                        "chat",
                        count,
                        0,
                    );
                    crate::chat::scroll_chat_on_open(
                        &chat_scroll_c,
                        &chat_list_c,
                        first_unread_row,
                        had_unread,
                    );
                    set_dock_btn_state(
                        &breakouts_dock_c,
                        "view-grid-symbolic",
                        &tr("dock.rooms"),
                        DockStyle::Normal,
                    );
                    let has_unread_poll = media_c.borrow().has_unread_poll;
                    let polls_lbl = if has_unread_poll {
                        format!("{} •", tr("dock.polls"))
                    } else {
                        tr("dock.polls")
                    };
                    set_dock_btn_state(
                        &polls_dock_c,
                        "view-list-symbolic",
                        &polls_lbl,
                        if has_unread_poll {
                            DockStyle::Unread
                        } else {
                            DockStyle::Normal
                        },
                    );
                }
            }
        });
    }
    {
        let sidebar = sidebar.clone();
        let sidebar_stack_c = sidebar_stack.clone();
        let sidebar_title_c = sidebar_title.clone();
        let chat_dock_c = sidebar_dock_btn.clone();
        let people_dock_c = people_dock_btn.clone();
        let breakouts_dock_c = breakouts_dock_btn.clone();
        let polls_dock_c = polls_dock_btn.clone();
        let show_sidebar_c = show_sidebar_check.clone();
        let media_c = Rc::clone(&media);
        people_dock_btn.connect_clicked(move |_| {
            let open = show_sidebar_c.is_active();
            let on_people = sidebar_stack_c.visible_child_name().as_deref() == Some("people");
            if open && on_people {
                show_sidebar_c.set_active(false);
            } else {
                sidebar_stack_c.set_visible_child_name("people");
                let (count, unread, has_unread_poll) = {
                    let m = media_c.borrow();
                    (
                        m.participant_meta.len(),
                        m.unread_chat_count,
                        m.has_unread_poll,
                    )
                };
                if !open {
                    show_sidebar_c.set_active(true);
                } else {
                    sync_drawer_ui(
                        &sidebar,
                        &sidebar_stack_c,
                        &sidebar_title_c,
                        &chat_dock_c,
                        &people_dock_c,
                        true,
                        "people",
                        count,
                        unread,
                    );
                    set_dock_btn_state(
                        &breakouts_dock_c,
                        "view-grid-symbolic",
                        &tr("dock.rooms"),
                        DockStyle::Normal,
                    );
                    let polls_lbl = if has_unread_poll {
                        format!("{} •", tr("dock.polls"))
                    } else {
                        tr("dock.polls")
                    };
                    set_dock_btn_state(
                        &polls_dock_c,
                        "view-list-symbolic",
                        &polls_lbl,
                        if has_unread_poll {
                            DockStyle::Unread
                        } else {
                            DockStyle::Normal
                        },
                    );
                }
            }
        });
    }
    {
        let show_sidebar_c = show_sidebar_check.clone();
        sidebar_close_btn.connect_clicked(move |_| {
            show_sidebar_c.set_active(false);
        });
    }
    {
        let media = Rc::clone(&media);
        let stage_container = stage_container.clone();
        let video_picture = video_picture.clone();
        let local_preview_frame = local_preview_frame.clone();
        let layout_btn = layout_btn.clone();
        let popout_check_ref = popout_screen_check.clone();
        let layout_popover = layout_popover.clone();
        let wb_draw_toggle_po = wb_draw_toggle_btn.clone();
        let ctx_po = Rc::downgrade(ctx);
        popout_screen_check.connect_toggled(move |b| {
            let popped = b.is_active();
            if popped {
                let has_share = {
                    let m = media.borrow();
                    let has_webrtc_ss = m
                        .remote_tiles
                        .iter()
                        .any(|t| crate::state::is_screen_share_tile(t.ssrc, &t.label));
                    let has_rdp = m.rdp_active && !(m.stage_is_whiteboard && m.hide_whiteboard);
                    has_webrtc_ss || has_rdp
                };
                if !has_share {
                    b.set_active(false);
                    if let Some(c) = ctx_po.upgrade() {
                        c.show_toast(&tr("stage.popout_nothing_shared"), 3);
                    }
                    layout_popover.popdown();
                    return;
                }
                wb_draw_toggle_po.set_active(false);
            }
            media.borrow_mut().screen_popped_out = popped;
            if let Some(c) = ctx_po.upgrade() {
                c.sync_whiteboard_toolbar_visibility();
            }
            sync_popout_window(
                &stage_container,
                &video_picture,
                &local_preview_frame,
                &media,
                &layout_btn,
                &popout_check_ref,
            );
            layout_popover.popdown();
        });
    }
    {
        let window_fs = window.downgrade();
        let controls_fs = controls_wrap.clone();
        let sidebar_fs = sidebar.clone();
        let show_sidebar_fs = show_sidebar_check.clone();
        let fs_overlay_btn = fullscreen_overlay_btn.clone();
        let layout_popover_fs = layout_popover.clone();
        let media_fs = Rc::clone(&media);
        fullscreen_check.connect_toggled(move |b| {
            let fs = b.is_active();
            let auto_share_fs = media_fs.borrow().auto_fullscreened_for_share;
            if fs {
                if !auto_share_fs {
                    let mut m = media_fs.borrow_mut();
                    m.share_placement_gen = m.share_placement_gen.wrapping_add(1);
                }
                if !auto_share_fs
                    && let Some(w) = window_fs.upgrade()
                    && !w.is_fullscreen()
                {
                    w.fullscreen();
                }
                controls_fs.set_visible(true);
                // Keep the sidebar intact when fullscreen was entered automatically to move
                // Conflux onto a second monitor during screen sharing.
                if !auto_share_fs {
                    if show_sidebar_fs.is_active() {
                        show_sidebar_fs.set_active(false);
                    }
                    sidebar_fs.set_visible(false);
                }
                set_dock_btn_state(
                    &fs_overlay_btn,
                    "view-restore-symbolic",
                    &tr("dock.exit_fullscreen"),
                    DockStyle::Active,
                );
                fs_overlay_btn.set_tooltip_text(Some(&tr("dock.exit_fullscreen_tooltip")));
            } else {
                {
                    let mut m = media_fs.borrow_mut();
                    m.auto_fullscreened_for_share = false;
                    let is_auto_unfs =
                        m.auto_unfullscreen_placement_gen.take() == Some(m.share_placement_gen);
                    if !is_auto_unfs {
                        m.share_placement_gen = m.share_placement_gen.wrapping_add(1);
                    }
                }
                if let Some(w) = window_fs.upgrade()
                    && w.is_fullscreen()
                {
                    w.unfullscreen();
                }
                controls_fs.set_visible(true);
                sidebar_fs.set_visible(show_sidebar_fs.is_active());
                set_dock_btn_state(
                    &fs_overlay_btn,
                    "view-fullscreen-symbolic",
                    &tr("dock.fullscreen"),
                    DockStyle::Normal,
                );
                fs_overlay_btn.set_tooltip_text(Some(&tr("dock.fullscreen_tooltip")));
            }
            layout_popover_fs.popdown();
        });
    }
    {
        let fullscreen_check_sync = fullscreen_check.clone();
        window.connect_fullscreened_notify(move |w| {
            let is_fs = w.is_fullscreen();
            if fullscreen_check_sync.is_active() != is_fs {
                fullscreen_check_sync.set_active(is_fs);
            }
        });
    }
    {
        let fullscreen_check_toggle = fullscreen_check.clone();
        fullscreen_overlay_btn.connect_clicked(move |_| {
            fullscreen_check_toggle.set_active(!fullscreen_check_toggle.is_active());
        });
    }
    // Global keyboard shortcuts (F11/Esc Fullscreen, Ctrl+M/D Mic, Ctrl+E Cam,
    // Configurable industry-standard keyboard shortcuts + Push-to-Talk
    {
        let key_ctrl = EventControllerKey::new();
        // Capture phase ensures Push-to-Talk (Space) and global shortcuts intercept keys
        // before a focused call-control button (such as Leave Meeting) can accidentally activate.
        key_ctrl.set_propagation_phase(gtk4::PropagationPhase::Capture);
        let fullscreen_check_key = fullscreen_check.clone();
        let stack_key = stack.clone();
        let window_key = window.downgrade();
        let mic_btn_key = mic_btn.clone();
        let cam_btn_key = cam_btn.clone();
        let share_btn_key = share_btn.clone();
        let raise_hand_key = raise_hand_btn.clone();
        let chat_btn_key = sidebar_dock_btn.clone();
        let people_btn_key = people_dock_btn.clone();
        let leave_btn_key = leave_btn.clone();
        let diag_hud_chk_key = diagnostics_hud_check.clone();
        let media_key = Rc::clone(&media);
        let stage_key = stage_container.clone();
        let video_pic_key = video_picture.clone();
        let pip_key = local_preview_frame.clone();
        let layout_btn_key = layout_btn.clone();
        let ui_tx_key = ctx.ui_tx.clone();
        key_ctrl.connect_key_pressed(move |_, key, keycode, mods| {
            let hit = |b: &str| crate::shortcuts::matches_binding_with_keycode(b, key, keycode, mods);
            let shortcuts = media_key.borrow().settings.shortcuts.clone();
            let typing = window_key
                .upgrade()
                .and_then(|w| GtkWindowExt::focus(&w))
                .map(|w| w.is::<gtk4::Editable>() || w.is::<TextView>())
                .unwrap_or(false);
            let has_mod = mods.intersects(
                gdk::ModifierType::CONTROL_MASK
                    | gdk::ModifierType::ALT_MASK
                    | gdk::ModifierType::SUPER_MASK,
            );
            let is_fn_key = matches!(
                key,
                gdk::Key::F1
                    | gdk::Key::F2
                    | gdk::Key::F3
                    | gdk::Key::F4
                    | gdk::Key::F5
                    | gdk::Key::F6
                    | gdk::Key::F7
                    | gdk::Key::F8
                    | gdk::Key::F9
                    | gdk::Key::F10
                    | gdk::Key::F11
                    | gdk::Key::F12
            );
            if (!typing || has_mod || is_fn_key) && hit(&shortcuts.toggle_fullscreen) {
                if stack_key.visible_child_name().as_deref() == Some("meeting")
                    || fullscreen_check_key.is_active()
                {
                    fullscreen_check_key.set_active(!fullscreen_check_key.is_active());
                    return glib::Propagation::Stop;
                }
                return glib::Propagation::Proceed;
            }
            if key == gdk::Key::Escape && fullscreen_check_key.is_active() {
                fullscreen_check_key.set_active(false);
                return glib::Propagation::Stop;
            }
            if stack_key.visible_child_name().as_deref() != Some("meeting") {
                return glib::Propagation::Proceed;
            }
            // Skip unmodified character shortcuts while typing inside a chat or text entry
            if !typing || has_mod || is_fn_key {
                if hit(&shortcuts.toggle_mic) {
                    if mic_btn_key.property::<bool>("visible") {
                        mic_btn_key.emit_clicked();
                    }
                    return glib::Propagation::Stop;
                }
                if hit(&shortcuts.toggle_camera) {
                    if cam_btn_key.property::<bool>("visible") {
                        cam_btn_key.emit_clicked();
                    }
                    return glib::Propagation::Stop;
                }
                if hit(&shortcuts.toggle_screen_share) {
                    if share_btn_key.property::<bool>("visible") {
                        share_btn_key.emit_clicked();
                    }
                    return glib::Propagation::Stop;
                }
                if hit(&shortcuts.toggle_raise_hand) && raise_hand_key.property::<bool>("visible") {
                    raise_hand_key.emit_clicked();
                    return glib::Propagation::Stop;
                }
                if hit(&shortcuts.toggle_chat) {
                    if chat_btn_key.property::<bool>("visible") {
                        chat_btn_key.emit_clicked();
                    }
                    return glib::Propagation::Stop;
                }
                if hit(&shortcuts.toggle_people) {
                    people_btn_key.emit_clicked();
                    return glib::Propagation::Stop;
                }
                if hit(&shortcuts.leave_meeting) {
                    leave_btn_key.emit_clicked();
                    return glib::Propagation::Stop;
                }
                if hit("Ctrl+Shift+I") {
                    diag_hud_chk_key.set_active(!diag_hud_chk_key.is_active());
                    return glib::Propagation::Stop;
                }
            }
            let ctrl = mods.contains(gdk::ModifierType::CONTROL_MASK);
            if ctrl {
                let zoom_delta: Option<Option<f64>> = match key {
                    gdk::Key::plus | gdk::Key::equal | gdk::Key::KP_Add => Some(Some(0.25)),
                    gdk::Key::minus | gdk::Key::KP_Subtract => Some(Some(-0.25)),
                    gdk::Key::_0 | gdk::Key::KP_0 | gdk::Key::agrave => Some(None),
                    _ => None,
                };
                if let Some(delta) = zoom_delta {
                    let changed = {
                        let mut m = media_key.borrow_mut();
                        if m.is_rdp_inline() {
                            let next = match delta {
                                Some(d) => (m.screen_zoom + d).clamp(1.0, 3.0),
                                None => 1.0,
                            };
                            let diff = (next - m.screen_zoom).abs() > 0.01;
                            m.screen_zoom = next;
                            diff
                        } else {
                            false
                        }
                    };
                    if changed {
                        rebuild_stage(
                            &stage_key,
                            &video_pic_key,
                            &pip_key,
                            &media_key,
                            &layout_btn_key,
                        );
                        return glib::Propagation::Stop;
                    }
                    return glib::Propagation::Proceed;
                }
            }
            // Push-to-Talk: consume OS key auto-repeat even if a modifier key was released
            // before the base key (matches key-release `matches_key_only_with_keycode` behavior).
            if !typing
                && media_key.borrow().ptt_active
                && matches_key_only_with_keycode(&shortcuts.push_to_talk, key, keycode)
            {
                return glib::Propagation::Stop;
            }
            // Push-to-Talk: hold configured PTT key while muted (and not typing) to unmute temporarily
            if !typing
                && mic_btn_key.property::<bool>("visible")
                && matches_binding_with_keycode(&shortcuts.push_to_talk, key, keycode, mods)
            {
                let mut m = media_key.borrow_mut();
                if m.ptt_active {
                    return glib::Propagation::Stop;
                }
                if let Some(wmic) = m.webrtc_mic.as_ref()
                    && wmic.is_muted()
                {
                    wmic.set_muted(false);
                    m.sync_webrtc_server_mic_mute();
                    m.ptt_active = true;
                    if let Some(ref pw) = m.presenter_window {
                        pw.sync_control_states(&m);
                    }
                    set_dock_btn_state(
                        &mic_btn_key,
                        "audio-input-microphone-symbolic",
                        &format!("{} (PTT)", tr("dock.mic")),
                        DockStyle::Speaking,
                    );
                    return glib::Propagation::Stop;
                }
                if m.webrtc_mic.is_none()
                    && m.can_audio
                    && let Some(outbound_tx) = m
                        .webrtc_outbound_tx
                        .as_ref()
                        .filter(|tx| !tx.is_closed())
                        .cloned()
                {
                    match conflux_media::WebRtcMicSender::start_with_dsp_and_aec(
                        outbound_tx,
                        m.selected_mic.as_deref(),
                        false,
                        std::sync::Arc::clone(&m.audio_dsp),
                        m.webrtc_aec_clock.as_ref(),
                    ) {
                        Ok(wmic) => {
                            m.webrtc_mic = Some(wmic);
                            m.webrtc_mic_wanted_muted = true;
                            m.ptt_active = true;
                            m.sync_webrtc_server_mic_mute();
                            if let Some(ref pw) = m.presenter_window {
                                pw.sync_control_states(&m);
                            }
                            set_dock_btn_state(
                                &mic_btn_key,
                                "audio-input-microphone-symbolic",
                                &format!("{} (PTT)", tr("dock.mic")),
                                DockStyle::Speaking,
                            );
                        }
                        Err(e) => {
                            tracing::error!(error = %e, "Failed to lazily start WebRTC mic for PTT");
                            let _ = ui_tx_key.try_send(crate::state::UiMsg::ActionErrorToast(tr(
                                "media.mic_switch_failed",
                            )));
                        }
                    }
                    return glib::Propagation::Stop;
                }
                if let Some(srtp) = m.srtp_audio.as_mut()
                    && srtp.is_muted()
                {
                    srtp.set_muted(false);
                    m.ptt_active = true;
                    if let Some(ref pw) = m.presenter_window {
                        pw.sync_control_states(&m);
                    }
                    set_dock_btn_state(
                        &mic_btn_key,
                        "audio-input-microphone-symbolic",
                        &format!("{} (PTT)", tr("dock.mic")),
                        DockStyle::Speaking,
                    );
                    return glib::Propagation::Stop;
                }
            }
            glib::Propagation::Proceed
        });

        let media_rel = Rc::clone(&media);
        let mic_btn_rel = mic_btn.clone();
        key_ctrl.connect_key_released(move |_, key, keycode, _| {
            let ptt_binding = media_rel.borrow().settings.shortcuts.push_to_talk.clone();
            if matches_key_only_with_keycode(&ptt_binding, key, keycode) {
                let mut m = media_rel.borrow_mut();
                if m.ptt_active {
                    m.ptt_active = false;
                    if let Some(wmic) = m.webrtc_mic.as_ref() {
                        wmic.set_muted(true);
                        m.sync_webrtc_server_mic_mute();
                    }
                    if let Some(srtp) = m.srtp_audio.as_mut() {
                        srtp.set_muted(true);
                    }
                    if let Some(ref pw) = m.presenter_window {
                        pw.sync_control_states(&m);
                    }
                    set_dock_btn_state(
                        &mic_btn_rel,
                        "microphone-disabled-symbolic",
                        &tr("dock.muted"),
                        DockStyle::Danger,
                    );
                }
            }
        });
        window.add_controller(key_ctrl);
    }
    super::window_hooks::wire_window_focus_and_chat_visibility_hooks(ctx);
}
