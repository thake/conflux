//! Shared STUN (RFC 5389 / `[MS-TURN]`) wire codec and address helpers used by
//! [`crate::turn`], [`crate::ice`], and [`crate::srtp_xdata`].

use hmac::{Hmac, Mac};
use sha1::Sha1;
use sha2::Sha256;
use std::net::{IpAddr, Ipv4Addr, SocketAddr};
use subtle::ConstantTimeEq;

type HmacSha1 = Hmac<Sha1>;
type HmacSha256 = Hmac<Sha256>;

pub const STUN_MAGIC_COOKIE: u32 = 0x2112_A442;

pub const MSG_BINDING_REQUEST: u16 = 0x0001;
pub const MSG_BINDING_SUCCESS: u16 = 0x0101;

pub const ATTR_USERNAME: u16 = 0x0006;
pub const ATTR_MESSAGE_INTEGRITY: u16 = 0x0008;
pub const ATTR_ERROR_CODE: u16 = 0x0009;
pub const ATTR_XOR_MAPPED_ADDRESS: u16 = 0x0020;
pub const ATTR_PRIORITY: u16 = 0x0024;
pub const ATTR_USE_CANDIDATE: u16 = 0x0025;
pub const ATTR_FINGERPRINT: u16 = 0x8028;
pub const ATTR_ICE_CONTROLLING: u16 = 0x802A;
pub const ATTR_MS_VERSION: u16 = 0x8008;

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
    let body_len_u16 = u16::try_from(body.len()).unwrap_or(u16::MAX);
    msg.extend_from_slice(&body_len_u16.to_be_bytes());
    msg.extend_from_slice(&STUN_MAGIC_COOKIE.to_be_bytes());
    msg.extend_from_slice(&tx_id);
    msg.extend_from_slice(&body);

    if let Some((key, use_sha256)) = integrity {
        if use_sha256 {
            let len_with_mi = u16::try_from(body.len() + 36).unwrap_or(u16::MAX);
            msg[2..4].copy_from_slice(&len_with_mi.to_be_bytes());
            let mut mac = HmacSha256::new_from_slice(key).expect("HMAC-SHA256 key");
            mac.update(&msg);
            let digest = mac.finalize().into_bytes();
            append_attr(&mut msg, ATTR_MESSAGE_INTEGRITY, &digest);
        } else {
            let len_with_mi = u16::try_from(body.len() + 24).unwrap_or(u16::MAX);
            msg[2..4].copy_from_slice(&len_with_mi.to_be_bytes());
            let mut mac = HmacSha1::new_from_slice(key).expect("HMAC-SHA1 key");
            mac.update(&msg);
            let digest = mac.finalize().into_bytes();
            append_attr(&mut msg, ATTR_MESSAGE_INTEGRITY, &digest);
        }

        let len_with_fp = u16::try_from(msg.len() - 20 + 8).unwrap_or(u16::MAX);
        msg[2..4].copy_from_slice(&len_with_fp.to_be_bytes());
        let crc = crc32fast::hash(&msg) ^ 0x5354_554e;
        append_attr(&mut msg, ATTR_FINGERPRINT, &crc.to_be_bytes());
    }

    msg
}

/// Cryptographically verifies a STUN `MESSAGE-INTEGRITY` attribute (RFC 5389 §15.4) using
/// constant-time MAC comparison. Returns `false` if the attribute is missing, malformed, or
/// fails HMAC verification.
pub fn verify_stun_integrity(raw_packet: &[u8], key: &[u8], use_sha256: bool) -> bool {
    if raw_packet.len() < 20 {
        return false;
    }
    let msg_len = u16::from_be_bytes([raw_packet[2], raw_packet[3]]) as usize;
    let cookie = u32::from_be_bytes([raw_packet[4], raw_packet[5], raw_packet[6], raw_packet[7]]);
    if cookie != STUN_MAGIC_COOKIE || raw_packet.len() < 20 + msg_len {
        return false;
    }
    let end = 20 + msg_len;
    let mut pos = 20usize;
    let expected_val_len = if use_sha256 { 32 } else { 20 };
    while pos + 4 <= end {
        let attr_start = pos;
        let t = u16::from_be_bytes([raw_packet[pos], raw_packet[pos + 1]]);
        let l = u16::from_be_bytes([raw_packet[pos + 2], raw_packet[pos + 3]]) as usize;
        pos += 4;
        if pos + l > end {
            return false;
        }
        if t == ATTR_MESSAGE_INTEGRITY {
            if l != expected_val_len {
                return false;
            }
            let recv_mac = &raw_packet[pos..pos + l];
            let Ok(len_up_to_mi) = u16::try_from((attr_start - 20) + 4 + expected_val_len) else {
                return false;
            };
            let mut prefix = raw_packet[..attr_start].to_vec();
            prefix[2..4].copy_from_slice(&len_up_to_mi.to_be_bytes());
            return if use_sha256 {
                let Ok(mut mac) = HmacSha256::new_from_slice(key) else {
                    return false;
                };
                mac.update(&prefix);
                let expected = mac.finalize().into_bytes();
                bool::from(expected.as_slice().ct_eq(recv_mac))
            } else {
                let Ok(mut mac) = HmacSha1::new_from_slice(key) else {
                    return false;
                };
                mac.update(&prefix);
                let expected = mac.finalize().into_bytes();
                bool::from(expected.as_slice().ct_eq(recv_mac))
            };
        }
        let pad = (4 - (l % 4)) % 4;
        pos += l + pad;
    }
    false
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

pub fn append_attr(buf: &mut Vec<u8>, attr_type: u16, value: &[u8]) {
    buf.extend_from_slice(&attr_type.to_be_bytes());
    buf.extend_from_slice(&(value.len() as u16).to_be_bytes());
    buf.extend_from_slice(value);
    let pad = (4 - (value.len() % 4)) % 4;
    buf.resize(buf.len() + pad, 0);
}

pub fn encode_xor_address(addr: SocketAddr) -> Vec<u8> {
    encode_xor_address_with_tid(addr, &[0u8; 12])
}

pub fn encode_xor_address_with_tid(addr: SocketAddr, txn_id: &[u8; 12]) -> Vec<u8> {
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
        SocketAddr::V6(v6) => encode_xor_address_v6(v6, STUN_MAGIC_COOKIE, txn_id),
    }
}

pub fn encode_xor_address_v6(
    v6: std::net::SocketAddrV6,
    xor_cookie: u32,
    txn_id: &[u8; 12],
) -> Vec<u8> {
    let xport = v6.port() ^ ((xor_cookie >> 16) as u16);
    let mut mask = [0u8; 16];
    mask[0..4].copy_from_slice(&xor_cookie.to_be_bytes());
    mask[4..16].copy_from_slice(txn_id);
    let mut out = Vec::with_capacity(20);
    out.push(0);
    out.push(0x02);
    out.extend_from_slice(&xport.to_be_bytes());
    let octets = v6.ip().octets();
    for i in 0..16 {
        out.push(octets[i] ^ mask[i]);
    }
    out
}

pub fn decode_xor_address_with_cookie_and_tid(
    val: &[u8],
    xor_cookie: u32,
    txn_id: &[u8; 12],
) -> Option<SocketAddr> {
    if val.len() < 8 {
        return None;
    }
    let xport = u16::from_be_bytes([val[2], val[3]]) ^ ((xor_cookie >> 16) as u16);
    match val[1] {
        0x01 => {
            let xip = u32::from_be_bytes([val[4], val[5], val[6], val[7]]) ^ xor_cookie;
            Some(SocketAddr::new(IpAddr::V4(Ipv4Addr::from(xip)), xport))
        }
        0x02 if val.len() >= 20 => {
            let mut mask = [0u8; 16];
            mask[0..4].copy_from_slice(&xor_cookie.to_be_bytes());
            mask[4..16].copy_from_slice(txn_id);
            let mut ip_bytes = [0u8; 16];
            for i in 0..16 {
                ip_bytes[i] = val[4 + i] ^ mask[i];
            }
            Some(SocketAddr::new(
                IpAddr::V6(std::net::Ipv6Addr::from(ip_bytes)),
                xport,
            ))
        }
        _ => None,
    }
}

pub fn decode_xor_address_with_cookie(val: &[u8], xor_cookie: u32) -> Option<SocketAddr> {
    decode_xor_address_with_cookie_and_tid(val, xor_cookie, &[0u8; 12])
}

pub fn decode_xor_address(val: &[u8]) -> Option<SocketAddr> {
    decode_xor_address_with_cookie(val, STUN_MAGIC_COOKIE)
}

pub fn decode_plain_address(val: &[u8]) -> Option<SocketAddr> {
    if val.len() < 8 {
        return None;
    }
    let port = u16::from_be_bytes([val[2], val[3]]);
    match val[1] {
        0x01 => {
            let ip = Ipv4Addr::new(val[4], val[5], val[6], val[7]);
            Some(SocketAddr::new(IpAddr::V4(ip), port))
        }
        0x02 if val.len() >= 20 => {
            let mut ip_bytes = [0u8; 16];
            ip_bytes.copy_from_slice(&val[4..20]);
            Some(SocketAddr::new(
                IpAddr::V6(std::net::Ipv6Addr::from(ip_bytes)),
                port,
            ))
        }
        _ => None,
    }
}
