use crate::{ScreenCollector, init_test_env, wait_for};
use conflux_core::bbb_backend::BbbBackend;
use conflux_core::{ConferenceEvent, MeetingBackend, WebRtcMediaCommand};
use conflux_media::webrtc::{SyntheticWebRtcProducer, WebRtcOutboundSample};
use std::sync::Arc;
use std::time::Duration;
use tokio::sync::Mutex;

struct BbbPeer {
    backend: BbbBackend,
    cmd_tx: tokio::sync::mpsc::Sender<WebRtcMediaCommand>,
    outbound_tx: tokio::sync::mpsc::Sender<WebRtcOutboundSample>,
    screen_prod: Option<SyntheticWebRtcProducer>,
    collector: Arc<ScreenCollector>,
    ev_log: Arc<Mutex<Vec<String>>>,
    tasks: Vec<tokio::task::JoinHandle<()>>,
}

impl BbbPeer {
    async fn join(url: &str, name: &str) -> Self {
        let mut backend = BbbBackend::new().expect("BbbBackend::new");
        let mut ev_rx = backend.subscribe();
        backend
            .join(url, name)
            .await
            .unwrap_or_else(|e| panic!("[{name}] BBB join failed: {e}"));

        let mut ready = false;
        let deadline = tokio::time::Instant::now() + Duration::from_secs(15);
        while tokio::time::Instant::now() < deadline {
            if let Ok(Ok(ConferenceEvent::ServerInfo {
                media_ready: true, ..
            })) = tokio::time::timeout(Duration::from_millis(250), ev_rx.recv()).await
                && (backend.inner().livekit_connection_info().await.is_ok()
                    || backend.inner().screenshare_context().await.is_some())
            {
                ready = true;
                break;
            }
        }
        assert!(ready, "[{name}] BBB media bridge did not become ready");

        let ev_log = Arc::new(Mutex::new(Vec::new()));
        let ev_bg = Arc::clone(&ev_log);
        let ev_task = tokio::spawn(async move {
            loop {
                match ev_rx.recv().await {
                    Ok(ConferenceEvent::ScreenShareStarted {
                        presenter_id,
                        presenter_name,
                    }) => {
                        ev_bg.lock().await.push(format!(
                            "ScreenShareStarted({presenter_id}:{presenter_name})"
                        ));
                    }
                    Ok(ConferenceEvent::ScreenShareStopped { presenter_id }) => {
                        ev_bg
                            .lock()
                            .await
                            .push(format!("ScreenShareStopped({presenter_id})"));
                    }
                    Ok(ConferenceEvent::ScreenShareFailed { reason }) => {
                        ev_bg
                            .lock()
                            .await
                            .push(format!("ScreenShareFailed({reason})"));
                    }
                    Ok(ConferenceEvent::CapabilitiesChanged(caps)) => {
                        ev_bg
                            .lock()
                            .await
                            .push(format!("Caps(screenshare={})", caps.screenshare));
                    }
                    Err(tokio::sync::broadcast::error::RecvError::Lagged(_)) => continue,
                    Err(tokio::sync::broadcast::error::RecvError::Closed) => break,
                    _ => {}
                }
            }
        });

        let bridge = backend
            .start_webrtc_media()
            .await
            .unwrap_or_else(|e| panic!("[{name}] start_webrtc_media failed: {e}"))
            .expect("ConferenceMediaBridge");
        let (collector, col_task) = ScreenCollector::spawn(bridge.inbound_rx);

        Self {
            backend,
            cmd_tx: bridge.cmd_tx,
            outbound_tx: bridge.outbound_tx,
            screen_prod: None,
            collector,
            ev_log,
            tasks: vec![ev_task, col_task],
        }
    }

    async fn start_share(&mut self, pattern: &str) {
        if let Some(mut p) = self.screen_prod.take() {
            p.stop();
        }
        let prod = SyntheticWebRtcProducer::start_screenshare_with_pattern(
            self.outbound_tx.clone(),
            1280,
            720,
            15,
            pattern,
        )
        .expect("screenshare producer");
        self.screen_prod = Some(prod);
        self.cmd_tx
            .send(WebRtcMediaCommand::SetScreenShareActive {
                active: true,
                width: 1280,
                height: 720,
                has_audio: false,
            })
            .await
            .expect("send SetScreenShareActive(true)");
    }

    async fn stop_share(&mut self) {
        if let Some(mut p) = self.screen_prod.take() {
            p.stop();
        }
        let _ = self
            .cmd_tx
            .send(WebRtcMediaCommand::SetScreenShareActive {
                active: false,
                width: 0,
                height: 0,
                has_audio: false,
            })
            .await;
    }

    async fn shutdown(mut self) {
        self.stop_share().await;
        let _ = self.cmd_tx.send(WebRtcMediaCommand::Close).await;
        for t in self.tasks {
            t.abort();
        }
        let _ = self.backend.leave().await;
    }
}

async fn run_bbb_takeover_suite(tag: &str) {
    let out_dir = init_test_env(tag);
    let url_a = std::env::var("CONFLUX_TAKEOVER_URL_ALICE")
        .expect("CONFLUX_TAKEOVER_URL_ALICE must be set");
    let url_b =
        std::env::var("CONFLUX_TAKEOVER_URL_BOB").expect("CONFLUX_TAKEOVER_URL_BOB must be set");

    let mut alice = BbbPeer::join(&url_a, "Alice Mod").await;
    let mut bob = BbbPeer::join(&url_b, "Bob Mod").await;
    tokio::time::sleep(Duration::from_secs(2)).await;

    // Phase 1: Alice starts sharing screen -> Bob decodes Alice's screen share
    println!("[{tag}][P1] Alice starting 1280x720 screen share (smpte)...");
    alice.start_share("smpte").await;
    let p1_ok = wait_for(20, || async {
        bob.collector
            .decode_tracks(&out_dir, "p1_bob")
            .await
            .iter()
            .any(|(_, _, w, _, n)| *w >= 640 && *n >= 5)
    })
    .await;
    let p1_tracks = bob.collector.decode_tracks(&out_dir, "p1_bob").await;
    println!(
        "[{tag}][P1] Bob decoded tracks={p1_tracks:?}, bob_events={:?}",
        bob.ev_log.lock().await
    );
    assert!(
        p1_ok,
        "[{tag}][P1] Bob did not decode Alice's initial screen share: {p1_tracks:?}"
    );

    // Phase 2: MID-SHARE TAKEOVER — Bob starts sharing WHILE Alice is STILL sharing!
    println!("[{tag}][P2] Bob taking over screen share WHILE Alice is still active...");
    alice.collector.clear_video().await;
    alice.ev_log.lock().await.clear();
    bob.ev_log.lock().await.clear();
    bob.start_share("ball").await;

    let p2_ok = wait_for(25, || async {
        alice
            .collector
            .decode_tracks(&out_dir, "p2_alice")
            .await
            .iter()
            .any(|(_, _, w, _, n)| *w >= 640 && *n >= 5)
    })
    .await;
    let p2_tracks = alice.collector.decode_tracks(&out_dir, "p2_alice").await;
    let alice_ev_p2 = alice.ev_log.lock().await.clone();
    let bob_ev_p2 = bob.ev_log.lock().await.clone();
    let alice_still_presenter = alice.backend.inner().is_presenter().await;
    let bob_is_presenter = bob.backend.inner().is_presenter().await;
    println!(
        "[{tag}][P2] Alice decoded Bob's takeover tracks={p2_tracks:?}\n  alice_presenter={alice_still_presenter}, bob_presenter={bob_is_presenter}\n  alice_events={alice_ev_p2:?}\n  bob_events={bob_ev_p2:?}"
    );
    assert!(
        !alice_still_presenter && bob_is_presenter,
        "[{tag}][P2] Expected presenter role transfer to Bob (alice={alice_still_presenter}, bob={bob_is_presenter})"
    );
    assert!(
        alice_ev_p2
            .iter()
            .any(|e| e.starts_with("ScreenShareStopped(")),
        "[{tag}][P2] Expected Alice to receive ScreenShareStopped when Bob took over, got {alice_ev_p2:?}"
    );
    assert!(
        p2_ok,
        "[{tag}][P2] Alice did NOT decode Bob's screen share after mid-share takeover! tracks={p2_tracks:?}, events={alice_ev_p2:?}"
    );

    // Phase 3: REVERSE MID-SHARE TAKEOVER — Alice takes back WHILE Bob is still sharing!
    println!("[{tag}][P3] Alice taking back screen share WHILE Bob is still active...");
    bob.collector.clear_video().await;
    bob.ev_log.lock().await.clear();
    alice.ev_log.lock().await.clear();
    alice.start_share("smpte").await;

    let p3_ok = wait_for(25, || async {
        bob.collector
            .decode_tracks(&out_dir, "p3_bob")
            .await
            .iter()
            .any(|(_, _, w, _, n)| *w >= 640 && *n >= 5)
    })
    .await;
    let p3_tracks = bob.collector.decode_tracks(&out_dir, "p3_bob").await;
    let bob_ev_p3 = bob.ev_log.lock().await.clone();
    let alice_is_presenter = alice.backend.inner().is_presenter().await;
    let bob_still_presenter = bob.backend.inner().is_presenter().await;
    println!(
        "[{tag}][P3] Bob decoded Alice's reverse-takeover tracks={p3_tracks:?}\n  alice_presenter={alice_is_presenter}, bob_presenter={bob_still_presenter}\n  bob_events={bob_ev_p3:?}"
    );
    assert!(
        alice_is_presenter && !bob_still_presenter,
        "[{tag}][P3] Expected presenter role transfer back to Alice (alice={alice_is_presenter}, bob={bob_still_presenter})"
    );
    assert!(
        bob_ev_p3
            .iter()
            .any(|e| e.starts_with("ScreenShareStopped(")),
        "[{tag}][P3] Expected Bob to receive ScreenShareStopped on reverse takeover, got {bob_ev_p3:?}"
    );
    assert!(
        p3_ok,
        "[{tag}][P3] Bob did NOT decode Alice's reverse-takeover screen share! tracks={p3_tracks:?}, events={bob_ev_p3:?}"
    );

    alice.shutdown().await;
    bob.shutdown().await;
    println!("[{tag}] === PASS: Live bidirectional mid-share takeover verified! ===");
}

#[tokio::test]
#[ignore = "requires live Docker BBB 3.0 stack (`./docker/bbb-ctl.sh up v3`)"]
async fn live_bbb_30_screenshare_takeover_e2e() {
    run_bbb_takeover_suite("BBB3-TAKEOVER").await;
}

#[tokio::test]
#[ignore = "requires live Docker BBB 4.0 stack (`./docker/bbb-ctl.sh up v4`)"]
async fn live_bbb_40_screenshare_takeover_e2e() {
    run_bbb_takeover_suite("BBB4-TAKEOVER").await;
}
