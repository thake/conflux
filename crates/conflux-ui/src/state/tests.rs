use super::format_breakout_countdown;

#[test]
fn formats_breakout_countdown_mm_ss_and_hh_mm_ss() {
    assert_eq!(format_breakout_countdown(0), "00:00");
    assert_eq!(format_breakout_countdown(5), "00:05");
    assert_eq!(format_breakout_countdown(899), "14:59");
    assert_eq!(format_breakout_countdown(900), "15:00");
    assert_eq!(format_breakout_countdown(3661), "1:01:01");
}

#[test]
fn dropping_unhandled_vbss_media_ready_aborts_vsr_task() {
    use super::UiMsg;
    use conflux_sfb::AppSharingRole;
    use std::sync::Arc;
    use std::sync::atomic::{AtomicBool, Ordering};

    struct DropFlag(Arc<AtomicBool>);
    impl Drop for DropFlag {
        fn drop(&mut self) {
            self.0.store(true, Ordering::SeqCst);
        }
    }

    let rt = tokio::runtime::Builder::new_current_thread()
        .enable_all()
        .build()
        .unwrap();
    let dropped = Arc::new(AtomicBool::new(false));
    let dropped_bg = Arc::clone(&dropped);
    rt.block_on(async move {
        let task = tokio::spawn(async move {
            let _guard = DropFlag(dropped_bg);
            std::future::pending::<()>().await;
        });
        tokio::task::yield_now().await;
        let msg = UiMsg::SessionScoped {
            session_gen: 1,
            msg: Box::new(UiMsg::VbssMediaReady {
                vbss_gen: 0,
                role: AppSharingRole::Sharer,
                local_rx_port: 50000,
                remote_tx_port: 50002,
                local_key: [0u8; 30],
                remote_key: [0u8; 30],
                payload_type: 122,
                local_ssrc: 1001,
                vsr_task: Some(super::AbortOnDropTask::new(task)),
                video_quality: None,
            }),
        };
        drop(msg);
        for _ in 0..10 {
            tokio::task::yield_now().await;
            if dropped.load(Ordering::SeqCst) {
                break;
            }
            tokio::time::sleep(std::time::Duration::from_millis(10)).await;
        }
        assert!(
            dropped.load(Ordering::SeqCst),
            "dropping unhandled UiMsg::VbssMediaReady must abort vsr_task so SrtpRtcpBridge & UDP socket do not leak"
        );
    });
}

#[test]
fn record_recent_speakers_is_noop_when_prefix_unchanged_and_caps_at_16() {
    let mut m = super::MediaState::new_headless();
    assert!(!m.record_recent_speakers(&["   "]));
    assert!(m.record_recent_speakers(&["Alice"]));
    // Repeated steady-state single-speaker heartbeat must be a no-op.
    assert!(!m.record_recent_speakers(&["Alice"]));
    assert!(!m.record_recent_speakers(&["alice"]));
    // Concurrent multi-speaker overlap (`["Alice", "Bob"]`) updates once, then repeated
    // heartbeats with the same active speakers MUST be a no-op (no 2-5 Hz Presenter rebuilds).
    assert!(m.record_recent_speakers(&["Alice", "Bob"]));
    assert!(!m.record_recent_speakers(&["Alice", "Bob"]));
    assert!(!m.record_recent_speakers(&["alice", "BOB"]));
    // Reversing speaker prominence IS a real change.
    assert!(m.record_recent_speakers(&["Bob", "Alice"]));
    assert!(!m.record_recent_speakers(&["Bob", "Alice"]));
    for i in 0..30 {
        assert!(m.record_recent_speakers(&[format!("User {i}")]));
    }
    assert_eq!(m.recent_speakers.len(), 16);
}

#[test]
fn active_reactions_track_roster_vs_transient_and_prune_on_expiry() {
    let mut m = super::MediaState::new_headless();
    m.set_active_reaction("u1", "Alice", "👍", false);
    assert_eq!(
        m.active_reaction_map().get("alice").map(String::as_str),
        Some("👍")
    );
    // Transient (non-roster) reaction must NOT be wiped by a roster update carrying `None`.
    assert!(!m.clear_roster_reaction_if_present("u1"));
    assert_eq!(
        m.active_reaction_map().get("alice").map(String::as_str),
        Some("👍")
    );

    // Roster-synced reaction IS cleared when server reports `None`.
    m.set_active_reaction("u2", "Bob", "👏", true);
    assert_eq!(
        m.active_reaction_map().get("bob").map(String::as_str),
        Some("👏")
    );
    assert!(m.clear_roster_reaction_if_present("u2"));
    assert!(!m.active_reaction_map().contains_key("bob"));

    // Expiry prunes remaining transient reactions cleanly.
    let future = std::time::Instant::now() + std::time::Duration::from_secs(30);
    assert!(m.prune_expired_reactions(future));
    assert!(m.active_reaction_map().is_empty());
}

#[test]
fn auto_pin_screenshare_switches_to_speaker_pins_share_and_restores_gallery_on_stop() {
    use gtk4::{gdk, glib, prelude::Cast};

    let mk_tile = |ssrc: u32, label: &str| super::RemoteTileData {
        ssrc,
        mid: None,
        label: label.to_string(),
        paintable: gdk::MemoryTexture::new(
            2,
            2,
            gdk::MemoryFormat::R8g8b8a8,
            &glib::Bytes::from(&[0u8; 16]),
            8,
        )
        .upcast(),
    };

    // 1. Gallery -> auto-switches to configured pinned_layout (default Strip Bottom / Speaker)
    //    with screenshare pinned, then restores Gallery on stop.
    let mut m = super::MediaState::new_headless();
    m.layout_mode = super::LayoutMode::Gallery;
    m.remote_tiles = vec![
        mk_tile(9001, "Alice"),
        mk_tile(9000, "Echo Bot (Screen Share)"),
    ];
    assert_eq!(
        m.auto_pin_screenshare_tile(9000),
        Some(super::LayoutMode::Speaker)
    );
    assert_eq!(m.layout_mode, super::LayoutMode::Speaker);
    assert_eq!(m.pinned_ssrcs, vec![9000]);
    assert_eq!(
        m.layout_before_auto_screenshare,
        Some(super::LayoutMode::Gallery)
    );

    // Concurrent second screen share preserves first screen-share pin and does not restore early.
    m.remote_tiles.push(mk_tile(9002, "Bob (Screen Share)"));
    assert_eq!(m.auto_pin_screenshare_tile(9002), None);
    assert_eq!(m.pinned_ssrcs, vec![9000, 9002]);
    m.remote_tiles.retain(|t| t.ssrc != 9000);
    m.pinned_ssrcs.retain(|&s| s != 9000);
    assert_eq!(m.maybe_restore_layout_after_screenshare(), None);
    assert_eq!(m.layout_mode, super::LayoutMode::Speaker);

    // Stopping the last screen share restores Gallery cleanly.
    m.remote_tiles.retain(|t| t.ssrc != 9002);
    m.pinned_ssrcs.retain(|&s| s != 9002);
    assert_eq!(
        m.maybe_restore_layout_after_screenshare(),
        Some(super::LayoutMode::Gallery)
    );
    assert_eq!(m.layout_mode, super::LayoutMode::Gallery);
    assert_eq!(m.layout_before_auto_screenshare, None);

    // Custom preferred pinned view (Strip Right / SideBySide) is respected when promoting Gallery.
    m.settings.pinned_layout = "side_by_side".to_string();
    m.remote_tiles.push(mk_tile(9003, "Carol (Screen Share)"));
    assert_eq!(
        m.auto_pin_screenshare_tile(9003),
        Some(super::LayoutMode::SideBySide)
    );
    assert_eq!(m.layout_mode, super::LayoutMode::SideBySide);
    m.remote_tiles.retain(|t| t.ssrc != 9003);
    m.pinned_ssrcs.retain(|&s| s != 9003);
    assert_eq!(
        m.maybe_restore_layout_after_screenshare(),
        Some(super::LayoutMode::Gallery)
    );

    // 2. Existing camera pin in TopStrip yields to incoming screen share while keeping TopStrip.
    m.layout_mode = super::LayoutMode::TopStrip;
    m.pinned_ssrcs = vec![9001];
    m.remote_tiles.push(mk_tile(9000, "Alice (Screen Share)"));
    assert_eq!(m.auto_pin_screenshare_tile(9000), None);
    assert_eq!(m.layout_mode, super::LayoutMode::TopStrip);
    assert_eq!(m.pinned_ssrcs, vec![9000]);
    assert_eq!(m.layout_before_auto_screenshare, None);
}

#[test]
fn pin_rotation_never_evicts_screenshare_until_explicitly_unpinned() {
    use gtk4::{gdk, glib, prelude::Cast};

    let mk_tile = |ssrc: u32, label: &str| super::RemoteTileData {
        ssrc,
        mid: None,
        label: label.to_string(),
        paintable: gdk::MemoryTexture::new(
            2,
            2,
            gdk::MemoryFormat::R8g8b8a8,
            &glib::Bytes::from(&[0u8; 16]),
            8,
        )
        .upcast(),
    };

    let mut m = super::MediaState::new_headless();
    m.layout_mode = super::LayoutMode::Speaker;
    m.remote_tiles = vec![
        mk_tile(9000, "Echo Bot (Screen Share)"),
        mk_tile(9001, "Alice"),
        mk_tile(9002, "Bob"),
        mk_tile(9003, "Carol"),
        mk_tile(9004, "Dave"),
        mk_tile(9005, "Eve"),
    ];
    m.auto_pin_screenshare_tile(9000);
    m.toggle_pin_tile(9001);
    m.toggle_pin_tile(9002);
    m.toggle_pin_tile(9003);
    assert_eq!(m.pinned_ssrcs, vec![9000, 9001, 9002, 9003]);

    // Pinning 4th and 5th cameras rotates out oldest camera pins (9001, 9002), NEVER 9000.
    m.toggle_pin_tile(9004);
    assert_eq!(m.pinned_ssrcs, vec![9000, 9002, 9003, 9004]);
    m.toggle_pin_tile(9005);
    assert_eq!(m.pinned_ssrcs, vec![9000, 9003, 9004, 9005]);

    // Explicitly clicking the screen share unpins it.
    m.toggle_pin_tile(9000);
    assert_eq!(m.pinned_ssrcs, vec![9003, 9004, 9005]);
}

#[test]
fn muted_display_names_ignores_stale_duplicate_when_active_peer_is_unmuted() {
    let mut m = super::MediaState::new_headless();
    m.participant_meta.insert(
        "old-ghost".into(),
        ("Echo Bot".into(), "Attendee · Muted".into(), false),
    );
    m.participant_meta.insert(
        "live-id".into(),
        ("Echo Bot".into(), "Attendee".into(), false),
    );
    m.participant_meta.insert(
        "bob-id".into(),
        ("Bob".into(), "Attendee · Muted".into(), false),
    );
    m.muted_participants.insert("old-ghost".into());
    m.muted_participants.insert("bob-id".into());

    let muted = m.muted_display_names();
    assert!(
        !muted.iter().any(|n| n == "Echo Bot"),
        "active unmuted Echo Bot must not be poisoned by stale muted duplicate ID"
    );
    assert!(
        muted.iter().any(|n| n == "Bob"),
        "genuinely muted participant must still be reported"
    );
}

#[test]
fn desktop_notifications_suppressed_while_local_screen_sharing() {
    assert!(!crate::ui_helpers::effective_desktop_notification_enabled(
        true, true
    ));
    assert!(crate::ui_helpers::effective_desktop_notification_enabled(
        true, false
    ));
    assert!(!crate::ui_helpers::effective_desktop_notification_enabled(
        false, false
    ));
}
