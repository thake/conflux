//! Dual-stack (IPv4 + IPv6) and multi-NIC UDP socket manager + RFC 5389 IPv4/IPv6 STUN
//! `XOR-MAPPED-ADDRESS` gathering for `str0m` WebRTC peers.

use std::net::{IpAddr, Ipv4Addr, Ipv6Addr, SocketAddr};
use std::task::Poll;

use str0m::{Candidate, Rtc};
use tokio::net::UdpSocket;
use tracing::{debug, info};

use crate::error::{MediaError, Result};

/// Manages the primary UDP socket plus optional secondary NIC / IPv6 sockets for a single
/// [`WebRtcPeer`](super::WebRtcPeer).
pub(crate) struct WebRtcSockets {
    primary: (SocketAddr, UdpSocket),
    extras: Vec<(SocketAddr, UdpSocket)>,
}

impl WebRtcSockets {
    /// Binds UDP socket(s) for `bind_addr`.
    ///
    /// - When `bind_addr` specifies a concrete IP (e.g. `127.0.0.1:0` in tests), binds only that
    ///   address.
    /// - When `bind_addr` is unspecified (`0.0.0.0:0` or `[::]:0`), enumerates active local IPv4
    ///   and global/ULA IPv6 interfaces via `conflux_common::discover_local_ips()`, binds a
    ///   wildcard primary socket (so loopback + LAN + Internet all work) plus dedicated sockets
    ///   for secondary VPN/LAN NICs and IPv6.
    pub(crate) async fn bind(bind_addr: SocketAddr) -> Result<Self> {
        if !bind_addr.ip().is_unspecified() {
            let sock = UdpSocket::bind(bind_addr)
                .await
                .map_err(|e| MediaError::Pipeline(format!("WebRTC UDP bind failed: {e}")))?;
            super::peer::enlarge_udp_socket_buffers(&sock);
            let local = sock
                .local_addr()
                .map_err(|e| MediaError::Pipeline(format!("WebRTC local_addr failed: {e}")))?;
            return Ok(Self {
                primary: (local, sock),
                extras: Vec::new(),
            });
        }

        let discovered = conflux_common::discover_local_ips();
        let v4_ips: Vec<Ipv4Addr> = discovered
            .iter()
            .filter_map(|ip| match *ip {
                IpAddr::V4(v4) => Some(v4),
                IpAddr::V6(_) => None,
            })
            .collect();
        let v6_ips: Vec<Ipv6Addr> = discovered
            .iter()
            .filter_map(|ip| match *ip {
                IpAddr::V6(v6) => Some(v6),
                IpAddr::V4(_) => None,
            })
            .collect();

        let mut extras: Vec<(SocketAddr, UdpSocket)> = Vec::new();

        // IPv6-only host (no usable IPv4 interface, at least one global/ULA IPv6 interface)
        if v4_ips.is_empty() && !v6_ips.is_empty() {
            let sock6 = UdpSocket::bind(SocketAddr::new(IpAddr::V6(Ipv6Addr::UNSPECIFIED), 0))
                .await
                .map_err(|e| MediaError::Pipeline(format!("WebRTC IPv6 UDP bind failed: {e}")))?;
            super::peer::enlarge_udp_socket_buffers(&sock6);
            let port6 = sock6
                .local_addr()
                .map_err(|e| MediaError::Pipeline(format!("WebRTC IPv6 local_addr failed: {e}")))?
                .port();
            let primary_addr = SocketAddr::new(IpAddr::V6(v6_ips[0]), port6);
            for &ip6 in v6_ips.iter().skip(1).take(1) {
                if let Ok(s) = UdpSocket::bind(SocketAddr::new(IpAddr::V6(ip6), 0)).await
                    && let Ok(la) = s.local_addr()
                {
                    super::peer::enlarge_udp_socket_buffers(&s);
                    extras.push((la, s));
                }
            }
            return Ok(Self {
                primary: (primary_addr, sock6),
                extras,
            });
        }

        // Dual-stack or IPv4 host: primary wildcard 0.0.0.0:0 ensures loopback & LAN/WAN work
        let sock4 = UdpSocket::bind(SocketAddr::new(IpAddr::V4(Ipv4Addr::UNSPECIFIED), 0))
            .await
            .map_err(|e| MediaError::Pipeline(format!("WebRTC UDP bind failed: {e}")))?;
        super::peer::enlarge_udp_socket_buffers(&sock4);
        let port4 = sock4
            .local_addr()
            .map_err(|e| MediaError::Pipeline(format!("WebRTC local_addr failed: {e}")))?
            .port();
        let primary_v4 = v4_ips.first().copied().unwrap_or(Ipv4Addr::LOCALHOST);
        let primary_addr = SocketAddr::new(IpAddr::V4(primary_v4), port4);

        // Bind up to 2 additional IPv4 NICs (e.g. split-tunnel WireGuard/Tailscale/corporate VPN)
        for &ip4 in v4_ips.iter().skip(1).take(2) {
            if let Ok(s) = UdpSocket::bind(SocketAddr::new(IpAddr::V4(ip4), 0)).await
                && let Ok(la) = s.local_addr()
            {
                super::peer::enlarge_udp_socket_buffers(&s);
                extras.push((la, s));
            }
        }

        // Bind up to 2 global/ULA IPv6 sockets when available on dual-stack hosts
        for &ip6 in v6_ips.iter().take(2) {
            if let Ok(s) = UdpSocket::bind(SocketAddr::new(IpAddr::V6(ip6), 0)).await
                && let Ok(la) = s.local_addr()
            {
                super::peer::enlarge_udp_socket_buffers(&s);
                extras.push((la, s));
            }
        }

        Ok(Self {
            primary: (primary_addr, sock4),
            extras,
        })
    }

    pub(crate) fn primary_addr(&self) -> SocketAddr {
        self.primary.0
    }

    pub(crate) fn register_host_candidates(&self, rtc: &mut Rtc) -> Result<()> {
        let primary_cand = Candidate::host(self.primary.0, "udp")
            .map_err(|e| MediaError::Pipeline(format!("WebRTC host candidate failed: {e}")))?;
        rtc.add_local_candidate(primary_cand);
        for (addr, _) in &self.extras {
            if let Ok(cand) = Candidate::host(*addr, "udp") {
                debug!(%addr, "Added secondary multi-NIC/IPv6 WebRTC host candidate");
                rtc.add_local_candidate(cand);
            }
        }
        Ok(())
    }

    /// Gathers STUN `srflx` candidates across matching address-family sockets and adds them to `rtc`.
    pub(crate) async fn gather_srflx_candidates(
        &self,
        stun_servers: &[SocketAddr],
        rtc: &mut Rtc,
    ) -> bool {
        if stun_servers.is_empty() {
            return false;
        }
        let mut gathered = false;
        let v4_stuns: Vec<SocketAddr> = stun_servers
            .iter()
            .copied()
            .filter(SocketAddr::is_ipv4)
            .collect();
        let v6_stuns: Vec<SocketAddr> = stun_servers
            .iter()
            .copied()
            .filter(SocketAddr::is_ipv6)
            .collect();

        let primary_stuns = if self.primary.0.is_ipv4() {
            &v4_stuns
        } else {
            &v6_stuns
        };
        if !primary_stuns.is_empty()
            && let Some(srflx_addr) = gather_srflx_on_socket(&self.primary.1, primary_stuns).await
            && srflx_addr != self.primary.0
            && let Ok(srflx) = Candidate::server_reflexive(srflx_addr, self.primary.0, "udp")
        {
            info!(
                %srflx_addr,
                local_addr = %self.primary.0,
                "Gathered STUN server-reflexive (srflx) ICE candidate"
            );
            rtc.add_local_candidate(srflx);
            gathered = true;
        }

        // Also gather IPv6 srflx on dual-stack hosts if an IPv6 STUN server was provided.
        if !v6_stuns.is_empty()
            && let Some((v6_local, v6_sock)) = self.extras.iter().find(|(a, _)| a.is_ipv6())
            && let Some(srflx_addr) = gather_srflx_on_socket(v6_sock, &v6_stuns).await
            && srflx_addr != *v6_local
            && let Ok(srflx) = Candidate::server_reflexive(srflx_addr, *v6_local, "udp")
        {
            info!(
                %srflx_addr,
                local_addr = %v6_local,
                "Gathered IPv6 STUN server-reflexive (srflx) ICE candidate"
            );
            rtc.add_local_candidate(srflx);
            gathered = true;
        }

        gathered
    }

    pub(crate) async fn send_to(
        &self,
        source: SocketAddr,
        dest: SocketAddr,
        data: &[u8],
    ) -> std::io::Result<usize> {
        // Exact source match first (multi-NIC / IPv6 socket).
        if source == self.primary.0 && source.is_ipv4() == dest.is_ipv4() {
            return self.primary.1.send_to(data, dest).await;
        }
        for (addr, sock) in &self.extras {
            if *addr == source && addr.is_ipv4() == dest.is_ipv4() {
                return sock.send_to(data, dest).await;
            }
        }
        // Fallback by destination address family (e.g. srflx base candidate).
        if self.primary.0.is_ipv4() == dest.is_ipv4() {
            return self.primary.1.send_to(data, dest).await;
        }
        if let Some((_, sock)) = self
            .extras
            .iter()
            .find(|(a, _)| a.is_ipv4() == dest.is_ipv4())
        {
            return sock.send_to(data, dest).await;
        }
        self.primary.1.send_to(data, dest).await
    }

    /// Receives the next UDP datagram from any bound socket, returning
    /// `(bytes_read, remote_source, local_destination_addr)`.
    ///
    /// Cancellation-safe for use inside `tokio::select!`.
    pub(crate) async fn recv_from(
        &self,
        buf: &mut [u8],
    ) -> std::io::Result<(usize, SocketAddr, SocketAddr)> {
        std::future::poll_fn(|cx| {
            {
                let mut rbuf = tokio::io::ReadBuf::new(buf);
                if let Poll::Ready(res) = self.primary.1.poll_recv_from(cx, &mut rbuf) {
                    return Poll::Ready(res.map(|src| (rbuf.filled().len(), src, self.primary.0)));
                }
            }
            for (local_addr, sock) in &self.extras {
                let mut rbuf = tokio::io::ReadBuf::new(buf);
                if let Poll::Ready(res) = sock.poll_recv_from(cx, &mut rbuf) {
                    return Poll::Ready(res.map(|src| (rbuf.filled().len(), src, *local_addr)));
                }
            }
            Poll::Pending
        })
        .await
    }
}

/// Decodes RFC 5389 `XOR-MAPPED-ADDRESS` (0x0020) or `MAPPED-ADDRESS` (0x0001) for both IPv4
/// (`family == 0x01`) and IPv6 (`family == 0x02`).
pub(crate) fn decode_stun_mapped_attr(
    attr_type: u16,
    val: &[u8],
    magic_cookie: u32,
    txn_id: &[u8; 12],
) -> Option<SocketAddr> {
    if val.len() < 4 {
        return None;
    }
    let family = val[1];
    let raw_port = u16::from_be_bytes([val[2], val[3]]);
    match (attr_type, family) {
        (0x0020, 0x01) if val.len() >= 8 => {
            let xport = raw_port ^ ((magic_cookie >> 16) as u16);
            let xip = u32::from_be_bytes([val[4], val[5], val[6], val[7]]) ^ magic_cookie;
            Some(SocketAddr::new(IpAddr::V4(Ipv4Addr::from(xip)), xport))
        }
        (0x0001, 0x01) if val.len() >= 8 => {
            let ip = Ipv4Addr::new(val[4], val[5], val[6], val[7]);
            Some(SocketAddr::new(IpAddr::V4(ip), raw_port))
        }
        (0x0020, 0x02) if val.len() >= 20 => {
            let xport = raw_port ^ ((magic_cookie >> 16) as u16);
            let mut mask = [0u8; 16];
            mask[0..4].copy_from_slice(&magic_cookie.to_be_bytes());
            mask[4..16].copy_from_slice(txn_id);
            let mut ip_bytes = [0u8; 16];
            for i in 0..16 {
                ip_bytes[i] = val[4 + i] ^ mask[i];
            }
            Some(SocketAddr::new(IpAddr::V6(Ipv6Addr::from(ip_bytes)), xport))
        }
        (0x0001, 0x02) if val.len() >= 20 => {
            let mut ip_bytes = [0u8; 16];
            ip_bytes.copy_from_slice(&val[4..20]);
            Some(SocketAddr::new(
                IpAddr::V6(Ipv6Addr::from(ip_bytes)),
                raw_port,
            ))
        }
        _ => None,
    }
}

/// Sends an RFC 5389 STUN Binding Request from `socket` to each STUN/TURN server address
/// until a `XOR-MAPPED-ADDRESS` (or `MAPPED-ADDRESS`) public IPv4/IPv6 socket address is returned.
pub(crate) async fn gather_srflx_on_socket(
    socket: &UdpSocket,
    stun_servers: &[SocketAddr],
) -> Option<SocketAddr> {
    const MAGIC_COOKIE: u32 = 0x2112_A442;
    if stun_servers.is_empty() {
        return None;
    }
    let txn_id = crate::turn::gen_txn_id(0);

    let mut req = [0u8; 20];
    req[0..2].copy_from_slice(&0x0001_u16.to_be_bytes()); // Binding Request
    req[2..4].copy_from_slice(&0x0000_u16.to_be_bytes()); // Length = 0
    req[4..8].copy_from_slice(&MAGIC_COOKIE.to_be_bytes());
    req[8..20].copy_from_slice(&txn_id);

    for &srv in stun_servers {
        let _ = socket.send_to(&req, srv).await;
    }

    let mut buf = [0u8; 512];
    let deadline = tokio::time::Instant::now() + std::time::Duration::from_millis(1200);
    while tokio::time::Instant::now() < deadline {
        let remain = deadline.saturating_duration_since(tokio::time::Instant::now());
        let Ok(Ok((n, _from))) = tokio::time::timeout(remain, socket.recv_from(&mut buf)).await
        else {
            break;
        };
        if n < 20 {
            continue;
        }
        let msg_type = u16::from_be_bytes([buf[0], buf[1]]);
        let cookie = u32::from_be_bytes([buf[4], buf[5], buf[6], buf[7]]);
        if msg_type != 0x0101 || cookie != MAGIC_COOKIE || buf[8..20] != txn_id {
            continue;
        }
        let msg_len = u16::from_be_bytes([buf[2], buf[3]]) as usize;
        let end = (20 + msg_len).min(n);
        let mut pos = 20;
        let mut mapped_fallback = None;
        while pos + 4 <= end {
            let attr_type = u16::from_be_bytes([buf[pos], buf[pos + 1]]);
            let attr_len = u16::from_be_bytes([buf[pos + 2], buf[pos + 3]]) as usize;
            pos += 4;
            if pos + attr_len > end {
                break;
            }
            let val = &buf[pos..pos + attr_len];
            if attr_type == 0x0020
                && let Some(addr) = decode_stun_mapped_attr(attr_type, val, MAGIC_COOKIE, &txn_id)
            {
                return Some(addr);
            } else if attr_type == 0x0001
                && let Some(addr) = decode_stun_mapped_attr(attr_type, val, MAGIC_COOKIE, &txn_id)
            {
                mapped_fallback = Some(addr);
            }
            pos += (attr_len + 3) & !3;
        }
        if mapped_fallback.is_some() {
            return mapped_fallback;
        }
    }
    None
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn decodes_rfc5389_ipv4_and_ipv6_xor_mapped_address() {
        const MAGIC: u32 = 0x2112_A442;
        let txn: [u8; 12] = [1, 2, 3, 4, 5, 6, 7, 8, 9, 10, 11, 12];

        // IPv4
        let v4_ip = Ipv4Addr::new(203, 0, 113, 42);
        let v4_port: u16 = 54321;
        let mut v4_val = [0u8; 8];
        v4_val[1] = 0x01;
        v4_val[2..4].copy_from_slice(&(v4_port ^ ((MAGIC >> 16) as u16)).to_be_bytes());
        v4_val[4..8].copy_from_slice(&(u32::from(v4_ip) ^ MAGIC).to_be_bytes());
        assert_eq!(
            decode_stun_mapped_attr(0x0020, &v4_val, MAGIC, &txn),
            Some(SocketAddr::new(IpAddr::V4(v4_ip), v4_port))
        );

        // IPv6
        let v6_ip: Ipv6Addr = "2001:db8:85a3::8a2e:370:7334".parse().unwrap();
        let v6_port: u16 = 49152;
        let mut mask = [0u8; 16];
        mask[0..4].copy_from_slice(&MAGIC.to_be_bytes());
        mask[4..16].copy_from_slice(&txn);
        let mut v6_val = [0u8; 20];
        v6_val[1] = 0x02;
        v6_val[2..4].copy_from_slice(&(v6_port ^ ((MAGIC >> 16) as u16)).to_be_bytes());
        let raw_v6 = v6_ip.octets();
        for i in 0..16 {
            v6_val[4 + i] = raw_v6[i] ^ mask[i];
        }
        assert_eq!(
            decode_stun_mapped_attr(0x0020, &v6_val, MAGIC, &txn),
            Some(SocketAddr::new(IpAddr::V6(v6_ip), v6_port))
        );
    }
}
