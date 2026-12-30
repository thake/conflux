//! Window focus/blur recovery, unpin control, and visible-chat unread scroll synchronization
//! split out of [`super::layout_shortcuts`].

use super::context::AppContext;
use crate::chat::sync_drawer_ui;
use crate::i18n::tr;
use crate::stage::rebuild_stage;
use crate::theme::{DockStyle, set_dock_btn_state};
use gtk4::prelude::*;
use std::rc::Rc;

pub(crate) fn wire_window_focus_and_chat_visibility_hooks(ctx: &Rc<AppContext>) {
    let media_blur = Rc::clone(&ctx.media);
    let mic_btn_blur = ctx.meeting.mic_btn.clone();
    ctx.window.connect_is_active_notify(move |w| {
        if !w.is_active() {
            let mut m = media_blur.borrow_mut();
            m.stage_pointer_pressed = false;
            m.strip_drag_pending = false;
            m.pip_drag_active = false;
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
                    &mic_btn_blur,
                    "microphone-disabled-symbolic",
                    &tr("dock.muted"),
                    DockStyle::Danger,
                );
            }
        }
    });

    {
        let media = Rc::clone(&ctx.media);
        let stage_container = ctx.meeting.stage_container.clone();
        let video_picture = ctx.meeting.video_picture.clone();
        let local_preview_frame = ctx.meeting.local_preview_frame.clone();
        let layout_btn = ctx.header.layout_btn.clone();
        let layout_popover = ctx.header.layout_popover.clone();
        ctx.header.unpin_btn.connect_clicked(move |_| {
            {
                let mut m = media.borrow_mut();
                m.pinned_ssrcs.clear();
                m.layout_before_auto_screenshare = None;
            }
            rebuild_stage(
                &stage_container,
                &video_picture,
                &local_preview_frame,
                &media,
                &layout_btn,
            );
            layout_popover.popdown();
        });
    }

    // Returning from Minimal Presenter Mode (or entering the meeting view with Chat already open)
    // clears unread chat badges and scrolls unread messages into view.
    let media_vis = Rc::clone(&ctx.media);
    let stack_vis = ctx.stack.clone();
    let sidebar_vis = ctx.meeting.sidebar.clone();
    let sidebar_stack_vis = ctx.meeting.sidebar_stack.clone();
    let sidebar_title_vis = ctx.meeting.sidebar_title.clone();
    let chat_dock_vis = ctx.meeting.sidebar_dock_btn.clone();
    let people_dock_vis = ctx.meeting.people_dock_btn.clone();
    let chat_scroll_vis = ctx.meeting.chat_scroll.clone();
    let chat_list_vis = ctx.meeting.chat_list.clone();
    let sync_visible_chat = move |win_visible: bool| {
        if !win_visible
            || stack_vis.visible_child_name().as_deref() != Some("meeting")
            || !sidebar_vis.is_visible()
            || sidebar_stack_vis.visible_child_name().as_deref() != Some("chat")
        {
            return;
        }
        let (count, first_unread_row, had_unread) = {
            let mut m = media_vis.borrow_mut();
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
        if had_unread {
            sync_drawer_ui(
                &sidebar_vis,
                &sidebar_stack_vis,
                &sidebar_title_vis,
                &chat_dock_vis,
                &people_dock_vis,
                true,
                "chat",
                count,
                0,
            );
        }
        crate::chat::scroll_chat_on_open(
            &chat_scroll_vis,
            &chat_list_vis,
            first_unread_row,
            had_unread,
        );
    };
    let sync_win = sync_visible_chat.clone();
    ctx.window.connect_visible_notify(move |w| {
        sync_win(w.is_visible());
    });
    let win_w = ctx.window.downgrade();
    ctx.stack.connect_visible_child_name_notify(move |_| {
        if let Some(w) = win_w.upgrade() {
            sync_visible_chat(w.is_visible());
        }
    });
}
