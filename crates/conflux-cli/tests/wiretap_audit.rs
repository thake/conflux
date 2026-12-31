//! Helper entrypoints for the Anonymized Wire-Tap Proxy forensic audit (`scripts/run_closed_protocol_wiretap.mjs`).
//!
//! All tests here are `#[ignore]` so `cargo test` never spawns external servers or waits on stdin.

use conflux_cms::backend::CmsBackend;
use conflux_cms::{MockCmsConfig, MockCmsServer};
use conflux_core::{ConferenceEvent, ConferenceState, MeetingBackend, WebRtcMediaCommand};
use conflux_sfb::backend::SfbBackend;
use std::collections::HashMap;
use std::sync::Arc;
use std::time::Duration;
use tokio::sync::Mutex;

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

fn sdp_session_key(sdp: &str) -> String {
    for line in sdp.lines() {
        let t = line.trim();
        if let Some(rest) = t.strip_prefix("o=") {
            let mut parts = rest.split_whitespace();
            let _user = parts.next();
            if let Some(sessid) = parts.next() {
                return sessid.to_string();
            }
        }
    }
    "default".to_string()
}

#[tokio::test]
#[ignore = "Invoked by scripts/run_cms_mitm_diff.mjs"]
async fn mitm_mock_cms_r2_server() {
    type PeerSlot = Arc<Mutex<Option<conflux_media::webrtc::WebRtcHandle>>>;
    let peers: Arc<Mutex<HashMap<String, PeerSlot>>> = Arc::new(Mutex::new(HashMap::new()));
    let offer_handler = Arc::new(move |offer_sdp: String| {
        let peers = Arc::clone(&peers);
        Box::pin(async move {
            let key = sdp_session_key(&offer_sdp);
            let slot = {
                let mut map = peers.lock().await;
                Arc::clone(map.entry(key).or_insert_with(|| Arc::new(Mutex::new(None))))
            };
            let mut guard = slot.lock().await;
            if let Some(handle) = guard.as_ref() {
                if let Ok(ans) = handle.accept_reoffer(&offer_sdp).await {
                    return Some(ans);
                }
                *guard = None;
            }
            let (answer_peer, sdp) = conflux_media::webrtc::WebRtcPeer::accept_offer(
                &offer_sdp,
                std::net::SocketAddr::from(([127, 0, 0, 1], 0)),
            )
            .await
            .ok()?;
            *guard = Some(answer_peer.start());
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
    tokio::time::sleep(Duration::from_secs(120)).await;
    drop(mock);
}

#[tokio::test]
#[ignore = "Invoked by scripts/run_cms_mitm_diff.mjs"]
async fn mitm_conflux_cms_full_r2() {
    let url = std::env::var("CONFLUX_WIRETAP_CMS_URL").expect("set CONFLUX_WIRETAP_CMS_URL");
    let display_name =
        std::env::var("CONFLUX_WIRETAP_NAME").unwrap_or_else(|_| "Alex Weber".into());
    let skip_ws_drop = std::env::var("CONFLUX_WIRETAP_SKIP_WS_DROP")
        .ok()
        .is_some_and(|v| matches!(v.trim().to_ascii_lowercase().as_str(), "1" | "true" | "yes"));
    let phase_delay_ms = std::env::var("CONFLUX_WIRETAP_PHASE_DELAY_MS")
        .ok()
        .and_then(|v| v.trim().parse::<u64>().ok())
        .unwrap_or(500)
        .clamp(50, 10_000);
    let phase_delay = Duration::from_millis(phase_delay_ms);

    let _ = conflux_media::init();

    let mut backend = CmsBackend::new();
    let probe = backend
        .probe(&url)
        .await
        .expect("CMS probe through proxy should succeed");
    println!("[r2] probed protocol={}", probe.protocol_id);

    let mut rx = backend.subscribe();
    backend
        .join(&url, &display_name)
        .await
        .expect("CMS join through proxy should succeed");

    // Wait for initial Connected state (tolerating lobby awaitingActivation if present).
    let connect_deadline = tokio::time::Instant::now() + Duration::from_secs(20);
    while tokio::time::Instant::now() < connect_deadline {
        match tokio::time::timeout(Duration::from_millis(250), rx.recv()).await {
            Ok(Ok(ConferenceEvent::StateChanged(ConferenceState::Connected))) => break,
            Ok(Ok(ConferenceEvent::StateChanged(ConferenceState::InLobby))) => {
                println!("[r2] waiting in lobby...");
            }
            Ok(Ok(ConferenceEvent::StateChanged(ConferenceState::Denied { .. }))) => {
                panic!("CMS denied lobby admission");
            }
            Ok(Ok(ConferenceEvent::StateChanged(ConferenceState::Failed(err)))) => {
                panic!("CMS join failed: {err}");
            }
            _ => {}
        }
    }

    let bridge = backend
        .start_webrtc_media()
        .await
        .expect("CMS start_webrtc_media through proxy")
        .expect("CMS backend must return ConferenceMediaBridge");

    let mut inbound_rx = bridge.inbound_rx;
    let inbound_task = tokio::spawn(async move {
        let mut rx_audio = 0usize;
        let mut rx_video = 0usize;
        loop {
            match inbound_rx.recv().await {
                Ok(sample) => {
                    if sample.as_media().is_some() {
                        match sample.kind {
                            conflux_media::webrtc::WebRtcMediaKind::Audio
                            | conflux_media::webrtc::WebRtcMediaKind::ScreenAudio => rx_audio += 1,
                            conflux_media::webrtc::WebRtcMediaKind::Video
                            | conflux_media::webrtc::WebRtcMediaKind::ScreenVideo => rx_video += 1,
                        }
                    }
                }
                Err(tokio::sync::broadcast::error::RecvError::Lagged(_)) => {}
                Err(tokio::sync::broadcast::error::RecvError::Closed) => break,
            }
        }
        (rx_audio, rx_video)
    });

    let producer = conflux_media::webrtc::SyntheticWebRtcProducer::start(
        bridge.outbound_tx.clone(),
        true,
        true,
        640,
        480,
        15,
    )
    .expect("start SyntheticWebRtcProducer");

    // Stabilize initial media & SDP offer/answer.
    tokio::time::sleep(phase_delay.max(Duration::from_millis(400))).await;

    // P3: Mic mute -> unmute
    let _ = bridge
        .cmd_tx
        .send(WebRtcMediaCommand::SetMicMuted(true))
        .await;
    tokio::time::sleep(phase_delay).await;
    let _ = bridge
        .cmd_tx
        .send(WebRtcMediaCommand::SetMicMuted(false))
        .await;
    tokio::time::sleep(phase_delay).await;

    // P4: Camera off -> on
    let _ = bridge
        .cmd_tx
        .send(WebRtcMediaCommand::SetCameraActive {
            active: false,
            width: 640,
            height: 480,
        })
        .await;
    tokio::time::sleep(phase_delay).await;
    let _ = bridge
        .cmd_tx
        .send(WebRtcMediaCommand::SetCameraActive {
            active: true,
            width: 640,
            height: 480,
        })
        .await;
    tokio::time::sleep(phase_delay).await;

    // P5: Screenshare start -> stop (SendOnly <-> RecvOnly SDP re-offers)
    let _ = bridge
        .cmd_tx
        .send(WebRtcMediaCommand::SetScreenShareActive {
            active: true,
            width: 1280,
            height: 720,
            has_audio: false,
        })
        .await;
    tokio::time::sleep(phase_delay.max(Duration::from_millis(800))).await;
    let _ = bridge
        .cmd_tx
        .send(WebRtcMediaCommand::SetScreenShareActive {
            active: false,
            width: 1280,
            height: 720,
            has_audio: false,
        })
        .await;
    tokio::time::sleep(phase_delay.max(Duration::from_millis(600))).await;

    // P7: Chat
    let _ = backend.send_chat("Hello from test session").await;
    tokio::time::sleep(phase_delay).await;

    // P8: Raise / lower hand
    let _ = backend.set_raise_hand(true).await;
    tokio::time::sleep(phase_delay).await;
    let _ = backend.set_raise_hand(false).await;
    tokio::time::sleep(phase_delay).await;

    // P9: Brief wait for WS drop/reconnect recovery if triggered by MITM
    if !skip_ws_drop {
        let mut saw_reconnect = false;
        let mut saw_recovered = false;
        let drop_wait = tokio::time::Instant::now() + Duration::from_millis(1500);
        while tokio::time::Instant::now() < drop_wait {
            match tokio::time::timeout(Duration::from_millis(150), rx.recv()).await {
                Ok(Ok(ConferenceEvent::Error(msg))) if msg.contains("Reconnecting") => {
                    saw_reconnect = true;
                }
                Ok(Ok(ConferenceEvent::StateChanged(ConferenceState::Connected)))
                    if saw_reconnect =>
                {
                    saw_recovered = true;
                    break;
                }
                _ => {}
            }
        }
        if saw_reconnect && !saw_recovered {
            let recover_dl = tokio::time::Instant::now() + Duration::from_secs(5);
            while tokio::time::Instant::now() < recover_dl {
                if let Ok(Ok(ConferenceEvent::StateChanged(ConferenceState::Connected))) =
                    tokio::time::timeout(Duration::from_millis(200), rx.recv()).await
                {
                    saw_recovered = true;
                    break;
                }
            }
        }
        println!("[r2] ws_drop_check saw_reconnect={saw_reconnect} saw_recovered={saw_recovered}");
    }

    // P10: Inspect moderation availability
    let has_moderation = backend.moderation().is_some();
    println!("[r2] moderation_available={has_moderation}");

    // Drain any remaining buffered events briefly before leaving
    while let Ok(Ok(_)) = tokio::time::timeout(Duration::from_millis(50), rx.recv()).await {}

    drop(producer);
    let _ = bridge.cmd_tx.send(WebRtcMediaCommand::Close).await;
    drop(bridge.outbound_tx);
    drop(bridge.cmd_tx);
    backend.leave().await.expect("CMS leave cleanly");

    let (rx_audio, rx_video) = inbound_task.await.unwrap_or((0, 0));
    println!("[r2] finished cleanly (rx_audio={rx_audio}, rx_video={rx_video})");
}
