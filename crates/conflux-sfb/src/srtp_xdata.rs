//! Pure-Rust RFC 3711 SRTP (`AES_CM_128_HMAC_SHA1_80`) + RFC 4571 ICE-TCP
//! bidirectional `x-data` (`PT=127`) byte-stream transport for Skype for Business
//! RDP `applicationSharing`.

use aes::Aes128;
use aes::cipher::{KeyIvInit, StreamCipher};
use ctr::Ctr128BE;
use hmac::{Hmac, Mac};
use rand::RngCore;
use sha1::Sha1;
use std::collections::{HashMap, VecDeque};
use std::net::SocketAddr;
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering};
use std::time::Duration;
use subtle::ConstantTimeEq;
use tokio::io::{AsyncReadExt, AsyncWriteExt};
use tokio::sync::mpsc;
use tracing::{debug, info, warn};
use zeroize::Zeroize;

use crate::error::{Result, SfbError};
use crate::media_negotiation::SrtpKeyMaterial;
use crate::stun::{
    ATTR_ICE_CONTROLLING, ATTR_PRIORITY, ATTR_USE_CANDIDATE, ATTR_USERNAME,
    ATTR_XOR_MAPPED_ADDRESS, MSG_BINDING_REQUEST, MSG_BINDING_SUCCESS, STUN_MAGIC_COOKIE,
    build_stun_message, decode_xor_address_with_cookie_and_tid, encode_xor_address_with_tid,
    parse_stun_message, verify_stun_integrity,
};

type Aes128Ctr = Ctr128BE<Aes128>;
type HmacSha1 = Hmac<Sha1>;

const SRTP_AUTH_TAG_LEN: usize = 10;
const MAX_SRTP_TX_PACKETS: u64 = 1u64 << 31;
const MAX_TRACKED_RX_SSRCS: usize = 16;
pub const XDATA_PAYLOAD_TYPE: u8 = 127;

#[derive(Clone, Copy)]
struct SsrcReplayState {
    max_seq: u16,
    roc: u32,
    replay_mask: u64,
}

/// Derived RFC 3711 session keys for `AES_CM_128_HMAC_SHA1_80`.
#[derive(Clone)]
pub struct SrtpSession {
    enc_key: [u8; 16],
    hmac_template: HmacSha1,
    salt: [u8; 14],
    mki_len: usize,
    mki_value: u8,
    tx_ssrc: u32,
    tx_seq: u16,
    tx_roc: u32,
    tx_ts: u32,
    tx_packets: u64,
    rx_ssrcs: HashMap<u32, SsrcReplayState>,
}

impl Drop for SrtpSession {
    fn drop(&mut self) {
        self.enc_key.zeroize();
        self.salt.zeroize();
    }
}

impl SrtpSession {
    /// Creates an SRTP session from 30-byte SDES inline key material (`16B key + 14B salt`).
    /// For SfB `a=crypto:2 ... |2^31|1:1`, pass `mki_len = 1, mki_value = 1`.
    pub fn new(km: &SrtpKeyMaterial, mki_len: usize, mki_value: u8) -> Self {
        let master_key: [u8; 16] = km.raw[..16]
            .try_into()
            .expect("SRTP master key is 16 bytes");
        let master_salt: [u8; 14] = km.raw[16..30]
            .try_into()
            .expect("SRTP master salt is 14 bytes");
        let enc_key = derive_key_16(&master_key, &master_salt, 0x00);
        let mut auth_key = derive_key_20(&master_key, &master_salt, 0x01);
        let salt = derive_key_14(&master_key, &master_salt, 0x02);
        let mut ssrc_bytes = [0u8; 4];
        rand::rng().fill_bytes(&mut ssrc_bytes);
        let hmac_template = HmacSha1::new_from_slice(&auth_key).expect("HMAC-SHA1 key");
        auth_key.zeroize();
        Self {
            enc_key,
            hmac_template,
            salt,
            mki_len,
            mki_value,
            tx_ssrc: u32::from_be_bytes(ssrc_bytes),
            tx_seq: 1,
            tx_roc: 0,
            tx_ts: 0,
            tx_packets: 0,
            rx_ssrcs: HashMap::new(),
        }
    }

    /// Encrypts an `x-data` payload into a complete RFC 3711 SRTP packet (`PT=127`),
    /// enforcing the SDP-advertised `2^31` packet master-key lifetime.
    pub fn try_encrypt_xdata(&mut self, payload: &[u8]) -> Result<Vec<u8>> {
        if self.tx_packets >= MAX_SRTP_TX_PACKETS {
            return Err(SfbError::MediaNegotiation(
                "SRTP master key packet lifetime (2^31) exhausted; refusing to reuse AES-CTR counter"
                    .into(),
            ));
        }
        self.tx_packets += 1;
        let seq = self.tx_seq;
        let roc = self.tx_roc;
        let ts = self.tx_ts;
        let ssrc = self.tx_ssrc;

        self.tx_seq = self.tx_seq.wrapping_add(1);
        if self.tx_seq == 0 {
            self.tx_roc = self.tx_roc.wrapping_add(1);
        }
        self.tx_ts = self.tx_ts.wrapping_add(90); // 1ms at 90kHz

        let mut pkt = Vec::with_capacity(12 + payload.len() + self.mki_len + SRTP_AUTH_TAG_LEN);
        // RTP v2 header (12 bytes): V=2, P=0, X=0, CC=0, M=0, PT=127
        pkt.push(0x80);
        pkt.push(XDATA_PAYLOAD_TYPE);
        pkt.extend_from_slice(&seq.to_be_bytes());
        pkt.extend_from_slice(&ts.to_be_bytes());
        pkt.extend_from_slice(&ssrc.to_be_bytes());

        // Encrypt payload in-place directly inside `pkt` (avoids temporary `payload.to_vec()` copy)
        pkt.extend_from_slice(payload);
        let iv = build_srtp_iv(&self.salt, ssrc, roc, seq);
        let mut cipher = Aes128Ctr::new(&self.enc_key.into(), &iv.into());
        cipher.apply_keystream(&mut pkt[12..]);

        // Compute HMAC-SHA1-80 over (RTP header + encrypted payload + ROC)
        let tag = compute_auth_tag(&self.hmac_template, &pkt, roc);

        // Append MKI if configured (SfB uses `|1:1` -> 1 byte = 0x01)
        if self.mki_len == 1 {
            pkt.push(self.mki_value);
        }
        pkt.extend_from_slice(&tag);
        Ok(pkt)
    }

    /// Encrypts an `x-data` payload into a complete RFC 3711 SRTP packet (`PT=127`).
    pub fn encrypt_xdata(&mut self, payload: &[u8]) -> Vec<u8> {
        self.try_encrypt_xdata(payload)
            .expect("SRTP master key lifetime exhausted")
    }

    /// Decrypts and authenticates an incoming SRTP packet.
    /// Returns `Ok(Some((pt, payload)))` for valid RTP packets, `Ok(None)` for RTCP packets
    /// (`PT 200..=204`), or `Err` if authentication/parsing fails.
    pub fn decrypt_rtp(&mut self, pkt: &[u8]) -> Result<Option<(u8, Vec<u8>)>> {
        if pkt.len() < 12 + SRTP_AUTH_TAG_LEN {
            return Err(SfbError::MediaNegotiation("SRTP packet too short".into()));
        }
        let v = pkt[0] >> 6;
        if v != 2 {
            return Err(SfbError::MediaNegotiation(format!(
                "Invalid RTP version {v}"
            )));
        }
        // Ignore RTCP packets (PT 192..=223 in full byte)
        let pt_full = pkt[1];
        if (192..=223).contains(&pt_full) {
            return Ok(None);
        }

        let pt = pt_full & 0x7F;
        let cc = (pkt[0] & 0x0F) as usize;
        let has_ext = (pkt[0] & 0x10) != 0;
        let has_pad = (pkt[0] & 0x20) != 0;

        let seq = u16::from_be_bytes([pkt[2], pkt[3]]);
        let ssrc = u32::from_be_bytes([pkt[8], pkt[9], pkt[10], pkt[11]]);

        let mut hdr_len = 12 + cc * 4;
        if pkt.len() < hdr_len + SRTP_AUTH_TAG_LEN {
            return Err(SfbError::MediaNegotiation("SRTP CSRC truncated".into()));
        }
        if has_ext {
            if pkt.len() < hdr_len + 4 + SRTP_AUTH_TAG_LEN {
                return Err(SfbError::MediaNegotiation(
                    "SRTP ext header truncated".into(),
                ));
            }
            let ext_words = u16::from_be_bytes([pkt[hdr_len + 2], pkt[hdr_len + 3]]) as usize;
            hdr_len += 4 + ext_words * 4;
        }
        if pkt.len() < hdr_len + SRTP_AUTH_TAG_LEN {
            return Err(SfbError::MediaNegotiation(
                "SRTP header exceeds packet".into(),
            ));
        }

        // Estimate candidate ROC per SSRC (RFC 3711 §3.2.1) without mutating state before HMAC auth.
        let prev_state = self.rx_ssrcs.get(&ssrc).copied();
        let est_roc = match prev_state {
            None => 0,
            Some(st) if st.max_seq > 0xC000 && seq < 0x4000 => st.roc.wrapping_add(1),
            Some(st) if st.max_seq < 0x4000 && seq > 0xC000 => st.roc.saturating_sub(1),
            Some(st) => st.roc,
        };

        // Verify HMAC-SHA1-80 with configured MKI length, falling back to alternate MKI (0 vs 1)
        let recv_tag = &pkt[pkt.len() - SRTP_AUTH_TAG_LEN..];
        let mut matched_mki = None;
        for candidate_mki in [self.mki_len, if self.mki_len == 1 { 0 } else { 1 }] {
            if pkt.len() >= hdr_len + candidate_mki + SRTP_AUTH_TAG_LEN {
                let auth_end = pkt.len() - SRTP_AUTH_TAG_LEN - candidate_mki;
                let expected = compute_auth_tag(&self.hmac_template, &pkt[..auth_end], est_roc);
                if bool::from(expected.as_slice().ct_eq(recv_tag)) {
                    matched_mki = Some(candidate_mki);
                    break;
                }
            }
        }
        let used_mki = matched_mki.ok_or_else(|| {
            SfbError::MediaNegotiation(format!(
                "SRTP auth tag mismatch (seq={seq}, ssrc={ssrc:#x}, len={})",
                pkt.len()
            ))
        })?;

        // Check & update per-SSRC 64-packet sliding replay window (RFC 3711 §3.3.2) after auth succeeds
        let pkt_idx = ((est_roc as u64) << 16) | (seq as u64);
        match prev_state {
            None => {
                if self.rx_ssrcs.len() >= MAX_TRACKED_RX_SSRCS
                    && let Some(&evict_ssrc) = self.rx_ssrcs.keys().next()
                {
                    self.rx_ssrcs.remove(&evict_ssrc);
                }
                self.rx_ssrcs.insert(
                    ssrc,
                    SsrcReplayState {
                        max_seq: seq,
                        roc: est_roc,
                        replay_mask: 1,
                    },
                );
            }
            Some(mut st) => {
                let max_idx = ((st.roc as u64) << 16) | (st.max_seq as u64);
                if pkt_idx > max_idx {
                    let delta = pkt_idx - max_idx;
                    st.replay_mask = if delta >= 64 {
                        1
                    } else {
                        (st.replay_mask << delta) | 1
                    };
                    st.roc = est_roc;
                    st.max_seq = seq;
                } else {
                    let delta = max_idx - pkt_idx;
                    if delta >= 64 || (st.replay_mask & (1u64 << delta)) != 0 {
                        return Err(SfbError::MediaNegotiation(format!(
                            "SRTP replay detected (seq={seq}, ssrc={ssrc:#x})"
                        )));
                    }
                    st.replay_mask |= 1u64 << delta;
                }
                self.rx_ssrcs.insert(ssrc, st);
            }
        }

        if used_mki != self.mki_len {
            debug!(
                old = self.mki_len,
                new = used_mki,
                "Auto-adjusted SRTP RX MKI length"
            );
            self.mki_len = used_mki;
        }

        let enc_end = pkt.len() - SRTP_AUTH_TAG_LEN - used_mki;
        let mut payload = pkt[hdr_len..enc_end].to_vec();
        let iv = build_srtp_iv(&self.salt, ssrc, est_roc, seq);
        let mut cipher = Aes128Ctr::new(&self.enc_key.into(), &iv.into());
        cipher.apply_keystream(&mut payload);

        if has_pad && !payload.is_empty() {
            let pad_len = *payload.last().unwrap() as usize;
            if pad_len > 0 && pad_len <= payload.len() {
                payload.truncate(payload.len() - pad_len);
            }
        }

        Ok(Some((pt, payload)))
    }
}

fn derive_prf<const N: usize>(master_key: &[u8; 16], master_salt: &[u8; 14], label: u8) -> [u8; N] {
    let iv: [u8; 16] = std::array::from_fn(|i| match i {
        7 => master_salt[7] ^ label,
        0..=13 => master_salt[i],
        _ => 0,
    });
    let mut cipher = Aes128Ctr::new(master_key.into(), &iv.into());
    let mut out: [u8; N] = std::array::from_fn(|_| 0u8);
    cipher.apply_keystream(&mut out);
    out
}

fn derive_key_16(master_key: &[u8; 16], master_salt: &[u8; 14], label: u8) -> [u8; 16] {
    derive_prf(master_key, master_salt, label)
}

fn derive_key_20(master_key: &[u8; 16], master_salt: &[u8; 14], label: u8) -> [u8; 20] {
    derive_prf(master_key, master_salt, label)
}

fn derive_key_14(master_key: &[u8; 16], master_salt: &[u8; 14], label: u8) -> [u8; 14] {
    derive_prf(master_key, master_salt, label)
}

fn build_srtp_iv(salt: &[u8; 14], ssrc: u32, roc: u32, seq: u16) -> [u8; 16] {
    let ssrc_b = ssrc.to_be_bytes();
    let roc_b = roc.to_be_bytes();
    let seq_b = seq.to_be_bytes();
    std::array::from_fn(|i| match i {
        0..=3 => salt[i],
        4..=7 => salt[i] ^ ssrc_b[i - 4],
        8..=11 => salt[i] ^ roc_b[i - 8],
        12 => salt[12] ^ seq_b[0],
        13 => salt[13] ^ seq_b[1],
        _ => 0,
    })
}

fn compute_auth_tag(
    hmac_template: &HmacSha1,
    auth_portion: &[u8],
    roc: u32,
) -> [u8; SRTP_AUTH_TAG_LEN] {
    let mut mac = hmac_template.clone();
    mac.update(auth_portion);
    mac.update(&roc.to_be_bytes());
    let digest = mac.finalize().into_bytes();
    let mut tag = [0u8; SRTP_AUTH_TAG_LEN];
    tag.copy_from_slice(&digest[..SRTP_AUTH_TAG_LEN]);
    tag
}

/// Active bidirectional `x-data` (`PT=127`) byte stream over ICE-TCP + RFC 4571 SRTP.
pub struct AppSharingXDataTransport {
    pub local_addr: SocketAddr,
    pub remote_addr: SocketAddr,
    pub tx: mpsc::Sender<Vec<u8>>,
    pub rx: mpsc::Receiver<Vec<u8>>,
    pub ice_connected: Arc<AtomicBool>,
    pub prflx_addr: Arc<std::sync::Mutex<Option<SocketAddr>>>,
    task: tokio::task::JoinHandle<()>,
    extra_tasks: Vec<tokio::task::JoinHandle<()>>,
}

impl AppSharingXDataTransport {
    pub fn take_rx(&mut self) -> mpsc::Receiver<Vec<u8>> {
        std::mem::replace(&mut self.rx, mpsc::channel(1).1)
    }

    pub fn stop(self) {
        drop(self);
    }
}

impl Drop for AppSharingXDataTransport {
    fn drop(&mut self) {
        self.task.abort();
        for t in self.extra_tasks.drain(..) {
            t.abort();
        }
    }
}

/// Connects to the SfB Edge `tcp-pass` candidate for `m=applicationsharing`,
/// performs RFC 4571 ICE-TCP STUN checks, and exposes decrypted/encrypted `x-data`
/// byte chunks on `tx` / `rx` channels.
#[allow(clippy::too_many_arguments)]
pub async fn connect_appsharing_xdata(
    remote_tcp_peer: SocketAddr,
    local_ufrag: String,
    local_pwd: String,
    remote_ufrag: String,
    remote_pwd: String,
    local_key: SrtpKeyMaterial,
    remote_key: SrtpKeyMaterial,
    mki_len: usize,
) -> Result<AppSharingXDataTransport> {
    let stream = conflux_common::proxy::connect_tcp_with_proxy(
        "turn",
        &remote_tcp_peer.ip().to_string(),
        remote_tcp_peer.port(),
        Duration::from_secs(6),
    )
    .await
    .map_err(|e| {
        SfbError::MediaNegotiation(format!(
            "AppSharing ICE-TCP connect to {remote_tcp_peer} failed: {e}"
        ))
    })?;

    let local_addr = stream
        .local_addr()
        .unwrap_or_else(|_| "0.0.0.0:0".parse().unwrap());
    let _ = stream.set_nodelay(true);
    info!(%remote_tcp_peer, %local_addr, "Connected TCP socket for applicationSharing");

    let (tcp_rx, mut tcp_tx) = tokio::io::split(stream);
    let ice_connected = Arc::new(AtomicBool::new(false));
    let ice_ok = Arc::clone(&ice_connected);
    let prflx_addr = Arc::new(std::sync::Mutex::new(None));
    let prflx_slot = Arc::clone(&prflx_addr);

    let (app_tx, mut app_tx_rx) = mpsc::channel::<Vec<u8>>(256);
    let (app_rx_tx, app_rx) = mpsc::channel::<Vec<u8>>(512);
    let (wire_tx, mut wire_rx) = mpsc::channel::<Vec<u8>>(512);

    // Writer task: RFC 4571 2-byte big-endian length framing in ONE syscall (avoids 2-byte TCP segments under TCP_NODELAY)
    let writer_task = tokio::spawn(async move {
        let mut framed = Vec::<u8>::with_capacity(2048);
        while let Some(frame) = wire_rx.recv().await {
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

    let mut srtp_tx = SrtpSession::new(&local_key, mki_len, 1);
    let mut srtp_rx = SrtpSession::new(&remote_key, mki_len, 1);

    // Dedicated buffered RFC 4571 TCP reader task (amortizes read syscalls across coalesced frames)
    let (tcp_in_tx, mut tcp_in_rx) = mpsc::channel::<Vec<u8>>(256);
    let reader_task = tokio::spawn(async move {
        let mut tcp_rx = tokio::io::BufReader::with_capacity(64 * 1024, tcp_rx);
        let mut len_buf = [0u8; 2];
        loop {
            if let Err(e) = tcp_rx.read_exact(&mut len_buf).await {
                warn!(error = %e, "AppSharing ICE-TCP stream closed");
                break;
            }
            let frame_len = u16::from_be_bytes(len_buf) as usize;
            let mut payload = vec![0u8; frame_len];
            if tcp_rx.read_exact(&mut payload).await.is_err() {
                warn!("AppSharing ICE-TCP stream closed while reading body");
                break;
            }
            if tcp_in_tx.send(payload).await.is_err() {
                break;
            }
        }
    });

    let task = tokio::spawn(async move {
        let mut stun_tick = tokio::time::interval(Duration::from_millis(250));
        let mut tie_breaker = [0u8; 8];
        rand::rng().fill_bytes(&mut tie_breaker);
        let username_req = format!("{remote_ufrag}:{local_ufrag}");
        let expected_in_prefix = format!("{local_ufrag}:");
        let mut stun_attempts = 0u32;
        let mut pending_txs: VecDeque<[u8; 12]> = VecDeque::with_capacity(16);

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
                        let _ = wire_tx.try_send(pkt);
                    }
                }
                maybe_plain = app_tx_rx.recv() => {
                    let Some(plain) = maybe_plain else {
                        break;
                    };
                    // Chunk outgoing RDP bytes into <= 1200-byte SRTP x-data packets
                    for chunk in plain.chunks(1200) {
                        let Ok(srtp) = srtp_tx.try_encrypt_xdata(chunk) else {
                            warn!("SRTP master key lifetime exhausted on AppSharing TX; closing stream");
                            return;
                        };
                        if wire_tx.send(srtp).await.is_err() {
                            break;
                        }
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
                                        warn!(%remote_tcp_peer, "Ignoring unauthenticated or mismatched AppSharing STUN Binding Success");
                                        continue;
                                    }
                                    if let Some(xor_val) = msg.attr_bytes(ATTR_XOR_MAPPED_ADDRESS)
                                        && let Some(mapped) =
                                            decode_xor_address_with_cookie_and_tid(
                                                &xor_val,
                                                STUN_MAGIC_COOKIE,
                                                &msg.tx_id,
                                            )
                                        && let Ok(mut g) = prflx_slot.lock()
                                    {
                                        *g = Some(mapped);
                                    }
                                    if !ice_ok.swap(true, Ordering::Relaxed) {
                                        let mapped = prflx_slot.lock().ok().and_then(|g| *g);
                                        info!(%remote_tcp_peer, ?mapped, "AppSharing ICE-TCP STUN Binding Success!");
                                    }
                                }
                                MSG_BINDING_REQUEST => {
                                    let user_ok = msg
                                        .attr_string(ATTR_USERNAME)
                                        .is_some_and(|u| u.starts_with(&expected_in_prefix));
                                    if !user_ok
                                        || !verify_stun_integrity(
                                            &payload,
                                            local_pwd.as_bytes(),
                                            false,
                                        )
                                    {
                                        warn!(%remote_tcp_peer, "Ignoring unauthenticated inbound AppSharing STUN Binding Request");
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
                                    let _ = wire_tx.try_send(resp);
                                    if !ice_ok.swap(true, Ordering::Relaxed) {
                                        info!(%remote_tcp_peer, "AppSharing ICE-TCP confirmed via inbound Binding Request!");
                                    }
                                }
                                _ => {}
                            }
                        }
                    } else if (128..=191).contains(&first) {
                        match srtp_rx.decrypt_rtp(&payload) {
                            Ok(Some((pt, data))) => {
                                debug!(pt, len = data.len(), "Decrypted AppSharing SRTP packet");
                                if pt == XDATA_PAYLOAD_TYPE && !data.is_empty() {
                                    let _ = app_rx_tx.send(data).await;
                                }
                            }
                            Ok(None) => {
                                // RTCP packet, ignore
                            }
                            Err(e) => {
                                warn!(error = %e, "Failed to decrypt AppSharing SRTP packet");
                            }
                        }
                    }
                }
            }
        }
    });

    Ok(AppSharingXDataTransport {
        local_addr,
        remote_addr: remote_tcp_peer,
        tx: app_tx,
        rx: app_rx,
        ice_connected,
        prflx_addr,
        task,
        extra_tasks: vec![reader_task, writer_task],
    })
}

/// Server-side counterpart to [`connect_appsharing_xdata`] for local E2E testing:
/// accepts a single RFC 4571 framed ICE-TCP connection on `listener`, responds to STUN Binding
/// Requests with `XOR-MAPPED-ADDRESS` + `MESSAGE-INTEGRITY`, and encrypts/decrypts `x-data`
/// (`PT=127`) RDP payloads using SDES-SRTP (`AES_CM_128_HMAC_SHA1_80`).
pub async fn accept_appsharing_xdata(
    listener: tokio::net::TcpListener,
    local_pwd: String,
    local_srtp_key: SrtpKeyMaterial,
    remote_srtp_key: SrtpKeyMaterial,
    mki_len: usize,
) -> Result<AppSharingXDataTransport> {
    let (stream, remote_tcp_peer) = listener.accept().await.map_err(|e| {
        SfbError::MediaNegotiation(format!("AppSharing ICE-TCP accept failed: {e}"))
    })?;
    let local_addr = stream
        .local_addr()
        .unwrap_or_else(|_| "127.0.0.1:0".parse().unwrap());
    let _ = stream.set_nodelay(true);

    let (tcp_read, mut tcp_write) = stream.into_split();
    let (app_tx, mut app_tx_rx) = mpsc::channel::<Vec<u8>>(256);
    let (app_rx_tx, app_rx) = mpsc::channel::<Vec<u8>>(256);
    let (wire_tx, mut wire_rx) = mpsc::channel::<Vec<u8>>(256);
    let ice_connected = Arc::new(AtomicBool::new(false));
    let ice_ok = Arc::clone(&ice_connected);
    let prflx_addr = Arc::new(std::sync::Mutex::new(None));

    let writer_task = tokio::spawn(async move {
        let mut framed = Vec::<u8>::with_capacity(2048);
        while let Some(pkt) = wire_rx.recv().await {
            framed.clear();
            framed.extend_from_slice(&(pkt.len() as u16).to_be_bytes());
            framed.extend_from_slice(&pkt);
            if tcp_write.write_all(&framed).await.is_err() {
                break;
            }
        }
    });

    let (tcp_in_tx, mut tcp_in_rx) = mpsc::channel::<Vec<u8>>(256);
    let reader_task = tokio::spawn(async move {
        let mut tcp_read = tokio::io::BufReader::with_capacity(64 * 1024, tcp_read);
        let mut len_buf = [0u8; 2];
        loop {
            if tcp_read.read_exact(&mut len_buf).await.is_err() {
                break;
            }
            let frame_len = u16::from_be_bytes(len_buf) as usize;
            let mut payload = vec![0u8; frame_len];
            if tcp_read.read_exact(&mut payload).await.is_err() {
                break;
            }
            if tcp_in_tx.send(payload).await.is_err() {
                break;
            }
        }
    });

    let task = tokio::spawn(async move {
        let mut srtp_tx = SrtpSession::new(&local_srtp_key, mki_len, 1);
        let mut srtp_rx = SrtpSession::new(&remote_srtp_key, mki_len, 1);

        loop {
            tokio::select! {
                maybe_plain = app_tx_rx.recv() => {
                    let Some(plain) = maybe_plain else {
                        break;
                    };
                    for chunk in plain.chunks(1200) {
                        let Ok(srtp_pkt) = srtp_tx.try_encrypt_xdata(chunk) else {
                            warn!("SRTP master key lifetime exhausted on AppSharing accept TX; closing stream");
                            return;
                        };
                        if wire_tx.send(srtp_pkt).await.is_err() {
                            break;
                        }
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
                        if let Some(msg) = parse_stun_message(&payload)
                            && msg.msg_type == MSG_BINDING_REQUEST
                        {
                            if !verify_stun_integrity(&payload, local_pwd.as_bytes(), false) {
                                warn!(%remote_tcp_peer, "Ignoring unauthenticated inbound AppSharing STUN Binding Request");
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
                            let _ = wire_tx.try_send(resp);
                            ice_ok.store(true, Ordering::Relaxed);
                        }
                    } else if (128..=191).contains(&first)
                        && let Ok(Some((pt, data))) = srtp_rx.decrypt_rtp(&payload)
                        && pt == XDATA_PAYLOAD_TYPE
                        && !data.is_empty()
                    {
                        let _ = app_rx_tx.send(data).await;
                    }
                }
            }
        }
    });

    Ok(AppSharingXDataTransport {
        local_addr,
        remote_addr: remote_tcp_peer,
        tx: app_tx,
        rx: app_rx,
        ice_connected,
        prflx_addr,
        task,
        extra_tasks: vec![reader_task, writer_task],
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn rfc3711_key_derivation_and_xdata_roundtrip() {
        let km = SrtpKeyMaterial::generate();
        let mut sender = SrtpSession::new(&km, 1, 1);
        let mut receiver = SrtpSession::new(&km, 1, 1);

        let rdp_x224 =
            b"\x03\x00\x00\x13\x0e\xe0\x00\x00\x00\x00\x00\x01\x00\x08\x00\x00\x00\x00\x00";
        let srtp = sender.encrypt_xdata(rdp_x224);
        assert_eq!(srtp.len(), 12 + rdp_x224.len() + 1 + 10);

        let (pt, plain) = receiver.decrypt_rtp(&srtp).unwrap().unwrap();
        assert_eq!(pt, 127);
        assert_eq!(plain.as_slice(), rdp_x224);

        // Also test auto-detect when receiver starts with mki_len = 0
        let mut receiver_nomki = SrtpSession::new(&km, 0, 1);
        let (pt2, plain2) = receiver_nomki.decrypt_rtp(&srtp).unwrap().unwrap();
        assert_eq!(pt2, 127);
        assert_eq!(plain2.as_slice(), rdp_x224);
    }

    #[test]
    fn rfc3711_appendix_b3_key_derivation_vector() {
        // RFC 3711 Appendix B.3 test vector
        let master_key: [u8; 16] = [
            0xE1, 0xF9, 0x7A, 0x0D, 0x3E, 0x01, 0x8B, 0xE0, 0xD6, 0x4F, 0xA3, 0x2C, 0x06, 0xDE,
            0x41, 0x39,
        ];
        let master_salt: [u8; 14] = [
            0x0E, 0xC6, 0x75, 0xAD, 0x49, 0x8A, 0xFE, 0xEB, 0xB6, 0x96, 0x0B, 0x3A, 0xAB, 0xE6,
        ];
        let enc = derive_key_16(&master_key, &master_salt, 0x00);
        assert_eq!(
            enc,
            [
                0xC6, 0x1E, 0x7A, 0x93, 0x74, 0x4F, 0x39, 0xEE, 0x10, 0x73, 0x4A, 0xFE, 0x3F, 0xF7,
                0xA0, 0x87,
            ]
        );
        let salt = derive_key_14(&master_key, &master_salt, 0x02);
        assert_eq!(
            salt,
            [
                0x30, 0xCB, 0xBC, 0x08, 0x86, 0x3D, 0x8C, 0x85, 0xD4, 0x9D, 0xB3, 0x4A, 0x9A, 0xE1,
            ]
        );
        let auth = derive_key_20(&master_key, &master_salt, 0x01);
        assert_eq!(
            auth,
            [
                0xCE, 0xBE, 0x32, 0x1F, 0x6F, 0xF7, 0x71, 0x6B, 0x6F, 0xD4, 0xAB, 0x49, 0xAF, 0x25,
                0x6A, 0x15, 0x6D, 0x38, 0xBA, 0xA4,
            ]
        );
    }

    #[tokio::test]
    async fn connect_appsharing_xdata_completes_ice_tcp_stun_and_exchanges_encrypted_rdp() {
        use tokio::io::{AsyncReadExt, AsyncWriteExt};
        use tokio::net::TcpListener;

        let local_km = SrtpKeyMaterial::generate();
        let remote_km = SrtpKeyMaterial::generate();
        let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
        let peer_addr = listener.local_addr().unwrap();

        let peer_local_km = local_km.clone();
        let peer_remote_km = remote_km.clone();
        let server = tokio::spawn(async move {
            let (mut sock, client_addr) = listener.accept().await.unwrap();
            let mut peer_rx = SrtpSession::new(&peer_local_km, 1, 1);
            let mut peer_tx = SrtpSession::new(&peer_remote_km, 1, 1);

            let mut received_payload = Vec::new();
            for _ in 0..8 {
                let mut len_buf = [0u8; 2];
                if sock.read_exact(&mut len_buf).await.is_err() {
                    break;
                }
                let flen = u16::from_be_bytes(len_buf) as usize;
                let mut frame = vec![0u8; flen];
                sock.read_exact(&mut frame).await.unwrap();

                // STUN Binding Request -> respond with authenticated STUN Binding Success + XOR-MAPPED-ADDRESS
                if flen >= 20 && frame[0] == 0x00 && frame[1] == 0x01 {
                    let req = parse_stun_message(&frame).unwrap();
                    let resp = build_stun_message(
                        MSG_BINDING_SUCCESS,
                        req.tx_id,
                        &[(
                            ATTR_XOR_MAPPED_ADDRESS,
                            encode_xor_address_with_tid(client_addr, &req.tx_id),
                        )],
                        Some((b"remotepwd123456789012345", false)),
                    );

                    let mut framed = (resp.len() as u16).to_be_bytes().to_vec();
                    framed.extend_from_slice(&resp);
                    sock.write_all(&framed).await.unwrap();
                } else if flen >= 12 && (frame[0] & 0xC0) == 0x80 {
                    // Encrypted SRTP x-data from client -> decrypt and echo back encrypted!
                    if let Ok(Some((pt, plain))) = peer_rx.decrypt_rtp(&frame) {
                        assert_eq!(pt, 127);
                        received_payload = plain;
                        let reply = peer_tx.encrypt_xdata(b"RDP-SERVER-ACK");
                        let mut framed = (reply.len() as u16).to_be_bytes().to_vec();
                        framed.extend_from_slice(&reply);
                        sock.write_all(&framed).await.unwrap();
                        break;
                    }
                }
            }
            received_payload
        });

        let mut tr = connect_appsharing_xdata(
            peer_addr,
            "locu".into(),
            "localpwd1234567890123456".into(),
            "remu".into(),
            "remotepwd123456789012345".into(),
            local_km,
            remote_km,
            1,
        )
        .await
        .unwrap();

        // Wait for ICE-TCP STUN handshake to mark ice_connected
        for _ in 0..30 {
            if tr.ice_connected.load(std::sync::atomic::Ordering::Relaxed) {
                break;
            }
            tokio::time::sleep(std::time::Duration::from_millis(25)).await;
        }
        assert!(tr.ice_connected.load(std::sync::atomic::Ordering::Relaxed));
        assert!(tr.prflx_addr.lock().unwrap().is_some());

        // Send encrypted RDP x-data and verify round-trip reply
        tr.tx.send(b"RDP-CLIENT-HELLO".to_vec()).await.unwrap();
        let reply = tokio::time::timeout(std::time::Duration::from_secs(3), tr.rx.recv())
            .await
            .unwrap()
            .unwrap();
        assert_eq!(reply.as_slice(), b"RDP-SERVER-ACK");
        assert_eq!(server.await.unwrap().as_slice(), b"RDP-CLIENT-HELLO");
    }

    #[test]
    fn srtp_rejects_replay_and_preserves_state_on_spoofed_auth_failure() {
        let km = SrtpKeyMaterial::generate();
        let mut tx = SrtpSession::new(&km, 1, 1);
        let mut rx = SrtpSession::new(&km, 1, 1);

        let pkt1 = tx.encrypt_xdata(b"frame-1");
        let pkt2 = tx.encrypt_xdata(b"frame-2");

        // Decrypt packet 1
        assert_eq!(rx.decrypt_rtp(&pkt1).unwrap().unwrap().1, b"frame-1");
        // Replaying packet 1 must fail
        assert!(rx.decrypt_rtp(&pkt1).is_err());

        // Inject a spoofed packet with different SSRC and invalid tag -> must fail AND not corrupt rx state
        let mut spoofed = pkt2.clone();
        spoofed[8..12].copy_from_slice(&0xDEADBEEFu32.to_be_bytes());
        assert!(rx.decrypt_rtp(&spoofed).is_err());

        // Legitimate packet 2 must still decrypt cleanly!
        assert_eq!(rx.decrypt_rtp(&pkt2).unwrap().unwrap().1, b"frame-2");

        // Alternating SSRCs under the same master key must NOT reset the first SSRC's replay window!
        let mut tx_b = SrtpSession::new(&km, 1, 1);
        let pkt_b1 = tx_b.encrypt_xdata(b"peer-b-1");
        assert_eq!(rx.decrypt_rtp(&pkt_b1).unwrap().unwrap().1, b"peer-b-1");
        assert!(
            rx.decrypt_rtp(&pkt1).is_err(),
            "SSRC switch must never reset prior SSRC replay window (RFC 3711 §3.2.1)"
        );

        // Master key packet lifetime (2^31) must fail closed
        tx.tx_packets = MAX_SRTP_TX_PACKETS;
        assert!(tx.try_encrypt_xdata(b"over-limit").is_err());
    }
}
