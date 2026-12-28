//! Live Real-Browser (Google Chrome WebCrypto Insertable Streams) <-> Conflux H.264 + Opus
//! SFrame AES-128-GCM End-to-End Encryption Interop Test.
//!
//! Proves bidirectional wire compatibility between real Google Chrome (`crypto.subtle`
//! PBKDF2-HMAC-SHA256 100k + AES-128-GCM + `RTCRtpSender/Receiver.createEncodedStreams()`)
//! and Conflux's `WebRtcPeer` + `FrameCryptor` + GStreamer H.264 (`vah264enc` GPU / `x264enc`)
//! + Opus over live UDP ICE + DTLS-SRTP:
//!   1. Conflux GPU H.264 (`vah264enc`) + Opus encrypted -> Chrome WebCrypto decrypts with 0
//!      failures and renders non-black H.264 frames in `<video>`.
//!   2. Chrome fake H.264 webcam + Opus encrypted -> Conflux `FrameCryptor` decrypts with 0
//!      failures and decodes real H.264 PNGs + Opus audio.
//!   3. Wrong-passphrase Chrome peer gets 0 decrypted frames, `decryptFailures >= 15`, and
//!      blank `<video>` (`videoWidth == 0`).

use conflux_media::e2ee::{FrameCryptor, LIVEKIT_E2EE_SALT};
use conflux_media::webrtc::{
    SyntheticWebRtcProducer, WebRtcInboundPayload, WebRtcMediaKind, WebRtcPeer,
    decode_opus_packets_rms, decode_video_frames_to_png,
};
use conflux_media::{VideoCodec, VideoSource, WebRtcVideoSender};
use std::net::{IpAddr, Ipv4Addr, SocketAddr};
use std::path::PathBuf;
use std::sync::Arc;
use tokio::io::{AsyncReadExt, AsyncWriteExt};
use tokio::net::TcpListener;
use tokio::sync::Mutex;

const E2EE_PASSPHRASE: &str = "conflux-browser-h264-e2ee-2026";

#[derive(Debug, Default)]
struct ConfluxSideStats {
    negotiated_codec: Option<VideoCodec>,
    encoder_name: String,
    rx_opus: Vec<Vec<u8>>,
    rx_h264: Vec<Vec<u8>>,
    e2ee_encrypted: u64,
    e2ee_decrypted: u64,
    e2ee_decrypt_failures: u64,
}

async fn run_browser_session(
    chrome_passphrase: &str,
    expect_success: bool,
) -> (serde_json::Value, ConfluxSideStats) {
    let listener = TcpListener::bind("127.0.0.1:0")
        .await
        .expect("bind loopback signaling server");
    let port = listener.local_addr().unwrap().port();
    let base_url = format!("http://127.0.0.1:{port}/");

    let shared_stats = Arc::new(Mutex::new(ConfluxSideStats::default()));
    let active_keepalive: Arc<Mutex<Vec<Box<dyn std::any::Any + Send>>>> =
        Arc::new(Mutex::new(Vec::new()));
    let active_cryptor: Arc<Mutex<Option<conflux_media::SharedFrameCryptor>>> =
        Arc::new(Mutex::new(None));

    let stats_srv = Arc::clone(&shared_stats);
    let keep_srv = Arc::clone(&active_keepalive);
    let cry_srv = Arc::clone(&active_cryptor);
    let server_task = tokio::spawn(async move {
        loop {
            let Ok((mut sock, _)) = listener.accept().await else {
                break;
            };
            let stats_c = Arc::clone(&stats_srv);
            let keep_c = Arc::clone(&keep_srv);
            let cry_c = Arc::clone(&cry_srv);
            tokio::spawn(async move {
                let mut raw = Vec::with_capacity(16 * 1024);
                let mut buf = [0u8; 4096];
                let mut header_end = None;
                let mut content_len = 0usize;
                while let Ok(n) = sock.read(&mut buf).await {
                    if n == 0 {
                        break;
                    }
                    raw.extend_from_slice(&buf[..n]);
                    if header_end.is_none()
                        && let Some(pos) = raw.windows(4).position(|w| w == b"\r\n\r\n")
                    {
                        header_end = Some(pos + 4);
                        let hdr_str = String::from_utf8_lossy(&raw[..pos]);
                        for line in hdr_str.lines() {
                            if let Some((k, v)) = line.split_once(':')
                                && k.eq_ignore_ascii_case("content-length")
                            {
                                content_len = v.trim().parse().unwrap_or(0);
                            }
                        }
                    }
                    if let Some(he) = header_end
                        && raw.len() >= he + content_len
                    {
                        break;
                    }
                }
                let Some(he) = header_end else {
                    return;
                };
                let head = String::from_utf8_lossy(&raw[..he]).to_string();
                let body = &raw[he..raw.len().min(he + content_len)];
                let first_line = head.lines().next().unwrap_or("");
                if first_line.starts_with("GET / ") {
                    let html = "<!doctype html><html><body><video id=\"rxVideo\" autoplay muted playsinline width=\"640\" height=\"360\"></video></body></html>";
                    let resp = format!(
                        "HTTP/1.1 200 OK\r\nContent-Type: text/html; charset=utf-8\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{}",
                        html.len(),
                        html
                    );
                    let _ = sock.write_all(resp.as_bytes()).await;
                } else if first_line.starts_with("POST /offer") {
                    let json: serde_json::Value =
                        serde_json::from_slice(body).expect("parse offer JSON");
                    let offer_sdp = json["sdp"].as_str().expect("offer sdp").to_string();
                    let cryptor = FrameCryptor::from_passphrase(E2EE_PASSPHRASE, LIVEKIT_E2EE_SALT);
                    *cry_c.lock().await = Some(Arc::clone(&cryptor));

                    let loopback = SocketAddr::new(IpAddr::V4(Ipv4Addr::LOCALHOST), 0);
                    let (peer, answer_sdp) = WebRtcPeer::accept_offer_with_ice_and_e2ee(
                        &offer_sdp,
                        loopback,
                        false,
                        None,
                        None,
                        &[],
                        &[],
                        Some(cryptor),
                    )
                    .await
                    .expect("Conflux accept Chrome H.264 E2EE offer");

                    let negotiated = peer.negotiated_video_codec();
                    let mut handle = peer.start();
                    let outbound_tx = handle.outbound_tx.clone();
                    let kf_flag = handle.keyframe_flag();
                    let mut inbound_rx =
                        std::mem::replace(&mut handle.inbound_rx, tokio::sync::mpsc::channel(1).1);

                    let audio_prod = SyntheticWebRtcProducer::start(
                        outbound_tx.clone(),
                        true,
                        false,
                        640,
                        360,
                        15,
                    )
                    .expect("start Conflux Opus producer");
                    let video_tx = WebRtcVideoSender::start_with_codec(
                        VideoSource::TestPattern,
                        outbound_tx,
                        WebRtcMediaKind::Video,
                        negotiated,
                        None,
                        None,
                        640,
                        360,
                        20,
                    )
                    .expect("start Conflux H.264 encoder");
                    video_tx.set_keyframe_flag(kf_flag);
                    let enc_name = video_tx.encoder_label();

                    {
                        let mut st = stats_c.lock().await;
                        st.negotiated_codec = Some(negotiated);
                        st.encoder_name = enc_name;
                    }

                    let stats_rx = Arc::clone(&stats_c);
                    let rx_task = tokio::spawn(async move {
                        while let Some(sample) = inbound_rx.recv().await {
                            let WebRtcInboundPayload::Media { data, .. } = sample.payload else {
                                continue;
                            };
                            let mut st = stats_rx.lock().await;
                            match sample.kind {
                                WebRtcMediaKind::Audio | WebRtcMediaKind::ScreenAudio => {
                                    if st.rx_opus.len() < 150 {
                                        st.rx_opus.push(data.to_vec());
                                    }
                                }
                                WebRtcMediaKind::Video | WebRtcMediaKind::ScreenVideo => {
                                    if st.rx_h264.len() < 90 {
                                        st.rx_h264.push(data.to_vec());
                                    }
                                }
                            }
                        }
                    });

                    {
                        let mut k = keep_c.lock().await;
                        k.push(Box::new(handle));
                        k.push(Box::new(audio_prod));
                        k.push(Box::new(video_tx));
                        k.push(Box::new(rx_task));
                    }

                    let resp_body = serde_json::json!({ "sdp": answer_sdp }).to_string();
                    let resp = format!(
                        "HTTP/1.1 200 OK\r\nContent-Type: application/json\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{}",
                        resp_body.len(),
                        resp_body
                    );
                    let _ = sock.write_all(resp.as_bytes()).await;
                }
            });
        }
    });

    let repo_root = PathBuf::from(env!("CARGO_MANIFEST_DIR"))
        .parent()
        .unwrap()
        .parent()
        .unwrap()
        .to_path_buf();
    let script = repo_root.join("docker/verify-e2ee-browser-h264.mjs");
    let expect_arg = if expect_success { "1" } else { "0" };
    let chrome_pass = chrome_passphrase.to_string();
    let out = tokio::task::spawn_blocking(move || {
        std::process::Command::new("node")
            .arg(script)
            .arg(&base_url)
            .arg(&chrome_pass)
            .arg(expect_arg)
            .output()
            .expect("spawn node docker/verify-e2ee-browser-h264.mjs")
    })
    .await
    .expect("join node task");

    server_task.abort();

    let stdout = String::from_utf8_lossy(&out.stdout).trim().to_string();
    let stderr = String::from_utf8_lossy(&out.stderr).trim().to_string();
    assert!(
        out.status.success(),
        "Browser H.264 E2EE driver failed (status={}):\nstdout={stdout}\nstderr={stderr}",
        out.status
    );
    let browser_json: serde_json::Value = serde_json::from_str(&stdout)
        .unwrap_or_else(|e| panic!("Invalid JSON from browser driver ({e}): {stdout}\n{stderr}"));

    if let Some(cry) = active_cryptor.lock().await.as_ref() {
        let es = cry.stats();
        let mut st = shared_stats.lock().await;
        st.e2ee_encrypted = es.encrypted_frames;
        st.e2ee_decrypted = es.decrypted_frames;
        st.e2ee_decrypt_failures = es.decrypt_failures;
    }
    // Drop live media handles cleanly before returning
    active_keepalive.lock().await.clear();

    let final_stats = std::mem::take(&mut *shared_stats.lock().await);
    (browser_json, final_stats)
}

#[tokio::test]
#[ignore = "requires local Google Chrome / Chromium + Node.js (`cargo test -p conflux-media --test live_browser_h264_e2ee -- --ignored --nocapture`)"]
async fn live_chrome_webcrypto_and_conflux_h264_sframe_e2ee_interop_e2e() {
    let _ = conflux_media::init();

    // 1. Authorized Chrome peer (matching passphrase) <-> Conflux H.264 GPU/CPU + Opus SFrame E2EE
    let (chrome_ok, conflux_ok) = run_browser_session(E2EE_PASSPHRASE, true).await;
    println!(
        "[BROWSER-H264-E2EE] Authorized Chrome stats: {}",
        serde_json::to_string_pretty(&chrome_ok).unwrap()
    );
    println!(
        "[BROWSER-H264-E2EE] Conflux stats: codec={:?} enc={} enc_frames={} dec_frames={} dec_fail={} rx_opus={} rx_h264={}",
        conflux_ok.negotiated_codec,
        conflux_ok.encoder_name,
        conflux_ok.e2ee_encrypted,
        conflux_ok.e2ee_decrypted,
        conflux_ok.e2ee_decrypt_failures,
        conflux_ok.rx_opus.len(),
        conflux_ok.rx_h264.len()
    );

    assert_eq!(
        conflux_ok.negotiated_codec,
        Some(VideoCodec::H264),
        "Conflux must negotiate H.264 with Chrome"
    );
    assert!(
        chrome_ok["decryptedVideo"].as_u64().unwrap_or(0) >= 15,
        "Chrome WebCrypto must decrypt >=15 Conflux H.264 frames: {chrome_ok}"
    );
    assert!(
        chrome_ok["decryptedAudio"].as_u64().unwrap_or(0) >= 15,
        "Chrome WebCrypto must decrypt >=15 Conflux Opus frames: {chrome_ok}"
    );
    assert_eq!(
        chrome_ok["decryptFailures"].as_u64().unwrap_or(999),
        0,
        "Chrome WebCrypto must have 0 decrypt failures on Conflux H.264+Opus stream: {chrome_ok}"
    );
    assert!(
        chrome_ok["rxVideoWidth"].as_u64().unwrap_or(0) >= 320
            && chrome_ok["nonBlackPixels"].as_u64().unwrap_or(0) > 10,
        "Chrome <video> must render non-black decoded Conflux H.264 frames: {chrome_ok}"
    );

    assert_eq!(
        conflux_ok.e2ee_decrypt_failures, 0,
        "Conflux must have 0 decrypt failures on Chrome WebCrypto H.264+Opus stream"
    );
    assert!(
        conflux_ok.rx_h264.len() >= 10 && conflux_ok.rx_opus.len() >= 10,
        "Conflux must receive & decrypt Chrome H.264 ({}) and Opus ({}) frames",
        conflux_ok.rx_h264.len(),
        conflux_ok.rx_opus.len()
    );
    let png_path = std::env::temp_dir().join("conflux-browser-h264-e2ee-rx.png");
    let (w, h, decoded_n, mean_luma) =
        decode_video_frames_to_png("H264", &conflux_ok.rx_h264, &png_path)
            .expect("Conflux GStreamer must decode Chrome's decrypted H.264 frames to PNG");
    let _ = std::fs::remove_file(&png_path);
    let (opus_samples, opus_rms) =
        decode_opus_packets_rms(&conflux_ok.rx_opus).expect("decode Chrome Opus audio");
    println!(
        "[BROWSER-H264-E2EE] Conflux decoded Chrome H.264 PNG: {w}x{h} ({decoded_n} frames, luma={mean_luma:.2}) | Opus: {opus_samples} samples rms={opus_rms:.4}"
    );
    assert!(
        w >= 320 && h >= 180 && decoded_n >= 3 && mean_luma > 1.0,
        "Expected decoded non-black H.264 frames from Chrome (got {w}x{h} n={decoded_n} luma={mean_luma})"
    );
    assert!(
        opus_samples >= 4000,
        "Expected decoded Opus PCM from Chrome (got {opus_samples} samples)"
    );

    // 2. Unauthorized Chrome peer (wrong passphrase) must fail to decrypt every frame
    let (chrome_bad, conflux_bad) = run_browser_session("wrong-browser-passphrase", false).await;
    println!(
        "[BROWSER-H264-E2EE] Unauthorized Chrome stats: {}",
        serde_json::to_string_pretty(&chrome_bad).unwrap()
    );
    assert_eq!(chrome_bad["decryptedVideo"].as_u64().unwrap_or(999), 0);
    assert_eq!(chrome_bad["decryptedAudio"].as_u64().unwrap_or(999), 0);
    assert!(
        chrome_bad["decryptFailures"].as_u64().unwrap_or(0) >= 15,
        "Wrong-key Chrome must reject encrypted frames: {chrome_bad}"
    );
    assert_eq!(chrome_bad["rxVideoWidth"].as_u64().unwrap_or(999), 0);
    assert_eq!(conflux_bad.e2ee_decrypted, 0);
    println!(
        "[BROWSER-H264-E2EE] === PASS: Bidirectional Chrome WebCrypto <-> Conflux ({}) H.264 + Opus SFrame E2EE verified! ===",
        conflux_ok.encoder_name
    );
}
