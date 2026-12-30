//! Pure-Rust RFC 5766 / RFC 8656 TURN client supporting **TURN-UDP**, **TURN-TCP**, and
//! **TURN-TLS (`turns:` over TCP 443 / 5349)** for corporate firewalls and symmetric NATs.
//!
//! Allocates a relayed UDP transport address on the TURN server using long-term credentials
//! (`REALM` + `NONCE` + `MD5(user:realm:pass)` + `HMAC-SHA1` `MESSAGE-INTEGRITY`), maintains
//! allocation lifetimes via periodic `Refresh`, automatically creates per-peer permissions
//! (`CreatePermission`), and relays `str0m` DTLS-SRTP/ICE packets via `Send`/`Data` Indications.
//!
//! > **Do not confuse with `crates/conflux-sfb/src/turn.rs`:** this module implements standard
//! > IETF RFC 5766/8656 TURN for WebRTC protocols (BBB, CMS, Jitsi, LiveKit, MatrixRTC). Skype for
//! > Business 2019 uses Microsoft's proprietary `[MS-TURN]` protocol (pseudo-TLS framing + MRAS
//! > token auth + `MS-VERSION`), which lives separately in `conflux-sfb::turn`.

#[doc(hidden)]
pub mod mock_turn;
mod protocol;
#[cfg(test)]
mod tests;

pub(crate) use protocol::gen_txn_id;
use protocol::*;

use crate::error::{MediaError, Result};
use hmac::{Hmac, Mac};
use md5::{Digest as _, Md5};
use sha1::Sha1;
use std::collections::HashMap;
use std::net::{IpAddr, Ipv4Addr, Ipv6Addr, SocketAddr};
use std::sync::Arc;
use std::time::{Duration, Instant};
use tokio::io::{AsyncRead, AsyncReadExt, AsyncWrite, AsyncWriteExt};
use tokio::net::UdpSocket;
use tokio::sync::mpsc;
use tracing::{debug, info, warn};

type HmacSha1 = Hmac<Sha1>;

const STUN_MAGIC_COOKIE: u32 = 0x2112_A442;

// STUN / TURN Message Types (RFC 5389 / RFC 5766)
const MSG_ALLOCATE_REQ: u16 = 0x0003;
const MSG_ALLOCATE_SUCCESS: u16 = 0x0103;
const MSG_ALLOCATE_ERROR: u16 = 0x0113;
const MSG_REFRESH_REQ: u16 = 0x0004;
const MSG_REFRESH_ERROR: u16 = 0x0114;
const MSG_CREATE_PERMISSION_REQ: u16 = 0x0008;
const MSG_CREATE_PERMISSION_ERROR: u16 = 0x0118;
const MSG_SEND_INDICATION: u16 = 0x0016;
const MSG_DATA_INDICATION: u16 = 0x0017;

// STUN / TURN Attribute Types
const ATTR_USERNAME: u16 = 0x0006;
const ATTR_MESSAGE_INTEGRITY: u16 = 0x0008;
const ATTR_ERROR_CODE: u16 = 0x0009;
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
#[derive(Clone, PartialEq, Eq)]
pub struct TurnServerConfig {
    pub transport: TurnTransport,
    pub host: String,
    pub port: u16,
    pub username: String,
    pub credential: String,
}

impl std::fmt::Debug for TurnServerConfig {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("TurnServerConfig")
            .field("transport", &self.transport)
            .field("host", &self.host)
            .field("port", &self.port)
            .field("username", &self.username)
            .field(
                "credential",
                &if self.credential.is_empty() {
                    ""
                } else {
                    "[REDACTED]"
                },
            )
            .finish()
    }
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
        let (host, port) = if let Some(after_open) = host_port.strip_prefix('[') {
            let (h, after_close) = after_open.split_once(']')?;
            let p = if after_close.is_empty() {
                default_port
            } else {
                after_close.strip_prefix(':')?.parse::<u16>().ok()?
            };
            (h.to_string(), p)
        } else if host_port.contains(']') || host_port.contains('[') {
            return None;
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

struct AbortOnDrop(tokio::task::JoinHandle<()>);

impl Drop for AbortOnDrop {
    fn drop(&mut self) {
        self.0.abort();
    }
}

/// Active TURN allocation bridging `str0m` UDP packets through a TURN-UDP, TURN-TCP, or TURN-TLS relay.
pub struct TurnAllocation {
    relayed_addr: SocketAddr,
    mapped_addr: Option<SocketAddr>,
    transport: TurnTransport,
    tx_to_relay: mpsc::Sender<(SocketAddr, Vec<u8>)>,
    pub rx_from_relay: mpsc::Receiver<(SocketAddr, Vec<u8>)>,
    shutdown_tx: tokio::sync::watch::Sender<bool>,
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
        if self.tx_to_relay.try_send((peer, payload)).is_err() {
            static DROPS: std::sync::atomic::AtomicU64 = std::sync::atomic::AtomicU64::new(0);
            let n = DROPS.fetch_add(1, std::sync::atomic::Ordering::Relaxed) + 1;
            if n == 1 || n.is_multiple_of(100) {
                warn!(
                    drops = n,
                    "TURN tx_to_relay queue full; dropped outbound packet"
                );
            }
        }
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
        match cfg.transport {
            TurnTransport::Udp => {
                let mut addrs: Vec<SocketAddr> =
                    tokio::net::lookup_host((cfg.host.as_str(), cfg.port))
                        .await
                        .map_err(|e| {
                            MediaError::Pipeline(format!(
                                "TURN DNS lookup '{}:{}' failed: {e}",
                                cfg.host, cfg.port
                            ))
                        })?
                        .collect();
                if addrs.is_empty() {
                    return Err(MediaError::Pipeline(format!(
                        "TURN host '{}:{}' resolved to no socket addresses",
                        cfg.host, cfg.port
                    )));
                }
                let has_local_v4 = conflux_common::discover_primary_ipv4().is_some();
                addrs.sort_by_key(|a| {
                    if has_local_v4 {
                        usize::from(a.is_ipv6())
                    } else {
                        usize::from(a.is_ipv4())
                    }
                });
                let mut last_err = None;
                for server_addr in addrs {
                    match Self::allocate_udp(cfg, server_addr).await {
                        Ok(alloc) => return Ok(alloc),
                        Err(e) => {
                            debug!(
                                %server_addr,
                                error = %e,
                                "TURN-UDP attempt failed; trying next resolved address"
                            );
                            last_err = Some(e);
                        }
                    }
                }
                Err(last_err.unwrap_or_else(|| {
                    MediaError::Pipeline(format!(
                        "TURN host '{}:{}' had no reachable UDP addresses",
                        cfg.host, cfg.port
                    ))
                }))
            }
            TurnTransport::Tcp => {
                let stream = conflux_common::proxy::connect_tcp_with_proxy(
                    "turn",
                    &cfg.host,
                    cfg.port,
                    conflux_common::proxy::DEFAULT_CONNECT_TIMEOUT,
                )
                .await
                .map_err(|e| {
                    MediaError::Pipeline(format!(
                        "TURN-TCP connect {}:{} failed: {e}",
                        cfg.host, cfg.port
                    ))
                })?;
                Self::allocate_stream(cfg, TurnTransport::Tcp, stream).await
            }
            TurnTransport::Tls => {
                let tcp = conflux_common::proxy::connect_tcp_with_proxy(
                    "turns",
                    &cfg.host,
                    cfg.port,
                    conflux_common::proxy::DEFAULT_CONNECT_TIMEOUT,
                )
                .await
                .map_err(|e| {
                    MediaError::Pipeline(format!(
                        "TURN-TLS connect {}:{} failed: {e}",
                        cfg.host, cfg.port
                    ))
                })?;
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
        let bind = match server_addr {
            SocketAddr::V4(v4) if v4.ip().is_loopback() => "127.0.0.1:0",
            SocketAddr::V4(_) => "0.0.0.0:0",
            SocketAddr::V6(v6) if v6.ip().is_loopback() => "[::1]:0",
            SocketAddr::V6(_) => "[::]:0",
        };
        let sock = UdpSocket::bind(bind)
            .await
            .map_err(|e| MediaError::Pipeline(format!("TURN-UDP bind failed: {e}")))?;
        crate::webrtc::enlarge_udp_socket_buffers(&sock);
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

        let (mut auth, alloc_res) = if parsed1.msg_type == MSG_ALLOCATE_SUCCESS {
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

        let (tx_to_relay, mut out_rx) = mpsc::channel::<(SocketAddr, Vec<u8>)>(1024);
        let (in_tx, rx_from_relay) = mpsc::channel::<(SocketAddr, Vec<u8>)>(256);
        let (shutdown_tx, mut shutdown_rx) = tokio::sync::watch::channel(false);
        let password_owned = cfg.credential.clone();

        let task = tokio::spawn(async move {
            let mut rx_buf = vec![0u8; 2048];
            let mut permitted_ips: HashMap<IpAddr, (SocketAddr, Instant)> = HashMap::new();
            let mut txn_seq = 10u64;
            let refresh_every = Duration::from_secs((lifetime / 2).clamp(30, 300) as u64);
            let mut refresh_tick = tokio::time::interval(refresh_every);
            refresh_tick.set_missed_tick_behavior(tokio::time::MissedTickBehavior::Delay);
            refresh_tick.tick().await;

            loop {
                tokio::select! {
                    biased;
                    _ = shutdown_rx.changed() => {
                        if *shutdown_rx.borrow() {
                            txn_seq += 1;
                            let txn = gen_txn_id(txn_seq);
                            let bye = build_refresh_request(&txn, 0, auth.as_ref());
                            let _ = tokio::time::timeout(
                                Duration::from_millis(500),
                                sock.send(&bye),
                            )
                            .await;
                            break;
                        }
                    }
                    _ = refresh_tick.tick() => {
                        permitted_ips.retain(|_, (_, t)| t.elapsed() < Duration::from_secs(300));
                        txn_seq += 1;
                        let txn = gen_txn_id(txn_seq);
                        let msg = build_refresh_request(&txn, lifetime, auth.as_ref());
                        let _ = sock.send(&msg).await;
                    }
                    maybe_out = out_rx.recv() => {
                        let Some((peer, payload)) = maybe_out else {
                            txn_seq += 1;
                            let txn = gen_txn_id(txn_seq);
                            let bye = build_refresh_request(&txn, 0, auth.as_ref());
                            let _ = tokio::time::timeout(
                                Duration::from_millis(500),
                                sock.send(&bye),
                            )
                            .await;
                            break;
                        };
                        if permitted_ips.len() > 64 {
                            permitted_ips
                                .retain(|_, (_, t)| t.elapsed() < Duration::from_secs(300));
                        }
                        let needs_perm = permitted_ips
                            .get(&peer.ip())
                            .is_none_or(|(_, t)| t.elapsed() >= Duration::from_secs(240));
                        if needs_perm {
                            txn_seq += 1;
                            let txn = gen_txn_id(txn_seq);
                            let perm = build_create_permission_request(&txn, peer, auth.as_ref());
                            let _ = sock.send(&perm).await;
                            // Briefly await CreatePermission response (up to 40 ms) so UDP reordering
                            // cannot deliver the first DTLS ClientHello before permission is installed.
                            if let Ok(Ok(n)) = tokio::time::timeout(
                                Duration::from_millis(40),
                                sock.recv(&mut rx_buf),
                            )
                            .await
                                && n >= 20
                                && let Ok(parsed) = parse_stun_message(&rx_buf[..n])
                            {
                                if parsed.msg_type == MSG_DATA_INDICATION
                                    && let (Some(p), Some(data)) =
                                        (parsed.xor_peer_addr, parsed.data)
                                {
                                    let _ = in_tx.try_send((p, data));
                                } else if parsed.error_code == Some(438)
                                    && let (Some(new_nonce), Some(a)) =
                                        (parsed.nonce, auth.as_mut())
                                {
                                    a.rotate_nonce(parsed.realm, new_nonce, &password_owned);
                                    txn_seq += 1;
                                    let retry_txn = gen_txn_id(txn_seq);
                                    let retry_perm = build_create_permission_request(
                                        &retry_txn,
                                        peer,
                                        Some(a),
                                    );
                                    let _ = sock.send(&retry_perm).await;
                                }
                            }
                            permitted_ips.insert(peer.ip(), (peer, Instant::now()));
                        }
                        txn_seq += 1;
                        let txn = gen_txn_id(txn_seq);
                        let ind = build_send_indication(&txn, peer, &payload);
                        let _ = sock.send(&ind).await;
                    }
                    recv_res = sock.recv(&mut rx_buf) => {
                        match recv_res {
                            Ok(n) if n >= 20 => {
                                if let Ok(parsed) = parse_stun_message(&rx_buf[..n]) {
                                    if parsed.msg_type == MSG_DATA_INDICATION
                                        && let (Some(peer), Some(data)) =
                                            (parsed.xor_peer_addr, parsed.data)
                                    {
                                        let _ = in_tx.try_send((peer, data));
                                    } else if (parsed.msg_type == MSG_REFRESH_ERROR
                                        || parsed.msg_type == MSG_CREATE_PERMISSION_ERROR)
                                        && parsed.error_code == Some(438)
                                        && let (Some(new_nonce), Some(a)) =
                                            (parsed.nonce, auth.as_mut())
                                        && new_nonce != a.nonce
                                    {
                                        debug!("TURN-UDP received 438 Stale Nonce; rotating nonce and refreshing");
                                        a.rotate_nonce(parsed.realm, new_nonce, &password_owned);
                                        txn_seq += 1;
                                        let r_txn = gen_txn_id(txn_seq);
                                        let r_msg = build_refresh_request(&r_txn, lifetime, Some(a));
                                        let _ = sock.send(&r_msg).await;
                                        for &(p_addr, _) in permitted_ips.values() {
                                            txn_seq += 1;
                                            let p_txn = gen_txn_id(txn_seq);
                                            let p_msg = build_create_permission_request(&p_txn, p_addr, Some(a));
                                            let _ = sock.send(&p_msg).await;
                                        }
                                    }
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
            shutdown_tx,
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

        let (mut auth, alloc_res) = if parsed1.msg_type == MSG_ALLOCATE_SUCCESS {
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

        let (tx_to_relay, mut out_rx) = mpsc::channel::<(SocketAddr, Vec<u8>)>(1024);
        let (in_tx, rx_from_relay) = mpsc::channel::<(SocketAddr, Vec<u8>)>(256);
        let (shutdown_tx, mut shutdown_rx) = tokio::sync::watch::channel(false);
        let (stale_nonce_tx, mut stale_nonce_rx) = mpsc::channel::<(Option<String>, String)>(8);
        let password_owned = cfg.credential.clone();

        let (mut reader, mut writer) = tokio::io::split(stream);
        let task = tokio::spawn(async move {
            let mut permitted_ips: HashMap<IpAddr, (SocketAddr, Instant)> = HashMap::new();
            let mut txn_seq = 10u64;
            let refresh_every = Duration::from_secs((lifetime / 2).clamp(30, 300) as u64);
            let mut refresh_tick = tokio::time::interval(refresh_every);
            refresh_tick.set_missed_tick_behavior(tokio::time::MissedTickBehavior::Delay);
            refresh_tick.tick().await;

            // Wrap `read_task` in `AbortOnDrop` so even if `self.task` is aborted externally,
            // `read_task` and its `ReadHalf<S>` socket are immediately aborted and closed (`C4`).
            let _read_guard = AbortOnDrop(tokio::spawn(async move {
                while let Ok(frame) = read_turn_stream_frame(&mut reader).await {
                    if frame.len() >= 20
                        && let Ok(parsed) = parse_stun_message(&frame)
                    {
                        if parsed.msg_type == MSG_DATA_INDICATION
                            && let (Some(peer), Some(data)) = (parsed.xor_peer_addr, parsed.data)
                        {
                            let _ = in_tx.try_send((peer, data));
                        } else if (parsed.msg_type == MSG_REFRESH_ERROR
                            || parsed.msg_type == MSG_CREATE_PERMISSION_ERROR)
                            && parsed.error_code == Some(438)
                            && let Some(new_nonce) = parsed.nonce
                        {
                            let _ = stale_nonce_tx.try_send((parsed.realm, new_nonce));
                        }
                    }
                }
            }));

            'relay: loop {
                tokio::select! {
                    biased;
                    _ = shutdown_rx.changed() => {
                        if *shutdown_rx.borrow() {
                            txn_seq += 1;
                            let txn = gen_txn_id(txn_seq);
                            let bye = build_refresh_request(&txn, 0, auth.as_ref());
                            let _ = tokio::time::timeout(Duration::from_millis(500), async {
                                let _ = writer.write_all(&bye).await;
                                let _ = writer.shutdown().await;
                            })
                            .await;
                            break 'relay;
                        }
                    }
                    maybe_nonce = stale_nonce_rx.recv() => {
                        let Some((new_realm, new_nonce)) = maybe_nonce else {
                            // Stream reader hit TCP/TLS EOF — exit promptly instead of waiting 300 s.
                            break 'relay;
                        };
                        if let Some(a) = auth.as_mut()
                            && new_nonce != a.nonce
                        {
                            debug!("TURN stream received 438 Stale Nonce; rotating nonce and refreshing");
                            a.rotate_nonce(new_realm, new_nonce, &password_owned);
                            txn_seq += 1;
                            let r_txn = gen_txn_id(txn_seq);
                            let r_msg = build_refresh_request(&r_txn, lifetime, Some(a));
                            if writer.write_all(&r_msg).await.is_err() {
                                break 'relay;
                            }
                            for &(p_addr, _) in permitted_ips.values() {
                                txn_seq += 1;
                                let p_txn = gen_txn_id(txn_seq);
                                let p_msg = build_create_permission_request(&p_txn, p_addr, Some(a));
                                if writer.write_all(&p_msg).await.is_err() {
                                    break 'relay;
                                }
                            }
                        }
                    }
                    _ = refresh_tick.tick() => {
                        permitted_ips.retain(|_, (_, t)| t.elapsed() < Duration::from_secs(300));
                        txn_seq += 1;
                        let txn = gen_txn_id(txn_seq);
                        let msg = build_refresh_request(&txn, lifetime, auth.as_ref());
                        if writer.write_all(&msg).await.is_err() {
                            break 'relay;
                        }
                    }
                    maybe_out = out_rx.recv() => {
                        let Some((peer, payload)) = maybe_out else {
                            txn_seq += 1;
                            let txn = gen_txn_id(txn_seq);
                            let bye = build_refresh_request(&txn, 0, auth.as_ref());
                            let _ = tokio::time::timeout(Duration::from_millis(500), async {
                                let _ = writer.write_all(&bye).await;
                                let _ = writer.shutdown().await;
                            })
                            .await;
                            break;
                        };
                        if permitted_ips.len() > 64 {
                            permitted_ips
                                .retain(|_, (_, t)| t.elapsed() < Duration::from_secs(300));
                        }
                        let needs_perm = permitted_ips
                            .get(&peer.ip())
                            .is_none_or(|(_, t)| t.elapsed() >= Duration::from_secs(240));
                        if needs_perm {
                            txn_seq += 1;
                            let txn = gen_txn_id(txn_seq);
                            let perm = build_create_permission_request(&txn, peer, auth.as_ref());
                            if writer.write_all(&perm).await.is_err() {
                                break;
                            }
                            permitted_ips.insert(peer.ip(), (peer, Instant::now()));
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
        });

        Ok(Self {
            relayed_addr,
            mapped_addr,
            transport,
            tx_to_relay,
            rx_from_relay,
            shutdown_tx,
            task,
        })
    }

    pub fn stop(&self) {
        let _ = self.shutdown_tx.send(true);
    }
}

impl Drop for TurnAllocation {
    fn drop(&mut self) {
        // Trigger graceful RFC 5766 Refresh(LIFETIME=0) + stream shutdown; enforce a hard
        // 650 ms ceiling so a half-open TCP/TLS socket can never keep the task alive.
        if self.shutdown_tx.send(true).is_err() {
            self.task.abort();
            return;
        }
        if let Ok(handle) = tokio::runtime::Handle::try_current() {
            let abort_handle = self.task.abort_handle();
            handle.spawn(async move {
                tokio::time::sleep(Duration::from_millis(650)).await;
                abort_handle.abort();
            });
        } else {
            self.task.abort();
        }
    }
}
