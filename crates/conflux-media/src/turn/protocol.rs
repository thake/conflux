use super::*;

pub(super) fn build_tls_client_config() -> rustls::ClientConfig {
    use rustls::pki_types::pem::PemObject;
    let mut root_store = rustls::RootCertStore::empty();
    root_store.extend(webpki_roots::TLS_SERVER_ROOTS.iter().cloned());
    // Honor `SSL_CERT_FILE` so enterprise corporate-firewall root CAs and local test CAs verify cleanly.
    if let Ok(ca_path) = std::env::var("SSL_CERT_FILE")
        && !ca_path.trim().is_empty()
        && let Ok(certs) = rustls::pki_types::CertificateDer::pem_file_iter(&ca_path)
    {
        for cert in certs.flatten() {
            let _ = root_store.add(cert);
        }
    }
    #[allow(deprecated)]
    let provider = rustls::crypto::CryptoProvider::get_default()
        .cloned()
        .unwrap_or_else(|| Arc::new(rustls::crypto::ring::default_provider()));
    rustls::ClientConfig::builder_with_provider(provider)
        .with_safe_default_protocol_versions()
        .expect("rustls default versions")
        .with_root_certificates(root_store)
        .with_no_client_auth()
}

#[derive(Clone, zeroize::Zeroize, zeroize::ZeroizeOnDrop)]
pub(super) struct TurnAuth {
    #[zeroize(skip)]
    pub(super) username: String,
    #[zeroize(skip)]
    pub(super) realm: String,
    #[zeroize(skip)]
    pub(super) nonce: String,
    pub(super) key: [u8; 16],
}

impl std::fmt::Debug for TurnAuth {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("TurnAuth")
            .field("username", &self.username)
            .field("realm", &self.realm)
            .field("nonce", &"[REDACTED]")
            .field("key", &"[REDACTED]")
            .finish()
    }
}

impl TurnAuth {
    pub(super) fn new(username: &str, password: &str, realm: String, nonce: String) -> Self {
        let mut md5 = Md5::new();
        md5.update(format!("{username}:{realm}:{password}").as_bytes());
        let key: [u8; 16] = md5.finalize().into();
        Self {
            username: username.to_string(),
            realm,
            nonce,
            key,
        }
    }

    pub(super) fn rotate_nonce(
        &mut self,
        new_realm: Option<String>,
        new_nonce: String,
        password: &str,
    ) {
        if let Some(r) = new_realm
            && r != self.realm
        {
            self.realm = r;
            let mut md5 = Md5::new();
            md5.update(format!("{}:{}:{password}", self.username, self.realm).as_bytes());
            self.key = md5.finalize().into();
        }
        self.nonce = new_nonce;
    }
}

/// Generates a 96-bit cryptographically random RFC 5389 §6 STUN transaction ID.
pub(crate) fn gen_txn_id(_seq: u64) -> [u8; 12] {
    let bytes = uuid::Uuid::new_v4().into_bytes();
    let mut txn = [0u8; 12];
    txn.copy_from_slice(&bytes[..12]);
    txn
}

pub(super) fn push_stun_attr(buf: &mut Vec<u8>, attr_type: u16, value: &[u8]) {
    buf.extend_from_slice(&attr_type.to_be_bytes());
    buf.extend_from_slice(&(value.len() as u16).to_be_bytes());
    buf.extend_from_slice(value);
    let pad = (4 - (value.len() % 4)) % 4;
    buf.extend(std::iter::repeat_n(0u8, pad));
}

pub(super) fn encode_xor_addr(addr: SocketAddr, txn_id: &[u8; 12]) -> Vec<u8> {
    match addr {
        SocketAddr::V4(v4) => {
            let mut out = Vec::with_capacity(8);
            out.push(0);
            out.push(0x01); // IPv4
            let xport = v4.port() ^ ((STUN_MAGIC_COOKIE >> 16) as u16);
            let xip = u32::from(*v4.ip()) ^ STUN_MAGIC_COOKIE;
            out.extend_from_slice(&xport.to_be_bytes());
            out.extend_from_slice(&xip.to_be_bytes());
            out
        }
        SocketAddr::V6(v6) => {
            let mut out = Vec::with_capacity(20);
            out.push(0);
            out.push(0x02); // IPv6
            let xport = v6.port() ^ ((STUN_MAGIC_COOKIE >> 16) as u16);
            out.extend_from_slice(&xport.to_be_bytes());
            let mut mask = [0u8; 16];
            mask[0..4].copy_from_slice(&STUN_MAGIC_COOKIE.to_be_bytes());
            mask[4..16].copy_from_slice(txn_id);
            let octets = v6.ip().octets();
            for i in 0..16 {
                out.push(octets[i] ^ mask[i]);
            }
            out
        }
    }
}

pub(super) fn decode_xor_addr(val: &[u8], txn_id: &[u8; 12]) -> Option<SocketAddr> {
    if val.len() < 4 {
        return None;
    }
    let family = val[1];
    let xport = u16::from_be_bytes([val[2], val[3]]) ^ ((STUN_MAGIC_COOKIE >> 16) as u16);
    if family == 0x01 && val.len() >= 8 {
        let xip = u32::from_be_bytes([val[4], val[5], val[6], val[7]]) ^ STUN_MAGIC_COOKIE;
        Some(SocketAddr::new(IpAddr::V4(Ipv4Addr::from(xip)), xport))
    } else if family == 0x02 && val.len() >= 20 {
        let mut mask = [0u8; 16];
        mask[0..4].copy_from_slice(&STUN_MAGIC_COOKIE.to_be_bytes());
        mask[4..16].copy_from_slice(txn_id);
        let mut octets = [0u8; 16];
        for i in 0..16 {
            octets[i] = val[4 + i] ^ mask[i];
        }
        Some(SocketAddr::new(IpAddr::V6(Ipv6Addr::from(octets)), xport))
    } else {
        None
    }
}

pub(super) fn finalize_stun_message(
    msg_type: u16,
    txn_id: &[u8; 12],
    mut attrs: Vec<u8>,
    auth: Option<&TurnAuth>,
) -> Vec<u8> {
    if let Some(a) = auth {
        push_stun_attr(&mut attrs, ATTR_USERNAME, a.username.as_bytes());
        push_stun_attr(&mut attrs, ATTR_REALM, a.realm.as_bytes());
        push_stun_attr(&mut attrs, ATTR_NONCE, a.nonce.as_bytes());
    }
    let mut msg = Vec::with_capacity(20 + attrs.len() + if auth.is_some() { 24 } else { 0 });
    msg.extend_from_slice(&msg_type.to_be_bytes());
    // RFC 5389 §15.4: length during MESSAGE-INTEGRITY HMAC includes the 24-byte MI attribute
    let len_for_hmac = attrs.len() + if auth.is_some() { 24 } else { 0 };
    msg.extend_from_slice(&(len_for_hmac as u16).to_be_bytes());
    msg.extend_from_slice(&STUN_MAGIC_COOKIE.to_be_bytes());
    msg.extend_from_slice(txn_id);
    msg.extend_from_slice(&attrs);
    if let Some(a) = auth {
        let mut mac = HmacSha1::new_from_slice(&a.key).expect("HMAC key");
        mac.update(&msg);
        let tag = mac.finalize().into_bytes();
        push_stun_attr(&mut msg, ATTR_MESSAGE_INTEGRITY, &tag);
    }
    msg
}

pub(super) fn build_allocate_request(txn_id: &[u8; 12], auth: Option<&TurnAuth>) -> Vec<u8> {
    let mut attrs = Vec::with_capacity(128);
    // REQUESTED-TRANSPORT = UDP (17 << 24)
    push_stun_attr(&mut attrs, ATTR_REQUESTED_TRANSPORT, &[17, 0, 0, 0]);
    finalize_stun_message(MSG_ALLOCATE_REQ, txn_id, attrs, auth)
}

pub(super) fn build_refresh_request(
    txn_id: &[u8; 12],
    lifetime: u32,
    auth: Option<&TurnAuth>,
) -> Vec<u8> {
    let mut attrs = Vec::with_capacity(128);
    push_stun_attr(&mut attrs, ATTR_LIFETIME, &lifetime.to_be_bytes());
    finalize_stun_message(MSG_REFRESH_REQ, txn_id, attrs, auth)
}

pub(super) fn build_create_permission_request(
    txn_id: &[u8; 12],
    peer: SocketAddr,
    auth: Option<&TurnAuth>,
) -> Vec<u8> {
    let mut attrs = Vec::with_capacity(128);
    let xpeer = encode_xor_addr(peer, txn_id);
    push_stun_attr(&mut attrs, ATTR_XOR_PEER_ADDRESS, &xpeer);
    finalize_stun_message(MSG_CREATE_PERMISSION_REQ, txn_id, attrs, auth)
}

pub(super) fn build_send_indication(txn_id: &[u8; 12], peer: SocketAddr, data: &[u8]) -> Vec<u8> {
    let mut attrs = Vec::with_capacity(32 + data.len());
    let xpeer = encode_xor_addr(peer, txn_id);
    push_stun_attr(&mut attrs, ATTR_XOR_PEER_ADDRESS, &xpeer);
    push_stun_attr(&mut attrs, ATTR_DATA, data);
    finalize_stun_message(MSG_SEND_INDICATION, txn_id, attrs, None)
}

#[derive(Debug, Default)]
pub(super) struct ParsedStun {
    pub(super) msg_type: u16,
    #[allow(dead_code)]
    pub(super) txn_id: [u8; 12],
    pub(super) error_code: Option<u16>,
    pub(super) realm: Option<String>,
    pub(super) nonce: Option<String>,
    pub(super) xor_relayed_addr: Option<SocketAddr>,
    pub(super) xor_mapped_addr: Option<SocketAddr>,
    pub(super) xor_peer_addr: Option<SocketAddr>,
    pub(super) lifetime: Option<u32>,
    pub(super) data: Option<Vec<u8>>,
}

pub(super) fn parse_stun_message(buf: &[u8]) -> Result<ParsedStun> {
    if buf.len() < 20 {
        return Err(MediaError::Pipeline("STUN/TURN message too short".into()));
    }
    let msg_type = u16::from_be_bytes([buf[0], buf[1]]);
    let msg_len = u16::from_be_bytes([buf[2], buf[3]]) as usize;
    let cookie = u32::from_be_bytes([buf[4], buf[5], buf[6], buf[7]]);
    if cookie != STUN_MAGIC_COOKIE {
        return Err(MediaError::Pipeline("Invalid STUN magic cookie".into()));
    }
    let mut txn_id = [0u8; 12];
    txn_id.copy_from_slice(&buf[8..20]);
    let end = (20 + msg_len).min(buf.len());
    let mut pos = 20;
    let mut out = ParsedStun {
        msg_type,
        txn_id,
        ..Default::default()
    };
    while pos + 4 <= end {
        let attr_type = u16::from_be_bytes([buf[pos], buf[pos + 1]]);
        let attr_len = u16::from_be_bytes([buf[pos + 2], buf[pos + 3]]) as usize;
        pos += 4;
        if pos + attr_len > end {
            break;
        }
        let val = &buf[pos..pos + attr_len];
        match attr_type {
            ATTR_ERROR_CODE if val.len() >= 4 => {
                out.error_code = Some(u16::from(val[2] & 0x07) * 100 + u16::from(val[3]));
            }
            ATTR_REALM => {
                if let Ok(s) = std::str::from_utf8(val) {
                    out.realm = Some(s.to_string());
                }
            }
            ATTR_NONCE => {
                if let Ok(s) = std::str::from_utf8(val) {
                    out.nonce = Some(s.to_string());
                }
            }
            ATTR_XOR_RELAYED_ADDRESS => {
                out.xor_relayed_addr = decode_xor_addr(val, &txn_id);
            }
            ATTR_XOR_MAPPED_ADDRESS => {
                out.xor_mapped_addr = decode_xor_addr(val, &txn_id);
            }
            ATTR_XOR_PEER_ADDRESS => {
                out.xor_peer_addr = decode_xor_addr(val, &txn_id);
            }
            ATTR_LIFETIME if val.len() >= 4 => {
                out.lifetime = Some(u32::from_be_bytes([val[0], val[1], val[2], val[3]]));
            }
            ATTR_DATA => {
                out.data = Some(val.to_vec());
            }
            _ => {}
        }
        pos += (attr_len + 3) & !3;
    }
    Ok(out)
}

pub(super) async fn recv_udp_matching_txn(
    sock: &UdpSocket,
    buf: &mut [u8],
    expected_txn: &[u8; 12],
) -> Result<usize> {
    let deadline = tokio::time::Instant::now() + Duration::from_secs(2);
    while tokio::time::Instant::now() < deadline {
        let rem = deadline.saturating_duration_since(tokio::time::Instant::now());
        let n = tokio::time::timeout(rem, sock.recv(buf))
            .await
            .map_err(|_| MediaError::Pipeline("TURN-UDP response timeout".into()))?
            .map_err(|e| MediaError::Pipeline(format!("TURN-UDP recv error: {e}")))?;
        if n >= 20 && &buf[8..20] == expected_txn {
            return Ok(n);
        }
    }
    Err(MediaError::Pipeline(
        "TURN-UDP matching response timeout".into(),
    ))
}

/// Reads a single STUN/TURN or ChannelData frame from a TCP/TLS stream (RFC 5766 §11).
pub(super) async fn read_turn_stream_frame<R: AsyncRead + Unpin>(
    reader: &mut R,
) -> Result<Vec<u8>> {
    let mut hdr4 = [0u8; 4];
    reader
        .read_exact(&mut hdr4)
        .await
        .map_err(|e| MediaError::Pipeline(format!("TURN stream EOF/error: {e}")))?;
    let first_u16 = u16::from_be_bytes([hdr4[0], hdr4[1]]);
    let body_len = u16::from_be_bytes([hdr4[2], hdr4[3]]) as usize;
    if (first_u16 & 0xC000) == 0x4000 {
        // ChannelData: 4-byte header + padded payload
        let padded = (body_len + 3) & !3;
        let mut frame = vec![0u8; 4 + padded];
        frame[..4].copy_from_slice(&hdr4);
        reader
            .read_exact(&mut frame[4..])
            .await
            .map_err(|e| MediaError::Pipeline(format!("TURN ChannelData read failed: {e}")))?;
        Ok(frame)
    } else {
        // STUN message: 4 already read + 16 remaining header + body_len
        if body_len > 65_500 {
            return Err(MediaError::Pipeline("Oversized TURN STUN frame".into()));
        }
        let mut frame = vec![0u8; 20 + body_len];
        frame[..4].copy_from_slice(&hdr4);
        reader
            .read_exact(&mut frame[4..])
            .await
            .map_err(|e| MediaError::Pipeline(format!("TURN STUN read failed: {e}")))?;
        Ok(frame)
    }
}
