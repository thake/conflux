use crate::error::{Result, SfbError};
use crate::media_negotiation::{IceCandidate, MediaRelayAccessToken};
use base64::engine::general_purpose::STANDARD as B64;
use base64::Engine;
use hmac::{Hmac, Mac};
use md5::{Digest as Md5Digest, Md5};
use rand::RngCore;
use sha1::Sha1;
use sha2::Sha256;
use std::net::{IpAddr, Ipv4Addr, SocketAddr};
use std::time::Duration;
use tokio::io::{AsyncReadExt, AsyncWriteExt};
use tokio::net::{TcpStream, UdpSocket};
use tracing::{debug, info};

type HmacSha1 = Hmac<Sha1>;
type HmacSha256 = Hmac<Sha256>;

const STUN_MAGIC_COOKIE: u32 = 0x2112_A442;
const MSG_ALLOCATE_REQUEST: u16 = 0x0003;
const MSG_MS_SEND_REQUEST: u16 = 0x0004;
const MSG_ALLOCATE_SUCCESS: u16 = 0x0103;
#[cfg_attr(not(test), allow(dead_code))]
const MSG_ALLOCATE_ERROR: u16 = 0x0113;
const MSG_CREATE_PERM_REQUEST: u16 = 0x0008;
const MSG_SEND_INDICATION: u16 = 0x0016;
const MSG_DATA_INDICATION: u16 = 0x0017;
const MSG_MS_DATA_INDICATION: u16 = 0x0115;

const MSG_BINDING_REQUEST: u16 = 0x0001;
const MSG_BINDING_SUCCESS: u16 = 0x0101;
const ATTR_PRIORITY: u16 = 0x0024;
const ATTR_USE_CANDIDATE: u16 = 0x0025;
const ATTR_ICE_CONTROLLING: u16 = 0x802A;

const ATTR_USERNAME: u16 = 0x0006;
const ATTR_MESSAGE_INTEGRITY: u16 = 0x0008;
const ATTR_ERROR_CODE: u16 = 0x0009;
const ATTR_MAGIC_COOKIE: u16 = 0x000F;
const ATTR_DESTINATION_ADDRESS: u16 = 0x0011;
const ATTR_XOR_PEER_ADDRESS: u16 = 0x0012;
const ATTR_DATA: u16 = 0x0013;
const ATTR_REALM: u16 = 0x0014;
const ATTR_NONCE: u16 = 0x0015;
const ATTR_XOR_RELAYED_ADDRESS: u16 = 0x0016;
const ATTR_REQUESTED_TRANSPORT: u16 = 0x0019;
const ATTR_XOR_MAPPED_ADDRESS: u16 = 0x0020;
const ATTR_FINGERPRINT: u16 = 0x8028;
/// `[MS-TURN]` MS-VERSION attribute (0x8008).
const ATTR_MS_VERSION: u16 = 0x8008;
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
#[derive(Debug)]
pub struct TurnAllocation {
    pub transport: TurnTransport,
    pub socket: Option<UdpSocket>,
    pub tcp_stream: Option<TcpStream>,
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
    /// 24-byte `[MS-TURN]` MS-SEQUENCE-NUMBER (`0x8050`) returned by `Allocate Success` (if any).
    pub ms_seq_num: Option<Vec<u8>>,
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
            (ATTR_XOR_PEER_ADDRESS, encode_xor_address(peer, &tx_id)),
            (ATTR_USERNAME, self.username.as_bytes().to_vec()),
            (ATTR_REALM, self.realm.as_bytes().to_vec()),
            (ATTR_NONCE, self.nonce.as_bytes().to_vec()),
        ];
        let key = turn_long_term_key(&self.username, &self.realm, &self.password);
        let pkt = build_stun_message(MSG_CREATE_PERM_REQUEST, tx_id, &attrs, Some((&key, false)));
        sock.send_to(&pkt, self.relay_server)
            .await
            .map_err(|e| SfbError::MediaNegotiation(format!("TURN CreatePermission send failed: {e}")))?;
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
            (ATTR_XOR_PEER_ADDRESS, encode_xor_address(peer, &tx_id)),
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
            .and_then(|(_, v)| decode_xor_address(v, &parsed.tx_id))?;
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
                            (ATTR_XOR_PEER_ADDRESS, encode_xor_address(peer_addr, &tx_id)),
                            (ATTR_DATA, from_gst[..n].to_vec()),
                        ];
                        let pkt = build_stun_message(MSG_SEND_INDICATION, tx_id, &attrs, None);
                        let _ = turn_sock.send_to(&pkt, relay_server).await;
                    }
                }
                res = turn_sock.recv_from(&mut from_turn) => {
                    if let Ok((n, _)) = res {
                        if let Some((_, payload)) = TurnAllocation::parse_data_indication(&from_turn[..n]) {
                            let _ = local_sock.send_to(&payload, gst_rx_addr).await;
                        }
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

    let mut errors = Vec::new();
    for relay in ordered {
        let udp_port = relay.udp_port.unwrap_or(3478);
        let udp_target = format!("{}:{udp_port}", relay.host_name);
        match allocate_turn_udp(&udp_target, &mras.username, &mras.password).await {
            Ok(alloc) => return Ok(alloc),
            Err(e) => {
                debug!(%udp_target, error = %e, "MRAS TURN UDP failed");
                errors.push(format!("UDP {udp_target}: {e}"));
            }
        }

        let tcp_port = relay.tcp_port.unwrap_or(443);
        let tcp_target = format!("{}:{tcp_port}", relay.host_name);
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

/// Performs RFC 5766 / `[MS-TURN]` two-step UDP Allocate.
pub async fn allocate_turn_udp(
    server_host_port: &str,
    username: &str,
    password: &str,
) -> Result<TurnAllocation> {
    let server_addr = tokio::net::lookup_host(server_host_port)
        .await
        .map_err(|e| SfbError::MediaNegotiation(format!("DNS lookup {server_host_port} failed: {e}")))?
        .find(|a| a.is_ipv4())
        .ok_or_else(|| {
            SfbError::MediaNegotiation(format!("no IPv4 address for TURN server {server_host_port}"))
        })?;

    let socket = UdpSocket::bind("0.0.0.0:0")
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
    let (n, _) = tokio::time::timeout(Duration::from_secs(2), socket.recv_from(&mut buf))
        .await
        .map_err(|_| SfbError::MediaNegotiation(format!("TURN UDP timeout from {server_addr}")))?
        .map_err(|e| SfbError::MediaNegotiation(format!("TURN recv failed: {e}")))?;

    let resp1 = parse_stun_message(&buf[..n])
        .ok_or_else(|| SfbError::MediaNegotiation("invalid STUN response".into()))?;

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
    let req2 = build_stun_message(MSG_ALLOCATE_REQUEST, tx2, &auth_attrs, Some((&key, use_sha256)));
    socket
        .send_to(&req2, server_addr)
        .await
        .map_err(|e| SfbError::MediaNegotiation(format!("TURN auth send failed: {e}")))?;

    let (n2, _) = tokio::time::timeout(Duration::from_secs(2), socket.recv_from(&mut buf))
        .await
        .map_err(|_| SfbError::MediaNegotiation(format!("TURN auth timeout from {server_addr}")))?
        .map_err(|e| SfbError::MediaNegotiation(format!("TURN auth recv failed: {e}")))?;

    let resp2 = parse_stun_message(&buf[..n2])
        .ok_or_else(|| SfbError::MediaNegotiation("invalid STUN auth response".into()))?;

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
    let server_addr = tokio::net::lookup_host(server_host_port)
        .await
        .map_err(|e| SfbError::MediaNegotiation(format!("DNS lookup {server_host_port} failed: {e}")))?
        .find(|a| a.is_ipv4())
        .ok_or_else(|| {
            SfbError::MediaNegotiation(format!("no IPv4 address for {server_host_port}"))
        })?;

    let mut tcp = tokio::time::timeout(Duration::from_secs(3), TcpStream::connect(server_addr))
        .await
        .map_err(|_| SfbError::MediaNegotiation(format!("TCP connect timeout to {server_host_port}")))?
        .map_err(|e| SfbError::MediaNegotiation(format!("TCP connect failed: {e}")))?;

    // 1. Send [MS-TURN] Pseudo-TLS ClientHello (cipher 0x0018) and consume ServerHello+ServerHelloDone
    let client_hello = build_pseudo_tls_client_hello();
    tcp.write_all(&client_hello)
        .await
        .map_err(|e| SfbError::MediaNegotiation(format!("Pseudo-TLS ClientHello write failed: {e}")))?;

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
    let key = B64
        .decode(password.trim())
        .unwrap_or_else(|_| turn_long_term_key(username, "communicationsserver", password).to_vec());

    // 2. Unauthenticated [MS-TURN] Allocate (request MS-VERSION=2 -> HMAC-SHA1 with MD5 key)
    let mut tx1 = [0u8; 16];
    rand::rng().fill_bytes(&mut tx1);
    let init_attrs = vec![
        (ATTR_MAGIC_COOKIE, MS_TURN_MAGIC_COOKIE.to_be_bytes().to_vec()),
        (ATTR_LIFETIME, 600u32.to_be_bytes().to_vec()),
        (ATTR_BANDWIDTH, 100u32.to_be_bytes().to_vec()),
        (ATTR_MS_VERSION, 2u32.to_be_bytes().to_vec()),
        (ATTR_USERNAME, username_bytes.clone()),
    ];
    let req1 = build_ms_turn_message(MSG_ALLOCATE_REQUEST, tx1, &init_attrs, None);
    write_ms_turn_tcp_frame(&mut tcp, 0x02, &req1).await?;

    let (_, resp1_bytes) = read_ms_turn_tcp_frame(&mut tcp).await?;
    let resp1 = parse_ms_turn_message(&resp1_bytes)
        .ok_or_else(|| SfbError::MediaNegotiation("invalid [MS-TURN] response over TCP 443".into()))?;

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
            ms_seq_num: resp1.attr_bytes(ATTR_MS_SEQUENCE_NUMBER),
        });
    }

    // In [MS-TURN] draft-08: 0x0014 (20) = NONCE, 0x0015 (21) = REALM!
    let attr20 = resp1.attr_bytes(0x0014).unwrap_or_default();
    let attr21 = resp1.attr_bytes(0x0015).unwrap_or_default();
    // Detect which one is printable ASCII REALM vs binary NONCE
    let (realm_bytes, nonce_bytes) = if attr21.iter().all(|b| b.is_ascii_graphic() || *b == b' ') && !attr21.is_empty() {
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
        (ATTR_MAGIC_COOKIE, MS_TURN_MAGIC_COOKIE.to_be_bytes().to_vec()),
        (ATTR_LIFETIME, 600u32.to_be_bytes().to_vec()),
        (ATTR_BANDWIDTH, 100u32.to_be_bytes().to_vec()),
        (ATTR_MS_VERSION, 2u32.to_be_bytes().to_vec()),
        (ATTR_USERNAME, username_bytes.clone()),
    ];
    if !nonce_bytes.is_empty() {
        auth_attrs.push((0x0014, nonce_bytes.clone()));
    }
    auth_attrs.push((0x0015, realm_bytes.clone()));

    let req2 = build_ms_turn_message(MSG_ALLOCATE_REQUEST, tx2, &auth_attrs, Some((&md5_key, false)));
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
        ms_seq_num,
    })
}

/// Live `[MS-TURN]` TCP 443 End-to-End (`0x03`) STUN + SRTP tunnel handle.
pub struct MsTurnTcpBridge {
    pub relayed_addr: SocketAddr,
    pub gst_tx_target: SocketAddr,
    pub ice_connected: std::sync::Arc<std::sync::atomic::AtomicBool>,
    pub srtp_tx_packets: std::sync::Arc<std::sync::atomic::AtomicU64>,
    pub srtp_rx_packets: std::sync::Arc<std::sync::atomic::AtomicU64>,
    task: tokio::task::JoinHandle<()>,
}

impl MsTurnTcpBridge {
    pub fn is_ice_connected(&self) -> bool {
        self.ice_connected.load(std::sync::atomic::Ordering::Relaxed)
    }

    pub fn srtp_tx_count(&self) -> u64 {
        self.srtp_tx_packets.load(std::sync::atomic::Ordering::Relaxed)
    }

    pub fn srtp_rx_count(&self) -> u64 {
        self.srtp_rx_packets.load(std::sync::atomic::Ordering::Relaxed)
    }

    pub fn stop(self) {
        self.task.abort();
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
                (ATTR_USERNAME, format!("{remote_ufrag}:{local_ufrag}").as_bytes().to_vec()),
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
                (ATTR_MAGIC_COOKIE, MS_TURN_MAGIC_COOKIE.to_be_bytes().to_vec()),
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
            ("SetActiveDest(0x0006, 0x0011 DEST)", 0x0006u16, ATTR_DESTINATION_ADDRESS),
            ("SetActiveDest(0x0006, 0x0012 REMOTE)", 0x0006u16, 0x0012u16),
            ("Connect(0x0005, 0x0011 DEST)", 0x0005u16, ATTR_DESTINATION_ADDRESS),
        ] {
            let mut sad_tid = [0u8; 16];
            rand::rng().fill_bytes(&mut sad_tid);
            let mut sad_attrs = vec![
                (ATTR_MAGIC_COOKIE, MS_TURN_MAGIC_COOKIE.to_be_bytes().to_vec()),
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
            if let Some(mut seq_blob) = alloc.ms_seq_num.clone() {
                if seq_blob.len() == 24 {
                    seq_counter = seq_counter.wrapping_add(1);
                    seq_blob[20..24].copy_from_slice(&seq_counter.to_be_bytes());
                    sad_attrs.push((ATTR_MS_SEQUENCE_NUMBER, seq_blob));
                }
            }
            let req = build_ms_turn_message(msg_type, sad_tid, &sad_attrs, Some((&alloc.md5_key, false)));
            let _ = write_ms_turn_tcp_frame(&mut tcp, 0x02, &req).await;
            match tokio::time::timeout(Duration::from_millis(600), read_ms_turn_tcp_frame(&mut tcp)).await {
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

    let (mut tcp_rx, mut tcp_tx) = tcp.into_split();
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
                    (ATTR_MAGIC_COOKIE, MS_TURN_MAGIC_COOKIE.to_be_bytes().to_vec()),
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
            if len > 0 {
                if let Err(e) = tcp_rx.read_exact(&mut payload).await {
                    info!(error = %e, "[MS-TURN] TCP 443 reader body closed");
                    break;
                }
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
                info!(ftype = format_args!("0x{:02x}", ftype), len, "[MS-TURN] unknown TCP 443 frame");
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
                                if !ice_ok_rx.swap(true, std::sync::atomic::Ordering::Relaxed) {
                                    info!(%remote_peer, "ICE STUN Binding Success over TCP 443 [MS-TURN]!");
                                }
                            }
                            MSG_BINDING_REQUEST => {
                                let xaddr = encode_xor_address(remote_peer, &msg.tx_id);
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
                                info!(msg_type = format_args!("0x{:04x}", other), "Inbound STUN over TCP 443");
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
                    if !connected || attempts % 20 == 0 {
                        let mut tid = [0u8; 12];
                        rand::rng().fill_bytes(&mut tid);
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
                    if let Ok((n, _)) = res {
                        if tx_chan.try_send(gst_buf[..n].to_vec()).is_ok() {
                            tx_cnt.fetch_add(1, std::sync::atomic::Ordering::Relaxed);
                        }
                    }
                }
            }
        }
    });
    // Keep helper tasks tied to bridge lifetime via detach (aborted on process exit)
    let _ = (writer_task, reader_task);

    Ok(MsTurnTcpBridge {
        relayed_addr,
        gst_tx_target,
        ice_connected,
        srtp_tx_packets,
        srtp_rx_packets,
        task,
    })
}

fn encode_plain_address(addr: SocketAddr) -> Vec<u8> {
    match addr {
        SocketAddr::V4(v4) => {
            let mut out = Vec::with_capacity(8);
            out.push(0);
            out.push(0x01);
            out.extend_from_slice(&v4.port().to_be_bytes());
            out.extend_from_slice(&v4.ip().octets());
            out
        }
        SocketAddr::V6(_) => Vec::new(),
    }
}

async fn write_ms_turn_tcp_frame<S: AsyncWriteExt + Unpin>(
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

async fn read_ms_turn_tcp_frame<S: AsyncReadExt + Unpin>(stream: &mut S) -> Result<(u8, Vec<u8>)> {
    let mut hdr = [0u8; 4];
    tokio::time::timeout(Duration::from_secs(3), stream.read_exact(&mut hdr))
        .await
        .map_err(|_| SfbError::MediaNegotiation("[MS-TURN] TCP read timeout".into()))?
        .map_err(|e| SfbError::MediaNegotiation(format!("[MS-TURN] TCP header read failed: {e}")))?;

    let frame_type = hdr[0];
    let len = u16::from_be_bytes([hdr[2], hdr[3]]) as usize;
    let mut payload = vec![0u8; len];
    if len > 0 {
        tokio::time::timeout(Duration::from_secs(3), stream.read_exact(&mut payload))
            .await
            .map_err(|_| SfbError::MediaNegotiation("[MS-TURN] TCP body timeout".into()))?
            .map_err(|e| SfbError::MediaNegotiation(format!("[MS-TURN] TCP body read failed: {e}")))?;
    }
    Ok((frame_type, payload))
}

fn build_ms_turn_message(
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

fn append_attr_unpadded(buf: &mut Vec<u8>, attr_type: u16, value: &[u8]) {
    buf.extend_from_slice(&attr_type.to_be_bytes());
    buf.extend_from_slice(&(value.len() as u16).to_be_bytes());
    buf.extend_from_slice(value);
}

fn parse_ms_turn_message(buf: &[u8]) -> Option<ParsedStunMessage> {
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

async fn read_tls_record<S: AsyncReadExt + Unpin>(stream: &mut S) -> Result<(u8, Vec<u8>)> {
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

pub struct ParsedStunMessage {
    pub msg_type: u16,
    pub xor_cookie: u32,
    pub tx_id: [u8; 12],
    pub attrs: Vec<(u16, Vec<u8>)>,
}

impl ParsedStunMessage {
    pub fn attr_bytes(&self, attr_type: u16) -> Option<Vec<u8>> {
        self.attrs
            .iter()
            .find(|(t, _)| *t == attr_type)
            .map(|(_, v)| v.clone())
    }

    pub fn attr_string(&self, attr_type: u16) -> Option<String> {
        self.attrs
            .iter()
            .find(|(t, _)| *t == attr_type)
            .and_then(|(_, v)| String::from_utf8(v.clone()).ok())
    }

    pub fn ms_version(&self) -> Option<u32> {
        let (_, v) = self.attrs.iter().find(|(t, _)| *t == ATTR_MS_VERSION)?;
        if v.len() >= 4 {
            Some(u32::from_be_bytes([v[0], v[1], v[2], v[3]]))
        } else {
            None
        }
    }

    pub fn error_code(&self) -> Option<(u16, String)> {
        let (_, v) = self.attrs.iter().find(|(t, _)| *t == ATTR_ERROR_CODE)?;
        if v.len() < 4 {
            return None;
        }
        let class = u16::from(v[2] & 0x07);
        let number = u16::from(v[3]);
        let reason = String::from_utf8_lossy(&v[4..]).to_string();
        Some((class * 100 + number, reason))
    }
}

pub fn build_stun_message(
    msg_type: u16,
    tx_id: [u8; 12],
    attrs: &[(u16, Vec<u8>)],
    integrity: Option<(&[u8], bool)>,
) -> Vec<u8> {
    let mut body = Vec::new();
    for (attr_type, val) in attrs {
        append_attr(&mut body, *attr_type, val);
    }

    let mut msg = Vec::with_capacity(20 + body.len() + 48);
    msg.extend_from_slice(&msg_type.to_be_bytes());
    msg.extend_from_slice(&(body.len() as u16).to_be_bytes());
    msg.extend_from_slice(&STUN_MAGIC_COOKIE.to_be_bytes());
    msg.extend_from_slice(&tx_id);
    msg.extend_from_slice(&body);

    if let Some((key, use_sha256)) = integrity {
        if use_sha256 {
            let len_with_mi = (body.len() + 36) as u16;
            msg[2..4].copy_from_slice(&len_with_mi.to_be_bytes());
            let mut mac = HmacSha256::new_from_slice(key).expect("HMAC-SHA256 key");
            mac.update(&msg);
            let digest = mac.finalize().into_bytes();
            append_attr(&mut msg, ATTR_MESSAGE_INTEGRITY, &digest);
        } else {
            let len_with_mi = (body.len() + 24) as u16;
            msg[2..4].copy_from_slice(&len_with_mi.to_be_bytes());
            let mut mac = HmacSha1::new_from_slice(key).expect("HMAC-SHA1 key");
            mac.update(&msg);
            let digest = mac.finalize().into_bytes();
            append_attr(&mut msg, ATTR_MESSAGE_INTEGRITY, &digest);
        }

        let len_with_fp = (msg.len() - 20 + 8) as u16;
        msg[2..4].copy_from_slice(&len_with_fp.to_be_bytes());
        let crc = crc32fast::hash(&msg) ^ 0x5354_554e;
        append_attr(&mut msg, ATTR_FINGERPRINT, &crc.to_be_bytes());
    }

    msg
}

pub fn parse_stun_message(buf: &[u8]) -> Option<ParsedStunMessage> {
    if buf.len() < 20 {
        return None;
    }
    let msg_type = u16::from_be_bytes([buf[0], buf[1]]);
    let msg_len = u16::from_be_bytes([buf[2], buf[3]]) as usize;
    let cookie = u32::from_be_bytes([buf[4], buf[5], buf[6], buf[7]]);
    if cookie != STUN_MAGIC_COOKIE || buf.len() < 20 + msg_len {
        return None;
    }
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
        let pad = (4 - (l % 4)) % 4;
        pos += l + pad;
    }

    Some(ParsedStunMessage {
        msg_type,
        xor_cookie: cookie,
        tx_id,
        attrs,
    })
}

fn append_attr(buf: &mut Vec<u8>, attr_type: u16, value: &[u8]) {
    buf.extend_from_slice(&attr_type.to_be_bytes());
    buf.extend_from_slice(&(value.len() as u16).to_be_bytes());
    buf.extend_from_slice(value);
    let pad = (4 - (value.len() % 4)) % 4;
    buf.resize(buf.len() + pad, 0);
}

fn encode_xor_address(addr: SocketAddr, _tx_id: &[u8; 12]) -> Vec<u8> {
    match addr {
        SocketAddr::V4(v4) => {
            let xport = v4.port() ^ ((STUN_MAGIC_COOKIE >> 16) as u16);
            let xip = u32::from(*v4.ip()) ^ STUN_MAGIC_COOKIE;
            let mut out = Vec::with_capacity(8);
            out.push(0);
            out.push(0x01);
            out.extend_from_slice(&xport.to_be_bytes());
            out.extend_from_slice(&xip.to_be_bytes());
            out
        }
        SocketAddr::V6(_) => Vec::new(),
    }
}

fn decode_xor_address_with_cookie(val: &[u8], xor_cookie: u32) -> Option<SocketAddr> {
    if val.len() < 8 || val[1] != 0x01 {
        return None;
    }
    let xport = u16::from_be_bytes([val[2], val[3]]) ^ ((xor_cookie >> 16) as u16);
    let xip = u32::from_be_bytes([val[4], val[5], val[6], val[7]]) ^ xor_cookie;
    Some(SocketAddr::new(IpAddr::V4(Ipv4Addr::from(xip)), xport))
}

fn decode_xor_address(val: &[u8], _tx_id: &[u8; 12]) -> Option<SocketAddr> {
    decode_xor_address_with_cookie(val, STUN_MAGIC_COOKIE)
}

fn decode_plain_address(val: &[u8]) -> Option<SocketAddr> {
    if val.len() < 8 || val[1] != 0x01 {
        return None;
    }
    let port = u16::from_be_bytes([val[2], val[3]]);
    let ip = Ipv4Addr::new(val[4], val[5], val[6], val[7]);
    Some(SocketAddr::new(IpAddr::V4(ip), port))
}

fn extract_relayed_addr(msg: &ParsedStunMessage) -> Result<SocketAddr> {
    msg.attrs
        .iter()
        .find(|(t, _)| *t == ATTR_XOR_RELAYED_ADDRESS)
        .and_then(|(_, v)| decode_xor_address_with_cookie(v, STUN_MAGIC_COOKIE))
        .or_else(|| {
            // [MS-TURN] draft-08 returns the allocated relay address in MAPPED-ADDRESS (0x0001)
            msg.attrs
                .iter()
                .find(|(t, _)| *t == 0x0001)
                .and_then(|(_, v)| decode_plain_address(v))
        })
        .ok_or_else(|| SfbError::MediaNegotiation("TURN Allocate missing XOR-RELAYED-ADDRESS".into()))
}

fn extract_mapped_addr(msg: &ParsedStunMessage) -> Option<SocketAddr> {
    msg.attrs
        .iter()
        .find(|(t, _)| *t == ATTR_XOR_MAPPED_ADDRESS || *t == 0x8020)
        .and_then(|(t, v)| {
            let cookie = if *t == 0x8020 {
                msg.xor_cookie
            } else {
                STUN_MAGIC_COOKIE
            };
            decode_xor_address_with_cookie(v, cookie)
        })
}

#[cfg(test)]
mod tests {
    use super::*;
    use tokio::net::TcpListener;

    #[test]
    fn stun_message_integrity_and_xor_address_roundtrip() {
        let tx = [7u8; 12];
        let peer: SocketAddr = "203.0.113.42:50004".parse().unwrap();
        let encoded = encode_xor_address(peer, &tx);
        assert_eq!(decode_xor_address(&encoded, &tx), Some(peer));

        let key = turn_long_term_key("user", "communicationsserver", "secret");
        let pkt = build_stun_message(
            MSG_ALLOCATE_REQUEST,
            tx,
            &[(ATTR_XOR_RELAYED_ADDRESS, encoded)],
            Some((&key, false)),
        );
        let parsed = parse_stun_message(&pkt).unwrap();
        assert_eq!(parsed.msg_type, MSG_ALLOCATE_REQUEST);
        assert_eq!(extract_relayed_addr(&parsed).unwrap(), peer);
        assert!(parsed.attrs.iter().any(|(t, _)| *t == ATTR_MESSAGE_INTEGRITY));
        assert!(parsed.attrs.iter().any(|(t, _)| *t == ATTR_FINGERPRINT));
    }

    #[tokio::test]
    async fn allocate_turn_pseudo_tls_succeeds_against_local_mock() {
        let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
        let addr = listener.local_addr().unwrap();

        let server = tokio::spawn(async move {
            let (mut sock, _) = listener.accept().await.unwrap();
            let (rt, _) = read_tls_record(&mut sock).await.unwrap();
            assert_eq!(rt, 0x16); // ClientHello
            // Send minimal ServerHello record
            sock.write_all(&[0x16, 0x03, 0x01, 0x00, 0x04, 0x0E, 0x00, 0x00, 0x00])
                .await
                .unwrap();

            let (rt1, b1) = read_ms_turn_tcp_frame(&mut sock).await.unwrap();
            assert_eq!(rt1, 0x02);
            let req1 = parse_ms_turn_message(&b1).unwrap();
            let mut tx1 = [0u8; 16];
            tx1[4..16].copy_from_slice(&req1.tx_id);
            let resp1 = build_ms_turn_message(
                MSG_ALLOCATE_ERROR,
                tx1,
                &[
                    (ATTR_ERROR_CODE, vec![0, 0, 4, 1]),
                    (ATTR_REALM, b"communicationsserver".to_vec()),
                    (ATTR_NONCE, b"nonce-ptls".to_vec()),
                ],
                None,
            );
            write_ms_turn_tcp_frame(&mut sock, 0x02, &resp1).await.unwrap();

            let (rt2, b2) = read_ms_turn_tcp_frame(&mut sock).await.unwrap();
            assert_eq!(rt2, 0x02);
            let req2 = parse_ms_turn_message(&b2).unwrap();
            assert!(req2.attrs.iter().any(|(t, _)| *t == ATTR_MESSAGE_INTEGRITY));
            let mut tx2 = [0u8; 16];
            tx2[4..16].copy_from_slice(&req2.tx_id);
            let relayed: SocketAddr = "198.51.100.44:50443".parse().unwrap();
            let resp2 = build_ms_turn_message(
                MSG_ALLOCATE_SUCCESS,
                tx2,
                &[(ATTR_XOR_RELAYED_ADDRESS, encode_xor_address(relayed, &req2.tx_id))],
                None,
            );
            write_ms_turn_tcp_frame(&mut sock, 0x02, &resp2).await.unwrap();
        });

        let alloc = allocate_turn_pseudo_tls(&addr.to_string(), "guest", "pass")
            .await
            .unwrap();
        assert_eq!(alloc.transport, TurnTransport::PseudoTlsTcp);
        assert_eq!(alloc.relayed_addr, "198.51.100.44:50443".parse().unwrap());
        server.await.unwrap();
    }

    #[tokio::test]
    async fn allocate_turn_udp_and_bridge_forwards_srtp_packets() {
        let server_sock = UdpSocket::bind("127.0.0.1:0").await.unwrap();
        let server_addr = server_sock.local_addr().unwrap();

        let server_task = tokio::spawn(async move {
            let mut buf = [0u8; 2048];
            let (n1, src1) = server_sock.recv_from(&mut buf).await.unwrap();
            let req1 = parse_stun_message(&buf[..n1]).unwrap();
            let err_attr = vec![0, 0, 4, 1, b'U', b'n', b'a', b'u', b't', b'h'];
            let resp1 = build_stun_message(
                MSG_ALLOCATE_ERROR,
                req1.tx_id,
                &[
                    (ATTR_ERROR_CODE, err_attr),
                    (ATTR_REALM, b"communicationsserver".to_vec()),
                    (ATTR_NONCE, b"nonce-123".to_vec()),
                ],
                None,
            );
            server_sock.send_to(&resp1, src1).await.unwrap();

            let (n2, src2) = server_sock.recv_from(&mut buf).await.unwrap();
            let req2 = parse_stun_message(&buf[..n2]).unwrap();
            assert!(req2.attrs.iter().any(|(t, _)| *t == ATTR_MESSAGE_INTEGRITY));
            let relayed: SocketAddr = "198.51.100.10:55000".parse().unwrap();
            let resp2 = build_stun_message(
                MSG_ALLOCATE_SUCCESS,
                req2.tx_id,
                &[(ATTR_XOR_RELAYED_ADDRESS, encode_xor_address(relayed, &req2.tx_id))],
                None,
            );
            server_sock.send_to(&resp2, src2).await.unwrap();

            let (n3, src3) = server_sock.recv_from(&mut buf).await.unwrap();
            let send_ind = parse_stun_message(&buf[..n3]).unwrap();
            assert_eq!(send_ind.msg_type, MSG_SEND_INDICATION);
            let data_ind = build_stun_message(MSG_DATA_INDICATION, send_ind.tx_id, &send_ind.attrs, None);
            server_sock.send_to(&data_ind, src3).await.unwrap();
        });

        let alloc = allocate_turn_udp(&server_addr.to_string(), "guest", "pass")
            .await
            .unwrap();
        assert_eq!(alloc.relayed_addr, "198.51.100.10:55000".parse().unwrap());
        assert_eq!(alloc.to_relay_candidate().cand_type, "relay");

        let gst_rx = UdpSocket::bind("127.0.0.1:0").await.unwrap();
        let gst_rx_addr = gst_rx.local_addr().unwrap();
        let peer: SocketAddr = "203.0.113.9:50000".parse().unwrap();
        let bridge = spawn_turn_udp_bridge(alloc, peer, gst_rx_addr)
            .await
            .unwrap();

        let gst_tx = UdpSocket::bind("127.0.0.1:0").await.unwrap();
        gst_tx
            .send_to(b"mock-srtp-frame", bridge.local_gst_addr)
            .await
            .unwrap();

        let mut recv_buf = [0u8; 64];
        let (rn, _) = tokio::time::timeout(Duration::from_secs(2), gst_rx.recv_from(&mut recv_buf))
            .await
            .unwrap()
            .unwrap();
        assert_eq!(&recv_buf[..rn], b"mock-srtp-frame");

        bridge.stop();
        server_task.await.unwrap();
    }
}
