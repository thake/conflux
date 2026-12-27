#[allow(unused_imports)]
use crate::i18n::tr;
use crate::state::{LayoutMode, MediaState, RemoteTileData};
#[allow(unused_imports)]
use crate::theme::{avatar_color_class, initials_for};
#[allow(unused_imports)]
use gtk4::gdk;
#[allow(unused_imports)]
use gtk4::glib;
use gtk4::prelude::*;
#[allow(unused_imports)]
use gtk4::{
    Box as GtkBox, Button, CheckButton, ContentFit, EventControllerMotion, EventControllerScroll,
    EventControllerScrollFlags, GestureClick, GestureZoom, Grid, Label, MenuButton, Orientation,
    Overflow, Overlay, Paned, Picture, ScrolledWindow, Window,
};
use std::cell::RefCell;
use std::rc::Rc;

mod cards;
mod viewport;

pub(crate) use cards::{detach_picture, sync_popout_window};
use cards::{
    make_avatar_tile, make_compact_audio_chip, make_hand_badge, make_screen_card, position_self_pip,
};
#[allow(unused_imports)]
pub(crate) use viewport::{compute_remote_tile_viewports, sync_remote_video_viewports};

pub(crate) fn rebuild_stage(
    stage_container: &GtkBox,
    screen_picture: &Picture,
    local_preview_frame: &Overlay,
    media: &Rc<RefCell<MediaState>>,
    layout_btn: &MenuButton,
) {
    let (mode, pinned, rdp_inline, tiles, audio_only_names, active_speaker, raised_names) = {
        let m = media.borrow();
        let rdp_inline = m.rdp_active
            && m.popout_window.is_none()
            && !(m.stage_is_whiteboard && m.hide_whiteboard);
        let audio_only: Vec<String> = if m.hide_non_video {
            Vec::new()
        } else {
            m.roster_participants
                .iter()
                .filter(|(_, name)| {
                    !m.remote_tiles
                        .iter()
                        .any(|t| t.label.eq_ignore_ascii_case(name))
                })
                .map(|(_, name)| name.clone())
                .collect()
        };
        let raised_names = m.raised_hand_display_names();
        (
            m.layout_mode,
            m.pinned_ssrcs.clone(),
            rdp_inline,
            m.remote_tiles.clone(),
            audio_only,
            m.active_speaker_name.clone(),
            raised_names,
        )
    };
    let is_speaking_name = |name: &str| -> bool {
        active_speaker
            .as_deref()
            .is_some_and(|s| s.eq_ignore_ascii_case(name))
    };
    let is_hand_raised_name =
        |name: &str| -> bool { raised_names.iter().any(|n| n.eq_ignore_ascii_case(name)) };

    // Only detach screen_picture if it is not currently hosted in the pop-out window
    if rdp_inline || media.borrow().popout_window.is_none() {
        detach_picture(screen_picture);
    }
    while let Some(child) = stage_container.first_child() {
        stage_container.remove(&child);
    }

    layout_btn.set_label(&mode.label());

    let make_tile = |t: &RemoteTileData,
                     is_pinned: bool,
                     strip_size: Option<(i32, i32)>|
     -> Overlay {
        let is_speaking = is_speaking_name(&t.label);
        let pic = Picture::builder()
            .paintable(&t.paintable)
            .hexpand(true)
            .vexpand(true)
            .can_shrink(true)
            .content_fit(ContentFit::Contain)
            .build();
        let pill_margin = if strip_size.is_some() { 4 } else { 6 };
        let pill = Label::builder()
            .label(&t.label)
            .halign(gtk4::Align::Start)
            .valign(gtk4::Align::End)
            .margin_start(pill_margin)
            .margin_bottom(pill_margin)
            .css_classes(["name-pill"])
            .build();
        let pin_badge = Label::builder()
            .label(if is_pinned { "Pinned" } else { "Pin" })
            .halign(gtk4::Align::End)
            .valign(gtk4::Align::Start)
            .margin_end(10)
            .margin_top(10)
            .visible(is_pinned)
            .css_classes(if is_pinned {
                &["pin-badge", "pin-badge-active"][..]
            } else {
                &["pin-badge"][..]
            })
            .build();

        let mut tile_classes = vec!["video-tile"];
        if is_speaking {
            tile_classes.push("video-tile-speaking");
        } else if is_pinned {
            tile_classes.push("video-tile-pinned");
        }
        let card = Overlay::builder()
            .hexpand(strip_size.is_none())
            .vexpand(strip_size.is_none())
            .overflow(Overflow::Hidden)
            .tooltip_text(if is_pinned {
                "Click to unpin"
            } else {
                "Click to pin to spotlight"
            })
            .css_classes(tile_classes)
            .build();
        if let Some((w, h)) = strip_size {
            card.set_width_request(w);
            card.set_height_request(h);
        }
        card.set_child(Some(&pic));
        card.add_overlay(&pill);
        card.set_measure_overlay(&pill, false);
        card.add_overlay(&pin_badge);
        card.set_measure_overlay(&pin_badge, false);
        if !crate::state::is_screen_share_tile(t.ssrc, &t.label) && is_hand_raised_name(&t.label) {
            let hand = make_hand_badge();
            card.add_overlay(&hand);
            card.set_measure_overlay(&hand, false);
        }

        // Reveal subtle "Pin" badge on pointer hover
        if !is_pinned {
            let motion = EventControllerMotion::new();
            let badge_enter = pin_badge.clone();
            motion.connect_enter(move |_, _, _| badge_enter.set_visible(true));
            let badge_leave = pin_badge.clone();
            motion.connect_leave(move |_| badge_leave.set_visible(false));
            card.add_controller(motion);
        }

        // Click any participant tile to toggle multi-pin (up to 4 pinned spotlight tiles)
        let click = GestureClick::new();
        let ssrc = t.ssrc;
        let media = Rc::clone(media);
        let stage_c = stage_container.clone();
        let screen_p = screen_picture.clone();
        let pip_c = local_preview_frame.clone();
        let layout_b = layout_btn.clone();
        click.connect_released(move |_, _, _, _| {
            {
                let mut m = media.borrow_mut();
                if let Some(pos) = m.pinned_ssrcs.iter().position(|&s| s == ssrc) {
                    m.pinned_ssrcs.remove(pos);
                } else {
                    if m.pinned_ssrcs.len() >= 4 {
                        m.pinned_ssrcs.remove(0);
                    }
                    m.pinned_ssrcs.push(ssrc);
                    if m.layout_mode == LayoutMode::Gallery {
                        m.layout_mode = LayoutMode::Speaker;
                    }
                }
            }
            rebuild_stage(&stage_c, &screen_p, &pip_c, &media, &layout_b);
        });
        card.add_controller(click);
        card
    };

    let empty_placeholder = || {
        Label::builder()
            .label("Waiting for participant video...")
            .hexpand(true)
            .vexpand(true)
            .halign(gtk4::Align::Center)
            .valign(gtk4::Align::Center)
            .css_classes(["stage-placeholder"])
            .build()
    };

    // Build main stage widget (either Shared Screen, 1-4 Multi-Pinned tiles, or first active tile)
    // and return the remaining tiles for the filmstrip.
    let build_spotlight =
        |tiles: &[RemoteTileData]| -> Option<(gtk4::Widget, Vec<RemoteTileData>)> {
            let pinned_tiles: Vec<RemoteTileData> = pinned
                .iter()
                .filter_map(|&ssrc| tiles.iter().find(|t| t.ssrc == ssrc).cloned())
                .collect();

            if rdp_inline && pinned_tiles.is_empty() {
                let stage_label = if media.borrow().stage_is_whiteboard {
                    "Whiteboard"
                } else {
                    "Shared Screen"
                };
                return Some((
                    make_screen_card(
                        screen_picture,
                        stage_label,
                        stage_container,
                        local_preview_frame,
                        media,
                        layout_btn,
                    )
                    .upcast(),
                    tiles.to_vec(),
                ));
            }

            if !pinned_tiles.is_empty() {
                let strip: Vec<RemoteTileData> = tiles
                    .iter()
                    .filter(|t| !pinned.contains(&t.ssrc))
                    .cloned()
                    .collect();
                if !rdp_inline && pinned_tiles.len() == 1 {
                    let main = &pinned_tiles[0];
                    return Some((make_tile(main, true, None).upcast(), strip));
                }
                let multi_box = GtkBox::builder()
                    .orientation(Orientation::Horizontal)
                    .spacing(10)
                    .homogeneous(true)
                    .hexpand(true)
                    .vexpand(true)
                    .build();
                if rdp_inline {
                    let stage_label = if media.borrow().stage_is_whiteboard {
                        "Whiteboard"
                    } else {
                        "Shared Screen"
                    };
                    multi_box.append(&make_screen_card(
                        screen_picture,
                        stage_label,
                        stage_container,
                        local_preview_frame,
                        media,
                        layout_btn,
                    ));
                }
                for pt in &pinned_tiles {
                    multi_box.append(&make_tile(pt, true, None));
                }
                return Some((multi_box.upcast(), strip));
            }

            if !tiles.is_empty() {
                let spot_idx = tiles
                    .iter()
                    .position(|t| crate::state::is_screen_share_tile(t.ssrc, &t.label))
                    .or_else(|| tiles.iter().position(|t| is_speaking_name(&t.label)))
                    .unwrap_or(0);
                let spot = &tiles[spot_idx];
                let strip: Vec<RemoteTileData> = tiles
                    .iter()
                    .enumerate()
                    .filter(|&(i, _)| i != spot_idx)
                    .map(|(_, t)| t.clone())
                    .collect();
                return Some((make_tile(spot, false, None).upcast(), strip));
            }
            None
        };

    let build_horizontal_strip = |strip_tiles: &[RemoteTileData],
                                  avatars: &[String]|
     -> Option<ScrolledWindow> {
        if strip_tiles.is_empty() && avatars.is_empty() {
            return None;
        }
        const MAX_STRIP_AVATARS: usize = 6;
        let has_video_tiles = !strip_tiles.is_empty();
        let strip = GtkBox::builder()
            .orientation(Orientation::Horizontal)
            .spacing(10)
            .valign(gtk4::Align::Center)
            .height_request(if has_video_tiles { 118 } else { 44 })
            .build();
        for t in strip_tiles {
            strip.append(&make_tile(t, pinned.contains(&t.ssrc), Some((196, 114))));
        }
        if has_video_tiles && !avatars.is_empty() {
            // Pack audio-only chips 2-per-column vertically so they fit inside the video
            // thumbnail height with zero wasted vertical space and half the width.
            let mut chip_widgets: Vec<gtk4::Widget> = avatars
                .iter()
                .take(MAX_STRIP_AVATARS)
                .map(|name| {
                    make_compact_audio_chip(name, is_speaking_name(name), is_hand_raised_name(name))
                        .upcast()
                })
                .collect();
            if avatars.len() > MAX_STRIP_AVATARS {
                let extra = avatars.len() - MAX_STRIP_AVATARS;
                chip_widgets.push(
                    Label::builder()
                        .label(format!("+{extra} others"))
                        .css_classes(["audio-chip", "audio-chip-name"])
                        .build()
                        .upcast(),
                );
            }
            for pair in chip_widgets.chunks(2) {
                let col = GtkBox::builder()
                    .orientation(Orientation::Vertical)
                    .spacing(6)
                    .valign(gtk4::Align::Center)
                    .build();
                for w in pair {
                    col.append(w);
                }
                strip.append(&col);
            }
        } else {
            for name in avatars.iter().take(MAX_STRIP_AVATARS) {
                let chip = make_compact_audio_chip(
                    name,
                    is_speaking_name(name),
                    is_hand_raised_name(name),
                );
                chip.set_hexpand(false);
                chip.set_vexpand(false);
                strip.append(&chip);
            }
            if avatars.len() > MAX_STRIP_AVATARS {
                let extra = avatars.len() - MAX_STRIP_AVATARS;
                strip.append(
                    &Label::builder()
                        .label(format!("+{extra} others"))
                        .css_classes(["audio-chip", "audio-chip-name"])
                        .build(),
                );
            }
        }
        Some(
            ScrolledWindow::builder()
                .hexpand(true)
                .vexpand(false)
                .hscrollbar_policy(gtk4::PolicyType::Automatic)
                .vscrollbar_policy(gtk4::PolicyType::Never)
                .height_request(if has_video_tiles { 124 } else { 48 })
                .child(&strip)
                .build(),
        )
    };

    let has_anything = rdp_inline || !tiles.is_empty() || !audio_only_names.is_empty();

    match mode {
        LayoutMode::Gallery => {
            position_self_pip(local_preview_frame, mode, false);
            if !has_anything {
                stage_container.append(&empty_placeholder());
            } else {
                let mut video_items: Vec<gtk4::Widget> = Vec::new();
                if rdp_inline {
                    let stage_label = if media.borrow().stage_is_whiteboard {
                        "Whiteboard"
                    } else {
                        "Shared Screen"
                    };
                    video_items.push(
                        make_screen_card(
                            screen_picture,
                            stage_label,
                            stage_container,
                            local_preview_frame,
                            media,
                            layout_btn,
                        )
                        .upcast(),
                    );
                }
                for t in &tiles {
                    video_items.push(make_tile(t, pinned.contains(&t.ssrc), None).upcast());
                }

                // If nobody has video on, render full avatar tiles (capped so large audio-only rosters
                // never spawn hundreds of GTK widgets); otherwise give video tiles the entire primary
                // grid and place camera-off attendees in a compact bottom chip row.
                if video_items.is_empty() {
                    const MAX_GALLERY_AVATARS: usize = 16;
                    let mut items: Vec<gtk4::Widget> = if audio_only_names.len()
                        > MAX_GALLERY_AVATARS
                    {
                        let mut v: Vec<gtk4::Widget> = audio_only_names
                            .iter()
                            .take(MAX_GALLERY_AVATARS - 1)
                            .map(|name| {
                                make_avatar_tile(
                                    name,
                                    is_speaking_name(name),
                                    is_hand_raised_name(name),
                                )
                                .upcast()
                            })
                            .collect();
                        let overflow = audio_only_names.len() - (MAX_GALLERY_AVATARS - 1);
                        v.push(
                            make_avatar_tile(&format!("+{overflow} others"), false, false).upcast(),
                        );
                        v
                    } else {
                        audio_only_names
                            .iter()
                            .map(|name| {
                                make_avatar_tile(
                                    name,
                                    is_speaking_name(name),
                                    is_hand_raised_name(name),
                                )
                                .upcast()
                            })
                            .collect()
                    };
                    if items.is_empty() {
                        items.push(
                            make_avatar_tile("Waiting for participants", false, false).upcast(),
                        );
                    }
                    let cols: i32 = match items.len() {
                        0 | 1 => 1,
                        2..=4 => 2,
                        5..=9 => 3,
                        _ => 4,
                    };
                    let grid = Grid::builder()
                        .row_homogeneous(true)
                        .column_homogeneous(true)
                        .row_spacing(6)
                        .column_spacing(6)
                        .margin_top(6)
                        .margin_bottom(6)
                        .margin_start(6)
                        .margin_end(6)
                        .hexpand(true)
                        .vexpand(true)
                        .build();
                    for (idx, widget) in items.into_iter().enumerate() {
                        grid.attach(&widget, (idx as i32) % cols, (idx as i32) / cols, 1, 1);
                    }
                    stage_container.append(&grid);
                } else {
                    let vbox = GtkBox::builder()
                        .orientation(Orientation::Vertical)
                        .spacing(6)
                        .margin_top(6)
                        .margin_bottom(6)
                        .margin_start(6)
                        .margin_end(6)
                        .hexpand(true)
                        .vexpand(true)
                        .build();
                    let cols: i32 = match video_items.len() {
                        0 | 1 => 1,
                        2..=4 => 2,
                        _ => 3,
                    };
                    let grid = Grid::builder()
                        .row_homogeneous(true)
                        .column_homogeneous(true)
                        .row_spacing(6)
                        .column_spacing(6)
                        .hexpand(true)
                        .vexpand(true)
                        .build();
                    for (idx, widget) in video_items.into_iter().enumerate() {
                        grid.attach(&widget, (idx as i32) % cols, (idx as i32) / cols, 1, 1);
                    }
                    vbox.append(&grid);

                    if !audio_only_names.is_empty() {
                        const MAX_VISIBLE_CHIPS: usize = 5;
                        let chip_row = GtkBox::builder()
                            .orientation(Orientation::Horizontal)
                            .spacing(8)
                            .halign(gtk4::Align::Start)
                            .margin_bottom(52)
                            .build();
                        for name in audio_only_names.iter().take(MAX_VISIBLE_CHIPS) {
                            chip_row.append(&make_compact_audio_chip(
                                name,
                                is_speaking_name(name),
                                is_hand_raised_name(name),
                            ));
                        }
                        if audio_only_names.len() > MAX_VISIBLE_CHIPS {
                            let extra = audio_only_names.len() - MAX_VISIBLE_CHIPS;
                            let overflow = Label::builder()
                                .label(format!("+{extra} others"))
                                .css_classes(["audio-chip", "audio-chip-name"])
                                .build();
                            chip_row.append(&overflow);
                        }
                        let chip_scroll = ScrolledWindow::builder()
                            .hexpand(true)
                            .vexpand(false)
                            .hscrollbar_policy(gtk4::PolicyType::Automatic)
                            .vscrollbar_policy(gtk4::PolicyType::Never)
                            .child(&chip_row)
                            .build();
                        vbox.append(&chip_scroll);
                    }
                    stage_container.append(&vbox);
                }
            }
        }
        LayoutMode::Speaker => {
            if !has_anything {
                position_self_pip(local_preview_frame, mode, false);
                stage_container.append(&empty_placeholder());
            } else {
                let vbox = GtkBox::builder()
                    .orientation(Orientation::Vertical)
                    .spacing(6)
                    .margin_top(6)
                    .margin_bottom(6)
                    .margin_start(6)
                    .margin_end(6)
                    .hexpand(true)
                    .vexpand(true)
                    .build();
                let mut has_strip = false;
                if let Some((main_widget, strip_tiles)) = build_spotlight(&tiles) {
                    vbox.append(&main_widget);
                    if let Some(strip) = build_horizontal_strip(&strip_tiles, &audio_only_names) {
                        has_strip = true;
                        vbox.append(&strip);
                    }
                } else if !audio_only_names.is_empty() {
                    let spot_idx = audio_only_names
                        .iter()
                        .position(|n| is_speaking_name(n))
                        .unwrap_or(0);
                    let spot_name = &audio_only_names[spot_idx];
                    let rest: Vec<String> = audio_only_names
                        .iter()
                        .enumerate()
                        .filter(|&(i, _)| i != spot_idx)
                        .map(|(_, n)| n.clone())
                        .collect();
                    vbox.append(&make_avatar_tile(
                        spot_name,
                        is_speaking_name(spot_name),
                        is_hand_raised_name(spot_name),
                    ));
                    if let Some(strip) = build_horizontal_strip(&[], &rest) {
                        has_strip = true;
                        vbox.append(&strip);
                    }
                }
                if has_strip {
                    // Keep the bottom participant strip cleanly above the bottom-center floating dock
                    vbox.set_margin_bottom(72);
                }
                position_self_pip(local_preview_frame, mode, has_strip);
                stage_container.append(&vbox);
            }
        }
        LayoutMode::TopStrip => {
            position_self_pip(local_preview_frame, mode, false);
            if !has_anything {
                stage_container.append(&empty_placeholder());
            } else {
                let vbox = GtkBox::builder()
                    .orientation(Orientation::Vertical)
                    .spacing(6)
                    .margin_top(6)
                    .margin_bottom(6)
                    .margin_start(6)
                    .margin_end(6)
                    .hexpand(true)
                    .vexpand(true)
                    .build();
                if let Some((main_widget, strip_tiles)) = build_spotlight(&tiles) {
                    if let Some(strip) = build_horizontal_strip(&strip_tiles, &audio_only_names) {
                        vbox.append(&strip);
                    }
                    vbox.append(&main_widget);
                } else if !audio_only_names.is_empty() {
                    let spot_idx = audio_only_names
                        .iter()
                        .position(|n| is_speaking_name(n))
                        .unwrap_or(0);
                    let spot_name = &audio_only_names[spot_idx];
                    let rest: Vec<String> = audio_only_names
                        .iter()
                        .enumerate()
                        .filter(|&(i, _)| i != spot_idx)
                        .map(|(_, n)| n.clone())
                        .collect();
                    if let Some(strip) = build_horizontal_strip(&[], &rest) {
                        vbox.append(&strip);
                    }
                    vbox.append(&make_avatar_tile(
                        spot_name,
                        is_speaking_name(spot_name),
                        is_hand_raised_name(spot_name),
                    ));
                }
                stage_container.append(&vbox);
            }
        }
        LayoutMode::SideBySide => {
            if !has_anything {
                position_self_pip(local_preview_frame, mode, false);
                stage_container.append(&empty_placeholder());
            } else {
                let (main_widget, strip_tiles, remaining_avatars): (
                    gtk4::Widget,
                    Vec<RemoteTileData>,
                    Vec<String>,
                ) = if let Some((w, st)) = build_spotlight(&tiles) {
                    (w, st, audio_only_names)
                } else {
                    let spot_idx = audio_only_names
                        .iter()
                        .position(|n| is_speaking_name(n))
                        .unwrap_or(0);
                    let first = audio_only_names
                        .get(spot_idx)
                        .cloned()
                        .unwrap_or_else(|| "Participant".into());
                    let rest: Vec<String> = audio_only_names
                        .iter()
                        .enumerate()
                        .filter(|&(i, _)| i != spot_idx)
                        .map(|(_, n)| n.clone())
                        .collect();
                    (
                        make_avatar_tile(
                            &first,
                            is_speaking_name(&first),
                            is_hand_raised_name(&first),
                        )
                        .upcast(),
                        Vec::new(),
                        rest,
                    )
                };

                if strip_tiles.is_empty() && remaining_avatars.is_empty() {
                    position_self_pip(local_preview_frame, mode, false);
                    main_widget.set_margin_top(6);
                    main_widget.set_margin_bottom(6);
                    main_widget.set_margin_start(6);
                    main_widget.set_margin_end(6);
                    stage_container.append(&main_widget);
                } else {
                    position_self_pip(local_preview_frame, mode, true);

                    let strip = GtkBox::builder()
                        .orientation(Orientation::Vertical)
                        .spacing(6)
                        .margin_start(4)
                        .build();
                    for t in &strip_tiles {
                        strip.append(&make_tile(t, pinned.contains(&t.ssrc), Some((196, 118))));
                    }
                    const MAX_SIDEBYSIDE_AVATARS: usize = 12;
                    let show_count = if remaining_avatars.len() > MAX_SIDEBYSIDE_AVATARS {
                        MAX_SIDEBYSIDE_AVATARS - 1
                    } else {
                        remaining_avatars.len()
                    };
                    for name in remaining_avatars.iter().take(show_count) {
                        let chip = make_compact_audio_chip(
                            name,
                            is_speaking_name(name),
                            is_hand_raised_name(name),
                        );
                        chip.set_vexpand(false);
                        strip.append(&chip);
                    }
                    if remaining_avatars.len() > MAX_SIDEBYSIDE_AVATARS {
                        let overflow = remaining_avatars.len() - show_count;
                        let more = Label::builder()
                            .label(format!("+{overflow} more"))
                            .css_classes(["dim-label", "chat-time"])
                            .margin_top(2)
                            .margin_bottom(2)
                            .build();
                        strip.append(&more);
                    }
                    let scroll = ScrolledWindow::builder()
                        .hexpand(false)
                        .vexpand(true)
                        .width_request(214)
                        .child(&strip)
                        .build();

                    let split = Paned::builder()
                        .orientation(Orientation::Horizontal)
                        .hexpand(true)
                        .vexpand(true)
                        .wide_handle(true)
                        .resize_start_child(true)
                        .resize_end_child(false)
                        .shrink_start_child(true)
                        .shrink_end_child(true)
                        .margin_top(6)
                        .margin_bottom(6)
                        .margin_start(6)
                        .margin_end(6)
                        .start_child(&main_widget)
                        .end_child(&scroll)
                        .build();
                    stage_container.append(&split);
                }
            }
        }
        LayoutMode::Focus => {
            position_self_pip(local_preview_frame, mode, false);
            if let Some((main_widget, _)) = build_spotlight(&tiles) {
                main_widget.set_margin_top(6);
                main_widget.set_margin_bottom(6);
                main_widget.set_margin_start(6);
                main_widget.set_margin_end(6);
                stage_container.append(&main_widget);
            } else if !audio_only_names.is_empty() {
                let spot_idx = audio_only_names
                    .iter()
                    .position(|n| is_speaking_name(n))
                    .unwrap_or(0);
                let spot_name = &audio_only_names[spot_idx];
                let av = make_avatar_tile(
                    spot_name,
                    is_speaking_name(spot_name),
                    is_hand_raised_name(spot_name),
                );
                av.set_margin_top(6);
                av.set_margin_bottom(6);
                av.set_margin_start(6);
                av.set_margin_end(6);
                stage_container.append(&av);
            } else {
                stage_container.append(&empty_placeholder());
            }
        }
    }
    crate::presenter_window::refresh_presenter_window(media);
    sync_remote_video_viewports(stage_container, media);
}
