use crate::i18n::{tr, tr_fmt};
use crate::state::LayoutMode;
use gtk4::prelude::*;
use gtk4::{Box as GtkBox, Button, Label, Orientation};

/// Default maximum remote video tiles rendered simultaneously per page (crisp 3×3 grid).
#[cfg(test)]
pub(crate) const GALLERY_PAGE_SIZE: usize = 9;
/// Minimum/maximum configurable remote video streams rendered per page.
pub(crate) const MIN_VIDEOS_PER_PAGE: usize = 1;
pub(crate) const MAX_VIDEOS_PER_PAGE: usize = 25;
/// Maximum audio-only avatar tiles rendered per Gallery page when nobody has video on (4×4 grid).
pub(crate) const GALLERY_AVATAR_PAGE_SIZE: usize = 16;
/// Maximum remote filmstrip video tiles rendered per page in Speaker / TopStrip horizontal strips.
pub(crate) const STRIP_PAGE_SIZE: usize = 6;
/// Maximum remote filmstrip video tiles rendered per page in Strip Right vertical strip.
pub(crate) const SIDE_STRIP_PAGE_SIZE: usize = 5;
/// Single spotlight tile per page when browsing participants in Focus mode.
pub(crate) const FOCUS_PAGE_SIZE: usize = 1;
/// Default and bounds for draggable horizontal filmstrip height (Speaker & Top Strip).
pub(crate) const DEFAULT_HORIZONTAL_STRIP_HEIGHT: i32 = 124;
pub(crate) const MIN_HORIZONTAL_STRIP_HEIGHT: i32 = 96;
pub(crate) const MAX_HORIZONTAL_STRIP_HEIGHT: i32 = 360;
/// Default and bounds for draggable vertical filmstrip width (Strip Right).
pub(crate) const DEFAULT_RIGHT_STRIP_WIDTH: i32 = 214;
pub(crate) const MIN_RIGHT_STRIP_WIDTH: i32 = 160;
pub(crate) const MAX_RIGHT_STRIP_WIDTH: i32 = 480;

/// Computes the 16:9 tile `(width, height)` for a horizontal strip of `strip_h` pixels
/// (anchored at `196×114` for the default `124 px` strip).
pub(crate) fn horizontal_strip_tile_size(strip_h: i32) -> (i32, i32) {
    let clamped = strip_h.clamp(MIN_HORIZONTAL_STRIP_HEIGHT, MAX_HORIZONTAL_STRIP_HEIGHT);
    let tile_h = (clamped - 10).max(84);
    let tile_w = ((tile_h * 196 + 57) / 114).max(148);
    (tile_w, tile_h)
}

/// Computes the 16:9 tile `(width, height)` for a vertical right strip of `strip_w` pixels
/// (anchored at `196×118` for the default `214 px` strip).
pub(crate) fn vertical_strip_tile_size(strip_w: i32) -> (i32, i32) {
    let clamped = strip_w.clamp(MIN_RIGHT_STRIP_WIDTH, MAX_RIGHT_STRIP_WIDTH);
    let tile_w = (clamped - 18).max(142);
    let tile_h = ((tile_w * 118 + 98) / 196).max(84);
    (tile_w, tile_h)
}

/// Computes the fallback balanced column count for `count` video tiles when pixel dimensions
/// are not yet measured (`1×1` up to `5×5`).
pub(crate) fn gallery_grid_columns(count: usize) -> usize {
    match count {
        0 | 1 => 1,
        2..=4 => 2,
        5..=9 => 3,
        10..=16 => 4,
        _ => 5,
    }
}

/// Computes the optimal column count for `count` 16:9 video tiles inside an `(avail_w, avail_h)`
/// pixel rectangle by maximizing rendered 16:9 video area per tile (with `gallery_grid_columns`
/// fallback when unmeasured). For 2 streams, this automatically uses 2 columns side-by-side when
/// the spotlight is wider than 16:9 and stacks 1 column × 2 rows when narrower (e.g., Strip Right
/// or open Chat sidebar).
pub(crate) fn optimal_grid_columns(count: usize, avail_w: i32, avail_h: i32) -> usize {
    if count <= 1 {
        return 1;
    }
    if avail_w <= 60 || avail_h <= 60 {
        return gallery_grid_columns(count);
    }
    const GAP: i32 = 6;
    const ASPECT: f64 = 16.0 / 9.0;
    let mut best_cols = 1usize;
    let mut best_area = -1.0f64;
    let mut best_empty = usize::MAX;
    for cols in 1..=count {
        let rows = count.div_ceil(cols);
        let cell_w = ((avail_w - GAP * (cols as i32 - 1)).max(1)) as f64 / cols as f64;
        let cell_h = ((avail_h - GAP * (rows as i32 - 1)).max(1)) as f64 / rows as f64;
        let vid_w = cell_w.min(cell_h * ASPECT);
        let vid_h = vid_w / ASPECT;
        let area = vid_w * vid_h;
        let empty = rows * cols - count;
        let clearly_better = area > best_area * 1.01;
        let near_tie_cleaner = (area - best_area).abs() <= best_area.max(1.0) * 0.01
            && (empty < best_empty || (empty == best_empty && cols > best_cols));
        if clearly_better || near_tie_cleaner {
            best_area = area;
            best_empty = empty;
            best_cols = cols;
        }
    }
    best_cols
}

/// Returns the approximate `(width, height)` available for the spotlight grid in `mode` given
/// overall stage pixel dimensions and current filmstrip size.
pub(crate) fn spotlight_available_size(
    mode: LayoutMode,
    stage_w: i32,
    stage_h: i32,
    has_strip: bool,
    horizontal_strip_h: i32,
    right_strip_w: i32,
) -> (i32, i32) {
    if stage_w <= 0 || stage_h <= 0 {
        return (0, 0);
    }
    let inner_w = (stage_w - 12).max(1);
    let inner_h = (stage_h - 12).max(1);
    match mode {
        LayoutMode::Speaker | LayoutMode::TopStrip if has_strip => {
            let strip = horizontal_strip_h.clamp(
                MIN_HORIZONTAL_STRIP_HEIGHT,
                MAX_HORIZONTAL_STRIP_HEIGHT
                    .min((inner_h * 55 / 100).max(MIN_HORIZONTAL_STRIP_HEIGHT)),
            );
            (inner_w, (inner_h - strip - 10).max(1))
        }
        LayoutMode::SideBySide | LayoutMode::StripLeft if has_strip => {
            let strip = right_strip_w.clamp(
                MIN_RIGHT_STRIP_WIDTH,
                MAX_RIGHT_STRIP_WIDTH.min((inner_w * 55 / 100).max(MIN_RIGHT_STRIP_WIDTH)),
            );
            ((inner_w - strip - 10).max(1), inner_h)
        }
        _ => (inner_w, inner_h),
    }
}

/// Returns the default page capacity for remote video tiles under `mode` when stage pixel
/// dimensions are not yet measured (`stage_w == 0 || stage_h == 0`).
#[cfg(test)]
pub(crate) fn page_size_for_mode(mode: LayoutMode, stage_content_inline: bool) -> usize {
    page_size_for_mode_and_size(mode, stage_content_inline, 0, 0, GALLERY_PAGE_SIZE)
}

/// Computes the dynamic page capacity for remote video tiles under `mode` using default strip
/// dimensions.
#[allow(dead_code)]
pub(crate) fn page_size_for_mode_and_size(
    mode: LayoutMode,
    stage_content_inline: bool,
    stage_w: u32,
    stage_h: u32,
    max_videos_per_page: usize,
) -> usize {
    page_size_for_mode_and_strip(
        mode,
        stage_content_inline,
        stage_w,
        stage_h,
        max_videos_per_page,
        DEFAULT_HORIZONTAL_STRIP_HEIGHT,
        DEFAULT_RIGHT_STRIP_WIDTH,
    )
}

/// Computes the dynamic page capacity for remote video tiles under `mode`, adapted to the actual
/// `(stage_w, stage_h)` pixel dimensions, user-dragged strip size (`horizontal_strip_h` /
/// `right_strip_w`), and configured `max_videos_per_page` (default 9, clamped `1..=25`).
pub(crate) fn page_size_for_mode_and_strip(
    mode: LayoutMode,
    stage_content_inline: bool,
    stage_w: u32,
    stage_h: u32,
    max_videos_per_page: usize,
    horizontal_strip_h: i32,
    right_strip_w: i32,
) -> usize {
    page_size_for_mode_and_strip_with_self(
        mode,
        stage_content_inline,
        false,
        stage_w,
        stage_h,
        max_videos_per_page,
        horizontal_strip_h,
        right_strip_w,
    )
}

/// Computes the dynamic page capacity for remote video tiles under `mode`, reserving slots for
/// spotlight tiles / `stage_content_inline` and `dock_self` (docked enlarged self-view tile) so total
/// visible tiles per page strictly respect `max_videos_per_page`.
#[allow(clippy::too_many_arguments)]
pub(crate) fn page_size_for_mode_and_strip_with_self(
    mode: LayoutMode,
    stage_content_inline: bool,
    dock_self: bool,
    stage_w: u32,
    stage_h: u32,
    max_videos_per_page: usize,
    horizontal_strip_h: i32,
    right_strip_w: i32,
) -> usize {
    page_size_for_mode_and_strip_with_self_and_spotlight(
        mode,
        stage_content_inline,
        dock_self,
        1,
        stage_w,
        stage_h,
        max_videos_per_page,
        horizontal_strip_h,
        right_strip_w,
    )
}

#[allow(clippy::too_many_arguments)]
pub(crate) fn page_size_for_mode_and_strip_with_self_and_spotlight(
    mode: LayoutMode,
    stage_content_inline: bool,
    dock_self: bool,
    spotlight_slots: usize,
    stage_w: u32,
    stage_h: u32,
    max_videos_per_page: usize,
    horizontal_strip_h: i32,
    right_strip_w: i32,
) -> usize {
    let max_v = max_videos_per_page.clamp(MIN_VIDEOS_PER_PAGE, MAX_VIDEOS_PER_PAGE);
    let self_slot = usize::from(dock_self);
    let spot_reserved = spotlight_slots.max(1);
    match mode {
        LayoutMode::Gallery => {
            let reserved = usize::from(stage_content_inline) + self_slot;
            max_v.saturating_sub(reserved).max(1)
        }
        LayoutMode::Speaker | LayoutMode::TopStrip => {
            // Reserve `spot_reserved` slots for pinned/spotlight video(s) (and 1 when enlarged
            // self-view is docked in the strip) so total visible video tiles stay within
            // `max_videos_per_page`.
            let strip_max = max_v.saturating_sub(spot_reserved + self_slot).max(1);
            let (tile_w, _) = horizontal_strip_tile_size(horizontal_strip_h);
            if stage_w == 0 {
                let default_w = horizontal_strip_tile_size(DEFAULT_HORIZONTAL_STRIP_HEIGHT).0;
                let scaled = (STRIP_PAGE_SIZE * default_w as usize) / (tile_w as usize).max(1);
                return scaled.saturating_sub(self_slot).clamp(1, strip_max);
            }
            // Horizontal strip tiles scale in 16:9 with 10px spacing; pager lives in the bottom
            // action bar so only outer stage margins (~28px) are overhead.
            let tile_w = tile_w as u32;
            const GAP: u32 = 10;
            const OVERHEAD: u32 = 28;
            let avail = stage_w.saturating_sub(OVERHEAD);
            let fit = ((avail + GAP) / (tile_w + GAP)) as usize;
            fit.saturating_sub(self_slot).clamp(1, strip_max)
        }
        LayoutMode::SideBySide | LayoutMode::StripLeft => {
            let strip_max = max_v.saturating_sub(spot_reserved + self_slot).max(1);
            let (_, tile_h) = vertical_strip_tile_size(right_strip_w);
            if stage_h == 0 {
                let default_h = vertical_strip_tile_size(DEFAULT_RIGHT_STRIP_WIDTH).1;
                let scaled = (SIDE_STRIP_PAGE_SIZE * default_h as usize) / (tile_h as usize).max(1);
                return scaled.saturating_sub(self_slot).clamp(1, strip_max);
            }
            // Vertical right strip tiles scale in 16:9 with 6px spacing; only outer margins (~24px).
            let tile_h = tile_h as u32;
            const GAP: u32 = 6;
            const OVERHEAD: u32 = 24;
            let avail = stage_h.saturating_sub(OVERHEAD);
            let fit = ((avail + GAP) / (tile_h + GAP)) as usize;
            fit.saturating_sub(self_slot).clamp(1, strip_max)
        }
        LayoutMode::Focus => FOCUS_PAGE_SIZE,
    }
}

/// Clamps `page` into `0..total_pages` and returns `(clamped_page, total_pages)`.
pub(crate) fn clamp_page(page: usize, total_items: usize, page_size: usize) -> (usize, usize) {
    let size = page_size.max(1);
    let total_pages = total_items.div_ceil(size).max(1);
    (page.min(total_pages - 1), total_pages)
}

/// Computes the clamped index range `[start..end)` for `page` over `total_items`.
pub(crate) fn page_range(
    page: usize,
    total_items: usize,
    page_size: usize,
) -> std::ops::Range<usize> {
    if total_items == 0 {
        return 0..0;
    }
    let size = page_size.max(1);
    let (clamped, _) = clamp_page(page, total_items, size);
    let start = (clamped * size).min(total_items);
    let end = (start + size).min(total_items);
    start..end
}

/// Builds a sleek pagination bar (`◀  Page 1 / 3  ▶`) whenever `total_pages > 1`, decoupled from
/// stage widgets and `MediaState` via the `on_page` callback.
pub(crate) fn build_pager_bar(
    page: usize,
    total_pages: usize,
    compact: bool,
    on_page: impl Fn(usize) + Clone + 'static,
) -> Option<GtkBox> {
    if total_pages <= 1 {
        return None;
    }
    let current = page.min(total_pages - 1);
    let bar = GtkBox::builder()
        .orientation(Orientation::Horizontal)
        .spacing(if compact { 4 } else { 8 })
        .halign(gtk4::Align::Center)
        .valign(gtk4::Align::Center)
        .css_classes(if compact {
            &["stage-pager", "stage-pager-compact"][..]
        } else {
            &["stage-pager"][..]
        })
        .build();

    let prev_tip = tr("stage.prev_page");
    let prev_btn = Button::builder()
        .tooltip_text(&prev_tip)
        .sensitive(current > 0)
        .focus_on_click(false)
        .css_classes(["stage-pager-btn"])
        .build();
    crate::icons::set_button_portable_icon(&prev_btn, "go-previous-symbolic");
    prev_btn.update_property(&[gtk4::accessible::Property::Label(&prev_tip)]);

    let page_text = if compact {
        format!("{} / {}", current + 1, total_pages)
    } else {
        let cur_s = (current + 1).to_string();
        let tot_s = total_pages.to_string();
        tr_fmt(
            "stage.page_of",
            &[("current", cur_s.as_str()), ("total", tot_s.as_str())],
        )
    };
    let page_lbl = Label::builder()
        .label(&page_text)
        .css_classes(["stage-pager-label"])
        .build();

    let next_tip = tr("stage.next_page");
    let next_btn = Button::builder()
        .tooltip_text(&next_tip)
        .sensitive(current + 1 < total_pages)
        .focus_on_click(false)
        .css_classes(["stage-pager-btn"])
        .build();
    crate::icons::set_button_portable_icon(&next_btn, "go-next-symbolic");
    next_btn.update_property(&[gtk4::accessible::Property::Label(&next_tip)]);

    {
        let cb = on_page.clone();
        prev_btn.connect_clicked(move |_| cb(current.saturating_sub(1)));
    }
    {
        next_btn.connect_clicked(move |_| on_page((current + 1).min(total_pages - 1)));
    }

    bar.append(&prev_btn);
    bar.append(&page_lbl);
    bar.append(&next_btn);
    Some(bar)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn computes_page_sizes_clamps_and_ranges_for_all_view_modes() {
        assert_eq!(page_size_for_mode(LayoutMode::Gallery, false), 9);
        assert_eq!(page_size_for_mode(LayoutMode::Gallery, true), 8);
        assert_eq!(page_size_for_mode(LayoutMode::Speaker, false), 6);
        assert_eq!(page_size_for_mode(LayoutMode::TopStrip, false), 6);
        assert_eq!(page_size_for_mode(LayoutMode::SideBySide, false), 5);
        assert_eq!(page_size_for_mode(LayoutMode::Focus, false), 1);

        assert_eq!(clamp_page(0, 19, 9), (0, 3));
        assert_eq!(clamp_page(1, 19, 9), (1, 3));
        assert_eq!(clamp_page(2, 19, 9), (2, 3));
        assert_eq!(clamp_page(99, 19, 9), (2, 3));
        assert_eq!(page_range(0, 19, 9), 0..9);
        assert_eq!(page_range(1, 19, 9), 9..18);
        assert_eq!(page_range(2, 19, 9), 18..19);
        assert_eq!(page_range(5, 0, 9), 0..0);

        assert_eq!(gallery_grid_columns(1), 1);
        assert_eq!(gallery_grid_columns(4), 2);
        assert_eq!(gallery_grid_columns(9), 3);
        assert_eq!(gallery_grid_columns(16), 4);
        assert_eq!(gallery_grid_columns(25), 5);
        assert_eq!(
            page_size_for_mode_and_size(LayoutMode::Gallery, false, 1920, 1080, 16),
            16
        );
        assert_eq!(
            page_size_for_mode_and_size(LayoutMode::Speaker, false, 2560, 1440, 9),
            8
        );
        assert_eq!(
            page_size_for_mode_and_size(LayoutMode::Speaker, false, 2560, 1440, 16),
            12
        );
        // Enlarging the horizontal strip (Speaker / Top Strip) scales 16:9 tiles up and reduces
        // the number of visible streams per page.
        let default_h_cap = page_size_for_mode_and_strip(
            LayoutMode::Speaker,
            false,
            1280,
            720,
            9,
            DEFAULT_HORIZONTAL_STRIP_HEIGHT,
            DEFAULT_RIGHT_STRIP_WIDTH,
        );
        let large_h_cap = page_size_for_mode_and_strip(
            LayoutMode::Speaker,
            false,
            1280,
            720,
            9,
            260,
            DEFAULT_RIGHT_STRIP_WIDTH,
        );
        assert!(large_h_cap < default_h_cap);
        assert!(large_h_cap >= 1);

        // Enlarging Strip Left / Strip Right scales 16:9 vertical tiles up and reduces visible count.
        assert_eq!(
            page_size_for_mode_and_strip(
                LayoutMode::StripLeft,
                false,
                1280,
                720,
                9,
                DEFAULT_HORIZONTAL_STRIP_HEIGHT,
                DEFAULT_RIGHT_STRIP_WIDTH,
            ),
            page_size_for_mode_and_strip(
                LayoutMode::SideBySide,
                false,
                1280,
                720,
                9,
                DEFAULT_HORIZONTAL_STRIP_HEIGHT,
                DEFAULT_RIGHT_STRIP_WIDTH,
            )
        );
        let default_r_cap = page_size_for_mode_and_strip(
            LayoutMode::SideBySide,
            false,
            1280,
            720,
            9,
            DEFAULT_HORIZONTAL_STRIP_HEIGHT,
            DEFAULT_RIGHT_STRIP_WIDTH,
        );
        let large_r_cap = page_size_for_mode_and_strip(
            LayoutMode::SideBySide,
            false,
            1280,
            720,
            9,
            DEFAULT_HORIZONTAL_STRIP_HEIGHT,
            400,
        );
        assert!(large_r_cap < default_r_cap);
        assert!(large_r_cap >= 1);
    }

    #[test]
    fn optimal_grid_columns_maximizes_16_9_video_area_for_pinned_and_gallery() {
        // 2 pinned 16:9 streams: wide spotlight (W/H > 16:9) -> 2 columns side-by-side
        assert_eq!(optimal_grid_columns(2, 1600, 600), 2);
        // 2 pinned 16:9 streams: narrow/tall spotlight (e.g. Strip Right or open Chat) -> 1 col x 2 rows
        assert_eq!(optimal_grid_columns(2, 900, 720), 1);
        assert_eq!(optimal_grid_columns(2, 1280, 960), 1);
        // 3 pinned 16:9 streams on wide spotlight -> 3x1 (zero wasted quadrant)
        assert_eq!(optimal_grid_columns(3, 1600, 550), 3);
        // 4 and 9 streams on standard 16:9 -> 2x2 and 3x3
        assert_eq!(optimal_grid_columns(4, 1280, 720), 2);
        assert_eq!(optimal_grid_columns(9, 1280, 720), 3);
        // Unmeasured dimensions fall back cleanly
        assert_eq!(optimal_grid_columns(2, 0, 0), 2);
        assert_eq!(optimal_grid_columns(9, 0, 0), 3);
    }
}
