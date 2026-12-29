//! Draggable filmstrip resize controllers for `Speaker` (bottom strip), `TopStrip`, and
//! `SideBySide` ("Strip Right").
//!
//! While dragging the `gtk4::Paned` separator, visible strip tiles scale live in 16:9 without
//! rebuilding widgets (preserving the active pointer grab). Once the drag settles (`160 ms`),
//! the stage re-paginates cleanly if the enlarged/shrunk tiles change how many streams fit per
//! page, updating the bottom-right pager and SFU receive viewports.

use super::cards::position_self_pip;
use super::paging::{
    MAX_HORIZONTAL_STRIP_HEIGHT, MAX_RIGHT_STRIP_WIDTH, MIN_HORIZONTAL_STRIP_HEIGHT,
    MIN_RIGHT_STRIP_WIDTH, horizontal_strip_tile_size, page_size_for_mode_and_strip,
    vertical_strip_tile_size,
};
use super::{rebuild_stage, sync_remote_video_viewports};
use crate::state::{LayoutMode, MediaState};
use gtk4::glib;
use gtk4::prelude::*;
use gtk4::{Box as GtkBox, MenuButton, Orientation, Overlay, Paned, Picture};
use std::cell::{Cell, RefCell};
use std::rc::Rc;

const DRAG_SETTLE_MS: u64 = 160;

/// Builds a vertical `Paned` splitting `main_widget` and `strip_widget` for `Speaker` (bottom
/// strip) or `TopStrip` (top strip), wiring live 16:9 tile scaling + debounced re-pagination.
#[allow(clippy::too_many_arguments)]
pub(super) fn build_resizable_horizontal_strip_paned(
    mode: LayoutMode,
    main_widget: &gtk4::Widget,
    strip_widget: &GtkBox,
    strip_tiles: Vec<Overlay>,
    initial_strip_h: i32,
    stage_container: &GtkBox,
    screen_picture: &Picture,
    local_preview_frame: &Overlay,
    media: &Rc<RefCell<MediaState>>,
    layout_btn: &MenuButton,
) -> Paned {
    let strip_at_top = mode == LayoutMode::TopStrip;
    let paned = Paned::builder()
        .orientation(Orientation::Vertical)
        .hexpand(true)
        .vexpand(true)
        .wide_handle(true)
        .resize_start_child(!strip_at_top)
        .resize_end_child(strip_at_top)
        .shrink_start_child(true)
        .shrink_end_child(true)
        .margin_top(6)
        .margin_bottom(6)
        .margin_start(6)
        .margin_end(6)
        .css_classes(["stage-strip-paned"])
        .build();
    if strip_at_top {
        paned.set_start_child(Some(strip_widget));
        paned.set_end_child(Some(main_widget));
    } else {
        paned.set_start_child(Some(main_widget));
        paned.set_end_child(Some(strip_widget));
    }

    let initialized = Rc::new(Cell::new(false));
    let stage_h = stage_container.height();
    let clamped_init = initial_strip_h.clamp(
        MIN_HORIZONTAL_STRIP_HEIGHT,
        MAX_HORIZONTAL_STRIP_HEIGHT.min((stage_h * 55 / 100).max(MIN_HORIZONTAL_STRIP_HEIGHT)),
    );
    if stage_h > 120 {
        let init_pos = if strip_at_top {
            clamped_init
        } else {
            (stage_h - 12 - clamped_init).max(120)
        };
        paned.set_position(init_pos);
        initialized.set(true);
    } else {
        let paned_w = paned.downgrade();
        let init_c = Rc::clone(&initialized);
        glib::idle_add_local_once(move || {
            if let Some(p) = paned_w.upgrade() {
                let h = p.height();
                if h > 120 {
                    let target = initial_strip_h.clamp(
                        MIN_HORIZONTAL_STRIP_HEIGHT,
                        MAX_HORIZONTAL_STRIP_HEIGHT
                            .min((h * 55 / 100).max(MIN_HORIZONTAL_STRIP_HEIGHT)),
                    );
                    let pos = if strip_at_top {
                        target
                    } else {
                        (h - target).max(120)
                    };
                    p.set_position(pos);
                }
            }
            init_c.set(true);
        });
    }

    let pending_timer: Rc<RefCell<Option<glib::SourceId>>> = Rc::new(RefCell::new(None));
    let media_w = Rc::downgrade(media);
    let stage_w = stage_container.downgrade();
    let screen_w = screen_picture.downgrade();
    let pip_w = local_preview_frame.downgrade();
    let layout_w = layout_btn.downgrade();
    let tiles_rc = Rc::new(strip_tiles);
    paned.connect_position_notify(move |p| {
        if !initialized.get() {
            return;
        }
        let total_h = p.height();
        if total_h < 180 {
            return;
        }
        let pos = p.position();
        let raw_h = if strip_at_top { pos } else { total_h - pos };
        let max_h =
            MAX_HORIZONTAL_STRIP_HEIGHT.min((total_h * 55 / 100).max(MIN_HORIZONTAL_STRIP_HEIGHT));
        let new_h = raw_h.clamp(MIN_HORIZONTAL_STRIP_HEIGHT, max_h);
        let Some(media_c) = media_w.upgrade() else {
            return;
        };
        {
            let mut m = media_c.borrow_mut();
            if (m.horizontal_strip_height - new_h).abs() < 2 {
                return;
            }
            m.horizontal_strip_height = new_h;
        }
        let (tile_w, tile_h) = horizontal_strip_tile_size(new_h);
        for tile in tiles_rc.iter() {
            tile.set_width_request(tile_w);
            tile.set_height_request(tile_h);
        }
        if !strip_at_top && let Some(pip) = pip_w.upgrade() {
            position_self_pip(&pip, LayoutMode::Speaker, true, new_h);
        }
        schedule_strip_settle(
            &pending_timer,
            &media_w,
            &stage_w,
            &screen_w,
            &pip_w,
            &layout_w,
        );
    });
    paned
}

/// Builds a horizontal `Paned` splitting `main_widget` and `side_col` for `SideBySide`
/// ("Strip Right"), wiring live 16:9 tile scaling + debounced re-pagination.
#[allow(clippy::too_many_arguments)]
pub(super) fn build_resizable_right_strip_paned(
    main_widget: &gtk4::Widget,
    side_col: &GtkBox,
    strip_tiles: Vec<Overlay>,
    initial_strip_w: i32,
    stage_container: &GtkBox,
    screen_picture: &Picture,
    local_preview_frame: &Overlay,
    media: &Rc<RefCell<MediaState>>,
    layout_btn: &MenuButton,
) -> Paned {
    let paned = Paned::builder()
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
        .start_child(main_widget)
        .end_child(side_col)
        .css_classes(["stage-strip-paned"])
        .build();

    let initialized = Rc::new(Cell::new(false));
    let stage_w_px = stage_container.width();
    if stage_w_px > 240 {
        let clamped_w = initial_strip_w.clamp(
            MIN_RIGHT_STRIP_WIDTH,
            MAX_RIGHT_STRIP_WIDTH.min((stage_w_px * 55 / 100).max(MIN_RIGHT_STRIP_WIDTH)),
        );
        paned.set_position((stage_w_px - 12 - clamped_w).max(160));
        initialized.set(true);
    } else {
        let paned_w = paned.downgrade();
        let init_c = Rc::clone(&initialized);
        glib::idle_add_local_once(move || {
            if let Some(p) = paned_w.upgrade() {
                let w = p.width();
                if w > 240 {
                    let target = initial_strip_w.clamp(
                        MIN_RIGHT_STRIP_WIDTH,
                        MAX_RIGHT_STRIP_WIDTH.min((w * 55 / 100).max(MIN_RIGHT_STRIP_WIDTH)),
                    );
                    p.set_position((w - target).max(160));
                }
            }
            init_c.set(true);
        });
    }

    let pending_timer: Rc<RefCell<Option<glib::SourceId>>> = Rc::new(RefCell::new(None));
    let media_w = Rc::downgrade(media);
    let stage_w = stage_container.downgrade();
    let screen_w = screen_picture.downgrade();
    let pip_w = local_preview_frame.downgrade();
    let layout_w = layout_btn.downgrade();
    let tiles_rc = Rc::new(strip_tiles);
    paned.connect_position_notify(move |p| {
        if !initialized.get() {
            return;
        }
        let total_w = p.width();
        if total_w < 260 {
            return;
        }
        let raw_w = total_w - p.position();
        let max_w = MAX_RIGHT_STRIP_WIDTH.min((total_w * 55 / 100).max(MIN_RIGHT_STRIP_WIDTH));
        let new_w = raw_w.clamp(MIN_RIGHT_STRIP_WIDTH, max_w);
        let Some(media_c) = media_w.upgrade() else {
            return;
        };
        {
            let mut m = media_c.borrow_mut();
            if (m.right_strip_width - new_w).abs() < 2 {
                return;
            }
            m.right_strip_width = new_w;
        }
        let (tile_w, tile_h) = vertical_strip_tile_size(new_w);
        for tile in tiles_rc.iter() {
            tile.set_width_request(tile_w);
            tile.set_height_request(tile_h);
        }
        schedule_strip_settle(
            &pending_timer,
            &media_w,
            &stage_w,
            &screen_w,
            &pip_w,
            &layout_w,
        );
    });
    paned
}

fn schedule_strip_settle(
    pending_timer: &Rc<RefCell<Option<glib::SourceId>>>,
    media_w: &std::rc::Weak<RefCell<MediaState>>,
    stage_w: &glib::WeakRef<GtkBox>,
    screen_w: &glib::WeakRef<Picture>,
    pip_w: &glib::WeakRef<Overlay>,
    layout_w: &glib::WeakRef<MenuButton>,
) {
    if let Some(id) = pending_timer.borrow_mut().take() {
        id.remove();
    }
    let timer_slot = Rc::clone(pending_timer);
    let media_w = media_w.clone();
    let stage_w = stage_w.clone();
    let screen_w = screen_w.clone();
    let pip_w = pip_w.clone();
    let layout_w = layout_w.clone();
    let id = glib::timeout_add_local_once(
        std::time::Duration::from_millis(DRAG_SETTLE_MS),
        move || {
            *timer_slot.borrow_mut() = None;
            let (Some(media_c), Some(stage_c), Some(screen_p), Some(pip_c), Some(layout_b)) = (
                media_w.upgrade(),
                stage_w.upgrade(),
                screen_w.upgrade(),
                pip_w.upgrade(),
                layout_w.upgrade(),
            ) else {
                return;
            };
            let needs_rebuild = {
                let m = media_c.borrow();
                let sw = stage_c.width().max(0) as u32;
                let sh = stage_c.height().max(0) as u32;
                let rdp_inline = m.rdp_active
                    && m.popout_window.is_none()
                    && !(m.stage_is_whiteboard && m.hide_whiteboard);
                let new_cap = page_size_for_mode_and_strip(
                    m.layout_mode,
                    rdp_inline,
                    sw,
                    sh,
                    m.settings.max_videos_per_page as usize,
                    m.horizontal_strip_height,
                    m.right_strip_width,
                );
                new_cap != m.last_stage_page_capacity
            };
            if needs_rebuild {
                rebuild_stage(&stage_c, &screen_p, &pip_c, &media_c, &layout_b);
            } else {
                sync_remote_video_viewports(&stage_c, &media_c);
            }
        },
    );
    *pending_timer.borrow_mut() = Some(id);
}
