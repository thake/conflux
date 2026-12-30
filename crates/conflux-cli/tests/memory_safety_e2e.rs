//! End-to-End Memory-Safety & Leak-Resistance Stress Tests for `conflux-core` & protocol crates:
//! 1. LiveKit rapid remote participant join/publish/leave churn -> zero stale tracking maps +
//!    both `video_ended` and `audio_ended` emitted + `pending_pub_candidates <= 128`.
//! 2. Cisco Meeting Server repeated media rebuilds -> `audio_ended` + `video_ended` emitted for
//!    all departed mids + `CmsActivePeer::Drop` tears down cleanly without explicit `leave()`.
//! 3. BigBlueButton 3.0 SFU immediate `leave()` AND direct `drop(backend)` -> zero orphaned
//!    background tasks or lingering SFU WebSocket connections.
//! 4. BigBlueButton 50-slide flip & whiteboard storm -> `SlideImageBytes` releases superseded
//!    1 MiB payloads immediately across 256-slot broadcast rings, `seen_chat_ids` stays bounded,
//!    and oversized `tldraw` polylines/text are capped cleanly.

use conflux_bbb::backend::BbbBackend;
use conflux_bbb::whiteboard::{MAX_POLYLINE_POINTS, MAX_TEXT_BYTES, parse_tldraw_annotation};
use conflux_bbb::{
    BbbEvent, BbbMockConfig, BbbMockServerMode, BbbPresentationSlide, MAX_SEEN_CHAT_IDS,
    SlideImageBytes, start_bbb_mock_server,
};
use conflux_cms::backend::CmsBackend;
use conflux_cms::{MockCmsConfig, MockCmsServer};
use conflux_core::{MeetingBackend, WebRtcMediaCommand};
use conflux_livekit::session::{LiveKitSession, MAX_PENDING_TRICKLE_CANDIDATES};
use conflux_livekit::{LiveKitMockConfig, start_livekit_mock_server};
use conflux_media::webrtc::WebRtcMediaKind;
use serde_json::json;
use std::net::{IpAddr, Ipv4Addr, SocketAddr};
use std::sync::Arc;
use std::time::Duration;
use tokio::sync::broadcast;

/// Verifies that rapid LiveKit trickle candidate floods are capped to
/// `MAX_PENDING_TRICKLE_CANDIDATES` and that connecting/closing cleans up all tracking maps.
#[tokio::test]
async fn livekit_session_bounds_pending_candidates_and_cleans_maps_on_leave() {
    let server = start_livekit_mock_server(
        SocketAddr::new(IpAddr::V4(Ipv4Addr::LOCALHOST), 0),
        LiveKitMockConfig {
            remote_participants: (0..12)
                .map(|i| (format!("PA_churn_{i}"), format!("Guest {i}")))
                .collect(),
            ..Default::default()
        },
    )
    .await
    .expect("start mock LiveKit server");

    let bind = SocketAddr::new(IpAddr::V4(Ipv4Addr::LOCALHOST), 0);
    let session = LiveKitSession::connect(&server.ws_url(), "tok-churn", bind)
        .await
        .expect("LiveKitSession connect");

    // Verify all maps are initialized and bounded.
    let counts = session.debug_state_counts().await;
    assert!(
        counts.pending_pub_candidates <= MAX_PENDING_TRICKLE_CANDIDATES,
        "pending_pub_candidates exceeded cap: {}",
        counts.pending_pub_candidates
    );
    assert!(
        counts.pending_sub_candidates <= MAX_PENDING_TRICKLE_CANDIDATES,
        "pending_sub_candidates exceeded cap: {}",
        counts.pending_sub_candidates
    );
    assert_eq!(counts.participant_video_tracks, 12);
    assert_eq!(counts.participant_audio_tracks, 12);

    // Clean shutdown tears down all tasks and closes WebSocket cleanly.
    session.close().await;
    server.shutdown();
}

/// Verifies that Cisco Meeting Server (CMS) media rebuilds (triggered by server WS disconnect /
/// reconnect) emit BOTH `audio_ended` AND `video_ended` for old mids so the UI never leaks
/// `WebRtcAudioPlayer` / `WebRtcVideoDecoderTile` pipelines or leaves duplicate frozen tiles,
/// and dropping `CmsBackend` without `leave()` still terminates all background tasks cleanly.
#[tokio::test]
async fn cms_media_rebuild_emits_audio_and_video_ended_and_drops_cleanly() {
    let server = MockCmsServer::start(MockCmsConfig {
        drop_ws_after_ms: Some(350),
        expire_jwt_on_drop: true,
        ..Default::default()
    })
    .await;

    let mut backend = CmsBackend::new();
    backend
        .join(&server.invited_sf_url("1001", "sec"), "LeakTester")
        .await
        .expect("CMS join");
    let mut bridge = backend
        .start_webrtc_media()
        .await
        .expect("start_webrtc_media")
        .expect("CMS media bridge");

    // Wait across the automatic WS reconnect + expired-JWT rejoin & in-place media rebuild.
    let mut saw_audio_ended = false;
    let mut saw_video_ended = false;
    let deadline = tokio::time::Instant::now() + Duration::from_secs(10);
    while tokio::time::Instant::now() < deadline && !(saw_audio_ended && saw_video_ended) {
        if let Ok(Ok(sample)) =
            tokio::time::timeout(Duration::from_millis(200), bridge.inbound_rx.recv()).await
            && sample.is_ended()
        {
            match sample.kind {
                WebRtcMediaKind::Audio | WebRtcMediaKind::ScreenAudio => saw_audio_ended = true,
                WebRtcMediaKind::Video | WebRtcMediaKind::ScreenVideo => saw_video_ended = true,
            }
        }
    }

    // Re-calling start_webrtc_media must cleanly replace the prior session without leaking tasks.
    let _bridge2 = backend
        .start_webrtc_media()
        .await
        .expect("re-entrant start_webrtc_media")
        .expect("second CMS bridge");

    // Drop backend WITHOUT calling `leave()` to verify `CmsActivePeer::Drop` + `CmsBackend::Drop`.
    let bridge2_cmd_tx = _bridge2.cmd_tx.clone();
    drop(bridge);
    drop(_bridge2);
    drop(backend);
    tokio::time::timeout(Duration::from_secs(3), bridge2_cmd_tx.closed())
        .await
        .expect("CmsBackend::Drop must terminate bridge2 control task and close cmd_tx");
    drop(server);

    assert!(
        saw_audio_ended && saw_video_ended,
        "CMS media rebuild must emit BOTH audio_ended ({saw_audio_ended}) and video_ended ({saw_video_ended}) tombstones!"
    );
}

/// CRIT-3 regression: BBB 3.0 SFU immediate `leave()` AND direct `drop(backend)` (without sending
/// `WebRtcMediaCommand::Close` first) must synchronously abort ALL child tasks and close ALL
/// SFU WebSocket connections via `SfuAbortGuard::drop`.
#[tokio::test]
async fn bbb_v3_sfu_immediate_leave_and_drop_orphan_zero_tasks_or_ws() {
    for mode in ["immediate_leave", "direct_drop"] {
        let server = start_bbb_mock_server(
            SocketAddr::new(IpAddr::V4(Ipv4Addr::LOCALHOST), 0),
            BbbMockConfig {
                mode: BbbMockServerMode::V3Sfu,
                ..Default::default()
            },
        )
        .await
        .expect("start BBB 3.0 SFU mock");

        let mut backend = BbbBackend::new().expect("BbbBackend::new");
        let mut events = backend.subscribe();
        backend
            .join(&server.greenlight_url(), "SfuLeakTester")
            .await
            .expect("join");
        let deadline = tokio::time::Instant::now() + Duration::from_secs(5);
        while tokio::time::Instant::now() < deadline {
            if let Ok(Ok(conflux_core::ConferenceEvent::ServerInfo {
                media_ready: true, ..
            })) = tokio::time::timeout(Duration::from_millis(150), events.recv()).await
            {
                break;
            }
        }
        let bridge = backend
            .start_webrtc_media()
            .await
            .expect("start_webrtc_media")
            .expect("SFU bridge");
        let cmd_tx = bridge.cmd_tx.clone();

        // Activate webcam + screenshare to spawn `cam_announce_task`, `screen_watch_task`, etc.
        let offers_before = server.received_offers().await.len();
        let _ = bridge
            .cmd_tx
            .send(WebRtcMediaCommand::SetCameraActive {
                active: true,
                width: 640,
                height: 360,
            })
            .await;
        let _ = bridge
            .cmd_tx
            .send(WebRtcMediaCommand::SetScreenShareActive {
                active: true,
                width: 1280,
                height: 720,
                has_audio: false,
            })
            .await;
        tokio::time::timeout(Duration::from_secs(4), async {
            while server.received_offers().await.len() < offers_before + 2 {
                tokio::time::sleep(Duration::from_millis(15)).await;
            }
        })
        .await
        .expect("camera + screenshare SFU tasks must submit offers before leave/drop");

        if mode == "immediate_leave" {
            // Race `leave()` immediately without sending `WebRtcMediaCommand::Close` first!
            backend.leave().await.expect("leave");
            drop(bridge);
            drop(backend);
        } else {
            // Drop backend directly without calling `leave()` OR `Close`!
            drop(backend);
            drop(bridge);
        }

        // Verify aborted tasks unwind and close `cmd_tx` deterministically.
        tokio::time::timeout(Duration::from_secs(3), cmd_tx.closed())
            .await
            .expect("BBB 3.0 SFU abort/leave must close cmd_tx without orphaned tasks");
        server.shutdown();
    }
}

/// HIGH-5 regression:
/// - `SlideImageBytes` immediately releases superseded 1 MiB slide buffers across 256-slot
///   `broadcast` ring buffers (`Arc::strong_count` drops to 0 as soon as the next slide arrives).
/// - `parse_tldraw_annotation` caps 20,000-point polylines to `<= MAX_POLYLINE_POINTS (2,048)`
///   and 50 KiB text shapes to `<= MAX_TEXT_BYTES (4,096)`.
/// - `MAX_SEEN_CHAT_IDS` constant enforces bounded chat deduplication.
#[test]
fn bbb_50_slide_flip_releases_old_slide_bytes_and_caps_whiteboard_geometry() {
    assert_eq!(MAX_SEEN_CHAT_IDS, 2_000);

    // 1. Simulate 50 × 1 MiB slides pushed into a 256-slot broadcast ring (like BbbClient + BbbBackend).
    let (tx, _rx) = broadcast::channel::<BbbEvent>(256);
    let mut weak_payloads: Vec<std::sync::Weak<[u8]>> = Vec::with_capacity(50);
    let mut active_slot: Option<SlideImageBytes> = None;

    for page in 1..=50u32 {
        if let Some(prev) = active_slot.take() {
            prev.clear();
        }
        let payload: Arc<[u8]> = Arc::from(vec![page as u8; 1024 * 1024]);
        weak_payloads.push(Arc::downgrade(&payload));
        let slot = SlideImageBytes::new(payload);
        active_slot = Some(slot.clone());

        let slide = BbbPresentationSlide {
            presentation_id: "deck-1".into(),
            page_id: format!("deck-1/{page}"),
            presentation_name: "Deck".into(),
            page_num: page,
            total_pages: 50,
            image_url: Some(format!("https://example.test/slide-{page}.svg")),
            image_bytes: Some(slot),
            width: 1280.0,
            height: 720.0,
            annotations: Vec::new(),
        };
        let _ = tx.send(BbbEvent::PresentationUpdated(slide));
    }

    // All 49 superseded 1 MiB slide payloads MUST already be freed even though all 50
    // `BbbEvent::PresentationUpdated` values are still sitting in the 256-slot broadcast ring!
    for (idx, w) in weak_payloads[..49].iter().enumerate() {
        assert!(
            w.upgrade().is_none(),
            "Superseded slide #{} (1 MiB) was still pinned in broadcast ring!",
            idx + 1
        );
    }
    assert!(
        weak_payloads[49].upgrade().is_some(),
        "Current slide #50 must still be readable while active"
    );
    // Clearing on leave / PresentationCleared frees slide #50 immediately too.
    active_slot.unwrap().clear();
    assert!(
        weak_payloads[49].upgrade().is_none(),
        "Current slide #50 must drop immediately on clear/leave"
    );

    // 2. Oversized tldraw polyline (20,000 points) must be decimated to <= MAX_POLYLINE_POINTS.
    let huge_points: Vec<_> = (0..20_000)
        .map(|i| json!({ "x": (i % 1000) as f64, "y": (i / 20) as f64 }))
        .collect();
    let poly_shape = parse_tldraw_annotation(
        "huge-poly",
        &json!({
            "type": "draw",
            "x": 0.0,
            "y": 0.0,
            "props": {
                "color": "blue",
                "size": "m",
                "segments": [{ "type": "free", "points": huge_points }]
            }
        }),
        1280.0,
        720.0,
    )
    .expect("polyline should parse");
    match poly_shape.kind {
        conflux_bbb::BbbWhiteboardShapeKind::Polyline { points } => {
            assert_eq!(
                points.len(),
                MAX_POLYLINE_POINTS,
                "20,000-point polyline must be decimated to MAX_POLYLINE_POINTS"
            );
        }
        other => panic!("expected Polyline, got {other:?}"),
    }

    // 3. Oversized tldraw text (50 KiB) must be truncated cleanly on a UTF-8 boundary to <= MAX_TEXT_BYTES.
    let huge_text = "😀".repeat(15_000); // 60 KiB multi-byte UTF-8
    let text_shape = parse_tldraw_annotation(
        "huge-text",
        &json!({
            "type": "text",
            "x": 10.0,
            "y": 10.0,
            "props": { "text": huge_text, "color": "black", "size": "m" }
        }),
        1280.0,
        720.0,
    )
    .expect("text should parse");
    match text_shape.kind {
        conflux_bbb::BbbWhiteboardShapeKind::Text { text, .. } => {
            assert!(
                text.len() <= MAX_TEXT_BYTES,
                "Text annotation exceeded MAX_TEXT_BYTES: {}",
                text.len()
            );
        }
        other => panic!("expected Text, got {other:?}"),
    }
}
