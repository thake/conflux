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

    // R31.7: Dragging the strip Paned divider in Speaker (bottom), Top Strip, and Strip Right
    // (SideBySide) enlarges strip tiles live in 16:9, reduces visible streams per page after the
    // settle debounce (pausing newly off-page SFU streams), and restores capacity when dragged back.
    if should_run("R31.7") {
        *ran_cases += 1;
        let _ = ui_tx
            .send(UiMsg::Conference(ConferenceEvent::StateChanged(
                ConferenceState::Connected,
            )))
            .await;
        tick().await;
        h.show_sidebar_check.set_active(false);
        h.window.set_default_size(1280, 760);
        tick().await;

        let (cmd_tx, mut cmd_rx) = tokio::sync::mpsc::channel(256);
        let mk_tex = || -> gdk::Paintable {
            gdk::MemoryTexture::new(
                2,
                2,
                gdk::MemoryFormat::R8g8b8a8,
                &glib::Bytes::from(&[0u8; 16]),
                8,
            )
            .upcast()
        };
        {
            let mut m = h.media.borrow_mut();
            m.webrtc_cmd_tx = Some(cmd_tx);
            m.last_viewport_reports.clear();
            m.pinned_ssrcs.clear();
            m.stage_page = 0;
            m.settings.max_videos_per_page = 9;
            m.horizontal_strip_height = crate::stage::DEFAULT_HORIZONTAL_STRIP_HEIGHT;
            m.right_strip_width = crate::stage::DEFAULT_RIGHT_STRIP_WIDTH;
            m.remote_tiles = (1..=19)
                .map(|i| crate::state::RemoteTileData {
                    ssrc: 9700 + i as u32,
                    mid: Some(format!("cam_{i}")),
                    label: format!("Participant {i:02}"),
                    paintable: mk_tex(),
                })
                .collect();
        }

        fn find_strip_paned(root: &gtk4::Widget) -> Option<gtk4::Paned> {
            let mut stack = vec![root.clone()];
            while let Some(w) = stack.pop() {
                if let Ok(p) = w.clone().downcast::<gtk4::Paned>()
                    && p.has_css_class("stage-strip-paned")
                {
                    return Some(p);
                }
                let mut child = w.first_child();
                while let Some(c) = child {
                    stack.push(c.clone());
                    child = c.next_sibling();
                }
            }
            None
        }

        fn count_video_tiles(root: &gtk4::Widget) -> usize {
            let mut n = usize::from(root.has_css_class("video-tile"));
            let mut c = root.first_child();
            while let Some(child) = c {
                n += count_video_tiles(&child);
                c = child.next_sibling();
            }
            n
        }

        use super::pointer_drag::{
            find_paned_separator, interactive_mouse_drag_paned,
            interactive_mouse_drag_paned_segments,
        };

        let wait_settle = || async {
            glib::timeout_future(std::time::Duration::from_millis(280)).await;
            tick().await;
        };

        h.window.present();
        glib::timeout_future(std::time::Duration::from_millis(80)).await;
        tick().await;

        let mut drag_errors = Vec::new();

        // 1. Speaker (bottom strip): real mouse drag divider UP -> enlarges strip & reduces
        //    visible streams, then real mouse drag BACK DOWN -> restores higher visible count.
        {
            let mut m = h.media.borrow_mut();
            m.layout_mode = LayoutMode::Speaker;
            m.stage_page = 0;
            m.horizontal_strip_height = crate::stage::DEFAULT_HORIZONTAL_STRIP_HEIGHT;
        }
        rebuild_stage(
            &h.stage_container,
            &h.video_picture,
            &h.local_preview_frame,
            &h.media,
            &h.layout_btn,
        );
        tick().await;
        let sp_init_cap = h.media.borrow().last_stage_page_capacity;
        let sp_init_tiles = count_video_tiles(h.stage_container.upcast_ref());
        if let Some(paned) = find_strip_paned(h.stage_container.upcast_ref()) {
            let total_h = paned.height();
            let init_pos = paned.position();
            let sep_h = find_paned_separator(&paned)
                .map(|s| s.height())
                .unwrap_or(0);
            if sep_h < 6 {
                drag_errors.push(format!(
                    "Speaker(separator_too_thin: height={sep_h}px, expected >=6px)"
                ));
            }
            while cmd_rx.try_recv().is_ok() {}
            // Real human drag with a 280ms mid-drag pause while STILL holding the left mouse
            // button down: dragging -85px, pausing > DRAG_SETTLE_MS (160ms), then continuing
            // another -85px MUST keep the pointer grab alive and reach full ~294px strip height!
            match interactive_mouse_drag_paned_segments(
                &h.window,
                &paned,
                &[(0.0, -85.0, 280), (0.0, -85.0, 0)],
            )
            .await
            {
                Ok(drag_up_info) => {
                    tick().await;
                    let dragged_pos = paned.position();
                    let live_h = h.media.borrow().horizontal_strip_height;
                    wait_settle().await;
                    let sp_large_cap = h.media.borrow().last_stage_page_capacity;
                    let sp_large_tiles = count_video_tiles(h.stage_container.upcast_ref());
                    let mut paused_any = false;
                    while let Ok(cmd) = cmd_rx.try_recv() {
                        if let conflux_core::WebRtcMediaCommand::SetRemoteVideoViewport {
                            visible: false,
                            ..
                        } = cmd
                        {
                            paused_any = true;
                        }
                    }
                    // Now mouse-drag the rebuilt separator BACK DOWN to shrink strip again!
                    let (shrunk_h, shrunk_cap, shrunk_tiles, shrink_diag) = if let Some(paned2) =
                        find_strip_paned(h.stage_container.upcast_ref())
                    {
                        let p2_before = paned2.position();
                        match interactive_mouse_drag_paned(&h.window, &paned2, 0.0, 165.0).await {
                            Ok(info) => {
                                let p2_after = paned2.position();
                                let (p2_min, p2_max) = (
                                    paned2.property::<i32>("min-position"),
                                    paned2.property::<i32>("max-position"),
                                );
                                wait_settle().await;
                                (
                                    h.media.borrow().horizontal_strip_height,
                                    h.media.borrow().last_stage_page_capacity,
                                    count_video_tiles(h.stage_container.upcast_ref()),
                                    format!(
                                        "p2={p2_before}->{p2_after}(min={p2_min},max={p2_max}) {info}"
                                    ),
                                )
                            }
                            Err(e) => (live_h, sp_large_cap, sp_large_tiles, format!("err:{e}")),
                        }
                    } else {
                        (
                            live_h,
                            sp_large_cap,
                            sp_large_tiles,
                            "missing_paned2".into(),
                        )
                    };
                    let sp_shrunk_ok = shrunk_h < live_h - 60
                        && shrunk_cap > sp_large_cap
                        && shrunk_tiles > sp_large_tiles;
                    tracing::info!(
                        "R31.7 Speaker interactive drag: sep_h={sep_h} pos={init_pos}->{dragged_pos} h={live_h}->{shrunk_h} cap={sp_init_cap}->{sp_large_cap}->{shrunk_cap} tiles={sp_init_tiles}->{sp_large_tiles}->{shrunk_tiles} paused={paused_any} up=[{drag_up_info}] down=[{shrink_diag}]"
                    );
                    if live_h < 250
                        || sp_large_cap >= sp_init_cap
                        || sp_large_tiles >= sp_init_tiles
                        || !paused_any
                        || !sp_shrunk_ok
                    {
                        drag_errors.push(format!(
                            "Speaker(total_h={total_h}, pos={init_pos}->{dragged_pos}, live_h={live_h}->{shrunk_h}, cap={sp_init_cap}->{sp_large_cap}->{shrunk_cap}, tiles={sp_init_tiles}->{sp_large_tiles}->{shrunk_tiles}, paused={paused_any}, up=[{drag_up_info}], down=[{shrink_diag}])"
                        ));
                    }
                }
                Err(e) => drag_errors.push(format!("Speaker(drag_up_err={e})")),
            }
        } else {
            drag_errors.push("Speaker(missing_stage_strip_paned)".into());
        }

        // 2. Top Strip: real mouse drag divider DOWN -> enlarges top strip & reduces visible
        //    streams, then real mouse drag BACK UP -> restores higher visible count.
        {
            let mut m = h.media.borrow_mut();
            m.layout_mode = LayoutMode::TopStrip;
            m.stage_page = 0;
            m.horizontal_strip_height = crate::stage::DEFAULT_HORIZONTAL_STRIP_HEIGHT;
        }
        rebuild_stage(
            &h.stage_container,
            &h.video_picture,
            &h.local_preview_frame,
            &h.media,
            &h.layout_btn,
        );
        tick().await;
        let top_init_cap = h.media.borrow().last_stage_page_capacity;
        let top_init_tiles = count_video_tiles(h.stage_container.upcast_ref());
        if let Some(paned) = find_strip_paned(h.stage_container.upcast_ref()) {
            let init_pos = paned.position();
            let sep_h = find_paned_separator(&paned)
                .map(|s| s.height())
                .unwrap_or(0);
            if sep_h < 6 {
                drag_errors.push(format!(
                    "TopStrip(separator_too_thin: height={sep_h}px, expected >=6px)"
                ));
            }
            match interactive_mouse_drag_paned_segments(
                &h.window,
                &paned,
                &[(0.0, 85.0, 280), (0.0, 85.0, 0)],
            )
            .await
            {
                Ok(drag_down_info) => {
                    tick().await;
                    let dragged_pos = paned.position();
                    let live_h = h.media.borrow().horizontal_strip_height;
                    wait_settle().await;
                    let top_large_cap = h.media.borrow().last_stage_page_capacity;
                    let top_large_tiles = count_video_tiles(h.stage_container.upcast_ref());
                    let (shrunk_h, shrunk_cap, shrunk_tiles, shrink_diag) = if let Some(paned2) =
                        find_strip_paned(h.stage_container.upcast_ref())
                    {
                        let p2_before = paned2.position();
                        match interactive_mouse_drag_paned(&h.window, &paned2, 0.0, -165.0).await {
                            Ok(info) => {
                                let p2_after = paned2.position();
                                let (p2_min, p2_max) = (
                                    paned2.property::<i32>("min-position"),
                                    paned2.property::<i32>("max-position"),
                                );
                                wait_settle().await;
                                (
                                    h.media.borrow().horizontal_strip_height,
                                    h.media.borrow().last_stage_page_capacity,
                                    count_video_tiles(h.stage_container.upcast_ref()),
                                    format!(
                                        "p2={p2_before}->{p2_after}(min={p2_min},max={p2_max}) {info}"
                                    ),
                                )
                            }
                            Err(e) => (live_h, top_large_cap, top_large_tiles, format!("err:{e}")),
                        }
                    } else {
                        (
                            live_h,
                            top_large_cap,
                            top_large_tiles,
                            "missing_paned2".into(),
                        )
                    };
                    let top_shrunk_ok = shrunk_h < live_h - 60
                        && shrunk_cap > top_large_cap
                        && shrunk_tiles > top_large_tiles;
                    tracing::info!(
                        "R31.7 TopStrip interactive drag: sep_h={sep_h} pos={init_pos}->{dragged_pos} h={live_h}->{shrunk_h} cap={top_init_cap}->{top_large_cap}->{shrunk_cap} tiles={top_init_tiles}->{top_large_tiles}->{shrunk_tiles} down=[{drag_down_info}] up=[{shrink_diag}]"
                    );
                    if live_h < 250
                        || top_large_cap >= top_init_cap
                        || top_large_tiles >= top_init_tiles
                        || !top_shrunk_ok
                    {
                        drag_errors.push(format!(
                            "TopStrip(pos={init_pos}->{dragged_pos}, live_h={live_h}->{shrunk_h}, cap={top_init_cap}->{top_large_cap}->{shrunk_cap}, tiles={top_init_tiles}->{top_large_tiles}->{shrunk_tiles}, down=[{drag_down_info}], up=[{shrink_diag}])"
                        ));
                    }
                }
                Err(e) => drag_errors.push(format!("TopStrip(drag_down_err={e})")),
            }
        } else {
            drag_errors.push("TopStrip(missing_stage_strip_paned)".into());
        }

        // 3. Strip Right (SideBySide): real mouse drag divider LEFT -> enlarges right strip &
        //    reduces visible streams, then real mouse drag BACK RIGHT -> restores higher count.
        {
            let mut m = h.media.borrow_mut();
            m.layout_mode = LayoutMode::SideBySide;
            m.stage_page = 0;
            m.right_strip_width = crate::stage::DEFAULT_RIGHT_STRIP_WIDTH;
        }
        rebuild_stage(
            &h.stage_container,
            &h.video_picture,
            &h.local_preview_frame,
            &h.media,
            &h.layout_btn,
        );
        tick().await;
        let right_init_cap = h.media.borrow().last_stage_page_capacity;
        let right_init_tiles = count_video_tiles(h.stage_container.upcast_ref());
        if let Some(paned) = find_strip_paned(h.stage_container.upcast_ref()) {
            let total_w = paned.width();
            let init_pos = paned.position();
            let sep_w = find_paned_separator(&paned).map(|s| s.width()).unwrap_or(0);
            if sep_w < 6 {
                drag_errors.push(format!(
                    "StripRight(separator_too_thin: width={sep_w}px, expected >=6px)"
                ));
            }
            match interactive_mouse_drag_paned_segments(
                &h.window,
                &paned,
                &[(-105.0, 0.0, 280), (-105.0, 0.0, 0)],
            )
            .await
            {
                Ok(drag_left_info) => {
                    tick().await;
                    let dragged_pos = paned.position();
                    let live_w = h.media.borrow().right_strip_width;
                    wait_settle().await;
                    let right_large_cap = h.media.borrow().last_stage_page_capacity;
                    let right_large_tiles = count_video_tiles(h.stage_container.upcast_ref());
                    let (shrunk_w, shrunk_cap, shrunk_tiles, shrink_diag) = if let Some(paned2) =
                        find_strip_paned(h.stage_container.upcast_ref())
                    {
                        let p2_before = paned2.position();
                        match interactive_mouse_drag_paned(&h.window, &paned2, 205.0, 0.0).await {
                            Ok(info) => {
                                let p2_after = paned2.position();
                                wait_settle().await;
                                (
                                    h.media.borrow().right_strip_width,
                                    h.media.borrow().last_stage_page_capacity,
                                    count_video_tiles(h.stage_container.upcast_ref()),
                                    format!("p2={p2_before}->{p2_after} {info}"),
                                )
                            }
                            Err(e) => (
                                live_w,
                                right_large_cap,
                                right_large_tiles,
                                format!("err:{e}"),
                            ),
                        }
                    } else {
                        (
                            live_w,
                            right_large_cap,
                            right_large_tiles,
                            "missing_paned2".into(),
                        )
                    };
                    let right_shrunk_ok = shrunk_w < live_w - 80
                        && shrunk_cap > right_large_cap
                        && shrunk_tiles > right_large_tiles;
                    tracing::info!(
                        "R31.7 StripRight interactive drag: sep_w={sep_w} pos={init_pos}->{dragged_pos} w={live_w}->{shrunk_w} cap={right_init_cap}->{right_large_cap}->{shrunk_cap} tiles={right_init_tiles}->{right_large_tiles}->{shrunk_tiles} left=[{drag_left_info}] right=[{shrink_diag}]"
                    );
                    if live_w < 370
                        || right_large_cap >= right_init_cap
                        || right_large_tiles >= right_init_tiles
                        || !right_shrunk_ok
                    {
                        drag_errors.push(format!(
                            "StripRight(total_w={total_w}, pos={init_pos}->{dragged_pos}, live_w={live_w}->{shrunk_w}, cap={right_init_cap}->{right_large_cap}->{shrunk_cap}, tiles={right_init_tiles}->{right_large_tiles}->{shrunk_tiles}, left=[{drag_left_info}], right=[{shrink_diag}])"
                        ));
                    }
                }
                Err(e) => drag_errors.push(format!("StripRight(drag_left_err={e})")),
            }
        } else {
            drag_errors.push("StripRight(missing_stage_strip_paned)".into());
        }

        // Cleanup R31.7 state
        {
            let mut m = h.media.borrow_mut();
            m.remote_tiles.clear();
            m.pinned_ssrcs.clear();
            m.stage_page = 0;
            m.layout_mode = LayoutMode::Gallery;
            m.horizontal_strip_height = crate::stage::DEFAULT_HORIZONTAL_STRIP_HEIGHT;
            m.right_strip_width = crate::stage::DEFAULT_RIGHT_STRIP_WIDTH;
        }
        h.leave_btn.emit_clicked();
        tick().await;

        if !drag_errors.is_empty() {
            failures.push(format!(
                "R31.7: Draggable strip resize failed: {drag_errors:?}"
            ));
        }
    }

    // R31.8: Opening the Chat sidebar drawer must keep a compact proportion (~340px) relative to
    // the stage instead of inheriting a stale fixed pixel split that makes Chat huge.
    if should_run("R31.8") {
        *ran_cases += 1;
        h.window.present();
        h.stack.set_visible_child_name("meeting");
        h.show_sidebar_check.set_active(false);
        tick().await;
        h.sidebar_dock_btn.emit_clicked();
        glib::timeout_future(std::time::Duration::from_millis(80)).await;
        tick().await;
        let sb_w = h.sidebar.width();
        let stage_w = h.stage_container.width();
        let win_w = h.window.width();
        if !h.sidebar.is_visible() || sb_w <= 0 || sb_w > 420 || stage_w < sb_w * 2 {
            failures.push(format!(
                "R31.8: Chat sidebar opened too large relative to stage (win_w={win_w}, stage_w={stage_w}, sidebar_w={sb_w})"
            ));
        }
        h.show_sidebar_check.set_active(false);
        tick().await;
    }
}
