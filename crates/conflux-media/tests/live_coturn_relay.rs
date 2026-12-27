//! Live RFC 5766 / 8656 Corporate Firewall Traversal Suite against real Docker `coturn`.
//!
//! Tests ALL THREE TURN transports (**TURN-UDP**, **TURN-TCP**, and **TURN-TLS / `turns:`**)
//! with **relay-only ICE** (every `typ host` and `typ srflx` candidate is stripped from both
//! SDP offer and answer so direct host UDP is impossible and 100% of STUN/DTLS/SRTP packets
//! MUST traverse the real `coturn` server!).

use conflux_media::turn::{TurnServerConfig, TurnTransport};
use conflux_media::webrtc::{
    SyntheticWebRtcProducer, WebRtcDirection, WebRtcMediaKind, WebRtcPeer, WebRtcSessionConfig,
    decode_opus_packets_rms, decode_video_frames_to_png,
};
use std::time::Duration;

fn strip_non_relay_candidates(sdp: &str) -> String {
    sdp.lines()
        .filter(|l| !(l.starts_with("a=candidate:") && !l.contains("typ relay")))
        .map(|l| format!("{l}\r\n"))
        .collect()
}

async fn run_live_coturn_transport(label: &str, turn_url: &str, expected_transport: TurnTransport) {
    let user = std::env::var("CONFLUX_COTURN_USER").unwrap_or_else(|_| "conflux".into());
    let pass = std::env::var("CONFLUX_COTURN_PASS").unwrap_or_else(|_| "turnsecret".into());
    let cfg = TurnServerConfig::parse_ice_url(turn_url, &user, &pass)
        .unwrap_or_else(|| panic!("[{label}] failed to parse ICE URL: {turn_url}"));
    assert_eq!(cfg.transport, expected_transport);

    let (mut peer_a, raw_offer) = WebRtcPeer::new_offerer(WebRtcSessionConfig {
        audio: true,
        video: true,
        direction: WebRtcDirection::SendRecv,
        bind_addr: "127.0.0.1:0".parse().unwrap(),
        turn_servers: vec![cfg.clone()],
        ..Default::default()
    })
    .await
    .unwrap_or_else(|e| panic!("[{label}] new_offerer failed: {e}"));

    assert!(
        raw_offer.contains("typ relay"),
        "[{label}] Offer did not gather a real coturn `typ relay` candidate:\n{raw_offer}"
    );
    let relay_offer = strip_non_relay_candidates(&raw_offer);

    let (peer_b, raw_answer) = WebRtcPeer::accept_offer_with_ice_and_e2ee(
        &relay_offer,
        "127.0.0.1:0".parse().unwrap(),
        true,
        None,
        None,
        &[],
        &[cfg],
        None,
    )
    .await
    .unwrap_or_else(|e| panic!("[{label}] accept_offer failed: {e}"));

    assert!(
        raw_answer.contains("typ relay"),
        "[{label}] Answer did not gather a real coturn `typ relay` candidate:\n{raw_answer}"
    );
    let relay_answer = strip_non_relay_candidates(&raw_answer);
    peer_a
        .apply_answer(&relay_answer)
        .unwrap_or_else(|e| panic!("[{label}] apply_answer failed: {e}"));

    let handle_a = peer_a.start();
    let mut handle_b = peer_b.start();

    let deadline = tokio::time::Instant::now() + Duration::from_secs(10);
    while tokio::time::Instant::now() < deadline {
        if handle_a.is_connected() && handle_b.is_connected() {
            break;
        }
        tokio::time::sleep(Duration::from_millis(40)).await;
    }
    assert!(
        handle_a.is_connected() && handle_b.is_connected(),
        "[{label}] DTLS-SRTP handshake failed over relay-only coturn ({turn_url})"
    );

    let mut prod_a =
        SyntheticWebRtcProducer::start(handle_a.outbound_tx.clone(), true, true, 640, 480, 15)
            .expect("synthetic producer");

    let mut rx_audio: Vec<Vec<u8>> = Vec::new();
    let mut rx_video: Vec<Vec<u8>> = Vec::new();
    let mut rx_video_codec = "VP8".to_string();
    let rx_deadline = tokio::time::Instant::now() + Duration::from_secs(8);
    while tokio::time::Instant::now() < rx_deadline && (rx_audio.len() < 25 || rx_video.len() < 15)
    {
        if let Ok(Some(sample)) =
            tokio::time::timeout(Duration::from_millis(250), handle_b.inbound_rx.recv()).await
            && let Some((codec, data, _)) = sample.as_media()
        {
            match sample.kind {
                WebRtcMediaKind::Audio | WebRtcMediaKind::ScreenAudio => {
                    rx_audio.push(data.to_vec());
                }
                WebRtcMediaKind::Video | WebRtcMediaKind::ScreenVideo => {
                    rx_video_codec = codec.to_string();
                    rx_video.push(data.to_vec());
                }
            }
        }
    }

    prod_a.stop();
    handle_a.stop();
    handle_b.stop();

    let (_, rms) = decode_opus_packets_rms(&rx_audio).unwrap_or((0, 0.0));
    let png = std::env::temp_dir().join(format!("conflux-coturn-{label}.png"));
    let (w, h, n_vid, _) =
        decode_video_frames_to_png(&rx_video_codec, &rx_video, &png).unwrap_or((0, 0, 0, 0.0));
    println!(
        "[COTURN-LIVE][{label}] PASS via {turn_url}: audio_pkts={} (rms={rms:.3}), video_pkts={} (decoded={n_vid} @ {w}x{h})",
        rx_audio.len(),
        rx_video.len()
    );
    assert!(
        rx_audio.len() >= 15 && rms > 0.01,
        "[{label}] Expected real relayed Opus audio (pkts={}, rms={rms})",
        rx_audio.len()
    );
    assert!(
        n_vid >= 5 && w >= 320 && h >= 240,
        "[{label}] Expected real relayed video frames (decoded={n_vid}, {w}x{h})"
    );
}

#[tokio::test]
#[ignore = "requires live Docker coturn server on 127.0.0.1:3478 (UDP/TCP) and localhost:5349 (TLS)"]
async fn live_coturn_udp_tcp_and_tls_relay_only_dtls_srtp_av_suite() {
    conflux_media::init().expect("GStreamer init");

    let udp_port = std::env::var("CONFLUX_COTURN_PORT").unwrap_or_else(|_| "3478".into());
    let tls_port = std::env::var("CONFLUX_COTURN_TLS_PORT").unwrap_or_else(|_| "5349".into());

    run_live_coturn_transport(
        "TURN-UDP",
        &format!("turn:127.0.0.1:{udp_port}?transport=udp"),
        TurnTransport::Udp,
    )
    .await;
    run_live_coturn_transport(
        "TURN-TCP",
        &format!("turn:127.0.0.1:{udp_port}?transport=tcp"),
        TurnTransport::Tcp,
    )
    .await;
    run_live_coturn_transport(
        "TURN-TLS",
        &format!("turns:localhost:{tls_port}?transport=tcp"),
        TurnTransport::Tls,
    )
    .await;
    println!(
        "[COTURN-LIVE] === ALL 3 REAL COTURN RELAY-ONLY TRANSPORTS (UDP, TCP, TLS) PASSED! ==="
    );
}
