use crate::i18n::{tr, tr_fmt};
use crate::state::LayoutMode;
use gtk4::prelude::*;
use gtk4::{Box as GtkBox, Button, Label, Orientation};

/// Maximum remote video tiles rendered simultaneously per Gallery page (crisp 3×3 grid).
pub(crate) const GALLERY_PAGE_SIZE: usize = 9;
/// Maximum audio-only avatar tiles rendered per Gallery page when nobody has video on (4×4 grid).
pub(crate) const GALLERY_AVATAR_PAGE_SIZE: usize = 16;
/// Maximum remote filmstrip video tiles rendered per page in Speaker / TopStrip horizontal strips.
pub(crate) const STRIP_PAGE_SIZE: usize = 6;
/// Maximum remote filmstrip video tiles rendered per page in Side-by-Side vertical strip.
pub(crate) const SIDE_STRIP_PAGE_SIZE: usize = 5;
/// Single spotlight tile per page when browsing participants in Focus mode.
pub(crate) const FOCUS_PAGE_SIZE: usize = 1;

/// Returns the page capacity for remote video tiles under `mode`.
pub(crate) fn page_size_for_mode(mode: LayoutMode, rdp_inline: bool) -> usize {
    match mode {
        LayoutMode::Gallery => {
            if rdp_inline {
                GALLERY_PAGE_SIZE.saturating_sub(1).max(1)
            } else {
                GALLERY_PAGE_SIZE
            }
        }
        LayoutMode::Speaker | LayoutMode::TopStrip => STRIP_PAGE_SIZE,
        LayoutMode::SideBySide => SIDE_STRIP_PAGE_SIZE,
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
    }
}
