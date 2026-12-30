//! Pure layout planning for stage rendering (`stage/mod.rs`) and SFU viewport reporting
//! (`stage/viewport.rs`).
//!
//! Single source of truth for spotlight selection, Focus ordering, multi-pin precedence,
//! and pagination across all 5 [`LayoutMode`]s — zero GTK widgets or mutable UI state.

use super::paging::{
    DEFAULT_HORIZONTAL_STRIP_HEIGHT, DEFAULT_RIGHT_STRIP_WIDTH, GALLERY_AVATAR_PAGE_SIZE,
    clamp_page, page_range, page_size_for_mode_and_strip_with_self_and_spotlight,
};
use crate::state::LayoutMode;

/// Lightweight descriptor of a remote video tile passed into [`compute_stage_plan`].
#[derive(Debug, Clone, Copy)]
pub(crate) struct StageTileInput {
    pub(crate) ssrc: u32,
    pub(crate) is_screenshare: bool,
    pub(crate) is_speaking: bool,
}

/// Complete, pure layout & pagination decision consumed by both GTK stage rendering and
/// receive-side simulcast / BBB 3.0 SFU viewport reporting.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) struct StagePlan {
    pub(crate) page_size: usize,
    pub(crate) clamped_page: usize,
    pub(crate) total_pages: usize,
    /// Indices into `tiles` promoted to the spotlight / primary stage area.
    pub(crate) spotlight_indices: Vec<usize>,
    /// Indices into `tiles` visible on the current Gallery page (empty outside Gallery).
    pub(crate) visible_gallery_indices: Vec<usize>,
    /// All non-spotlight indices into `tiles` (for strip presence checks).
    pub(crate) all_strip_indices: Vec<usize>,
    /// Indices into `tiles` visible on the current filmstrip page (Speaker / TopStrip / SideBySide).
    pub(crate) visible_strip_indices: Vec<usize>,
    /// Ordered tile indices for Focus mode (`page 0` = screenshare > active speaker > first tile).
    pub(crate) focus_order: Vec<usize>,
}

/// Computes the natural Focus-mode ordering for `tiles` so Page 0 is always the natural spotlight
/// (active screen share > active speaker > first tile) and Pages 1..N cover every remaining camera.
pub(crate) fn compute_focus_order(tiles: &[StageTileInput]) -> Vec<usize> {
    if tiles.is_empty() {
        return Vec::new();
    }
    let default_spot = tiles
        .iter()
        .position(|t| t.is_screenshare)
        .or_else(|| tiles.iter().position(|t| t.is_speaking))
        .unwrap_or(0);
    let mut order = Vec::with_capacity(tiles.len());
    order.push(default_spot);
    for i in 0..tiles.len() {
        if i != default_spot {
            order.push(i);
        }
    }
    order
}

/// Computes the deterministic [`StagePlan`] using default strip capacities (for unit tests or
/// before first layout measurement).
#[cfg(test)]
pub(crate) fn compute_stage_plan(
    mode: LayoutMode,
    stage_content_inline: bool,
    pinned: &[u32],
    stage_page: usize,
    tiles: &[StageTileInput],
    audio_only_count: usize,
) -> StagePlan {
    compute_stage_plan_for_size(
        mode,
        stage_content_inline,
        pinned,
        stage_page,
        tiles,
        audio_only_count,
        0,
        0,
        super::paging::GALLERY_PAGE_SIZE,
    )
}

/// Computes the deterministic [`StagePlan`] using default strip dimensions.
#[allow(clippy::too_many_arguments, dead_code)]
pub(crate) fn compute_stage_plan_for_size(
    mode: LayoutMode,
    stage_content_inline: bool,
    pinned: &[u32],
    stage_page: usize,
    tiles: &[StageTileInput],
    audio_only_count: usize,
    stage_w: u32,
    stage_h: u32,
    max_videos_per_page: usize,
) -> StagePlan {
    compute_stage_plan_for_strip(
        mode,
        stage_content_inline,
        pinned,
        stage_page,
        tiles,
        audio_only_count,
        stage_w,
        stage_h,
        max_videos_per_page,
        DEFAULT_HORIZONTAL_STRIP_HEIGHT,
        DEFAULT_RIGHT_STRIP_WIDTH,
    )
}

/// Computes the deterministic [`StagePlan`] for `mode`, `stage_content_inline`, `pinned`, `stage_page`,
/// `tiles`, `audio_only_count`, live `(stage_w, stage_h)` pixel dimensions, user-dragged strip
/// sizes, and the configured `max_videos_per_page`.
#[allow(clippy::too_many_arguments, dead_code)]
pub(crate) fn compute_stage_plan_for_strip(
    mode: LayoutMode,
    stage_content_inline: bool,
    pinned: &[u32],
    stage_page: usize,
    tiles: &[StageTileInput],
    audio_only_count: usize,
    stage_w: u32,
    stage_h: u32,
    max_videos_per_page: usize,
    horizontal_strip_h: i32,
    right_strip_w: i32,
) -> StagePlan {
    compute_stage_plan_for_strip_with_self(
        mode,
        stage_content_inline,
        false,
        pinned,
        stage_page,
        tiles,
        audio_only_count,
        stage_w,
        stage_h,
        max_videos_per_page,
        horizontal_strip_h,
        right_strip_w,
    )
}

/// Computes the deterministic [`StagePlan`] reserving 1 slot when enlarged self-view is docked
/// into the Gallery grid or filmstrip (`dock_self == true`) so total visible tiles per page never
/// exceed `max_videos_per_page`.
#[allow(clippy::too_many_arguments)]
pub(crate) fn compute_stage_plan_for_strip_with_self(
    mode: LayoutMode,
    stage_content_inline: bool,
    dock_self: bool,
    pinned: &[u32],
    stage_page: usize,
    tiles: &[StageTileInput],
    audio_only_count: usize,
    stage_w: u32,
    stage_h: u32,
    max_videos_per_page: usize,
    horizontal_strip_h: i32,
    right_strip_w: i32,
) -> StagePlan {
    let pinned_visible_count = pinned
        .iter()
        .filter(|&&s| tiles.iter().any(|t| t.ssrc == s))
        .count();
    let spotlight_slots = if mode == LayoutMode::Gallery || mode == LayoutMode::Focus {
        1
    } else if pinned_visible_count > 0 {
        pinned_visible_count + usize::from(stage_content_inline)
    } else {
        1
    };
    let page_size = page_size_for_mode_and_strip_with_self_and_spotlight(
        mode,
        stage_content_inline,
        dock_self,
        spotlight_slots,
        stage_w,
        stage_h,
        max_videos_per_page,
        horizontal_strip_h,
        right_strip_w,
    );
    match mode {
        LayoutMode::Gallery => {
            let (clamped_page, total_pages) = if tiles.is_empty() && !stage_content_inline {
                clamp_page(stage_page, audio_only_count, GALLERY_AVATAR_PAGE_SIZE)
            } else {
                clamp_page(stage_page, tiles.len(), page_size)
            };
            // Always surface active remote Screen Share tiles first on Page 1 in Gallery mode
            // so a presenter's screen share is never buried on Page 2+ in large rooms.
            let mut gallery_order = Vec::with_capacity(tiles.len());
            for (i, t) in tiles.iter().enumerate() {
                if t.is_screenshare {
                    gallery_order.push(i);
                }
            }
            for (i, t) in tiles.iter().enumerate() {
                if !t.is_screenshare {
                    gallery_order.push(i);
                }
            }
            let visible_gallery_indices: Vec<usize> =
                gallery_order[page_range(clamped_page, gallery_order.len(), page_size)].to_vec();
            StagePlan {
                page_size,
                clamped_page,
                total_pages,
                spotlight_indices: Vec::new(),
                visible_gallery_indices,
                all_strip_indices: Vec::new(),
                visible_strip_indices: Vec::new(),
                focus_order: Vec::new(),
            }
        }
        LayoutMode::Speaker
        | LayoutMode::TopStrip
        | LayoutMode::StripLeft
        | LayoutMode::SideBySide
        | LayoutMode::Focus => {
            let pinned_indices: Vec<usize> = pinned
                .iter()
                .filter_map(|&s| tiles.iter().position(|t| t.ssrc == s))
                .collect();
            let focus_order = if mode == LayoutMode::Focus {
                compute_focus_order(tiles)
            } else {
                Vec::new()
            };

            let (spotlight_indices, clamped_page, total_pages) = if !pinned_indices.is_empty() {
                if mode == LayoutMode::Focus {
                    (pinned_indices, 0, 1)
                } else {
                    let strip_len = tiles.len().saturating_sub(pinned_indices.len());
                    let (cp, tp) = clamp_page(stage_page, strip_len, page_size);
                    (pinned_indices, cp, tp)
                }
            } else if stage_content_inline {
                if mode == LayoutMode::Focus {
                    (Vec::new(), 0, 1)
                } else {
                    let (cp, tp) = clamp_page(stage_page, tiles.len(), page_size);
                    (Vec::new(), cp, tp)
                }
            } else if mode == LayoutMode::Focus {
                if !focus_order.is_empty() {
                    let (cp, tp) = clamp_page(stage_page, focus_order.len(), 1);
                    let spot = focus_order.get(cp).copied().into_iter().collect();
                    (spot, cp, tp)
                } else {
                    let (cp, tp) = clamp_page(stage_page, audio_only_count, 1);
                    (Vec::new(), cp, tp)
                }
            } else {
                let spot_idx = tiles
                    .iter()
                    .position(|t| t.is_screenshare)
                    .or_else(|| tiles.iter().position(|t| t.is_speaking))
                    .or_else(|| (!tiles.is_empty()).then_some(0));
                let spot: Vec<usize> = spot_idx.into_iter().collect();
                let strip_len = tiles.len().saturating_sub(spot.len());
                let (cp, tp) = clamp_page(stage_page, strip_len, page_size);
                (spot, cp, tp)
            };

            let all_strip_indices: Vec<usize> = (0..tiles.len())
                .filter(|i| !spotlight_indices.contains(i))
                .collect();
            let visible_strip_indices = if mode == LayoutMode::Focus {
                Vec::new()
            } else {
                let range = page_range(clamped_page, all_strip_indices.len(), page_size);
                all_strip_indices.get(range).unwrap_or(&[]).to_vec()
            };

            StagePlan {
                page_size,
                clamped_page,
                total_pages,
                spotlight_indices,
                visible_gallery_indices: Vec::new(),
                all_strip_indices,
                visible_strip_indices,
                focus_order,
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn make_tiles(n: usize) -> Vec<StageTileInput> {
        (0..n)
            .map(|i| StageTileInput {
                ssrc: 9000 + i as u32,
                is_screenshare: false,
                is_speaking: false,
            })
            .collect()
    }

    #[test]
    fn gallery_plan_pages_19_tiles_into_3_pages_and_clamps() {
        let tiles = make_tiles(19);
        let p0 = compute_stage_plan(LayoutMode::Gallery, false, &[], 0, &tiles, 0);
        assert_eq!((p0.clamped_page, p0.total_pages), (0, 3));
        assert_eq!(p0.visible_gallery_indices, (0..9).collect::<Vec<_>>());

        let p2 = compute_stage_plan(LayoutMode::Gallery, false, &[], 99, &tiles, 0);
        assert_eq!((p2.clamped_page, p2.total_pages), (2, 3));
        assert_eq!(p2.visible_gallery_indices, vec![18]);
    }

    #[test]
    fn focus_plan_places_screenshare_or_speaker_first_and_pages_remaining() {
        let mut tiles = make_tiles(4);
        tiles[2].is_speaking = true;
        let f0 = compute_stage_plan(LayoutMode::Focus, false, &[], 0, &tiles, 0);
        assert_eq!((f0.clamped_page, f0.total_pages), (0, 4));
        assert_eq!(f0.spotlight_indices, vec![2]);

        let f1 = compute_stage_plan(LayoutMode::Focus, false, &[], 1, &tiles, 0);
        assert_eq!(f1.spotlight_indices, vec![0]);

        tiles[3].is_screenshare = true;
        let f_ss = compute_stage_plan(LayoutMode::Focus, false, &[], 0, &tiles, 0);
        assert_eq!(f_ss.spotlight_indices, vec![3]);
    }

    #[test]
    fn speaker_and_side_by_side_plans_paginate_strip_excluding_spotlight() {
        let mut tiles = make_tiles(10);
        tiles[1].is_speaking = true;
        let sp = compute_stage_plan(LayoutMode::Speaker, false, &[], 1, &tiles, 0);
        assert_eq!(sp.spotlight_indices, vec![1]);
        assert_eq!((sp.clamped_page, sp.total_pages), (1, 2));
        // 9 strip tiles -> page 0 has 6, page 1 has 3 (indices 7, 8, 9)
        assert_eq!(sp.visible_strip_indices, vec![7, 8, 9]);
    }

    #[test]
    fn strip_page_size_adapts_dynamically_to_wide_and_tall_windows() {
        let tiles = make_tiles(20);
        // 1920px wide window in Speaker/TopStrip mode fits 8 strip tiles (+ 1 spotlight = 9 default)
        let fhd = compute_stage_plan_for_size(
            LayoutMode::TopStrip,
            false,
            &[],
            0,
            &tiles,
            0,
            1920,
            1080,
            9,
        );
        assert_eq!(fhd.visible_strip_indices.len(), 8);
        assert_eq!(fhd.total_pages, 3); // 19 strip tiles / 8 = 3 pages

        // 2560px QHD wide window with max=16 fits 11 strip tiles (+ 1 spotlight = 12)
        let qhd = compute_stage_plan_for_size(
            LayoutMode::Speaker,
            false,
            &[],
            0,
            &tiles,
            0,
            2560,
            1440,
            16,
        );
        assert_eq!(qhd.visible_strip_indices.len(), 12);
        assert_eq!(qhd.total_pages, 2); // 19 strip tiles / 12 = 2 pages

        // 1080px tall window in Strip Right (SideBySide) fits 8 vertical strip tiles (up to cap)
        let side = compute_stage_plan_for_size(
            LayoutMode::SideBySide,
            false,
            &[],
            0,
            &tiles,
            0,
            1920,
            1080,
            9,
        );
        assert_eq!(side.visible_strip_indices.len(), 8);

        // Configurable Gallery cap (e.g., 16 streams/page) pages 20 tiles into 2 pages (16 + 4)
        let g16 = compute_stage_plan_for_size(
            LayoutMode::Gallery,
            false,
            &[],
            0,
            &tiles,
            0,
            1920,
            1080,
            16,
        );
        assert_eq!(g16.visible_gallery_indices.len(), 16);
        assert_eq!(g16.total_pages, 2);
    }

    #[test]
    fn gallery_mode_prioritizes_remote_screenshare_onto_page_one() {
        let mut tiles = make_tiles(20);
        // Remote screen share arrives last (index 19, which would otherwise land on Page 3)
        tiles[19].is_screenshare = true;
        let p0 =
            compute_stage_plan_for_size(LayoutMode::Gallery, true, &[], 0, &tiles, 0, 1280, 800, 9);
        assert_eq!(p0.visible_gallery_indices.first().copied(), Some(19));
        assert_eq!(p0.visible_gallery_indices.len(), 8); // 8 video tiles + 1 inline whiteboard = 9
    }

    #[test]
    fn gallery_docked_self_reserves_last_slot_on_every_page_respecting_max_videos() {
        let tiles = make_tiles(19);
        // max_videos_per_page = 9 with enlarged self-view docked -> 8 remote + 1 self = 9 (never 10!)
        let p0 = compute_stage_plan_for_strip_with_self(
            LayoutMode::Gallery,
            false,
            true,
            &[],
            0,
            &tiles,
            0,
            1920,
            1080,
            9,
            DEFAULT_HORIZONTAL_STRIP_HEIGHT,
            DEFAULT_RIGHT_STRIP_WIDTH,
        );
        let p1 = compute_stage_plan_for_strip_with_self(
            LayoutMode::Gallery,
            false,
            true,
            &[],
            1,
            &tiles,
            0,
            1920,
            1080,
            9,
            DEFAULT_HORIZONTAL_STRIP_HEIGHT,
            DEFAULT_RIGHT_STRIP_WIDTH,
        );
        let p2 = compute_stage_plan_for_strip_with_self(
            LayoutMode::Gallery,
            false,
            true,
            &[],
            2,
            &tiles,
            0,
            1920,
            1080,
            9,
            DEFAULT_HORIZONTAL_STRIP_HEIGHT,
            DEFAULT_RIGHT_STRIP_WIDTH,
        );
        assert_eq!(p0.total_pages, 3);
        assert_eq!(p0.visible_gallery_indices.len(), 8);
        assert_eq!(p1.visible_gallery_indices.len(), 8);
        assert_eq!(p2.visible_gallery_indices.len(), 3);

        // User setting max_videos_per_page = 16 -> 15 remote + 1 self = 16 on Page 1, 4 + 1 = 5 on Page 2
        let p0_16 = compute_stage_plan_for_strip_with_self(
            LayoutMode::Gallery,
            false,
            true,
            &[],
            0,
            &tiles,
            0,
            1920,
            1080,
            16,
            DEFAULT_HORIZONTAL_STRIP_HEIGHT,
            DEFAULT_RIGHT_STRIP_WIDTH,
        );
        assert_eq!(p0_16.total_pages, 2);
        assert_eq!(p0_16.visible_gallery_indices.len(), 15);
    }
}
