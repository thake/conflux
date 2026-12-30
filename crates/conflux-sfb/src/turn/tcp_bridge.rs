use super::*;

/// Live `[MS-TURN]` TCP 443 End-to-End (`0x03`) STUN + SRTP tunnel handle.
pub struct MsTurnTcpBridge {
    pub relayed_addr: SocketAddr,
    pub gst_tx_target: SocketAddr,
    pub ice_connected: std::sync::Arc<std::sync::atomic::AtomicBool>,
    pub srtp_tx_packets: std::sync::Arc<std::sync::atomic::AtomicU64>,
    pub srtp_rx_packets: std::sync::Arc<std::sync::atomic::AtomicU64>,
    task: tokio::task::JoinHandle<()>,
    extra_tasks: Vec<tokio::task::JoinHandle<()>>,
}

impl MsTurnTcpBridge {
    pub fn is_ice_connected(&self) -> bool {
        self.ice_connected
            .load(std::sync::atomic::Ordering::Relaxed)
    }

    pub fn srtp_tx_count(&self) -> u64 {
        self.srtp_tx_packets
            .load(std::sync::atomic::Ordering::Relaxed)
    }

    pub fn srtp_rx_count(&self) -> u64 {
        self.srtp_rx_packets
            .load(std::sync::atomic::Ordering::Relaxed)
    }

    pub fn stop(self) {
        drop(self);
    }
}

impl Drop for MsTurnTcpBridge {
    fn drop(&mut self) {
        self.task.abort();
        for t in self.extra_tasks.drain(..) {
            t.abort();
        }
    }
}

/// Tunnels ICE STUN Binding Checks and SDES-SRTP audio packets over an open `[MS-TURN]`
/// TCP 443 `TurnAllocation` using `[MS-TURN]` `Send` (`0x0004`) / `Data Indication` (`0x0115`) frames!
pub async fn spawn_ms_turn_tcp_srtp_bridge(
    mut alloc: TurnAllocation,
    remote_peer: SocketAddr,
    local_ufrag: String,
    local_pwd: String,
    remote_ufrag: String,
    remote_pwd: String,
    gst_rx_addr: SocketAddr,
) -> Result<MsTurnTcpBridge> {
    let mut tcp = alloc.tcp_stream.take().ok_or_else(|| {
        SfbError::MediaNegotiation("TurnAllocation has no open TCP 443 stream".into())
    })?;
    let _ = tcp.set_nodelay(true);

    let dest_attr = encode_plain_address(remote_peer);

    // Probe [MS-TURN] TCP 443 data/permission setup:
    // 1) Send a 0x0004 Send Request first (to register peer permission on the Edge relay)
    // 2) Try SetActiveDestination (0x0006) with 0x0011 DESTINATION-ADDRESS (and if 437, try 0x0012 REMOTE-ADDRESS & 0x0005 Connect)
    let mut use_active_dest = false;
    {
        // Step 1: Send an initial STUN Binding Check via 0x0004 Send Request to create peer permission!
        let mut init_tid = [0u8; 12];
        rand::rng().fill_bytes(&mut init_tid);
        let init_stun = build_stun_message(
            MSG_BINDING_REQUEST,
            init_tid,
            &[
                (
                    ATTR_USERNAME,
                    format!("{remote_ufrag}:{local_ufrag}").as_bytes().to_vec(),
                ),
                (ATTR_PRIORITY, 16777215u32.to_be_bytes().to_vec()),
                (ATTR_USE_CANDIDATE, Vec::new()),
            ],
            Some((remote_pwd.as_bytes(), false)),
        );
        let mut rfc4571_init = Vec::with_capacity(2 + init_stun.len());
        rfc4571_init.extend_from_slice(&(init_stun.len() as u16).to_be_bytes());
        rfc4571_init.extend_from_slice(&init_stun);
        let mut send_tid = [0u8; 16];
        rand::rng().fill_bytes(&mut send_tid);
        let send_msg = build_ms_turn_message(
            MSG_MS_SEND_REQUEST,
            send_tid,
            &[
                (
                    ATTR_MAGIC_COOKIE,
                    MS_TURN_MAGIC_COOKIE.to_be_bytes().to_vec(),
                ),
                (ATTR_DESTINATION_ADDRESS, dest_attr.clone()),
                (ATTR_DATA, rfc4571_init),
            ],
            None,
        );
        let _ = write_ms_turn_tcp_frame(&mut tcp, 0x02, &send_msg).await;
        tokio::time::sleep(Duration::from_millis(100)).await;

        let mut seq_counter = alloc
            .ms_seq_num
            .as_ref()
            .filter(|b| b.len() == 24)
            .map(|b| u32::from_be_bytes([b[20], b[21], b[22], b[23]]))
            .unwrap_or(0);

        for (label, msg_type, addr_attr) in [
            (
                "SetActiveDest(0x0006, 0x0011 DEST)",
                0x0006u16,
                ATTR_DESTINATION_ADDRESS,
            ),
            ("SetActiveDest(0x0006, 0x0012 REMOTE)", 0x0006u16, 0x0012u16),
            (
                "Connect(0x0005, 0x0011 DEST)",
                0x0005u16,
                ATTR_DESTINATION_ADDRESS,
            ),
        ] {
            let mut sad_tid = [0u8; 16];
            rand::rng().fill_bytes(&mut sad_tid);
            let mut sad_attrs = vec![
                (
                    ATTR_MAGIC_COOKIE,
                    MS_TURN_MAGIC_COOKIE.to_be_bytes().to_vec(),
                ),
                (addr_attr, dest_attr.clone()),
                (ATTR_MS_VERSION, 2u32.to_be_bytes().to_vec()),
                (ATTR_USERNAME, alloc.username_bytes.clone()),
            ];
            if !alloc.nonce_bytes.is_empty() {
                sad_attrs.push((0x0014, alloc.nonce_bytes.clone()));
            }
            if !alloc.realm_bytes.is_empty() {
                sad_attrs.push((0x0015, alloc.realm_bytes.clone()));
            }
            if let Some(mut seq_blob) = alloc.ms_seq_num.clone()
                && seq_blob.len() == 24
            {
                seq_counter = seq_counter.wrapping_add(1);
                seq_blob[20..24].copy_from_slice(&seq_counter.to_be_bytes());
                sad_attrs.push((ATTR_MS_SEQUENCE_NUMBER, seq_blob));
            }
            let req =
                build_ms_turn_message(msg_type, sad_tid, &sad_attrs, Some((&alloc.md5_key, false)));
            let _ = write_ms_turn_tcp_frame(&mut tcp, 0x02, &req).await;
            match tokio::time::timeout(Duration::from_millis(600), read_ms_turn_tcp_frame(&mut tcp))
                .await
            {
                Ok(Ok((ftype, body))) => {
                    if let Some(m) = parse_ms_turn_message(&body) {
                        info!(
                            probe = label,
                            ftype = format_args!("0x{ftype:02x}"),
                            msg_type = format_args!("0x{:04x}", m.msg_type),
                            err = ?m.error_code(),
                            "[MS-TURN] probe response"
                        );
                        if m.msg_type == 0x0106 {
                            use_active_dest = true;
                            break;
                        }
                    }
                }
                Ok(Err(e)) => {
                    info!(probe = label, error = %e, "[MS-TURN] probe read error");
                    break;
                }
                Err(_) => info!(probe = label, "[MS-TURN] probe timeout"),
            }
        }
    }

    info!(%remote_peer, relayed = %alloc.relayed_addr, use_active_dest, "[MS-TURN] TCP 443 tunnel READY!");

    let gst_bridge_sock = UdpSocket::bind("127.0.0.1:0")
        .await
        .map_err(|e| SfbError::MediaNegotiation(format!("local gst bridge bind failed: {e}")))?;
    let gst_tx_target = gst_bridge_sock
        .local_addr()
        .map_err(|e| SfbError::MediaNegotiation(e.to_string()))?;

    let ice_connected = std::sync::Arc::new(std::sync::atomic::AtomicBool::new(false));
    let srtp_tx_packets = std::sync::Arc::new(std::sync::atomic::AtomicU64::new(0));
    let srtp_rx_packets = std::sync::Arc::new(std::sync::atomic::AtomicU64::new(0));

    let ice_ok = std::sync::Arc::clone(&ice_connected);
    let tx_cnt = std::sync::Arc::clone(&srtp_tx_packets);
    let rx_cnt = std::sync::Arc::clone(&srtp_rx_packets);

    let (mut tcp_rx, mut tcp_tx) = tokio::io::split(tcp);
    let (tx_chan, mut rx_chan) = tokio::sync::mpsc::channel::<Vec<u8>>(512);

    let writer_task = tokio::spawn(async move {
        while let Some(payload) = rx_chan.recv().await {
            // [MS-ICE2] over TCP (tcp-act -> tcp-pass) requires RFC 4571 2-byte length framing!
            let mut rfc4571 = Vec::with_capacity(2 + payload.len());
            rfc4571.extend_from_slice(&(payload.len() as u16).to_be_bytes());
            rfc4571.extend_from_slice(&payload);

            let res = if use_active_dest {
                write_ms_turn_tcp_frame(&mut tcp_tx, 0x03, &rfc4571).await
            } else {
                let mut tid = [0u8; 16];
                rand::rng().fill_bytes(&mut tid);
                let attrs = vec![
                    (
                        ATTR_MAGIC_COOKIE,
                        MS_TURN_MAGIC_COOKIE.to_be_bytes().to_vec(),
                    ),
                    (ATTR_DESTINATION_ADDRESS, dest_attr.clone()),
                    (ATTR_DATA, rfc4571),
                ];
                let send_msg = build_ms_turn_message(MSG_MS_SEND_REQUEST, tid, &attrs, None);
                write_ms_turn_tcp_frame(&mut tcp_tx, 0x02, &send_msg).await
            };
            if res.is_err() {
                break;
            }
        }
    });

    // Dedicated TCP 443 reader task (never cancelled by tokio::select! and no 3s idle timeout!)
    let tx_chan_for_rx = tx_chan.clone();
    let ice_ok_rx = std::sync::Arc::clone(&ice_ok);
    let rx_cnt_rx = std::sync::Arc::clone(&rx_cnt);
    let gst_sock_arc = std::sync::Arc::new(gst_bridge_sock);
    let gst_sock_rx = std::sync::Arc::clone(&gst_sock_arc);
    let local_pwd_rx = local_pwd.clone();
    let local_ufrag_rx = local_ufrag.clone();
    let remote_pwd_rx = remote_pwd.clone();
    let pending_txs: std::sync::Arc<std::sync::Mutex<std::collections::VecDeque<[u8; 12]>>> =
        std::sync::Arc::new(std::sync::Mutex::new(
            std::collections::VecDeque::with_capacity(16),
        ));
    let pending_txs_rx = std::sync::Arc::clone(&pending_txs);

    let reader_task = tokio::spawn(async move {
        let mut hdr = [0u8; 4];
        let mut rfc4571_buf: Vec<u8> = Vec::with_capacity(4096);
        let mut logged_frames = 0u32;

        loop {
            if let Err(e) = tcp_rx.read_exact(&mut hdr).await {
                info!(error = %e, "[MS-TURN] TCP 443 reader stream closed");
                break;
            }
            let ftype = hdr[0];
            let len = u16::from_be_bytes([hdr[2], hdr[3]]) as usize;
            let mut payload = vec![0u8; len];
            if len > 0
                && let Err(e) = tcp_rx.read_exact(&mut payload).await
            {
                info!(error = %e, "[MS-TURN] TCP 443 reader body closed");
                break;
            }

            if logged_frames < 5 {
                logged_frames += 1;
                let preview_len = payload.len().min(24);
                let hex: String = payload[..preview_len]
                    .iter()
                    .map(|b| format!("{b:02x}"))
                    .collect();
                info!(
                    ftype = format_args!("0x{ftype:02x}"),
                    len,
                    hex = %hex,
                    "[MS-TURN] TCP 443 inbound frame"
                );
            }

            let inner = if ftype == 0x03 {
                Some(payload)
            } else if ftype == 0x02 {
                parse_ms_turn_message(&payload).and_then(|m| {
                    if m.msg_type == MSG_MS_DATA_INDICATION || m.msg_type == MSG_DATA_INDICATION {
                        m.attr_bytes(ATTR_DATA)
                    } else {
                        info!(
                            msg_type = format_args!("0x{:04x}", m.msg_type),
                            err = ?m.error_code(),
                            "[MS-TURN] TCP 443 control response"
                        );
                        None
                    }
                })
            } else {
                info!(
                    ftype = format_args!("0x{:02x}", ftype),
                    len, "[MS-TURN] unknown TCP 443 frame"
                );
                None
            };

            let Some(chunk) = inner else {
                continue;
            };
            if chunk.is_empty() {
                continue;
            }

            // Reassemble RFC 4571 length-prefixed STUN/SRTP packets from the TCP stream
            rfc4571_buf.extend_from_slice(&chunk);
            while rfc4571_buf.len() >= 2 {
                let pkt_len = u16::from_be_bytes([rfc4571_buf[0], rfc4571_buf[1]]) as usize;
                if pkt_len == 0 {
                    rfc4571_buf.drain(..2);
                    continue;
                }
                if rfc4571_buf.len() < 2 + pkt_len {
                    break;
                }
                let pkt: Vec<u8> = rfc4571_buf.drain(..2 + pkt_len).skip(2).collect();
                if pkt.is_empty() {
                    continue;
                }
                let first = pkt[0];
                if first < 2 {
                    if let Some(msg) = parse_stun_message(&pkt) {
                        match msg.msg_type {
                            MSG_BINDING_SUCCESS => {
                                let tx_matched = pending_txs_rx
                                    .lock()
                                    .ok()
                                    .is_some_and(|g| g.contains(&msg.tx_id));
                                if !tx_matched
                                    || !crate::stun::verify_stun_integrity(
                                        &pkt,
                                        remote_pwd_rx.as_bytes(),
                                        false,
                                    )
                                {
                                    tracing::warn!(%remote_peer, "Ignoring unauthenticated or mismatched [MS-TURN] TCP 443 STUN Binding Success");
                                    continue;
                                }
                                if !ice_ok_rx.swap(true, std::sync::atomic::Ordering::Relaxed) {
                                    info!(%remote_peer, "ICE STUN Binding Success over TCP 443 [MS-TURN]!");
                                }
                            }
                            MSG_BINDING_REQUEST => {
                                let expected_prefix = format!("{local_ufrag_rx}:");
                                let user_ok = msg
                                    .attr_string(ATTR_USERNAME)
                                    .is_some_and(|u| u.starts_with(&expected_prefix));
                                if !user_ok
                                    || !crate::stun::verify_stun_integrity(
                                        &pkt,
                                        local_pwd_rx.as_bytes(),
                                        false,
                                    )
                                {
                                    tracing::warn!(%remote_peer, "Ignoring unauthenticated inbound [MS-TURN] TCP 443 STUN Binding Request");
                                    continue;
                                }
                                let xaddr = encode_xor_address_with_tid(remote_peer, &msg.tx_id);
                                let resp = build_stun_message(
                                    MSG_BINDING_SUCCESS,
                                    msg.tx_id,
                                    &[(ATTR_XOR_MAPPED_ADDRESS, xaddr)],
                                    Some((local_pwd_rx.as_bytes(), false)),
                                );
                                let _ = tx_chan_for_rx.try_send(resp);
                                if !ice_ok_rx.swap(true, std::sync::atomic::Ordering::Relaxed) {
                                    info!(%remote_peer, "ICE confirmed via inbound STUN Binding over TCP 443!");
                                }
                            }
                            other => {
                                info!(
                                    msg_type = format_args!("0x{:04x}", other),
                                    "Inbound STUN over TCP 443"
                                );
                            }
                        }
                    }
                } else if (128..=191).contains(&first) {
                    rx_cnt_rx.fetch_add(1, std::sync::atomic::Ordering::Relaxed);
                    let _ = gst_sock_rx.send_to(&pkt, gst_rx_addr).await;
                }
            }
        }
    });

    let relayed_addr = alloc.relayed_addr;
    let task = tokio::spawn(async move {
        let mut gst_buf = [0u8; 2048];
        let mut stun_tick = tokio::time::interval(Duration::from_millis(250));
        let mut tie_breaker = [0u8; 8];
        rand::rng().fill_bytes(&mut tie_breaker);
        let username_req = format!("{remote_ufrag}:{local_ufrag}");
        let mut attempts = 0u32;

        loop {
            tokio::select! {
                _ = stun_tick.tick() => {
                    let connected = ice_ok.load(std::sync::atomic::Ordering::Relaxed);
                    attempts += 1;
                    if !connected || attempts.is_multiple_of(20) {
                        let mut tid = [0u8; 12];
                        rand::rng().fill_bytes(&mut tid);
                        if let Ok(mut g) = pending_txs.lock() {
                            if g.len() >= 16 {
                                g.pop_front();
                            }
                            g.push_back(tid);
                        }
                        let attrs = vec![
                            (ATTR_USERNAME, username_req.as_bytes().to_vec()),
                            (ATTR_PRIORITY, 16777215u32.to_be_bytes().to_vec()),
                            (ATTR_ICE_CONTROLLING, tie_breaker.to_vec()),
                            (ATTR_USE_CANDIDATE, Vec::new()),
                        ];
                        let stun_pkt = build_stun_message(
                            MSG_BINDING_REQUEST,
                            tid,
                            &attrs,
                            Some((remote_pwd.as_bytes(), false)),
                        );
                        let _ = tx_chan.try_send(stun_pkt);
                    }
                }
                res = gst_sock_arc.recv_from(&mut gst_buf) => {
                    if let Ok((n, _)) = res
                        && tx_chan.try_send(gst_buf[..n].to_vec()).is_ok() {
                            tx_cnt.fetch_add(1, std::sync::atomic::Ordering::Relaxed);
                        }
                }
            }
        }
    });
    Ok(MsTurnTcpBridge {
        relayed_addr,
        gst_tx_target,
        ice_connected,
        srtp_tx_packets,
        srtp_rx_packets,
        task,
        extra_tasks: vec![writer_task, reader_task],
    })
}

pub(super) fn encode_plain_address(addr: SocketAddr) -> Vec<u8> {
    match addr {
        SocketAddr::V4(v4) => {
            let mut out = Vec::with_capacity(8);
            out.push(0);
            out.push(0x01);
            out.extend_from_slice(&v4.port().to_be_bytes());
            out.extend_from_slice(&v4.ip().octets());
            out
        }
        SocketAddr::V6(v6) => {
            let mut out = Vec::with_capacity(20);
            out.push(0);
            out.push(0x02);
            out.extend_from_slice(&v6.port().to_be_bytes());
            out.extend_from_slice(&v6.ip().octets());
            out
        }
    }
}

pub(super) async fn write_ms_turn_tcp_frame<S: AsyncWriteExt + Unpin>(
    stream: &mut S,
    frame_type: u8,
    payload: &[u8],
) -> Result<()> {
    let mut rec = Vec::with_capacity(4 + payload.len());
    rec.push(frame_type);
    rec.push(0x00);
    rec.extend_from_slice(&(payload.len() as u16).to_be_bytes());
    rec.extend_from_slice(payload);
    stream
        .write_all(&rec)
        .await
        .map_err(|e| SfbError::MediaNegotiation(format!("[MS-TURN] TCP write failed: {e}")))
}

pub(super) async fn read_ms_turn_tcp_frame<S: AsyncReadExt + Unpin>(
    stream: &mut S,
) -> Result<(u8, Vec<u8>)> {
    let mut hdr = [0u8; 4];
    tokio::time::timeout(Duration::from_secs(3), stream.read_exact(&mut hdr))
        .await
        .map_err(|_| SfbError::MediaNegotiation("[MS-TURN] TCP read timeout".into()))?
        .map_err(|e| {
            SfbError::MediaNegotiation(format!("[MS-TURN] TCP header read failed: {e}"))
        })?;

    let frame_type = hdr[0];
    let len = u16::from_be_bytes([hdr[2], hdr[3]]) as usize;
    let mut payload = vec![0u8; len];
    if len > 0 {
        tokio::time::timeout(Duration::from_secs(3), stream.read_exact(&mut payload))
            .await
            .map_err(|_| SfbError::MediaNegotiation("[MS-TURN] TCP body timeout".into()))?
            .map_err(|e| {
                SfbError::MediaNegotiation(format!("[MS-TURN] TCP body read failed: {e}"))
            })?;
    }
    Ok((frame_type, payload))
}

pub(super) fn build_ms_turn_message(
    msg_type: u16,
    tx_id: [u8; 16],
    attrs: &[(u16, Vec<u8>)],
    integrity: Option<(&[u8], bool)>,
) -> Vec<u8> {
    // [MS-TURN] (draft-rosenberg-midcom-turn-08) does NOT pad attributes to 4-byte boundaries!
    let mut body = Vec::new();
    for (attr_type, val) in attrs {
        append_attr_unpadded(&mut body, *attr_type, val);
    }

    let mut msg = Vec::with_capacity(20 + body.len() + 40);
    msg.extend_from_slice(&msg_type.to_be_bytes());
    msg.extend_from_slice(&(body.len() as u16).to_be_bytes());
    msg.extend_from_slice(&tx_id);
    msg.extend_from_slice(&body);

    if let Some((key, use_sha256)) = integrity {
        // [MS-TURN] section 2.2.2.7: length header MUST include MESSAGE-INTEGRITY before computing HMAC
        let mi_total_len = if use_sha256 { 36 } else { 24 };
        let final_len = (body.len() + mi_total_len) as u16;
        msg[2..4].copy_from_slice(&final_len.to_be_bytes());

        // Pad HMAC input to a 64-byte multiple with 0x00 (draft-rosenberg-midcom-turn-08)
        let mut hmac_input = msg.clone();
        let rem = hmac_input.len() % 64;
        if rem != 0 {
            hmac_input.resize(hmac_input.len() + (64 - rem), 0);
        }
        if use_sha256 {
            let mut mac = HmacSha256::new_from_slice(key).expect("HMAC-SHA256 key");
            mac.update(&hmac_input);
            let digest = mac.finalize().into_bytes();
            append_attr_unpadded(&mut msg, ATTR_MESSAGE_INTEGRITY, &digest);
        } else {
            let mut mac = HmacSha1::new_from_slice(key).expect("HMAC-SHA1 key");
            mac.update(&hmac_input);
            let digest = mac.finalize().into_bytes();
            append_attr_unpadded(&mut msg, ATTR_MESSAGE_INTEGRITY, &digest);
        }
    }

    msg
}

pub(super) fn append_attr_unpadded(buf: &mut Vec<u8>, attr_type: u16, value: &[u8]) {
    buf.extend_from_slice(&attr_type.to_be_bytes());
    buf.extend_from_slice(&(value.len() as u16).to_be_bytes());
    buf.extend_from_slice(value);
}

pub(super) fn parse_ms_turn_message(buf: &[u8]) -> Option<ParsedStunMessage> {
    if buf.len() < 20 {
        return None;
    }
    let msg_type = u16::from_be_bytes([buf[0], buf[1]]);
    let msg_len = u16::from_be_bytes([buf[2], buf[3]]) as usize;
    if buf.len() < 20 + msg_len {
        return None;
    }
    let xor_cookie = u32::from_be_bytes([buf[4], buf[5], buf[6], buf[7]]);
    let mut tx_id = [0u8; 12];
    tx_id.copy_from_slice(&buf[8..20]);

    let mut attrs = Vec::new();
    let mut pos = 20;
    let end = 20 + msg_len;
    while pos + 4 <= end {
        let t = u16::from_be_bytes([buf[pos], buf[pos + 1]]);
        let l = u16::from_be_bytes([buf[pos + 2], buf[pos + 3]]) as usize;
        pos += 4;
        if pos + l > end {
            break;
        }
        attrs.push((t, buf[pos..pos + l].to_vec()));
        pos += l;
    }

    Some(ParsedStunMessage {
        msg_type,
        xor_cookie,
        tx_id,
        attrs,
    })
}

pub(super) async fn read_tls_record<S: AsyncReadExt + Unpin>(
    stream: &mut S,
) -> Result<(u8, Vec<u8>)> {
    let mut hdr = [0u8; 5];
    tokio::time::timeout(Duration::from_secs(3), stream.read_exact(&mut hdr))
        .await
        .map_err(|_| SfbError::MediaNegotiation("Pseudo-TLS read timeout".into()))?
        .map_err(|e| SfbError::MediaNegotiation(format!("Pseudo-TLS header read failed: {e}")))?;

    let rec_type = hdr[0];
    let len = u16::from_be_bytes([hdr[3], hdr[4]]) as usize;
    let mut payload = vec![0u8; len];
    if len > 0 {
        tokio::time::timeout(Duration::from_secs(3), stream.read_exact(&mut payload))
            .await
            .map_err(|_| SfbError::MediaNegotiation("Pseudo-TLS body timeout".into()))?
            .map_err(|e| SfbError::MediaNegotiation(format!("Pseudo-TLS body read failed: {e}")))?;
    }
    Ok((rec_type, payload))
}

/// Computes RFC 5389 / `[MS-TURN]` long-term credential key: `MD5(username:realm:password)`.
pub fn turn_long_term_key(username: &str, realm: &str, password: &str) -> [u8; 16] {
    let mut hasher = Md5::new();
    hasher.update(format!("{username}:{realm}:{password}").as_bytes());
    hasher.finalize().into()
}

pub(super) fn extract_relayed_addr(msg: &ParsedStunMessage) -> Result<SocketAddr> {
    msg.attrs
        .iter()
        .find(|(t, _)| *t == ATTR_XOR_RELAYED_ADDRESS)
        .and_then(|(_, v)| decode_xor_address_with_cookie_and_tid(v, STUN_MAGIC_COOKIE, &msg.tx_id))
        .or_else(|| {
            // [MS-TURN] draft-08 returns the allocated relay address in MAPPED-ADDRESS (0x0001)
            msg.attrs
                .iter()
                .find(|(t, _)| *t == 0x0001)
                .and_then(|(_, v)| decode_plain_address(v))
        })
        .ok_or_else(|| {
            SfbError::MediaNegotiation("TURN Allocate missing XOR-RELAYED-ADDRESS".into())
        })
}

pub(super) fn extract_mapped_addr(msg: &ParsedStunMessage) -> Option<SocketAddr> {
    msg.attrs
        .iter()
        .find(|(t, _)| *t == ATTR_XOR_MAPPED_ADDRESS || *t == 0x8020)
        .and_then(|(t, v)| {
            let cookie = if *t == 0x8020 {
                msg.xor_cookie
            } else {
                STUN_MAGIC_COOKIE
            };
            decode_xor_address_with_cookie_and_tid(v, cookie, &msg.tx_id)
        })
}
