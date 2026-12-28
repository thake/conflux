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
