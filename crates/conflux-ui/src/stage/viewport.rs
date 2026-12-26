use super::*;

/// Pure layout-to-viewport calculator for receive-side simulcast (LiveKit Adaptive Stream).
///
/// Maps each remote video tile's `(ssrc, mid)` under the active [`LayoutMode`] to
/// `(mid, phys_width, phys_height, visible, priority)` so SFUs automatically serve:
/// - `HIGH` (`f`) for spotlight / large gallery tiles (`priority = 1`),
/// - `LOW` / `MEDIUM` (`q` / `h`) for filmstrip thumbnails and dense multi-tile grids (`priority = 2`),
/// - paused (`visible = false`, `disabled = true`) for tiles hidden off-stage in `Focus` mode.
#[allow(clippy::too_many_arguments)]
pub(crate) fn compute_remote_tile_viewports(
    mode: LayoutMode,
    stage_w: u32,
    stage_h: u32,
    scale_factor: u32,
    rdp_inline: bool,
    pinned: &[u32],
    screen_share_ssrc: Option<u32>,
    active_speaker_ssrc: Option<u32>,
    presenter_visible: bool,
    tiles: &[(u32, Option<&str>)],
) -> Vec<(String, u32, u32, bool, u32)> {
    let scale = scale_factor.max(1);
    let phys = |v: u32| v.saturating_mul(scale);
    let sw = stage_w.max(320);
    let sh = stage_h.max(240);

    let mut out = Vec::new();
    match mode {
        LayoutMode::Gallery => {
            let total = tiles.len() + usize::from(rdp_inline);
            let cols: u32 = match total {
                0 | 1 => 1,
                2..=4 => 2,
                _ => 3,
            };
            let rows: u32 = (total as u32).div_ceil(cols).max(1);
            let cell_w = phys((sw / cols).max(160));
            let cell_h = phys((sh / rows).max(120));
            for &(ssrc, mid_opt) in tiles {
                if let Some(mid) = mid_opt {
                    let prio = if pinned.contains(&ssrc) { 1 } else { 2 };
                    out.push((mid.to_string(), cell_w, cell_h, true, prio));
                }
            }
        }
        LayoutMode::Speaker | LayoutMode::TopStrip | LayoutMode::SideBySide | LayoutMode::Focus => {
            let pinned_present: Vec<u32> = pinned
                .iter()
                .copied()
                .filter(|&s| tiles.iter().any(|&(ts, _)| ts == s))
                .collect();
            let spotlight_ssrcs: Vec<u32> = if !pinned_present.is_empty() {
                pinned_present
            } else if rdp_inline {
                Vec::new()
            } else {
                screen_share_ssrc
                    .filter(|s| tiles.iter().any(|&(ts, _)| ts == *s))
                    .or_else(|| {
                        active_speaker_ssrc.filter(|s| tiles.iter().any(|&(ts, _)| ts == *s))
                    })
                    .or_else(|| tiles.first().map(|&(s, _)| s))
                    .map(|s| vec![s])
                    .unwrap_or_default()
            };
            let has_strip = mode != LayoutMode::Focus && tiles.len() > spotlight_ssrcs.len();
            let spot_n = ((spotlight_ssrcs.len() + usize::from(rdp_inline)) as u32).max(1);
            let (spot_w, spot_h) = match mode {
                LayoutMode::Speaker | LayoutMode::TopStrip if has_strip => {
                    ((sw / spot_n).max(240), sh.saturating_sub(132).max(180))
                }
                LayoutMode::SideBySide if has_strip => {
                    (sw.saturating_sub(220).max(240) / spot_n, sh.max(180))
                }
                _ => ((sw / spot_n).max(240), sh.max(180)),
            };
            let strip_h = if mode == LayoutMode::SideBySide {
                118
            } else {
                114
            };
            for &(ssrc, mid_opt) in tiles {
                let Some(mid) = mid_opt else {
                    continue;
                };
                if spotlight_ssrcs.contains(&ssrc) {
                    out.push((mid.to_string(), phys(spot_w), phys(spot_h), true, 1));
                } else if mode == LayoutMode::Focus && !presenter_visible {
                    out.push((mid.to_string(), 0, 0, false, 0));
                } else {
                    out.push((mid.to_string(), phys(196), phys(strip_h), true, 2));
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
    let rdp_inline =
        m.rdp_active && m.popout_window.is_none() && !(m.stage_is_whiteboard && m.hide_whiteboard);
    let presenter_visible = m
        .presenter_window
        .as_ref()
        .is_some_and(|pw| pw.is_visible());
    let screen_share_ssrc = m
        .remote_tiles
        .iter()
        .find(|t| crate::state::is_screen_share_tile(t.ssrc, &t.label))
        .map(|t| t.ssrc);
    let active_speaker_ssrc = m.active_speaker_name.as_deref().and_then(|speaker| {
        m.remote_tiles
            .iter()
            .find(|t| t.label.eq_ignore_ascii_case(speaker))
            .map(|t| t.ssrc)
    });
    let tile_refs: Vec<(u32, Option<&str>)> = m
        .remote_tiles
        .iter()
        .map(|t| (t.ssrc, t.mid.as_deref()))
        .collect();
    let reports = compute_remote_tile_viewports(
        m.layout_mode,
        stage_w,
        stage_h,
        scale,
        rdp_inline,
        &m.pinned_ssrcs,
        screen_share_ssrc,
        active_speaker_ssrc,
        presenter_visible,
        &tile_refs,
    );

    let active_mids: std::collections::HashSet<&str> =
        reports.iter().map(|(mid, ..)| mid.as_str()).collect();
    m.last_viewport_reports
        .retain(|mid, _| active_mids.contains(mid.as_str()));

    for (mid, width, height, visible, priority) in reports {
        let key = (width, height, visible, priority);
        if m.last_viewport_reports.get(&mid).copied() == Some(key) {
            continue;
        }
        m.last_viewport_reports.insert(mid.clone(), key);
        let _ = cmd_tx.try_send(conflux_core::WebRtcMediaCommand::SetRemoteVideoViewport {
            mid,
            width,
            height,
            visible,
            priority,
        });
    }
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
            &tiles,
        );
        assert_eq!(dual_pin[0], ("mid_alice".into(), 196, 114, true, 2));
        assert_eq!(dual_pin[1], ("mid_bob".into(), 640, 588, true, 1));
        assert_eq!(dual_pin[2], ("mid_carol".into(), 640, 588, true, 1));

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
            &tiles,
        );
        assert_eq!(focus_active[0], ("mid_alice".into(), 0, 0, false, 0));
        assert_eq!(focus_active[1], ("mid_bob".into(), 1280, 720, true, 1));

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
            &tiles,
        );
        assert_eq!(focus[0], ("mid_alice".into(), 0, 0, false, 0));
        assert_eq!(focus[1], ("mid_bob".into(), 1280, 720, true, 1));
        assert_eq!(focus[2], ("mid_carol".into(), 0, 0, false, 0));

        // Focus mode WITH Presenter Companion visible: off-stage tiles stay alive as thumbnails
        let focus_presenter = compute_remote_tile_viewports(
            LayoutMode::Focus,
            1280,
            720,
            1,
            false,
            &[9001],
            None,
            None,
            true,
            &tiles,
        );
        assert_eq!(focus_presenter[0], ("mid_alice".into(), 196, 114, true, 2));
        assert_eq!(focus_presenter[1], ("mid_bob".into(), 1280, 720, true, 1));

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
            &nine,
        );
        assert_eq!(gallery9.len(), 9);
        assert_eq!(gallery9[0], ("m".into(), 426, 240, true, 2));
    }
}
