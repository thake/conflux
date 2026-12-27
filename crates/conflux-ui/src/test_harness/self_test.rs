use super::TestHarnessHandles;
use crate::config::ShortcutSettings;
use crate::i18n::Language;
use crate::shortcuts::{ShortcutAction, assign_binding_resolving_conflicts};
use crate::state::LayoutMode;
use crate::ui_helpers::dispatch_notification;
use conflux_media::{BackgroundEffect, BackgroundPreset, NotificationSound};
use gtk4::prelude::*;
use gtk4::{Button, glib};
use std::rc::Rc;
use tracing::{error, info};

pub(crate) fn spawn_self_test(h: TestHarnessHandles) {
    let devices_btn_t = h.devices_btn.clone();
    let settings_window_t = h.settings_window.clone();
    let settings_stack_t = h.settings_stack.clone();
    let bg_off_t = h.bg_off_radio.clone();
    let bg_soft_t = h.bg_soft_radio.clone();
    let bg_strong_t = h.bg_strong_radio.clone();
    let bg_office_t = h.bg_office_radio.clone();
    let appearance_dd_t = h.appearance_dropdown.clone();
    let prejoin_bg_dd_t = h.prejoin_bg_dropdown.clone();
    let passphrase_box_t = h.passphrase_box.clone();
    let e2ee_entry_t = h.e2ee_entry.clone();
    let e2ee_hint_t = h.e2ee_active_hint.clone();
    let diag_hud_chk_t = h.diagnostics_hud_check.clone();
    let diag_hud_t = h.diagnostics_hud.clone();
    let diag_hud_close_t = h.diagnostics_hud_close_btn.clone();
    let url_entry_t = h.url_entry.clone();
    let link_help_btn_t = h.link_help_btn.clone();
    let name_entry_t = h.name_entry.clone();
    let host_hint_t = h.host_name_hint.clone();
    let save_room_btn_t = h.save_room_btn.clone();
    let save_dlg_win_t = h.save_room_dialog_window.clone();
    let save_dlg_name_t = h.save_room_dialog_name_entry.clone();
    let save_dlg_url_t = h.save_room_dialog_url_entry.clone();
    let save_dlg_tags_t = h.save_room_dialog_tags_entry.clone();
    let save_dlg_save_t = h.save_room_dialog_save_btn.clone();
    let save_dlg_cancel_t = h.save_room_dialog_cancel_btn.clone();
    let rooms_search_t = h.rooms_search_entry.clone();
    let rooms_list_t = h.rooms_list.clone();
    let rebuild_rooms_t = Rc::clone(&h.rebuild_rooms);
    let sidebar_close_t = h.sidebar_close_btn.clone();
    let first_shortcut_btn_t = h.first_shortcut_btn.clone();
    let cap_shortcut_t = Rc::clone(&h.capturing_shortcut);
    let probe_btn = h.probe_btn.clone();
    let join_btn = h.join_btn.clone();
    let gallery_btn_t = h.gallery_mode_btn.clone();
    let speaker_btn_t = h.speaker_mode_btn.clone();
    let top_strip_btn_t = h.top_strip_btn.clone();
    let side_by_side_btn_t = h.side_by_side_btn.clone();
    let focus_btn_t = h.focus_mode_btn.clone();
    let show_sidebar_t = h.show_sidebar_check.clone();
    let sidebar_t = h.sidebar.clone();
    let sidebar_stack_t = h.sidebar_stack.clone();
    let sidebar_dock_t = h.sidebar_dock_btn.clone();
    let people_dock_t = h.people_dock_btn.clone();
    let chat_buffer_test = h.chat_buffer.clone();
    let chat_send_btn = h.chat_send_btn.clone();
    let leave_btn = h.leave_btn.clone();
    let stack = h.stack.clone();
    let status_badge = h.status_badge.clone();
    let join_status = h.join_status.clone();
    let chat_list = h.chat_list.clone();
    let typing_label_t = h.typing_label.clone();
    let raise_hand_t = h.raise_hand_btn.clone();
    let breakouts_dock_t = h.breakouts_dock_btn.clone();
    let polls_dock_t = h.polls_dock_btn.clone();
    let hide_wb_t = h.hide_whiteboard_check.clone();
    let shortcuts_reset_t = h.shortcuts_reset_btn.clone();
    let stats_keys_t = h.stats_keys_lbl.clone();
    let notif_unfocused_t = h.notif_unfocused_check.clone();
    let notif_chat_t = h.notif_chat_check.clone();
    let notif_hand_t = h.notif_hand_check.clone();
    let window_t = h.window.clone();
    let media_t = Rc::clone(&h.media);
    let app_handle = h.app.clone();
    glib::spawn_future_local(async move {
        let fail = |msg: &str| -> ! {
            error!("[self-test] FAILED: {msg}");
            std::process::exit(1);
        };
        let tick = || glib::timeout_future(std::time::Duration::from_millis(120));

        if let Ok(expected_code) = std::env::var("CONFLUX_ASSERT_LANG") {
            let expected_lang = Language::from_code(&expected_code).unwrap_or(Language::En);
            let actual_join = join_btn.label().map(|s| s.to_string()).unwrap_or_default();
            let expected_join = crate::i18n::tr_for(expected_lang, "prejoin.join_now");
            let actual_settings_title = settings_window_t
                .title()
                .map(|s| s.to_string())
                .unwrap_or_default();
            let expected_settings_title = format!(
                "{} — Conflux",
                crate::i18n::tr_for(expected_lang, "settings.title")
            );
            if actual_join != expected_join || actual_settings_title != expected_settings_title {
                fail(&format!(
                    "i18n mismatch for '{expected_code}': join_btn='{actual_join}' (expected '{expected_join}'), settings='{actual_settings_title}' (expected '{expected_settings_title}')"
                ));
            }
            info!(
                lang = %expected_code,
                join_label = %actual_join,
                settings_title = %actual_settings_title,
                "[self-test] Localized GTK4 UI labels verified!"
            );
            app_handle.quit();
            return;
        }

        info!(
            "[self-test] Step 1: Opening Settings dialog & testing Appearance, Background sync, Shortcuts, Notifications..."
        );
        if !window_t.has_css_class("conflux-dark")
            || !settings_window_t.has_css_class("conflux-dark")
            || !save_dlg_win_t.has_css_class("conflux-dark")
        {
            fail("Expected unified Dark theme (.conflux-dark) across all windows on startup");
        }
        devices_btn_t.emit_clicked();
        tick().await;
        if !settings_window_t.is_visible() {
            fail("Settings dialog did not become visible after clicking gear button");
        }
        if settings_stack_t.visible_child_name().as_deref() != Some("general") {
            fail("Settings dialog did not default to General page in GNOME sidebar");
        }
        // Verify GNOME sidebar switches cleanly across Audio & Video pages too
        settings_stack_t.set_visible_child_name("audio");
        tick().await;
        if settings_stack_t.visible_child_name().as_deref() != Some("audio") {
            fail("Settings dialog failed to switch to Audio page");
        }
        settings_stack_t.set_visible_child_name("video");
        tick().await;
        if settings_stack_t.visible_child_name().as_deref() != Some("video") {
            fail("Settings dialog failed to switch to Video & Sharing page");
        }
        settings_stack_t.set_visible_child_name("general");
        tick().await;
        // Verify Link Help button opens the per-product Meeting Links help page
        link_help_btn_t.emit_clicked();
        tick().await;
        if settings_stack_t.visible_child_name().as_deref() != Some("help") {
            fail("Link Help button did not navigate Settings dialog to Meeting Links help page");
        }
        settings_stack_t.set_visible_child_name("general");
        tick().await;
        // Verify Presenter Companion Minimal Mode (Strip <-> Speaker + Full Window return)
        let pw_opt = media_t.borrow().presenter_window.clone();
        if let Some(pw) = pw_opt {
            pw.show(&media_t);
            tick().await;
            {
                let m = media_t.borrow();
                pw.set_speaker_only(true, &m);
                pw.set_speaker_only(false, &m);
            }
            pw.full_window_btn().emit_clicked();
            tick().await;
            if pw.is_visible() || !window_t.is_visible() {
                fail(
                    "Presenter Companion Full Window button failed to hide Minimal Mode and show main window",
                );
            }
        }
        // Live Appearance switching: Dark -> Light -> Dark across all windows
        appearance_dd_t.set_selected(1); // Light
        tick().await;
        if !window_t.has_css_class("conflux-light")
            || !settings_window_t.has_css_class("conflux-light")
            || !save_dlg_win_t.has_css_class("conflux-light")
        {
            fail("Switching Appearance to Light did not apply .conflux-light to all windows");
        }
        appearance_dd_t.set_selected(0); // Back to Dark (Recommended)
        tick().await;
        if !window_t.has_css_class("conflux-dark") {
            fail("Switching Appearance back to Dark did not restore .conflux-dark");
        }

        settings_stack_t.set_visible_child_name("background");
        tick().await;
        if settings_stack_t.visible_child_name().as_deref() != Some("background") {
            fail("Settings dialog failed to switch to Background tab");
        }
        bg_soft_t.set_active(true);
        tick().await;
        if *media_t.borrow().background_effect.read().unwrap() != BackgroundEffect::SoftBlur
            || prejoin_bg_dd_t.selected() != 1
        {
            fail(
                "Selecting Soft Blur in Settings did not sync BackgroundEffect & Green Room dropdown",
            );
        }
        bg_office_t.set_active(true);
        tick().await;
        if *media_t.borrow().background_effect.read().unwrap()
            != BackgroundEffect::Preset(BackgroundPreset::ModernOffice)
            || prejoin_bg_dd_t.selected() != 3
        {
            fail("Selecting Modern Office did not sync BackgroundEffect & Green Room dropdown");
        }
        bg_off_t.set_active(true);
        tick().await;
        if *media_t.borrow().background_effect.read().unwrap() != BackgroundEffect::Off
            || prejoin_bg_dd_t.selected() != 0
        {
            fail("Selecting Off did not reset shared BackgroundEffect & Green Room dropdown");
        }
        // Verify reverse sync: Green Room dropdown -> Settings radio button!
        prejoin_bg_dd_t.set_selected(2);
        tick().await;
        if *media_t.borrow().background_effect.read().unwrap() != BackgroundEffect::StrongBlur
            || !bg_strong_t.is_active()
        {
            fail("Green Room background dropdown did not sync Settings radio button");
        }
        prejoin_bg_dd_t.set_selected(0);
        tick().await;
        // Verify passphrase box is hidden by default and auto-detected when E2EE URL is entered
        if passphrase_box_t.is_visible() {
            fail(
                "Passphrase field should be hidden by default when URL does not require E2EE or passcode",
            );
        }
        let saved_pre_url = url_entry_t.text().to_string();
        url_entry_t.set_text("https://meet.jit.si/conflux-secret#e2ee");
        tick().await;
        if !passphrase_box_t.is_visible() {
            fail("Passphrase field did not auto-reveal when #e2ee URL was entered");
        }
        e2ee_entry_t.set_text("e2e-sframe-secret");
        tick().await;
        if !e2ee_hint_t.is_visible()
            || conflux_media::global_e2ee_passphrase().as_deref() != Some("e2e-sframe-secret")
        {
            fail("Green Room E2EE passphrase entry did not activate E2EE state & hint");
        }
        url_entry_t.set_text(&saved_pre_url);
        tick().await;
        if passphrase_box_t.is_visible() || conflux_media::global_e2ee_passphrase().is_some() {
            fail("Switching back to non-E2EE URL did not hide & clear passphrase field");
        }
        diag_hud_chk_t.set_active(true);
        tick().await;
        if !diag_hud_t.is_visible() {
            fail("Diagnostics HUD did not become visible when toggled on");
        }
        // Click HUD × close button -> must hide HUD AND uncheck View menu toggle!
        diag_hud_close_t.emit_clicked();
        tick().await;
        if diag_hud_t.is_visible() || diag_hud_chk_t.is_active() {
            fail("Diagnostics HUD close button did not hide HUD & uncheck View toggle");
        }

        // Exhaustive Customer Journey: Empty URL guards, Save/Edit/Tag-Click/Promote/Delete Rooms & Per-Host Display Names
        {
            let original_url = url_entry_t.text().to_string();
            let original_name = name_entry_t.text().to_string();

            // Empty URL guards (Check Link, Join Now, Save Room)
            url_entry_t.set_text("");
            tick().await;
            probe_btn.emit_clicked();
            tick().await;
            if !join_status.text().contains("enter a meeting link") {
                fail("Probe with empty URL did not show friendly inline hint");
            }
            join_btn.emit_clicked();
            tick().await;
            if stack.visible_child_name().as_deref() != Some("join") {
                fail("Join with empty URL should remain on join screen");
            }
            save_room_btn_t.emit_clicked();
            tick().await;
            if !save_dlg_win_t.is_visible() || save_dlg_save_t.is_sensitive() {
                fail("Save Room button must be disabled when URL is empty");
            }
            save_dlg_cancel_t.emit_clicked();
            tick().await;
            if save_dlg_win_t.is_visible() {
                fail("Cancel button did not close Save Room dialog");
            }

            {
                let mut m = media_t.borrow_mut();
                m.settings.record_host_display_name(
                    "https://bbb.journey.example/b/standup",
                    "Dr. Felix (BBB)",
                );
                m.settings
                    .record_host_display_name("https://meet.jitsi.example/coffee", "Felix (Jitsi)");
                m.settings
                    .record_recent_meeting("https://meet.jitsi.example/coffee");
            }
            rebuild_rooms_t();
            tick().await;

            // Per-host display name recall + manual override hides hint
            url_entry_t.set_text("https://bbb.journey.example/b/standup");
            tick().await;
            if name_entry_t.text().as_str() != "Dr. Felix (BBB)" || !host_hint_t.is_visible() {
                fail(&format!(
                    "Per-host display name auto-population failed for bbb.journey.example (got '{}', hint_vis={})",
                    name_entry_t.text(),
                    host_hint_t.is_visible()
                ));
            }
            name_entry_t.set_text("Felix Manual Override");
            tick().await;
            if host_hint_t.is_visible() {
                fail("Per-host recall badge did not hide after manual display name edit");
            }

            // Save room with custom name + tags
            save_room_btn_t.emit_clicked();
            tick().await;
            if !save_dlg_win_t.is_visible() || !save_dlg_save_t.is_sensitive() {
                fail("Save Room dialog did not open with enabled Save button for non-empty URL");
            }
            save_dlg_name_t.set_text("Weekly Platform Sync");
            save_dlg_url_t.set_text("https://bbb.journey.example/b/standup");
            save_dlg_tags_t.set_text("engineering, weekly, #bbb");
            save_dlg_save_t.emit_clicked();
            tick().await;
            if save_dlg_win_t.is_visible() {
                fail("Save Room dialog did not close after saving");
            }
            if media_t.borrow().settings.saved_rooms.len() != 1
                || media_t.borrow().settings.saved_rooms[0].name != "Weekly Platform Sync"
            {
                fail("Saved room was not persisted into settings.saved_rooms");
            }

            // Helper to find a descendant Button matching a predicate inside `rooms_list_t`
            fn find_button<F: Fn(&Button) -> bool>(
                root: &gtk4::Widget,
                pred: &F,
            ) -> Option<Button> {
                if let Ok(btn) = root.clone().downcast::<Button>()
                    && pred(&btn)
                {
                    return Some(btn);
                }
                let mut child = root.first_child();
                while let Some(c) = child {
                    if let Some(found) = find_button(&c, pred) {
                        return Some(found);
                    }
                    child = c.next_sibling();
                }
                None
            }

            // Click the rendered `#weekly` tag chip directly -> filters search box!
            let weekly_chip = find_button(rooms_list_t.upcast_ref(), &|b| {
                b.label().as_deref() == Some("#weekly")
            })
            .unwrap_or_else(|| fail("Could not find rendered #weekly tag chip in rooms list"));
            weekly_chip.emit_clicked();
            tick().await;
            if rooms_search_t.text().as_str() != "#weekly" {
                fail("Clicking #weekly tag chip did not populate quick search box");
            }
            let mut matching_rows = 0usize;
            let mut child = rooms_list_t.first_child();
            while let Some(w) = child {
                if w.has_css_class("room-row") {
                    matching_rows += 1;
                }
                child = w.next_sibling();
            }
            if matching_rows != 1 {
                fail(&format!(
                    "Expected 1 matching saved room row for '#weekly', got {matching_rows}"
                ));
            }

            // Click Edit button on saved room -> rename in place (no duplicate!)
            let edit_btn = find_button(rooms_list_t.upcast_ref(), &|b| {
                b.icon_name().as_deref() == Some("document-edit-symbolic")
            })
            .unwrap_or_else(|| fail("Could not find Edit button on saved room row"));
            edit_btn.emit_clicked();
            tick().await;
            if !save_dlg_win_t.is_visible() {
                fail("Clicking Edit button did not open Save Room dialog");
            }
            save_dlg_name_t.set_text("Platform Sync v2");
            save_dlg_save_t.emit_clicked();
            tick().await;
            if media_t.borrow().settings.saved_rooms.len() != 1
                || media_t.borrow().settings.saved_rooms[0].name != "Platform Sync v2"
            {
                fail("Editing saved room did not update name in place");
            }

            // Unmatched search -> 0 rows; Clear search -> Saved + Recent both visible
            rooms_search_t.set_text("no-such-room-xyz");
            tick().await;
            let mut zero_rows = 0usize;
            let mut child2 = rooms_list_t.first_child();
            while let Some(w) = child2 {
                if w.has_css_class("room-row") {
                    zero_rows += 1;
                }
                child2 = w.next_sibling();
            }
            if zero_rows != 0 {
                fail(&format!(
                    "Expected 0 room rows for unmatched query, got {zero_rows}"
                ));
            }
            rooms_search_t.set_text("");
            tick().await;

            // Promote Recent Room to Saved Room by clicking its bookmark icon!
            let promote_btn = find_button(rooms_list_t.upcast_ref(), &|b| {
                b.icon_name().as_deref() == Some("bookmark-new-symbolic")
            })
            .unwrap_or_else(|| fail("Could not find bookmark button on recent room row"));
            promote_btn.emit_clicked();
            tick().await;
            if !save_dlg_win_t.is_visible() {
                fail("Clicking Recent Room bookmark button did not open Save Room dialog");
            }
            save_dlg_name_t.set_text("Friday Jitsi Coffee");
            save_dlg_tags_t.set_text("social, jitsi");
            save_dlg_save_t.emit_clicked();
            tick().await;
            if media_t.borrow().settings.saved_rooms.len() != 2 {
                fail("Promoting recent room did not save 2nd room");
            }

            // Switch host -> per-host display name updates automatically!
            url_entry_t.set_text("https://meet.jitsi.example/other-room");
            tick().await;
            if name_entry_t.text().as_str() != "Felix (Jitsi)" || !host_hint_t.is_visible() {
                fail(&format!(
                    "Per-host display name did not switch to 'Felix (Jitsi)', got '{}'",
                    name_entry_t.text()
                ));
            }

            // Delete saved rooms via Trash button click
            for _ in 0..2 {
                if let Some(del_btn) = find_button(rooms_list_t.upcast_ref(), &|b| {
                    b.icon_name().as_deref() == Some("user-trash-symbolic")
                }) {
                    del_btn.emit_clicked();
                    tick().await;
                }
            }
            if !media_t.borrow().settings.saved_rooms.is_empty() {
                fail("Deleting saved rooms via trash buttons did not empty saved_rooms");
            }

            // Restore original test URL & name for the SfB mock join step
            url_entry_t.set_text(&original_url);
            name_entry_t.set_text(&original_name);
            tick().await;
        }
        settings_stack_t.set_visible_child_name("shortcuts");
        tick().await;
        if settings_stack_t.visible_child_name().as_deref() != Some("shortcuts") {
            fail("Settings dialog failed to switch to Shortcuts tab");
        }
        // UX Fix #7: Start shortcut capture then switch tab -> capture must cancel cleanly!
        if let Some(ref sb) = first_shortcut_btn_t {
            sb.emit_clicked();
            tick().await;
            if cap_shortcut_t.borrow().is_none() {
                fail("Clicking shortcut button did not enter capture mode");
            }
            settings_stack_t.set_visible_child_name("notifications");
            tick().await;
            if cap_shortcut_t.borrow().is_some() {
                fail("Switching Settings tab did not cancel active shortcut capture");
            }
            settings_stack_t.set_visible_child_name("shortcuts");
            tick().await;
        }
        // Verify shortcut conflict resolution + Reset to Defaults updates Call Stats hint
        {
            let mut m = media_t.borrow_mut();
            assign_binding_resolving_conflicts(
                &mut m.settings.shortcuts,
                ShortcutAction::ToggleCamera,
                "Ctrl+D".to_string(),
            );
            if !m.settings.shortcuts.toggle_mic.is_empty()
                || m.settings.shortcuts.toggle_camera != "Ctrl+D"
            {
                fail("Shortcut conflict resolution did not reassign conflicting key");
            }
        }
        shortcuts_reset_t.emit_clicked();
        tick().await;
        if media_t.borrow().settings.shortcuts != ShortcutSettings::default()
            || !stats_keys_t.text().contains("Ctrl+D")
        {
            fail("Reset to Defaults did not restore default shortcuts & Call Stats hint");
        }

        settings_stack_t.set_visible_child_name("notifications");
        tick().await;
        if settings_stack_t.visible_child_name().as_deref() != Some("notifications") {
            fail("Settings dialog failed to switch to Notifications tab");
        }
        // Verify NotificationSettings per-event filtering & focus guard via notification_test_log
        notif_unfocused_t.set_active(false);
        notif_chat_t.set_active(true);
        notif_hand_t.set_active(true);
        tick().await;
        media_t.borrow_mut().notification_test_log.clear();
        dispatch_notification(
            &app_handle,
            &window_t,
            &media_t,
            NotificationSound::Chat,
            "e2e-chat-1",
            "Chat",
            "Enabled chat alert",
        );
        notif_chat_t.set_active(false);
        tick().await;
        dispatch_notification(
            &app_handle,
            &window_t,
            &media_t,
            NotificationSound::Chat,
            "e2e-chat-blocked",
            "Chat",
            "Must be filtered out",
        );
        dispatch_notification(
            &app_handle,
            &window_t,
            &media_t,
            NotificationSound::HandRaised,
            "e2e-hand-1",
            "Hand Raised",
            "Enabled hand alert",
        );
        {
            let log = &media_t.borrow().notification_test_log;
            if log.len() != 2
                || !log[0].starts_with("e2e-chat-1:")
                || !log[1].starts_with("e2e-hand-1:")
            {
                fail(&format!(
                    "NotificationSettings filtering failed (expected 2 entries, got {log:?})"
                ));
            }
        }
        notif_chat_t.set_active(true);
        notif_unfocused_t.set_active(true);
        tick().await;

        settings_stack_t.set_visible_child_name("general");
        settings_window_t.close();
        tick().await;
        if settings_window_t.is_visible() {
            fail("Settings dialog did not hide after close()");
        }

        info!("[self-test] Step 2: Probing meeting link...");
        probe_btn.emit_clicked();
        glib::timeout_future(std::time::Duration::from_millis(400)).await;
        info!("[self-test] Probe status: {}", join_status.text());

        info!("[self-test] Step 3: Joining meeting...");
        join_btn.emit_clicked();

        // Wait up to 6s to transition from Lobby -> Meeting (observing Lobby page first)
        let mut saw_lobby = false;
        for _ in 0..60 {
            glib::timeout_future(std::time::Duration::from_millis(100)).await;
            match stack.visible_child_name().as_deref() {
                Some("lobby") => saw_lobby = true,
                Some("meeting") => break,
                _ => {}
            }
        }
        if !saw_lobby {
            fail("Expected SfB Waiting Room / Lobby page before transitioning to meeting");
        }
        if stack.visible_child_name().as_deref() != Some("meeting") {
            fail(&format!(
                "Expected stack page 'meeting', got {:?} (badge: {})",
                stack.visible_child_name(),
                status_badge.text()
            ));
        }
        // Verify SfB capability-driven UI hides BBB-only controls while keeping Chat visible
        if raise_hand_t.get_visible()
            || breakouts_dock_t.get_visible()
            || polls_dock_t.get_visible()
            || hide_wb_t.get_visible()
            || !sidebar_dock_t.get_visible()
        {
            fail(
                "SfB capability-driven visibility check failed (expected Chat shown; Raise Hand / Breakouts / Polls / Hide Whiteboard hidden)",
            );
        }
        info!(
            "[self-test] Active stack page: {:?}, badge: {}",
            stack.visible_child_name(),
            status_badge.text()
        );

        info!("[self-test] Step 4: Testing all 5 meeting layouts...");
        for (btn, expected) in [
            (&speaker_btn_t, LayoutMode::Speaker),
            (&top_strip_btn_t, LayoutMode::TopStrip),
            (&side_by_side_btn_t, LayoutMode::SideBySide),
            (&focus_btn_t, LayoutMode::Focus),
            (&gallery_btn_t, LayoutMode::Gallery),
        ] {
            btn.set_active(true);
            tick().await;
            let actual = media_t.borrow().layout_mode;
            if actual != expected {
                fail(&format!(
                    "Layout switch failed: expected {expected:?}, got {actual:?}"
                ));
            }
        }

        info!(
            "[self-test] Step 5: Testing sidebar drawer hide/show, exclusive tab highlights & × close button..."
        );
        show_sidebar_t.set_active(false);
        tick().await;
        if sidebar_t.is_visible() {
            fail("Sidebar remained visible after unchecking Show People & Chat");
        }
        people_dock_t.emit_clicked();
        tick().await;
        if !sidebar_t.is_visible()
            || sidebar_stack_t.visible_child_name().as_deref() != Some("people")
            || !people_dock_t.has_css_class("dock-btn-active")
            || sidebar_dock_t.has_css_class("dock-btn-active")
        {
            fail("People dock button did not open People drawer with exclusive highlight");
        }
        // Test Breakouts & Polls exclusive highlight + sidebar × close clears ALL highlights
        breakouts_dock_t.emit_clicked();
        tick().await;
        if sidebar_stack_t.visible_child_name().as_deref() != Some("breakouts")
            || !breakouts_dock_t.has_css_class("dock-btn-active")
            || people_dock_t.has_css_class("dock-btn-active")
            || sidebar_dock_t.has_css_class("dock-btn-active")
        {
            fail("Breakouts dock button did not exclusively highlight Breakouts");
        }
        polls_dock_t.emit_clicked();
        tick().await;
        if sidebar_stack_t.visible_child_name().as_deref() != Some("polls")
            || !polls_dock_t.has_css_class("dock-btn-active")
            || breakouts_dock_t.has_css_class("dock-btn-active")
        {
            fail("Polls dock button did not exclusively highlight Polls");
        }
        sidebar_close_t.emit_clicked();
        tick().await;
        if sidebar_t.is_visible()
            || polls_dock_t.has_css_class("dock-btn-active")
            || breakouts_dock_t.has_css_class("dock-btn-active")
            || people_dock_t.has_css_class("dock-btn-active")
            || sidebar_dock_t.has_css_class("dock-btn-active")
        {
            fail("Sidebar × close button did not hide drawer & clear all dock highlights");
        }
        sidebar_dock_t.emit_clicked();
        tick().await;
        if !sidebar_t.is_visible()
            || sidebar_stack_t.visible_child_name().as_deref() != Some("chat")
            || !sidebar_dock_t.has_css_class("dock-btn-active")
        {
            fail("Chat dock button did not switch drawer to Chat");
        }

        info!(
            "[self-test] Step 6: Sending chat message (with HTML/Pango chars + link + emoji) & verifying bot typing indicator..."
        );
        chat_buffer_test.set_text("Hello <script>&\" https://example.com 🚀 from GTK4 E2E!");
        chat_send_btn.emit_clicked();
        let mut saw_typing_or_reply = false;
        for _ in 0..20 {
            glib::timeout_future(std::time::Duration::from_millis(100)).await;
            if typing_label_t.is_visible() && !typing_label_t.text().is_empty() {
                saw_typing_or_reply = true;
            }
            let mut rows = 0;
            let mut ch = chat_list.first_child();
            while let Some(w) = ch {
                rows += 1;
                ch = w.next_sibling();
            }
            if rows >= 2 {
                saw_typing_or_reply = true;
                break;
            }
        }

        let mut chat_count = 0;
        let mut child = chat_list.first_child();
        while let Some(w) = child {
            chat_count += 1;
            child = w.next_sibling();
        }
        info!(
            "[self-test] Chat rows rendered in GTK4 ListBox: {chat_count}, typing_or_reply={saw_typing_or_reply}"
        );
        if chat_count == 0 || !saw_typing_or_reply {
            fail("Sent chat message / remote typing indicator did not render in SfB GTK4 UI");
        }

        info!("[self-test] Step 7: Leaving meeting cleanly (while sidebar is open)...");
        if !media_t.borrow().inhibit_active {
            fail("Screen-sleep/suspend inhibition was not active during meeting #1");
        }
        // Leave with sidebar open to verify Leave resets drawer & all 4 dock button states
        sidebar_dock_t.emit_clicked();
        glib::timeout_future(std::time::Duration::from_millis(80)).await;
        leave_btn.emit_clicked();
        for _ in 0..20 {
            glib::timeout_future(std::time::Duration::from_millis(100)).await;
            if stack.visible_child_name().as_deref() == Some("join") {
                break;
            }
        }
        if stack.visible_child_name().as_deref() != Some("join") {
            fail(&format!(
                "Expected stack page 'join' after leave, got {:?}",
                stack.visible_child_name()
            ));
        }
        if media_t.borrow().inhibit_active {
            fail("Screen-sleep/suspend inhibition was not released after leaving meeting #1");
        }
        if sidebar_t.is_visible()
            || show_sidebar_t.is_active()
            || sidebar_dock_t.has_css_class("active")
            || people_dock_t.has_css_class("active")
            || breakouts_dock_t.has_css_class("active")
            || polls_dock_t.has_css_class("active")
        {
            fail(
                "Leave did not cleanly close sidebar drawer & reset all 4 sidebar dock button highlights",
            );
        }
        info!(
            "[self-test] Step 8: Verifying 2nd consecutive join (via Enter key in URL field) & clean leave in same app session..."
        );
        url_entry_t.emit_activate();
        for _ in 0..60 {
            glib::timeout_future(std::time::Duration::from_millis(100)).await;
            if stack.visible_child_name().as_deref() == Some("meeting") {
                break;
            }
        }
        if stack.visible_child_name().as_deref() != Some("meeting") {
            fail("2nd consecutive join in same session did not reach active meeting");
        }
        if !media_t.borrow().inhibit_active {
            fail("Screen-sleep/suspend inhibition was not re-acquired during meeting #2");
        }
        leave_btn.emit_clicked();
        for _ in 0..20 {
            glib::timeout_future(std::time::Duration::from_millis(100)).await;
            if stack.visible_child_name().as_deref() == Some("join") {
                break;
            }
        }
        if stack.visible_child_name().as_deref() != Some("join") {
            fail("2nd leave did not return cleanly to join screen");
        }
        if media_t.borrow().inhibit_active {
            fail("Screen-sleep/suspend inhibition was not released after leaving meeting #2");
        }
        info!(
            "[self-test] All exhaustive UX click-path E2E assertions passed! Post-leave badge: {}",
            status_badge.text()
        );

        app_handle.quit();
    });
}
