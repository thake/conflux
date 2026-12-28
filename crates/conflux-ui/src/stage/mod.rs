use crate::state::{LayoutMode, MediaState, RemoteTileData};
use gtk4::prelude::*;
use gtk4::{
    Box as GtkBox, ContentFit, EventControllerMotion, GestureClick, Grid, Label, MenuButton,
    Orientation, Overflow, Overlay, Paned, Picture, ScrolledWindow,
};
use std::cell::RefCell;
use std::rc::Rc;

mod cards;
mod layout;
mod paging;
mod viewport;

pub(crate) use cards::{detach_picture, make_status_badges, sync_popout_window};
use cards::{make_avatar_tile, make_compact_audio_chip, make_screen_card, position_self_pip};
use layout::{StageTileInput, compute_stage_plan_for_size};
pub(crate) use paging::page_size_for_mode_and_size;
use paging::{GALLERY_AVATAR_PAGE_SIZE, build_pager_bar, page_range};
pub(crate) use viewport::sync_remote_video_viewports;

pub(crate) fn rebuild_stage(
    stage_container: &GtkBox,
    screen_picture: &Picture,
    local_preview_frame: &Overlay,
    media: &Rc<RefCell<MediaState>>,
    layout_btn: &MenuButton,
) {
    let (
        mode,
        pinned,
        rdp_inline,
        stage_is_whiteboard,
        tiles,
        audio_only_names,
        active_speaker,
        raised_names,
        active_reactions,
        stage_page,
        popout_open,
        max_videos_per_page,
    ) = {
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
        let active_reactions = m.active_reaction_map();
        (
            m.layout_mode,
            m.pinned_ssrcs.clone(),
            rdp_inline,
            m.stage_is_whiteboard,
            m.remote_tiles.clone(),
            audio_only,
            m.active_speaker_name.clone(),
            raised_names,
            active_reactions,
            m.stage_page,
            m.popout_window.is_some(),
            m.settings.max_videos_per_page as usize,
        )
    };
    let is_speaking_name = |name: &str| -> bool {
        active_speaker
            .as_deref()
            .is_some_and(|s| s.eq_ignore_ascii_case(name))
    };
    let is_hand_raised_name =
        |name: &str| -> bool { raised_names.iter().any(|n| n.eq_ignore_ascii_case(name)) };
    let reaction_for_name = |name: &str| -> Option<&str> {
        active_reactions
            .get(&name.trim().to_ascii_lowercase())
            .map(String::as_str)
    };

    // Single pure layout + pagination plan shared with `stage/viewport.rs`.
    let tile_inputs: Vec<StageTileInput> = tiles
        .iter()
        .map(|t| StageTileInput {
            ssrc: t.ssrc,
            is_screenshare: crate::state::is_screen_share_tile(t.ssrc, &t.label),
            is_speaking: is_speaking_name(&t.label),
        })
        .collect();
    let stage_w = stage_container.width().max(0) as u32;
    let stage_h = stage_container.height().max(0) as u32;
    let strip_cap = paging::page_size_for_mode_and_size(
        mode,
        rdp_inline,
        stage_w,
        stage_h,
        max_videos_per_page,
    );
    let plan = compute_stage_plan_for_size(
        mode,
        rdp_inline,
        &pinned,
        stage_page,
        &tile_inputs,
        audio_only_names.len(),
        stage_w,
        stage_h,
        max_videos_per_page,
    );
    {
        let mut m = media.borrow_mut();
        m.last_stage_page_capacity = strip_cap;
        if stage_page != plan.clamped_page {
            m.stage_page = plan.clamped_page;
        }
    }

    if rdp_inline || !popout_open {
        detach_picture(screen_picture);
    }
    while let Some(child) = stage_container.first_child() {
        stage_container.remove(&child);
    }

    layout_btn.set_label(&mode.label());

    let make_pager = |compact: bool| -> Option<GtkBox> {
        let media_w = Rc::downgrade(media);
        let stage_w = stage_container.downgrade();
        let screen_w = screen_picture.downgrade();
        let pip_w = local_preview_frame.downgrade();
        let layout_w = layout_btn.downgrade();
        build_pager_bar(plan.clamped_page, plan.total_pages, compact, move |next| {
            let (Some(media_c), Some(stage_c), Some(screen_p), Some(pip_c), Some(layout_b)) = (
                media_w.upgrade(),
                stage_w.upgrade(),
                screen_w.upgrade(),
                pip_w.upgrade(),
                layout_w.upgrade(),
            ) else {
                return;
            };
            media_c.borrow_mut().stage_page = next;
            rebuild_stage(&stage_c, &screen_p, &pip_c, &media_c, &layout_b);
        })
    };

    let make_tile =
        |t: &RemoteTileData, is_pinned: bool, strip_size: Option<(i32, i32)>| -> Overlay {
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
                .valign(gtk4::Align::End)
                .margin_end(pill_margin)
                .margin_bottom(pill_margin)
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
            if !crate::state::is_screen_share_tile(t.ssrc, &t.label)
                && let Some(badges) = make_status_badges(
                    is_hand_raised_name(&t.label),
                    reaction_for_name(&t.label),
                    strip_size.is_none(),
                )
            {
                card.add_overlay(&badges);
                card.set_measure_overlay(&badges, false);
            }

            if !is_pinned {
                let motion = EventControllerMotion::new();
                let badge_enter = pin_badge.clone();
                motion.connect_enter(move |_, _, _| badge_enter.set_visible(true));
                let badge_leave = pin_badge.clone();
                motion.connect_leave(move |_| badge_leave.set_visible(false));
                card.add_controller(motion);
            }

            let click = GestureClick::new();
            let ssrc = t.ssrc;
            let media_w = Rc::downgrade(media);
            let stage_w = stage_container.downgrade();
            let screen_w = screen_picture.downgrade();
            let pip_w = local_preview_frame.downgrade();
            let layout_w = layout_btn.downgrade();
            click.connect_released(move |_, _, _, _| {
                let (Some(media), Some(stage_c), Some(screen_p), Some(pip_c), Some(layout_b)) = (
                    media_w.upgrade(),
                    stage_w.upgrade(),
                    screen_w.upgrade(),
                    pip_w.upgrade(),
                    layout_w.upgrade(),
                ) else {
                    return;
                };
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
                            m.stage_page = 0;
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

    let make_stage_screen_card = || {
        let stage_label = if stage_is_whiteboard {
            "Whiteboard"
        } else {
            "Shared Screen"
        };
        make_screen_card(
            screen_picture,
            stage_label,
            stage_container,
            local_preview_frame,
            media,
            layout_btn,
        )
    };

    // Build primary spotlight widget directly from `plan.spotlight_indices` without cloning tiles.
    let build_spotlight_widget = || -> Option<gtk4::Widget> {
        let spot_count = plan.spotlight_indices.len();
        if rdp_inline && spot_count == 0 {
            return Some(make_stage_screen_card().upcast());
        }
        if !rdp_inline && spot_count == 1 {
            let t = &tiles[plan.spotlight_indices[0]];
            return Some(make_tile(t, pinned.contains(&t.ssrc), None).upcast());
        }
        if spot_count > 0 {
            let mut spot_items: Vec<gtk4::Widget> =
                Vec::with_capacity(spot_count + usize::from(rdp_inline));
            if rdp_inline {
                spot_items.push(make_stage_screen_card().upcast());
            }
            for &idx in &plan.spotlight_indices {
                let t = &tiles[idx];
                spot_items.push(make_tile(t, pinned.contains(&t.ssrc), None).upcast());
            }
            let cols = paging::gallery_grid_columns(spot_items.len()) as i32;
            return Some(build_uniform_grid(spot_items, cols).upcast());
        }
        None
    };

    let build_horizontal_strip =
        |strip_tile_indices: &[usize], avatars: &[String]| -> Option<GtkBox> {
            if strip_tile_indices.is_empty() && avatars.is_empty() {
                return None;
            }
            const MAX_STRIP_AVATARS: usize = 6;
            let has_video_tiles = !strip_tile_indices.is_empty();
            let strip = GtkBox::builder()
                .orientation(Orientation::Horizontal)
                .spacing(10)
                .valign(gtk4::Align::Center)
                .height_request(if has_video_tiles { 118 } else { 44 })
                .build();
            for &idx in strip_tile_indices {
                let t = &tiles[idx];
                strip.append(&make_tile(t, pinned.contains(&t.ssrc), Some((196, 114))));
            }
            if has_video_tiles && !avatars.is_empty() {
                let mut chip_widgets: Vec<gtk4::Widget> = avatars
                    .iter()
                    .take(MAX_STRIP_AVATARS)
                    .map(|name| {
                        make_compact_audio_chip(
                            name,
                            is_speaking_name(name),
                            is_hand_raised_name(name),
                            reaction_for_name(name),
                        )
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
                        reaction_for_name(name),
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
            let scroller = ScrolledWindow::builder()
                .hexpand(true)
                .vexpand(false)
                .hscrollbar_policy(gtk4::PolicyType::Automatic)
                .vscrollbar_policy(gtk4::PolicyType::Never)
                .height_request(if has_video_tiles { 124 } else { 48 })
                .child(&strip)
                .build();
            let row = GtkBox::builder()
                .orientation(Orientation::Horizontal)
                .spacing(8)
                .hexpand(true)
                .vexpand(false)
                .valign(gtk4::Align::Center)
                .build();
            row.append(&scroller);
            if has_video_tiles && let Some(pager) = make_pager(true) {
                row.append(&pager);
            }
            Some(row)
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
                    video_items.push(make_stage_screen_card().upcast());
                }
                for &idx in &plan.visible_gallery_indices {
                    let t = &tiles[idx];
                    video_items.push(make_tile(t, pinned.contains(&t.ssrc), None).upcast());
                }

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

                if video_items.is_empty() {
                    let av_range = page_range(
                        plan.clamped_page,
                        audio_only_names.len(),
                        GALLERY_AVATAR_PAGE_SIZE,
                    );
                    let mut items: Vec<gtk4::Widget> = audio_only_names[av_range]
                        .iter()
                        .map(|name| {
                            make_avatar_tile(
                                name,
                                is_speaking_name(name),
                                is_hand_raised_name(name),
                                reaction_for_name(name),
                            )
                            .upcast()
                        })
                        .collect();
                    if items.is_empty() {
                        items.push(
                            make_avatar_tile("Waiting for participants", false, false, None)
                                .upcast(),
                        );
                    }
                    let cols: i32 = match items.len() {
                        0 | 1 => 1,
                        2..=4 => 2,
                        5..=9 => 3,
                        _ => 4,
                    };
                    vbox.append(&build_uniform_grid(items, cols));
                    if let Some(pager) = make_pager(false) {
                        pager.set_margin_bottom(66);
                        vbox.append(&pager);
                    }
                } else {
                    let cols = paging::gallery_grid_columns(video_items.len()) as i32;
                    vbox.append(&build_uniform_grid(video_items, cols));
                    let has_pager = plan.total_pages > 1;
                    if let Some(pager) = make_pager(false) {
                        if audio_only_names.is_empty() {
                            pager.set_margin_bottom(66);
                        }
                        vbox.append(&pager);
                    }
                    if !audio_only_names.is_empty() {
                        const MAX_VISIBLE_CHIPS: usize = 5;
                        let chip_row = GtkBox::builder()
                            .orientation(Orientation::Horizontal)
                            .spacing(8)
                            .halign(gtk4::Align::Start)
                            .margin_bottom(if has_pager { 66 } else { 52 })
                            .build();
                        for name in audio_only_names.iter().take(MAX_VISIBLE_CHIPS) {
                            chip_row.append(&make_compact_audio_chip(
                                name,
                                is_speaking_name(name),
                                is_hand_raised_name(name),
                                reaction_for_name(name),
                            ));
                        }
                        if audio_only_names.len() > MAX_VISIBLE_CHIPS {
                            let extra = audio_only_names.len() - MAX_VISIBLE_CHIPS;
                            chip_row.append(
                                &Label::builder()
                                    .label(format!("+{extra} others"))
                                    .css_classes(["audio-chip", "audio-chip-name"])
                                    .build(),
                            );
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
                }
                stage_container.append(&vbox);
            }
        }
        LayoutMode::Speaker | LayoutMode::TopStrip => {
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
                let (main_widget, strip_opt): (Option<gtk4::Widget>, Option<GtkBox>) =
                    if let Some(w) = build_spotlight_widget() {
                        (
                            Some(w),
                            build_horizontal_strip(&plan.visible_strip_indices, &audio_only_names),
                        )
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
                        (
                            Some(
                                make_avatar_tile(
                                    spot_name,
                                    is_speaking_name(spot_name),
                                    is_hand_raised_name(spot_name),
                                    reaction_for_name(spot_name),
                                )
                                .upcast(),
                            ),
                            build_horizontal_strip(&[], &rest),
                        )
                    } else {
                        (None, None)
                    };
                let has_strip = strip_opt.is_some();
                if mode == LayoutMode::TopStrip {
                    if let Some(strip) = strip_opt {
                        vbox.append(&strip);
                    }
                    if let Some(w) = main_widget {
                        vbox.append(&w);
                    }
                    position_self_pip(local_preview_frame, mode, false);
                } else {
                    if let Some(w) = main_widget {
                        vbox.append(&w);
                    }
                    if let Some(strip) = strip_opt {
                        vbox.append(&strip);
                    }
                    if has_strip {
                        vbox.set_margin_bottom(72);
                    }
                    position_self_pip(local_preview_frame, mode, has_strip);
                }
                stage_container.append(&vbox);
            }
        }
        LayoutMode::SideBySide => {
            if !has_anything {
                position_self_pip(local_preview_frame, mode, false);
                stage_container.append(&empty_placeholder());
            } else {
                let (main_widget, has_video_strip, remaining_avatars): (
                    gtk4::Widget,
                    bool,
                    Vec<String>,
                ) = if let Some(w) = build_spotlight_widget() {
                    (w, !plan.visible_strip_indices.is_empty(), audio_only_names)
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
                            reaction_for_name(&first),
                        )
                        .upcast(),
                        false,
                        rest,
                    )
                };

                if !has_video_strip && remaining_avatars.is_empty() {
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
                    for &idx in &plan.visible_strip_indices {
                        let t = &tiles[idx];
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
                            reaction_for_name(name),
                        );
                        chip.set_vexpand(false);
                        strip.append(&chip);
                    }
                    if remaining_avatars.len() > MAX_SIDEBYSIDE_AVATARS {
                        let overflow = remaining_avatars.len() - show_count;
                        strip.append(
                            &Label::builder()
                                .label(format!("+{overflow} more"))
                                .css_classes(["dim-label", "chat-time"])
                                .margin_top(2)
                                .margin_bottom(2)
                                .build(),
                        );
                    }
                    let scroll = ScrolledWindow::builder()
                        .hexpand(false)
                        .vexpand(true)
                        .width_request(214)
                        .child(&strip)
                        .build();
                    let side_col = GtkBox::builder()
                        .orientation(Orientation::Vertical)
                        .spacing(6)
                        .hexpand(false)
                        .vexpand(true)
                        .width_request(214)
                        .build();
                    side_col.append(&scroll);
                    if let Some(pager) = make_pager(true) {
                        side_col.append(&pager);
                    }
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
                        .end_child(&side_col)
                        .build();
                    stage_container.append(&split);
                }
            }
        }
        LayoutMode::Focus => {
            position_self_pip(local_preview_frame, mode, false);
            if let Some(main_widget) = build_spotlight_widget() {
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
                vbox.append(&main_widget);
                if let Some(pager) = make_pager(false) {
                    pager.set_margin_bottom(66);
                    vbox.append(&pager);
                }
                stage_container.append(&vbox);
            } else if !audio_only_names.is_empty() {
                let spot_idx = audio_only_names
                    .iter()
                    .position(|n| is_speaking_name(n))
                    .unwrap_or(0);
                let mut ordered_av = Vec::with_capacity(audio_only_names.len());
                ordered_av.push(spot_idx);
                for i in 0..audio_only_names.len() {
                    if i != spot_idx {
                        ordered_av.push(i);
                    }
                }
                let spot_name = &audio_only_names[ordered_av[plan.clamped_page]];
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
                vbox.append(&make_avatar_tile(
                    spot_name,
                    is_speaking_name(spot_name),
                    is_hand_raised_name(spot_name),
                    reaction_for_name(spot_name),
                ));
                if let Some(pager) = make_pager(false) {
                    pager.set_margin_bottom(66);
                    vbox.append(&pager);
                }
                stage_container.append(&vbox);
            } else {
                stage_container.append(&empty_placeholder());
            }
        }
    }
    crate::presenter_window::refresh_presenter_window(media);
    sync_remote_video_viewports(stage_container, media);
}

fn build_uniform_grid(items: Vec<gtk4::Widget>, cols: i32) -> Grid {
    let grid = Grid::builder()
        .row_homogeneous(true)
        .column_homogeneous(true)
        .row_spacing(6)
        .column_spacing(6)
        .hexpand(true)
        .vexpand(true)
        .build();
    for (idx, widget) in items.into_iter().enumerate() {
        grid.attach(&widget, (idx as i32) % cols, (idx as i32) / cols, 1, 1);
    }
    grid
}
