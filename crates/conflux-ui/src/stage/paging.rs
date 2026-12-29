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

/// Computes the balanced column count for `count` video tiles in Gallery mode (1×1 up to 5×5).
pub(crate) fn gallery_grid_columns(count: usize) -> usize {
    match count {
        0 | 1 => 1,
        2..=4 => 2,
        5..=9 => 3,
        10..=16 => 4,
        _ => 5,
    }
}

/// Returns the default page capacity for remote video tiles under `mode` when stage pixel
/// dimensions are not yet measured (`stage_w == 0 || stage_h == 0`).
#[cfg(test)]
pub(crate) fn page_size_for_mode(mode: LayoutMode, rdp_inline: bool) -> usize {
    page_size_for_mode_and_size(mode, rdp_inline, 0, 0, GALLERY_PAGE_SIZE)
}

/// Computes the dynamic page capacity for remote video tiles under `mode` using default strip
/// dimensions.
#[allow(dead_code)]
pub(crate) fn page_size_for_mode_and_size(
    mode: LayoutMode,
    rdp_inline: bool,
    stage_w: u32,
    stage_h: u32,
    max_videos_per_page: usize,
) -> usize {
    page_size_for_mode_and_strip(
        mode,
        rdp_inline,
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
    rdp_inline: bool,
    stage_w: u32,
    stage_h: u32,
    max_videos_per_page: usize,
    horizontal_strip_h: i32,
    right_strip_w: i32,
) -> usize {
    let max_v = max_videos_per_page.clamp(MIN_VIDEOS_PER_PAGE, MAX_VIDEOS_PER_PAGE);
    match mode {
        LayoutMode::Gallery => {
            if rdp_inline {
                max_v.saturating_sub(1).max(1)
            } else {
                max_v
            }
        }
        LayoutMode::Speaker | LayoutMode::TopStrip => {
            // Reserve 1 slot for the spotlight video when computing the strip cap so total
            // visible video streams on screen stay within `max_videos_per_page`.
            let strip_max = max_v.saturating_sub(1).max(1);
            let (tile_w, _) = horizontal_strip_tile_size(horizontal_strip_h);
            if stage_w == 0 {
                let default_w = horizontal_strip_tile_size(DEFAULT_HORIZONTAL_STRIP_HEIGHT).0;
                let scaled = (STRIP_PAGE_SIZE * default_w as usize) / (tile_w as usize).max(1);
                return scaled.clamp(1, strip_max);
            }
            // Horizontal strip tiles scale in 16:9 with 10px spacing; pager lives in the bottom
            // action bar so only outer stage margins (~28px) are overhead.
            let tile_w = tile_w as u32;
            const GAP: u32 = 10;
            const OVERHEAD: u32 = 28;
            let avail = stage_w.saturating_sub(OVERHEAD);
            let fit = ((avail + GAP) / (tile_w + GAP)) as usize;
            fit.clamp(1, strip_max)
        }
        LayoutMode::SideBySide => {
            let strip_max = max_v.saturating_sub(1).max(1);
            let (_, tile_h) = vertical_strip_tile_size(right_strip_w);
            if stage_h == 0 {
                let default_h = vertical_strip_tile_size(DEFAULT_RIGHT_STRIP_WIDTH).1;
                let scaled = (SIDE_STRIP_PAGE_SIZE * default_h as usize) / (tile_h as usize).max(1);
                return scaled.clamp(1, strip_max);
            }
            // Vertical right strip tiles scale in 16:9 with 6px spacing; only outer margins (~24px).
            let tile_h = tile_h as u32;
            const GAP: u32 = 6;
            const OVERHEAD: u32 = 24;
            let avail = stage_h.saturating_sub(OVERHEAD);
            let fit = ((avail + GAP) / (tile_h + GAP)) as usize;
            fit.clamp(1, strip_max)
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
        .icon_name("go-previous-symbolic")
        .tooltip_text(&prev_tip)
        .sensitive(current > 0)
        .focus_on_click(false)
        .css_classes(["stage-pager-btn"])
        .build();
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
        .icon_name("go-next-symbolic")
        .tooltip_text(&next_tip)
        .sensitive(current + 1 < total_pages)
        .focus_on_click(false)
        .css_classes(["stage-pager-btn"])
        .build();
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

        // Enlarging Strip Right (SideBySide) scales 16:9 vertical tiles up and reduces visible count.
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
}
