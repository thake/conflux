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
    rdp_inline: bool,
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
        rdp_inline,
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
    rdp_inline: bool,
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
        rdp_inline,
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
    rdp_inline: bool,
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
        scale_factor,
        rdp_inline,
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
    scale_factor: u32,
    rdp_inline: bool,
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
    let scale = scale_factor.max(1);
    let phys = |v: u32| v.saturating_mul(scale);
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
        rdp_inline,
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
                + usize::from(rdp_inline)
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
            let spot_n = (plan.spotlight_indices.len() + usize::from(rdp_inline)).max(1);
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
    let scale = stage_container.scale_factor().max(1) as u32;

    let mut m = media.borrow_mut();
    let Some(cmd_tx) = m.webrtc_cmd_tx.clone() else {
        return;
    };
    let rdp_inline = m.is_rdp_inline();
    let presenter_strip_indices: Vec<usize> =
        if let Some(pw) = m.presenter_window.as_ref().filter(|pw| pw.is_visible()) {
            let cam_labels: Vec<(usize, &str)> = m
                .remote_tiles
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
        m.remote_tiles
            .iter()
            .find(|t| t.label.eq_ignore_ascii_case(speaker))
            .map(|t| t.ssrc)
    });
    let popped_ss = if m.popout_window.is_some() && m.screen_popped_out {
        m.remote_tiles
            .iter()
            .find(|t| crate::state::is_screen_share_tile(t.ssrc, &t.label))
            .map(|t| (t.ssrc, t.mid.clone()))
    } else {
        None
    };
    let popped_ss_ssrc = popped_ss.as_ref().map(|(s, _)| *s);
    let tile_refs: Vec<(u32, Option<&str>, bool)> = m
        .remote_tiles
        .iter()
        .filter(|t| popped_ss_ssrc != Some(t.ssrc))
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
        scale,
        rdp_inline,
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
    if let Some((_, Some(pop_mid))) = popped_ss {
        let s = scale.max(1);
        reports.push((pop_mid, 1920 * s, 1080 * s, true, 1));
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
mod tests {
    use super::*;

    #[test]
    fn computes_receive_simulcast_viewports_across_layouts() {
        let tiles = vec![
            (9000u32, Some("mid_alice")),
            (9001u32, Some("mid_bob")),
            (9002u32, Some("mid_carol")),
        ];

        // Speaker mode: first tile spotlight (priority 1, large), others filmstrip thumbnail (196x114 -> LOW q)
        let speaker = compute_remote_tile_viewports(
            LayoutMode::Speaker,
            1280,
            720,
            1,
            false,
            &[],
            None,
            None,
            false,
            &[],
            0,
            9,
            &tiles,
        );
        assert_eq!(speaker[0], ("mid_alice".into(), 1280, 588, true, 1));
        assert_eq!(speaker[1], ("mid_bob".into(), 196, 114, true, 2));
        assert_eq!(speaker[2], ("mid_carol".into(), 196, 114, true, 2));

        // Speaker & Focus mode with active_speaker_ssrc=Bob (9001): Bob gets HD spotlight!
        let speaker_active = compute_remote_tile_viewports(
            LayoutMode::Speaker,
            1280,
            720,
            1,
            false,
            &[],
            None,
            Some(9001),
            false,
            &[],
            0,
            9,
            &tiles,
        );
        assert_eq!(speaker_active[0], ("mid_alice".into(), 196, 114, true, 2));
        assert_eq!(speaker_active[1], ("mid_bob".into(), 1280, 588, true, 1));

        // Multi-sharer: screen share (9002) overrides active speaker webcam (9001) when unpinned,
        // and explicit multi-pin (&[9001, 9002]) gives both pinned tiles spotlight prio=1.
        let ss_spot = compute_remote_tile_viewports(
            LayoutMode::Speaker,
            1280,
            720,
            1,
            false,
            &[],
            Some(9002),
            Some(9001),
            false,
            &[],
            0,
            9,
            &tiles,
        );
        assert_eq!(ss_spot[1], ("mid_bob".into(), 196, 114, true, 2));
        assert_eq!(ss_spot[2], ("mid_carol".into(), 1280, 588, true, 1));
        let dual_pin = compute_remote_tile_viewports(
            LayoutMode::Speaker,
            1280,
            720,
            1,
            false,
            &[9001, 9002],
            Some(9002),
            Some(9000),
            false,
            &[],
            0,
            9,
            &tiles,
        );
        assert_eq!(dual_pin[0], ("mid_alice".into(), 196, 114, true, 2));
        assert_eq!(dual_pin[1], ("mid_bob".into(), 640, 588, true, 1));
        assert_eq!(dual_pin[2], ("mid_carol".into(), 640, 588, true, 1));

        // 4 pinned streams use the same 2x2 Gallery grid geometry (640x294 each on 1280x720)
        let five = vec![
            (9000u32, Some("m0")),
            (9001u32, Some("m1")),
            (9002u32, Some("m2")),
            (9003u32, Some("m3")),
            (9004u32, Some("m4")),
        ];
        let quad_pin = compute_remote_tile_viewports(
            LayoutMode::Speaker,
            1280,
            720,
            1,
            false,
            &[9000, 9001, 9002, 9003],
            None,
            None,
            false,
            &[],
            0,
            9,
            &five,
        );
        assert_eq!(quad_pin[0], ("m0".into(), 640, 294, true, 1));
        assert_eq!(quad_pin[3], ("m3".into(), 640, 294, true, 1));
        assert_eq!(quad_pin[4], ("m4".into(), 196, 114, true, 2));

        let focus_active = compute_remote_tile_viewports(
            LayoutMode::Focus,
            1280,
            720,
            1,
            false,
            &[],
            None,
            Some(9001),
            false,
            &[],
            0,
            9,
            &tiles,
        );
        assert_eq!(focus_active[0], ("mid_alice".into(), 0, 0, false, 0));
        assert_eq!(focus_active[1], ("mid_bob".into(), 1280, 720, true, 1));

        // Focus mode page 1 switches to next camera while pausing the active speaker!
        let focus_page1 = compute_remote_tile_viewports(
            LayoutMode::Focus,
            1280,
            720,
            1,
            false,
            &[],
            None,
            Some(9001),
            false,
            &[],
            1,
            9,
            &tiles,
        );
        assert_eq!(focus_page1[0], ("mid_alice".into(), 1280, 720, true, 1));
        assert_eq!(focus_page1[1], ("mid_bob".into(), 0, 0, false, 0));
        assert_eq!(focus_page1[2], ("mid_carol".into(), 0, 0, false, 0));

        // Focus mode without Presenter Companion: hidden tiles paused (0x0, visible=false)
        let focus = compute_remote_tile_viewports(
            LayoutMode::Focus,
            1280,
            720,
            1,
            false,
            &[9001],
            None,
            None,
            false,
            &[],
            0,
            9,
            &tiles,
        );
        assert_eq!(focus[0], ("mid_alice".into(), 0, 0, false, 0));
        assert_eq!(focus[1], ("mid_bob".into(), 1280, 720, true, 1));
        assert_eq!(focus[2], ("mid_carol".into(), 0, 0, false, 0));

        // Focus mode WITH Presenter Companion visible: ONLY selected presenter strip tiles stay
        // alive as thumbnails while unselected off-stage tiles stay paused!
        let focus_presenter = compute_remote_tile_viewports(
            LayoutMode::Focus,
            1280,
            720,
            1,
            false,
            &[9001],
            None,
            None,
            false,
            &[0],
            0,
            9,
            &tiles,
        );
        assert_eq!(focus_presenter[0], ("mid_alice".into(), 196, 114, true, 2));
        assert_eq!(focus_presenter[1], ("mid_bob".into(), 1280, 720, true, 1));
        assert_eq!(focus_presenter[2], ("mid_carol".into(), 0, 0, false, 0));

        // Dense 9-tile Gallery (3x3): each cell is 426x240 -> MEDIUM (h)
        let nine: Vec<(u32, Option<&str>)> = (1..=9).map(|i| (i, Some("m"))).collect();
        let gallery9 = compute_remote_tile_viewports(
            LayoutMode::Gallery,
            1280,
            720,
            1,
            false,
            &[],
            None,
            None,
            false,
            &[],
            0,
            9,
            &nine,
        );
        assert_eq!(gallery9.len(), 9);
        assert_eq!(gallery9[0], ("m".into(), 426, 240, true, 2));

        // 19-tile Gallery paging: Page 0 shows 0..9 (visible=true), pauses 9..19 (visible=false);
        // Page 1 pauses 0..9 and 18..19, and subscribes ONLY to 9..18!
        let nineteen_mids: Vec<String> = (0..19).map(|i| format!("cam_{i}")).collect();
        let nineteen: Vec<(u32, Option<&str>)> = nineteen_mids
            .iter()
            .enumerate()
            .map(|(i, m)| (9000 + i as u32, Some(m.as_str())))
            .collect();
        let g_p0 = compute_remote_tile_viewports(
            LayoutMode::Gallery,
            1280,
            720,
            1,
            false,
            &[],
            None,
            None,
            false,
            &[],
            0,
            9,
            &nineteen,
        );
        assert_eq!(g_p0.iter().filter(|r| r.3).count(), 9);
        assert!(g_p0[0].3 && g_p0[8].3 && !g_p0[9].3 && !g_p0[18].3);

        // Configurable max_videos_per_page = 16 subscribes 16 tiles in a 4x4 Gallery grid
        let g_p0_16 = compute_remote_tile_viewports(
            LayoutMode::Gallery,
            1280,
            720,
            1,
            false,
            &[],
            None,
            None,
            false,
            &[],
            0,
            16,
            &nineteen,
        );
        assert_eq!(g_p0_16.iter().filter(|r| r.3).count(), 16);
        assert!(g_p0_16[0].3 && g_p0_16[15].3 && !g_p0_16[16].3);

        // Minimal Presenter Mode (`main_window_hidden = true`) with 19 cameras: ONLY the 4
        // presenter-strip tiles stay subscribed; the other 15 cameras are paused!
        let presenter_only = compute_remote_tile_viewports(
            LayoutMode::Gallery,
            1280,
            720,
            1,
            false,
            &[],
            None,
            None,
            true,
            &[2, 5, 11, 17],
            0,
            9,
            &nineteen,
        );
        assert_eq!(presenter_only.iter().filter(|r| r.3).count(), 4);
        assert!(
            presenter_only[2].3
                && presenter_only[5].3
                && presenter_only[11].3
                && presenter_only[17].3
        );
        assert!(!presenter_only[0].3 && !presenter_only[18].3);

        let g_p1 = compute_remote_tile_viewports(
            LayoutMode::Gallery,
            1280,
            720,
            1,
            false,
            &[],
            None,
            None,
            false,
            &[],
            1,
            9,
            &nineteen,
        );
        assert_eq!(g_p1.iter().filter(|r| r.3).count(), 9);
        assert!(!g_p1[0].3 && g_p1[9].3 && g_p1[17].3 && !g_p1[18].3);

        // Speaker / TopStrip filmstrip paging adapts to width (pager now lives in the bottom
        // action row): 1280px fits 6 strip tiles + 1 spotlight = 7 visible; 1920px fits 8 + 1 = 9.
        let sp_p1 = compute_remote_tile_viewports(
            LayoutMode::Speaker,
            1280,
            720,
            1,
            false,
            &[],
            None,
            None,
            false,
            &[],
            1,
            9,
            &nineteen,
        );
        assert_eq!(sp_p1.iter().filter(|r| r.3).count(), 7);
        assert!(sp_p1[0].3 && sp_p1[0].4 == 1); // spotlight always visible
        assert!(!sp_p1[1].3 && sp_p1[7].3 && sp_p1[12].3 && !sp_p1[13].3);

        // Dragging the Speaker strip taller (260px) scales tiles up and reduces visible streams
        let sp_large = compute_remote_tile_viewports_with_strip(
            LayoutMode::Speaker,
            1280,
            720,
            1,
            false,
            &[],
            None,
            None,
            false,
            &[],
            0,
            9,
            260,
            super::paging::DEFAULT_RIGHT_STRIP_WIDTH,
            &nineteen,
        );
        assert!(sp_large.iter().filter(|r| r.3).count() < 7);
        assert!(sp_large[1].1 > 300 && sp_large[1].2 > 200);

        let sp_fhd = compute_remote_tile_viewports(
            LayoutMode::Speaker,
            1920,
            1080,
            1,
            false,
            &[],
            None,
            None,
            false,
            &[],
            0,
            9,
            &nineteen,
        );
        assert_eq!(sp_fhd.iter().filter(|r| r.3).count(), 9);

        // Strip Right (SideBySide) vertical filmstrip paging at 720px tall fits 5 strip + 1 spot = 6
        let sbs_p0 = compute_remote_tile_viewports(
            LayoutMode::SideBySide,
            1280,
            720,
            1,
            false,
            &[],
            None,
            None,
            false,
            &[],
            0,
            9,
            &nineteen,
        );
        assert_eq!(sbs_p0.iter().filter(|r| r.3).count(), 6);
        assert!(sbs_p0[0].3 && sbs_p0[5].3 && !sbs_p0[6].3);

        // Dragging Strip Right wider (380px) enlarges strip tiles and reduces visible count
        let sbs_large = compute_remote_tile_viewports_with_strip(
            LayoutMode::SideBySide,
            1280,
            720,
            1,
            false,
            &[],
            None,
            None,
            false,
            &[],
            0,
            9,
            super::paging::DEFAULT_HORIZONTAL_STRIP_HEIGHT,
            380,
            &nineteen,
        );
        assert!(sbs_large.iter().filter(|r| r.3).count() < 6);
        assert!(sbs_large[1].1 > 300 && sbs_large[1].2 > 180);
    }

    #[test]
    fn full_cmd_channel_does_not_poison_viewport_cache() {
        let (tx, mut rx) = tokio::sync::mpsc::channel(1);
        let mut cache = std::collections::HashMap::new();
        let reports = vec![
            ("mid_0".to_string(), 640, 360, true, 1),
            ("mid_1".to_string(), 320, 180, true, 2),
        ];

        // Channel holds only 1 message: mid_0 succeeds and is cached, mid_1 hits Full and must NOT be cached!
        let sent1 = dispatch_viewport_reports(&tx, &mut cache, reports.clone());
        assert_eq!(sent1, 1);
        assert!(cache.contains_key("mid_0"));
        assert!(
            !cache.contains_key("mid_1"),
            "failed try_send(Full) must not poison last_viewport_reports cache"
        );

        // Drain channel and retry: mid_0 is skipped (already cached), mid_1 is delivered!
        assert!(rx.try_recv().is_ok());
        let sent2 = dispatch_viewport_reports(&tx, &mut cache, reports);
        assert_eq!(sent2, 1);
        assert!(cache.contains_key("mid_1"));
        match rx.try_recv().expect("mid_1 retried") {
            conflux_core::WebRtcMediaCommand::SetRemoteVideoViewport { mid, .. } => {
                assert_eq!(mid, "mid_1");
            }
            other => panic!("unexpected command: {other:?}"),
        }
    }

    #[test]
    fn multi_screenshare_gallery_and_docked_self_strip_viewport_parity() {
        // 10 webcams followed by TWO simultaneous remote screenshares on page 0 (0-indexed):
        // BOTH screenshares must be prioritized onto page 0 with priority 1 (matching
        // `stage/mod.rs` per-tile `is_screenshare`).
        let mut tiles: Vec<(u32, Option<&str>, bool)> =
            (0..10u32).map(|i| (200 + i, Some("cam"), false)).collect();
        tiles.push((100, Some("ss_a"), true));
        tiles.push((101, Some("ss_b"), true));
        let page0 = compute_remote_tile_viewports_detailed(
            LayoutMode::Gallery,
            1280,
            720,
            1,
            false,
            false,
            &[],
            None,
            false,
            &[],
            0,
            9,
            super::paging::DEFAULT_HORIZONTAL_STRIP_HEIGHT,
            super::paging::DEFAULT_RIGHT_STRIP_WIDTH,
            &tiles,
        );
        assert!(
            page0[10].3 && page0[10].4 == 1,
            "first screenshare must be prioritized onto page 0"
        );
        assert!(
            page0[11].3 && page0[11].4 == 1,
            "second screenshare must ALSO be prioritized onto page 0"
        );

        // Single spotlight remote + docked self-view in Speaker mode: `has_strip` must be true
        // so spotlight height subtracts the horizontal strip height.
        let single_no_self = compute_remote_tile_viewports_detailed(
            LayoutMode::Speaker,
            1280,
            720,
            1,
            false,
            false,
            &[],
            None,
            false,
            &[],
            0,
            9,
            super::paging::DEFAULT_HORIZONTAL_STRIP_HEIGHT,
            super::paging::DEFAULT_RIGHT_STRIP_WIDTH,
            &[(10, Some("cam0"), false)],
        );
        let single_with_self = compute_remote_tile_viewports_detailed(
            LayoutMode::Speaker,
            1280,
            720,
            1,
            false,
            true,
            &[],
            None,
            false,
            &[],
            0,
            9,
            super::paging::DEFAULT_HORIZONTAL_STRIP_HEIGHT,
            super::paging::DEFAULT_RIGHT_STRIP_WIDTH,
            &[(10, Some("cam0"), false)],
        );
        assert!(
            single_with_self[0].2 < single_no_self[0].2,
            "docked self-view in strip must reduce spotlight height"
        );
    }
}
