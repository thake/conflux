use super::*;
use crate::test_harness::ux_should_run as should_run;

fn find_first_menu_button_with_icon(root: &gtk4::Widget, icon: &str) -> Option<gtk4::MenuButton> {
    if let Ok(mb) = root.clone().downcast::<gtk4::MenuButton>()
        && mb.icon_name().as_deref() == Some(icon)
    {
        return Some(mb);
    }
    let mut c = root.first_child();
    while let Some(child) = c {
        if let Some(found) = find_first_menu_button_with_icon(&child, icon) {
            return Some(found);
        }
        c = child.next_sibling();
    }
    None
}

fn count_widgets_with_css_class(root: &gtk4::Widget, class: &str) -> usize {
    let mut n = usize::from(root.has_css_class(class) && root.get_visible());
    let mut c = root.first_child();
    while let Some(child) = c {
        n += count_widgets_with_css_class(&child, class);
        c = child.next_sibling();
    }
    n
}

fn collect_buttons(root: &gtk4::Widget, out: &mut Vec<gtk4::Button>) {
    if let Ok(b) = root.clone().downcast::<gtk4::Button>() {
        out.push(b);
    }
    let mut c = root.first_child();
    while let Some(child) = c {
        collect_buttons(&child, out);
        c = child.next_sibling();
    }
}

/// Round 32: End-to-end headless GTK4 UX regression coverage for:
/// - R32.1: Smart unread chat scrolling (bottom when no unread, bottom when unread fit,
///   oldest unread pinned at top when >viewport unread, and Minimal Presenter Mode return)
/// - R32.2: Instant curated Chat emoji popover (lightweight <= 64 buttons, inserts emoji,
///   closes popover, and restores focus to `chat_view` so Space never triggers Push-to-Talk)
/// - R32.3: Breakouts room creation panel full visibility/fit + default Unlimited (`0`) duration
/// - R32.4: Enlarge Self-View (`184x104 <-> 368x207`), `StripLeft` layout, protected screenshare
///   pinning, and localized red `DockStyle::Danger` Stop Share button across all transitions
/// - R32.5: All-protocol capability matrix projection (SfB, BBB 3.0, BBB 4.0, CMS, Jitsi,
///   LiveKit, Matrix) verifying dock controls, breakouts, polls, reactions, and screenshare
pub(super) async fn run_rounds_32(
    h: &TestHarnessHandles,
    failures: &mut Vec<String>,
    ran_cases: &mut usize,
) {
    let tick = || glib::timeout_future(std::time::Duration::from_millis(75));
    let ui_tx = h.ui_tx.clone();

    // R32.1: Smart unread chat scrolling across normal open, short unread burst, large >viewport
    // unread burst, and Minimal Presenter Mode return.
    if should_run("R32.1") {
        *ran_cases += 1;
        h.window.present();
        h.stack.set_visible_child_name("meeting");
        let _ = ui_tx
            .send(UiMsg::Conference(ConferenceEvent::StateChanged(
                ConferenceState::Connected,
            )))
            .await;
        h.show_sidebar_check.set_active(false);
        tick().await;
        while let Some(c) = h.chat_list.first_child() {
            h.chat_list.remove(&c);
        }
        {
            let mut m = h.media.borrow_mut();
            m.unread_chat_count = 0;
            m.first_unread_chat_row = None;
        }

        // Seed 20 read messages while Chat is open so list overflows viewport.
        h.sidebar_dock_btn.emit_clicked();
        tick().await;
        for i in 0..20 {
            let _ = ui_tx
                .send(UiMsg::Conference(ConferenceEvent::ChatReceived(
                    conflux_core::ConferenceChatMessage {
                        id: format!("r32-read-{i}"),
                        sender_id: "u-alice".into(),
                        sender_name: "Alice".into(),
                        text: format!(
                            "Read history line {i} — long enough to occupy vertical space"
                        ),
                        timestamp: jiff::Timestamp::now(),
                        is_self: false,
                        recipient_id: None,
                        recipient_name: None,
                    },
                )))
                .await;
        }
        tick().await;
        tick().await;

        // Close Chat, append 25 unread messages (> viewport height), then reopen Chat.
        h.show_sidebar_check.set_active(false);
        tick().await;
        for i in 0..25 {
            let _ = ui_tx
                .send(UiMsg::Conference(ConferenceEvent::ChatReceived(
                    conflux_core::ConferenceChatMessage {
                        id: format!("r32-unread-{i}"),
                        sender_id: "u-bob".into(),
                        sender_name: "Bob".into(),
                        text: format!("Unread burst message #{i} — testing oldest unread scroll"),
                        timestamp: jiff::Timestamp::now(),
                        is_self: false,
                        recipient_id: None,
                        recipient_name: None,
                    },
                )))
                .await;
        }
        tick().await;
        let oldest_unread_widget = h
            .media
            .borrow()
            .first_unread_chat_row
            .as_ref()
            .and_then(|w| w.upgrade());
        let unread_before = h.media.borrow().unread_chat_count;
        h.sidebar_dock_btn.emit_clicked();
        glib::timeout_future(std::time::Duration::from_millis(120)).await;
        tick().await;

        let adj = h.chat_scroll.vadjustment();
        let max_scroll = (adj.upper() - adj.page_size()).max(0.0);
        let oldest_y = oldest_unread_widget
            .as_ref()
            .and_then(|w| w.compute_bounds(&h.chat_list))
            .map(|r| f64::from(r.y()));
        let scrolled_to_oldest_unread = oldest_y.is_some_and(|y| {
            let expected = y.min(max_scroll);
            (adj.value() - expected).abs() <= 16.0 && adj.value() < max_scroll - 20.0
        });

        // Short unread burst (2 messages, fits inside viewport) -> must still land at bottom
        // showing BOTH oldest unread AND latest message!
        h.show_sidebar_check.set_active(false);
        tick().await;
        for i in 0..2 {
            let _ = ui_tx
                .send(UiMsg::Conference(ConferenceEvent::ChatReceived(
                    conflux_core::ConferenceChatMessage {
                        id: format!("r32-short-unread-{i}"),
                        sender_id: "u-bob".into(),
                        sender_name: "Bob".into(),
                        text: format!("Short unread #{i}"),
                        timestamp: jiff::Timestamp::now(),
                        is_self: false,
                        recipient_id: None,
                        recipient_name: None,
                    },
                )))
                .await;
        }
        tick().await;
        h.sidebar_dock_btn.emit_clicked();
        glib::timeout_future(std::time::Duration::from_millis(120)).await;
        tick().await;
        let adj_short = h.chat_scroll.vadjustment();
        let max_short = (adj_short.upper() - adj_short.page_size()).max(0.0);
        let bottom_on_short_unread = (adj_short.value() - max_short).abs() <= 8.0;

        // Reopen with 0 unread -> must jump to latest message at bottom!
        h.show_sidebar_check.set_active(false);
        tick().await;
        h.sidebar_dock_btn.emit_clicked();
        glib::timeout_future(std::time::Duration::from_millis(120)).await;
        tick().await;
        let adj2 = h.chat_scroll.vadjustment();
        let max_scroll2 = (adj2.upper() - adj2.page_size()).max(0.0);
        let bottom_when_no_unread = (adj2.value() - max_scroll2).abs() <= 8.0;

        if unread_before != 25
            || !scrolled_to_oldest_unread
            || !bottom_on_short_unread
            || !bottom_when_no_unread
        {
            failures.push(format!(
                "R32.1: smart unread chat scroll failed (unread_before={unread_before}, oldest_y={oldest_y:?}, val={}, max={max_scroll}, val_short={}, max_short={max_short}, val2={}, max2={max_scroll2})",
                adj.value(),
                adj_short.value(),
                adj2.value()
            ));
        }
        h.leave_btn.emit_clicked();
        tick().await;
    }

    // R32.2: Instant curated Chat emoji popover (replaces slow 3,600-widget GtkEmojiChooser)
    if should_run("R32.2") {
        *ran_cases += 1;
        h.window.present();
        h.stack.set_visible_child_name("meeting");
        let _ = ui_tx
            .send(UiMsg::Conference(ConferenceEvent::StateChanged(
                ConferenceState::Connected,
            )))
            .await;
        h.show_sidebar_check.set_active(true);
        h.sidebar_stack.set_visible_child_name("chat");
        tick().await;
        h.chat_buffer.set_text("Hello ");
        let emoji_mb =
            find_first_menu_button_with_icon(h.sidebar.upcast_ref(), "face-smile-symbolic");
        let (btn_count, inserted_ok, closed_ok, focus_ok) = if let Some(mb) = emoji_mb
            && let Some(pop) = mb.popover()
        {
            let mut btns = Vec::new();
            if let Some(child) = pop.child() {
                collect_buttons(&child, &mut btns);
            }
            let count = btns.len();
            mb.popup();
            tick().await;
            if let Some(first) = btns.first() {
                first.emit_clicked();
            }
            tick().await;
            let text = h
                .chat_buffer
                .text(
                    &h.chat_buffer.start_iter(),
                    &h.chat_buffer.end_iter(),
                    false,
                )
                .to_string();
            let focus_after_pick = h.chat_view.is_focus() || h.chat_view.has_focus();
            // Also verify cancelling the popover without picking an emoji (Escape / click-outside)
            // still restores focus to `chat_view` so Space never triggers Push-to-Talk!
            mb.popup();
            tick().await;
            pop.popdown();
            tick().await;
            let focus_after_cancel = h.chat_view.is_focus() || h.chat_view.has_focus();
            (
                count,
                text.starts_with("Hello ") && text.chars().count() > 6,
                !pop.is_visible(),
                focus_after_pick && focus_after_cancel,
            )
        } else {
            (0, false, false, false)
        };
        if btn_count == 0 || btn_count > 64 || !inserted_ok || !closed_ok || !focus_ok {
            failures.push(format!(
                "R32.2: curated Chat emoji popover failed (btn_count={btn_count}, inserted_ok={inserted_ok}, closed_ok={closed_ok}, focus_ok={focus_ok})"
            ));
        }
        h.chat_buffer.set_text("");
        h.leave_btn.emit_clicked();
        tick().await;
    }

    // R32.3: Breakouts room creation panel fit (no horizontal/vertical cut-off) & default Unlimited (0)
    if should_run("R32.3") {
        *ran_cases += 1;
        h.window.present();
        h.stack.set_visible_child_name("meeting");
        let _ = ui_tx
            .send(UiMsg::Conference(ConferenceEvent::StateChanged(
                ConferenceState::Connected,
            )))
            .await;
        let _ = ui_tx
            .send(UiMsg::Conference(ConferenceEvent::CapabilitiesChanged(
                conflux_core::bbb_backend::bbb_capabilities(true),
            )))
            .await;
        for i in 1..=10 {
            let _ = ui_tx
                .send(UiMsg::Conference(ConferenceEvent::ParticipantJoined(
                    conflux_core::ConferenceParticipant {
                        id: format!("u-{i}"),
                        display_name: format!("Attendee {i}"),
                        role: conflux_core::ConferenceRole::Attendee,
                        in_lobby: false,
                        audio_muted: false,
                        video_active: false,
                        screen_sharing: false,
                        hand_raised: false,
                        reaction_emoji: None,
                    },
                )))
                .await;
        }
        tick().await;
        h.breakouts_dock_btn.emit_clicked();
        glib::timeout_future(std::time::Duration::from_millis(120)).await;
        tick().await;

        let default_dur_val = h.breakout_duration_spin.value_as_int();
        let default_dur_txt = h.breakout_duration_spin.text().to_string();
        let expected_unlimited = tr("breakouts.duration_unlimited");
        let setup_vis = h.breakout_setup_box.is_visible();
        let dur_vis = h.breakout_duration_row.is_visible();
        let create_vis = h.breakout_create_btn.is_visible();
        let sb_w = h.sidebar.width();
        let create_w = h.breakout_create_btn.width();
        let assign_h = h.breakout_assign_list.height();
        // Expanding Room Names with default 15 rooms must NOT be capped at the old 160px height.
        h.breakout_names_expander.set_expanded(true);
        glib::timeout_future(std::time::Duration::from_millis(90)).await;
        tick().await;
        let names_h = h.breakout_names_list.height();
        h.breakout_names_expander.set_expanded(false);

        if default_dur_val != 0
            || default_dur_txt != expected_unlimited
            || !setup_vis
            || !dur_vis
            || !create_vis
            || sb_w < 300
            || create_w <= 0
            || create_w > sb_w
            || assign_h < 200
            || names_h < 350
        {
            failures.push(format!(
                "R32.3: Breakouts creation panel/Unlimited failed (dur_val={default_dur_val}, dur_txt={default_dur_txt:?}, expected={expected_unlimited:?}, setup={setup_vis}, dur={dur_vis}, create={create_vis}, sb_w={sb_w}, create_w={create_w}, assign_h={assign_h}, names_h={names_h})"
            ));
        }
        h.leave_btn.emit_clicked();
        tick().await;
    }

    // R32.4: Enlarge Self-View, StripLeft layout, protected screenshare pin, & red Stop Share button
    if should_run("R32.4") {
        *ran_cases += 1;
        h.window.present();
        h.stack.set_visible_child_name("meeting");
        let _ = ui_tx
            .send(UiMsg::Conference(ConferenceEvent::StateChanged(
                ConferenceState::Connected,
            )))
            .await;
        let _ = ui_tx
            .send(UiMsg::Conference(ConferenceEvent::CapabilitiesChanged(
                conflux_core::Capabilities {
                    screenshare: true,
                    ..Default::default()
                },
            )))
            .await;
        tick().await;

        // Enlarge Self-View: docks as an in-grid / in-strip tile (hiding floating PiP so no
        // remote participant is covered) in Gallery & StripLeft, falls back to 368x207 floating
        // PiP in Focus mode, and shrinks back to 184x104 floating PiP when toggled off.
        let demo_tex =
            crate::snapshot_demo::make_demo_video_texture(320, 180, [40, 60, 90], [180, 200, 220]);
        h.local_preview_picture.set_paintable(Some(&demo_tex));
        h.local_preview_frame.set_visible(true);
        h.gallery_mode_btn.set_active(true);
        h.enlarge_self_check.set_active(false);
        tick().await;
        let small_req = (
            h.local_preview_frame.width_request(),
            h.local_preview_frame.height_request(),
        );
        let floating_shown_small = h.local_preview_frame.get_visible();
        h.enlarge_self_check.set_active(true);
        tick().await;
        let docked_in_gallery = h
            .media
            .borrow()
            .docked_self_tile
            .as_ref()
            .and_then(|w| w.upgrade())
            .is_some()
            && !h.local_preview_frame.get_visible();
        h.strip_left_btn.set_active(true);
        tick().await;
        let is_strip_left = h.media.borrow().layout_mode == LayoutMode::StripLeft;
        let docked_in_strip_left = h
            .media
            .borrow()
            .docked_self_tile
            .as_ref()
            .and_then(|w| w.upgrade())
            .is_some()
            && !h.local_preview_frame.get_visible();
        h.focus_mode_btn.set_active(true);
        tick().await;
        let big_req = (
            h.local_preview_frame.width_request(),
            h.local_preview_frame.height_request(),
        );
        let floating_fallback_in_focus = h.local_preview_frame.get_visible();
        h.enlarge_self_check.set_active(false);
        h.strip_left_btn.set_active(true);
        tick().await;
        let restored_floating_after_shrink = h.local_preview_frame.get_visible();
        h.local_preview_picture
            .set_paintable(None::<&gtk4::gdk::Paintable>);
        h.local_preview_frame.set_visible(false);
        tick().await;
        let screen_stays_pinned = {
            const SS_SSRC: u32 = 0x5353_0001;
            let mut m = h.media.borrow_mut();
            m.pinned_ssrcs.clear();
            m.toggle_pin_tile(SS_SSRC);
            m.toggle_pin_tile(101);
            m.toggle_pin_tile(102);
            m.toggle_pin_tile(103);
            m.toggle_pin_tile(104);
            let ok = m.pinned_ssrcs.contains(&SS_SSRC)
                && !m.pinned_ssrcs.contains(&101)
                && m.pinned_ssrcs.contains(&104);
            m.pinned_ssrcs.clear();
            ok
        };

        // BBB 4.0 LiveKit takeover race: delayed GraphQL `ScreenShareStopped` with an old
        // unmatched BBB stream ID must NOT wipe a concurrent named WebRTC screen share!
        let (cmd_tx_race, _cmd_rx_race) = tokio::sync::mpsc::channel(8);
        h.media.borrow_mut().webrtc_cmd_tx = Some(cmd_tx_race);
        let _ = ui_tx
            .send(UiMsg::GalleryStreamAnnounced {
                ssrc: 0x5353_0001,
                mid: "lk-ss-bob".into(),
                label: "Bob (Screen Share)".into(),
            })
            .await;
        tick().await;
        let _ = ui_tx
            .send(UiMsg::Conference(ConferenceEvent::ScreenShareStopped {
                presenter_id: "bbb-stale-stream-id-123".into(),
            }))
            .await;
        tick().await;
        let named_ss_preserved = h
            .media
            .borrow()
            .remote_tiles
            .iter()
            .any(|t| t.label == "Bob (Screen Share)");
        h.media.borrow_mut().remote_tiles.clear();
        h.media.borrow_mut().pinned_ssrcs.clear();

        // Inline red crossed-mic mute badge on remote tiles: shown when muted, hidden when unmuted.
        let _ = ui_tx
            .send(UiMsg::Conference(ConferenceEvent::ParticipantJoined(
                conflux_core::ConferenceParticipant {
                    id: "u-mute-test".into(),
                    display_name: "Muted Alice".into(),
                    role: conflux_core::ConferenceRole::Attendee,
                    in_lobby: false,
                    audio_muted: true,
                    video_active: false,
                    screen_sharing: false,
                    hand_raised: false,
                    reaction_emoji: None,
                },
            )))
            .await;
        tick().await;
        let mute_badge_shown =
            count_widgets_with_css_class(h.stage_container.upcast_ref(), "tile-mute-icon") >= 1;
        let _ = ui_tx
            .send(UiMsg::Conference(ConferenceEvent::ParticipantUpdated(
                conflux_core::ConferenceParticipant {
                    id: "u-mute-test".into(),
                    display_name: "Muted Alice".into(),
                    role: conflux_core::ConferenceRole::Attendee,
                    in_lobby: false,
                    audio_muted: false,
                    video_active: false,
                    screen_sharing: false,
                    hand_raised: false,
                    reaction_emoji: None,
                },
            )))
            .await;
        tick().await;
        let mute_badge_cleared =
            count_widgets_with_css_class(h.stage_container.upcast_ref(), "tile-mute-icon") == 0;

        // Red Stop Share button (DockStyle::Danger + localized dock.stop_share -> dock.share)
        let (cmd_tx, _cmd_rx) = tokio::sync::mpsc::channel(8);
        h.media.borrow_mut().webrtc_cmd_tx = Some(cmd_tx);
        h.share_btn.emit_clicked();
        tick().await;
        let stop_is_red = h.share_btn.has_css_class("dock-btn-danger");
        let stop_tip = h
            .share_btn
            .tooltip_text()
            .map(|s| s.to_string())
            .unwrap_or_default();
        h.share_btn.emit_clicked();
        tick().await;
        let reset_ok = !h.share_btn.has_css_class("dock-btn-danger")
            && h.share_btn
                .tooltip_text()
                .is_some_and(|s| s.as_str() == tr("dock.share"));

        if small_req != (184, 104)
            || !floating_shown_small
            || !docked_in_gallery
            || !docked_in_strip_left
            || big_req != (368, 207)
            || !floating_fallback_in_focus
            || !restored_floating_after_shrink
            || !is_strip_left
            || !screen_stays_pinned
            || !named_ss_preserved
            || !mute_badge_shown
            || !mute_badge_cleared
            || !stop_is_red
            || stop_tip != tr("dock.stop_share")
            || !reset_ok
        {
            failures.push(format!(
                "R32.4: Enlarge/StripLeft/Mute/Red Stop Share failed (small={small_req:?}, fl_small={floating_shown_small}, docked_gal={docked_in_gallery}, docked_sl={docked_in_strip_left}, big={big_req:?}, fl_focus={floating_fallback_in_focus}, restored_fl={restored_floating_after_shrink}, strip_left={is_strip_left}, screen_stays_pinned={screen_stays_pinned}, named_ss_preserved={named_ss_preserved}, mute_shown={mute_badge_shown}, mute_cleared={mute_badge_cleared}, stop_red={stop_is_red}, stop_tip={stop_tip:?}, reset_ok={reset_ok})"
            ));
        }
        h.leave_btn.emit_clicked();
        tick().await;
    }

    // R32.5: All-protocol capability matrix verification (SfB, BBB 3.0/4.0, CMS, Jitsi, LiveKit, Matrix)
    if should_run("R32.5") {
        *ran_cases += 1;
        h.window.present();
        h.stack.set_visible_child_name("meeting");
        let _ = ui_tx
            .send(UiMsg::Conference(ConferenceEvent::StateChanged(
                ConferenceState::Connected,
            )))
            .await;
        tick().await;

        let profiles: &[(&str, conflux_core::Capabilities)] = &[
            ("sfb", conflux_core::sfb_backend::sfb_capabilities()),
            ("bbb_mod", conflux_core::bbb_backend::bbb_capabilities(true)),
            (
                "bbb_viewer",
                conflux_core::bbb_backend::bbb_capabilities(false),
            ),
            ("cms_mod", conflux_core::cms_backend::cms_capabilities(true)),
            (
                "jitsi_mod",
                conflux_core::jitsi_backend::jitsi_capabilities(true),
            ),
            (
                "livekit",
                conflux_core::livekit_backend::livekit_capabilities(),
            ),
            (
                "matrix",
                conflux_core::matrix_backend::matrix_capabilities(),
            ),
        ];
        for (name, caps) in profiles {
            let _ = ui_tx
                .send(UiMsg::Conference(ConferenceEvent::CapabilitiesChanged(
                    *caps,
                )))
                .await;
            tick().await;
            let chat_ok = h.sidebar_dock_btn.get_visible() == caps.chat;
            let share_ok = h.share_btn.get_visible() == caps.screenshare;
            let hand_ok = h.raise_hand_btn.get_visible() == caps.raise_hand;
            let react_ok = h.reactions_btn.get_visible() == caps.reactions;
            let polls_ok = h.polls_dock_btn.get_visible() == caps.polls;
            let br_ok = h.breakouts_dock_btn.get_visible() == caps.breakout_rooms;
            if !(chat_ok && share_ok && hand_ok && react_ok && polls_ok && br_ok) {
                failures.push(format!(
                    "R32.5[{name}]: dock visibility mismatch (chat={chat_ok}, share={share_ok}, hand={hand_ok}, react={react_ok}, polls={polls_ok}, breakouts={br_ok})"
                ));
            }
        }
        h.leave_btn.emit_clicked();
        tick().await;
    }

    // R32.6: Desktop notifications suppressed while local screen sharing + speaking overrides
    // stale mute icon on remote tile.
    if should_run("R32.6") {
        *ran_cases += 1;
        h.window.present();
        h.stack.set_visible_child_name("meeting");
        let _ = ui_tx
            .send(UiMsg::Conference(ConferenceEvent::StateChanged(
                ConferenceState::Connected,
            )))
            .await;
        tick().await;

        {
            let mut m = h.media.borrow_mut();
            m.settings.notifications.desktop_enabled = true;
            m.settings.notifications.sound_enabled = true;
            m.settings.notifications.on_chat = true;
            m.settings.notifications.only_when_unfocused = false;
            m.notification_test_log.clear();
            m.fake_screen_sharing = true;
        }
        let _ = ui_tx
            .send(UiMsg::Conference(ConferenceEvent::ChatReceived(
                conflux_core::ConferenceChatMessage {
                    id: "r32-share-chat-1".into(),
                    sender_id: "u-peer".into(),
                    sender_name: "Alice".into(),
                    text: "ping while sharing".into(),
                    timestamp: jiff::Timestamp::now(),
                    is_self: false,
                    recipient_id: None,
                    recipient_name: None,
                },
            )))
            .await;
        tick().await;
        let suppressed_while_sharing = h
            .media
            .borrow()
            .notification_test_log
            .iter()
            .any(|e| e.contains("conflux-chat") && e.contains("desktop=false"));

        {
            let mut m = h.media.borrow_mut();
            m.fake_screen_sharing = false;
            m.notification_test_log.clear();
        }
        let _ = ui_tx
            .send(UiMsg::Conference(ConferenceEvent::ChatReceived(
                conflux_core::ConferenceChatMessage {
                    id: "r32-share-chat-2".into(),
                    sender_id: "u-peer".into(),
                    sender_name: "Alice".into(),
                    text: "ping after stop share".into(),
                    timestamp: jiff::Timestamp::now(),
                    is_self: false,
                    recipient_id: None,
                    recipient_name: None,
                },
            )))
            .await;
        tick().await;
        let resumed_after_stop = h
            .media
            .borrow()
            .notification_test_log
            .iter()
            .any(|e| e.contains("conflux-chat") && e.contains("desktop=true"));

        // Speaking overrides stale muted badge on remote tile
        let _ = ui_tx
            .send(UiMsg::Conference(ConferenceEvent::ParticipantJoined(
                conflux_core::ConferenceParticipant {
                    id: "u-spk-override".into(),
                    display_name: "Echo Speaker".into(),
                    role: conflux_core::ConferenceRole::Attendee,
                    in_lobby: false,
                    audio_muted: true,
                    video_active: false,
                    screen_sharing: false,
                    hand_raised: false,
                    reaction_emoji: None,
                },
            )))
            .await;
        tick().await;
        let muted_before_speaking =
            count_widgets_with_css_class(h.stage_container.upcast_ref(), "tile-mute-icon") >= 1;
        let _ = ui_tx
            .send(UiMsg::WebRtcSpeakers(vec!["Echo Speaker".into()]))
            .await;
        tick().await;
        let hidden_while_speaking =
            count_widgets_with_css_class(h.stage_container.upcast_ref(), "tile-mute-icon") == 0;

        if !suppressed_while_sharing
            || !resumed_after_stop
            || !muted_before_speaking
            || !hidden_while_speaking
        {
            failures.push(format!(
                "R32.6: Share notification suppression / speaking mute override failed (suppressed={suppressed_while_sharing}, resumed={resumed_after_stop}, muted_before={muted_before_speaking}, hidden_while_speaking={hidden_while_speaking}, log={:?})",
                h.media.borrow().notification_test_log
            ));
        }
        h.leave_btn.emit_clicked();
        tick().await;
    }

    // R32.7: UX Round 1 fixes — authoritative SelfParticipantId prevents same-name roster
    // collision; new poll highlights More button and opening Polls clears it; remote mute badge
    // renders in People list; multi-pin Strip strictly caps visible tiles at max_videos_per_page.
    if should_run("R32.7") {
        *ran_cases += 1;
        h.window.present();
        h.stack.set_visible_child_name("meeting");
        let _ = ui_tx
            .send(UiMsg::Conference(ConferenceEvent::StateChanged(
                ConferenceState::Connected,
            )))
            .await;
        let _ = ui_tx
            .send(UiMsg::Conference(ConferenceEvent::CapabilitiesChanged(
                conflux_core::bbb_backend::bbb_capabilities(true),
            )))
            .await;
        h.name_entry.set_text("Alex");
        let _ = ui_tx
            .send(UiMsg::Conference(ConferenceEvent::SelfParticipantId(
                "u-self".into(),
            )))
            .await;
        let _ = ui_tx
            .send(UiMsg::Conference(ConferenceEvent::ParticipantJoined(
                conflux_core::ConferenceParticipant {
                    id: "u-self".into(),
                    display_name: "Alex".into(),
                    role: conflux_core::ConferenceRole::Organizer,
                    in_lobby: false,
                    audio_muted: false,
                    video_active: false,
                    screen_sharing: false,
                    hand_raised: false,
                    reaction_emoji: None,
                },
            )))
            .await;
        let _ = ui_tx
            .send(UiMsg::Conference(ConferenceEvent::ParticipantJoined(
                conflux_core::ConferenceParticipant {
                    id: "u-twin".into(),
                    display_name: "Alex".into(),
                    role: conflux_core::ConferenceRole::Attendee,
                    in_lobby: false,
                    audio_muted: true,
                    video_active: false,
                    screen_sharing: false,
                    hand_raised: false,
                    reaction_emoji: None,
                },
            )))
            .await;
        tick().await;
        let twin_in_roster = h
            .media
            .borrow()
            .roster_participants
            .iter()
            .any(|(id, _)| id == "u-twin");
        let self_not_in_roster = !h
            .media
            .borrow()
            .roster_participants
            .iter()
            .any(|(id, _)| id == "u-self");
        let people_mute_badge =
            count_widgets_with_css_class(h.participants_list.upcast_ref(), "tile-mute-icon") >= 1;

        // Incoming poll highlights unread badge on polls_dock_btn & clears when Polls tab opens
        let _ = ui_tx
            .send(UiMsg::Conference(ConferenceEvent::PollUpdated(Some(
                conflux_core::ConferencePoll {
                    id: "poll-r32-7".into(),
                    question: "Proceed with release?".into(),
                    multiple_response: false,
                    options: vec![
                        conflux_core::PollOption {
                            id: 0,
                            key: "Yes".into(),
                            vote_count: 0,
                        },
                        conflux_core::PollOption {
                            id: 1,
                            key: "No".into(),
                            vote_count: 0,
                        },
                    ],
                    published: false,
                    ended: false,
                },
            ))))
            .await;
        tick().await;
        let poll_unread_before =
            h.media.borrow().has_unread_poll && h.polls_dock_btn.has_css_class("dock-btn-unread");
        h.polls_dock_btn.emit_clicked();
        tick().await;
        let poll_unread_cleared =
            !h.media.borrow().has_unread_poll && !h.polls_dock_btn.has_css_class("dock-btn-unread");

        // Multi-pin Strip with 3 spotlight tiles and max_videos_per_page=4 allows at most 1 strip tile (3+1=4).
        let cap_3 = crate::stage::page_size_for_mode_and_strip_with_self_and_spotlight(
            LayoutMode::Speaker,
            false,
            false,
            3,
            1200,
            800,
            4,
            160,
            240,
        );
        if !twin_in_roster
            || !self_not_in_roster
            || !people_mute_badge
            || !poll_unread_before
            || !poll_unread_cleared
            || cap_3 != 1
        {
            failures.push(format!(
                "R32.7: UX Round 1 regressions failed (twin={twin_in_roster}, self_excl={self_not_in_roster}, people_mute={people_mute_badge}, poll_unread={poll_unread_before}, poll_cleared={poll_unread_cleared}, cap_3={cap_3})"
            ));
        }
        h.leave_btn.emit_clicked();
        tick().await;
    }
}
