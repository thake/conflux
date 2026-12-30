//! Live screen-share **takeover** interoperability test: official Windows `lync.exe` vs. Conflux
//! on a real SfB Server SE/2019 (`RTCASMCU`). Only one participant can present at a time, so this
//! exercises both directions of the "someone else starts sharing while I am sharing" hand-off:
//!
//! * **A (Conflux takes over from `lync.exe`)**: `lync.exe` shares its desktop, then Conflux starts a
//!   VbSS share. Expect `lync.exe`'s share to end and Conflux's media to flow to `lync.exe`.
//! * **B (`lync.exe` takes over from Conflux)**: while Conflux is sharing, `lync.exe` starts
//!   sharing again. Expect Conflux's share to be reported stopped and Conflux (as viewer) to
//!   decode real H.264 frames from `lync.exe`.
//!
//! Phases are coordinated with an external Windows UI driver through marker files in
//! `CONFLUX_INTEROP_DIR` (default `/tmp/sfb_win_take`).

#![cfg(feature = "protocol-sfb")]

use conflux_core::sfb_backend::SfbBackend;
use conflux_core::{
    ConferenceEvent, ConferenceState, MeetingBackend, activate_vbss_bridge,
    start_vbss_negotiation_rw,
};
use conflux_sfb::AppSharingRole;
use conflux_sfb::media_negotiation::SrtpKeyMaterial;
use conflux_sfb_media::{SrtpEndpointConfig, SrtpVideoReceiver, SrtpVideoSender};
use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::time::Duration;
use tokio::sync::mpsc;

const CONFLUX_NAME: &str = "Conflux Takeover";

fn write_marker(dir: &Path, name: &str, body: &str) {
    std::fs::create_dir_all(dir).expect("create marker dir");
    std::fs::write(dir.join(name), body).expect("write marker");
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

#[derive(Debug)]
enum ShareEv {
    Started { id: String, name: String },
    Stopped { id: String },
}

/// Drains share events until `pred` matches or the timeout elapses.
async fn wait_share(
    rx: &mut mpsc::UnboundedReceiver<ShareEv>,
    timeout: Duration,
    mut pred: impl FnMut(&ShareEv) -> bool,
) -> Option<ShareEv> {
    let deadline = tokio::time::Instant::now() + timeout;
    loop {
        let left = deadline.saturating_duration_since(tokio::time::Instant::now());
        match tokio::time::timeout(left, rx.recv()).await {
            Ok(Some(ev)) => {
                println!("[TAKEOVER] share event: {ev:?}");
                if pred(&ev) {
                    return Some(ev);
                }
            }
            _ => return None,
        }
    }
}

#[tokio::test]
#[ignore = "Requires live SfB Server SE/2019 + official Windows lync.exe driver"]
async fn live_sfb_windows_screenshare_takeover_both_directions_e2e() {
    let _ = tracing_subscriber::fmt()
        .with_env_filter(
            tracing_subscriber::EnvFilter::try_from_default_env()
                .unwrap_or_else(|_| tracing_subscriber::EnvFilter::new("info")),
        )
        .try_init();
    conflux_media::init().expect("conflux_media::init");

    let url = std::env::var("CONFLUX_LIVE_SFB_URL").expect("CONFLUX_LIVE_SFB_URL must be set");
    let dir = PathBuf::from(
        std::env::var("CONFLUX_INTEROP_DIR").unwrap_or_else(|_| "/tmp/sfb_win_take".into()),
    );
    let _ = std::fs::remove_dir_all(&dir);
    std::fs::create_dir_all(&dir).expect("marker dir");

    let mut backend = SfbBackend::new().expect("SfbBackend::new");
    let mut rx = backend.subscribe();
    let (conn_tx, conn_rx) = tokio::sync::oneshot::channel::<()>();
    let mut conn_tx = Some(conn_tx);
    let (share_tx, mut share_rx) = mpsc::unbounded_channel::<ShareEv>();
    let (sdp_tx, mut sdp_rx) = mpsc::unbounded_channel::<String>();

    let ev_task = tokio::spawn(async move {
        while let Ok(ev) = rx.recv().await {
            match ev {
                ConferenceEvent::StateChanged(ConferenceState::Connected) => {
                    if let Some(tx) = conn_tx.take() {
                        let _ = tx.send(());
                    }
                }
                ConferenceEvent::ScreenShareStarted {
                    presenter_id,
                    presenter_name,
                } if presenter_id.starts_with('/') => {
                    let _ = share_tx.send(ShareEv::Started {
                        id: presenter_id,
                        name: presenter_name,
                    });
                }
                ConferenceEvent::ScreenShareStopped { presenter_id } => {
                    let _ = share_tx.send(ShareEv::Stopped { id: presenter_id });
                }
                ConferenceEvent::ApplicationSharingNegotiated { sdp_answer } => {
                    let _ = sdp_tx.send(sdp_answer);
                }
                _ => {}
            }
        }
    });

    backend.join(&url, CONFLUX_NAME).await.expect("join");
    tokio::time::timeout(Duration::from_secs(20), conn_rx)
        .await
        .expect("Connected timeout")
        .expect("connected oneshot");
    let client = backend.sfb_client().expect("sfb_client");
    assert!(client.read().await.vbss_enabled().await);

    // ---------------- Direction A: Conflux takes over from lync.exe ----------------
    write_marker(&dir, "CONFLUX_READY", "OK");
    let lync_share = wait_share(
        &mut share_rx,
        Duration::from_secs(90),
        |e| matches!(e, ShareEv::Started { name, .. } if !name.contains(CONFLUX_NAME)),
    )
    .await
    .expect("lync.exe never started sharing");
    let ShareEv::Started {
        id: lync_id,
        name: lync_name,
    } = lync_share
    else {
        unreachable!()
    };
    println!("[TAKEOVER] A: lync.exe is sharing: {lync_name} ({lync_id})");

    // Conflux starts sharing while lync.exe is presenting. Give lync.exe's own VbSS session a
    // moment to finish establishing (a takeover invite that races the sharer's setup is rejected
    // by RTCASMCU with `applicationSharingInvitation state=Failed`), and retry once like a user.
    tokio::time::sleep(Duration::from_secs(4)).await;
    let key_a = SrtpKeyMaterial::generate();
    let mut attempt = 0;
    let (mut nice_a, sdp_a) = loop {
        attempt += 1;
        let nice = start_vbss_negotiation_rw(
            &client,
            None,
            &key_a.to_sdp_inline_base64(),
            AppSharingRole::Sharer,
        )
        .await
        .expect("A: Conflux VbSS sharer offer while lync.exe is presenting");
        match tokio::time::timeout(Duration::from_secs(12), sdp_rx.recv()).await {
            Ok(Some(sdp)) => break (nice, sdp),
            _ if attempt < 3 => {
                println!("[TAKEOVER] A: takeover invite attempt {attempt} got no answer; retrying");
                drop(nice);
                let _ = client.read().await.stop_application_sharing().await;
                tokio::time::sleep(Duration::from_secs(3)).await;
            }
            _ => panic!("A: sharer SDP timeout after {attempt} attempts"),
        }
    };
    println!("[TAKEOVER] A: takeover invite answered on attempt {attempt}");
    let mut bridge_a = activate_vbss_bridge(
        &mut nice_a,
        &sdp_a,
        key_a.raw,
        AppSharingRole::Sharer,
        None,
        54800,
    )
    .await
    .expect("A: activate sharer bridge");
    let cfg_a = SrtpEndpointConfig {
        local_bind_port: bridge_a.video.local_rx_port,
        remote_host: "127.0.0.1".into(),
        remote_port: bridge_a.video.remote_tx_port,
        local_key: key_a.raw,
        remote_key: bridge_a.video.remote_key,
    };
    let tx_a = SrtpVideoSender::new_test_pattern_with_ssrc(
        &cfg_a,
        u32::from(bridge_a.video.payload_type),
        "ball",
        bridge_a.video.local_ssrc,
    )
    .expect("A: sender");
    if let Some(ref q) = bridge_a.video_quality {
        tx_a.set_quality_controller(Arc::clone(q));
    }
    tx_a.start().expect("A: sender start");

    let lync_stopped = wait_share(
        &mut share_rx,
        Duration::from_secs(20),
        |e| matches!(e, ShareEv::Stopped { id } if *id == lync_id),
    )
    .await
    .is_some();
    println!(
        "[TAKEOVER] A: lync.exe share reported stopped after Conflux takeover = {lync_stopped}"
    );
    write_marker(
        &dir,
        "A_CONFLUX_SHARING",
        &format!("lync_stopped={lync_stopped}"),
    );
    assert!(
        wait_for_marker(&dir, "A_WIN_DONE", Duration::from_secs(150)).await,
        "A: timed out waiting for the Windows driver"
    );
    assert!(
        lync_stopped,
        "A: lync.exe's share must end when Conflux takes over"
    );

    // ---------------- Direction B: lync.exe tries to take over from Conflux ----------------
    // Observed behaviour with the official client: while another participant is presenting,
    // `lync.exe` shows "<name> is sharing" and does NOT start a competing share (client-side
    // block), so the realistic hand-off is "presenter stops, then lync.exe shares". We record
    // whether the direct takeover happened and then exercise the sequential hand-off.
    write_marker(&dir, "B_READY", "OK");
    assert!(
        wait_for_marker(&dir, "B_WIN_ATTEMPTED", Duration::from_secs(150)).await,
        "B: timed out waiting for the lync.exe takeover attempt"
    );
    let mut lync_direct = None;
    while let Ok(ev) = share_rx.try_recv() {
        println!("[TAKEOVER] B: share event during lync.exe attempt: {ev:?}");
        if let ShareEv::Started { id, name } = &ev
            && !name.contains(CONFLUX_NAME)
        {
            lync_direct = Some(id.clone());
        }
    }
    println!(
        "[TAKEOVER] B: lync.exe direct takeover while Conflux presents = {}",
        lync_direct.is_some()
    );

    // Conflux stops presenting (explicit hand-off).
    tx_a.stop();
    if let Some(v) = bridge_a.vsr_task.take() {
        v.abort();
    }
    let _ = client.read().await.stop_application_sharing().await;
    drop(nice_a);
    while sdp_rx.try_recv().is_ok() {}
    write_marker(&dir, "B_CONFLUX_STOPPED", "OK");

    let direct_takeover = lync_direct.is_some();
    let lync_id2 = match lync_direct {
        Some(id) => id,
        None => {
            let ev = wait_share(
                &mut share_rx,
                Duration::from_secs(90),
                |e| matches!(e, ShareEv::Started { name, .. } if !name.contains(CONFLUX_NAME)),
            )
            .await
            .expect("B: lync.exe never started sharing after Conflux stopped");
            let ShareEv::Started { id, .. } = ev else {
                unreachable!()
            };
            id
        }
    };
    let msi = client
        .read()
        .await
        .fetch_participant_appsharing_msi(&lync_id2)
        .await
        .expect("B: msi fetch");
    assert!(
        msi.is_some(),
        "B: no applicationSharingSourceId for lync.exe"
    );
    let key_b = SrtpKeyMaterial::generate();
    let mut nice_b = start_vbss_negotiation_rw(
        &client,
        None,
        &key_b.to_sdp_inline_base64(),
        AppSharingRole::Viewer,
    )
    .await
    .expect("B: viewer offer");
    let sdp_b = tokio::time::timeout(Duration::from_secs(20), sdp_rx.recv())
        .await
        .expect("B: viewer SDP timeout")
        .expect("sdp channel");
    let mut bridge_b = activate_vbss_bridge(
        &mut nice_b,
        &sdp_b,
        key_b.raw,
        AppSharingRole::Viewer,
        msi,
        54840,
    )
    .await
    .expect("B: activate viewer bridge");
    let cfg_b = SrtpEndpointConfig {
        local_bind_port: bridge_b.video.local_rx_port,
        remote_host: "127.0.0.1".into(),
        remote_port: bridge_b.video.remote_tx_port,
        local_key: key_b.raw,
        remote_key: bridge_b.video.remote_key,
    };
    let rx_b = SrtpVideoReceiver::new(&cfg_b, i32::from(bridge_b.video.payload_type), true)
        .expect("B: receiver");
    rx_b.start().expect("B: receiver start");
    let deadline = tokio::time::Instant::now() + Duration::from_secs(25);
    let mut decoded = 0u64;
    while tokio::time::Instant::now() < deadline && decoded < 3 {
        decoded = rx_b.rx_decoded_frames();
        tokio::time::sleep(Duration::from_millis(300)).await;
    }
    println!("[TAKEOVER] B: decoded {decoded} H.264 frames from lync.exe after hand-off");
    write_marker(&dir, "B_CONFLUX_DECODED", &format!("decoded={decoded}"));
    assert!(
        wait_for_marker(&dir, "B_WIN_DONE", Duration::from_secs(150)).await,
        "B: timed out waiting for the Windows driver"
    );
    rx_b.stop();
    if let Some(v) = bridge_b.vsr_task.take() {
        v.abort();
    }
    let _ = client.read().await.stop_application_sharing().await;
    drop(nice_b);
    let _ = backend.leave().await;
    ev_task.abort();

    assert!(
        decoded >= 3,
        "B: Conflux should decode >=3 frames from lync.exe after hand-off (got {decoded})"
    );
    println!(
        "[TAKEOVER PASS] A(lync_stopped={lync_stopped}) B(direct_lync_takeover={direct_takeover}, decoded_after_handoff={decoded})"
    );
}

/// Two anonymous Conflux guests on a real `RTCASMCU`: documents whether the second `addScreenSharing` takes over from the
/// first, and the displaced client is told its presentation ended (no official client needed).
#[tokio::test]
#[ignore = "Requires live SfB Server SE/2019 (CONFLUX_LIVE_SFB_URL)"]
async fn live_sfb_conflux_guest_to_guest_screenshare_takeover_e2e() {
    let _ = tracing_subscriber::fmt()
        .with_env_filter(
            tracing_subscriber::EnvFilter::try_from_default_env()
                .unwrap_or_else(|_| tracing_subscriber::EnvFilter::new("info")),
        )
        .try_init();
    conflux_media::init().expect("conflux_media::init");
    let url = std::env::var("CONFLUX_LIVE_SFB_URL").expect("CONFLUX_LIVE_SFB_URL must be set");

    async fn connect(
        url: &str,
        name: &str,
    ) -> (
        SfbBackend,
        mpsc::UnboundedReceiver<ShareEv>,
        mpsc::UnboundedReceiver<String>,
    ) {
        let mut backend = SfbBackend::new().expect("SfbBackend::new");
        let mut rx = backend.subscribe();
        let (conn_tx, conn_rx) = tokio::sync::oneshot::channel::<()>();
        let mut conn_tx = Some(conn_tx);
        let (share_tx, share_rx) = mpsc::unbounded_channel::<ShareEv>();
        let (sdp_tx, sdp_rx) = mpsc::unbounded_channel::<String>();
        tokio::spawn(async move {
            while let Ok(ev) = rx.recv().await {
                match ev {
                    ConferenceEvent::StateChanged(ConferenceState::Connected) => {
                        if let Some(tx) = conn_tx.take() {
                            let _ = tx.send(());
                        }
                    }
                    ConferenceEvent::ScreenShareStarted {
                        presenter_id,
                        presenter_name,
                    } if presenter_id.starts_with('/') => {
                        let _ = share_tx.send(ShareEv::Started {
                            id: presenter_id,
                            name: presenter_name,
                        });
                    }
                    ConferenceEvent::ScreenShareStopped { presenter_id } => {
                        let _ = share_tx.send(ShareEv::Stopped { id: presenter_id });
                    }
                    ConferenceEvent::ApplicationSharingNegotiated { sdp_answer } => {
                        let _ = sdp_tx.send(sdp_answer);
                    }
                    _ => {}
                }
            }
        });
        backend.join(url, name).await.expect("join");
        tokio::time::timeout(Duration::from_secs(20), conn_rx)
            .await
            .expect("Connected timeout")
            .expect("oneshot");
        (backend, share_rx, sdp_rx)
    }

    async fn start_sharer(
        backend: &SfbBackend,
        sdp_rx: &mut mpsc::UnboundedReceiver<String>,
        port: u16,
    ) -> (conflux_sfb::nice_ice::NiceIceSession, SrtpVideoSender, u32) {
        let client = backend.sfb_client().expect("sfb_client");
        let key = SrtpKeyMaterial::generate();
        let mut attempt = 0;
        let (mut nice, sdp) = loop {
            attempt += 1;
            let nice = start_vbss_negotiation_rw(
                &client,
                None,
                &key.to_sdp_inline_base64(),
                AppSharingRole::Sharer,
            )
            .await
            .expect("sharer offer");
            match tokio::time::timeout(Duration::from_secs(12), sdp_rx.recv()).await {
                Ok(Some(sdp)) => break (nice, sdp),
                _ if attempt < 3 => {
                    println!("[TAKEOVER] sharer invite attempt {attempt} got no answer; retrying");
                    drop(nice);
                    let _ = client.read().await.stop_application_sharing().await;
                    tokio::time::sleep(Duration::from_secs(4)).await;
                }
                _ => panic!("sharer SDP timeout after {attempt} attempts"),
            }
        };
        let bridge =
            activate_vbss_bridge(&mut nice, &sdp, key.raw, AppSharingRole::Sharer, None, port)
                .await
                .expect("activate sharer");
        let cfg = SrtpEndpointConfig {
            local_bind_port: bridge.video.local_rx_port,
            remote_host: "127.0.0.1".into(),
            remote_port: bridge.video.remote_tx_port,
            local_key: key.raw,
            remote_key: bridge.video.remote_key,
        };
        let tx = SrtpVideoSender::new_test_pattern_with_ssrc(
            &cfg,
            u32::from(bridge.video.payload_type),
            "ball",
            bridge.video.local_ssrc,
        )
        .expect("sender");
        tx.start().expect("sender start");
        (nice, tx, attempt)
    }

    let (mut first, mut first_ev, mut first_sdp) = connect(&url, "Conflux First").await;
    let (mut second, mut second_ev, mut second_sdp) = connect(&url, "Conflux Second").await;

    let (nice1, tx1, _) = start_sharer(&first, &mut first_sdp, 54900).await;
    let Some(ShareEv::Started { id: first_id, .. }) = wait_share(
        &mut second_ev,
        Duration::from_secs(20),
        |e| matches!(e, ShareEv::Started { name, .. } if name.contains("Conflux First")),
    )
    .await
    else {
        panic!("second client never saw the first client's share");
    };
    tokio::time::sleep(Duration::from_secs(4)).await;

    // Second *anonymous guest* tries to take over from the first guest. Observed on RTCASMCU:
    // the invitation is rejected (`applicationSharingInvitation state=Failed`, no reason) on every
    // attempt, whereas a guest CAN displace the organizer's `lync.exe` share (direction A).
    let client2 = second.sfb_client().expect("sfb_client");
    let key2 = SrtpKeyMaterial::generate();
    let mut accepted = false;
    for attempt in 1..=2 {
        let nice = start_vbss_negotiation_rw(
            &client2,
            None,
            &key2.to_sdp_inline_base64(),
            AppSharingRole::Sharer,
        )
        .await
        .expect("second sharer offer");
        let answered = tokio::time::timeout(Duration::from_secs(12), second_sdp.recv())
            .await
            .ok()
            .flatten()
            .is_some();
        println!("[TAKEOVER] C: guest->guest takeover attempt {attempt} answered = {answered}");
        drop(nice);
        let _ = client2.read().await.stop_application_sharing().await;
        if answered {
            accepted = true;
            break;
        }
        tokio::time::sleep(Duration::from_secs(3)).await;
    }
    let first_displaced = wait_share(
        &mut first_ev,
        Duration::from_secs(5),
        |e| matches!(e, ShareEv::Stopped { id } if *id == first_id),
    )
    .await
    .is_some();
    println!(
        "[TAKEOVER] C: guest->guest takeover accepted = {accepted}, first share displaced = {first_displaced}"
    );
    tx1.stop();
    drop(nice1);
    let _ = second.leave().await;
    let _ = first.leave().await;
    assert!(
        accepted == first_displaced,
        "C: first share must only end if the takeover was accepted"
    );
    println!(
        "[TAKEOVER PASS] C(guest_takeover_accepted={accepted}, first_displaced={first_displaced})"
    );
}
