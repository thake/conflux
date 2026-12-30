//! Live cross-client interoperability test against an official Windows Skype for Business
//! desktop client (`lync.exe`) connected to the same real SfB Server SE / 2019 meeting.
//!
//! Coordinates deterministic phases with an external Windows VM driver via marker files
//! in `CONFLUX_INTEROP_DIR` (default `/tmp/sfb_win_interop`):
//! 1. Join, roster, bidirectional IM chat + typing indicator, live `RTCAVMCU` G.722 audio +
//!    H.264/`X-H264UC` webcam video (`smpte`) visible inside `lync.exe`.
//! 2. Official Windows `lync.exe` shares its desktop via VbSS (`RTCASMCU`) -> Conflux
//!    discovers `applicationSharingSourceId`, sends `[MS-RTP]` VSR, and decodes real H.264
//!    frames from Microsoft's `RTMediaStack`.
//! 3. Conflux shares its screen via VbSS (`RTCASMCU`) -> official Windows `lync.exe` receives
//!    and renders Conflux's live screen share.

#![cfg(feature = "protocol-sfb")]

use conflux_core::sfb_backend::SfbBackend;
use conflux_core::{
    ConferenceEvent, ConferenceState, MeetingBackend, activate_av_bridges, activate_vbss_bridge,
    start_av_negotiation_rw, start_vbss_negotiation_rw,
};
use conflux_sfb::AppSharingRole;
use conflux_sfb::media_negotiation::SrtpKeyMaterial;
use conflux_sfb_media::{
    SrtpAudioTransport, SrtpEndpointConfig, SrtpVideoReceiver, SrtpVideoSender,
};
use std::collections::HashMap;
use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::time::Duration;
use tokio::sync::Mutex;

fn write_marker(dir: &Path, name: &str, body: &str) {
    std::fs::create_dir_all(dir).expect("create interop marker dir");
    std::fs::write(dir.join(name), body).expect("write interop marker");
}

async fn wait_for_marker(dir: &Path, name: &str, timeout: Duration) -> bool {
    let p = dir.join(name);
    let deadline = tokio::time::Instant::now() + timeout;
    while tokio::time::Instant::now() < deadline {
        if p.exists() {
            return true;
        }
        tokio::time::sleep(Duration::from_millis(200)).await;
    }
    false
}

#[tokio::test]
#[ignore = "Requires live SfB Server SE/2019 + official Windows lync.exe driver"]
async fn live_sfb_windows_desktop_client_interop_e2e() {
    let _ = tracing_subscriber::fmt()
        .with_env_filter(
            tracing_subscriber::EnvFilter::try_from_default_env()
                .unwrap_or_else(|_| tracing_subscriber::EnvFilter::new("info")),
        )
        .try_init();
    conflux_media::init().expect("conflux_media::init");

    let url = std::env::var("CONFLUX_LIVE_SFB_URL")
        .expect("CONFLUX_LIVE_SFB_URL must be set to a live SfB meeting URL");
    let marker_dir = PathBuf::from(
        std::env::var("CONFLUX_INTEROP_DIR").unwrap_or_else(|_| "/tmp/sfb_win_interop".into()),
    );
    let _ = std::fs::remove_dir_all(&marker_dir);
    std::fs::create_dir_all(&marker_dir).expect("create marker_dir");

    let mut backend = SfbBackend::new().expect("SfbBackend::new");
    let mut rx = backend.subscribe();

    let (conn_tx, conn_rx) = tokio::sync::oneshot::channel::<()>();
    let mut conn_tx = Some(conn_tx);
    let (av_sdp_tx, av_sdp_rx) = tokio::sync::oneshot::channel::<String>();
    let mut av_sdp_tx = Some(av_sdp_tx);
    let (as_sdp_tx, mut as_sdp_rx) = tokio::sync::mpsc::channel::<String>(8);
    let (share_start_tx, mut share_start_rx) = tokio::sync::mpsc::channel::<(String, String)>(8);
    let (share_stop_tx, mut share_stop_rx) = tokio::sync::mpsc::channel::<()>(8);

    let chat_log = Arc::new(Mutex::new(Vec::<(String, String)>::new()));
    let chat_log_bg = Arc::clone(&chat_log);
    let roster = Arc::new(Mutex::new(Vec::<String>::new()));
    let roster_bg = Arc::clone(&roster);
    let saw_typing = Arc::new(std::sync::atomic::AtomicBool::new(false));
    let saw_typing_bg = Arc::clone(&saw_typing);
    let participant_msis = Arc::new(Mutex::new(HashMap::<u32, String>::new()));
    let msis_bg = Arc::clone(&participant_msis);

    let ev_task = tokio::spawn(async move {
        while let Ok(ev) = rx.recv().await {
            match ev {
                ConferenceEvent::StateChanged(ConferenceState::Connected) => {
                    if let Some(tx) = conn_tx.take() {
                        let _ = tx.send(());
                    }
                }
                ConferenceEvent::ParticipantJoined(p) | ConferenceEvent::ParticipantUpdated(p) => {
                    println!(
                        "[WIN-INTEROP] Participant: name={} role={:?} id={}",
                        p.display_name, p.role, p.id
                    );
                    if !p.display_name.is_empty() {
                        roster_bg.lock().await.push(p.display_name);
                    }
                }
                ConferenceEvent::ChatReceived(msg) => {
                    println!(
                        "[WIN-INTEROP] ChatReceived: {}: {}",
                        msg.sender_name, msg.text
                    );
                    chat_log_bg.lock().await.push((msg.sender_name, msg.text));
                }
                ConferenceEvent::TypingStatus {
                    participant_name,
                    is_typing,
                    ..
                } => {
                    println!(
                        "[WIN-INTEROP] TypingStatus: {participant_name} is_typing={is_typing}"
                    );
                    if is_typing {
                        saw_typing_bg.store(true, std::sync::atomic::Ordering::SeqCst);
                    }
                }
                ConferenceEvent::AudioVideoNegotiated { sdp_answer } => {
                    println!(
                        "[WIN-INTEROP] AudioVideoNegotiated ({} bytes)",
                        sdp_answer.len()
                    );
                    if let Some(tx) = av_sdp_tx.take() {
                        let _ = tx.send(sdp_answer);
                    }
                }
                ConferenceEvent::ParticipantVideoChanged {
                    display_name,
                    video_msi: Some(msi),
                    active,
                    ..
                } => {
                    let mut g = msis_bg.lock().await;
                    if active {
                        g.insert(msi, display_name.unwrap_or_else(|| format!("MSI-{msi}")));
                    } else {
                        g.remove(&msi);
                    }
                }
                ConferenceEvent::ScreenShareStarted {
                    presenter_id,
                    presenter_name,
                } => {
                    println!(
                        "[WIN-INTEROP] ScreenShareStarted: presenter_id={presenter_id} presenter_name={presenter_name}"
                    );
                    if presenter_id.starts_with('/') {
                        let _ = share_start_tx.send((presenter_id, presenter_name)).await;
                    }
                }
                ConferenceEvent::ScreenShareStopped { presenter_id } => {
                    println!("[WIN-INTEROP] ScreenShareStopped: {presenter_id}");
                    let _ = share_stop_tx.send(()).await;
                }
                ConferenceEvent::ApplicationSharingNegotiated { sdp_answer } => {
                    println!(
                        "[WIN-INTEROP] ApplicationSharingNegotiated ({} bytes)",
                        sdp_answer.len()
                    );
                    let _ = as_sdp_tx.send(sdp_answer).await;
                }
                _ => {}
            }
        }
    });

    // --- Phase 1: Join, IM Chat, Audio & Webcam Video into RTCAVMCU ---
    backend
        .join(&url, "Conflux Linux")
        .await
        .expect("Conflux join live SfB");
    tokio::time::timeout(Duration::from_secs(20), conn_rx)
        .await
        .expect("Conflux Connected timeout")
        .expect("Connected oneshot");

    let sfb_client = backend.sfb_client().expect("sfb_client");
    assert!(
        sfb_client.read().await.vbss_enabled().await,
        "Live SfB Server SE must advertise videoBasedScreenSharing: Enabled"
    );

    // Send IM chat & typing indicator to official Windows lync.exe
    let _ = backend.send_typing().await;
    tokio::time::sleep(Duration::from_millis(300)).await;
    backend
        .send_chat("Hello from Conflux Linux! 🚀")
        .await
        .expect("Conflux send_chat");

    // Start live RTCAVMCU audio (G.722) + webcam video (H.264/X-H264UC smpte)
    let audio_key = SrtpKeyMaterial::generate();
    let video_key = SrtpKeyMaterial::generate();
    let mut av_nice = start_av_negotiation_rw(
        &sfb_client,
        None,
        &audio_key.to_sdp_inline_base64(),
        Some(&video_key.to_sdp_inline_base64()),
        true,
        false,
        false,
    )
    .await
    .expect("Conflux start_av_negotiation_rw");

    let av_sdp = tokio::time::timeout(Duration::from_secs(20), av_sdp_rx)
        .await
        .expect("AudioVideoNegotiated timeout")
        .expect("AV SDP oneshot");
    let mut av_bridges = activate_av_bridges(
        &mut av_nice,
        &av_sdp,
        video_key.raw,
        54700,
        Arc::clone(&participant_msis),
        Arc::new(Mutex::new(HashMap::new())),
    )
    .await
    .expect("activate_av_bridges");

    let ab = av_bridges.audio.as_ref().expect("audio bridge");
    let audio_cfg = SrtpEndpointConfig {
        local_bind_port: ab.local_rx_port,
        remote_host: "127.0.0.1".into(),
        remote_port: ab.remote_tx_port,
        local_key: audio_key.raw,
        remote_key: ab.remote_key,
    };
    let audio_txrx =
        SrtpAudioTransport::new_with_ssrc(&audio_cfg, true, Some(ab.local_ssrc)).expect("audio");
    audio_txrx.start().expect("audio start");

    let vb = av_bridges.video.as_ref().expect("video bridge");
    let video_cfg = SrtpEndpointConfig {
        local_bind_port: vb.local_rx_port,
        remote_host: "127.0.0.1".into(),
        remote_port: vb.remote_tx_port,
        local_key: video_key.raw,
        remote_key: vb.remote_key,
    };
    let video_tx = SrtpVideoSender::new_test_pattern_with_ssrc(
        &video_cfg,
        u32::from(vb.payload_type),
        "smpte",
        vb.local_ssrc,
    )
    .expect("video_tx");
    if let Some(ref q) = av_bridges.video_quality {
        video_tx.set_quality_controller(Arc::clone(q));
    }
    video_tx.start().expect("video_tx start");
    // Receive official Windows lync.exe webcam video (Unity Video Capture) on the same bridge.
    let video_rx =
        SrtpVideoReceiver::new(&video_cfg, i32::from(vb.payload_type), true).expect("video_rx");
    video_rx.start().expect("video_rx start");

    write_marker(&marker_dir, "PHASE1_CONFLUX_READY", "OK");
    println!("[WIN-INTEROP] Phase 1 ready — waiting for Windows lync.exe chat & screenshot...");
    assert!(
        wait_for_marker(&marker_dir, "PHASE1_WIN_DONE", Duration::from_secs(90)).await,
        "Timed out waiting for PHASE1_WIN_DONE"
    );

    // Check roster + chat reply (including non-empty resolved sender_name!) from official Windows lync.exe
    let (saw_win_chat, win_sender) = {
        let g = chat_log.lock().await;
        println!("[WIN-INTEROP] Chat log so far: {:?}", *g);
        g.iter()
            .find(|(_, b)| b.contains("Hello from Official Windows lync.exe"))
            .map(|(s, _)| (true, s.clone()))
            .unwrap_or((false, String::new()))
    };
    let roster_snapshot = roster.lock().await.clone();
    let audio_rx_from_win = audio_txrx.rx_decoded_frames();
    let video_rx_from_win = video_rx.rx_decoded_frames();
    println!(
        "[WIN-INTEROP] Phase 1 inbound media from lync.exe: audio_frames={audio_rx_from_win} video_frames={video_rx_from_win} video_msis={:?}",
        *participant_msis.lock().await
    );
    assert!(
        audio_rx_from_win > 0,
        "Conflux should decode G.722 audio (440 Hz VB-Cable mic) from official Windows lync.exe (got {audio_rx_from_win})"
    );
    assert!(
        video_rx_from_win > 0,
        "Conflux should decode H.264 webcam video (Unity Video Capture) from official Windows lync.exe (got {video_rx_from_win})"
    );
    println!(
        "[WIN-INTEROP] Phase 1 stats: saw_win_chat={saw_win_chat} win_sender={win_sender:?} saw_typing={} audio_rx_from_win={audio_rx_from_win} roster={roster_snapshot:?}",
        saw_typing.load(std::sync::atomic::Ordering::SeqCst),
    );
    assert!(
        saw_win_chat,
        "Conflux did not receive chat message from official Windows lync.exe"
    );
    assert!(
        !win_sender.is_empty() && win_sender != "Participant",
        "Expected resolved sender name (e.g. organizer@sfb.lab) on chat from official Windows lync.exe, got {win_sender:?}"
    );
    assert!(
        roster_snapshot
            .iter()
            .any(|n| n.contains("organizer@sfb.lab")),
        "Expected organizer@sfb.lab in resolved roster, got {roster_snapshot:?}"
    );

    // --- Phase 2: Official Windows lync.exe shares desktop (VbSS) -> Conflux decodes ---
    println!("[WIN-INTEROP] Phase 2: waiting for ScreenShareStarted from Windows lync.exe...");
    let (sharer_uri, sharer_name) =
        tokio::time::timeout(Duration::from_secs(60), share_start_rx.recv())
            .await
            .expect("Timed out waiting for Windows lync.exe ScreenShareStarted")
            .expect("share_start_rx closed");
    println!("[WIN-INTEROP] Windows lync.exe started sharing: {sharer_name} ({sharer_uri})");
    assert!(
        sharer_name.contains("organizer@sfb.lab"),
        "Expected resolved sharer name organizer@sfb.lab on ScreenShareStarted, got {sharer_name:?}"
    );

    let win_msi = sfb_client
        .read()
        .await
        .fetch_participant_appsharing_msi(&sharer_uri)
        .await
        .expect("fetch_participant_appsharing_msi");
    println!("[WIN-INTEROP] Discovered Windows lync.exe VbSS MSI: {win_msi:?}");
    assert!(
        win_msi.is_some(),
        "Expected applicationSharingSourceId MSI from official Windows lync.exe"
    );

    let viewer_key = SrtpKeyMaterial::generate();
    let mut viewer_nice = start_vbss_negotiation_rw(
        &sfb_client,
        None,
        &viewer_key.to_sdp_inline_base64(),
        AppSharingRole::Viewer,
    )
    .await
    .expect("Conflux VbSS viewer offer");

    let viewer_sdp = tokio::time::timeout(Duration::from_secs(20), as_sdp_rx.recv())
        .await
        .expect("VbSS viewer SDP timeout")
        .expect("as_sdp_rx closed");

    let mut viewer_bridge = activate_vbss_bridge(
        &mut viewer_nice,
        &viewer_sdp,
        viewer_key.raw,
        AppSharingRole::Viewer,
        win_msi,
        54740,
    )
    .await
    .expect("activate_vbss_bridge viewer");

    let viewer_cfg = SrtpEndpointConfig {
        local_bind_port: viewer_bridge.video.local_rx_port,
        remote_host: "127.0.0.1".into(),
        remote_port: viewer_bridge.video.remote_tx_port,
        local_key: viewer_key.raw,
        remote_key: viewer_bridge.video.remote_key,
    };
    let viewer_rx = SrtpVideoReceiver::new(
        &viewer_cfg,
        i32::from(viewer_bridge.video.payload_type),
        true,
    )
    .expect("viewer SrtpVideoReceiver");
    viewer_rx.start().expect("viewer_rx start");

    let deadline = tokio::time::Instant::now() + Duration::from_secs(25);
    let mut decoded = 0u64;
    while tokio::time::Instant::now() < deadline {
        decoded = viewer_rx.rx_decoded_frames();
        if decoded >= 3 {
            break;
        }
        tokio::time::sleep(Duration::from_millis(300)).await;
    }
    println!("[WIN-INTEROP] Phase 2 decoded H.264 VbSS frames from Windows lync.exe: {decoded}");
    write_marker(
        &marker_dir,
        "PHASE2_CONFLUX_DECODED",
        &format!("decoded={decoded} msi={win_msi:?}"),
    );
    assert!(
        decoded >= 3,
        "Conflux should decode >=3 real VbSS H.264 frames from official Windows lync.exe (got {decoded})"
    );

    // Wait for Windows lync.exe to stop presenting
    assert!(
        wait_for_marker(&marker_dir, "PHASE2_WIN_STOPPED", Duration::from_secs(45)).await,
        "Timed out waiting for PHASE2_WIN_STOPPED"
    );
    let saw_stop = tokio::time::timeout(Duration::from_secs(15), share_stop_rx.recv())
        .await
        .ok()
        .flatten()
        .is_some();
    println!("[WIN-INTEROP] Phase 2 ScreenShareStopped received={saw_stop}");

    viewer_rx.stop();
    if let Some(vsr) = viewer_bridge.vsr_task.take() {
        vsr.abort();
    }
    let _ = sfb_client.read().await.stop_application_sharing().await;
    drop(viewer_nice);
    tokio::time::sleep(Duration::from_millis(800)).await;
    // Drain any stale SDP answers before Phase 3
    while as_sdp_rx.try_recv().is_ok() {}

    // --- Phase 3: Conflux shares screen via VbSS -> Official Windows lync.exe views ---
    println!("[WIN-INTEROP] Phase 3: Conflux starting VbSS screen share to Windows lync.exe...");
    let sharer_key = SrtpKeyMaterial::generate();
    let mut sharer_nice = start_vbss_negotiation_rw(
        &sfb_client,
        None,
        &sharer_key.to_sdp_inline_base64(),
        AppSharingRole::Sharer,
    )
    .await
    .expect("Conflux VbSS sharer offer");

    let sharer_sdp = tokio::time::timeout(Duration::from_secs(20), as_sdp_rx.recv())
        .await
        .expect("VbSS sharer SDP timeout")
        .expect("as_sdp_rx closed");

    let mut sharer_bridge = activate_vbss_bridge(
        &mut sharer_nice,
        &sharer_sdp,
        sharer_key.raw,
        AppSharingRole::Sharer,
        None,
        54760,
    )
    .await
    .expect("activate_vbss_bridge sharer");

    let sharer_cfg = SrtpEndpointConfig {
        local_bind_port: sharer_bridge.video.local_rx_port,
        remote_host: "127.0.0.1".into(),
        remote_port: sharer_bridge.video.remote_tx_port,
        local_key: sharer_key.raw,
        remote_key: sharer_bridge.video.remote_key,
    };
    let sharer_tx = SrtpVideoSender::new_test_pattern_with_ssrc(
        &sharer_cfg,
        u32::from(sharer_bridge.video.payload_type),
        "ball",
        sharer_bridge.video.local_ssrc,
    )
    .expect("sharer SrtpVideoSender");
    if let Some(ref q) = sharer_bridge.video_quality {
        sharer_tx.set_quality_controller(Arc::clone(q));
    }
    sharer_tx.start().expect("sharer_tx start");

    write_marker(&marker_dir, "PHASE3_CONFLUX_SHARING", "OK");
    println!("[WIN-INTEROP] Phase 3 active — waiting for Windows lync.exe screenshot...");
    assert!(
        wait_for_marker(&marker_dir, "PHASE3_WIN_DONE", Duration::from_secs(60)).await,
        "Timed out waiting for PHASE3_WIN_DONE"
    );

    sharer_tx.stop();
    if let Some(vsr) = sharer_bridge.vsr_task.take() {
        vsr.abort();
    }
    let _ = sfb_client.read().await.stop_application_sharing().await;
    drop(sharer_nice);

    // Simultaneity proof: A/V from lync.exe must have kept flowing during both VbSS phases.
    let audio_end = audio_txrx.rx_decoded_frames();
    let video_end = video_rx.rx_decoded_frames();
    println!(
        "[WIN-INTEROP] A/V during simultaneous screen share: audio {audio_rx_from_win}->{audio_end}, video {video_rx_from_win}->{video_end}"
    );
    assert!(
        audio_end > audio_rx_from_win,
        "lync.exe audio stopped flowing during simultaneous screen sharing"
    );
    assert!(
        video_end > video_rx_from_win,
        "lync.exe webcam video stopped flowing during simultaneous screen sharing"
    );
    video_rx.stop();
    video_tx.stop();
    audio_txrx.stop();
    if let Some(vsr) = av_bridges.vsr_task.take() {
        vsr.abort();
    }
    drop(av_nice);
    let _ = backend.leave().await;
    ev_task.abort();

    println!(
        "[WIN-INTEROP PASS] Official Windows lync.exe <-> Conflux full interop complete: win_chat={saw_win_chat} audio_rx={audio_rx_from_win} win_vbss_decoded={decoded} saw_stop={saw_stop}"
    );
}

#[tokio::test]
#[ignore = "Requires live SfB Server SE/2019 locked lobby + official Windows lync.exe driver"]
async fn live_sfb_windows_lobby_admission_e2e() {
    let _ = tracing_subscriber::fmt()
        .with_env_filter(
            tracing_subscriber::EnvFilter::try_from_default_env()
                .unwrap_or_else(|_| tracing_subscriber::EnvFilter::new("info")),
        )
        .try_init();

    let url = std::env::var("CONFLUX_LIVE_SFB_LOBBY_URL")
        .expect("CONFLUX_LIVE_SFB_LOBBY_URL must be set");
    let marker_dir = PathBuf::from(
        std::env::var("CONFLUX_INTEROP_DIR").unwrap_or_else(|_| "/tmp/sfb_win_lobby".into()),
    );
    let _ = std::fs::remove_dir_all(&marker_dir);
    std::fs::create_dir_all(&marker_dir).expect("create marker_dir");

    let mut backend = SfbBackend::new().expect("SfbBackend::new");
    let mut rx = backend.subscribe();

    let (lobby_tx, lobby_rx) = tokio::sync::oneshot::channel::<()>();
    let mut lobby_tx = Some(lobby_tx);
    let (conn_tx, conn_rx) = tokio::sync::oneshot::channel::<()>();
    let mut conn_tx = Some(conn_tx);

    let ev_task = tokio::spawn(async move {
        while let Ok(ev) = rx.recv().await {
            if let ConferenceEvent::StateChanged(st) = ev {
                println!("[WIN-LOBBY] StateChanged: {st:?}");
                match st {
                    ConferenceState::InLobby => {
                        if let Some(tx) = lobby_tx.take() {
                            let _ = tx.send(());
                        }
                    }
                    ConferenceState::Connected => {
                        if let Some(tx) = conn_tx.take() {
                            let _ = tx.send(());
                        }
                    }
                    _ => {}
                }
            }
        }
    });

    backend
        .join(&url, "Conflux Lobby Guest")
        .await
        .expect("join locked lobby");
    tokio::time::timeout(Duration::from_secs(20), lobby_rx)
        .await
        .expect("expected InLobby state")
        .expect("lobby oneshot");

    write_marker(&marker_dir, "GUEST_IN_LOBBY", "OK");
    println!("[WIN-LOBBY] Conflux is in InLobby — waiting for official Windows lync.exe Admit...");

    tokio::time::timeout(Duration::from_secs(60), conn_rx)
        .await
        .expect("Timed out waiting for official Windows lync.exe to admit Conflux from lobby")
        .expect("connected oneshot");

    tokio::time::sleep(Duration::from_millis(800)).await;
    backend
        .send_chat("Admitted from lobby by official Windows lync.exe!")
        .await
        .expect("post-admit chat");
    write_marker(&marker_dir, "GUEST_ADMITTED_AND_CHATTED", "OK");

    tokio::time::sleep(Duration::from_secs(2)).await;
    let _ = backend.leave().await;
    ev_task.abort();
    println!("[WIN-LOBBY PASS] Official Windows lync.exe admitted Conflux from Locked Lobby!");
}
