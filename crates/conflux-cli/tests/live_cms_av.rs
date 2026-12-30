//! Live end-to-end integration test against a real Cisco Meeting Server (CMS) Web Bridge 3 room.
//!
//! Ignored by default so CI never contacts external networks. Run explicitly with:
//! ```bash
//! CONFLUX_LIVE_CMS_URL="https://<host>/invited.sf?id=<id>&secret=<secret>" \
//!   cargo test -p conflux-core --test live_cms_av -- --ignored --nocapture
//! ```
//! or with a locale+passcode link:
//! ```bash
//! CONFLUX_LIVE_CMS_URL="https://<host>/en-US/meeting/<id>?passcode=<passcode>" \
//!   cargo test -p conflux-core --test live_cms_av -- --ignored --nocapture
//! ```

use conflux_cli::default_registry;
use conflux_core::ConferenceEvent;
use conflux_media::webrtc::WebRtcMediaKind;
use std::time::Duration;

#[tokio::test]
#[ignore = "Requires CONFLUX_LIVE_CMS_URL pointing to a live Cisco Meeting Server Web Bridge 3"]
async fn live_cms_web_bridge_3_join_and_bidirectional_av() {
    let _ = tracing_subscriber::fmt()
        .with_env_filter(
            tracing_subscriber::EnvFilter::try_from_default_env()
                .unwrap_or_else(|_| "info,conflux_cms=debug,conflux_core=debug,str0m=info".into()),
        )
        .try_init();

    let url = std::env::var("CONFLUX_LIVE_CMS_URL")
        .expect("Set CONFLUX_LIVE_CMS_URL to a live CMS Web Bridge 3 meeting URL");

    let reg = default_registry();
    let provider = reg
        .detect(&url)
        .expect("ProtocolRegistry must detect CMS Web Bridge 3 URL");
    let score = provider.matches_url(&url);
    assert_eq!(provider.protocol_id(), "cms");
    println!(
        "[live-cms] Detected provider={} (score={score})",
        provider.display_name()
    );

    let mut backend = provider.create_backend().expect("create CmsBackend");
    let report = backend.probe(&url).await.expect("CMS probe should succeed");
    println!("[live-cms] Probe: {}", report.summary);

    let mut events = backend.subscribe();
    backend
        .join(&url, "Conflux Live Tester")
        .await
        .expect("CMS join should succeed");
    println!("[live-cms] Joined CMS meeting and authenticated WebSocket");

    let mut bridge = backend
        .start_webrtc_media()
        .await
        .expect("start_webrtc_media should succeed")
        .expect("CMS backend must return ConferenceMediaBridge");
    println!("[live-cms] SDP Offer/Answer completed; pumping outbound & awaiting inbound media...");

    // Test Raise Hand & Lower Hand against real CMS Web Bridge 3!
    match backend.set_raise_hand(true).await {
        Ok(()) => println!("[live-cms] set_raise_hand(true) -> 200 OK"),
        Err(e) => println!("[live-cms] set_raise_hand(true) returned: {e}"),
    }

    // Spawn a reader for inbound media samples from the real CMS server.
    let inbound_task = tokio::spawn(async move {
        let mut rx_audio = 0usize;
        let mut rx_video = 0usize;
        let mut rx_bytes = 0usize;
        let deadline = tokio::time::Instant::now() + Duration::from_secs(12);
        while tokio::time::Instant::now() < deadline {
            match tokio::time::timeout(Duration::from_millis(300), bridge.inbound_rx.recv()).await {
                Ok(Ok(sample)) => {
                    let Some((_, data, _)) = sample.as_media() else {
                        continue;
                    };
                    rx_bytes += data.len();
                    match sample.kind {
                        WebRtcMediaKind::Audio | WebRtcMediaKind::ScreenAudio => rx_audio += 1,
                        WebRtcMediaKind::Video | WebRtcMediaKind::ScreenVideo => rx_video += 1,
                    }
                    if rx_audio >= 15 && rx_video >= 5 {
                        break;
                    }
                }
                Ok(Err(tokio::sync::broadcast::error::RecvError::Lagged(_))) => {}
                Ok(Err(tokio::sync::broadcast::error::RecvError::Closed)) => break,
                Err(_) => {}
            }
        }
        (rx_audio, rx_video, rx_bytes)
    });

    // Send REAL GStreamer-encoded Opus audio (440 Hz tone) & SMPTE VP8 video frames!
    let _ = conflux_media::init();
    let _producer = conflux_media::webrtc::SyntheticWebRtcProducer::start(
        bridge.outbound_tx.clone(),
        true,
        true,
        640,
        480,
        15,
    )
    .expect("start SyntheticWebRtcProducer");

    let mut speakers_rx = bridge.speakers_rx;
    let spk_task = tokio::spawn(async move {
        let mut spoke = false;
        let dl = tokio::time::Instant::now() + Duration::from_secs(6);
        while tokio::time::Instant::now() < dl {
            if let Ok(Ok(list)) =
                tokio::time::timeout(Duration::from_millis(300), speakers_rx.recv()).await
                && !list.is_empty()
            {
                println!("[live-cms] Active speakers from CMS: {list:?}");
                spoke = true;
            }
        }
        spoke
    });

    // Drain signaling events (roster, call info, speaking, etc.)
    let mut participants_seen = 0usize;
    let drain_deadline = tokio::time::Instant::now() + Duration::from_secs(6);
    while tokio::time::Instant::now() < drain_deadline {
        if let Ok(Ok(ev)) = tokio::time::timeout(Duration::from_millis(200), events.recv()).await {
            match ev {
                ConferenceEvent::ParticipantJoined(p) => {
                    participants_seen += 1;
                    println!(
                        "[live-cms] Participant joined: {} (muted={}, video={}, sharing={}, hand={})",
                        p.display_name,
                        p.audio_muted,
                        p.video_active,
                        p.screen_sharing,
                        p.hand_raised
                    );
                }
                ConferenceEvent::ParticipantUpdated(p) => {
                    println!(
                        "[live-cms] Participant updated: {} (muted={}, video={}, sharing={}, hand={})",
                        p.display_name,
                        p.audio_muted,
                        p.video_active,
                        p.screen_sharing,
                        p.hand_raised
                    );
                }
                ConferenceEvent::ServerInfo { detail, .. } => {
                    println!("[live-cms] ServerInfo: {detail}");
                }
                ConferenceEvent::Error(e) => {
                    println!("[live-cms] Event error: {e}");
                }
                _ => {}
            }
        }
    }

    let (rx_audio, rx_video, rx_bytes) = inbound_task.await.expect("inbound task");
    let saw_speaking = spk_task.await.unwrap_or(false);
    drop(_producer);
    println!(
        "[live-cms] Received from real CMS: rx_audio={rx_audio}, rx_video={rx_video}, rx_bytes={rx_bytes}, participants_seen={participants_seen}, saw_speaking={saw_speaking}"
    );

    backend.leave().await.expect("CMS leave should succeed");
    assert!(
        rx_audio > 0 || rx_video > 0,
        "Expected real inbound audio or video packets from CMS Web Bridge 3 over DTLS-SRTP (got audio={rx_audio}, video={rx_video})"
    );
}
