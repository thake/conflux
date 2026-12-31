use super::*;
use axum::Router;
use axum::extract::State;
use axum::extract::ws::{Message as AxumWsMsg, WebSocketUpgrade};
use axum::http::StatusCode;
use axum::response::IntoResponse;
use axum::routing::{get, post};
use base64::Engine;
use conflux_core::protocol::{
    ConferenceEvent, ConferenceState, MeetingBackend, WebRtcMediaCommand,
};
use conflux_rtc::webrtc::{WebRtcHandle, WebRtcPeer};
use serde_json::{Value, json};
use std::net::SocketAddr;
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, AtomicUsize, Ordering};
use std::time::Duration;
use tokio::net::UdpSocket;
use tokio::sync::{Mutex, Notify};

#[derive(Default)]
struct WireCapture {
    offers: Mutex<Vec<Value>>,
    trickle_candidates: Mutex<Vec<Value>>,
    selections: Mutex<Vec<Value>>,
    size_hints: Mutex<Vec<Value>>,
    offer_notify: Notify,
    candidates_notify: Notify,
    selection_notify: Notify,
    size_hint_notify: Notify,
    reconnected_notify: Notify,
    ws_connections: AtomicUsize,
    drop_first_ws: AtomicBool,
    reject_selection_until_fresh_adv: AtomicBool,
    fresh_adv_sent: AtomicBool,
    send_adv_on_reconnect: AtomicBool,
    server_peer: Mutex<Option<WebRtcHandle>>,
    turn_port: Mutex<Option<u16>>,
}

async fn start_local_stun_responder() -> (u16, tokio::task::JoinHandle<()>) {
    let sock = UdpSocket::bind("127.0.0.1:0").await.unwrap();
    let port = sock.local_addr().unwrap().port();
    let task = tokio::spawn(async move {
        let mut buf = [0u8; 512];
        while let Ok((n, from)) = sock.recv_from(&mut buf).await {
            if n < 20 {
                continue;
            }
            let msg_type = u16::from_be_bytes([buf[0], buf[1]]);
            let magic = u32::from_be_bytes([buf[4], buf[5], buf[6], buf[7]]);
            if msg_type != 0x0001 || magic != 0x2112_A442 {
                continue;
            }
            // RFC 5389 Binding Success Response with XOR-MAPPED-ADDRESS (198.51.100.42:54321)
            let mut resp = [0u8; 32];
            resp[0..2].copy_from_slice(&0x0101_u16.to_be_bytes());
            resp[2..4].copy_from_slice(&12_u16.to_be_bytes());
            resp[4..8].copy_from_slice(&magic.to_be_bytes());
            resp[8..20].copy_from_slice(&buf[8..20]);
            resp[20..22].copy_from_slice(&0x0020_u16.to_be_bytes()); // XOR-MAPPED-ADDRESS
            resp[22..24].copy_from_slice(&8_u16.to_be_bytes());
            resp[24] = 0x00;
            resp[25] = 0x01; // IPv4
            let xport = 54321_u16 ^ ((magic >> 16) as u16);
            let xip = u32::from(Ipv4Addr::new(198, 51, 100, 42)) ^ magic;
            resp[26..28].copy_from_slice(&xport.to_be_bytes());
            resp[28..32].copy_from_slice(&xip.to_be_bytes());
            let _ = sock.send_to(&resp, from).await;
        }
    });
    (port, task)
}

fn merge_candidates_for_str0m(offer_sdp: &str, data: &Value) -> String {
    if offer_sdp.contains("a=candidate:") {
        return offer_sdp.to_string();
    }
    let Some(cands) = data.get("candidates").and_then(Value::as_array) else {
        return offer_sdp.to_string();
    };
    let mut by_mline: HashMap<usize, Vec<String>> = HashMap::new();
    for c in cands {
        if let Some(s) = c.get("candidate").and_then(Value::as_str) {
            let idx = c.get("sdpMLineIndex").and_then(Value::as_u64).unwrap_or(0) as usize;
            by_mline.entry(idx).or_default().push(format!("a={s}"));
        }
    }
    let mut out = String::with_capacity(offer_sdp.len() + 256);
    let mut m_idx: Option<usize> = None;
    let mut inserted = false;
    for l in offer_sdp.lines() {
        if l.starts_with("m=") {
            m_idx = Some(m_idx.map_or(0, |n| n + 1));
            inserted = false;
        }
        out.push_str(l);
        out.push_str("\r\n");
        if !inserted
            && l.starts_with("c=")
            && let Some(idx) = m_idx
            && let Some(lines) = by_mline.get(&idx)
        {
            for cl in lines {
                out.push_str(cl);
                out.push_str("\r\n");
            }
            inserted = true;
        }
    }
    out
}

async fn start_capture_cms_server(
    cap: Arc<WireCapture>,
) -> (SocketAddr, tokio::task::JoinHandle<()>) {
    let payload = base64::engine::general_purpose::URL_SAFE_NO_PAD
        .encode(r#"{"callGuid":"call-1","participantGuid":"self-1"}"#);
    let jwt = format!("eyJhbGciOiJub25lIn0.{payload}.sig");

    let app = Router::new()
        .route("/{locale}/meeting/{id}", get(|| async { (StatusCode::OK, "<html></html>") }))
        .route("/branding/strings.json", get(|| async { (StatusCode::OK, "{}") }))
        .route("/branding/en-us.json", get(|| async { (StatusCode::OK, "{}") }))
        .route(
            "/api/configuration",
            get(|| async {
                let encoded = base64::engine::general_purpose::STANDARD
                    .encode(br#"{"serverVersion":"3.9","guestAccess":true}"#);
                (StatusCode::OK, encoded)
            }),
        )
        .route(
            "/api/lookup",
            post(|| async { (StatusCode::OK, axum::Json(json!({ "name": "Parity Room" }))) }),
        )
        .route("/api/clientAuditLog", post(|| async { StatusCode::OK }))
        .route("/api/eltaninauth", post(|| async { StatusCode::OK }))
        .route(
            "/api/join",
            post({
                let cap = Arc::clone(&cap);
                let jwt = jwt.clone();
                move || {
                    let cap = Arc::clone(&cap);
                    let jwt = jwt.clone();
                    async move {
                        let turn_port = *cap.turn_port.lock().await;
                        let turn_servers = match turn_port {
                            Some(port) => vec![json!({
                                "address": "127.0.0.1",
                                "udpPort": port,
                                "username": "",
                                "password": ""
                            })],
                            None => Vec::new(),
                        };
                        (
                            StatusCode::OK,
                            axum::Json(json!({ "jwt": jwt, "turnServers": turn_servers })),
                        )
                    }
                }
            }),
        )
        .route("/api/calls/leave", post(|| async { StatusCode::OK }))
        .route(
            "/websockify/",
            get(|State(cap): State<Arc<WireCapture>>, ws: WebSocketUpgrade| async move {
                ws.on_upgrade(move |mut socket| async move {
                    let conn_idx = cap.ws_connections.fetch_add(1, Ordering::SeqCst);
                    let (push_tx, mut push_rx) = mpsc::channel::<String>(16);
                    let mut req_id_seq = 5000_u64;

                    loop {
                        tokio::select! {
                            Some(msg_str) = push_rx.recv() => {
                                if socket.send(AxumWsMsg::Text(msg_str.into())).await.is_err() {
                                    break;
                                }
                            }
                            maybe_in = socket.recv() => {
                                let Some(Ok(frame)) = maybe_in else {
                                    break;
                                };
                                let AxumWsMsg::Text(txt) = frame else {
                                    continue;
                                };
                                let Ok(val) = serde_json::from_str::<Value>(&txt) else {
                                    continue;
                                };
                                let Some(method) = val.get("http-method").and_then(Value::as_str) else {
                                    continue;
                                };
                                let path = val.get("path").and_then(Value::as_str).unwrap_or("");
                                let req_id = val.get("requestId").and_then(Value::as_u64).unwrap_or(0);
                                let data = val.get("data").cloned().unwrap_or(Value::Null);

                                if (method, path) == ("POST", "/api/call/streams/selection")
                                    && cap.reject_selection_until_fresh_adv.load(Ordering::SeqCst)
                                    && !cap.fresh_adv_sent.load(Ordering::SeqCst)
                                {
                                    let err_ack = json!({
                                        "requestId": req_id,
                                        "status": 500,
                                        "data": { "error": "noStreamAdvertisementOnConnection" }
                                    })
                                    .to_string();
                                    let _ = socket.send(AxumWsMsg::Text(err_ack.into())).await;
                                    cap.selections.lock().await.push(json!({ "status": 500, "data": data }));
                                    cap.selection_notify.notify_waiters();
                                    continue;
                                }

                                let ack = json!({ "requestId": req_id, "status": 200, "data": {} }).to_string();
                                if socket.send(AxumWsMsg::Text(ack.into())).await.is_err() {
                                    break;
                                }

                                match (method, path) {
                                    ("POST", "/api/call/authentication") => {
                                        req_id_seq += 1;
                                        let push = json!({
                                            "requestId": req_id_seq,
                                            "http-method": "POST",
                                            "path": "/api/call/participation/status",
                                            "data": {
                                                "audioRemotelyBlocked": false,
                                                "videoRemotelyBlocked": false,
                                                "awaitingActivation": false
                                            }
                                        })
                                        .to_string();
                                        let _ = push_tx.send(push).await;
                                        if conn_idx > 0 {
                                            cap.reconnected_notify.notify_waiters();
                                            if cap.send_adv_on_reconnect.load(Ordering::SeqCst) {
                                                cap.fresh_adv_sent.store(true, Ordering::SeqCst);
                                                req_id_seq += 1;
                                                let adv = json!({
                                                    "requestId": req_id_seq,
                                                    "http-method": "POST",
                                                    "path": "/api/call/streams/advertisement",
                                                    "data": {
                                                        "streams": [{
                                                            "purpose": "Main",
                                                            "audioStreamIdentifier": "0",
                                                            "videoStreamIdentifier": "1",
                                                            "layouts": ["Default"]
                                                        }]
                                                    }
                                                })
                                                .to_string();
                                                let _ = push_tx.send(adv).await;
                                            }
                                        }
                                    }
                                    ("POST", "/api/call/description/offer") => {
                                        cap.offers.lock().await.push(data.clone());
                                        cap.offer_notify.notify_waiters();

                                        let raw_sdp = data
                                            .get("SDP")
                                            .and_then(Value::as_str)
                                            .unwrap_or_default();
                                        let merged = merge_candidates_for_str0m(raw_sdp, &data);
                                        let ans_sdp = {
                                            let mut guard = cap.server_peer.lock().await;
                                            if let Some(existing) = guard.as_ref() {
                                                existing.accept_reoffer(&merged).await.ok()
                                            } else {
                                                let (peer, ans) = WebRtcPeer::accept_offer(
                                                    &merged,
                                                    "127.0.0.1:0".parse().unwrap(),
                                                )
                                                .await
                                                .ok()
                                                .unzip();
                                                if let Some(p) = peer {
                                                    *guard = Some(p.start());
                                                }
                                                ans
                                            }
                                        };
                                        if let Some(sdp) = ans_sdp {
                                            req_id_seq += 1;
                                            let ans_push = json!({
                                                "requestId": req_id_seq,
                                                "http-method": "POST",
                                                "path": "/api/call/description/answer",
                                                "data": { "SDP": sdp }
                                            })
                                            .to_string();
                                            let _ = push_tx.send(ans_push).await;
                                        }

                                        if cap.offers.lock().await.len() == 1 {
                                            req_id_seq += 1;
                                            let adv_push = json!({
                                                "requestId": req_id_seq,
                                                "http-method": "POST",
                                                "path": "/api/call/streams/advertisement",
                                                "data": {
                                                    "streams": [
                                                        {
                                                            "purpose": "Main",
                                                            "audioStreamIdentifier": "0",
                                                            "videoStreamIdentifier": "1",
                                                            "layouts": ["Default"]
                                                        },
                                                        {
                                                            "purpose": "Extended",
                                                            "videoStreamIdentifier": "2",
                                                            "layouts": ["Presentation"]
                                                        }
                                                    ]
                                                }
                                            })
                                            .to_string();
                                            let _ = push_tx.send(adv_push).await;
                                        }
                                    }
                                    ("POST", "/api/call/description/candidates") => {
                                        cap.trickle_candidates.lock().await.push(data);
                                        cap.candidates_notify.notify_waiters();
                                    }
                                    ("POST", "/api/call/streams/selection") => {
                                        cap.selections.lock().await.push(data);
                                        cap.selection_notify.notify_waiters();
                                        if cap.drop_first_ws.swap(false, Ordering::SeqCst) {
                                            cap.reject_selection_until_fresh_adv
                                                .store(true, Ordering::SeqCst);
                                            let _ = socket.send(AxumWsMsg::Close(None)).await;
                                            break;
                                        }
                                    }
                                    ("POST", "/api/call/streams/size_hint") => {
                                        cap.size_hints.lock().await.push(data);
                                        cap.size_hint_notify.notify_waiters();
                                    }
                                    ("POST", "/api/call/messageBoard") => {
                                        // Hook to simulate ServerStreamSelection preemption deterministically
                                        req_id_seq += 1;
                                        let preempt = json!({
                                            "requestId": req_id_seq,
                                            "http-method": "POST",
                                            "path": "/api/call/streams/selection",
                                            "data": {
                                                "streams": [
                                                    { "purpose": "Main", "audio": true, "video": true },
                                                    { "purpose": "Extended", "audio": false, "video": false }
                                                ]
                                            }
                                        })
                                        .to_string();
                                        let _ = push_tx.send(preempt).await;
                                    }
                                    ("POST", "/api/call/session/end") => {
                                        break;
                                    }
                                    _ => {}
                                }
                            }
                        }
                    }
                })
                .into_response()
            }),
        )
        .with_state(cap);

    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let addr = listener.local_addr().unwrap();
    let srv = tokio::spawn(async move {
        let _ = axum::serve(listener, app).await;
    });
    (addr, srv)
}

#[test]
fn prepare_cms_sdp_offer_with_options_injects_rtcp_rsize_and_controls_candidates() {
    let raw = "\
v=0\r\n\
o=str0m-0.26.0 98765 2 IN IP4 0.0.0.0\r\n\
s=-\r\n\
t=0 0\r\n\
a=msid-semantic: WMS s1\r\n\
m=audio 9 UDP/TLS/RTP/SAVPF 111\r\n\
c=IN IP4 0.0.0.0\r\n\
a=rtcp-mux\r\n\
a=candidate:1 1 udp 2130706175 192.168.1.10 50000 typ host\r\n\
a=sendrecv\r\n\
a=msid:s1 a1\r\n\
a=ssrc:100 cname:old\r\n\
m=video 9 UDP/TLS/RTP/SAVPF 96\r\n\
c=IN IP4 0.0.0.0\r\n\
a=rtcp-mux\r\n\
a=rtcp-rsize\r\n\
a=candidate:1 1 udp 2130706175 192.168.1.10 50000 typ host\r\n\
a=sendrecv\r\n\
a=msid:s1 v1\r\n\
a=ssrc:200 cname:old\r\n";

    let initial = prepare_cms_sdp_offer_with_options(raw, 2, "Cname16CharToken", false);
    assert!(!initial.contains("a=candidate:"));
    assert!(
        initial.contains("a=rtcp-mux\r\na=rtcp-rsize\r\n"),
        "expected a=rtcp-rsize injected after a=rtcp-mux:\n{initial}"
    );
    // Video section already had a=rtcp-rsize -> must not duplicate it!
    assert_eq!(initial.matches("a=rtcp-rsize").count(), 2);

    let reoffer = prepare_cms_sdp_offer_with_options(raw, 3, "Cname16CharToken", true);
    assert!(reoffer.contains("o=- 98765 3 IN IP4 127.0.0.1"));
    assert_eq!(reoffer.matches("a=candidate:").count(), 2);
    assert_eq!(reoffer.matches("a=rtcp-rsize").count(), 2);
}

#[test]
fn prepare_cms_sdp_offer_with_options_replicates_bundle_candidates_to_all_mlines() {
    let raw_str0m_bundle = "\
v=0\r\n\
o=str0m-0.26.0 98765 3 IN IP4 0.0.0.0\r\n\
s=-\r\n\
t=0 0\r\n\
a=msid-semantic: WMS s1\r\n\
m=audio 9 UDP/TLS/RTP/SAVPF 111\r\n\
c=IN IP4 192.168.1.10\r\n\
a=rtcp-mux\r\n\
a=candidate:1 1 udp 2130706175 192.168.1.10 50000 typ host\r\n\
a=candidate:2 1 udp 1694498815 198.51.100.42 54321 typ srflx raddr 192.168.1.10 rport 50000\r\n\
a=sendrecv\r\n\
a=msid:s1 a1\r\n\
a=ssrc:100 cname:old\r\n\
m=video 9 UDP/TLS/RTP/SAVPF 96\r\n\
c=IN IP4 0.0.0.0\r\n\
a=rtcp-mux\r\n\
a=sendrecv\r\n\
a=msid:s1 v1\r\n\
a=ssrc:200 cname:old\r\n\
m=video 9 UDP/TLS/RTP/SAVPF 96\r\n\
c=IN IP4 0.0.0.0\r\n\
a=rtcp-mux\r\n\
a=sendonly\r\n\
a=msid:s2 sv1\r\n\
a=ssrc:300 cname:old\r\n";

    // Initial offer mode still strips all a=candidate: lines.
    let initial = prepare_cms_sdp_offer(raw_str0m_bundle, 2, "Cname16CharToken");
    assert!(!initial.contains("a=candidate:"));

    // Re-offer mode replicates m=0's candidates into m=1 and m=2 without duplicating m=0.
    let reoffer = prepare_cms_sdp_offer_with_options(raw_str0m_bundle, 3, "Cname16CharToken", true);
    let sections: Vec<&str> = reoffer.split("\r\nm=").skip(1).collect();
    assert_eq!(sections.len(), 3);
    for (idx, sec) in sections.iter().enumerate() {
        assert_eq!(
            sec.matches("a=candidate:").count(),
            2,
            "m-line {idx} must contain both replicated inline candidates:\n{reoffer}"
        );
    }
}

#[tokio::test]
async fn cms_backend_wire_parity_offer_all_candidates_size_hint_and_reoffer() {
    let (stun_port, stun_task) = start_local_stun_responder().await;
    let cap = Arc::new(WireCapture::default());
    *cap.turn_port.lock().await = Some(stun_port);
    let (addr, srv) = start_capture_cms_server(Arc::clone(&cap)).await;

    let url = format!("http://{addr}/en-US/meeting/5543327?passcode=1234");
    let mut backend = CmsBackend::new();
    backend.join(&url, "Parity User").await.unwrap();
    let bridge = backend.start_webrtc_media().await.unwrap().unwrap();

    // Wait for initial offer, stream selection, and initial size_hint
    tokio::time::timeout(Duration::from_secs(5), async {
        while cap.offers.lock().await.is_empty() {
            cap.offer_notify.notified().await;
        }
        while cap.selections.lock().await.is_empty() {
            cap.selection_notify.notified().await;
        }
        while cap.size_hints.lock().await.is_empty() {
            cap.size_hint_notify.notified().await;
        }
    })
    .await
    .expect("timed out waiting for initial CMS offer/selection/size_hint");

    // 1. Initial Offer #0 assertions: codecs, a=rtcp-rsize, all gathered candidates (host + srflx), no inline a=candidate:
    {
        let offers = cap.offers.lock().await;
        let offer0 = &offers[0];
        let sdp0 = offer0["SDP"].as_str().unwrap();
        assert!(
            !sdp0.contains("a=candidate:"),
            "initial offer SDP must strip inline candidates"
        );
        let m_count = sdp0.lines().filter(|l| l.starts_with("m=")).count();
        assert_eq!(m_count, 3);
        assert_eq!(
            sdp0.matches("a=rtcp-mux\r\na=rtcp-rsize\r\n").count(),
            3,
            "every m= section must inject a=rtcp-rsize after a=rtcp-mux:\n{sdp0}"
        );

        let pt_map: HashMap<String, String> = sdp0
            .lines()
            .filter_map(|l| l.strip_prefix("a=rtpmap:"))
            .filter_map(|r| {
                let (pt, rest) = r.split_once(' ')?;
                Some((pt.to_string(), rest.split('/').next()?.to_ascii_uppercase()))
            })
            .collect();
        let audio_codecs: Vec<&str> = sdp0
            .lines()
            .find(|l| l.starts_with("m=audio "))
            .unwrap()
            .split_whitespace()
            .skip(3)
            .filter_map(|pt| pt_map.get(pt).map(String::as_str))
            .collect();
        for codec in ["OPUS", "G722", "PCMU", "PCMA", "CN"] {
            assert!(
                audio_codecs.contains(&codec),
                "missing {codec} in {audio_codecs:?}"
            );
        }
        assert_eq!(audio_codecs[0], "OPUS");

        let video_codecs: Vec<&str> = sdp0
            .lines()
            .find(|l| l.starts_with("m=video "))
            .unwrap()
            .split_whitespace()
            .skip(3)
            .filter_map(|pt| pt_map.get(pt).map(String::as_str))
            .collect();
        assert_eq!(
            video_codecs[0], "VP8",
            "CMS video must offer VP8 first: {video_codecs:?}"
        );

        let cands0 = offer0["candidates"].as_array().unwrap();
        assert!(
            cands0
                .iter()
                .any(|c| c["candidate"].as_str().unwrap().contains("typ host")),
            "initial offer candidates must include typ host: {cands0:?}"
        );
        assert!(
            cands0
                .iter()
                .any(|c| c["candidate"].as_str().unwrap().contains("typ srflx")),
            "initial offer candidates must include gathered typ srflx/relay: {cands0:?}"
        );
    }

    // 2. Zero redundant /api/call/description/candidates after synchronous gathering
    assert!(
        cap.trickle_candidates.lock().await.is_empty(),
        "offer #0 already carries all synchronously gathered candidates; must not send duplicate trickle candidates"
    );

    // 3. Initial size_hint (1280x720) + SetRemoteVideoViewport update (780x493)
    assert_eq!(
        cap.size_hints.lock().await[0],
        json!({ "streams": [{ "purpose": "Main", "width": 1280, "height": 720, "no_go": [] }] })
    );
    bridge
        .cmd_tx
        .send(WebRtcMediaCommand::SetRemoteVideoViewport {
            mid: "1".into(),
            width: 780,
            height: 493,
            visible: true,
            priority: 1,
        })
        .await
        .unwrap();
    tokio::time::timeout(Duration::from_secs(3), async {
        while cap.size_hints.lock().await.len() < 2 {
            cap.size_hint_notify.notified().await;
        }
    })
    .await
    .expect("timed out waiting for SetRemoteVideoViewport size_hint");
    assert_eq!(
        cap.size_hints.lock().await[1],
        json!({ "streams": [{ "purpose": "Main", "width": 780, "height": 493, "no_go": [] }] })
    );

    // 4. Mid-call SetScreenShareActive re-offer: candidates: [] and inline a=candidate: preserved
    bridge
        .cmd_tx
        .send(WebRtcMediaCommand::SetScreenShareActive {
            active: true,
            width: 1280,
            height: 720,
            has_audio: false,
        })
        .await
        .unwrap();
    tokio::time::timeout(Duration::from_secs(4), async {
        while cap.offers.lock().await.len() < 2 {
            cap.offer_notify.notified().await;
        }
    })
    .await
    .expect("timed out waiting for SetScreenShareActive re-offer");
    {
        let offers = cap.offers.lock().await;
        let offer1 = &offers[1];
        assert_eq!(offer1["candidates"].as_array().unwrap().len(), 0);
        let sdp1 = offer1["SDP"].as_str().unwrap();
        let sections1: Vec<&str> = sdp1.split("\r\nm=").skip(1).collect();
        assert_eq!(sections1.len(), 3);
        for (idx, sec) in sections1.iter().enumerate() {
            assert!(
                sec.contains("a=candidate:"),
                "mid-call SetScreenShareActive re-offer m-line {idx} must contain inline a=candidate: lines:\n{sdp1}"
            );
        }
    }

    // 5. ServerStreamSelection preemption re-offer: candidates: [] and inline a=candidate: preserved
    backend.send_chat("trigger-preempt").await.unwrap();
    tokio::time::timeout(Duration::from_secs(4), async {
        while cap.offers.lock().await.len() < 3 {
            cap.offer_notify.notified().await;
        }
    })
    .await
    .expect("timed out waiting for ServerStreamSelection preemption re-offer");
    {
        let offers = cap.offers.lock().await;
        let offer2 = &offers[2];
        assert_eq!(offer2["candidates"].as_array().unwrap().len(), 0);
        let sdp2 = offer2["SDP"].as_str().unwrap();
        let sections2: Vec<&str> = sdp2.split("\r\nm=").skip(1).collect();
        assert_eq!(sections2.len(), 3);
        for (idx, sec) in sections2.iter().enumerate() {
            assert!(
                sec.contains("a=candidate:"),
                "mid-call ServerStreamSelection preemption re-offer m-line {idx} must contain inline a=candidate: lines:\n{sdp2}"
            );
        }
    }

    let _ = backend.leave().await;
    if let Some(sp) = cap.server_peer.lock().await.take() {
        sp.stop();
    }
    srv.abort();
    stun_task.abort();
}

#[tokio::test]
async fn cms_ws_reconnect_clears_stale_advertisement_and_avoids_premature_selection() {
    let cap = Arc::new(WireCapture::default());
    cap.drop_first_ws.store(true, Ordering::SeqCst);
    let (addr, srv) = start_capture_cms_server(Arc::clone(&cap)).await;

    let url = format!("http://{addr}/en-US/meeting/5543327?passcode=1234");
    let mut backend = CmsBackend::new();
    let mut events = backend.subscribe();
    backend.join(&url, "Reconnect User").await.unwrap();
    let bridge = backend.start_webrtc_media().await.unwrap().unwrap();

    // Wait for reconnect + Connected event after WS drop (server intentionally withholds
    // StreamsAdvertised on conn #2 and returns 500 if selection is sent prematurely).
    tokio::time::timeout(Duration::from_secs(6), async {
        cap.reconnected_notify.notified().await;
        while let Ok(ev) = events.recv().await {
            if matches!(
                ev,
                ConferenceEvent::StateChanged(ConferenceState::Connected)
            ) && cap.ws_connections.load(Ordering::SeqCst) >= 2
            {
                break;
            }
        }
    })
    .await
    .expect("timed out waiting for CMS WS reconnect");

    // Yield briefly to flush media_loop select arms
    tokio::time::sleep(Duration::from_millis(80)).await;
    let selections = cap.selections.lock().await;
    assert_eq!(
        selections.len(),
        1,
        "must NOT send stale POST /api/call/streams/selection after Reconnected before fresh StreamsAdvertised: {selections:?}"
    );
    drop(selections);

    // Viewport update while last_advertised_streams is cleared must not send stale size_hint
    let hints_before = cap.size_hints.lock().await.len();
    bridge
        .cmd_tx
        .send(WebRtcMediaCommand::SetRemoteVideoViewport {
            mid: "1".into(),
            width: 640,
            height: 480,
            visible: true,
            priority: 1,
        })
        .await
        .unwrap();
    tokio::time::sleep(Duration::from_millis(60)).await;
    assert_eq!(cap.size_hints.lock().await.len(), hints_before);

    let _ = backend.leave().await;
    if let Some(sp) = cap.server_peer.lock().await.take() {
        sp.stop();
    }
    srv.abort();
}
