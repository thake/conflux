//! Pure-Rust RFC 5766 / RFC 8656 TURN client supporting **TURN-UDP**, **TURN-TCP**, and
//! **TURN-TLS (`turns:` over TCP 443 / 5349)** for corporate firewalls and symmetric NATs.
//!
//! Allocates a relayed UDP transport address on the TURN server using long-term credentials
//! (`REALM` + `NONCE` + `MD5(user:realm:pass)` + `HMAC-SHA1` `MESSAGE-INTEGRITY`), maintains
//! allocation lifetimes via periodic `Refresh`, automatically creates per-peer permissions
//! (`CreatePermission`), and relays `str0m` DTLS-SRTP/ICE packets via `Send`/`Data` Indications.

use crate::error::{MediaError, Result};
use hmac::{Hmac, Mac};
use md5::{Digest as _, Md5};
use sha1::Sha1;
use std::collections::HashMap;
use std::net::{IpAddr, Ipv4Addr, Ipv6Addr, SocketAddr};
use std::sync::Arc;
use std::time::{Duration, Instant};
use tokio::io::{AsyncRead, AsyncReadExt, AsyncWrite, AsyncWriteExt};
use tokio::net::{TcpStream, UdpSocket};
use tokio::sync::mpsc;
use tracing::{debug, info, warn};

type HmacSha1 = Hmac<Sha1>;

const STUN_MAGIC_COOKIE: u32 = 0x2112_A442;

// STUN / TURN Message Types (RFC 5389 / RFC 5766)
const MSG_ALLOCATE_REQ: u16 = 0x0003;
const MSG_ALLOCATE_SUCCESS: u16 = 0x0103;
const MSG_ALLOCATE_ERROR: u16 = 0x0113;
const MSG_REFRESH_REQ: u16 = 0x0004;
const MSG_CREATE_PERMISSION_REQ: u16 = 0x0008;
const MSG_SEND_INDICATION: u16 = 0x0016;
const MSG_DATA_INDICATION: u16 = 0x0017;

// STUN / TURN Attribute Types
const ATTR_USERNAME: u16 = 0x0006;
const ATTR_MESSAGE_INTEGRITY: u16 = 0x0008;
const ATTR_LIFETIME: u16 = 0x000D;
const ATTR_XOR_PEER_ADDRESS: u16 = 0x0012;
const ATTR_DATA: u16 = 0x0013;
const ATTR_REALM: u16 = 0x0014;
const ATTR_NONCE: u16 = 0x0015;
const ATTR_XOR_RELAYED_ADDRESS: u16 = 0x0016;
const ATTR_REQUESTED_TRANSPORT: u16 = 0x0019;
const ATTR_XOR_MAPPED_ADDRESS: u16 = 0x0020;

/// Transport protocol used to reach the TURN relay server.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum TurnTransport {
    Udp,
    Tcp,
    Tls,
}

impl TurnTransport {
    pub fn as_str(self) -> &'static str {
        match self {
            Self::Udp => "udp",
            Self::Tcp => "tcp",
            Self::Tls => "tls",
        }
    }
}

/// Configuration for a single TURN relay server endpoint with long-term credentials.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct TurnServerConfig {
    pub transport: TurnTransport,
    pub host: String,
    pub port: u16,
    pub username: String,
    pub credential: String,
}

impl TurnServerConfig {
    /// Parses an RFC 7065 `turn:` / `turns:` ICE server URL into a [`TurnServerConfig`].
    ///
    /// Supported forms:
    /// - `turn:host:3478` / `turn:host:3478?transport=udp`
    /// - `turn:host:3478?transport=tcp`
    /// - `turns:host:443?transport=tcp` / `turns:host:5349`
    pub fn parse_ice_url(raw_url: &str, username: &str, credential: &str) -> Option<Self> {
        let trimmed = raw_url.trim();
        let (is_tls, rest) = if let Some(r) = trimmed.strip_prefix("turns:") {
            (true, r)
        } else {
            let r = trimmed.strip_prefix("turn:")?;
            (false, r)
        };
        let rest = rest.strip_prefix("//").unwrap_or(rest);
        let (host_port, query) = match rest.split_once('?') {
            Some((hp, q)) => (hp, Some(q)),
            None => (rest, None),
        };
        let mut transport = if is_tls {
            TurnTransport::Tls
        } else {
            TurnTransport::Udp
        };
        if let Some(q) = query {
            for pair in q.split('&') {
                if let Some((k, v)) = pair.split_once('=')
                    && k.eq_ignore_ascii_case("transport")
                {
                    if is_tls {
                        transport = TurnTransport::Tls;
                    } else if v.eq_ignore_ascii_case("tcp") {
                        transport = TurnTransport::Tcp;
                    } else if v.eq_ignore_ascii_case("udp") {
                        transport = TurnTransport::Udp;
                    }
                }
            }
        }
        let default_port = if is_tls { 5349 } else { 3478 };
        let (host, port) = if let Some(bracket_end) = host_port.find(']') {
            let h = host_port.trim_start_matches('[').get(..bracket_end - 1)?;
            let p = host_port
                .get(bracket_end + 1..)
                .and_then(|s| s.strip_prefix(':'))
                .and_then(|s| s.parse::<u16>().ok())
                .unwrap_or(default_port);
            (h.to_string(), p)
        } else if let Some((h, p_str)) = host_port.rsplit_once(':') {
            let p = p_str.parse::<u16>().ok().unwrap_or(default_port);
            (h.to_string(), p)
        } else {
            (host_port.to_string(), default_port)
        };
        if host.is_empty() {
            return None;
        }
        Some(Self {
            transport,
            host,
            port,
            username: username.to_string(),
            credential: credential.to_string(),
        })
    }
}

/// Active TURN allocation bridging `str0m` UDP packets through a TURN-UDP, TURN-TCP, or TURN-TLS relay.
pub struct TurnAllocation {
    relayed_addr: SocketAddr,
    mapped_addr: Option<SocketAddr>,
    transport: TurnTransport,
    tx_to_relay: mpsc::Sender<(SocketAddr, Vec<u8>)>,
    pub rx_from_relay: mpsc::Receiver<(SocketAddr, Vec<u8>)>,
    task: tokio::task::JoinHandle<()>,
}

impl TurnAllocation {
    /// Returns the public relayed UDP address allocated on the TURN server (used as the
    /// `Candidate::relayed` address in SDP).
    pub fn relayed_addr(&self) -> SocketAddr {
        self.relayed_addr
    }

    /// Returns the server-reflexive `XOR-MAPPED-ADDRESS` observed by the TURN server (if any).
    pub fn mapped_addr(&self) -> Option<SocketAddr> {
        self.mapped_addr
    }

    pub fn transport(&self) -> TurnTransport {
        self.transport
    }

    /// Queues an outbound DTLS-SRTP/STUN payload for delivery to `peer` via the TURN relay.
    pub fn send_to_peer(&self, peer: SocketAddr, payload: Vec<u8>) {
        let _ = self.tx_to_relay.try_send((peer, payload));
    }

    /// Tries to allocate a TURN relay on the first reachable server in `servers`.
    /// Orders candidates so low-latency TURN-UDP is tried first, automatically falling back
    /// to TURN-TLS (`turns:` over TCP 443/5349) and TURN-TCP when corporate firewalls block UDP.
    pub async fn allocate_first(servers: &[TurnServerConfig]) -> Option<Self> {
        if servers.is_empty() {
            return None;
        }
        let mut ordered: Vec<&TurnServerConfig> = servers.iter().collect();
        ordered.sort_by_key(|s| match s.transport {
            TurnTransport::Udp => 0u8,
            TurnTransport::Tls => 1u8,
            TurnTransport::Tcp => 2u8,
        });
        for srv in ordered {
            match tokio::time::timeout(Duration::from_secs(4), Self::allocate(srv)).await {
                Ok(Ok(alloc)) => {
                    info!(
                        transport = srv.transport.as_str(),
                        host = %srv.host,
                        port = srv.port,
                        relayed = %alloc.relayed_addr,
                        "Allocated TURN relay candidate"
                    );
                    return Some(alloc);
                }
                Ok(Err(e)) => {
                    warn!(
                        transport = srv.transport.as_str(),
                        host = %srv.host,
                        port = srv.port,
                        error = %e,
                        "TURN allocation failed; trying next server"
                    );
                }
                Err(_) => {
                    warn!(
                        transport = srv.transport.as_str(),
                        host = %srv.host,
                        port = srv.port,
                        "TURN allocation timed out; trying next server"
                    );
                }
            }
        }
        None
    }

    /// Allocates a TURN relay against a single [`TurnServerConfig`] (UDP, TCP, or TLS).
    pub async fn allocate(cfg: &TurnServerConfig) -> Result<Self> {
        let target = format!("{}:{}", cfg.host, cfg.port);
        let server_addr = tokio::net::lookup_host(&target)
            .await
            .map_err(|e| MediaError::Pipeline(format!("TURN DNS lookup '{target}' failed: {e}")))?
            .find(SocketAddr::is_ipv4)
            .ok_or_else(|| MediaError::Pipeline(format!("TURN host '{target}' had no IPv4")))?;

        match cfg.transport {
            TurnTransport::Udp => Self::allocate_udp(cfg, server_addr).await,
            TurnTransport::Tcp => {
                let stream = TcpStream::connect(server_addr).await.map_err(|e| {
                    MediaError::Pipeline(format!("TURN-TCP connect {server_addr} failed: {e}"))
                })?;
                let _ = stream.set_nodelay(true);
                Self::allocate_stream(cfg, TurnTransport::Tcp, stream).await
            }
            TurnTransport::Tls => {
                let tcp = TcpStream::connect(server_addr).await.map_err(|e| {
                    MediaError::Pipeline(format!("TURN-TLS connect {server_addr} failed: {e}"))
                })?;
                let _ = tcp.set_nodelay(true);
                let tls_cfg = build_tls_client_config();
                let connector = tokio_rustls::TlsConnector::from(Arc::new(tls_cfg));
                let server_name = rustls::pki_types::ServerName::try_from(cfg.host.clone())
                    .map_err(|e| {
                        MediaError::Pipeline(format!("Invalid TURN-TLS SNI '{}': {e}", cfg.host))
                    })?;
                let tls_stream = connector.connect(server_name, tcp).await.map_err(|e| {
                    MediaError::Pipeline(format!("TURN-TLS handshake {} failed: {e}", cfg.host))
                })?;
                Self::allocate_stream(cfg, TurnTransport::Tls, tls_stream).await
            }
        }
    }

    async fn allocate_udp(cfg: &TurnServerConfig, server_addr: SocketAddr) -> Result<Self> {
        let bind = if server_addr.ip().is_loopback() {
            "127.0.0.1:0"
        } else {
            "0.0.0.0:0"
        };
        let sock = UdpSocket::bind(bind)
            .await
            .map_err(|e| MediaError::Pipeline(format!("TURN-UDP bind failed: {e}")))?;
        sock.connect(server_addr)
            .await
            .map_err(|e| MediaError::Pipeline(format!("TURN-UDP connect failed: {e}")))?;

        // Step 1: Unauthenticated Allocate Request (expect 401 with REALM + NONCE, or immediate 200)
        let txn1 = gen_txn_id(1);
        let req1 = build_allocate_request(&txn1, None);
        sock.send(&req1)
            .await
            .map_err(|e| MediaError::Pipeline(format!("TURN-UDP send failed: {e}")))?;

        let mut buf = vec![0u8; 2048];
        let n1 = recv_udp_matching_txn(&sock, &mut buf, &txn1).await?;
        let parsed1 = parse_stun_message(&buf[..n1])?;

        let (auth, alloc_res) = if parsed1.msg_type == MSG_ALLOCATE_SUCCESS {
            (None, parsed1)
        } else if parsed1.msg_type == MSG_ALLOCATE_ERROR {
            let realm = parsed1
                .realm
                .ok_or_else(|| MediaError::Pipeline("TURN 401 missing REALM".into()))?;
            let nonce = parsed1
                .nonce
                .ok_or_else(|| MediaError::Pipeline("TURN 401 missing NONCE".into()))?;
            let auth = TurnAuth::new(&cfg.username, &cfg.credential, realm, nonce);
            let txn2 = gen_txn_id(2);
            let req2 = build_allocate_request(&txn2, Some(&auth));
            sock.send(&req2)
                .await
                .map_err(|e| MediaError::Pipeline(format!("TURN-UDP auth send failed: {e}")))?;
            let n2 = recv_udp_matching_txn(&sock, &mut buf, &txn2).await?;
            let parsed2 = parse_stun_message(&buf[..n2])?;
            if parsed2.msg_type != MSG_ALLOCATE_SUCCESS {
                return Err(MediaError::Pipeline(format!(
                    "TURN-UDP Allocate rejected (type=0x{:04x})",
                    parsed2.msg_type
                )));
            }
            (Some(auth), parsed2)
        } else {
            return Err(MediaError::Pipeline(format!(
                "TURN-UDP unexpected response type=0x{:04x}",
                parsed1.msg_type
            )));
        };

        let relayed_addr = alloc_res.xor_relayed_addr.ok_or_else(|| {
            MediaError::Pipeline("TURN Allocate missing XOR-RELAYED-ADDRESS".into())
        })?;
        let mapped_addr = alloc_res.xor_mapped_addr;
        let lifetime = alloc_res.lifetime.unwrap_or(600).clamp(60, 3600);

        let (tx_to_relay, mut out_rx) = mpsc::channel::<(SocketAddr, Vec<u8>)>(256);
        let (in_tx, rx_from_relay) = mpsc::channel::<(SocketAddr, Vec<u8>)>(256);

        let task = tokio::spawn(async move {
            let mut rx_buf = vec![0u8; 2048];
            let mut permitted_ips: HashMap<IpAddr, Instant> = HashMap::new();
            let mut txn_seq = 10u64;
            let refresh_every = Duration::from_secs((lifetime / 2).clamp(30, 300) as u64);
            let mut refresh_tick = tokio::time::interval(refresh_every);
            refresh_tick.set_missed_tick_behavior(tokio::time::MissedTickBehavior::Delay);
            refresh_tick.tick().await;

            loop {
                tokio::select! {
                    _ = refresh_tick.tick() => {
                        txn_seq += 1;
                        let txn = gen_txn_id(txn_seq);
                        let msg = build_refresh_request(&txn, lifetime, auth.as_ref());
                        let _ = sock.send(&msg).await;
                    }
                    maybe_out = out_rx.recv() => {
                        let Some((peer, payload)) = maybe_out else {
                            break;
                        };
                        let needs_perm = permitted_ips
                            .get(&peer.ip())
                            .is_none_or(|t| t.elapsed() >= Duration::from_secs(240));
                        if needs_perm {
                            txn_seq += 1;
                            let txn = gen_txn_id(txn_seq);
                            let perm = build_create_permission_request(&txn, peer, auth.as_ref());
                            let _ = sock.send(&perm).await;
                            permitted_ips.insert(peer.ip(), Instant::now());
                        }
                        txn_seq += 1;
                        let txn = gen_txn_id(txn_seq);
                        let ind = build_send_indication(&txn, peer, &payload);
                        let _ = sock.send(&ind).await;
                    }
                    recv_res = sock.recv(&mut rx_buf) => {
                        match recv_res {
                            Ok(n) if n >= 20 => {
                                if let Ok(parsed) = parse_stun_message(&rx_buf[..n])
                                    && parsed.msg_type == MSG_DATA_INDICATION
                                    && let (Some(peer), Some(data)) =
                                        (parsed.xor_peer_addr, parsed.data)
                                {
                                    let _ = in_tx.try_send((peer, data));
                                }
                            }
                            Ok(_) => {}
                            Err(e) => {
                                debug!(error = %e, "TURN-UDP recv error");
                                break;
                            }
                        }
                    }
                }
            }
        });

        Ok(Self {
            relayed_addr,
            mapped_addr,
            transport: TurnTransport::Udp,
            tx_to_relay,
            rx_from_relay,
            task,
        })
    }

    async fn allocate_stream<S>(
        cfg: &TurnServerConfig,
        transport: TurnTransport,
        mut stream: S,
    ) -> Result<Self>
    where
        S: AsyncRead + AsyncWrite + Unpin + Send + 'static,
    {
        // Step 1: Allocate Request
        let txn1 = gen_txn_id(1);
        let req1 = build_allocate_request(&txn1, None);
        stream
            .write_all(&req1)
            .await
            .map_err(|e| MediaError::Pipeline(format!("TURN stream write failed: {e}")))?;

        let frame1 = read_turn_stream_frame(&mut stream).await?;
        let parsed1 = parse_stun_message(&frame1)?;

        let (auth, alloc_res) = if parsed1.msg_type == MSG_ALLOCATE_SUCCESS {
            (None, parsed1)
        } else if parsed1.msg_type == MSG_ALLOCATE_ERROR {
            let realm = parsed1
                .realm
                .ok_or_else(|| MediaError::Pipeline("TURN 401 missing REALM".into()))?;
            let nonce = parsed1
                .nonce
                .ok_or_else(|| MediaError::Pipeline("TURN 401 missing NONCE".into()))?;
            let auth = TurnAuth::new(&cfg.username, &cfg.credential, realm, nonce);
            let txn2 = gen_txn_id(2);
            let req2 = build_allocate_request(&txn2, Some(&auth));
            stream
                .write_all(&req2)
                .await
                .map_err(|e| MediaError::Pipeline(format!("TURN stream auth write failed: {e}")))?;
            let frame2 = read_turn_stream_frame(&mut stream).await?;
            let parsed2 = parse_stun_message(&frame2)?;
            if parsed2.msg_type != MSG_ALLOCATE_SUCCESS {
                return Err(MediaError::Pipeline(format!(
                    "TURN-{} Allocate rejected (type=0x{:04x})",
                    transport.as_str(),
                    parsed2.msg_type
                )));
            }
            (Some(auth), parsed2)
        } else {
            return Err(MediaError::Pipeline(format!(
                "TURN-{} unexpected response type=0x{:04x}",
                transport.as_str(),
                parsed1.msg_type
            )));
        };

        let relayed_addr = alloc_res.xor_relayed_addr.ok_or_else(|| {
            MediaError::Pipeline("TURN Allocate missing XOR-RELAYED-ADDRESS".into())
        })?;
        let mapped_addr = alloc_res.xor_mapped_addr;
        let lifetime = alloc_res.lifetime.unwrap_or(600).clamp(60, 3600);

        let (tx_to_relay, mut out_rx) = mpsc::channel::<(SocketAddr, Vec<u8>)>(256);
        let (in_tx, rx_from_relay) = mpsc::channel::<(SocketAddr, Vec<u8>)>(256);

        let (mut reader, mut writer) = tokio::io::split(stream);
        let task = tokio::spawn(async move {
            let mut permitted_ips: HashMap<IpAddr, Instant> = HashMap::new();
            let mut txn_seq = 10u64;
            let refresh_every = Duration::from_secs((lifetime / 2).clamp(30, 300) as u64);
            let mut refresh_tick = tokio::time::interval(refresh_every);
            refresh_tick.set_missed_tick_behavior(tokio::time::MissedTickBehavior::Delay);
            refresh_tick.tick().await;

            let read_task = tokio::spawn(async move {
                while let Ok(frame) = read_turn_stream_frame(&mut reader).await {
                    if frame.len() >= 20
                        && let Ok(parsed) = parse_stun_message(&frame)
                        && parsed.msg_type == MSG_DATA_INDICATION
                        && let (Some(peer), Some(data)) = (parsed.xor_peer_addr, parsed.data)
                    {
                        let _ = in_tx.try_send((peer, data));
                    }
                }
            });

            loop {
                tokio::select! {
                    _ = refresh_tick.tick() => {
                        txn_seq += 1;
                        let txn = gen_txn_id(txn_seq);
                        let msg = build_refresh_request(&txn, lifetime, auth.as_ref());
                        if writer.write_all(&msg).await.is_err() {
                            break;
                        }
                    }
                    maybe_out = out_rx.recv() => {
                        let Some((peer, payload)) = maybe_out else {
                            break;
                        };
                        let needs_perm = permitted_ips
                            .get(&peer.ip())
                            .is_none_or(|t| t.elapsed() >= Duration::from_secs(240));
                        if needs_perm {
                            txn_seq += 1;
                            let txn = gen_txn_id(txn_seq);
                            let perm = build_create_permission_request(&txn, peer, auth.as_ref());
                            if writer.write_all(&perm).await.is_err() {
                                break;
                            }
                            permitted_ips.insert(peer.ip(), Instant::now());
                        }
                        txn_seq += 1;
                        let txn = gen_txn_id(txn_seq);
                        let ind = build_send_indication(&txn, peer, &payload);
                        if writer.write_all(&ind).await.is_err() {
                            break;
                        }
                    }
                }
            }
            read_task.abort();
        });

        Ok(Self {
            relayed_addr,
            mapped_addr,
            transport,
            tx_to_relay,
            rx_from_relay,
            task,
        })
    }

    pub fn stop(&self) {
        self.task.abort();
    }
}

impl Drop for TurnAllocation {
    fn drop(&mut self) {
        self.task.abort();
    }
}

fn build_tls_client_config() -> rustls::ClientConfig {
    let mut root_store = rustls::RootCertStore::empty();
    root_store.extend(webpki_roots::TLS_SERVER_ROOTS.iter().cloned());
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

#[derive(Debug, Clone)]
struct TurnAuth {
    username: String,
    realm: String,
    nonce: String,
    key: [u8; 16],
}

impl TurnAuth {
    fn new(username: &str, password: &str, realm: String, nonce: String) -> Self {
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
}

fn gen_txn_id(seq: u64) -> [u8; 12] {
    let mut txn = [0u8; 12];
    let nanos = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map(|d| d.as_nanos() as u64)
        .unwrap_or(0);
    txn[0..8].copy_from_slice(&(nanos ^ seq.wrapping_mul(0x9E37_79B9_7F4A_7C15)).to_be_bytes());
    txn[8..12].copy_from_slice(&(seq as u32).to_be_bytes());
    txn
}

fn push_stun_attr(buf: &mut Vec<u8>, attr_type: u16, value: &[u8]) {
    buf.extend_from_slice(&attr_type.to_be_bytes());
    buf.extend_from_slice(&(value.len() as u16).to_be_bytes());
    buf.extend_from_slice(value);
    let pad = (4 - (value.len() % 4)) % 4;
    buf.extend(std::iter::repeat_n(0u8, pad));
}

fn encode_xor_addr(addr: SocketAddr, txn_id: &[u8; 12]) -> Vec<u8> {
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

fn decode_xor_addr(val: &[u8], txn_id: &[u8; 12]) -> Option<SocketAddr> {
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

fn finalize_stun_message(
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

fn build_allocate_request(txn_id: &[u8; 12], auth: Option<&TurnAuth>) -> Vec<u8> {
    let mut attrs = Vec::with_capacity(128);
    // REQUESTED-TRANSPORT = UDP (17 << 24)
    push_stun_attr(&mut attrs, ATTR_REQUESTED_TRANSPORT, &[17, 0, 0, 0]);
    finalize_stun_message(MSG_ALLOCATE_REQ, txn_id, attrs, auth)
}

fn build_refresh_request(txn_id: &[u8; 12], lifetime: u32, auth: Option<&TurnAuth>) -> Vec<u8> {
    let mut attrs = Vec::with_capacity(128);
    push_stun_attr(&mut attrs, ATTR_LIFETIME, &lifetime.to_be_bytes());
    finalize_stun_message(MSG_REFRESH_REQ, txn_id, attrs, auth)
}

fn build_create_permission_request(
    txn_id: &[u8; 12],
    peer: SocketAddr,
    auth: Option<&TurnAuth>,
) -> Vec<u8> {
    let mut attrs = Vec::with_capacity(128);
    let xpeer = encode_xor_addr(peer, txn_id);
    push_stun_attr(&mut attrs, ATTR_XOR_PEER_ADDRESS, &xpeer);
    finalize_stun_message(MSG_CREATE_PERMISSION_REQ, txn_id, attrs, auth)
}

fn build_send_indication(txn_id: &[u8; 12], peer: SocketAddr, data: &[u8]) -> Vec<u8> {
    let mut attrs = Vec::with_capacity(32 + data.len());
    let xpeer = encode_xor_addr(peer, txn_id);
    push_stun_attr(&mut attrs, ATTR_XOR_PEER_ADDRESS, &xpeer);
    push_stun_attr(&mut attrs, ATTR_DATA, data);
    finalize_stun_message(MSG_SEND_INDICATION, txn_id, attrs, None)
}

#[derive(Debug, Default)]
struct ParsedStun {
    msg_type: u16,
    #[cfg_attr(not(test), allow(dead_code))]
    txn_id: [u8; 12],
    realm: Option<String>,
    nonce: Option<String>,
    xor_relayed_addr: Option<SocketAddr>,
    xor_mapped_addr: Option<SocketAddr>,
    xor_peer_addr: Option<SocketAddr>,
    lifetime: Option<u32>,
    data: Option<Vec<u8>>,
}

fn parse_stun_message(buf: &[u8]) -> Result<ParsedStun> {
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

async fn recv_udp_matching_txn(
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
async fn read_turn_stream_frame<R: AsyncRead + Unpin>(reader: &mut R) -> Result<Vec<u8>> {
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

#[cfg(test)]
pub(crate) mod mock_turn {
    use super::*;
    use tokio::net::TcpListener;

    const ATTR_ERROR_CODE: u16 = 0x0009;
    const MSG_CREATE_PERMISSION_SUCCESS: u16 = 0x0108;
    const MSG_REFRESH_SUCCESS: u16 = 0x0104;

    fn verify_message_integrity(raw: &[u8], auth: &TurnAuth) -> bool {
        if raw.len() < 44 {
            return false;
        }
        let msg_len = u16::from_be_bytes([raw[2], raw[3]]) as usize;
        let end = (20 + msg_len).min(raw.len());
        let mut pos = 20;
        while pos + 4 <= end {
            let at = u16::from_be_bytes([raw[pos], raw[pos + 1]]);
            let al = u16::from_be_bytes([raw[pos + 2], raw[pos + 3]]) as usize;
            if at == ATTR_MESSAGE_INTEGRITY && al == 20 && pos + 24 <= end {
                let mut check = raw[..pos].to_vec();
                let adj_len = (pos - 20 + 24) as u16;
                check[2..4].copy_from_slice(&adj_len.to_be_bytes());
                let mut mac = HmacSha1::new_from_slice(&auth.key).unwrap();
                mac.update(&check);
                return mac.verify_slice(&raw[pos + 4..pos + 24]).is_ok();
            }
            pos += 4 + ((al + 3) & !3);
        }
        false
    }

    fn build_401_error(txn_id: &[u8; 12], realm: &str, nonce: &str) -> Vec<u8> {
        let mut attrs = Vec::new();
        // ERROR-CODE 401 Unauthorized
        push_stun_attr(
            &mut attrs,
            ATTR_ERROR_CODE,
            &[0, 0, 4, 1, b'U', b'n', b'a', b'u', b't', b'h'],
        );
        push_stun_attr(&mut attrs, ATTR_REALM, realm.as_bytes());
        push_stun_attr(&mut attrs, ATTR_NONCE, nonce.as_bytes());
        finalize_stun_message(MSG_ALLOCATE_ERROR, txn_id, attrs, None)
    }

    fn build_allocate_success(
        txn_id: &[u8; 12],
        relayed: SocketAddr,
        mapped: SocketAddr,
        auth: &TurnAuth,
    ) -> Vec<u8> {
        let mut attrs = Vec::new();
        push_stun_attr(
            &mut attrs,
            ATTR_XOR_RELAYED_ADDRESS,
            &encode_xor_addr(relayed, txn_id),
        );
        push_stun_attr(
            &mut attrs,
            ATTR_XOR_MAPPED_ADDRESS,
            &encode_xor_addr(mapped, txn_id),
        );
        push_stun_attr(&mut attrs, ATTR_LIFETIME, &600u32.to_be_bytes());
        finalize_stun_message(MSG_ALLOCATE_SUCCESS, txn_id, attrs, Some(auth))
    }

    fn build_data_indication(peer: SocketAddr, data: &[u8]) -> Vec<u8> {
        let txn = gen_txn_id(99);
        let mut attrs = Vec::with_capacity(32 + data.len());
        push_stun_attr(
            &mut attrs,
            ATTR_XOR_PEER_ADDRESS,
            &encode_xor_addr(peer, &txn),
        );
        push_stun_attr(&mut attrs, ATTR_DATA, data);
        finalize_stun_message(MSG_DATA_INDICATION, &txn, attrs, None)
    }

    /// Starts a real RFC 5766 local UDP TURN relay server enforcing 401 digest auth & permissions.
    pub async fn start_mock_turn_udp(
        username: &str,
        password: &str,
    ) -> (SocketAddr, tokio::task::JoinHandle<()>) {
        let ctrl_sock = UdpSocket::bind("127.0.0.1:0").await.unwrap();
        let addr = ctrl_sock.local_addr().unwrap();
        let relay_sock = UdpSocket::bind("127.0.0.1:0").await.unwrap();
        let relayed_addr = relay_sock.local_addr().unwrap();
        let realm = "conflux.test".to_string();
        let nonce = "test-nonce-12345".to_string();
        let expected_auth = TurnAuth::new(username, password, realm.clone(), nonce.clone());

        let task = tokio::spawn(async move {
            let mut ctrl_buf = vec![0u8; 2048];
            let mut relay_buf = vec![0u8; 2048];
            let mut client_addr: Option<SocketAddr> = None;
            loop {
                tokio::select! {
                    Ok((n, src)) = ctrl_sock.recv_from(&mut ctrl_buf) => {
                        let Ok(parsed) = parse_stun_message(&ctrl_buf[..n]) else {
                            continue;
                        };
                        match parsed.msg_type {
                            MSG_ALLOCATE_REQ => {
                                if !verify_message_integrity(&ctrl_buf[..n], &expected_auth) {
                                    let err = build_401_error(&parsed.txn_id, &realm, &nonce);
                                    let _ = ctrl_sock.send_to(&err, src).await;
                                } else {
                                    client_addr = Some(src);
                                    let ok = build_allocate_success(&parsed.txn_id, relayed_addr, src, &expected_auth);
                                    let _ = ctrl_sock.send_to(&ok, src).await;
                                }
                            }
                            MSG_CREATE_PERMISSION_REQ => {
                                let ok = finalize_stun_message(MSG_CREATE_PERMISSION_SUCCESS, &parsed.txn_id, Vec::new(), Some(&expected_auth));
                                let _ = ctrl_sock.send_to(&ok, src).await;
                            }
                            MSG_REFRESH_REQ => {
                                let mut attrs = Vec::new();
                                push_stun_attr(&mut attrs, ATTR_LIFETIME, &600u32.to_be_bytes());
                                let ok = finalize_stun_message(MSG_REFRESH_SUCCESS, &parsed.txn_id, attrs, Some(&expected_auth));
                                let _ = ctrl_sock.send_to(&ok, src).await;
                            }
                            MSG_SEND_INDICATION => {
                                if let (Some(peer), Some(data)) = (parsed.xor_peer_addr, parsed.data) {
                                    let _ = relay_sock.send_to(&data, peer).await;
                                }
                            }
                            _ => {}
                        }
                    }
                    Ok((n, peer)) = relay_sock.recv_from(&mut relay_buf) => {
                        if let Some(caddr) = client_addr {
                            let ind = build_data_indication(peer, &relay_buf[..n]);
                            let _ = ctrl_sock.send_to(&ind, caddr).await;
                        }
                    }
                }
            }
        });
        (addr, task)
    }

    /// Starts a real RFC 5766 local TCP TURN relay server (simulating corporate firewall TCP traversal).
    pub async fn start_mock_turn_tcp(
        username: &str,
        password: &str,
    ) -> (SocketAddr, tokio::task::JoinHandle<()>) {
        let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
        let addr = listener.local_addr().unwrap();
        let realm = "conflux.test".to_string();
        let nonce = "tcp-nonce-67890".to_string();
        let expected_auth = TurnAuth::new(username, password, realm.clone(), nonce.clone());

        let task = tokio::spawn(async move {
            let Ok((mut stream, peer_src)) = listener.accept().await else {
                return;
            };
            let relay_sock = UdpSocket::bind("127.0.0.1:0").await.unwrap();
            let relayed_addr = relay_sock.local_addr().unwrap();
            let mut relay_buf = vec![0u8; 2048];
            let (mut reader, mut writer) = tokio::io::split(&mut stream);
            loop {
                tokio::select! {
                    frame_res = read_turn_stream_frame(&mut reader) => {
                        let Ok(frame) = frame_res else {
                            break;
                        };
                        let Ok(parsed) = parse_stun_message(&frame) else {
                            continue;
                        };
                        match parsed.msg_type {
                            MSG_ALLOCATE_REQ => {
                                if !verify_message_integrity(&frame, &expected_auth) {
                                    let err = build_401_error(&parsed.txn_id, &realm, &nonce);
                                    let _ = writer.write_all(&err).await;
                                } else {
                                    let ok = build_allocate_success(&parsed.txn_id, relayed_addr, peer_src, &expected_auth);
                                    let _ = writer.write_all(&ok).await;
                                }
                            }
                            MSG_CREATE_PERMISSION_REQ => {
                                let ok = finalize_stun_message(MSG_CREATE_PERMISSION_SUCCESS, &parsed.txn_id, Vec::new(), Some(&expected_auth));
                                let _ = writer.write_all(&ok).await;
                            }
                            MSG_REFRESH_REQ => {
                                let mut attrs = Vec::new();
                                push_stun_attr(&mut attrs, ATTR_LIFETIME, &600u32.to_be_bytes());
                                let ok = finalize_stun_message(MSG_REFRESH_SUCCESS, &parsed.txn_id, attrs, Some(&expected_auth));
                                let _ = writer.write_all(&ok).await;
                            }
                            MSG_SEND_INDICATION => {
                                if let (Some(peer), Some(data)) = (parsed.xor_peer_addr, parsed.data) {
                                    let _ = relay_sock.send_to(&data, peer).await;
                                }
                            }
                            _ => {}
                        }
                    }
                    Ok((n, peer)) = relay_sock.recv_from(&mut relay_buf) => {
                        let ind = build_data_indication(peer, &relay_buf[..n]);
                        if writer.write_all(&ind).await.is_err() {
                            break;
                        }
                    }
                }
            }
        });
        (addr, task)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn parses_rfc7065_turn_and_turns_urls() {
        let u1 =
            TurnServerConfig::parse_ice_url("turn:turn.example.com:3478?transport=udp", "u", "p")
                .unwrap();
        assert_eq!(u1.transport, TurnTransport::Udp);
        assert_eq!(u1.host, "turn.example.com");
        assert_eq!(u1.port, 3478);

        let u2 =
            TurnServerConfig::parse_ice_url("turn:turn.example.com:3478?transport=tcp", "u", "p")
                .unwrap();
        assert_eq!(u2.transport, TurnTransport::Tcp);

        let u3 =
            TurnServerConfig::parse_ice_url("turns:turn.example.com:443?transport=tcp", "u", "p")
                .unwrap();
        assert_eq!(u3.transport, TurnTransport::Tls);
        assert_eq!(u3.port, 443);

        assert!(TurnServerConfig::parse_ice_url("stun:stun.example.com:3478", "", "").is_none());
    }

    #[tokio::test]
    async fn turn_udp_and_tcp_relays_authenticate_and_forward_bidirectional_packets() {
        for transport in [TurnTransport::Udp, TurnTransport::Tcp] {
            let (turn_addr, srv_task) = match transport {
                TurnTransport::Udp => mock_turn::start_mock_turn_udp("alice", "s3cr3t").await,
                TurnTransport::Tcp => mock_turn::start_mock_turn_tcp("alice", "s3cr3t").await,
                TurnTransport::Tls => unreachable!(),
            };
            let cfg = TurnServerConfig {
                transport,
                host: "127.0.0.1".into(),
                port: turn_addr.port(),
                username: "alice".into(),
                credential: "s3cr3t".into(),
            };
            let mut alloc = TurnAllocation::allocate(&cfg)
                .await
                .expect("TURN allocate must succeed with 401 digest auth");
            assert_eq!(alloc.transport(), transport);

            // External UDP peer sends/receives strictly via the TURN relayed address
            let peer = UdpSocket::bind("127.0.0.1:0").await.unwrap();
            let peer_addr = peer.local_addr().unwrap();

            alloc.send_to_peer(peer_addr, b"hello-via-turn".to_vec());
            let mut buf = [0u8; 64];
            let (n, from) = tokio::time::timeout(Duration::from_secs(2), peer.recv_from(&mut buf))
                .await
                .expect("peer should receive relayed packet")
                .unwrap();
            assert_eq!(&buf[..n], b"hello-via-turn");
            assert_eq!(from, alloc.relayed_addr());

            // Peer replies back to the relayed address -> arrives via TURN Data Indication!
            peer.send_to(b"reply-via-turn", alloc.relayed_addr())
                .await
                .unwrap();
            let (rx_peer, rx_data) =
                tokio::time::timeout(Duration::from_secs(2), alloc.rx_from_relay.recv())
                    .await
                    .expect("client should receive Data Indication")
                    .unwrap();
            assert_eq!(rx_peer, peer_addr);
            assert_eq!(&rx_data, b"reply-via-turn");

            alloc.stop();
            srv_task.abort();
        }
    }
}
