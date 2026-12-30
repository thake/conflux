#![allow(unused_imports)]
use clap::{Parser, Subcommand};
use conflux_sfb::{
    AppSharingRole, MeetingClient, MeetingEvent, MeetingState, NiceIceSession, SrtpKeyMaterial,
    TurnAllocation, build_audio_sdp_offer, connect_appsharing_xdata, parse_sdp_answer,
    parse_sdp_sections, spawn_ice_srtp_bridge, spawn_ice_tcp_srtp_bridge,
    spawn_ms_turn_tcp_srtp_bridge,
};
use conflux_sfb_media::{
    MS_RTP_VSR_SOURCE_ANY, MultiStreamVideoReceiver, ScreenCaptureSource, SrtpAudioTransport,
    SrtpEndpointConfig, SrtpRtcpBridge, SrtpVideoReceiver, SrtpVideoSender, build_ms_rtp_vsr_rtcp,
    spawn_rdp_sharer, spawn_rdp_viewer,
};
use std::net::SocketAddr;
use std::sync::Arc;
use tokio::io::{self, AsyncBufReadExt, BufReader};
use tokio::net::UdpSocket;
use tokio::sync::Mutex;

use crate::probe::detect_local_ipv4;

#[allow(clippy::too_many_arguments)]
pub(crate) async fn run_join(
    url: String,
    name: String,
    auto_av: bool,
    test_audio: bool,
    video: bool,
    vbss: bool,
    video_pattern: String,
    video_rx_only: bool,
    gallery: bool,
    dump_frame: Option<String>,
) -> Result<(), Box<dyn std::error::Error>> {
    conflux_media::init()?;
    let client = Arc::new(Mutex::new(MeetingClient::new()?));

    // Pre-bind our single real UDP socket for ICE STUN + SRTP multiplexing
    let local_udp = UdpSocket::bind("0.0.0.0:0").await?;
    let local_udp_port = local_udp.local_addr()?.port();
    let local_ip = detect_local_ipv4().unwrap_or_else(|| "127.0.0.1".into());
    let local_key = SrtpKeyMaterial::generate();
    let local_video_key = SrtpKeyMaterial::generate();
    let local_udp_slot = Arc::new(Mutex::new(Some(local_udp)));
    let turn_alloc_slot: Arc<Mutex<Option<TurnAllocation>>> = Arc::new(Mutex::new(None));
    let nice_slot: Arc<Mutex<Option<NiceIceSession>>> = Arc::new(Mutex::new(None));
    let (shutdown_tx, shutdown_rx) = tokio::sync::watch::channel(false);
    let local_ice_ufrag = format!("sfb{}", &uuid::Uuid::new_v4().simple().to_string()[..6]);
    let local_ice_pwd = uuid::Uuid::new_v4().simple().to_string();

    let mut rx = client.lock().await.subscribe();
    let client_ev = Arc::clone(&client);
    let udp_ev = Arc::clone(&local_udp_slot);
    let turn_ev = Arc::clone(&turn_alloc_slot);
    let nice_ev = Arc::clone(&nice_slot);
    let key_ev = local_key.clone();
    let vkey_ev = local_video_key.clone();
    let want_video = video || vbss;
    let gallery_msis: Arc<Mutex<Vec<(u32, String)>>> = Arc::new(Mutex::new(Vec::new()));
    let self_name_ev = name.clone();
    let shutdown_rx_ev = shutdown_rx.clone();

    tokio::spawn(async move {
        let mut av_sent = false;
        while let Ok(ev) = rx.recv().await {
            match ev {
                MeetingEvent::StateChanged(st) => {
                    println!("[state] {st:?}");
                    if auto_av && st == MeetingState::Connected && !av_sent {
                        av_sent = true;
                        let c = Arc::clone(&client_ev);
                        let n_slot = Arc::clone(&nice_ev);
                        let k = key_ev.clone();
                        let vk = vkey_ev.clone();
                        tokio::spawn(async move {
                            // Brief yield so addAudioVideo link from the same batch is stored
                            tokio::time::sleep(std::time::Duration::from_millis(150)).await;
                            let mras = c.lock().await.fetch_media_relay_token().await.ok();
                            if let Ok(pol) = c.lock().await.fetch_media_policies().await {
                                println!(
                                    "[policy] allow_audio={:?} allow_video={:?} max_video={:?} raw={}",
                                    pol.allow_ip_audio,
                                    pol.allow_ip_video,
                                    pol.max_video_rate_allowed,
                                    pol.raw
                                );
                            }
                            println!(
                                "[ice]   Gathering libnice OC2007R2 + MRAS Edge relay candidates (video={want_video}, vbss={vbss})..."
                            );
                            let vk_b64 = vk.to_sdp_inline_base64();
                            match conflux_core::start_av_negotiation(
                                &c,
                                mras.as_ref(),
                                &k.to_sdp_inline_base64(),
                                want_video.then_some(vk_b64.as_str()),
                                want_video,
                                vbss,
                                video_rx_only,
                            )
                            .await
                            {
                                Ok(nice) => {
                                    *n_slot.lock().await = Some(nice);
                                    println!(
                                        "[av]    Auto-sent libnice OC2007R2 addAudioVideo offer"
                                    );
                                }
                                Err(e) => {
                                    eprintln!("[av]    Auto A/V negotiation failed: {e}");
                                }
                            }
                        });
                    }
                }
                MeetingEvent::ParticipantJoined(p) => {
                    println!("[join]  {} ({:?})", p.display_name, p.role);
                }
                MeetingEvent::ParticipantUpdated(p) => {
                    println!(
                        "[user]  {} (in_lobby={}, muted={})",
                        p.display_name, p.in_lobby, p.audio_muted
                    );
                }
                MeetingEvent::ParticipantLeft { participant_id } => {
                    println!("[left]  {participant_id}");
                }
                MeetingEvent::TypingStatus { .. } => {}
                MeetingEvent::ChatReceived(msg) => {
                    println!("[chat]  {}: {}", msg.sender_name, msg.text);
                }
                MeetingEvent::ScreenShareStarted { presenter_name, .. } => {
                    println!("[share] {presenter_name} started sharing screen");
                }
                MeetingEvent::ScreenShareStopped { presenter_id } => {
                    println!("[share] {presenter_id} stopped sharing screen");
                }
                MeetingEvent::MediaSessionReady {
                    mras_relays,
                    vbss_enabled,
                    ..
                } => {
                    println!(
                        "[media] ready (relays={:?}, vbss={vbss_enabled})",
                        mras_relays
                    );
                }
                MeetingEvent::AudioVideoNegotiated { sdp_answer } => {
                    let safe_sdp = conflux_core::protocol::redact_sdp(&sdp_answer);
                    println!(
                        "[av]    Received remote SDP answer ({} bytes)\n--- REMOTE SDP ---\n{safe_sdp}\n--- END SDP ---",
                        sdp_answer.len()
                    );
                    if let Some(parsed) = parse_sdp_answer(&sdp_answer) {
                        println!(
                            "[av]    Target Edge relay: {}:{} | tcp-pass={:?} | ufrag={:?} | has_srtp_key={}",
                            parsed.remote_ip,
                            parsed.remote_port,
                            parsed.tcp_pass_relay_endpoint(),
                            parsed.ice_ufrag,
                            parsed.remote_srtp_key.is_some()
                        );
                        let tcp_pass = parsed.tcp_pass_relay_endpoint();
                        if let (Some(remote_key), Some(r_ufrag), Some(r_pwd)) =
                            (parsed.remote_srtp_key, parsed.ice_ufrag, parsed.ice_pwd)
                        {
                            // Allocate three distinct ephemeral local UDP ports cleanly (no hardcoded fallbacks).
                            let alloc_port = || -> Option<(std::net::UdpSocket, u16)> {
                                let s = std::net::UdpSocket::bind("127.0.0.1:0").ok()?;
                                let p = s.local_addr().ok()?.port();
                                Some((s, p))
                            };
                            let (
                                Some((_a_sock, gst_rx_port)),
                                Some((_v_sock, prealloc_v_rx_port)),
                                Some((_vrtcp_sock, prealloc_vrtcp_rx_port)),
                            ) = (alloc_port(), alloc_port(), alloc_port())
                            else {
                                eprintln!("[av]    Failed to bind ephemeral local UDP ports");
                                continue;
                            };
                            drop(_a_sock);
                            drop(_v_sock);
                            drop(_vrtcp_sock);
                            let gst_rx_addr = SocketAddr::new(
                                std::net::IpAddr::V4(std::net::Ipv4Addr::LOCALHOST),
                                gst_rx_port,
                            );

                            // 0. Preferred: libnice OC2007R2 ICE + Pseudo-TLS TCP 443 / UDP 3478 Edge relay!
                            if let Some(mut nice) = nice_ev.lock().await.take() {
                                let sections = parse_sdp_sections(&sdp_answer);
                                let video_mcu_ssrcs: Vec<u32> = sections
                                    .iter()
                                    .filter(|s| s.media_type == "video" && s.remote_port > 0)
                                    .filter_map(|s| s.ssrc_range_start)
                                    .collect();
                                if gallery {
                                    println!(
                                        "[gallery] Negotiated {} video channels from MCU: mcu_ssrcs={video_mcu_ssrcs:?}",
                                        video_mcu_ssrcs.len()
                                    );
                                }
                                let audio_sec = sections.iter().find(|s| s.media_type == "audio");
                                let video_sec = sections
                                    .iter()
                                    .find(|s| s.media_type == "video" && s.remote_port > 0);
                                let audio_remote_key = audio_sec
                                    .and_then(|s| s.remote_srtp_key.clone())
                                    .unwrap_or_else(|| remote_key.clone());

                                // Optional video/VbSS stream bridge + SRTCP VSR bridge
                                #[allow(clippy::type_complexity)]
                                let mut vid_tx_rx: Option<(
                                    Option<SrtpVideoSender>,
                                    SrtpVideoReceiver,
                                    Option<SrtpRtcpBridge>,
                                    u8,
                                    u32,
                                )> = None;
                                if want_video
                                    && let Some(vsec) = video_sec
                                    && let Some(v_remote_key) = &vsec.remote_srtp_key
                                {
                                    let v_rx_port = prealloc_v_rx_port;
                                    let v_rx_addr: SocketAddr =
                                        format!("127.0.0.1:{v_rx_port}").parse().unwrap();
                                    let v_pt = vsec.payload_types.first().copied().unwrap_or(122);
                                    let v_remote_ssrc = vsec.ssrc_range_start.unwrap_or(0);
                                    match nice.start_video_bridge(&sdp_answer, v_rx_addr).await {
                                        Ok(v_tx_target) => {
                                            let vcfg = SrtpEndpointConfig {
                                                local_bind_port: v_rx_port,
                                                remote_host: "127.0.0.1".into(),
                                                remote_port: v_tx_target.port(),
                                                local_key: vkey_ev.raw,
                                                remote_key: v_remote_key.raw,
                                            };
                                            let vrtcp_rx_addr: SocketAddr =
                                                format!("127.0.0.1:{prealloc_vrtcp_rx_port}")
                                                    .parse()
                                                    .unwrap();
                                            let rtcp_bridge = match nice
                                                .start_video_rtcp_bridge(vrtcp_rx_addr)
                                                .await
                                            {
                                                Ok(rtcp_tx_target) => {
                                                    let rcfg = SrtpEndpointConfig {
                                                        local_bind_port: prealloc_vrtcp_rx_port,
                                                        remote_host: "127.0.0.1".into(),
                                                        remote_port: rtcp_tx_target.port(),
                                                        local_key: vkey_ev.raw,
                                                        remote_key: v_remote_key.raw,
                                                    };
                                                    SrtpRtcpBridge::new(&rcfg).ok().inspect(|b| {
                                                        let _ = b.start();
                                                    })
                                                }
                                                Err(_) => None,
                                            };
                                            if gallery {
                                                if let Ok((grx, mut stream_rx)) =
                                                    MultiStreamVideoReceiver::new(
                                                        &vcfg,
                                                        i32::from(v_pt),
                                                        true,
                                                    )
                                                {
                                                    let _ = grx.start();
                                                    let seen_ssrcs =
                                                        Arc::new(Mutex::new(Vec::<u32>::new()));
                                                    let seen_clone = Arc::clone(&seen_ssrcs);
                                                    tokio::spawn(async move {
                                                        while let Some(st) = stream_rx.recv().await
                                                        {
                                                            let mut g = seen_clone.lock().await;
                                                            if !g.contains(&st.ssrc) {
                                                                g.push(st.ssrc);
                                                                println!(
                                                                    "[gallery] NEW REMOTE VIDEO STREAM ssrc={} (total_streams={})",
                                                                    st.ssrc,
                                                                    g.len()
                                                                );
                                                            }
                                                        }
                                                    });
                                                    let msis_for_loop = Arc::clone(&gallery_msis);
                                                    let rb_for_loop = rtcp_bridge;
                                                    let seen_for_stats = Arc::clone(&seen_ssrcs);
                                                    let mut stop_rx = shutdown_rx_ev.clone();
                                                    tokio::spawn(async move {
                                                        let mut req_id: u16 = 1;
                                                        loop {
                                                            tokio::select! {
                                                                _ = stop_rx.changed() => {
                                                                    if *stop_rx.borrow() {
                                                                        break;
                                                                    }
                                                                }
                                                                _ = tokio::time::sleep(std::time::Duration::from_secs(2)) => {}
                                                            }
                                                            let targets =
                                                                msis_for_loop.lock().await.clone();
                                                            if let Some(ref rb) = rb_for_loop {
                                                                if targets.is_empty() {
                                                                    let vsr = build_ms_rtp_vsr_rtcp(
                                                                        1001,
                                                                        v_remote_ssrc,
                                                                        MS_RTP_VSR_SOURCE_ANY,
                                                                        req_id,
                                                                        v_pt,
                                                                    );
                                                                    req_id = req_id
                                                                        .wrapping_add(1)
                                                                        .max(1);
                                                                    rb.send_rtcp(&vsr);
                                                                } else {
                                                                    for (idx, (msi, pname)) in
                                                                        targets
                                                                            .iter()
                                                                            .take(
                                                                                video_mcu_ssrcs
                                                                                    .len()
                                                                                    .max(1),
                                                                            )
                                                                            .enumerate()
                                                                    {
                                                                        let sender_ssrc = 1001u32
                                                                            + (idx as u32) * 100;
                                                                        let mcu_s = video_mcu_ssrcs
                                                                            .get(idx)
                                                                            .copied()
                                                                            .unwrap_or(
                                                                                v_remote_ssrc,
                                                                            );
                                                                        let vsr =
                                                                            build_ms_rtp_vsr_rtcp(
                                                                                sender_ssrc,
                                                                                mcu_s,
                                                                                *msi,
                                                                                req_id,
                                                                                v_pt,
                                                                            );
                                                                        req_id = req_id
                                                                            .wrapping_add(1)
                                                                            .max(1);
                                                                        rb.send_rtcp(&vsr);
                                                                        if req_id <= 12 {
                                                                            println!(
                                                                                "[gallery] Sent VSR slot={idx} sender_ssrc={sender_ssrc} media_ssrc={mcu_s} -> msi={msi} ({pname})"
                                                                            );
                                                                        }
                                                                    }
                                                                }
                                                            }
                                                            let ssrcs =
                                                                seen_for_stats.lock().await.clone();
                                                            println!(
                                                                "[gallery-stats] streams={} ({ssrcs:?}) | total_decoded_h264={} | known_msis={}",
                                                                ssrcs.len(),
                                                                grx.rx_decoded_frames(),
                                                                targets.len()
                                                            );
                                                        }
                                                        grx.stop();
                                                    });
                                                }
                                            } else if let Ok(vr) =
                                                SrtpVideoReceiver::new_with_frame_dump(
                                                    &vcfg,
                                                    i32::from(v_pt),
                                                    true,
                                                    dump_frame.clone(),
                                                )
                                            {
                                                let _ = vr.start();
                                                let vs = if video_rx_only {
                                                    None
                                                } else {
                                                    SrtpVideoSender::new_test_pattern_named(
                                                        &vcfg,
                                                        u32::from(v_pt),
                                                        &video_pattern,
                                                    )
                                                    .ok()
                                                    .inspect(|s| {
                                                        let _ = s.start();
                                                    })
                                                };
                                                println!(
                                                    "[av]    LIVE H.264 VIDEO/VbSS SDES-SRTP + RTCP VSR ACTIVE (pt={v_pt}, mcu_ssrc={v_remote_ssrc}, tx={}, pattern={video_pattern})!",
                                                    vs.is_some()
                                                );
                                                vid_tx_rx = Some((
                                                    vs,
                                                    vr,
                                                    rtcp_bridge,
                                                    v_pt,
                                                    v_remote_ssrc,
                                                ));
                                            }
                                        }
                                        Err(e) => {
                                            eprintln!("[ice]   video bridge failed: {e}");
                                        }
                                    }
                                }

                                match nice.start_media_bridge(&sdp_answer, gst_rx_addr).await {
                                    Ok(gst_tx_target) => {
                                        let cfg = SrtpEndpointConfig {
                                            local_bind_port: gst_rx_port,
                                            remote_host: "127.0.0.1".into(),
                                            remote_port: gst_tx_target.port(),
                                            local_key: key_ev.raw,
                                            remote_key: audio_remote_key.raw,
                                        };
                                        match SrtpAudioTransport::new(&cfg, test_audio) {
                                            Ok(mut transport) => {
                                                transport.set_muted(false);
                                                if let Err(e) = transport.start() {
                                                    eprintln!("[av]    SRTP start failed: {e}");
                                                } else {
                                                    println!(
                                                        "[av]    LIVE libnice OC2007R2 + PipeWire SDES-SRTP G.722 AUDIO ACTIVE!"
                                                    );
                                                    let mut stop_rx = shutdown_rx_ev.clone();
                                                    tokio::spawn(async move {
                                                        let mut vsr_req_id: u16 = 1;
                                                        let mut tick: u32 = 0;
                                                        loop {
                                                            tokio::select! {
                                                                _ = stop_rx.changed() => {
                                                                    if *stop_rx.borrow() {
                                                                        break;
                                                                    }
                                                                }
                                                                _ = tokio::time::sleep(std::time::Duration::from_secs(2)) => {}
                                                            }
                                                            tick = tick.wrapping_add(1);
                                                            if let Some((
                                                                _,
                                                                ref vr,
                                                                ref rtcp_bridge,
                                                                v_pt,
                                                                v_remote_ssrc,
                                                            )) = vid_tx_rx
                                                            {
                                                                if nice.is_video_ice_connected()
                                                                    && tick.is_multiple_of(2)
                                                                    && let Some(rb) = rtcp_bridge
                                                                {
                                                                    let target_msi = if tick % 4
                                                                        == 2
                                                                    {
                                                                        rb.discovered_remote_msi()
                                                                            .unwrap_or(
                                                                            MS_RTP_VSR_SOURCE_ANY,
                                                                        )
                                                                    } else {
                                                                        MS_RTP_VSR_SOURCE_ANY
                                                                    };
                                                                    let vsr = build_ms_rtp_vsr_rtcp(
                                                                        1001,
                                                                        v_remote_ssrc,
                                                                        target_msi,
                                                                        vsr_req_id,
                                                                        v_pt,
                                                                    );
                                                                    rb.send_rtcp(&vsr);
                                                                    vsr_req_id =
                                                                        vsr_req_id.wrapping_add(1);
                                                                }
                                                                let rtcp_rx = rtcp_bridge
                                                                    .as_ref()
                                                                    .map(|b| b.rx_decrypted_count())
                                                                    .unwrap_or(0);
                                                                println!(
                                                                    "[av-stats] ice_ok={} | srtp_tx={} | srtp_rx={} | decoded_g722={} | vid_ice={} | vid_tx={} | vid_rx={} | decoded_h264={} | rtcp_rx={}",
                                                                    nice.is_ice_connected(),
                                                                    nice.srtp_tx_count(),
                                                                    nice.srtp_rx_count(),
                                                                    transport.rx_decoded_frames(),
                                                                    nice.is_video_ice_connected(),
                                                                    nice.video_srtp_tx_count(),
                                                                    nice.video_srtp_rx_count(),
                                                                    vr.rx_decoded_frames(),
                                                                    rtcp_rx
                                                                );
                                                            } else {
                                                                println!(
                                                                    "[av-stats] ice_ok={} | srtp_tx={} | srtp_rx={} | decoded_g722_frames={}",
                                                                    nice.is_ice_connected(),
                                                                    nice.srtp_tx_count(),
                                                                    nice.srtp_rx_count(),
                                                                    transport.rx_decoded_frames()
                                                                );
                                                            }
                                                        }
                                                        if let Some((vs, vr, rb, _, _)) = vid_tx_rx
                                                        {
                                                            if let Some(s) = vs {
                                                                s.stop();
                                                            }
                                                            vr.stop();
                                                            if let Some(b) = rb {
                                                                b.stop();
                                                            }
                                                        }
                                                        transport.stop();
                                                        drop(nice);
                                                    });
                                                }
                                            }
                                            Err(e) => {
                                                eprintln!("[av]    SRTP init failed: {e}");
                                            }
                                        }
                                        continue;
                                    }
                                    Err(e) => {
                                        eprintln!("[ice]   libnice start_media_bridge failed: {e}");
                                    }
                                }
                            }

                            // 1. Fallback: pure-Rust [MS-TURN] TCP 443 Edge relay tunnel!
                            // TCP-allocated relay MUST connect to the remote MCU's `tcp-pass` candidate!
                            let remote_tcp_addr = tcp_pass
                                .as_ref()
                                .and_then(|(h, p)| {
                                    h.parse::<std::net::IpAddr>()
                                        .ok()
                                        .map(|ip| SocketAddr::new(ip, *p))
                                })
                                .or_else(|| {
                                    parsed
                                        .remote_ip
                                        .parse::<std::net::IpAddr>()
                                        .ok()
                                        .map(|ip| SocketAddr::new(ip, parsed.remote_port))
                                });
                            if let (Some(alloc), Some(remote_peer)) =
                                (turn_ev.lock().await.take(), remote_tcp_addr)
                            {
                                println!(
                                    "[av]    Activating [MS-TURN] TCP 443 tunnel ({} -> {remote_peer})...",
                                    alloc.relayed_addr
                                );
                                match spawn_ms_turn_tcp_srtp_bridge(
                                    alloc,
                                    remote_peer,
                                    local_ice_ufrag.clone(),
                                    local_ice_pwd.clone(),
                                    r_ufrag.clone(),
                                    r_pwd.clone(),
                                    gst_rx_addr,
                                )
                                .await
                                {
                                    Ok(bridge) => {
                                        let cfg = SrtpEndpointConfig {
                                            local_bind_port: gst_rx_port,
                                            remote_host: "127.0.0.1".into(),
                                            remote_port: bridge.gst_tx_target.port(),
                                            local_key: key_ev.raw,
                                            remote_key: remote_key.raw,
                                        };
                                        match SrtpAudioTransport::new(&cfg, false) {
                                            Ok(mut transport) => {
                                                transport.set_muted(false);
                                                if let Err(e) = transport.start() {
                                                    eprintln!("[av]    SRTP start failed: {e}");
                                                } else {
                                                    println!(
                                                        "[av]    LIVE [MS-TURN] TCP 443 + PipeWire SDES-SRTP G.722 AUDIO ACTIVE!"
                                                    );
                                                    let mut stop_rx = shutdown_rx_ev.clone();
                                                    tokio::spawn(async move {
                                                        loop {
                                                            tokio::select! {
                                                                _ = stop_rx.changed() => {
                                                                    if *stop_rx.borrow() {
                                                                        break;
                                                                    }
                                                                }
                                                                _ = tokio::time::sleep(std::time::Duration::from_secs(2)) => {}
                                                            }
                                                            println!(
                                                                "[av-stats] ice_ok={} | srtp_tx={} | srtp_rx={} | decoded_g722_frames={}",
                                                                bridge.is_ice_connected(),
                                                                bridge.srtp_tx_count(),
                                                                bridge.srtp_rx_count(),
                                                                transport.rx_decoded_frames()
                                                            );
                                                        }
                                                        transport.stop();
                                                        bridge.stop();
                                                    });
                                                }
                                            }
                                            Err(e) => {
                                                eprintln!("[av]    SRTP init failed: {e}");
                                            }
                                        }
                                        continue;
                                    }
                                    Err(e) => {
                                        eprintln!("[av]    [MS-TURN] TCP 443 bridge failed: {e}");
                                    }
                                }
                            }

                            // 2. Fallback: ICE-TCP `tcp-pass` or direct UDP
                            let bridge_res = if let Some((tcp_ip, tcp_port)) = tcp_pass {
                                if let Ok(ip) = tcp_ip.parse::<std::net::IpAddr>() {
                                    let tcp_peer = SocketAddr::new(ip, tcp_port);
                                    println!("[av]    Trying ICE-TCP tcp-pass relay {tcp_peer}...");
                                    spawn_ice_tcp_srtp_bridge(
                                        tcp_peer,
                                        local_ice_ufrag.clone(),
                                        local_ice_pwd.clone(),
                                        r_ufrag.clone(),
                                        r_pwd.clone(),
                                        gst_rx_addr,
                                    )
                                    .await
                                } else {
                                    Err(conflux_sfb::SfbError::MediaNegotiation(
                                        "bad tcp-pass addr".into(),
                                    ))
                                }
                            } else {
                                Err(conflux_sfb::SfbError::MediaNegotiation(
                                    "no tcp-pass candidate".into(),
                                ))
                            };

                            let bridge_res = match bridge_res {
                                Ok(b) => Ok(b),
                                Err(tcp_err) => {
                                    println!(
                                        "[av]    ICE-TCP unavailable ({tcp_err}), falling back to UDP..."
                                    );
                                    if let (Ok(ip), Some(udp_sock)) = (
                                        parsed.remote_ip.parse::<std::net::IpAddr>(),
                                        udp_ev.lock().await.take(),
                                    ) {
                                        let remote_peer = SocketAddr::new(ip, parsed.remote_port);
                                        spawn_ice_srtp_bridge(
                                            udp_sock,
                                            remote_peer,
                                            local_ice_ufrag.clone(),
                                            local_ice_pwd.clone(),
                                            r_ufrag,
                                            r_pwd,
                                            gst_rx_addr,
                                        )
                                        .await
                                    } else {
                                        Err(tcp_err)
                                    }
                                }
                            };

                            match bridge_res {
                                Ok(bridge) => {
                                    let cfg = SrtpEndpointConfig {
                                        local_bind_port: gst_rx_port,
                                        remote_host: "127.0.0.1".into(),
                                        remote_port: bridge.gst_tx_target.port(),
                                        local_key: key_ev.raw,
                                        remote_key: remote_key.raw,
                                    };
                                    match SrtpAudioTransport::new(&cfg, false) {
                                        Ok(mut transport) => {
                                            transport.set_muted(false);
                                            if let Err(e) = transport.start() {
                                                eprintln!("[av]    SRTP start failed: {e}");
                                            } else {
                                                println!(
                                                    "[av]    Live ICE + PipeWire SDES-SRTP G.722 audio ACTIVE!"
                                                );
                                                let mut stop_rx = shutdown_rx_ev.clone();
                                                tokio::spawn(async move {
                                                    loop {
                                                        tokio::select! {
                                                            _ = stop_rx.changed() => {
                                                                if *stop_rx.borrow() {
                                                                    break;
                                                                }
                                                            }
                                                            _ = tokio::time::sleep(std::time::Duration::from_secs(2)) => {}
                                                        }
                                                        println!(
                                                            "[av-stats] ice_ok={} | srtp_tx={} | srtp_rx={} | decoded_g722_frames={}",
                                                            bridge.is_ice_connected(),
                                                            bridge.srtp_tx_count(),
                                                            bridge.srtp_rx_count(),
                                                            transport.rx_decoded_frames()
                                                        );
                                                    }
                                                    transport.stop();
                                                    bridge.stop();
                                                });
                                            }
                                        }
                                        Err(e) => {
                                            eprintln!("[av]    SRTP init failed: {e}");
                                        }
                                    }
                                }
                                Err(e) => eprintln!("[av]    ICE bridge failed: {e}"),
                            }
                        }
                    }
                }
                MeetingEvent::ApplicationSharingNegotiated { .. } => {}
                MeetingEvent::ScreenShareFailed { reason } => {
                    eprintln!("[screenshare] Failed: {reason}");
                }
                MeetingEvent::Error(err) => eprintln!("[error] {err}"),
                MeetingEvent::ParticipantVideoChanged {
                    display_name,
                    video_msi,
                    active,
                    ..
                } => {
                    if let Some(msi) = video_msi {
                        let pname = display_name.unwrap_or_else(|| format!("MSI-{msi}"));
                        if active && !pname.eq_ignore_ascii_case(&self_name_ev) {
                            let mut g = gallery_msis.lock().await;
                            if !g.iter().any(|(m, _)| *m == msi) {
                                println!(
                                    "[gallery] Discovered remote video participant: {pname} (msi={msi})"
                                );
                                g.push((msi, pname));
                            }
                        }
                    }
                }
                MeetingEvent::ParticipantAudioChanged {
                    participant_id,
                    audio_muted,
                } => {
                    println!("[audio] {participant_id} muted={audio_muted}");
                }
                MeetingEvent::LocalAudioMuted(muted) => {
                    println!("[audio] Local audio muted by organizer: {muted}");
                }
                MeetingEvent::LocalParticipantUpdated {
                    participant_id,
                    role,
                } => {
                    println!("[self] Local participant {participant_id} role={role:?}");
                }
            }
        }
    });

    client.lock().await.join(&url, &name).await?;
    println!(
        "Type a chat message and press Enter, '/av' to send addAudioVideo offer, or '/quit' to leave."
    );

    let stdin = BufReader::new(io::stdin());
    let mut lines = stdin.lines();
    #[cfg(unix)]
    let mut sigterm = tokio::signal::unix::signal(tokio::signal::unix::SignalKind::terminate())?;
    loop {
        #[cfg(unix)]
        let maybe_line = tokio::select! {
            res = lines.next_line() => res?,
            _ = tokio::signal::ctrl_c() => {
                println!("[exit]  SIGINT received — leaving meeting cleanly...");
                None
            }
            _ = sigterm.recv() => {
                println!("[exit]  SIGTERM received — leaving meeting cleanly...");
                None
            }
        };
        #[cfg(not(unix))]
        let maybe_line = tokio::select! {
            res = lines.next_line() => res?,
            _ = tokio::signal::ctrl_c() => {
                println!("[exit]  SIGINT received — leaving meeting cleanly...");
                None
            }
        };
        let Some(line) = maybe_line else {
            break;
        };
        let trimmed = line.trim();
        if trimmed == "/quit" || trimmed == "/leave" {
            break;
        }
        if trimmed == "/av" {
            let offer = build_audio_sdp_offer(
                "1001",
                &local_ip,
                local_udp_port,
                &local_key.to_sdp_inline_base64(),
            );
            match client.lock().await.add_audio_video(&offer).await {
                Ok(()) => println!(
                    "[av]    Sent addAudioVideo SDES-SRTP offer ({local_ip}:{local_udp_port})"
                ),
                Err(e) => eprintln!("[av]    addAudioVideo failed: {e}"),
            }
            continue;
        }
        if !trimmed.is_empty() {
            client.lock().await.send_chat(trimmed).await?;
        }
    }
    let _ = shutdown_tx.send(true);
    tokio::time::sleep(std::time::Duration::from_millis(60)).await;
    client.lock().await.leave().await?;
    Ok(())
}
