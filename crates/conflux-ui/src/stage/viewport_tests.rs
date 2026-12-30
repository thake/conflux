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
        presenter_only[2].3 && presenter_only[5].3 && presenter_only[11].3 && presenter_only[17].3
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
        1.0,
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
        1.0,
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
        1.0,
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
