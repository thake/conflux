#![allow(unused_imports)]
use clap::{Parser, Subcommand};
use conflux_media::{
    MS_RTP_VSR_SOURCE_ANY, MultiStreamVideoReceiver, ScreenCaptureSource, SrtpAudioTransport,
    SrtpEndpointConfig, SrtpRtcpBridge, SrtpVideoReceiver, SrtpVideoSender, build_ms_rtp_vsr_rtcp,
    spawn_rdp_sharer, spawn_rdp_viewer,
};
use conflux_sfb::{
    AppSharingRole, MeetingClient, MeetingEvent, MeetingState, NiceIceSession, SrtpKeyMaterial,
    TurnAllocation, build_audio_sdp_offer, connect_appsharing_xdata, parse_sdp_answer,
    parse_sdp_sections, spawn_ice_srtp_bridge, spawn_ice_tcp_srtp_bridge,
    spawn_ms_turn_tcp_srtp_bridge,
};
use std::net::SocketAddr;
use std::sync::Arc;
use tokio::io::{self, AsyncBufReadExt, BufReader};
use tokio::net::UdpSocket;
use tokio::sync::Mutex;

pub(crate) async fn run_probe(url: String) -> Result<(), Box<dyn std::error::Error>> {
    let client = MeetingClient::new()?;
    let report = client.probe(&url).await?;
    let parsed = &report.meeting_url;
    let info = &report.launcher;
    println!("=== Parsed Meeting URL ===");
    println!("  Host:           {}", parsed.host);
    println!("  Organizer:      {}", parsed.organizer);
    println!(
        "  Meeting ID:     {}",
        parsed.meeting_id.as_deref().unwrap_or("<missing>")
    );
    println!("  Launcher URL:   {}", parsed.launcher_url());
    println!("\n=== Server Join Launcher Response ===");
    println!("  HTTP Status:    {}", info.http_status);
    println!(
        "  Server FQDN:    {}",
        info.server_fqdn.as_deref().unwrap_or("<none>")
    );
    println!(
        "  Server Build:   {}",
        info.server_build.as_deref().unwrap_or("<unknown>")
    );
    println!("  Valid Meeting:  {}", info.valid_meeting);
    println!("  Web App (LWA):  {}", info.is_lwa_enabled);
    if let Some(on_prem) = info.is_on_prem {
        println!("  On-Premises:    {on_prem}");
    }
    if let Some(uri) = &info.conference_uri {
        println!("  Conference URI: {uri}");
    }
    if info.conference_key.is_some() {
        println!("  Conference Key: [REDACTED]");
    }
    if let Some(ucwa) = &info.ucwa_public_url {
        println!("  UCWA Public:    {ucwa}");
    }
    if let Some(reach) = &info.reach_url {
        println!("  ReachClient:    {reach}");
    }
    if let Some(oauth) = &report.oauth_challenge {
        println!("\n=== UCWA Anonymous OAuth Discovery ===");
        println!("  Token URL:      {}", oauth.token_url);
        println!("  Grant Type:     {}", oauth.grant_type);
    }
    if let Some(code) = &info.error_code {
        println!("  Error Code:     {code}");
    }
    if let Some(diag) = &info.diag_info {
        println!("  Diagnostics:    {diag}");
    }
    Ok(())
}

pub(crate) async fn run_turn_probe(url: String) -> Result<(), Box<dyn std::error::Error>> {
    let mut client = MeetingClient::new()?;
    client.join(&url, "Turn Probe").await?;
    match client.fetch_media_relay_token().await {
        Ok(mras) => {
            println!(
                "[mras] duration={}s, relays={:?}",
                mras.duration,
                mras.relays
                    .iter()
                    .map(|r| format!("{}:{:?}/{:?}", r.host_name, r.udp_port, r.tcp_port))
                    .collect::<Vec<_>>()
            );
            match conflux_sfb::allocate_mras_turn(&mras).await {
                Ok(alloc) => println!(
                    "[turn] SUCCESS ({:?}) relayed={} mapped={:?} via {}",
                    alloc.transport, alloc.relayed_addr, alloc.mapped_addr, alloc.relay_server
                ),
                Err(e) => println!("[turn] FAILED: {e}"),
            }
        }
        Err(e) => println!("[mras] FAILED: {e}"),
    }
    client.leave().await?;
    Ok(())
}

pub(crate) async fn run_appshare_probe(
    url: String,
    name: String,
    share: bool,
    dump_dir: Option<std::path::PathBuf>,
) -> Result<(), Box<dyn std::error::Error>> {
    let role = if share {
        AppSharingRole::Sharer
    } else {
        AppSharingRole::Viewer
    };
    let mut client = MeetingClient::new()?;
    let mut rx = client.subscribe();
    client.join(&url, &name).await?;
    println!("[appshare] Joined as {name} (role={role:?}), waiting for admission...");

    let mut offer = None;
    let mut admitted = false;
    let mut last_share_try = tokio::time::Instant::now() - std::time::Duration::from_secs(10);
    let mut rdp_started = false;
    let mut rdp_frame_rx: Option<tokio::sync::mpsc::Receiver<conflux_media::RdpFrame>> = None;
    let mut rdp_handle: Option<tokio::task::JoinHandle<()>> = None;
    let mut _capture_guard: Option<ScreenCaptureSource> = None;
    let mut _xdata_guard: Option<conflux_sfb::AppSharingXDataTransport> = None;
    let mut frames_saved = 0u32;
    let deadline = tokio::time::Instant::now() + std::time::Duration::from_secs(90);

    loop {
        if tokio::time::Instant::now() >= deadline {
            println!("[appshare] Probe deadline reached (frames_saved={frames_saved}).");
            break;
        }
        tokio::select! {
            Ok(ev) = rx.recv() => {
                match ev {
                    MeetingEvent::StateChanged(MeetingState::InLobby { message }) => {
                        println!("[appshare] IN LOBBY: {message}");
                    }
                    MeetingEvent::StateChanged(MeetingState::Connected) => {
                        if !admitted {
                            admitted = true;
                            println!("[appshare] ADMITTED TO MEETING! (If sharing, waiting for Presenter role...)");
                        }
                        if !share && offer.is_none() {
                            match client.start_application_sharing_with_role(role).await {
                                Ok(o) => {
                                    println!("[appshare] Sent addApplicationSharing {role:?} offer ({}:{})", o.local_ip, o.local_port);
                                    offer = Some(o);
                                }
                                Err(e) => println!("[appshare] start_application_sharing deferred/err: {e}"),
                            }
                        }
                    }
                    MeetingEvent::ScreenShareStarted { presenter_name, .. } => {
                        println!("[appshare] ScreenShareStarted ({presenter_name})");
                        if !share && offer.is_none()
                            && let Ok(o) = client.start_application_sharing_with_role(role).await {
                                println!("[appshare] Sent addApplicationSharing {role:?} offer ({}:{})", o.local_ip, o.local_port);
                                offer = Some(o);
                            }
                    }
                    MeetingEvent::ApplicationSharingNegotiated { sdp_answer } => {
                        println!("[appshare] Received ApplicationSharing SDP answer ({} bytes)", sdp_answer.len());
                        if !rdp_started
                            && let (Some(o), Some(ans)) = (offer.as_ref(), parse_sdp_answer(&sdp_answer)) {
                                if let (Some((rip, rport)), Some(rufrag), Some(rpwd), Some(rkey)) = (
                                    ans.tcp_pass_relay_endpoint(),
                                    ans.ice_ufrag.clone(),
                                    ans.ice_pwd.clone(),
                                    ans.remote_srtp_key.clone(),
                                ) {
                                    rdp_started = true;
                                    let peer: SocketAddr = format!("{rip}:{rport}").parse()?;
                                    println!("[appshare] Connecting ICE-TCP to {peer} (ufrag={rufrag})...");
                                    let mut tr = connect_appsharing_xdata(
                                        peer,
                                        o.ice_ufrag.clone(),
                                        o.ice_pwd.clone(),
                                        rufrag,
                                        rpwd,
                                        o.local_srtp_key.clone(),
                                        rkey,
                                        1,
                                    ).await?;
                                    for _ in 0..40 {
                                        if tr.ice_connected.load(std::sync::atomic::Ordering::Relaxed) {
                                            break;
                                        }
                                        tokio::time::sleep(std::time::Duration::from_millis(150)).await;
                                    }
                                    let prflx = tr.prflx_addr.lock().ok().and_then(|g| *g);
                                    println!(
                                        "[appshare] ICE-TCP connected={} prflx={prflx:?} — sending renegotiation!",
                                        tr.ice_connected.load(std::sync::atomic::Ordering::Relaxed)
                                    );
                                    if let Err(e) = client
                                        .renegotiate_application_sharing(o, &rip, rport, prflx, tr.local_addr.port())
                                        .await
                                    {
                                        println!("[appshare] Renegotiation err (non-fatal): {e}");
                                    }
                                    tokio::time::sleep(std::time::Duration::from_millis(500)).await;
                                    if share {
                                        let (cap, frame_rx) = ScreenCaptureSource::new_test_pattern("smpte", 1280, 720)?;
                                        _capture_guard = Some(cap);
                                        rdp_handle = Some(spawn_rdp_sharer(tr.tx.clone(), tr.take_rx(), frame_rx, 1280, 720));
                                        println!("[appshare] IronRDP SHARER running (1280x720 SMPTE)! Check Windows SfB...");
                                    } else {
                                        let (frx, rh) = spawn_rdp_viewer(tr.tx.clone(), tr.take_rx(), tr.local_addr);
                                        rdp_frame_rx = Some(frx);
                                        rdp_handle = Some(rh);
                                    }
                                    _xdata_guard = Some(tr);
                                } else {
                                    println!(
                                        "[appshare] Missing tcp-pass/ice/key in answer:\n{}",
                                        conflux_core::protocol::redact_sdp(&sdp_answer)
                                    );
                                }
                            }
                    }
                    _ => {}
                }
            }
            _ = tokio::time::sleep(std::time::Duration::from_millis(150)) => {
                if share && admitted && !rdp_started && last_share_try.elapsed() >= std::time::Duration::from_secs(4) {
                    last_share_try = tokio::time::Instant::now();
                    match client.start_application_sharing_with_role(role).await {
                        Ok(o) => {
                            println!("[appshare] Sent addApplicationSharing Sharer offer ({}:{})", o.local_ip, o.local_port);
                            offer = Some(o);
                        }
                        Err(e) => println!("[appshare] Sharer offer retry err: {e}"),
                    }
                }
                if let Some(ref mut frx) = rdp_frame_rx {
                    while let Ok(frame) = frx.try_recv() {
                        frames_saved += 1;
                        println!("[appshare] DECODED RDP FRAME #{frames_saved}: {}x{} ({} bytes RGBA)", frame.width, frame.height, frame.rgba.len());
                        if (frames_saved == 1 || frames_saved == 5)
                            && let Some(ref dir) = dump_dir
                        {
                            let _ = std::fs::create_dir_all(dir);
                            let path = dir.join(format!("sfb_rdp_frame_{frames_saved}.ppm"));
                            let mut ppm = format!("P6\n{} {}\n255\n", frame.width, frame.height).into_bytes();
                            for px in frame.rgba.as_chunks::<4>().0 {
                                ppm.push(px[0]);
                                ppm.push(px[1]);
                                ppm.push(px[2]);
                            }
                            let _ = std::fs::write(&path, &ppm);
                            println!("[appshare] Saved {}", path.display());
                        }
                        if frames_saved >= 5 {
                            println!("[appshare] SUCCESS: 5 RDP screen-share frames decoded!");
                            break;
                        }
                    }
                    if frames_saved >= 5 {
                        break;
                    }
                }
            }
        }
    }
    if let Some(h) = rdp_handle {
        h.abort();
    }
    client.leave().await?;
    Ok(())
}

pub(crate) fn detect_local_ipv4() -> Option<String> {
    let sock = std::net::UdpSocket::bind("0.0.0.0:0").ok()?;
    sock.connect("8.8.8.8:80").ok()?;
    match sock.local_addr().ok()?.ip() {
        std::net::IpAddr::V4(v4) => Some(v4.to_string()),
        _ => None,
    }
}
