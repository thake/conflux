//! Built-in demo media & screen-sharing bot for standalone `conflux-sfb-mock` sessions.
//!
//! Lets you manually test-drive Conflux against live simulated remote video streams (1–9),
//! G.722 SRTP audio, interactive chat with typing indicators, and encrypted RDP screen sharing
//! without needing a real Skype for Business server or extra devices.

use crate::RunningMockServer;
use conflux_core::{activate_av_bridges, start_av_negotiation};
use conflux_sfb::{
    MeetingClient, MeetingEvent, MeetingState, SrtpKeyMaterial, accept_appsharing_xdata,
    parse_sdp_answer,
};
use conflux_sfb_media::{
    RdpFrame, SrtpAudioTransport, SrtpEndpointConfig, SrtpVideoSender, spawn_rdp_sharer,
};
use std::collections::HashMap;
use std::sync::Arc;
use std::time::Duration;
use tokio::net::TcpListener;
use tokio::sync::Mutex;
use tracing::{info, warn};

const DEMO_PATTERNS: &[&str] = &[
    "smpte",
    "ball",
    "checkers-8",
    "circular",
    "pinwheel",
    "spokes",
    "gamut",
    "smpte100",
    "snow",
];

#[derive(Debug, Clone)]
pub struct DemoBotConfig {
    pub video_streams: usize,
    pub audio: bool,
}

/// Binds a local TCP-PASS listener and constructs a valid SfB 2019 `applicationSharing` SDP
/// answer URI (`data:application/sdp;...`) for [`crate::MockServerConfig::appsharing_answer_href`].
pub async fn prepare_demo_appsharing()
-> std::io::Result<(TcpListener, SrtpKeyMaterial, String, String)> {
    let listener = TcpListener::bind("127.0.0.1:0").await?;
    let port = listener.local_addr()?.port();
    let server_key = SrtpKeyMaterial::generate();
    let ice_pwd = "mockappsharingicepassword24".to_string();
    let sdp = format!(
        "v=0\r\n\
         o=- 77777 1 IN IP4 127.0.0.1\r\n\
         s=mock-asmcu\r\n\
         c=IN IP4 127.0.0.1\r\n\
         t=0 0\r\n\
         m=applicationsharing {port} TCP/RTP/SAVP 127\r\n\
         c=IN IP4 127.0.0.1\r\n\
         a=setup:passive\r\n\
         a=connection:new\r\n\
         a=ice-ufrag:asrv\r\n\
         a=ice-pwd:{ice_pwd}\r\n\
         a=candidate:1 1 TCP-PASS 10000 127.0.0.1 {port} typ relay raddr 127.0.0.1 rport {port}\r\n\
         a=crypto:1 AES_CM_128_HMAC_SHA1_80 inline:{}|2^31|1:1\r\n\
         a=rtpmap:127 x-data/90000\r\n\
         a=sendonly\r\n",
        server_key.to_sdp_inline_base64()
    );
    let answer_href = format!(
        "data:application/sdp;charset=utf-8,{}",
        sdp.replace('%', "%25")
            .replace("\r\n", "%0D%0A")
            .replace('+', "%2B")
    );
    Ok((listener, server_key, ice_pwd, answer_href))
}

fn make_demo_slide_frame(width: u16, height: u16, tick: usize) -> RdpFrame {
    let mut rgba = vec![0u8; width as usize * height as usize * 4];
    let shift = (tick * 24) % width as usize;
    for y in 0..height as usize {
        for x in 0..width as usize {
            let idx = (y * width as usize + x) * 4;
            let (r, g, b) = if y < 56 {
                // Dark navy slide header bar
                (28, 45, 74)
            } else if y > height as usize - 28 {
                // Animated progress accent bar along the bottom
                if x < shift {
                    (52, 132, 228)
                } else {
                    (225, 232, 240)
                }
            } else {
                let bar = ((x + shift / 3) * 6 / width as usize) % 6;
                match bar {
                    0 => (240, 243, 248),
                    1 => (230, 210, 50),
                    2 => (45, 200, 215),
                    3 => (55, 195, 85),
                    4 => (205, 70, 195),
                    _ => (220, 65, 65),
                }
            };
            rgba[idx] = r;
            rgba[idx + 1] = g;
            rgba[idx + 2] = b;
            rgba[idx + 3] = 255;
        }
    }
    RdpFrame {
        width: width as u32,
        height: height as u32,
        rgba,
    }
}

/// Spawns a background encrypted RDP screen-sharing bot that accepts an incoming ICE-TCP `x-data`
/// viewer connection from Conflux and streams animated `640×360` slide frames.
pub fn spawn_demo_screenshare_bot(
    server: Arc<RunningMockServer>,
    listener: TcpListener,
    server_key: SrtpKeyMaterial,
    ice_pwd: String,
) -> tokio::task::JoinHandle<()> {
    tokio::spawn(async move {
        info!("Demo RDP screen-share bot waiting for a viewer to join...");
        let Some(offer_sdp) = server
            .wait_appsharing_offer_sdp(Duration::from_secs(3600))
            .await
        else {
            return;
        };
        let Some(client_key) = parse_sdp_answer(&offer_sdp).and_then(|p| p.remote_srtp_key) else {
            warn!("Demo RDP bot: client applicationSharing SDP missing SRTP key");
            return;
        };

        let mut tr =
            match accept_appsharing_xdata(listener, ice_pwd, server_key, client_key, 1).await {
                Ok(t) => t,
                Err(e) => {
                    warn!(error = %e, "Demo RDP bot failed to accept ICE-TCP x-data");
                    return;
                }
            };

        info!("Demo RDP screen-share bot connected — streaming animated 640×360 presentation");
        let (frame_tx, frame_rx) = tokio::sync::mpsc::channel::<RdpFrame>(4);
        let sharer = spawn_rdp_sharer(tr.tx.clone(), tr.take_rx(), frame_rx, 640, 360);

        let mut tick = 0usize;
        loop {
            let frame = make_demo_slide_frame(640, 360, tick);
            tick = tick.wrapping_add(1);
            if frame_tx.send(frame).await.is_err() {
                break;
            }
            tokio::time::sleep(Duration::from_millis(500)).await;
        }
        sharer.abort();
    })
}

/// Spawns a background demo media bot that joins `meeting_url`, negotiates ICE + SDES-SRTP with
/// the first connecting Conflux client, streams `cfg.video_streams` concurrent H.264/X-H264UC
/// video feeds (+ optional G.722 audio), and replies interactively to chat messages with typing
/// indicators.
pub fn spawn_demo_media_bot(
    meeting_url: String,
    cfg: DemoBotConfig,
) -> tokio::task::JoinHandle<()> {
    tokio::spawn(async move {
        let client = match MeetingClient::new() {
            Ok(c) => Arc::new(Mutex::new(c)),
            Err(e) => {
                warn!(error = %e, "Demo media bot failed to create MeetingClient");
                return;
            }
        };
        let mut events = client.lock().await.subscribe();
        if let Err(e) = client
            .lock()
            .await
            .join(&meeting_url, "Anna Weber (Demo Bot)")
            .await
        {
            warn!(error = %e, "Demo media bot failed to join meeting");
            return;
        }

        // Wait for Connected
        loop {
            match events.recv().await {
                Ok(MeetingEvent::StateChanged(MeetingState::Connected)) => break,
                Ok(_) => {}
                Err(_) => return,
            }
        }
        tokio::time::sleep(Duration::from_millis(50)).await;

        let local_audio_key = SrtpKeyMaterial::generate();
        let local_video_key = SrtpKeyMaterial::generate();
        let mut nice = match start_av_negotiation(
            &client,
            None,
            &local_audio_key.to_sdp_inline_base64(),
            Some(&local_video_key.to_sdp_inline_base64()),
            cfg.video_streams > 0,
            false,
            false,
        )
        .await
        {
            Ok(n) => n,
            Err(e) => {
                warn!(error = %e, "Demo media bot failed to gather ICE candidates");
                return;
            }
        };

        info!(
            streams = cfg.video_streams,
            audio = cfg.audio,
            "Demo media bot joined room and is ready for a Conflux client"
        );

        let mut active_senders: Vec<SrtpVideoSender> = Vec::new();
        let mut active_audio: Option<SrtpAudioTransport> = None;

        while let Ok(ev) = events.recv().await {
            match ev {
                MeetingEvent::AudioVideoNegotiated { sdp_answer } => {
                    if let Some(bridges) = activate_av_bridges(
                        &mut nice,
                        &sdp_answer,
                        local_video_key.raw,
                        54420,
                        Arc::new(Mutex::new(HashMap::new())),
                        Arc::new(Mutex::new(HashMap::new())),
                    )
                    .await
                    {
                        if cfg.audio
                            && let Some(ab) = bridges.audio
                        {
                            let audio_cfg = SrtpEndpointConfig {
                                local_bind_port: ab.local_rx_port,
                                remote_host: "127.0.0.1".into(),
                                remote_port: ab.remote_tx_port,
                                local_key: local_audio_key.raw,
                                remote_key: ab.remote_key,
                            };
                            if let Ok(tr) = SrtpAudioTransport::new(&audio_cfg, true)
                                && tr.start().is_ok()
                            {
                                active_audio = Some(tr);
                            }
                        }
                        if cfg.video_streams > 0
                            && let Some(vb) = bridges.video
                        {
                            let video_cfg = SrtpEndpointConfig {
                                local_bind_port: vb.local_rx_port,
                                remote_host: "127.0.0.1".into(),
                                remote_port: vb.remote_tx_port,
                                local_key: local_video_key.raw,
                                remote_key: vb.remote_key,
                            };
                            let pt = vb.payload_type as u32;
                            for idx in 0..cfg.video_streams.min(9) {
                                let ssrc = 4828u32 + (idx as u32) * 100;
                                let pattern = DEMO_PATTERNS[idx % DEMO_PATTERNS.len()];
                                if let Ok(tx) = SrtpVideoSender::new_test_pattern_with_ssrc(
                                    &video_cfg, pt, pattern, ssrc,
                                ) && tx.start().is_ok()
                                {
                                    active_senders.push(tx);
                                }
                            }
                            info!(
                                count = active_senders.len(),
                                "Demo media bot streaming live multiplexed H.264 gallery video"
                            );
                        }
                    }
                }
                MeetingEvent::ChatReceived(chat) if !chat.is_self => {
                    let c = Arc::clone(&client);
                    let reply = format!("Got it, {}! ({})", chat.sender_name, chat.text);
                    tokio::spawn(async move {
                        let _ = c.lock().await.send_typing_indicator().await;
                        tokio::time::sleep(Duration::from_millis(600)).await;
                        let _ = c.lock().await.send_chat(&reply).await;
                    });
                }
                _ => {}
            }
        }

        for tx in active_senders {
            tx.stop();
        }
        if let Some(a) = active_audio {
            a.stop();
        }
    })
}
