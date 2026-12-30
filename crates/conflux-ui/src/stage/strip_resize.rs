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
    MIN_RIGHT_STRIP_WIDTH, horizontal_strip_tile_size, vertical_strip_tile_size,
};
use super::{rebuild_stage, sync_remote_video_viewports};
use crate::state::{LayoutMode, MediaState};
use gtk4::prelude::*;
use gtk4::{Box as GtkBox, MenuButton, Orientation, Overlay, Paned, Picture, gdk, glib};
use std::cell::{Cell, RefCell};
use std::rc::Rc;

const DRAG_SETTLE_MS: u64 = 160;
const DRAG_HOLD_POLL_MS: u64 = 40;

#[derive(Clone)]
struct StripSettleCtx {
    pending_timer: Rc<RefCell<Option<glib::SourceId>>>,
    paned_w: glib::WeakRef<Paned>,
    media_w: std::rc::Weak<RefCell<MediaState>>,
    stage_w: glib::WeakRef<GtkBox>,
    screen_w: glib::WeakRef<Picture>,
    pip_w: glib::WeakRef<Overlay>,
    layout_w: glib::WeakRef<MenuButton>,
}

/// Returns true while any mouse button is currently pressed on the display's pointer device.
/// Combined with `MediaState::stage_pointer_pressed`, defers `rebuild_stage` across mid-drag
/// pauses so the active `GtkPaned` widget and its pointer grab are never destroyed while the
/// user is still holding the mouse button down.
pub(crate) fn is_pointer_button_held(widget: &impl IsA<gtk4::Widget>) -> bool {
    widget
        .display()
        .default_seat()
        .and_then(|seat| seat.pointer())
        .is_some_and(|dev| {
            dev.modifier_state().intersects(
                gdk::ModifierType::BUTTON1_MASK
                    | gdk::ModifierType::BUTTON2_MASK
                    | gdk::ModifierType::BUTTON3_MASK,
            )
        })
}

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

    let settle_ctx = StripSettleCtx {
        pending_timer: Rc::new(RefCell::new(None)),
        paned_w: paned.downgrade(),
        media_w: Rc::downgrade(media),
        stage_w: stage_container.downgrade(),
        screen_w: screen_picture.downgrade(),
        pip_w: local_preview_frame.downgrade(),
        layout_w: layout_btn.downgrade(),
    };
    let tiles_rc = Rc::new(strip_tiles);
    let destroy_timer_h = Rc::clone(&settle_ctx.pending_timer);
    paned.connect_destroy(move |_| {
        if let Some(id) = destroy_timer_h.borrow_mut().take() {
            id.remove();
        }
    });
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
        let Some(media_c) = settle_ctx.media_w.upgrade() else {
            return;
        };
        {
            let mut m = media_c.borrow_mut();
            if (m.horizontal_strip_height - new_h).abs() < 2 {
                return;
            }
            m.horizontal_strip_height = new_h;
            m.last_rendered_pip_strip = (true, new_h, m.last_rendered_pip_strip.2);
            m.strip_drag_pending = true;
        }
        let (tile_w, tile_h) = horizontal_strip_tile_size(new_h);
        for tile in tiles_rc.iter() {
            tile.set_width_request(tile_w);
            tile.set_height_request(tile_h);
        }
        let (corner, right_w, is_wb, drag_active, wb_bar) = {
            let m = media_c.borrow();
            (
                m.settings.self_pip_corner_override(),
                m.right_strip_width,
                m.stage_is_whiteboard,
                m.pip_drag_active,
                m.whiteboard_draw_bar.as_ref().and_then(|w| w.upgrade()),
            )
        };
        if let Some(bar) = wb_bar {
            super::position_whiteboard_draw_bar(&bar, mode, true, new_h, right_w);
        }
        if !drag_active && let Some(pip) = settle_ctx.pip_w.upgrade() {
            position_self_pip(&pip, mode, true, new_h, right_w, corner, is_wb);
        }
        schedule_strip_settle(&settle_ctx, DRAG_SETTLE_MS);
    });
    paned
}

/// Builds a horizontal `Paned` splitting `main_widget` and `side_col` for `StripLeft` ("Strip
/// Left") or `SideBySide` ("Strip Right"), wiring live 16:9 tile scaling + debounced re-pagination.
#[allow(clippy::too_many_arguments)]
pub(super) fn build_resizable_vertical_strip_paned(
    mode: LayoutMode,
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
    let strip_on_left = mode == LayoutMode::StripLeft;
    let paned = Paned::builder()
        .orientation(Orientation::Horizontal)
        .hexpand(true)
        .vexpand(true)
        .wide_handle(true)
        .resize_start_child(!strip_on_left)
        .resize_end_child(strip_on_left)
        .shrink_start_child(true)
        .shrink_end_child(true)
        .margin_top(6)
        .margin_bottom(6)
        .margin_start(6)
        .margin_end(6)
        .css_classes(["stage-strip-paned"])
        .build();
    if strip_on_left {
        paned.set_start_child(Some(side_col));
        paned.set_end_child(Some(main_widget));
    } else {
        paned.set_start_child(Some(main_widget));
        paned.set_end_child(Some(side_col));
    }

    let initialized = Rc::new(Cell::new(false));
    let stage_w_px = stage_container.width();
    if stage_w_px > 240 {
        let clamped_w = initial_strip_w.clamp(
            MIN_RIGHT_STRIP_WIDTH,
            MAX_RIGHT_STRIP_WIDTH.min((stage_w_px * 55 / 100).max(MIN_RIGHT_STRIP_WIDTH)),
        );
        let init_pos = if strip_on_left {
            clamped_w
        } else {
            (stage_w_px - 12 - clamped_w).max(160)
        };
        paned.set_position(init_pos);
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
                    let pos = if strip_on_left {
                        target
                    } else {
                        (w - target).max(160)
                    };
                    p.set_position(pos);
                }
            }
            init_c.set(true);
        });
    }

    let settle_ctx = StripSettleCtx {
        pending_timer: Rc::new(RefCell::new(None)),
        paned_w: paned.downgrade(),
        media_w: Rc::downgrade(media),
        stage_w: stage_container.downgrade(),
        screen_w: screen_picture.downgrade(),
        pip_w: local_preview_frame.downgrade(),
        layout_w: layout_btn.downgrade(),
    };
    let tiles_rc = Rc::new(strip_tiles);
    let destroy_timer_v = Rc::clone(&settle_ctx.pending_timer);
    paned.connect_destroy(move |_| {
        if let Some(id) = destroy_timer_v.borrow_mut().take() {
            id.remove();
        }
    });
    paned.connect_position_notify(move |p| {
        if !initialized.get() {
            return;
        }
        let total_w = p.width();
        if total_w < 260 {
            return;
        }
        let raw_w = if strip_on_left {
            p.position()
        } else {
            total_w - p.position()
        };
        let max_w = MAX_RIGHT_STRIP_WIDTH.min((total_w * 55 / 100).max(MIN_RIGHT_STRIP_WIDTH));
        let new_w = raw_w.clamp(MIN_RIGHT_STRIP_WIDTH, max_w);
        let Some(media_c) = settle_ctx.media_w.upgrade() else {
            return;
        };
        {
            let mut m = media_c.borrow_mut();
            if (m.right_strip_width - new_w).abs() < 2 {
                return;
            }
            m.right_strip_width = new_w;
            m.last_rendered_pip_strip = (true, m.last_rendered_pip_strip.1, new_w);
            m.strip_drag_pending = true;
        }
        let (tile_w, tile_h) = vertical_strip_tile_size(new_w);
        for tile in tiles_rc.iter() {
            tile.set_width_request(tile_w);
            tile.set_height_request(tile_h);
        }
        let (corner, horiz_h, is_wb, drag_active, wb_bar) = {
            let m = media_c.borrow();
            (
                m.settings.self_pip_corner_override(),
                m.horizontal_strip_height,
                m.stage_is_whiteboard,
                m.pip_drag_active,
                m.whiteboard_draw_bar.as_ref().and_then(|w| w.upgrade()),
            )
        };
        if let Some(bar) = wb_bar {
            super::position_whiteboard_draw_bar(&bar, mode, true, horiz_h, new_w);
        }
        if !drag_active && let Some(pip) = settle_ctx.pip_w.upgrade() {
            position_self_pip(&pip, mode, true, horiz_h, new_w, corner, is_wb);
        }
        schedule_strip_settle(&settle_ctx, DRAG_SETTLE_MS);
    });
    paned
}

fn schedule_strip_settle(ctx: &StripSettleCtx, delay_ms: u64) {
    if let Some(id) = ctx.pending_timer.borrow_mut().take() {
        id.remove();
    }
    let ctx_cb = ctx.clone();
    let id = glib::timeout_add_local_once(std::time::Duration::from_millis(delay_ms), move || {
        *ctx_cb.pending_timer.borrow_mut() = None;
        let Some(paned_alive) = ctx_cb.paned_w.upgrade() else {
            return;
        };
        let ptr_held = ctx_cb
            .media_w
            .upgrade()
            .is_some_and(|m| m.borrow().stage_pointer_pressed)
            || is_pointer_button_held(&paned_alive);
        if ptr_held {
            schedule_strip_settle(&ctx_cb, DRAG_HOLD_POLL_MS);
            return;
        }
        let (Some(media_c), Some(stage_c), Some(screen_p), Some(pip_c), Some(layout_b)) = (
            ctx_cb.media_w.upgrade(),
            ctx_cb.stage_w.upgrade(),
            ctx_cb.screen_w.upgrade(),
            ctx_cb.pip_w.upgrade(),
            ctx_cb.layout_w.upgrade(),
        ) else {
            return;
        };
        media_c.borrow_mut().strip_drag_pending = false;
        if !stage_c.is_mapped() || !paned_alive.is_mapped() {
            return;
        }
        let needs_rebuild = {
            let m = media_c.borrow();
            let sw = stage_c.width().max(0) as u32;
            let sh = stage_c.height().max(0) as u32;
            let stage_content_inline = m.is_stage_content_inline();
            let dock_self = m
                .docked_self_tile
                .as_ref()
                .and_then(|w| w.upgrade())
                .is_some();
            let spotlight_slots = m.effective_strip_spotlight_slots(stage_content_inline);
            let new_cap = super::paging::page_size_for_mode_and_strip_with_self_and_spotlight(
                m.layout_mode,
                stage_content_inline,
                dock_self,
                spotlight_slots,
                sw,
                sh,
                m.settings.max_videos_per_page as usize,
                m.horizontal_strip_height,
                m.right_strip_width,
            );
            // Also rebuild when multi-tile spotlight aspect ratio crosses the optimal column
            // threshold (e.g., 2 pinned 16:9 streams flipping between 2x1 and 1x2).
            let grid_cols_changed = if m.last_stage_grid_cols > 0
                && m.last_stage_grid_item_count >= 2
                && sw > 0
                && sh > 0
            {
                let (aw, ah) = super::paging::spotlight_available_size(
                    m.layout_mode,
                    sw as i32,
                    sh as i32,
                    m.last_stage_has_strip,
                    m.horizontal_strip_height,
                    m.right_strip_width,
                );
                super::paging::optimal_grid_columns(m.last_stage_grid_item_count, aw, ah)
                    != m.last_stage_grid_cols
            } else {
                false
            };
            new_cap != m.last_stage_page_capacity || grid_cols_changed
        };
        if needs_rebuild {
            rebuild_stage(&stage_c, &screen_p, &pip_c, &media_c, &layout_b);
        } else {
            sync_remote_video_viewports(&stage_c, &media_c);
        }
    });
    *ctx.pending_timer.borrow_mut() = Some(id);
}
