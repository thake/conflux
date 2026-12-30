use super::*;

/// Pure layout-to-viewport calculator for receive-side simulcast (LiveKit Adaptive Stream)
/// and BBB 3.0 SFU on-demand webcam pagination.
///
/// Maps each remote video tile's `(ssrc, mid)` under the active [`LayoutMode`] and `stage_page`
/// to `(mid, phys_width, phys_height, visible, priority)` so SFUs automatically serve:
/// - `HIGH` (`f`) for spotlight / large gallery tiles (`priority = 1`),
/// - `LOW` / `MEDIUM` (`q` / `h`) for visible filmstrip thumbnails and paged gallery grids (`priority = 2`),
/// - paused (`visible = false`, `disabled = true`) for tiles on other pages or hidden off-stage in `Focus` mode.
#[allow(clippy::too_many_arguments, dead_code)]
pub(crate) fn compute_remote_tile_viewports(
    mode: LayoutMode,
    stage_w: u32,
    stage_h: u32,
    scale_factor: u32,
    stage_content_inline: bool,
    pinned: &[u32],
    screen_share_ssrc: Option<u32>,
    active_speaker_ssrc: Option<u32>,
    main_window_hidden: bool,
    presenter_strip_indices: &[usize],
    stage_page: usize,
    max_videos_per_page: usize,
    tiles: &[(u32, Option<&str>)],
) -> Vec<(String, u32, u32, bool, u32)> {
    compute_remote_tile_viewports_with_strip(
        mode,
        stage_w,
        stage_h,
        scale_factor,
        stage_content_inline,
        pinned,
        screen_share_ssrc,
        active_speaker_ssrc,
        main_window_hidden,
        presenter_strip_indices,
        stage_page,
        max_videos_per_page,
        super::paging::DEFAULT_HORIZONTAL_STRIP_HEIGHT,
        super::paging::DEFAULT_RIGHT_STRIP_WIDTH,
        tiles,
    )
}

#[allow(clippy::too_many_arguments, dead_code)]
pub(crate) fn compute_remote_tile_viewports_with_strip(
    mode: LayoutMode,
    stage_w: u32,
    stage_h: u32,
    scale_factor: u32,
    stage_content_inline: bool,
    pinned: &[u32],
    screen_share_ssrc: Option<u32>,
    active_speaker_ssrc: Option<u32>,
    main_window_hidden: bool,
    presenter_strip_indices: &[usize],
    stage_page: usize,
    max_videos_per_page: usize,
    horizontal_strip_h: i32,
    right_strip_w: i32,
    tiles: &[(u32, Option<&str>)],
) -> Vec<(String, u32, u32, bool, u32)> {
    compute_remote_tile_viewports_with_strip_and_self(
        mode,
        stage_w,
        stage_h,
        scale_factor,
        stage_content_inline,
        false,
        pinned,
        screen_share_ssrc,
        active_speaker_ssrc,
        main_window_hidden,
        presenter_strip_indices,
        stage_page,
        max_videos_per_page,
        horizontal_strip_h,
        right_strip_w,
        tiles,
    )
}

#[allow(clippy::too_many_arguments)]
pub(crate) fn compute_remote_tile_viewports_with_strip_and_self(
    mode: LayoutMode,
    stage_w: u32,
    stage_h: u32,
    scale_factor: u32,
    stage_content_inline: bool,
    dock_self: bool,
    pinned: &[u32],
    screen_share_ssrc: Option<u32>,
    active_speaker_ssrc: Option<u32>,
    main_window_hidden: bool,
    presenter_strip_indices: &[usize],
    stage_page: usize,
    max_videos_per_page: usize,
    horizontal_strip_h: i32,
    right_strip_w: i32,
    tiles: &[(u32, Option<&str>)],
) -> Vec<(String, u32, u32, bool, u32)> {
    let detailed: Vec<(u32, Option<&str>, bool)> = tiles
        .iter()
        .map(|&(ssrc, mid)| (ssrc, mid, screen_share_ssrc == Some(ssrc)))
        .collect();
    compute_remote_tile_viewports_detailed(
        mode,
        stage_w,
        stage_h,
        f64::from(scale_factor.max(1)),
        stage_content_inline,
        dock_self,
        pinned,
        active_speaker_ssrc,
        main_window_hidden,
        presenter_strip_indices,
        stage_page,
        max_videos_per_page,
        horizontal_strip_h,
        right_strip_w,
        &detailed,
    )
}

#[allow(clippy::too_many_arguments)]
pub(crate) fn compute_remote_tile_viewports_detailed(
    mode: LayoutMode,
    stage_w: u32,
    stage_h: u32,
    scale_factor: f64,
    stage_content_inline: bool,
    dock_self: bool,
    pinned: &[u32],
    active_speaker_ssrc: Option<u32>,
    main_window_hidden: bool,
    presenter_strip_indices: &[usize],
    stage_page: usize,
    max_videos_per_page: usize,
    horizontal_strip_h: i32,
    right_strip_w: i32,
    tiles: &[(u32, Option<&str>, bool)],
) -> Vec<(String, u32, u32, bool, u32)> {
    let scale = if scale_factor.is_finite() && scale_factor >= 1.0 {
        scale_factor
    } else {
        1.0
    };
    let phys = |v: u32| ((f64::from(v) * scale).round() as u32).max(1);
    let sw = stage_w.max(320);
    let sh = stage_h.max(240);
    let presenter_set: std::collections::HashSet<usize> =
        presenter_strip_indices.iter().copied().collect();

    // When Minimal Presenter Mode hides the main meeting window, ONLY the 1–4 presenter strip
    // tiles should remain subscribed (preventing >16-camera SFU floods & decoder thrashing).
    if main_window_hidden {
        let mut out = Vec::with_capacity(tiles.len());
        for (idx, &(_, mid_opt, _)) in tiles.iter().enumerate() {
            let Some(mid) = mid_opt else {
                continue;
            };
            if presenter_set.contains(&idx) {
                out.push((mid.to_string(), phys(196), phys(114), true, 2));
            } else {
                out.push((mid.to_string(), 0, 0, false, 0));
            }
        }
        return out;
    }

    let tile_inputs: Vec<super::layout::StageTileInput> = tiles
        .iter()
        .map(|&(ssrc, _, is_screenshare)| super::layout::StageTileInput {
            ssrc,
            is_screenshare,
            is_speaking: active_speaker_ssrc == Some(ssrc),
        })
        .collect();
    let plan = super::layout::compute_stage_plan_for_strip_with_self(
        mode,
        stage_content_inline,
        dock_self,
        pinned,
        stage_page,
        &tile_inputs,
        0,
        stage_w,
        stage_h,
        max_videos_per_page,
        horizontal_strip_h,
        right_strip_w,
    );

    let mut out = Vec::new();
    match mode {
        LayoutMode::Gallery => {
            let visible_set: std::collections::HashSet<usize> =
                plan.visible_gallery_indices.iter().copied().collect();
            let visible_count = plan.visible_gallery_indices.len()
                + usize::from(stage_content_inline)
                + usize::from(dock_self);
            let cols =
                super::paging::optimal_grid_columns(visible_count, sw as i32, sh as i32) as u32;
            let rows: u32 = (visible_count as u32).div_ceil(cols).max(1);
            let cell_w = phys((sw / cols).max(160));
            let cell_h = phys((sh / rows).max(120));
            for (idx, &(ssrc, mid_opt, is_ss)) in tiles.iter().enumerate() {
                if let Some(mid) = mid_opt {
                    if visible_set.contains(&idx) {
                        let prio = if is_ss || pinned.contains(&ssrc) {
                            1
                        } else {
                            2
                        };
                        out.push((mid.to_string(), cell_w, cell_h, true, prio));
                    } else if presenter_set.contains(&idx) {
                        out.push((mid.to_string(), phys(196), phys(114), true, 2));
                    } else {
                        out.push((mid.to_string(), 0, 0, false, 0));
                    }
                }
            }
        }
        LayoutMode::Speaker
        | LayoutMode::TopStrip
        | LayoutMode::StripLeft
        | LayoutMode::SideBySide
        | LayoutMode::Focus => {
            let visible_strip_set: std::collections::HashSet<usize> =
                plan.visible_strip_indices.iter().copied().collect();
            let has_strip =
                mode != LayoutMode::Focus && (!plan.all_strip_indices.is_empty() || dock_self);
            let spot_n = (plan.spotlight_indices.len() + usize::from(stage_content_inline)).max(1);
            let (h_tile_w, h_tile_h) =
                super::paging::horizontal_strip_tile_size(horizontal_strip_h);
            let (r_tile_w, r_tile_h) = super::paging::vertical_strip_tile_size(right_strip_w);
            let (area_w, area_h) = match mode {
                LayoutMode::Speaker | LayoutMode::TopStrip if has_strip => (
                    sw,
                    sh.saturating_sub(horizontal_strip_h.max(96) as u32 + 8)
                        .max(180),
                ),
                LayoutMode::SideBySide | LayoutMode::StripLeft if has_strip => (
                    sw.saturating_sub(right_strip_w.max(160) as u32 + 8)
                        .max(240),
                    sh,
                ),
                _ => (sw, sh),
            };
            let spot_cols =
                super::paging::optimal_grid_columns(spot_n, area_w as i32, area_h as i32) as u32;
            let spot_rows = (spot_n as u32).div_ceil(spot_cols).max(1);
            let spot_w = (area_w / spot_cols).max(240);
            let spot_h = (area_h / spot_rows).max(120);
            let (strip_tile_w, strip_tile_h) =
                if matches!(mode, LayoutMode::SideBySide | LayoutMode::StripLeft) {
                    (r_tile_w as u32, r_tile_h as u32)
                } else {
                    (h_tile_w as u32, h_tile_h as u32)
                };
            for (idx, &(_, mid_opt, _)) in tiles.iter().enumerate() {
                let Some(mid) = mid_opt else {
                    continue;
                };
                if plan.spotlight_indices.contains(&idx) {
                    out.push((mid.to_string(), phys(spot_w), phys(spot_h), true, 1));
                } else if mode == LayoutMode::Focus {
                    if presenter_set.contains(&idx) {
                        out.push((mid.to_string(), phys(196), phys(114), true, 2));
                    } else {
                        out.push((mid.to_string(), 0, 0, false, 0));
                    }
                } else if visible_strip_set.contains(&idx) || presenter_set.contains(&idx) {
                    out.push((
                        mid.to_string(),
                        phys(strip_tile_w),
                        phys(strip_tile_h),
                        true,
                        2,
                    ));
                } else {
                    out.push((mid.to_string(), 0, 0, false, 0));
                }
            }
        }
    }
    out
}

/// Reports any changed remote video tile viewports to the active WebRTC media bridge
/// (`WebRtcMediaCommand::SetRemoteVideoViewport`) so LiveKit / BBB 4.0 Adaptive Stream
/// dynamically selects the optimal receive simulcast layer (`q` / `h` / `f`) or pauses hidden tiles.
pub(crate) fn sync_remote_video_viewports(
    stage_container: &GtkBox,
    media: &Rc<RefCell<MediaState>>,
) {
    let alloc_w = stage_container.width();
    let alloc_h = stage_container.height();
    let stage_w = if alloc_w > 64 { alloc_w as u32 } else { 1280 };
    let stage_h = if alloc_h > 64 { alloc_h as u32 } else { 720 };
    // Use fractional surface scale (GTK 4.12+) so 125%/150% HiDPI reports accurate physical
    // pixel dimensions while keeping layout/pagination planning strictly in logical pixels
    // (100% matching `rebuild_stage()`).
    let frac_scale = stage_container
        .native()
        .and_then(|n| n.surface())
        .map(|s| s.scale())
        .filter(|&sc| sc.is_finite() && sc >= 1.0)
        .unwrap_or_else(|| f64::from(stage_container.scale_factor().max(1)));

    let mut m = media.borrow_mut();
    let Some(cmd_tx) = m.webrtc_cmd_tx.clone() else {
        return;
    };
    let stage_content_inline = m.is_stage_content_inline();
    let popped_ss_ssrc = m.popped_webrtc_screenshare_ssrc();
    let popped_ss_mid = popped_ss_ssrc.and_then(|s| {
        m.remote_tiles
            .iter()
            .find(|t| t.ssrc == s)
            .and_then(|t| t.mid.clone())
    });
    let stage_tiles: Vec<&crate::state::RemoteTileData> = m
        .remote_tiles
        .iter()
        .filter(|t| popped_ss_ssrc != Some(t.ssrc))
        .collect();
    let presenter_strip_indices: Vec<usize> =
        if let Some(pw) = m.presenter_window.as_ref().filter(|pw| pw.is_visible()) {
            let cam_labels: Vec<(usize, &str)> = stage_tiles
                .iter()
                .enumerate()
                .filter(|(_, t)| !crate::state::is_screen_share_tile(t.ssrc, &t.label))
                .map(|(i, t)| (i, t.label.as_str()))
                .collect();
            let roster_names: Vec<&str> = m
                .roster_participants
                .iter()
                .map(|(_, n)| n.as_str())
                .collect();
            crate::presenter_strip::select_presenter_strip_page(
                &cam_labels,
                &roster_names,
                m.active_speaker_name.as_deref(),
                &m.recent_speakers,
                pw.is_speaker_only(),
                pw.current_page(),
                m.settings.max_videos_per_page as usize,
            )
            .video_indices
        } else {
            Vec::new()
        };
    let active_speaker_ssrc = m.active_speaker_name.as_deref().and_then(|speaker| {
        stage_tiles
            .iter()
            .find(|t| t.label.eq_ignore_ascii_case(speaker))
            .map(|t| t.ssrc)
    });
    let tile_refs: Vec<(u32, Option<&str>, bool)> = stage_tiles
        .iter()
        .map(|t| {
            (
                t.ssrc,
                t.mid.as_deref(),
                crate::state::is_screen_share_tile(t.ssrc, &t.label),
            )
        })
        .collect();
    let dock_self = m
        .docked_self_tile
        .as_ref()
        .and_then(|w| w.upgrade())
        .is_some();
    let mut reports = compute_remote_tile_viewports_detailed(
        m.layout_mode,
        stage_w,
        stage_h,
        frac_scale,
        stage_content_inline,
        dock_self,
        &m.pinned_ssrcs,
        active_speaker_ssrc,
        m.main_window_hidden_for_share,
        &presenter_strip_indices,
        m.stage_page,
        m.settings.max_videos_per_page as usize,
        m.horizontal_strip_height,
        m.right_strip_width,
        &tile_refs,
    );
    if let Some(pop_mid) = popped_ss_mid {
        let (pw, ph) = m
            .popout_window
            .as_ref()
            .map(|pop| {
                let ps = pop
                    .native()
                    .and_then(|n| n.surface())
                    .map(|s| s.scale())
                    .filter(|&sc| sc.is_finite() && sc >= 1.0)
                    .unwrap_or_else(|| f64::from(pop.scale_factor().max(1)));
                let w = if pop.width() > 64 {
                    pop.width() as u32
                } else {
                    1280
                };
                let h = if pop.height() > 64 {
                    pop.height() as u32
                } else {
                    720
                };
                (
                    ((f64::from(w) * ps).round() as u32).clamp(320, 3840),
                    ((f64::from(h) * ps).round() as u32).clamp(240, 2160),
                )
            })
            .unwrap_or((1280, 720));
        reports.push((pop_mid, pw, ph, true, 1));
    }

    dispatch_viewport_reports(&cmd_tx, &mut m.last_viewport_reports, reports);
}

/// Dispatches changed viewport reports over `cmd_tx`, recording each entry in `cache` ONLY when
/// `try_send` succeeds so a temporarily full channel never permanently suppresses a retry.
pub(crate) fn dispatch_viewport_reports(
    cmd_tx: &tokio::sync::mpsc::Sender<conflux_core::WebRtcMediaCommand>,
    cache: &mut std::collections::HashMap<String, (u32, u32, bool, u32)>,
    reports: Vec<(String, u32, u32, bool, u32)>,
) -> usize {
    let active_mids: std::collections::HashSet<&str> =
        reports.iter().map(|(mid, ..)| mid.as_str()).collect();
    cache.retain(|mid, _| active_mids.contains(mid.as_str()));

    let mut sent = 0usize;
    for (mid, width, height, visible, priority) in reports {
        let key = (width, height, visible, priority);
        if cache.get(&mid).copied() == Some(key) {
            continue;
        }
        match cmd_tx.try_send(conflux_core::WebRtcMediaCommand::SetRemoteVideoViewport {
            mid: mid.clone(),
            width,
            height,
            visible,
            priority,
        }) {
            Ok(()) => {
                cache.insert(mid, key);
                sent += 1;
            }
            Err(tokio::sync::mpsc::error::TrySendError::Full(_)) => {
                tracing::warn!(
                    %mid,
                    visible,
                    "WebRTC command channel full; deferring viewport update for retry"
                );
            }
            Err(tokio::sync::mpsc::error::TrySendError::Closed(_)) => break,
        }
    }
    sent
}

#[cfg(test)]
#[path = "viewport_tests.rs"]
mod tests;
