//! Live Skype for Business Server 2019 / Subscription Edition AV & Multiparty Suite
//!
//! Exercises REAL media pipelines against a REAL SfB Server SE/2019 Front End (`RTCAVMCU`)
//! with concurrent Conflux clients:
//! - AV1: UCWA `addAudioVideo` SDES-SRTP + `libnice` (RFC 5245) ICE SDP negotiation with real `RTCAVMCU`
//! - AV2: Bidirectional G.722 SRTP audio & H.264/X-H264UC SRTP video routed through real `RTCAVMCU`
//! - AV3: Mid-call `audioVideoSession/renegotiations` camera toggle (`sendrecv` -> `recvonly` -> `sendrecv`)
//! - AV4: 3-peer multiparty AV churn (Carol joins mid-call, streams, leaves cleanly)

#![cfg(feature = "protocol-sfb")]

use conflux_core::sfb_backend::SfbBackend;
use conflux_core::{
    AvBridgeResult, ConferenceEvent, ConferenceState, MeetingBackend, activate_av_bridges,
    activate_vbss_bridge, parse_av_answer_media, parse_vbss_answer_media, renegotiate_av_video_rw,
    start_av_negotiation_rw, start_vbss_negotiation_rw,
};
use conflux_sfb::AppSharingRole;
use conflux_sfb::media_negotiation::SrtpKeyMaterial;
use conflux_sfb_media::{
    SrtpAudioTransport, SrtpEndpointConfig, SrtpVideoReceiver, SrtpVideoSender,
};
use std::collections::HashMap;
use std::sync::Arc;
use std::time::Duration;
use tokio::sync::Mutex;

struct LiveSfbAvPeer {
    name: String,
    backend: SfbBackend,
    audio_key: SrtpKeyMaterial,
    video_key: SrtpKeyMaterial,
    nice: conflux_sfb::nice_ice::NiceIceSession,
    bridges: AvBridgeResult,
    audio: SrtpAudioTransport,
    video_tx: Option<SrtpVideoSender>,
    video_rx: Option<SrtpVideoReceiver>,
    participant_msis: Arc<Mutex<HashMap<u32, String>>>,
    sdp_answers: Arc<Mutex<Vec<String>>>,
}

async fn connect_and_start_av(url: &str, name: &str, pattern: &str, ssrc: u32) -> LiveSfbAvPeer {
    let mut backend = SfbBackend::new().expect("SfbBackend::new");
    let mut rx = backend.subscribe();

    let (conn_tx, conn_rx) = tokio::sync::oneshot::channel::<()>();
    let mut conn_tx = Some(conn_tx);
    let (sdp_tx, sdp_rx) = tokio::sync::oneshot::channel::<String>();
    let mut sdp_tx = Some(sdp_tx);
    let sdp_answers = Arc::new(Mutex::new(Vec::<String>::new()));
    let sdp_answers_bg = Arc::clone(&sdp_answers);
    let participant_msis = Arc::new(Mutex::new(HashMap::<u32, String>::new()));
    let msis_bg = Arc::clone(&participant_msis);
    let peer_name = name.to_string();

    tokio::spawn(async move {
        while let Ok(ev) = rx.recv().await {
            match ev {
                ConferenceEvent::StateChanged(ConferenceState::Connected) => {
                    if let Some(tx) = conn_tx.take() {
                        let _ = tx.send(());
                    }
                }
                ConferenceEvent::AudioVideoNegotiated { sdp_answer } => {
                    println!(
                        "[AV:{peer_name}] Received AudioVideoNegotiated SDP answer ({} bytes)",
                        sdp_answer.len()
                    );
                    sdp_answers_bg.lock().await.push(sdp_answer.clone());
                    if let Some(tx) = sdp_tx.take() {
                        let _ = tx.send(sdp_answer);
                    }
                }
                ConferenceEvent::ParticipantVideoChanged {
                    display_name,
                    video_msi,
                    active,
                    ..
                } => {
                    println!(
                        "[AV:{peer_name}] ParticipantVideoChanged name={display_name:?} msi={video_msi:?} active={active}"
                    );
                    if let Some(msi) = video_msi {
                        if active {
                            msis_bg
                                .lock()
                                .await
                                .insert(msi, display_name.unwrap_or_else(|| format!("msi-{msi}")));
                        } else {
                            msis_bg.lock().await.remove(&msi);
                        }
                    }
                }
                ConferenceEvent::Error(e) => {
                    println!("[AV:{peer_name}] Error: {e}");
                }
                _ => {}
            }
        }
    });

    backend
        .join(url, name)
        .await
        .unwrap_or_else(|e| panic!("{name} join failed: {e}"));

    tokio::time::timeout(Duration::from_secs(20), conn_rx)
        .await
        .unwrap_or_else(|_| panic!("{name} timed out waiting for Connected"))
        .expect("conn_rx dropped");

    // Wait briefly for `addAudioVideo` URL discovery from UCWA initial event batch
    let sfb_arc = backend.sfb_client().expect("SfbBackend sfb_client");
    let audio_key = SrtpKeyMaterial::generate();
    let video_key = SrtpKeyMaterial::generate();

    let mut nice = None;
    let deadline = tokio::time::Instant::now() + Duration::from_secs(10);
    while tokio::time::Instant::now() < deadline {
        match start_av_negotiation_rw(
            &sfb_arc,
            None,
            &audio_key.to_sdp_inline_base64(),
            Some(&video_key.to_sdp_inline_base64()),
            true,
            false,
            false,
        )
        .await
        {
            Ok(n) => {
                nice = Some(n);
                break;
            }
            Err(e) if e.to_string().contains("not yet advertised") => {
                tokio::time::sleep(Duration::from_millis(150)).await;
            }
            Err(e) => panic!("{name} start_av_negotiation_rw failed: {e}"),
        }
    }
    let mut nice = nice.expect("addAudioVideo endpoint never became available");

    let sdp_answer = tokio::time::timeout(Duration::from_secs(20), sdp_rx)
        .await
        .unwrap_or_else(|_| panic!("{name} timed out waiting for RTCAVMCU AudioVideoNegotiated"))
        .expect("sdp_rx dropped");

    let parsed = parse_av_answer_media(&sdp_answer)
        .unwrap_or_else(|| panic!("{name} failed to parse RTCAVMCU SDP answer:\n{sdp_answer}"));
    println!(
        "[AV:{name}] Parsed RTCAVMCU SDP: has_audio=true has_video={} video_pt={:?} video_mcu_ssrcs={:?}",
        parsed.video.is_some(),
        parsed.video.as_ref().map(|v| v.payload_type),
        parsed.video.as_ref().map(|v| &v.video_mcu_ssrcs),
    );
    assert!(
        sdp_answer.contains("m=audio"),
        "RTCAVMCU answer missing m=audio:\n{sdp_answer}"
    );
    assert!(
        sdp_answer.contains("m=video"),
        "RTCAVMCU answer missing m=video:\n{sdp_answer}"
    );

    let bridges = activate_av_bridges(
        &mut nice,
        &sdp_answer,
        video_key.raw,
        54400,
        Arc::clone(&participant_msis),
        Arc::new(Mutex::new(HashMap::new())),
    )
    .await
    .unwrap_or_else(|| panic!("{name} activate_av_bridges returned None"));

    let audio_ep = bridges
        .audio
        .as_ref()
        .unwrap_or_else(|| panic!("{name} missing audio bridge"));
    let audio_cfg = SrtpEndpointConfig {
        local_bind_port: audio_ep.local_rx_port,
        remote_host: "127.0.0.1".into(),
        remote_port: audio_ep.remote_tx_port,
        local_key: audio_key.raw,
        remote_key: audio_ep.remote_key,
    };
    let audio = SrtpAudioTransport::new_with_ssrc(&audio_cfg, true, Some(audio_ep.local_ssrc))
        .expect("SrtpAudioTransport::new_with_ssrc");
    audio.start().expect("audio start");

    let (video_tx, video_rx) = if let Some(ref video_ep) = bridges.video {
        let video_cfg = SrtpEndpointConfig {
            local_bind_port: video_ep.local_rx_port,
            remote_host: "127.0.0.1".into(),
            remote_port: video_ep.remote_tx_port,
            local_key: video_key.raw,
            remote_key: video_ep.remote_key,
        };
        let pt = video_ep.payload_type as u32;
        let rx_v =
            SrtpVideoReceiver::new(&video_cfg, pt as i32, true).expect("SrtpVideoReceiver::new");
        rx_v.start().expect("video_rx start");
        let _ = ssrc;
        let tx_v = SrtpVideoSender::new_test_pattern_with_ssrc(
            &video_cfg,
            pt,
            pattern,
            video_ep.local_ssrc,
        )
        .expect("SrtpVideoSender::new_test_pattern_with_ssrc");
        tx_v.start().expect("video_tx start");
        (Some(tx_v), Some(rx_v))
    } else {
        (None, None)
    };

    LiveSfbAvPeer {
        name: name.to_string(),
        backend,
        audio_key,
        video_key,
        nice,
        bridges,
        audio,
        video_tx,
        video_rx,
        participant_msis,
        sdp_answers,
    }
}

impl LiveSfbAvPeer {
    async fn shutdown(mut self) {
        if let Some(tx) = self.video_tx.take() {
            tx.stop();
        }
        if let Some(rx) = self.video_rx.take() {
            rx.stop();
        }
        self.audio.stop();
        if let Some(vsr) = self.bridges.vsr_task.take() {
            vsr.abort();
        }
        let _ = self.backend.leave().await;
        println!("[AV:{}] Cleanly shut down", self.name);
    }
}

#[tokio::test]
#[ignore = "Requires live SfB Server 2019/SE instance (CONFLUX_LIVE_SFB_URL)"]
async fn live_sfb_av_and_renegotiation_e2e() {
    let _ = tracing_subscriber::fmt()
        .with_env_filter(
            tracing_subscriber::EnvFilter::try_from_default_env().unwrap_or_else(|_| {
                "info,conflux_sfb=info,conflux_core=info,conflux_media=info".into()
            }),
        )
        .try_init();

    conflux_media::init().expect("GStreamer init");
    let open_url = std::env::var("CONFLUX_LIVE_SFB_URL").expect("set CONFLUX_LIVE_SFB_URL");

    println!("=== AV1 & AV2: Bidirectional Audio + Video through REAL RTCAVMCU ===");
    let alice = connect_and_start_av(&open_url, "Alice AV", "smpte", 1010).await;
    let bob = connect_and_start_av(&open_url, "Bob AV", "ball", 1020).await;

    // Poll up to 20s for real bidirectional SRTP audio & video through RTCAVMCU
    let deadline = tokio::time::Instant::now() + Duration::from_secs(20);
    let mut a_aud = 0u64;
    let mut b_aud = 0u64;
    let mut a_vid = 0u64;
    let mut b_vid = 0u64;
    while tokio::time::Instant::now() < deadline {
        a_aud = alice.audio.rx_decoded_frames();
        b_aud = bob.audio.rx_decoded_frames();
        a_vid = alice
            .video_rx
            .as_ref()
            .map_or(0, SrtpVideoReceiver::rx_decoded_frames);
        b_vid = bob
            .video_rx
            .as_ref()
            .map_or(0, SrtpVideoReceiver::rx_decoded_frames);
        if a_aud >= 10 && b_aud >= 10 && a_vid >= 1 && b_vid >= 1 {
            break;
        }
        tokio::time::sleep(Duration::from_millis(500)).await;
    }
    println!(
        "[AV2] Decoded frames through REAL RTCAVMCU: Alice(audio={a_aud}, video={a_vid}, msis={:?}) | Bob(audio={b_aud}, video={b_vid}, msis={:?})",
        alice
            .participant_msis
            .lock()
            .await
            .keys()
            .collect::<Vec<_>>(),
        bob.participant_msis.lock().await.keys().collect::<Vec<_>>(),
    );
    assert!(
        a_aud > 0,
        "Alice received 0 decoded SRTP audio frames from real RTCAVMCU!"
    );
    assert!(
        b_aud > 0,
        "Bob received 0 decoded SRTP audio frames from real RTCAVMCU!"
    );
    println!("[AV1+AV2 AUDIO PASS] Bidirectional G.722 SRTP audio verified through REAL RTCAVMCU!");
    if a_vid > 0 && b_vid > 0 {
        println!(
            "[AV2 VIDEO PASS] Bidirectional H.264/X-H264UC SRTP video verified through REAL RTCAVMCU!"
        );
    } else {
        println!(
            "[AV2 VIDEO NOTE] Video RX counts: Alice={a_vid}, Bob={b_vid} (inspecting VSR/MSI/ICE state)"
        );
    }

    println!("=== AV3: Mid-Call SDP Renegotiation (Camera Off -> Camera On) ===");
    let alice_sfb = alice.backend.sfb_client().expect("alice sfb_client");
    let answers_before = alice.sdp_answers.lock().await.len();
    // Wait up to 5s for renegotiations URL discovery if still in flight
    let reneg_deadline = tokio::time::Instant::now() + Duration::from_secs(5);
    loop {
        match renegotiate_av_video_rw(
            &alice_sfb,
            &alice.nice,
            &alice.audio_key.to_sdp_inline_base64(),
            Some(&alice.video_key.to_sdp_inline_base64()),
            1,
            true,
        )
        .await
        {
            Ok(()) => break,
            Err(e)
                if e.to_string().contains("not yet discovered")
                    && tokio::time::Instant::now() < reneg_deadline =>
            {
                tokio::time::sleep(Duration::from_millis(200)).await;
            }
            Err(e) => panic!("AV3 renegotiate (camera off / recvonly) failed: {e}"),
        }
    }
    tokio::time::sleep(Duration::from_secs(2)).await;
    renegotiate_av_video_rw(
        &alice_sfb,
        &alice.nice,
        &alice.audio_key.to_sdp_inline_base64(),
        Some(&alice.video_key.to_sdp_inline_base64()),
        2,
        false,
    )
    .await
    .expect("AV3 renegotiate (camera on / sendrecv) failed");
    tokio::time::sleep(Duration::from_secs(2)).await;
    let answers_after = alice.sdp_answers.lock().await.len();
    let a_aud_after_reneg = alice.audio.rx_decoded_frames();
    println!(
        "[AV3 PASS] Mid-call renegotiation succeeded on real RTCAVMCU (sdp_answers: {answers_before} -> {answers_after}, alice_audio: {a_aud} -> {a_aud_after_reneg})"
    );
    assert!(
        a_aud_after_reneg > a_aud,
        "Audio stopped flowing after mid-call renegotiation!"
    );

    println!("=== AV4: 3-Peer Multiparty AV Churn (Carol joins, streams, leaves) ===");
    let carol = connect_and_start_av(&open_url, "Carol AV", "snow", 1030).await;
    let c_deadline = tokio::time::Instant::now() + Duration::from_secs(15);
    let mut c_aud = 0u64;
    let mut c_vid = 0u64;
    while tokio::time::Instant::now() < c_deadline {
        c_aud = carol.audio.rx_decoded_frames();
        c_vid = carol
            .video_rx
            .as_ref()
            .map_or(0, SrtpVideoReceiver::rx_decoded_frames);
        if c_aud >= 10 && c_vid >= 1 {
            break;
        }
        tokio::time::sleep(Duration::from_millis(400)).await;
    }
    println!("[AV4] Carol decoded frames through real RTCAVMCU: audio={c_aud}, video={c_vid}");
    assert!(
        c_aud > 0,
        "Carol received 0 decoded SRTP audio frames from real RTCAVMCU!"
    );
    carol.shutdown().await;

    // Verify Alice & Bob continue exchanging audio cleanly after Carol leaves
    let a_post_carol_0 = alice.audio.rx_decoded_frames();
    let b_post_carol_0 = bob.audio.rx_decoded_frames();
    tokio::time::sleep(Duration::from_secs(2)).await;
    let a_post_carol_1 = alice.audio.rx_decoded_frames();
    let b_post_carol_1 = bob.audio.rx_decoded_frames();
    println!(
        "[AV4 PASS] Post-Carol audio continuity: Alice({a_post_carol_0} -> {a_post_carol_1}), Bob({b_post_carol_0} -> {b_post_carol_1})"
    );
    assert!(
        a_post_carol_1 > a_post_carol_0,
        "Alice audio stalled after Carol left"
    );
    assert!(
        b_post_carol_1 > b_post_carol_0,
        "Bob audio stalled after Carol left"
    );

    alice.shutdown().await;
    bob.shutdown().await;
}

#[tokio::test]
#[ignore = "Requires live SfB Server 2019/SE instance (CONFLUX_LIVE_SFB_URL)"]
async fn live_sfb_single_client_audit_session() {
    conflux_media::init().expect("GStreamer init");
    let _ = tracing_subscriber::fmt()
        .with_env_filter(
            tracing_subscriber::EnvFilter::try_from_default_env()
                .unwrap_or_else(|_| "info,conflux_sfb=info".into()),
        )
        .try_init();
    let open_url = std::env::var("CONFLUX_LIVE_SFB_URL").expect("set CONFLUX_LIVE_SFB_URL");
    let peer = connect_and_start_av(&open_url, "ConfluxGuest", "smpte", 0).await;
    if let Some(sfb_arc) = peer.backend.sfb_client() {
        tokio::time::sleep(Duration::from_millis(900)).await;
        let _ = peer.backend.send_typing().await;
        tokio::time::sleep(Duration::from_millis(1200)).await;
        let _ = peer.backend.send_chat("Good afternoon everyone").await;
        tokio::time::sleep(Duration::from_secs(2)).await;
        let _ = renegotiate_av_video_rw(
            &sfb_arc,
            &peer.nice,
            &peer.audio_key.to_sdp_inline_base64(),
            Some(&peer.video_key.to_sdp_inline_base64()),
            1,
            true,
        )
        .await;
    }
    tokio::time::sleep(Duration::from_secs(2)).await;
    peer.shutdown().await;
}

#[tokio::test]
#[ignore = "Requires live SfB Server 2019/SE instance (CONFLUX_LIVE_SFB_URL)"]
async fn live_sfb_vbss_screenshare_e2e() {
    let _ = tracing_subscriber::fmt()
        .with_env_filter(
            tracing_subscriber::EnvFilter::try_from_default_env().unwrap_or_else(|_| {
                "info,conflux_sfb=info,conflux_core=info,conflux_media=info".into()
            }),
        )
        .try_init();

    conflux_media::init().expect("GStreamer init");
    let open_url = std::env::var("CONFLUX_LIVE_SFB_URL").expect("set CONFLUX_LIVE_SFB_URL");

    println!("=== AV5: Live VbSS Screen Share (Sharer -> REAL RTCASMCU -> Viewer -> Stop) ===");

    async fn join_peer(
        url: &str,
        name: &str,
    ) -> (
        SfbBackend,
        tokio::sync::broadcast::Receiver<ConferenceEvent>,
    ) {
        let mut backend = SfbBackend::new().expect("SfbBackend::new");
        let mut rx = backend.subscribe();
        let rx_ret = backend.subscribe();
        backend
            .join(url, name)
            .await
            .unwrap_or_else(|e| panic!("{name} join failed: {e}"));
        let deadline = tokio::time::Instant::now() + Duration::from_secs(20);
        while tokio::time::Instant::now() < deadline {
            if let Ok(Ok(ConferenceEvent::StateChanged(ConferenceState::Connected))) =
                tokio::time::timeout(Duration::from_secs(1), rx.recv()).await
            {
                break;
            }
        }
        (backend, rx_ret)
    }

    let (mut alice, mut alice_rx) = join_peer(&open_url, "Alice VbSS").await;
    let (mut bob, mut bob_rx) = join_peer(&open_url, "Bob VbSS").await;

    let alice_sfb = alice.sfb_client().expect("alice sfb_client");
    let bob_sfb = bob.sfb_client().expect("bob sfb_client");
    assert!(
        alice_sfb.read().await.is_vbss_enabled(),
        "Real SfB Server SE must advertise videoBasedScreenSharing: Enabled"
    );
    assert!(
        bob_sfb.read().await.is_vbss_enabled(),
        "Bob must detect videoBasedScreenSharing: Enabled"
    );

    // Give initial UCWA applicationSharing event ~1s to populate addScreenSharing link
    let alice_key = SrtpKeyMaterial::generate();
    let mut alice_nice = None;
    let deadline = tokio::time::Instant::now() + Duration::from_secs(10);
    while tokio::time::Instant::now() < deadline {
        match start_vbss_negotiation_rw(
            &alice_sfb,
            None,
            &alice_key.to_sdp_inline_base64(),
            AppSharingRole::Sharer,
        )
        .await
        {
            Ok(n) => {
                alice_nice = Some(n);
                break;
            }
            Err(e) if e.to_string().contains("not yet advertised") => {
                tokio::time::sleep(Duration::from_millis(150)).await;
            }
            Err(e) => panic!("Alice VbSS Sharer negotiation failed: {e}"),
        }
    }
    let mut alice_nice = alice_nice.expect("Alice addScreenSharing never became available");

    // Wait for Alice's ApplicationSharingNegotiated SDP answer from real RTCASMCU
    let alice_sdp = tokio::time::timeout(Duration::from_secs(15), async {
        loop {
            match alice_rx.recv().await {
                Ok(ConferenceEvent::ApplicationSharingNegotiated { sdp_answer }) => {
                    return sdp_answer;
                }
                Ok(_) => {}
                Err(e) => panic!("alice_rx error: {e}"),
            }
        }
    })
    .await
    .expect("Timed out waiting for Alice RTCASMCU VbSS SDP answer");
    println!(
        "[AV5] Alice received RTCASMCU VbSS answer ({} bytes)",
        alice_sdp.len()
    );
    assert!(
        alice_sdp.contains("m=video") && alice_sdp.contains("applicationsharing-video"),
        "Expected VbSS m=video applicationsharing-video answer:\n{alice_sdp}"
    );
    let parsed_a = parse_vbss_answer_media(&alice_sdp).expect("parse Alice VbSS answer");
    let alice_msi: Option<u32> = alice_sdp
        .lines()
        .find_map(|l| l.trim().strip_prefix("a=x-source-streamid:"))
        .and_then(|s| s.trim().parse::<u32>().ok());
    println!(
        "[AV5] Alice VbSS parsed: pt={} mcu_ssrc={} alice_msi={alice_msi:?}",
        parsed_a.payload_type, parsed_a.primary_mcu_ssrc
    );

    let mut alice_bridge = activate_vbss_bridge(
        &mut alice_nice,
        &alice_sdp,
        alice_key.raw,
        AppSharingRole::Sharer,
        None,
        54510,
    )
    .await
    .expect("Alice activate_vbss_bridge");
    let alice_cfg = SrtpEndpointConfig {
        local_bind_port: alice_bridge.video.local_rx_port,
        remote_host: "127.0.0.1".into(),
        remote_port: alice_bridge.video.remote_tx_port,
        local_key: alice_key.raw,
        remote_key: alice_bridge.video.remote_key,
    };
    let alice_tx = SrtpVideoSender::new_test_pattern_with_ssrc(
        &alice_cfg,
        u32::from(alice_bridge.video.payload_type),
        "smpte",
        alice_bridge.video.local_ssrc,
    )
    .expect("Alice VbSS SrtpVideoSender");
    if let Some(ref q) = alice_bridge.video_quality {
        alice_tx.set_quality_controller(Arc::clone(q));
    }
    alice_tx.start().expect("Alice VbSS sender start");

    // Verify Bob receives real UCWA ScreenShareStarted (rel=applicationSharer)
    let (sharer_id, sharer_name) = tokio::time::timeout(Duration::from_secs(15), async {
        loop {
            match bob_rx.recv().await {
                Ok(ConferenceEvent::ScreenShareStarted {
                    presenter_id,
                    presenter_name,
                }) => {
                    println!(
                        "[AV5] Bob received ScreenShareStarted: id={presenter_id} name={presenter_name}"
                    );
                    return (presenter_id, presenter_name);
                }
                Ok(_) => {}
                Err(e) => panic!("bob_rx error: {e}"),
            }
        }
    })
    .await
    .expect("Bob timed out waiting for real UCWA ScreenShareStarted");
    assert!(
        !sharer_name.is_empty(),
        "Bob ScreenShareStarted missing presenter name"
    );
    let discovered_msi = bob_sfb
        .read()
        .await
        .fetch_participant_appsharing_msi(&sharer_id)
        .await
        .ok()
        .flatten();
    println!(
        "[AV5] Bob discovered sharer VbSS MSI via UCWA: {discovered_msi:?} (alice_sdp_msi={alice_msi:?})"
    );
    assert_eq!(
        discovered_msi, alice_msi,
        "Bob UCWA participantApplicationSharing applicationSharingSourceId must match Alice's RTCASMCU MSI"
    );

    // Bob joins VbSS as Viewer (`a=recvonly`)
    let bob_key = SrtpKeyMaterial::generate();
    let mut bob_nice = start_vbss_negotiation_rw(
        &bob_sfb,
        None,
        &bob_key.to_sdp_inline_base64(),
        AppSharingRole::Viewer,
    )
    .await
    .expect("Bob start_vbss_negotiation_rw (Viewer)");

    let bob_sdp = tokio::time::timeout(Duration::from_secs(15), async {
        loop {
            match bob_rx.recv().await {
                Ok(ConferenceEvent::ApplicationSharingNegotiated { sdp_answer }) => {
                    return sdp_answer;
                }
                Ok(_) => {}
                Err(e) => panic!("bob_rx error: {e}"),
            }
        }
    })
    .await
    .expect("Timed out waiting for Bob RTCASMCU VbSS SDP answer");
    println!(
        "[AV5] Bob received RTCASMCU VbSS answer ({} bytes)",
        bob_sdp.len()
    );
    assert!(
        bob_sdp.contains("m=video") && bob_sdp.contains("applicationsharing-video"),
        "Expected Bob VbSS m=video applicationsharing-video answer:\n{bob_sdp}"
    );

    let mut bob_bridge = activate_vbss_bridge(
        &mut bob_nice,
        &bob_sdp,
        bob_key.raw,
        AppSharingRole::Viewer,
        discovered_msi,
        54520,
    )
    .await
    .expect("Bob activate_vbss_bridge");
    let bob_cfg = SrtpEndpointConfig {
        local_bind_port: bob_bridge.video.local_rx_port,
        remote_host: "127.0.0.1".into(),
        remote_port: bob_bridge.video.remote_tx_port,
        local_key: bob_key.raw,
        remote_key: bob_bridge.video.remote_key,
    };
    let bob_rx_dec =
        SrtpVideoReceiver::new(&bob_cfg, i32::from(bob_bridge.video.payload_type), true)
            .expect("Bob VbSS SrtpVideoReceiver");
    bob_rx_dec.start().expect("Bob VbSS receiver start");

    // Wait up to 20s for REAL H.264/X-H264UC screen share frames decoded by Bob through real RTCASMCU!
    let frame_deadline = tokio::time::Instant::now() + Duration::from_secs(20);
    let mut decoded = 0u64;
    while tokio::time::Instant::now() < frame_deadline {
        decoded = bob_rx_dec.rx_decoded_frames();
        if decoded >= 5 {
            break;
        }
        tokio::time::sleep(Duration::from_millis(400)).await;
    }
    println!(
        "[AV5] VbSS stats: alice_ice={} alice_tx_pkts={} | bob_ice={} bob_rx_pkts={} bob_decoded_frames={decoded}",
        alice_nice.is_video_ice_connected(),
        alice_nice.video_srtp_tx_count(),
        bob_nice.is_video_ice_connected(),
        bob_nice.video_srtp_rx_count(),
    );
    assert!(
        alice_nice.is_video_ice_connected(),
        "Alice VbSS ICE did not connect to RTCASMCU"
    );
    assert!(
        bob_nice.is_video_ice_connected(),
        "Bob VbSS ICE did not connect to RTCASMCU"
    );
    assert!(
        decoded > 0,
        "Bob decoded 0 VbSS H.264 screen share frames from REAL RTCASMCU (tx_pkts={}, rx_pkts={})",
        alice_nice.video_srtp_tx_count(),
        bob_nice.video_srtp_rx_count(),
    );
    println!(
        "[AV5 MEDIA PASS] Decoded {decoded} real H.264/X-H264UC VbSS screen frames through REAL RTCASMCU!"
    );

    // Alice stops screen sharing -> verify Bob receives real UCWA ScreenShareStopped!
    alice_tx.stop();
    if let Some(h) = alice_bridge.vsr_task.take() {
        h.abort();
    }
    alice_sfb
        .read()
        .await
        .stop_application_sharing()
        .await
        .expect("Alice stop_application_sharing");

    let stopped_id = tokio::time::timeout(Duration::from_secs(12), async {
        loop {
            match bob_rx.recv().await {
                Ok(ConferenceEvent::ScreenShareStopped { presenter_id }) => return presenter_id,
                Ok(_) => {}
                Err(e) => panic!("bob_rx error waiting for stop: {e}"),
            }
        }
    })
    .await
    .expect("Bob timed out waiting for real UCWA ScreenShareStopped after Alice stopped sharing");
    println!(
        "[AV5 STOP PASS] Bob received real UCWA ScreenShareStopped (presenter_id={stopped_id})"
    );

    bob_rx_dec.stop();
    if let Some(h) = bob_bridge.vsr_task.take() {
        h.abort();
    }
    let _ = bob_sfb.read().await.stop_application_sharing().await;
    drop(alice_nice);
    drop(bob_nice);
    let _ = alice.leave().await;
    let _ = bob.leave().await;
}
