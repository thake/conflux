use crate::state::{LayoutMode, MediaState, RemoteTileData};
use gtk4::prelude::*;
use gtk4::{Box as GtkBox, Label, MenuButton, Orientation, Overlay, Picture, ScrolledWindow};
use std::cell::RefCell;
use std::rc::Rc;

mod cards;
mod layout;
mod paging;
mod strip_resize;
pub(crate) mod tile;
mod viewport;

pub(crate) use cards::{
    detach_picture, make_status_badges, position_self_pip, sync_popout_window, wire_self_pip_drag,
};
use cards::{make_avatar_tile, make_compact_audio_chip, make_screen_card};
use layout::{StageTileInput, compute_stage_plan_for_strip_with_self};
pub(crate) use paging::{
    DEFAULT_HORIZONTAL_STRIP_HEIGHT, DEFAULT_RIGHT_STRIP_WIDTH, optimal_grid_columns,
    page_size_for_mode_and_strip_with_self_and_spotlight, spotlight_available_size,
};
use paging::{
    GALLERY_AVATAR_PAGE_SIZE, MIN_HORIZONTAL_STRIP_HEIGHT, MIN_RIGHT_STRIP_WIDTH, build_pager_bar,
    horizontal_strip_tile_size, page_range, vertical_strip_tile_size,
};
pub(crate) use strip_resize::is_pointer_button_held;
use tile::{build_remote_video_tile, build_uniform_grid, empty_placeholder};
pub(crate) use viewport::sync_remote_video_viewports;

pub(crate) fn rebuild_stage(
    stage_container: &GtkBox,
    screen_picture: &Picture,
    local_preview_frame: &Overlay,
    media: &Rc<RefCell<MediaState>>,
    layout_btn: &MenuButton,
) {
    media.borrow_mut().strip_drag_pending = false;
    let self_paintable = crate::meeting_view::local_preview_paintable(local_preview_frame);
    let (
        mode,
        pinned,
        rdp_inline,
        stage_is_whiteboard,
        tiles,
        audio_only_names,
        active_speaker,
        raised_names,
        muted_names,
        active_reactions,
        stage_page,
        popout_open,
        max_videos_per_page,
        horizontal_strip_h,
        right_strip_w,
        pip_corner,
        hide_self_view,
        dock_self,
    ) = {
        let mut m = media.borrow_mut();
        m.docked_self_tile = None;
        let dock_self = m.should_dock_self_view(self_paintable.is_some());
        let rdp_inline = m.is_rdp_inline();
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
        let popped_webrtc_ss_ssrc = if m.popout_window.is_some() && m.screen_popped_out {
            m.remote_tiles
                .iter()
                .find(|t| crate::state::is_screen_share_tile(t.ssrc, &t.label))
                .map(|t| t.ssrc)
        } else {
            None
        };
        let stage_tiles: Vec<RemoteTileData> = if let Some(pop_ssrc) = popped_webrtc_ss_ssrc {
            m.remote_tiles
                .iter()
                .filter(|t| t.ssrc != pop_ssrc)
                .cloned()
                .collect()
        } else {
            m.remote_tiles.clone()
        };
        let raised_names = m.raised_hand_display_names();
        let muted_names = m.muted_display_names();
        let active_reactions = m.active_reaction_map();
        (
            m.layout_mode,
            m.pinned_ssrcs.clone(),
            rdp_inline,
            m.stage_is_whiteboard,
            stage_tiles,
            audio_only,
            m.active_speaker_name.clone(),
            raised_names,
            muted_names,
            active_reactions,
            m.stage_page,
            m.popout_window.is_some(),
            m.settings.max_videos_per_page as usize,
            m.horizontal_strip_height,
            m.right_strip_width,
            m.settings.self_pip_corner_override(),
            m.hide_self_view,
            dock_self,
        )
    };
    if dock_self {
        local_preview_frame.set_visible(false);
    } else if self_paintable.is_some() {
        local_preview_frame.set_visible(!hide_self_view);
    }
    let is_speaking_name = |name: &str| -> bool {
        active_speaker
            .as_deref()
            .is_some_and(|s| s.eq_ignore_ascii_case(name))
    };
    let is_hand_raised_name =
        |name: &str| -> bool { raised_names.iter().any(|n| n.eq_ignore_ascii_case(name)) };
    let is_muted_name =
        |name: &str| -> bool { muted_names.iter().any(|n| n.eq_ignore_ascii_case(name)) };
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
    let plan = compute_stage_plan_for_strip_with_self(
        mode,
        rdp_inline,
        dock_self,
        &pinned,
        stage_page,
        &tile_inputs,
        audio_only_names.len(),
        stage_w,
        stage_h,
        max_videos_per_page,
        horizontal_strip_h,
        right_strip_w,
    );
    {
        let mut m = media.borrow_mut();
        m.last_stage_page_capacity = plan.page_size;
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

    // Mount compact stage pagination (`◀ 1 / 3 ▶`) permanently in the bottom-right corner
    // of the action-button row (never auto-hidden).
    let pager_slot = media.borrow().stage_pager_slot.clone();
    if let Some(slot) = pager_slot {
        while let Some(child) = slot.first_child() {
            slot.remove(&child);
        }
        if let Some(pager) = make_pager(true) {
            slot.append(&pager);
            slot.set_visible(true);
        } else {
            slot.set_visible(false);
        }
    }

    let make_tile =
        |t: &RemoteTileData, is_pinned: bool, strip_size: Option<(i32, i32)>| -> Overlay {
            build_remote_video_tile(
                t,
                is_pinned,
                is_speaking_name(&t.label),
                is_muted_name(&t.label),
                is_hand_raised_name(&t.label),
                reaction_for_name(&t.label),
                strip_size,
                stage_container,
                screen_picture,
                local_preview_frame,
                media,
                layout_btn,
            )
        };

    let make_stage_screen_card = || {
        let wb_label = crate::i18n::tr("stage.whiteboard");
        let stage_label = if stage_is_whiteboard {
            wb_label.as_str()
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
            let has_strip =
                !plan.visible_strip_indices.is_empty() || !audio_only_names.is_empty() || dock_self;
            let (spot_w, spot_h) = paging::spotlight_available_size(
                mode,
                stage_w as i32,
                stage_h as i32,
                has_strip,
                horizontal_strip_h,
                right_strip_w,
            );
            let cols = paging::optimal_grid_columns(spot_items.len(), spot_w, spot_h);
            {
                let mut m = media.borrow_mut();
                m.last_stage_grid_cols = cols;
                m.last_stage_grid_item_count = spot_items.len();
                m.last_stage_has_strip = has_strip;
            }
            return Some(build_uniform_grid(spot_items, cols as i32).upcast());
        }
        None
    };

    let build_horizontal_strip = |strip_tile_indices: &[usize],
                                  avatars: &[String],
                                  include_self: bool|
     -> Option<(GtkBox, Vec<Overlay>)> {
        let has_video_tiles = !strip_tile_indices.is_empty() || include_self;
        if !has_video_tiles && avatars.is_empty() {
            return None;
        }
        const MAX_STRIP_AVATARS: usize = 6;
        let (h_tile_w, h_tile_h) = horizontal_strip_tile_size(horizontal_strip_h);
        let strip = GtkBox::builder()
            .orientation(Orientation::Horizontal)
            .spacing(10)
            .valign(gtk4::Align::Center)
            .build();
        let mut tile_widgets =
            Vec::with_capacity(strip_tile_indices.len() + usize::from(include_self));
        for &idx in strip_tile_indices {
            let t = &tiles[idx];
            let card = make_tile(t, pinned.contains(&t.ssrc), Some((h_tile_w, h_tile_h)));
            strip.append(&card);
            tile_widgets.push(card);
        }
        if include_self && let Some(ref p) = self_paintable {
            let self_card =
                crate::meeting_view::build_docked_self_tile(p, Some((h_tile_w, h_tile_h)), media);
            strip.append(&self_card);
            tile_widgets.push(self_card);
        }
        if has_video_tiles && !avatars.is_empty() {
            let mut chip_widgets: Vec<gtk4::Widget> = avatars
                .iter()
                .take(MAX_STRIP_AVATARS)
                .map(|name| {
                    make_compact_audio_chip(
                        name,
                        is_speaking_name(name),
                        is_muted_name(name),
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
                    is_muted_name(name),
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
            .vexpand(has_video_tiles)
            .propagate_natural_height(!has_video_tiles)
            .hscrollbar_policy(gtk4::PolicyType::Automatic)
            .vscrollbar_policy(if has_video_tiles {
                gtk4::PolicyType::External
            } else {
                gtk4::PolicyType::Never
            })
            .height_request(if has_video_tiles {
                MIN_HORIZONTAL_STRIP_HEIGHT
            } else {
                48
            })
            .child(&strip)
            .build();
        let row = GtkBox::builder()
            .orientation(Orientation::Horizontal)
            .spacing(8)
            .hexpand(true)
            .vexpand(has_video_tiles)
            .valign(if has_video_tiles {
                gtk4::Align::Fill
            } else {
                gtk4::Align::Center
            })
            .build();
        row.append(&scroller);
        Some((row, tile_widgets))
    };

    let has_anything = rdp_inline || !tiles.is_empty() || !audio_only_names.is_empty() || dock_self;
    let (stage_is_wb, pip_drag_active) = {
        let mut m = media.borrow_mut();
        m.last_stage_grid_cols = 0;
        m.last_stage_grid_item_count = 0;
        m.last_stage_has_strip = false;
        (m.stage_is_whiteboard, m.pip_drag_active)
    };
    let place_pip = |has_strip: bool, raw_h: i32, raw_v: i32| {
        let eff_h = if stage_h >= 180 {
            raw_h.min((stage_h as i32 * 55 / 100).max(56))
        } else {
            raw_h
        };
        let eff_v = if stage_w >= 260 {
            raw_v.min((stage_w as i32 * 55 / 100).max(160))
        } else {
            raw_v
        };
        let wb_bar = {
            let mut m = media.borrow_mut();
            m.last_rendered_pip_strip = (has_strip, eff_h, eff_v);
            m.whiteboard_draw_bar.as_ref().and_then(|w| w.upgrade())
        };
        if let Some(bar) = wb_bar {
            position_whiteboard_draw_bar(&bar, mode, has_strip, eff_h, eff_v);
        }
        if !pip_drag_active {
            position_self_pip(
                local_preview_frame,
                mode,
                has_strip,
                eff_h,
                eff_v,
                pip_corner,
                stage_is_wb,
            );
        }
    };

    match mode {
        LayoutMode::Gallery => {
            place_pip(false, 0, 0);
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
                if dock_self && let Some(ref p) = self_paintable {
                    video_items
                        .push(crate::meeting_view::build_docked_self_tile(p, None, media).upcast());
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
                                is_muted_name(name),
                                is_hand_raised_name(name),
                                reaction_for_name(name),
                            )
                            .upcast()
                        })
                        .collect();
                    if items.is_empty() {
                        items.push(
                            make_avatar_tile("Waiting for participants", false, false, false, None)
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
                } else {
                    let (gal_w, gal_h) = paging::spotlight_available_size(
                        LayoutMode::Gallery,
                        stage_w as i32,
                        stage_h as i32,
                        false,
                        horizontal_strip_h,
                        right_strip_w,
                    );
                    let cols = paging::optimal_grid_columns(video_items.len(), gal_w, gal_h);
                    {
                        let mut m = media.borrow_mut();
                        m.last_stage_grid_cols = cols;
                        m.last_stage_grid_item_count = video_items.len();
                        m.last_stage_has_strip = false;
                    }
                    vbox.append(&build_uniform_grid(video_items, cols as i32));
                    if !audio_only_names.is_empty() {
                        const MAX_VISIBLE_CHIPS: usize = 5;
                        let chip_row = GtkBox::builder()
                            .orientation(Orientation::Horizontal)
                            .spacing(8)
                            .halign(gtk4::Align::Start)
                            .build();
                        for name in audio_only_names.iter().take(MAX_VISIBLE_CHIPS) {
                            chip_row.append(&make_compact_audio_chip(
                                name,
                                is_speaking_name(name),
                                is_muted_name(name),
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
                place_pip(false, 0, 0);
                stage_container.append(&empty_placeholder());
            } else {
                let (main_widget, strip_opt): (
                    Option<gtk4::Widget>,
                    Option<(GtkBox, Vec<Overlay>)>,
                ) = if let Some(w) = build_spotlight_widget() {
                    (
                        Some(w),
                        build_horizontal_strip(
                            &plan.visible_strip_indices,
                            &audio_only_names,
                            dock_self,
                        ),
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
                                is_muted_name(spot_name),
                                is_hand_raised_name(spot_name),
                                reaction_for_name(spot_name),
                            )
                            .upcast(),
                        ),
                        build_horizontal_strip(&[], &rest, dock_self),
                    )
                } else if dock_self && let Some(ref p) = self_paintable {
                    (
                        Some(crate::meeting_view::build_docked_self_tile(p, None, media).upcast()),
                        None,
                    )
                } else {
                    (None, None)
                };
                match (main_widget, strip_opt) {
                    (Some(w), Some((strip, strip_tiles))) if !strip_tiles.is_empty() => {
                        let split = strip_resize::build_resizable_horizontal_strip_paned(
                            mode,
                            &w,
                            &strip,
                            strip_tiles,
                            horizontal_strip_h,
                            stage_container,
                            screen_picture,
                            local_preview_frame,
                            media,
                            layout_btn,
                        );
                        place_pip(true, horizontal_strip_h, right_strip_w);
                        stage_container.append(&split);
                    }
                    (main_w, strip_pair) => {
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
                        let has_strip = strip_pair.is_some();
                        if mode == LayoutMode::TopStrip {
                            if let Some((strip, _)) = strip_pair {
                                vbox.append(&strip);
                            }
                            if let Some(w) = main_w {
                                vbox.append(&w);
                            }
                            place_pip(has_strip, 56, right_strip_w);
                        } else {
                            if let Some(w) = main_w {
                                vbox.append(&w);
                            }
                            if let Some((strip, _)) = strip_pair {
                                vbox.append(&strip);
                            }
                            place_pip(has_strip, 56, right_strip_w);
                        }
                        stage_container.append(&vbox);
                    }
                }
            }
        }
        LayoutMode::SideBySide | LayoutMode::StripLeft => {
            if !has_anything {
                place_pip(false, 0, 0);
                stage_container.append(&empty_placeholder());
            } else {
                let (main_widget, has_video_strip, remaining_avatars, dock_self_in_strip): (
                    gtk4::Widget,
                    bool,
                    Vec<String>,
                    bool,
                ) = if let Some(w) = build_spotlight_widget() {
                    (
                        w,
                        !plan.visible_strip_indices.is_empty() || dock_self,
                        audio_only_names,
                        dock_self,
                    )
                } else if !audio_only_names.is_empty() {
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
                            is_muted_name(&first),
                            is_hand_raised_name(&first),
                            reaction_for_name(&first),
                        )
                        .upcast(),
                        dock_self,
                        rest,
                        dock_self,
                    )
                } else if let Some(ref p) = self_paintable {
                    (
                        crate::meeting_view::build_docked_self_tile(p, None, media).upcast(),
                        false,
                        Vec::new(),
                        false,
                    )
                } else {
                    (
                        make_avatar_tile("Participant", false, false, false, None).upcast(),
                        false,
                        Vec::new(),
                        false,
                    )
                };

                if !has_video_strip && remaining_avatars.is_empty() {
                    place_pip(false, 0, 0);
                    main_widget.set_margin_top(6);
                    main_widget.set_margin_bottom(6);
                    main_widget.set_margin_start(6);
                    main_widget.set_margin_end(6);
                    stage_container.append(&main_widget);
                } else {
                    place_pip(true, horizontal_strip_h, right_strip_w);
                    let (r_tile_w, r_tile_h) = vertical_strip_tile_size(right_strip_w);
                    let strip_on_left = mode == LayoutMode::StripLeft;
                    let strip = GtkBox::builder()
                        .orientation(Orientation::Vertical)
                        .spacing(6)
                        .margin_start(if strip_on_left { 0 } else { 4 })
                        .margin_end(if strip_on_left { 4 } else { 0 })
                        .build();
                    let mut strip_tiles = Vec::with_capacity(
                        plan.visible_strip_indices.len() + usize::from(dock_self_in_strip),
                    );
                    for &idx in &plan.visible_strip_indices {
                        let t = &tiles[idx];
                        let card =
                            make_tile(t, pinned.contains(&t.ssrc), Some((r_tile_w, r_tile_h)));
                        strip.append(&card);
                        strip_tiles.push(card);
                    }
                    if dock_self_in_strip && let Some(ref p) = self_paintable {
                        let self_card = crate::meeting_view::build_docked_self_tile(
                            p,
                            Some((r_tile_w, r_tile_h)),
                            media,
                        );
                        strip.append(&self_card);
                        strip_tiles.push(self_card);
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
                            is_muted_name(name),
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
                        .hexpand(true)
                        .vexpand(true)
                        .propagate_natural_width(false)
                        .width_request(MIN_RIGHT_STRIP_WIDTH)
                        .child(&strip)
                        .build();
                    let side_col = GtkBox::builder()
                        .orientation(Orientation::Vertical)
                        .spacing(6)
                        .hexpand(false)
                        .vexpand(true)
                        .width_request(MIN_RIGHT_STRIP_WIDTH)
                        .build();
                    side_col.append(&scroll);
                    let split = strip_resize::build_resizable_vertical_strip_paned(
                        mode,
                        &main_widget,
                        &side_col,
                        strip_tiles,
                        right_strip_w,
                        stage_container,
                        screen_picture,
                        local_preview_frame,
                        media,
                        layout_btn,
                    );
                    stage_container.append(&split);
                }
            }
        }
        LayoutMode::Focus => {
            place_pip(false, 0, 0);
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
                    is_muted_name(spot_name),
                    is_hand_raised_name(spot_name),
                    reaction_for_name(spot_name),
                ));
                stage_container.append(&vbox);
            } else {
                stage_container.append(&empty_placeholder());
            }
        }
    }
    crate::presenter_window::refresh_presenter_window(media);
    sync_remote_video_viewports(stage_container, media);
}

/// Positions `whiteboard_draw_bar` clear of the active filmstrip in `TopStrip` / `StripLeft`
/// modes, or at the standard `(14, 14)` corner offset when no strip is rendered.
pub(crate) fn position_whiteboard_draw_bar(
    bar: &GtkBox,
    mode: LayoutMode,
    has_strip: bool,
    eff_h: i32,
    eff_v: i32,
) {
    let (mt, ms) = if has_strip {
        match mode {
            LayoutMode::TopStrip => (eff_h + 18, 14),
            LayoutMode::StripLeft => (14, eff_v + 18),
            _ => (14, 14),
        }
    } else {
        (14, 14)
    };
    bar.set_margin_top(mt);
    bar.set_margin_start(ms);
}
