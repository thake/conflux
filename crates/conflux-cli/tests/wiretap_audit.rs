//! Helper entrypoints for the Anonymized Wire-Tap Proxy forensic audit (`scripts/run_closed_protocol_wiretap.mjs`).
//!
//! All tests here are `#[ignore]` so `cargo test` never spawns external servers or waits on stdin.

use conflux_cms::backend::CmsBackend;
use conflux_cms::{MockCmsConfig, MockCmsServer};
use conflux_core::{ConferenceEvent, ConferenceState, MeetingBackend};
use conflux_sfb::backend::SfbBackend;
use std::sync::Arc;
use std::time::Duration;

#[tokio::test]
#[ignore = "Invoked by scripts/run_closed_protocol_wiretap.mjs"]
async fn wiretap_mock_cms_server() {
    let offer_handler = Arc::new(|offer_sdp: String| {
        Box::pin(async move {
            let (answer_peer, sdp) = conflux_media::webrtc::WebRtcPeer::accept_offer(
                &offer_sdp,
                std::net::SocketAddr::from(([127, 0, 0, 1], 0)),
            )
            .await
            .ok()?;
            tokio::spawn(async move {
                tokio::time::sleep(Duration::from_secs(30)).await;
                drop(answer_peer);
            });
            Some(sdp)
        }) as std::pin::Pin<Box<dyn std::future::Future<Output = Option<String>> + Send>>
    });

    let mock = MockCmsServer::start(MockCmsConfig {
        expected_numeric_id: Some("5543327".into()),
        expected_passcode: Some("9850559056".into()),
        lobby_delay_ms: None,
        offer_handler: Some(offer_handler),
        ..Default::default()
    })
    .await;

    println!("MOCK_CMS_READY http://{}", mock.addr);
    // Stay alive until terminated by the driver script (max 120s safety cap)
    tokio::time::sleep(Duration::from_secs(120)).await;
    drop(mock);
}

#[tokio::test]
#[ignore = "Invoked by scripts/run_closed_protocol_wiretap.mjs"]
async fn wiretap_conflux_cms_client() {
    let url = std::env::var("CONFLUX_WIRETAP_CMS_URL").expect("set CONFLUX_WIRETAP_CMS_URL");
    let display_name =
        std::env::var("CONFLUX_WIRETAP_NAME").unwrap_or_else(|_| "Alex Weber".into());
    let mut backend = CmsBackend::new();
    let _ = backend.probe(&url).await;
    let mut rx = backend.subscribe();
    backend
        .join(&url, &display_name)
        .await
        .expect("CMS join through wiretap proxy");

    let bridge = backend
        .start_webrtc_media()
        .await
        .expect("CMS start_webrtc_media through wiretap proxy");

    let _ = backend.send_chat("Hello from test session").await;
    let _ = backend.set_raise_hand(true).await;
    tokio::time::sleep(Duration::from_millis(600)).await;
    let _ = backend.set_raise_hand(false).await;
    tokio::time::sleep(Duration::from_millis(400)).await;

    // Drain any buffered events briefly before leaving
    while let Ok(Ok(_)) = tokio::time::timeout(Duration::from_millis(50), rx.recv()).await {}
    drop(bridge);
    backend.leave().await.expect("CMS leave cleanly");
}

#[tokio::test]
#[ignore = "Invoked by scripts/run_closed_protocol_wiretap.mjs"]
async fn wiretap_conflux_sfb_client() {
    let url = std::env::var("CONFLUX_WIRETAP_SFB_URL").expect("set CONFLUX_WIRETAP_SFB_URL");
    let display_name =
        std::env::var("CONFLUX_WIRETAP_NAME").unwrap_or_else(|_| "Alex Weber".into());
    let mut backend = SfbBackend::new().expect("create SfbBackend");
    let _ = backend.probe(&url).await;
    let mut rx = backend.subscribe();
    backend
        .join(&url, &display_name)
        .await
        .expect("SfB join through wiretap proxy");

    // Wait for lobby admission (`Connected`)
    let deadline = tokio::time::Instant::now() + Duration::from_secs(10);
    while tokio::time::Instant::now() < deadline {
        if let Ok(Ok(ConferenceEvent::StateChanged(ConferenceState::Connected))) =
            tokio::time::timeout(Duration::from_millis(300), rx.recv()).await
        {
            break;
        }
    }

    let _ = backend.send_chat("Hello from test session").await;
    let _ = backend.send_typing().await;
    tokio::time::sleep(Duration::from_millis(500)).await;

    // Also exercise SfB AVMCU SDP offer generation if mock exposes addAudioVideo
    if let Some(sfb_client) = conflux_sfb::sfb_client_from_backend(&backend) {
        let key_b64 = "MDEyMzQ1Njc4OWFiY2RlZjAxMjM0NTY3ODlhYmNk";
        let _ = conflux_sfb::start_av_negotiation_rw(
            &sfb_client,
            None,
            key_b64,
            Some(key_b64),
            true,
            false,
            false,
        )
        .await;
    }

    tokio::time::sleep(Duration::from_millis(600)).await;
    backend.leave().await.expect("SfB leave cleanly");
}
