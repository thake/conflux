//! Microsoft `[MS-TURN]` (Skype for Business Server 2019 / Lync Edge MRAS) relay client.
//!
//! Implements Microsoft's proprietary TURN dialect (MRAS token credentials, `MS-VERSION`,
//! `MS-SEND`/`MS-DATA` indications, and pseudo-TLS TCP framing) required by SfB 2019 AVMCU.
//!
//! > **Do not confuse with `crates/conflux-media/src/turn.rs`:** standard IETF RFC 5766/8656
//! > WebRTC TURN (`turn:` / `turns:` for BBB, CMS, Jitsi, LiveKit, MatrixRTC) lives in
//! > `conflux-media::turn`.

mod tcp_bridge;
#[cfg(test)]
mod tests;

use tcp_bridge::*;
pub use tcp_bridge::{MsTurnTcpBridge, spawn_ms_turn_tcp_srtp_bridge, turn_long_term_key};

use crate::error::{Result, SfbError};
use crate::media_negotiation::{IceCandidate, MediaRelayAccessToken};
#[cfg(test)]
use crate::stun::{ATTR_ERROR_CODE, ATTR_FINGERPRINT};
use crate::stun::{
    ATTR_ICE_CONTROLLING, ATTR_MESSAGE_INTEGRITY, ATTR_MS_VERSION, ATTR_PRIORITY,
    ATTR_USE_CANDIDATE, ATTR_USERNAME, ATTR_XOR_MAPPED_ADDRESS, MSG_BINDING_REQUEST,
    MSG_BINDING_SUCCESS, STUN_MAGIC_COOKIE, decode_plain_address,
    decode_xor_address_with_cookie_and_tid, encode_xor_address_with_tid,
};
pub use crate::stun::{ParsedStunMessage, build_stun_message, parse_stun_message};
#[cfg(test)]
use crate::stun::{decode_xor_address, encode_xor_address};
use base64::Engine;
use base64::engine::general_purpose::STANDARD as B64;
use hmac::{Hmac, Mac};
use md5::{Digest as Md5Digest, Md5};
use rand::RngCore;
use sha1::Sha1;
use sha2::Sha256;
use std::net::SocketAddr;
use std::time::Duration;
use tokio::io::{AsyncReadExt, AsyncWriteExt};
use tokio::net::UdpSocket;
use tracing::{debug, info};

type HmacSha1 = Hmac<Sha1>;
type HmacSha256 = Hmac<Sha256>;

const MSG_ALLOCATE_REQUEST: u16 = 0x0003;
const MSG_MS_SEND_REQUEST: u16 = 0x0004;
const MSG_ALLOCATE_SUCCESS: u16 = 0x0103;
#[cfg_attr(not(test), allow(dead_code))]
const MSG_ALLOCATE_ERROR: u16 = 0x0113;
const MSG_CREATE_PERM_REQUEST: u16 = 0x0008;
const MSG_SEND_INDICATION: u16 = 0x0016;
const MSG_DATA_INDICATION: u16 = 0x0017;
const MSG_MS_DATA_INDICATION: u16 = 0x0115;

const ATTR_MAGIC_COOKIE: u16 = 0x000F;
const ATTR_DESTINATION_ADDRESS: u16 = 0x0011;
const ATTR_XOR_PEER_ADDRESS: u16 = 0x0012;
const ATTR_DATA: u16 = 0x0013;
const ATTR_REALM: u16 = 0x0014;
const ATTR_NONCE: u16 = 0x0015;
const ATTR_XOR_RELAYED_ADDRESS: u16 = 0x0016;
const ATTR_REQUESTED_TRANSPORT: u16 = 0x0019;
/// `[MS-TURN]` MS-SEQUENCE-NUMBER attribute (0x8050): 20-byte Connection ID + 4-byte sequence number.
const ATTR_MS_SEQUENCE_NUMBER: u16 = 0x8050;
/// `[MS-TURN]` LIFETIME attribute (0x000D).
const ATTR_LIFETIME: u16 = 0x000D;
/// `[MS-TURN]` BANDWIDTH attribute (0x0010).
const ATTR_BANDWIDTH: u16 = 0x0010;
/// `[MS-TURN]` MAGIC-COOKIE attribute value.
const MS_TURN_MAGIC_COOKIE: u32 = 0x72C6_4BC6;

/// `[MS-TURN]` section 2.2.1 Pseudo-TLS `ClientHello` record (TLS 1.0 + cipher `0x0018`).
fn build_pseudo_tls_client_hello() -> Vec<u8> {
    let mut random = [0u8; 32];
    rand::rng().fill_bytes(&mut random);
    let mut out = Vec::with_capacity(50);
    // TLS record header: Handshake (0x16), TLS 1.0 (0x03 0x01), length = 45 (0x00 0x2D)
    out.extend_from_slice(&[0x16, 0x03, 0x01, 0x00, 0x2D]);
    // Handshake header: ClientHello (0x01), length = 41 (0x00 0x00 0x29)
    out.extend_from_slice(&[0x01, 0x00, 0x00, 0x29]);
    // Client version TLS 1.0
    out.extend_from_slice(&[0x03, 0x01]);
    // 32 random bytes
    out.extend_from_slice(&random);
    // Session ID len = 0
    out.push(0x00);
    // Cipher suites len = 2, TLS_DH_anon_WITH_RC4_128_MD5 (0x0018) required by [MS-TURN] Edge
    out.extend_from_slice(&[0x00, 0x02, 0x00, 0x18]);
    // Compression methods len = 1, null (0x00)
    out.extend_from_slice(&[0x01, 0x00]);
    out
}

/// Transport used to reach the Skype for Business Edge MRAS TURN server.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum TurnTransport {
    Udp,
    PseudoTlsTcp,
}

/// Active MS-TURN allocation on a Skype for Business Edge relay (UDP or Pseudo-TLS TCP 443).
pub struct TurnAllocation {
    pub transport: TurnTransport,
    pub socket: Option<UdpSocket>,
    pub tcp_stream: Option<conflux_common::proxy::ProxyStream>,
    pub relay_server: SocketAddr,
    pub relayed_addr: SocketAddr,
    pub mapped_addr: Option<SocketAddr>,
    pub realm: String,
    pub realm_bytes: Vec<u8>,
    pub nonce: String,
    pub nonce_bytes: Vec<u8>,
    pub username: String,
    pub username_bytes: Vec<u8>,
    pub password: String,
    pub md5_key: [u8; 16],
    /// Whether `MS-VERSION >= 3` (HMAC-SHA256) was negotiated for long-term TURN auth.
    pub use_sha256: bool,
    /// 24-byte `[MS-TURN]` MS-SEQUENCE-NUMBER (`0x8050`) returned by `Allocate Success` (if any).
    pub ms_seq_num: Option<Vec<u8>>,
}

impl std::fmt::Debug for TurnAllocation {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("TurnAllocation")
            .field("transport", &self.transport)
            .field("relay_server", &self.relay_server)
            .field("relayed_addr", &self.relayed_addr)
            .field("mapped_addr", &self.mapped_addr)
            .field("realm", &self.realm)
            .field("username", &self.username)
            .field("password", &"[REDACTED]")
            .field("md5_key", &"[REDACTED]")
            .field("use_sha256", &self.use_sha256)
            .finish()
    }
}

impl TurnAllocation {
    /// Converts the allocated Edge relay address into an SDP `a=candidate:... typ relay` entry.
    pub fn to_relay_candidate(&self) -> IceCandidate {
        IceCandidate {
            foundation: "2".into(),
            component_id: 1,
            transport: match self.transport {
                TurnTransport::Udp => "UDP".into(),
                TurnTransport::PseudoTlsTcp => "TCP".into(),
            },
            priority: 16777215,
            ip: self.relayed_addr.ip().to_string(),
            port: self.relayed_addr.port(),
            cand_type: "relay".into(),
        }
    }

    /// Sends a `CreatePermission` request over UDP so the Edge relay accepts packets from `peer`.
    pub async fn create_permission(&self, peer: SocketAddr) -> Result<()> {
        let Some(sock) = &self.socket else {
            return Err(SfbError::MediaNegotiation(
                "CreatePermission requires an active UDP allocation socket".into(),
            ));
        };
        let mut tx_id = [0u8; 12];
        rand::rng().fill_bytes(&mut tx_id);
        let attrs = vec![
            (
                ATTR_XOR_PEER_ADDRESS,
                encode_xor_address_with_tid(peer, &tx_id),
            ),
            (ATTR_USERNAME, self.username.as_bytes().to_vec()),
            (ATTR_REALM, self.realm.as_bytes().to_vec()),
            (ATTR_NONCE, self.nonce.as_bytes().to_vec()),
        ];
        let key = turn_long_term_key(&self.username, &self.realm, &self.password);
        let pkt = build_stun_message(
            MSG_CREATE_PERM_REQUEST,
            tx_id,
            &attrs,
            Some((&key, self.use_sha256)),
        );
        sock.send_to(&pkt, self.relay_server).await.map_err(|e| {
            SfbError::MediaNegotiation(format!("TURN CreatePermission send failed: {e}"))
        })?;
        Ok(())
    }

    /// Wraps an outbound SRTP/RTP payload in a TURN `Send Indication` toward `peer`.
    pub async fn send_relayed(&self, peer: SocketAddr, payload: &[u8]) -> Result<()> {
        let Some(sock) = &self.socket else {
            return Err(SfbError::MediaNegotiation(
                "send_relayed requires an active UDP allocation socket".into(),
            ));
        };
        let mut tx_id = [0u8; 12];
        rand::rng().fill_bytes(&mut tx_id);
        let attrs = vec![
            (
                ATTR_XOR_PEER_ADDRESS,
                encode_xor_address_with_tid(peer, &tx_id),
            ),
            (ATTR_DATA, payload.to_vec()),
        ];
        let pkt = build_stun_message(MSG_SEND_INDICATION, tx_id, &attrs, None);
        sock.send_to(&pkt, self.relay_server)
            .await
            .map_err(|e| SfbError::MediaNegotiation(format!("TURN SendIndication failed: {e}")))?;
        Ok(())
    }

    /// Unwraps an inbound TURN `Data Indication` into `(peer_addr, srtp_payload)`.
    pub fn parse_data_indication(packet: &[u8]) -> Option<(SocketAddr, Vec<u8>)> {
        let parsed = parse_stun_message(packet)?;
        if parsed.msg_type != MSG_DATA_INDICATION {
            return None;
        }
        let peer = parsed
            .attrs
            .iter()
            .find(|(t, _)| *t == ATTR_XOR_PEER_ADDRESS)
            .and_then(|(_, v)| {
                decode_xor_address_with_cookie_and_tid(v, STUN_MAGIC_COOKIE, &parsed.tx_id)
            })?;
        let data = parsed
            .attrs
            .iter()
            .find(|(t, _)| *t == ATTR_DATA)
            .map(|(_, v)| v.clone())?;
        Some((peer, data))
    }
}

/// Handle to a local UDP ↔ TURN relay bridge so GStreamer `udpsrc`/`udpsink` can stream
/// SDES-SRTP transparently through an Edge TURN allocation.
pub struct TurnUdpBridge {
    pub local_gst_addr: SocketAddr,
    task: tokio::task::JoinHandle<()>,
}

impl TurnUdpBridge {
    pub fn stop(self) {
        drop(self);
    }
}

impl Drop for TurnUdpBridge {
    fn drop(&mut self) {
        self.task.abort();
    }
}

/// Spawns a local loopback UDP bridge (`127.0.0.1:<ephemeral>`) forwarding outbound packets
/// from GStreamer into TURN `Send Indications` and inbound TURN `Data Indications` back to `gst_rx_addr`.
pub async fn spawn_turn_udp_bridge(
    alloc: TurnAllocation,
    peer_addr: SocketAddr,
    gst_rx_addr: SocketAddr,
) -> Result<TurnUdpBridge> {
    let local_sock = UdpSocket::bind("127.0.0.1:0")
        .await
        .map_err(|e| SfbError::MediaNegotiation(format!("local bridge UDP bind failed: {e}")))?;
    let local_gst_addr = local_sock
        .local_addr()
        .map_err(|e| SfbError::MediaNegotiation(e.to_string()))?;

    let turn_sock = alloc.socket.ok_or_else(|| {
        SfbError::MediaNegotiation("bridge currently requires UDP TURN socket".into())
    })?;
    let relay_server = alloc.relay_server;

    let task = tokio::spawn(async move {
        let mut from_gst = [0u8; 2048];
        let mut from_turn = [0u8; 2048];
        loop {
            tokio::select! {
                res = local_sock.recv_from(&mut from_gst) => {
                    if let Ok((n, _)) = res {
                        let mut tx_id = [0u8; 12];
                        rand::rng().fill_bytes(&mut tx_id);
                        let attrs = vec![
                            (
                                ATTR_XOR_PEER_ADDRESS,
                                encode_xor_address_with_tid(peer_addr, &tx_id),
                            ),
                            (ATTR_DATA, from_gst[..n].to_vec()),
                        ];
                        let pkt = build_stun_message(MSG_SEND_INDICATION, tx_id, &attrs, None);
                        let _ = turn_sock.send_to(&pkt, relay_server).await;
                    }
                }
                res = turn_sock.recv_from(&mut from_turn) => {
                    if let Ok((n, _)) = res
                        && let Some((_, payload)) = TurnAllocation::parse_data_indication(&from_turn[..n]) {
                            let _ = local_sock.send_to(&payload, gst_rx_addr).await;
                        }
                }
            }
        }
    });

    Ok(TurnUdpBridge {
        local_gst_addr,
        task,
    })
}

/// Allocates a relay port on the first reachable Internet/Intranet MRAS TURN server
/// using the credentials returned by UCWA `mediaRelayAccessToken`.
///
/// For each relay, tries **UDP 3478** first and falls back to **`[MS-TURN]` Pseudo-TLS TCP 443**.
pub async fn allocate_mras_turn(mras: &MediaRelayAccessToken) -> Result<TurnAllocation> {
    let mut ordered = mras.relays.clone();
    ordered.sort_by_key(|r| {
        if r.location
            .as_deref()
            .map(|l| l.eq_ignore_ascii_case("Internet"))
            .unwrap_or(false)
        {
            0
        } else {
            1
        }
    });

    let format_host_port = |host: &str, port: u16| -> String {
        let trimmed = host.trim().trim_matches(['[', ']']);
        if trimmed.contains(':') {
            format!("[{trimmed}]:{port}")
        } else {
            format!("{trimmed}:{port}")
        }
    };

    let mut errors = Vec::new();
    for relay in ordered {
        let udp_port = relay.udp_port.unwrap_or(3478);
        let udp_target = format_host_port(&relay.host_name, udp_port);
        match allocate_turn_udp(&udp_target, &mras.username, &mras.password).await {
            Ok(alloc) => return Ok(alloc),
            Err(e) => {
                debug!(%udp_target, error = %e, "MRAS TURN UDP failed");
                errors.push(format!("UDP {udp_target}: {e}"));
            }
        }

        let tcp_port = relay.tcp_port.unwrap_or(443);
        let tcp_target = format_host_port(&relay.host_name, tcp_port);
        match allocate_turn_pseudo_tls(&tcp_target, &mras.username, &mras.password).await {
            Ok(alloc) => return Ok(alloc),
            Err(e) => {
                debug!(%tcp_target, error = %e, "MRAS TURN Pseudo-TLS TCP failed");
                errors.push(format!("Pseudo-TLS {tcp_target}: {e}"));
            }
        }
    }

    Err(SfbError::MediaNegotiation(format!(
        "all MRAS TURN allocations failed: {}",
        errors.join(" | ")
    )))
}

/// Performs RFC 5766 / `[MS-TURN]` two-step UDP Allocate, trying all resolved IPv4/IPv6
/// endpoints so dual-stack DNS records work on both IPv4-only and IPv6-only networks.
pub async fn allocate_turn_udp(
    server_host_port: &str,
    username: &str,
    password: &str,
) -> Result<TurnAllocation> {
    let mut addrs: Vec<SocketAddr> = tokio::net::lookup_host(server_host_port)
        .await
        .map_err(|e| {
            SfbError::MediaNegotiation(format!("DNS lookup {server_host_port} failed: {e}"))
        })?
        .collect();
    if addrs.is_empty() {
        return Err(SfbError::MediaNegotiation(format!(
            "no IP address for TURN server {server_host_port}"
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
        match allocate_turn_udp_addr(server_addr, username, password).await {
            Ok(alloc) => return Ok(alloc),
            Err(e) => {
                debug!(%server_addr, error = %e, "TURN UDP attempt failed; trying next address");
                last_err = Some(e);
            }
        }
    }
    Err(last_err.unwrap_or_else(|| {
        SfbError::MediaNegotiation(format!(
            "no reachable IP for TURN server {server_host_port}"
        ))
    }))
}

async fn allocate_turn_udp_addr(
    server_addr: SocketAddr,
    username: &str,
    password: &str,
) -> Result<TurnAllocation> {
    let bind_addr = if server_addr.is_ipv6() {
        "[::]:0"
    } else {
        "0.0.0.0:0"
    };
    let socket = UdpSocket::bind(bind_addr)
        .await
        .map_err(|e| SfbError::MediaNegotiation(format!("UDP bind failed: {e}")))?;

    let mut tx1 = [0u8; 12];
    rand::rng().fill_bytes(&mut tx1);
    let init_attrs = vec![
        (ATTR_REQUESTED_TRANSPORT, vec![17, 0, 0, 0]),
        (ATTR_MS_VERSION, 2u32.to_be_bytes().to_vec()),
    ];
    let req1 = build_stun_message(MSG_ALLOCATE_REQUEST, tx1, &init_attrs, None);
    socket
        .send_to(&req1, server_addr)
        .await
        .map_err(|e| SfbError::MediaNegotiation(format!("TURN send failed: {e}")))?;

    let mut buf = [0u8; 2048];
    let resp1 = {
        let deadline = tokio::time::Instant::now() + Duration::from_secs(2);
        loop {
            let rem = deadline.saturating_duration_since(tokio::time::Instant::now());
            if rem.is_zero() {
                return Err(SfbError::MediaNegotiation(format!(
                    "TURN UDP timeout from {server_addr}"
                )));
            }
            let (n, src) = tokio::time::timeout(rem, socket.recv_from(&mut buf))
                .await
                .map_err(|_| {
                    SfbError::MediaNegotiation(format!("TURN UDP timeout from {server_addr}"))
                })?
                .map_err(|e| SfbError::MediaNegotiation(format!("TURN recv failed: {e}")))?;
            if src != server_addr {
                continue;
            }
            if let Some(parsed) = parse_stun_message(&buf[..n])
                && parsed.tx_id == tx1
            {
                break parsed;
            }
        }
    };

    if resp1.msg_type == MSG_ALLOCATE_SUCCESS {
        let relayed = extract_relayed_addr(&resp1)?;
        let mapped = extract_mapped_addr(&resp1);
        return Ok(TurnAllocation {
            transport: TurnTransport::Udp,
            socket: Some(socket),
            tcp_stream: None,
            relay_server: server_addr,
            relayed_addr: relayed,
            mapped_addr: mapped,
            realm: String::new(),
            realm_bytes: Vec::new(),
            nonce: String::new(),
            nonce_bytes: Vec::new(),
            username: username.to_string(),
            username_bytes: username.as_bytes().to_vec(),
            password: password.to_string(),
            md5_key: [0u8; 16],
            use_sha256: false,
            ms_seq_num: None,
        });
    }

    let realm = resp1
        .attr_string(ATTR_REALM)
        .unwrap_or_else(|| "communicationsserver".into());
    let nonce = resp1.attr_string(ATTR_NONCE).unwrap_or_default();
    let use_sha256 = resp1.ms_version().unwrap_or(2) >= 3;

    let mut tx2 = [0u8; 12];
    rand::rng().fill_bytes(&mut tx2);
    let auth_attrs = vec![
        (ATTR_REQUESTED_TRANSPORT, vec![17, 0, 0, 0]),
        (ATTR_MS_VERSION, 2u32.to_be_bytes().to_vec()),
        (ATTR_USERNAME, username.as_bytes().to_vec()),
        (ATTR_REALM, realm.as_bytes().to_vec()),
        (ATTR_NONCE, nonce.as_bytes().to_vec()),
    ];
    let key = turn_long_term_key(username, &realm, password);
    let req2 = build_stun_message(
        MSG_ALLOCATE_REQUEST,
        tx2,
        &auth_attrs,
        Some((&key, use_sha256)),
    );
    socket
        .send_to(&req2, server_addr)
        .await
        .map_err(|e| SfbError::MediaNegotiation(format!("TURN auth send failed: {e}")))?;

    let resp2 = {
        let deadline = tokio::time::Instant::now() + Duration::from_secs(2);
        loop {
            let rem = deadline.saturating_duration_since(tokio::time::Instant::now());
            if rem.is_zero() {
                return Err(SfbError::MediaNegotiation(format!(
                    "TURN auth timeout from {server_addr}"
                )));
            }
            let (n2, src2) = tokio::time::timeout(rem, socket.recv_from(&mut buf))
                .await
                .map_err(|_| {
                    SfbError::MediaNegotiation(format!("TURN auth timeout from {server_addr}"))
                })?
                .map_err(|e| SfbError::MediaNegotiation(format!("TURN auth recv failed: {e}")))?;
            if src2 != server_addr {
                continue;
            }
            if let Some(parsed) = parse_stun_message(&buf[..n2])
                && parsed.tx_id == tx2
            {
                if parsed.msg_type == MSG_ALLOCATE_SUCCESS
                    && !crate::stun::verify_stun_integrity(&buf[..n2], &key, use_sha256)
                {
                    tracing::warn!(%server_addr, "Ignoring unauthenticated TURN UDP Allocate Success");
                    continue;
                }
                break parsed;
            }
        }
    };

    if resp2.msg_type != MSG_ALLOCATE_SUCCESS {
        let err_code = resp2.error_code();
        return Err(SfbError::MediaNegotiation(format!(
            "TURN Allocate rejected by {server_addr} (type=0x{:04x}, error={err_code:?})",
            resp2.msg_type
        )));
    }

    let relayed_addr = extract_relayed_addr(&resp2)?;
    let mapped_addr = extract_mapped_addr(&resp2);
    info!(%server_addr, %relayed_addr, ?mapped_addr, "MS-TURN UDP relay allocated");

    Ok(TurnAllocation {
        transport: TurnTransport::Udp,
        socket: Some(socket),
        tcp_stream: None,
        relay_server: server_addr,
        relayed_addr,
        mapped_addr,
        realm: realm.clone(),
        realm_bytes: realm.into_bytes(),
        nonce: nonce.clone(),
        nonce_bytes: nonce.into_bytes(),
        username: username.to_string(),
        username_bytes: username.as_bytes().to_vec(),
        password: password.to_string(),
        md5_key: key,
        use_sha256,
        ms_seq_num: None,
    })
}

/// Performs `[MS-TURN]` Allocate over **Pseudo-TLS TCP 443** (Microsoft's firewall-traversal
/// TLS 1.0 `0x0018` preamble followed by 4-byte `[0x02, 0x00, len_hi, len_lo]` framed `[MS-TURN]` messages).
pub async fn allocate_turn_pseudo_tls(
    server_host_port: &str,
    username: &str,
    password: &str,
) -> Result<TurnAllocation> {
    let (host, port) = if let Some(rest) = server_host_port.strip_prefix('[') {
        if let Some((h, tail)) = rest.split_once(']') {
            let p = tail
                .strip_prefix(':')
                .and_then(|s| s.parse::<u16>().ok())
                .unwrap_or(443);
            (h, p)
        } else {
            (server_host_port, 443)
        }
    } else if let Some((h, p_str)) = server_host_port.rsplit_once(':')
        && let Ok(p) = p_str.parse::<u16>()
    {
        (h, p)
    } else {
        (server_host_port, 443)
    };
    let mut tcp =
        conflux_common::proxy::connect_tcp_with_proxy("turns", host, port, Duration::from_secs(5))
            .await
            .map_err(|e| {
                SfbError::MediaNegotiation(format!("TCP connect to {server_host_port} failed: {e}"))
            })?;
    let server_addr = tcp.peer_addr().unwrap_or_else(|_| {
        SocketAddr::new(std::net::IpAddr::V4(std::net::Ipv4Addr::LOCALHOST), port)
    });

    // 1. Send [MS-TURN] Pseudo-TLS ClientHello (cipher 0x0018) and consume ServerHello+ServerHelloDone
    let client_hello = build_pseudo_tls_client_hello();
    tcp.write_all(&client_hello).await.map_err(|e| {
        SfbError::MediaNegotiation(format!("Pseudo-TLS ClientHello write failed: {e}"))
    })?;

    let (rec_type, _hello_payload) = read_tls_record(&mut tcp).await?;
    if rec_type != 0x16 {
        return Err(SfbError::MediaNegotiation(format!(
            "expected Pseudo-TLS Handshake record (0x16), got 0x{rec_type:02x}"
        )));
    }
    debug!(%server_host_port, "Completed [MS-TURN] Pseudo-TLS handshake");

    // In UCWA MRAS tokens, `userName` and `password` are Base64-encoded binary blobs!
    let username_bytes = B64
        .decode(username.trim())
        .unwrap_or_else(|_| username.as_bytes().to_vec());
    let key = B64.decode(password.trim()).unwrap_or_else(|_| {
        turn_long_term_key(username, "communicationsserver", password).to_vec()
    });

    // 2. Unauthenticated [MS-TURN] Allocate (request MS-VERSION=2 -> HMAC-SHA1 with MD5 key)
    let mut tx1 = [0u8; 16];
    rand::rng().fill_bytes(&mut tx1);
    let init_attrs = vec![
        (
            ATTR_MAGIC_COOKIE,
            MS_TURN_MAGIC_COOKIE.to_be_bytes().to_vec(),
        ),
        (ATTR_LIFETIME, 600u32.to_be_bytes().to_vec()),
        (ATTR_BANDWIDTH, 100u32.to_be_bytes().to_vec()),
        (ATTR_MS_VERSION, 2u32.to_be_bytes().to_vec()),
        (ATTR_USERNAME, username_bytes.clone()),
    ];
    let req1 = build_ms_turn_message(MSG_ALLOCATE_REQUEST, tx1, &init_attrs, None);
    write_ms_turn_tcp_frame(&mut tcp, 0x02, &req1).await?;

    let (_, resp1_bytes) = read_ms_turn_tcp_frame(&mut tcp).await?;
    let resp1 = parse_ms_turn_message(&resp1_bytes).ok_or_else(|| {
        SfbError::MediaNegotiation("invalid [MS-TURN] response over TCP 443".into())
    })?;

    if resp1.msg_type == MSG_ALLOCATE_SUCCESS {
        let relayed = extract_relayed_addr(&resp1)?;
        let mapped = extract_mapped_addr(&resp1);
        return Ok(TurnAllocation {
            transport: TurnTransport::PseudoTlsTcp,
            socket: None,
            tcp_stream: Some(tcp),
            relay_server: server_addr,
            relayed_addr: relayed,
            mapped_addr: mapped,
            realm: String::new(),
            realm_bytes: Vec::new(),
            nonce: String::new(),
            nonce_bytes: Vec::new(),
            username: username.to_string(),
            username_bytes,
            password: password.to_string(),
            md5_key: [0u8; 16],
            use_sha256: false,
            ms_seq_num: resp1.attr_bytes(ATTR_MS_SEQUENCE_NUMBER),
        });
    }

    // In [MS-TURN] draft-08: 0x0014 (20) = NONCE, 0x0015 (21) = REALM!
    let attr20 = resp1.attr_bytes(0x0014).unwrap_or_default();
    let attr21 = resp1.attr_bytes(0x0015).unwrap_or_default();
    // Detect which one is printable ASCII REALM vs binary NONCE
    let (realm_bytes, nonce_bytes) =
        if attr21.iter().all(|b| b.is_ascii_graphic() || *b == b' ') && !attr21.is_empty() {
            (attr21, attr20)
        } else {
            (attr20, attr21)
        };
    let realm = String::from_utf8_lossy(&realm_bytes).to_string();
    let nonce = String::from_utf8_lossy(&nonce_bytes).to_string();
    debug!(%realm, nonce_len = nonce_bytes.len(), "Received [MS-TURN] 401 challenge (MS-VERSION=2)");

    // 3. Authenticated [MS-TURN] Allocate Request (MS-VERSION=2 -> HMAC-SHA1 with MD5(user:realm:pass))
    let realm_unquoted = realm.trim_matches('"');
    let mut md5 = Md5::new();
    md5.update(&username_bytes);
    md5.update(b":");
    md5.update(realm_unquoted.as_bytes());
    md5.update(b":");
    md5.update(&key);
    let md5_key: [u8; 16] = md5.finalize().into();

    let mut tx2 = [0u8; 16];
    rand::rng().fill_bytes(&mut tx2);
    let mut auth_attrs = vec![
        (
            ATTR_MAGIC_COOKIE,
            MS_TURN_MAGIC_COOKIE.to_be_bytes().to_vec(),
        ),
        (ATTR_LIFETIME, 600u32.to_be_bytes().to_vec()),
        (ATTR_BANDWIDTH, 100u32.to_be_bytes().to_vec()),
        (ATTR_MS_VERSION, 2u32.to_be_bytes().to_vec()),
        (ATTR_USERNAME, username_bytes.clone()),
    ];
    if !nonce_bytes.is_empty() {
        auth_attrs.push((0x0014, nonce_bytes.clone()));
    }
    auth_attrs.push((0x0015, realm_bytes.clone()));

    let req2 = build_ms_turn_message(
        MSG_ALLOCATE_REQUEST,
        tx2,
        &auth_attrs,
        Some((&md5_key, false)),
    );
    write_ms_turn_tcp_frame(&mut tcp, 0x02, &req2).await?;

    let (_, resp2_bytes) = read_ms_turn_tcp_frame(&mut tcp).await?;
    let resp2 = parse_ms_turn_message(&resp2_bytes)
        .ok_or_else(|| SfbError::MediaNegotiation("invalid [MS-TURN] auth response".into()))?;

    if resp2.msg_type != MSG_ALLOCATE_SUCCESS {
        let err_code = resp2.error_code();
        return Err(SfbError::MediaNegotiation(format!(
            "Pseudo-TLS [MS-TURN] Allocate rejected by {server_host_port} (type=0x{:04x}, error={err_code:?})",
            resp2.msg_type
        )));
    }

    let relayed_addr = extract_relayed_addr(&resp2)?;
    let mapped_addr = extract_mapped_addr(&resp2);
    let ms_seq_num = resp2.attr_bytes(ATTR_MS_SEQUENCE_NUMBER);
    let resp2_attr_summary: Vec<String> = resp2
        .attrs
        .iter()
        .map(|(t, v)| {
            let hex: String = v.iter().take(12).map(|b| format!("{b:02x}")).collect();
            format!("0x{t:04x}(len={},hex={hex})", v.len())
        })
        .collect();
    info!(
        %server_host_port,
        %relayed_addr,
        ?mapped_addr,
        has_ms_seq = ms_seq_num.is_some(),
        attrs = ?resp2_attr_summary,
        "MS-TURN Pseudo-TLS TCP 443 relay allocated"
    );

    Ok(TurnAllocation {
        transport: TurnTransport::PseudoTlsTcp,
        socket: None,
        tcp_stream: Some(tcp),
        relay_server: server_addr,
        relayed_addr,
        mapped_addr,
        realm,
        realm_bytes,
        nonce,
        nonce_bytes,
        username: username.to_string(),
        username_bytes,
        password: password.to_string(),
        md5_key,
        use_sha256: false,
        ms_seq_num,
    })
}
