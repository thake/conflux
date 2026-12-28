//! Round 31b UX Regression Tests (`R31.5`, `R31.6`):
//! - R31.5: Protocol-native clickable reaction emojis, HeaderBar Minimal Mode toggle, signed BBB
//!   URL display-name lock, and remote tile top-left reaction badge.
//! - R31.6: Full end-to-end UX verification of configurable `max_videos_per_page` (`9 -> 16 -> 4`),
//!   gallery-grid pinned layout (`4 pins -> 2x2 GtkGrid`), compact presenter initial size (`268x628`),
//!   pagination (`1 / 5 -> 2 / 5`), Full Window <-> HeaderBar Minimal Mode round-trip, and
//!   side-by-side top-left raised-hand + reaction badges on stage, compact presenter, and self PiP.

use super::*;

fn should_run(id: &str) -> bool {
    crate::test_harness::ux_should_run(id)
}

async fn tick() {
    glib::timeout_future(std::time::Duration::from_millis(80)).await;
}

pub(super) async fn run_rounds_31_live(
    h: &TestHarnessHandles,
    failures: &mut Vec<String>,
    ran_cases: &mut usize,
) {
    let ui_tx = h.ui_tx.clone();

    // R31.5: Protocol-native clickable reaction emojis, HeaderBar Minimal Mode, signed BBB name lock
    if should_run("R31.5") {
        *ran_cases += 1;
        fn collect_popover_btn_labels(w: &gtk4::Widget, out: &mut Vec<String>) {
            if let Ok(b) = w.clone().downcast::<gtk4::Button>()
                && let Some(lbl) = b.label()
            {
                out.push(lbl.to_string());
            }
            let mut c = w.first_child();
            while let Some(child) = c {
                collect_popover_btn_labels(&child, out);
                c = child.next_sibling();
            }
        }
        let get_labels = |btn: &gtk4::MenuButton| -> Vec<String> {
            let mut out = Vec::new();
            if let Some(pop) = btn.popover() {
                collect_popover_btn_labels(pop.upcast_ref(), &mut out);
            }
            out
        };

        let _ = ui_tx
            .send(UiMsg::CapabilitiesUpdated(
                conflux_core::bbb_backend::bbb_capabilities(true),
            ))
            .await;
        tick().await;
        let bbb_vis = h.reactions_btn.get_visible();
        let bbb_labels = get_labels(&h.reactions_btn);

        let _ = ui_tx
            .send(UiMsg::CapabilitiesUpdated(
                conflux_core::jitsi_backend::jitsi_capabilities(true),
            ))
            .await;
        tick().await;
        let jitsi_labels = get_labels(&h.reactions_btn);

        let _ = ui_tx
            .send(UiMsg::CapabilitiesUpdated(
                conflux_core::matrix_backend::matrix_capabilities(),
            ))
            .await;
        tick().await;
        let matrix_labels = get_labels(&h.reactions_btn);

        let _ = ui_tx
            .send(UiMsg::CapabilitiesUpdated(
                conflux_core::livekit_backend::livekit_capabilities(),
            ))
            .await;
        tick().await;
        let lk_hidden = !h.reactions_btn.get_visible() && get_labels(&h.reactions_btn).is_empty();

        // Presenter Minimal Mode button must be mounted directly in the main window HeaderBar
        // (mirroring "Full Window" in PresenterWindow's title bar, never hidden in More popover).
        let in_header_bar = h
            .presenter_dock_btn
            .parent()
            .is_some_and(|p| p == h.layout_btn.parent().unwrap());

        // Signed BBB join URL must lock name_entry to the signed fullName and re-enable it when
        // switching back to an editable unsigned link.
        let prev_saved_name = h.media.borrow().settings.display_name.clone();
        h.url_entry.set_text(
            "https://bbb.example.org/bigbluebutton/api/join?fullName=Signed+Guest&meetingID=m1&checksum=abc123",
        );
        tick().await;
        let signed_locked = h.name_entry.text() == "Signed Guest" && !h.name_entry.is_sensitive();
        h.url_entry.set_text("https://meet.jit.si/editable-room");
        tick().await;
        let unlocked_again =
            h.name_entry.is_sensitive() && h.name_entry.text().as_str() == prev_saved_name;
        h.url_entry.set_text("");
        tick().await;

        // Top-left reaction badge must appear on remote participant's stream tile alongside hand badge.
        fn has_reaction_badge(w: &gtk4::Widget, expected: &str) -> bool {
            if let Ok(lbl) = w.clone().downcast::<gtk4::Label>()
                && lbl.has_css_class("reaction-badge")
                && lbl.text().as_str() == expected
            {
                return true;
            }
            let mut c = w.first_child();
            while let Some(child) = c {
                if has_reaction_badge(&child, expected) {
                    return true;
                }
                c = child.next_sibling();
            }
            false
        }
        let dummy_tex: gtk4::gdk::Paintable = gtk4::gdk::MemoryTexture::new(
            2,
            2,
            gtk4::gdk::MemoryFormat::R8g8b8a8,
            &glib::Bytes::from(&[0u8; 16]),
            8,
        )
        .upcast();
        {
            let mut m = h.media.borrow_mut();
            m.remote_tiles.push(crate::state::RemoteTileData {
                ssrc: 9911,
                mid: Some("mid_react_test".into()),
                label: "Echo Bot".into(),
                paintable: dummy_tex,
            });
        }
        let _ = ui_tx
            .send(UiMsg::Conference(ConferenceEvent::ReactionReceived {
                participant_id: "u_echo_r31".into(),
                participant_name: "Echo Bot".into(),
                emoji: "👏".into(),
            }))
            .await;
        tick().await;
        tick().await;
        let stage_has_reaction_badge = has_reaction_badge(h.stage_container.upcast_ref(), "👏");
        {
            let mut m = h.media.borrow_mut();
            m.remote_tiles.retain(|t| t.ssrc != 9911);
            m.active_reactions.clear();
        }

        if !bbb_vis
            || bbb_labels != vec!["😃", "😐", "🙁", "👎", "👍", "👏"]
            || jitsi_labels != vec!["👍", "👏", "😀", "😮", "🙁", "😶"]
            || matrix_labels.len() != 17
            || !lk_hidden
            || !in_header_bar
            || !signed_locked
            || !unlocked_again
            || !stage_has_reaction_badge
        {
            failures.push(format!(
                "R31.5: protocol reaction palette / header minimal mode / signed name lock / tile reaction badge mismatch (bbb_vis={bbb_vis}, bbb={bbb_labels:?}, jitsi={jitsi_labels:?}, matrix_n={}, lk_hidden={lk_hidden}, in_header_bar={in_header_bar}, signed_locked={signed_locked}, unlocked_again={unlocked_again}, tile_rx={stage_has_reaction_badge})",
                matrix_labels.len()
            ));
        }
    }

    // R31.6: Full end-to-end UX verification of configurable max_videos_per_page (9 -> 16 -> 4),
    // gallery-grid pinned layout (4 pins -> 2x2 GtkGrid), compact presenter initial size (268x628)
    // + pagination (1/5 -> 2/5), Full Window <-> HeaderBar Minimal Mode round-trip, and side-by-side
    // top-left raised hand + reaction badges on remote tiles, compact presenter tiles, and self PiP.
    if should_run("R31.6") {
        *ran_cases += 1;
        fn count_video_tiles(w: &gtk4::Widget) -> usize {
            let mut n = usize::from(w.has_css_class("video-tile"));
            let mut c = w.first_child();
            while let Some(child) = c {
                n += count_video_tiles(&child);
                c = child.next_sibling();
            }
            n
        }
        fn find_grid_cols(w: &gtk4::Widget) -> Option<i32> {
            if let Ok(grid) = w.clone().downcast::<gtk4::Grid>() {
                let mut max_col = -1i32;
                let mut c = grid.first_child();
                while let Some(child) = c {
                    let (col, _, _, _) = grid.query_child(&child);
                    max_col = max_col.max(col);
                    c = child.next_sibling();
                }
                return Some(max_col + 1);
            }
            let mut c = w.first_child();
            while let Some(child) = c {
                if let Some(cols) = find_grid_cols(&child) {
                    return Some(cols);
                }
                c = child.next_sibling();
            }
            None
        }
        fn has_css_text(w: &gtk4::Widget, css: &str, text: &str) -> bool {
            if let Ok(lbl) = w.clone().downcast::<gtk4::Label>()
                && lbl.has_css_class(css)
                && lbl.text().as_str() == text
            {
                return true;
            }
            let mut c = w.first_child();
            while let Some(child) = c {
                if has_css_text(&child, css, text) {
                    return true;
                }
                c = child.next_sibling();
            }
            false
        }

        h.stack.set_visible_child_name("meeting");
        let dummy_tex = || -> gtk4::gdk::Paintable {
            gtk4::gdk::MemoryTexture::new(
                2,
                2,
                gtk4::gdk::MemoryFormat::R8g8b8a8,
                &glib::Bytes::from(&[0u8; 16]),
                8,
            )
            .upcast()
        };
        {
            let mut m = h.media.borrow_mut();
            m.remote_tiles.clear();
            m.pinned_ssrcs.clear();
            m.roster_participants.clear();
            m.raised_hands.clear();
            m.active_reactions.clear();
            m.rdp_active = false;
            m.stage_page = 0;
            m.layout_mode = LayoutMode::Gallery;
            for i in 0..20usize {
                let ssrc = 9200 + i as u32;
                let name = format!("Peer {:02}", i + 1);
                m.roster_participants
                    .push((format!("u_r316_{i}"), name.clone()));
                m.remote_tiles.push(crate::state::RemoteTileData {
                    ssrc,
                    mid: Some(format!("mid_r316_{i}")),
                    label: name,
                    paintable: dummy_tex(),
                });
            }
            m.raised_hands.insert("u_r316_0".into());
            m.set_active_reaction("u_r316_0", "Peer 01", "😃", false);
        }

        // 1. Default max_videos_per_page=9 -> 9 tiles (3 cols), then live-change to 16 -> 16 tiles (4 cols)
        h.max_videos_per_page_spin.set_value(9.0);
        tick().await;
        rebuild_stage(
            &h.stage_container,
            &h.video_picture,
            &h.local_preview_frame,
            &h.media,
            &h.layout_btn,
        );
        tick().await;
        let tiles_at_9 = count_video_tiles(h.stage_container.upcast_ref());
        let cols_at_9 = find_grid_cols(h.stage_container.upcast_ref());
        let both_badges_on_stage = has_css_text(h.stage_container.upcast_ref(), "hand-badge", "✋")
            && has_css_text(h.stage_container.upcast_ref(), "reaction-badge", "😃");

        h.max_videos_per_page_spin.set_value(16.0);
        tick().await;
        let tiles_at_16 = count_video_tiles(h.stage_container.upcast_ref());
        let cols_at_16 = find_grid_cols(h.stage_container.upcast_ref());
        h.max_videos_per_page_spin.set_value(9.0);
        tick().await;

        // 2. Pin 4 streams in Speaker mode -> spotlight uses 2-column Gallery GtkGrid!
        {
            let mut m = h.media.borrow_mut();
            m.layout_mode = LayoutMode::Speaker;
            m.pinned_ssrcs = vec![9200, 9201, 9202, 9203];
        }
        rebuild_stage(
            &h.stage_container,
            &h.video_picture,
            &h.local_preview_frame,
            &h.media,
            &h.layout_btn,
        );
        tick().await;
        let quad_pin_cols = find_grid_cols(h.stage_container.upcast_ref());

        // 3. Compact Presenter Companion: initial size 268x628, 4 tiles, pagination 1/5 -> 2/5,
        //    reaction + hand badges visible, Full Window <-> HeaderBar Minimal Mode round-trip!
        let pw_opt = h.media.borrow().presenter_window.clone();
        let (pw_size_ok, pw_p1, pw_p2, pw_badges_ok, pw_roundtrip_ok) = if let Some(pw) = pw_opt {
            h.presenter_dock_btn.set_visible(true);
            h.presenter_dock_btn.emit_clicked();
            tick().await;
            let (dw, dh) = pw.window().default_size();
            let size_ok = dw >= 264 && dh >= 620 && pw.tile_count() == 4;
            let p1 = pw.page_label_text();
            let badges_ok = has_css_text(pw.tiles_box().upcast_ref(), "hand-badge", "✋")
                && has_css_text(pw.tiles_box().upcast_ref(), "reaction-badge", "😃");
            pw.next_page_btn().emit_clicked();
            tick().await;
            let p2 = pw.page_label_text();
            pw.full_window_btn().emit_clicked();
            tick().await;
            let back_in_full = !pw.is_visible() && h.presenter_dock_btn.is_visible();
            h.presenter_dock_btn.emit_clicked();
            tick().await;
            let reentered_minimal = pw.is_visible();
            pw.full_window_btn().emit_clicked();
            tick().await;
            h.presenter_dock_btn.set_visible(false);
            (
                size_ok,
                p1,
                p2,
                badges_ok,
                back_in_full && reentered_minimal,
            )
        } else {
            (false, String::new(), String::new(), false, false)
        };

        // 4. Clicking a reaction button updates self-view PiP reaction badge immediately
        let _ = ui_tx
            .send(UiMsg::CapabilitiesUpdated(
                conflux_core::bbb_backend::bbb_capabilities(true),
            ))
            .await;
        tick().await;
        fn find_btn_with_label(w: &gtk4::Widget, label: &str) -> Option<gtk4::Button> {
            if let Ok(b) = w.clone().downcast::<gtk4::Button>()
                && b.label().as_deref() == Some(label)
            {
                return Some(b);
            }
            let mut c = w.first_child();
            while let Some(child) = c {
                if let Some(found) = find_btn_with_label(&child, label) {
                    return Some(found);
                }
                c = child.next_sibling();
            }
            None
        }
        if let Some(pop) = h.reactions_btn.popover()
            && let Some(btn) = find_btn_with_label(pop.upcast_ref(), "👍")
        {
            btn.emit_clicked();
        }
        tick().await;
        let self_pip_rx_ok = h.local_preview_reaction_badge.get_visible()
            && h.local_preview_reaction_badge.text().as_str() == "👍";

        // Cleanup R31.6 state
        {
            let mut m = h.media.borrow_mut();
            m.remote_tiles.clear();
            m.pinned_ssrcs.clear();
            m.roster_participants.clear();
            m.raised_hands.clear();
            m.active_reactions.clear();
            m.layout_mode = LayoutMode::Gallery;
        }
        h.local_preview_reaction_badge.set_visible(false);

        if tiles_at_9 != 9
            || cols_at_9 != Some(3)
            || tiles_at_16 != 16
            || cols_at_16 != Some(4)
            || !both_badges_on_stage
            || quad_pin_cols != Some(2)
            || !pw_size_ok
            || pw_p1 != "1 / 5"
            || pw_p2 != "2 / 5"
            || !pw_badges_ok
            || !pw_roundtrip_ok
            || !self_pip_rx_ok
        {
            failures.push(format!(
                "R31.6: end-to-end UX failure (t9={tiles_at_9}, c9={cols_at_9:?}, t16={tiles_at_16}, c16={cols_at_16:?}, badges={both_badges_on_stage}, pin_cols={quad_pin_cols:?}, pw_size={pw_size_ok}, p1={pw_p1:?}, p2={pw_p2:?}, pw_badges={pw_badges_ok}, roundtrip={pw_roundtrip_ok}, self_pip={self_pip_rx_ok})"
            ));
        }
    }
}
