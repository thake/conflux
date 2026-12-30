use crate::error::{Result, SfbError};
use crate::stun::{
    ATTR_ICE_CONTROLLING, ATTR_PRIORITY, ATTR_USE_CANDIDATE, ATTR_USERNAME,
    ATTR_XOR_MAPPED_ADDRESS, MSG_BINDING_REQUEST, MSG_BINDING_SUCCESS, build_stun_message,
    encode_xor_address_with_tid, parse_stun_message, verify_stun_integrity,
};
use rand::RngCore;
use std::collections::VecDeque;
use std::net::SocketAddr;
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::time::Duration;
use tokio::io::{AsyncReadExt, AsyncWriteExt};
use tokio::net::UdpSocket;
use tracing::{debug, info, warn};

/// Single-socket ICE STUN + SRTP multiplexer.
///
/// Opens one real UDP socket (`0.0.0.0:<public_local_port>`) so STUN Binding connectivity checks
/// and outbound/inbound SDES-SRTP packets share the exact same NAT/firewall pinhole.
pub struct IceSrtpBridge {
    /// Local UDP port advertised in our SDP offer (`m=audio <port>`).
    pub advertised_udp_port: u16,
    /// Local loopback address where GStreamer `udpsink` should send outbound SRTP packets.
    pub gst_tx_target: SocketAddr,
    pub stun_checks_succeeded: Arc<AtomicBool>,
    pub srtp_rx_packets: Arc<AtomicU64>,
    pub srtp_tx_packets: Arc<AtomicU64>,
    task: tokio::task::JoinHandle<()>,
    extra_tasks: Vec<tokio::task::JoinHandle<()>>,
}

impl IceSrtpBridge {
    pub fn is_ice_connected(&self) -> bool {
        self.stun_checks_succeeded.load(Ordering::Relaxed)
    }

    pub fn srtp_rx_count(&self) -> u64 {
        self.srtp_rx_packets.load(Ordering::Relaxed)
    }

    pub fn srtp_tx_count(&self) -> u64 {
        self.srtp_tx_packets.load(Ordering::Relaxed)
    }

    pub fn stop(self) {
        drop(self);
    }
}

impl Drop for IceSrtpBridge {
    fn drop(&mut self) {
        self.task.abort();
        for t in self.extra_tasks.drain(..) {
            t.abort();
        }
    }
}

/// Starts an ICE STUN + SRTP multiplexed UDP bridge:
/// - Sends periodic RFC 5245 / `[MS-ICE2]` STUN Binding Requests (`USE-CANDIDATE`) to `remote_peer`.
/// - Answers any inbound STUN Binding Requests from `remote_peer` with `Binding Success`.
/// - Forwards inbound SRTP/RTP packets (first byte `128..=191`) to `gst_rx_addr`.
/// - Forwards outbound SRTP packets sent by GStreamer to `gst_tx_target` out to `remote_peer`.
pub async fn spawn_ice_srtp_bridge(
    local_udp_socket: UdpSocket,
    remote_peer: SocketAddr,
    local_ufrag: String,
    local_pwd: String,
    remote_ufrag: String,
    remote_pwd: String,
    gst_rx_addr: SocketAddr,
) -> Result<IceSrtpBridge> {
    let advertised_udp_port = local_udp_socket
        .local_addr()
        .map_err(|e| SfbError::MediaNegotiation(e.to_string()))?
        .port();

    let gst_bridge_sock = UdpSocket::bind("127.0.0.1:0")
        .await
        .map_err(|e| SfbError::MediaNegotiation(format!("local gst bridge bind failed: {e}")))?;
    let gst_tx_target = gst_bridge_sock
        .local_addr()
        .map_err(|e| SfbError::MediaNegotiation(e.to_string()))?;

    let stun_checks_succeeded = Arc::new(AtomicBool::new(false));
    let srtp_rx_packets = Arc::new(AtomicU64::new(0));
    let srtp_tx_packets = Arc::new(AtomicU64::new(0));

    let ice_ok = Arc::clone(&stun_checks_succeeded);
    let rx_cnt = Arc::clone(&srtp_rx_packets);
    let tx_cnt = Arc::clone(&srtp_tx_packets);

    let task = tokio::spawn(async move {
        let mut net_buf = [0u8; 2048];
        let mut gst_buf = [0u8; 2048];
        let mut stun_tick = tokio::time::interval(Duration::from_millis(250));
        let mut tie_breaker = [0u8; 8];
        rand::rng().fill_bytes(&mut tie_breaker);

        let username_req = format!("{remote_ufrag}:{local_ufrag}");
        let mut stun_attempts = 0u32;
        let mut pending_txs: VecDeque<[u8; 12]> = VecDeque::with_capacity(16);
        let expected_in_user_prefix = format!("{local_ufrag}:");

        loop {
            tokio::select! {
                _ = stun_tick.tick() => {
                    // Send initial fast checks, then keepalive every ~5s once connected
                    let connected = ice_ok.load(Ordering::Relaxed);
                    stun_attempts += 1;
                    if !connected || stun_attempts.is_multiple_of(20) {
                        let mut tx_id = [0u8; 12];
                        rand::rng().fill_bytes(&mut tx_id);
                        if pending_txs.len() >= 16 {
                            pending_txs.pop_front();
                        }
                        pending_txs.push_back(tx_id);
                        let attrs = vec![
                            (ATTR_USERNAME, username_req.as_bytes().to_vec()),
                            (ATTR_PRIORITY, 1845494271u32.to_be_bytes().to_vec()),
                            (ATTR_ICE_CONTROLLING, tie_breaker.to_vec()),
                            (ATTR_USE_CANDIDATE, Vec::new()),
                        ];
                        let pkt = build_stun_message(
                            MSG_BINDING_REQUEST,
                            tx_id,
                            &attrs,
                            Some((remote_pwd.as_bytes(), false)),
                        );
                        let _ = local_udp_socket.send_to(&pkt, remote_peer).await;
                    }
                }
                res = gst_bridge_sock.recv_from(&mut gst_buf) => {
                    if let Ok((n, _)) = res
                        && local_udp_socket.send_to(&gst_buf[..n], remote_peer).await.is_ok() {
                            tx_cnt.fetch_add(1, Ordering::Relaxed);
                        }
                }
                res = local_udp_socket.recv_from(&mut net_buf) => {
                    if let Ok((n, src)) = res {
                        if n == 0 || src != remote_peer {
                            continue;
                        }
                        let first = net_buf[0];
                        if first < 2 {
                            // STUN packet (RFC 5764 demux: 0..1 = STUN)
                            if let Some(msg) = parse_stun_message(&net_buf[..n]) {
                                match msg.msg_type {
                                    MSG_BINDING_SUCCESS => {
                                        if !pending_txs.contains(&msg.tx_id)
                                            || !verify_stun_integrity(
                                                &net_buf[..n],
                                                remote_pwd.as_bytes(),
                                                false,
                                            )
                                        {
                                            warn!(%src, "Ignoring unauthenticated or mismatched ICE STUN Binding Success");
                                            continue;
                                        }
                                        if !ice_ok.swap(true, Ordering::Relaxed) {
                                            info!(%src, "ICE STUN Binding Success — Edge A/V pinhole OPEN!");
                                        }
                                    }
                                    MSG_BINDING_REQUEST => {
                                        let user_ok = msg
                                            .attr_string(ATTR_USERNAME)
                                            .is_some_and(|u| u.starts_with(&expected_in_user_prefix));
                                        if !user_ok
                                            || !verify_stun_integrity(
                                                &net_buf[..n],
                                                local_pwd.as_bytes(),
                                                false,
                                            )
                                        {
                                            warn!(%src, "Ignoring unauthenticated inbound ICE STUN Binding Request");
                                            continue;
                                        }
                                        debug!(%src, "Responding to inbound ICE STUN Binding Request");
                                        let xaddr = encode_xor_address_with_tid(src, &msg.tx_id);
                                        let resp = build_stun_message(
                                            MSG_BINDING_SUCCESS,
                                            msg.tx_id,
                                            &[(ATTR_XOR_MAPPED_ADDRESS, xaddr)],
                                            Some((local_pwd.as_bytes(), false)),
                                        );
                                        let _ = local_udp_socket.send_to(&resp, src).await;
                                        if !ice_ok.swap(true, Ordering::Relaxed) {
                                            info!(%src, "ICE confirmed via inbound STUN Binding Request!");
                                        }
                                    }
                                    _ => {}
                                }
                            }
                        } else if (128..=191).contains(&first) {
                            // RTP / SRTP / RTCP packet -> forward to GStreamer srtpdec
                            rx_cnt.fetch_add(1, Ordering::Relaxed);
                            let _ = gst_bridge_sock.send_to(&net_buf[..n], gst_rx_addr).await;
                        }
                    }
                }
            }
        }
    });

    Ok(IceSrtpBridge {
        advertised_udp_port,
        gst_tx_target,
        stun_checks_succeeded,
        srtp_rx_packets,
        srtp_tx_packets,
        task,
        extra_tasks: Vec::new(),
    })
}

/// Starts an **ICE-TCP (`tcp-pass`, RFC 4571 2-byte length-framed)** STUN + SRTP bridge
/// against a Skype for Business Edge relay's passive TCP candidate.
pub async fn spawn_ice_tcp_srtp_bridge(
    remote_tcp_peer: SocketAddr,
    local_ufrag: String,
    local_pwd: String,
    remote_ufrag: String,
    remote_pwd: String,
    gst_rx_addr: SocketAddr,
) -> Result<IceSrtpBridge> {
    let stream = conflux_common::proxy::connect_tcp_with_proxy(
        "turn",
        &remote_tcp_peer.ip().to_string(),
        remote_tcp_peer.port(),
        Duration::from_secs(4),
    )
    .await
    .map_err(|e| {
        SfbError::MediaNegotiation(format!("ICE-TCP connect to {remote_tcp_peer} failed: {e}"))
    })?;

    let advertised_udp_port = stream.local_addr().map(|a| a.port()).unwrap_or(0);
    let _ = stream.set_nodelay(true);
    info!(%remote_tcp_peer, "Connected TCP socket to SfB Edge tcp-pass candidate");

    let (tcp_rx, mut tcp_tx) = tokio::io::split(stream);

    let gst_bridge_sock = UdpSocket::bind("127.0.0.1:0")
        .await
        .map_err(|e| SfbError::MediaNegotiation(format!("local gst bridge bind failed: {e}")))?;
    let gst_tx_target = gst_bridge_sock
        .local_addr()
        .map_err(|e| SfbError::MediaNegotiation(e.to_string()))?;

    let stun_checks_succeeded = Arc::new(AtomicBool::new(false));
    let srtp_rx_packets = Arc::new(AtomicU64::new(0));
    let srtp_tx_packets = Arc::new(AtomicU64::new(0));

    let ice_ok = Arc::clone(&stun_checks_succeeded);
    let rx_cnt = Arc::clone(&srtp_rx_packets);
    let tx_cnt = Arc::clone(&srtp_tx_packets);

    let (tx_chan, mut rx_chan) = tokio::sync::mpsc::channel::<Vec<u8>>(256);

    // Writer task: frames every STUN or SRTP packet with RFC 4571 2-byte big-endian length in ONE syscall
    let writer_task = tokio::spawn(async move {
        let mut framed = Vec::<u8>::with_capacity(2048);
        while let Some(frame) = rx_chan.recv().await {
            if frame.len() > u16::MAX as usize {
                continue;
            }
            framed.clear();
            framed.extend_from_slice(&(frame.len() as u16).to_be_bytes());
            framed.extend_from_slice(&frame);
            if tcp_tx.write_all(&framed).await.is_err() {
                break;
            }
        }
    });

    // Dedicated buffered RFC 4571 TCP reader task (amortizes syscalls across coalesced frames)
    let (tcp_in_tx, mut tcp_in_rx) = tokio::sync::mpsc::channel::<Vec<u8>>(256);
    let reader_task = tokio::spawn(async move {
        let mut tcp_rx = tokio::io::BufReader::with_capacity(64 * 1024, tcp_rx);
        let mut len_buf = [0u8; 2];
        loop {
            if let Err(e) = tcp_rx.read_exact(&mut len_buf).await {
                warn!(error = %e, "ICE-TCP stream closed");
                break;
            }
            let frame_len = u16::from_be_bytes(len_buf) as usize;
            let mut payload = vec![0u8; frame_len];
            if tcp_rx.read_exact(&mut payload).await.is_err() {
                warn!("ICE-TCP stream closed while reading frame body");
                break;
            }
            if tcp_in_tx.send(payload).await.is_err() {
                break;
            }
        }
    });

    let task = tokio::spawn(async move {
        let mut gst_buf = [0u8; 2048];
        let mut stun_tick = tokio::time::interval(Duration::from_millis(250));
        let mut tie_breaker = [0u8; 8];
        rand::rng().fill_bytes(&mut tie_breaker);

        let username_req = format!("{remote_ufrag}:{local_ufrag}");
        let mut stun_attempts = 0u32;
        let mut pending_txs: VecDeque<[u8; 12]> = VecDeque::with_capacity(16);
        let expected_in_user_prefix = format!("{local_ufrag}:");

        loop {
            tokio::select! {
                _ = stun_tick.tick() => {
                    let connected = ice_ok.load(Ordering::Relaxed);
                    stun_attempts += 1;
                    if !connected || stun_attempts.is_multiple_of(20) {
                        let mut tx_id = [0u8; 12];
                        rand::rng().fill_bytes(&mut tx_id);
                        if pending_txs.len() >= 16 {
                            pending_txs.pop_front();
                        }
                        pending_txs.push_back(tx_id);
                        let attrs = vec![
                            (ATTR_USERNAME, username_req.as_bytes().to_vec()),
                            (ATTR_PRIORITY, 1684797439u32.to_be_bytes().to_vec()),
                            (ATTR_ICE_CONTROLLING, tie_breaker.to_vec()),
                            (ATTR_USE_CANDIDATE, Vec::new()),
                        ];
                        let pkt = build_stun_message(
                            MSG_BINDING_REQUEST,
                            tx_id,
                            &attrs,
                            Some((remote_pwd.as_bytes(), false)),
                        );
                        let _ = tx_chan.try_send(pkt);
                    }
                }
                res = gst_bridge_sock.recv_from(&mut gst_buf) => {
                    if let Ok((n, _)) = res
                        && tx_chan.try_send(gst_buf[..n].to_vec()).is_ok() {
                            tx_cnt.fetch_add(1, Ordering::Relaxed);
                        }
                }
                maybe_payload = tcp_in_rx.recv() => {
                    let Some(payload) = maybe_payload else {
                        break;
                    };
                    if payload.is_empty() {
                        continue;
                    }
                    let first = payload[0];
                    if first < 2 {
                        if let Some(msg) = parse_stun_message(&payload) {
                            match msg.msg_type {
                                MSG_BINDING_SUCCESS => {
                                    if !pending_txs.contains(&msg.tx_id)
                                        || !verify_stun_integrity(
                                            &payload,
                                            remote_pwd.as_bytes(),
                                            false,
                                        )
                                    {
                                        warn!(%remote_tcp_peer, "Ignoring unauthenticated or mismatched ICE-TCP STUN Binding Success");
                                        continue;
                                    }
                                    if !ice_ok.swap(true, Ordering::Relaxed) {
                                        info!(%remote_tcp_peer, "ICE-TCP STUN Binding Success — Edge A/V TCP tunnel OPEN!");
                                    }
                                }
                                MSG_BINDING_REQUEST => {
                                    let user_ok = msg
                                        .attr_string(ATTR_USERNAME)
                                        .is_some_and(|u| u.starts_with(&expected_in_user_prefix));
                                    if !user_ok
                                        || !verify_stun_integrity(
                                            &payload,
                                            local_pwd.as_bytes(),
                                            false,
                                        )
                                    {
                                        warn!(%remote_tcp_peer, "Ignoring unauthenticated inbound ICE-TCP STUN Binding Request");
                                        continue;
                                    }
                                    let xaddr =
                                        encode_xor_address_with_tid(remote_tcp_peer, &msg.tx_id);
                                    let resp = build_stun_message(
                                        MSG_BINDING_SUCCESS,
                                        msg.tx_id,
                                        &[(ATTR_XOR_MAPPED_ADDRESS, xaddr)],
                                        Some((local_pwd.as_bytes(), false)),
                                    );
                                    let _ = tx_chan.try_send(resp);
                                    if !ice_ok.swap(true, Ordering::Relaxed) {
                                        info!(%remote_tcp_peer, "ICE-TCP confirmed via inbound Binding Request!");
                                    }
                                }
                                _ => {}
                            }
                        }
                    } else if (128..=191).contains(&first) {
                        rx_cnt.fetch_add(1, Ordering::Relaxed);
                        let _ = gst_bridge_sock.send_to(&payload, gst_rx_addr).await;
                    }
                }
            }
        }
    });

    Ok(IceSrtpBridge {
        advertised_udp_port,
        gst_tx_target,
        stun_checks_succeeded,
        srtp_rx_packets,
        srtp_tx_packets,
        task,
        extra_tasks: vec![reader_task, writer_task],
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[tokio::test]
    async fn ice_srtp_bridge_completes_stun_check_and_demuxes_srtp() {
        let sock_a = UdpSocket::bind("127.0.0.1:0").await.unwrap();
        let sock_b = UdpSocket::bind("127.0.0.1:0").await.unwrap();
        let addr_a = sock_a.local_addr().unwrap();
        let addr_b = sock_b.local_addr().unwrap();

        let gst_rx_a = UdpSocket::bind("127.0.0.1:0").await.unwrap();
        let gst_rx_b = UdpSocket::bind("127.0.0.1:0").await.unwrap();

        let bridge_a = spawn_ice_srtp_bridge(
            sock_a,
            addr_b,
            "ufragA".into(),
            "pwdAAAAAAAAAAAAAAAAAAAAA".into(),
            "ufragB".into(),
            "pwdBBBBBBBBBBBBBBBBBBBBB".into(),
            gst_rx_a.local_addr().unwrap(),
        )
        .await
        .unwrap();

        let bridge_b = spawn_ice_srtp_bridge(
            sock_b,
            addr_a,
            "ufragB".into(),
            "pwdBBBBBBBBBBBBBBBBBBBBB".into(),
            "ufragA".into(),
            "pwdAAAAAAAAAAAAAAAAAAAAA".into(),
            gst_rx_b.local_addr().unwrap(),
        )
        .await
        .unwrap();

        // Wait for ICE STUN Binding exchange
        tokio::time::sleep(Duration::from_millis(350)).await;
        assert!(bridge_a.is_ice_connected(), "Bridge A ICE should connect");
        assert!(bridge_b.is_ice_connected(), "Bridge B ICE should connect");

        // Send a mock SRTP packet (first byte 0x80 = RTP v2) from A's GStreamer -> B's GStreamer
        let gst_tx = UdpSocket::bind("127.0.0.1:0").await.unwrap();
        let fake_srtp = [0x80u8, 0x09, 0x00, 0x01, 0xDE, 0xAD, 0xBE, 0xEF];
        gst_tx
            .send_to(&fake_srtp, bridge_a.gst_tx_target)
            .await
            .unwrap();

        let mut buf = [0u8; 64];
        let (n, _) = tokio::time::timeout(Duration::from_secs(2), gst_rx_b.recv_from(&mut buf))
            .await
            .unwrap()
            .unwrap();
        assert_eq!(&buf[..n], &fake_srtp);
        assert_eq!(bridge_b.srtp_rx_count(), 1);

        bridge_a.stop();
        bridge_b.stop();
    }

    #[tokio::test]
    async fn ice_tcp_srtp_bridge_completes_stun_and_forwards_framed_srtp() {
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let server_addr = listener.local_addr().unwrap();

        let peer_task = tokio::spawn(async move {
            let (mut sock, peer) = listener.accept().await.unwrap();
            let mut lbuf = [0u8; 2];
            // 1. Read framed STUN Binding Request and reply Binding Success
            sock.read_exact(&mut lbuf).await.unwrap();
            let len = u16::from_be_bytes(lbuf) as usize;
            let mut body = vec![0u8; len];
            sock.read_exact(&mut body).await.unwrap();
            let req = parse_stun_message(&body).unwrap();
            assert_eq!(req.msg_type, MSG_BINDING_REQUEST);

            let resp = build_stun_message(
                MSG_BINDING_SUCCESS,
                req.tx_id,
                &[(
                    ATTR_XOR_MAPPED_ADDRESS,
                    encode_xor_address_with_tid(peer, &req.tx_id),
                )],
                Some((b"remotePwd12345678901234", false)),
            );
            sock.write_all(&(resp.len() as u16).to_be_bytes())
                .await
                .unwrap();
            sock.write_all(&resp).await.unwrap();

            // 2. Echo framed SRTP packet back
            loop {
                sock.read_exact(&mut lbuf).await.unwrap();
                let flen = u16::from_be_bytes(lbuf) as usize;
                let mut fbody = vec![0u8; flen];
                sock.read_exact(&mut fbody).await.unwrap();
                if fbody[0] >= 128 {
                    sock.write_all(&(fbody.len() as u16).to_be_bytes())
                        .await
                        .unwrap();
                    sock.write_all(&fbody).await.unwrap();
                    break;
                }
            }
        });

        let gst_rx = UdpSocket::bind("127.0.0.1:0").await.unwrap();
        let bridge = spawn_ice_tcp_srtp_bridge(
            server_addr,
            "sfb4".into(),
            "localPwd123456789012345".into(),
            "rmt4".into(),
            "remotePwd12345678901234".into(),
            gst_rx.local_addr().unwrap(),
        )
        .await
        .unwrap();

        tokio::time::sleep(Duration::from_millis(200)).await;
        assert!(bridge.is_ice_connected(), "ICE-TCP STUN should succeed");

        let gst_tx = UdpSocket::bind("127.0.0.1:0").await.unwrap();
        let fake_srtp = [0x80u8, 0x09, 0xCA, 0xFE, 0xBA, 0xBE];
        gst_tx
            .send_to(&fake_srtp, bridge.gst_tx_target)
            .await
            .unwrap();

        let mut rbuf = [0u8; 64];
        let (rn, _) = tokio::time::timeout(Duration::from_secs(2), gst_rx.recv_from(&mut rbuf))
            .await
            .unwrap()
            .unwrap();
        assert_eq!(&rbuf[..rn], &fake_srtp);
        assert_eq!(bridge.srtp_rx_count(), 1);

        bridge.stop();
        peer_task.await.unwrap();
    }
}
