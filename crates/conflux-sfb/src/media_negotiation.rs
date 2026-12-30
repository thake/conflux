use base64::Engine;
use base64::engine::general_purpose::STANDARD as B64;
use rand::RngCore;
use serde::{Deserialize, Serialize};

/// Single MRAS ([MS-TURN]) relay endpoint from UCWA `mediaRelayAccessToken`.
#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct MediaRelayEndpoint {
    pub host_name: String,
    #[serde(default)]
    pub udp_port: Option<u16>,
    #[serde(default)]
    pub tcp_port: Option<u16>,
    #[serde(default)]
    pub location: Option<String>,
}

/// UCWA 2.0 `mediaRelayAccessToken` response (MRAS TURN credentials).
#[derive(Clone, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct MediaRelayAccessToken {
    pub username: String,
    pub password: String,
    #[serde(default = "default_duration")]
    pub duration: u64,
    #[serde(default)]
    pub relays: Vec<MediaRelayEndpoint>,
}

impl std::fmt::Debug for MediaRelayAccessToken {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("MediaRelayAccessToken")
            .field("username", &self.username)
            .field("password", &"[REDACTED]")
            .field("duration", &self.duration)
            .field("relays", &self.relays)
            .finish()
    }
}

fn default_duration() -> u64 {
    480
}

/// UCWA 2.0 `mediaPolicies` summary (bitrate limits & VbSS/video permissions).
#[derive(Debug, Clone, Default, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct MediaPolicies {
    #[serde(default)]
    pub allow_ip_audio: Option<bool>,
    #[serde(default)]
    pub allow_ip_video: Option<bool>,
    #[serde(default)]
    pub max_video_rate_allowed: Option<String>,
    #[serde(default)]
    pub raw: serde_json::Value,
}

/// Legacy single-relay helper kept for backward compatibility.
#[derive(Clone, Serialize, Deserialize)]
pub struct TurnCredentials {
    pub server_fqdn: String,
    pub udp_port: u16,
    pub tcp_port: u16,
    pub username: String,
    pub password: String,
    pub duration_secs: u64,
}

impl std::fmt::Debug for TurnCredentials {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("TurnCredentials")
            .field("server_fqdn", &self.server_fqdn)
            .field("udp_port", &self.udp_port)
            .field("tcp_port", &self.tcp_port)
            .field("username", &self.username)
            .field("password", &"[REDACTED]")
            .field("duration_secs", &self.duration_secs)
            .finish()
    }
}

/// 30-byte SDES-SRTP master key (16 bytes) + master salt (14 bytes) for `AES_CM_128_HMAC_SHA1_80`.
#[derive(Clone, PartialEq, Eq, zeroize::Zeroize, zeroize::ZeroizeOnDrop)]
pub struct SrtpKeyMaterial {
    pub raw: [u8; 30],
}

impl std::fmt::Debug for SrtpKeyMaterial {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("SrtpKeyMaterial")
            .field("raw", &"[REDACTED 30B]")
            .finish()
    }
}

impl SrtpKeyMaterial {
    /// Generates cryptographically random 30-byte SRTP key+salt material.
    pub fn generate() -> Self {
        let mut raw = [0u8; 30];
        rand::rng().fill_bytes(&mut raw);
        Self { raw }
    }

    /// Base64 encoding for SDP `a=crypto:1 AES_CM_128_HMAC_SHA1_80 inline:<b64>`.
    pub fn to_sdp_inline_base64(&self) -> String {
        B64.encode(self.raw)
    }

    /// Decodes an SDP `inline:<base64>` key string back to 30 bytes.
    pub fn from_sdp_inline_base64(b64: &str) -> Option<Self> {
        let trimmed = b64.split('|').next()?.trim();
        let bytes = B64.decode(trimmed).ok()?;
        if bytes.len() != 30 {
            return None;
        }
        let mut raw = [0u8; 30];
        raw.copy_from_slice(&bytes);
        Some(Self { raw })
    }

    /// Lowercase hex string (60 hex chars) used by GStreamer `srtpenc` / `srtpdec` caps.
    pub fn to_hex(&self) -> String {
        let mut out = String::with_capacity(60);
        for b in self.raw {
            use std::fmt::Write;
            let _ = write!(&mut out, "{b:02x}");
        }
        out
    }
}

/// MS-ICE2 candidate representation.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct IceCandidate {
    pub foundation: String,
    pub component_id: u8,
    pub transport: String,
    pub priority: u32,
    pub ip: String,
    pub port: u16,
    pub cand_type: String,
}

impl IceCandidate {
    pub fn host_udp(ip: impl Into<String>, port: u16) -> Self {
        Self {
            foundation: "1".into(),
            component_id: 1,
            transport: "UDP".into(),
            priority: 2130706431,
            ip: ip.into(),
            port,
            cand_type: "host".into(),
        }
    }

    pub fn to_sdp_line(&self) -> String {
        format!(
            "a=candidate:{} {} {} {} {} {} typ {}",
            self.foundation,
            self.component_id,
            self.transport,
            self.priority,
            self.ip,
            self.port,
            self.cand_type
        )
    }
}

/// Supported SfB audio/video/screen-sharing modalities.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
pub enum MediaModality {
    Audio,
    Video,
    /// Video-Based Screen Sharing (H.264 over SRTP, SfB 2016/2019/SE).
    VbssScreenShare,
    /// Legacy [MS-CONFAS] RDP Application Sharing.
    RdpAppShare,
}

/// SDP offer/answer exchange payload sent over UCWA / SIP [MS-CONFAV].
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct MediaNegotiationRequest {
    pub modality: MediaModality,
    pub sdp_offer: String,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct MediaNegotiationResponse {
    pub modality: MediaModality,
    pub sdp_answer: String,
    pub turn_credentials: Option<TurnCredentials>,
}

/// Parsed fields from a remote SfB A/V MCU SDP answer.
#[derive(Debug, Clone)]
pub struct ParsedSdpAnswer {
    pub remote_ip: String,
    pub remote_port: u16,
    pub payload_types: Vec<u8>,
    pub remote_srtp_key: Option<SrtpKeyMaterial>,
    pub ice_ufrag: Option<String>,
    pub ice_pwd: Option<String>,
    pub ssrc_range_start: Option<u32>,
    pub candidates: Vec<IceCandidate>,
}

impl ParsedSdpAnswer {
    /// Returns the Edge A/V MCU's passive TCP relay candidate (`tcp-pass`, component 1) if advertised.
    pub fn tcp_pass_relay_endpoint(&self) -> Option<(String, u16)> {
        self.candidates
            .iter()
            .find(|c| {
                c.component_id == 1
                    && c.transport.eq_ignore_ascii_case("tcp-pass")
                    && c.cand_type == "relay"
            })
            .map(|c| (c.ip.clone(), c.port))
    }
}

/// Generates an `[MS-SDPEXT]` / `[MS-ICE2]` + SDES-SRTP SDP offer for SfB A/V MCU Audio (`G.722` / `PCMU` / `PCMA`).
pub fn build_audio_sdp_offer(
    session_id: &str,
    local_ip: &str,
    rtp_port: u16,
    srtp_key_b64: &str,
) -> String {
    let rtcp_port = rtp_port.saturating_add(1);
    let cand_rtp = IceCandidate::host_udp(local_ip, rtp_port).to_sdp_line();
    let cand_rtcp = IceCandidate {
        foundation: "1".into(),
        component_id: 2,
        transport: "UDP".into(),
        priority: 2130706430,
        ip: local_ip.into(),
        port: rtcp_port,
        cand_type: "host".into(),
    }
    .to_sdp_line();
    let cand_tcp_act = IceCandidate {
        foundation: "2".into(),
        component_id: 1,
        transport: "tcp-act".into(),
        priority: 1684797439,
        ip: local_ip.into(),
        port: rtp_port,
        cand_type: "host".into(),
    }
    .to_sdp_line();
    let mut ice_rand = [0u8; 21];
    rand::rng().fill_bytes(&mut ice_rand);
    let ice_ufrag: String = ice_rand[..4]
        .iter()
        .map(|b| {
            b"abcdefghijklmnopqrstuvwxyzABCDEFGHIJKLMNOPQRSTUVWXYZ0123456789"[(*b as usize) % 62]
                as char
        })
        .collect();
    let ice_pwd: String = ice_rand[4..21]
        .iter()
        .map(|b| {
            b"abcdefghijklmnopqrstuvwxyzABCDEFGHIJKLMNOPQRSTUVWXYZ0123456789+/"[(*b as usize) % 64]
                as char
        })
        .collect();
    // Ensure RFC 5245 minimum 22-char ice-pwd by padding with 6 more random chars
    let mut ice_pad = [0u8; 6];
    rand::rng().fill_bytes(&mut ice_pad);
    let ice_pwd = format!(
        "{ice_pwd}{}",
        ice_pad
            .iter()
            .map(
                |b| b"abcdefghijklmnopqrstuvwxyzABCDEFGHIJKLMNOPQRSTUVWXYZ0123456789+/"
                    [(*b as usize) % 64] as char
            )
            .collect::<String>()
    );
    let ip_ver = if local_ip.contains(':') { "IP6" } else { "IP4" };
    format!(
        "v=0\r\n\
         o=- {session_id} 1 IN {ip_ver} {local_ip}\r\n\
         s=session\r\n\
         c=IN {ip_ver} {local_ip}\r\n\
         b=CT:99980\r\n\
         t=0 0\r\n\
         m=audio {rtp_port} RTP/SAVP 9 0 8 101\r\n\
         a=rtcp:{rtcp_port}\r\n\
         a=label:main-audio\r\n\
         a=ice-ufrag:{ice_ufrag}\r\n\
         a=ice-pwd:{ice_pwd}\r\n\
         {cand_rtp}\r\n\
         {cand_rtcp}\r\n\
         {cand_tcp_act}\r\n\
         a=crypto:1 AES_CM_128_HMAC_SHA1_80 inline:{srtp_key_b64}|2^31|1:1\r\n\
         a=cryptoscale:1 client AES_CM_128_HMAC_SHA1_80 inline:{srtp_key_b64}|2^31|1:1\r\n\
         a=rtpmap:9 G722/8000\r\n\
         a=rtpmap:0 PCMU/8000\r\n\
         a=rtpmap:8 PCMA/8000\r\n\
         a=rtpmap:101 telephone-event/8000\r\n\
         a=ptime:20\r\n\
         a=sendrecv\r\n"
    )
}

/// Generates an MS-ICE2 + SDES-SRTP SDP offer for Video or VbSS Screen Sharing (`H.264`).
pub fn build_video_sdp_offer(
    session_id: &str,
    local_ip: &str,
    rtp_port: u16,
    srtp_key_b64: &str,
    vbss: bool,
) -> String {
    let cand = IceCandidate::host_udp(local_ip, rtp_port).to_sdp_line();
    let content_attr = if vbss {
        "a=content:applicationsharing\r\n"
    } else {
        "a=content:main\r\n"
    };
    let ip_ver = if local_ip.contains(':') { "IP6" } else { "IP4" };
    format!(
        "v=0\r\n\
         o=- {session_id} 1 IN {ip_ver} {local_ip}\r\n\
         s=session\r\n\
         c=IN {ip_ver} {local_ip}\r\n\
         t=0 0\r\n\
         m=video {rtp_port} RTP/SAVP 122 96\r\n\
         {content_attr}\
         a=rtpmap:122 X-H264UC/90000\r\n\
         a=rtpmap:96 H264/90000\r\n\
         a=fmtp:96 profile-level-id=42e01f;packetization-mode=1\r\n\
         a=crypto:1 AES_CM_128_HMAC_SHA1_80 inline:{srtp_key_b64}\r\n\
         {cand}\r\n\
         a=sendrecv\r\n"
    )
}

/// Parsed fields for a single `m=` section (`audio` or `video`) in a remote SfB A/V MCU SDP answer.
#[derive(Debug, Clone)]
pub struct ParsedSdpMediaSection {
    pub media_type: String,
    pub content: Option<String>,
    pub remote_ip: String,
    pub remote_port: u16,
    pub payload_types: Vec<u8>,
    pub remote_srtp_key: Option<SrtpKeyMaterial>,
    pub ice_ufrag: Option<String>,
    pub ice_pwd: Option<String>,
    pub ssrc_range_start: Option<u32>,
    pub candidates: Vec<IceCandidate>,
}

/// Parses every `m=audio` / `m=video` media section from a multi-stream SfB A/V MCU SDP answer.
pub fn parse_sdp_sections(sdp: &str) -> Vec<ParsedSdpMediaSection> {
    let mut session_ip: Option<String> = None;
    let mut sections: Vec<ParsedSdpMediaSection> = Vec::new();

    for raw_line in sdp.lines() {
        let line = raw_line.trim();
        if line.starts_with("m=audio ") || line.starts_with("m=video ") {
            let parts: Vec<&str> = line.split_whitespace().collect();
            if parts.len() >= 4 {
                let media_type = parts[0].trim_start_matches("m=").to_string();
                let port = parts[1].parse::<u16>().unwrap_or(0);
                let mut payload_types = Vec::new();
                for pt in &parts[3..] {
                    if let Ok(n) = pt.parse::<u8>() {
                        payload_types.push(n);
                    }
                }
                sections.push(ParsedSdpMediaSection {
                    media_type,
                    content: None,
                    remote_ip: session_ip.clone().unwrap_or_default(),
                    remote_port: port,
                    payload_types,
                    remote_srtp_key: None,
                    ice_ufrag: None,
                    ice_pwd: None,
                    ssrc_range_start: None,
                    candidates: Vec::new(),
                });
            }
            continue;
        }

        if let Some(rest) = line
            .strip_prefix("c=IN IP4 ")
            .or_else(|| line.strip_prefix("c=IN IP6 "))
        {
            let ip = rest.split('/').next().unwrap_or(rest).trim().to_string();
            if let Some(sec) = sections.last_mut() {
                sec.remote_ip = ip;
            } else {
                session_ip = Some(ip);
            }
        } else if let Some(sec) = sections.last_mut() {
            if let Some(c) = line.strip_prefix("a=content:") {
                sec.content = Some(c.trim().to_string());
            } else if let Some(rest) = line
                .strip_prefix("a=crypto:")
                .or_else(|| line.strip_prefix("a=cryptoscale:"))
            {
                if let Some(inline_idx) = rest.find("inline:") {
                    let key_part = &rest[inline_idx + "inline:".len()..];
                    let token = key_part.split_whitespace().next().unwrap_or("");
                    if let Some(k) = SrtpKeyMaterial::from_sdp_inline_base64(token) {
                        sec.remote_srtp_key = Some(k);
                    }
                }
            } else if let Some(u) = line.strip_prefix("a=ice-ufrag:") {
                sec.ice_ufrag = Some(u.trim().to_string());
            } else if let Some(p) = line.strip_prefix("a=ice-pwd:") {
                sec.ice_pwd = Some(p.trim().to_string());
            } else if let Some(r) = line.strip_prefix("a=x-ssrc-range:") {
                if let Some(first) = r.trim().split('-').next() {
                    sec.ssrc_range_start = first.parse::<u32>().ok();
                }
            } else if let Some(rest) = line.strip_prefix("a=candidate:") {
                let parts: Vec<&str> = rest.split_whitespace().collect();
                if parts.len() >= 8
                    && let (Ok(comp), Ok(prio), Ok(port)) = (
                        parts[1].parse::<u8>(),
                        parts[3].parse::<u32>(),
                        parts[5].parse::<u16>(),
                    )
                {
                    sec.candidates.push(IceCandidate {
                        foundation: parts[0].to_string(),
                        component_id: comp,
                        transport: parts[2].to_string(),
                        priority: prio,
                        ip: parts[4].to_string(),
                        port,
                        cand_type: parts[7].to_string(),
                    });
                }
            }
        }
    }

    for sec in &mut sections {
        if let Some(relay) = sec.candidates.iter().find(|c| {
            c.component_id == 1 && c.transport.eq_ignore_ascii_case("UDP") && c.cand_type == "relay"
        }) {
            sec.remote_ip = relay.ip.clone();
            sec.remote_port = relay.port;
        }
    }

    sections
}

/// Parses a remote SDP answer to extract connection IP/port, SDES-SRTP key, and ICE candidates.
pub fn parse_sdp_answer(sdp: &str) -> Option<ParsedSdpAnswer> {
    let mut remote_ip = None;
    let mut remote_port = None;
    let mut payload_types = Vec::new();
    let mut remote_srtp_key = None;
    let mut ice_ufrag = None;
    let mut ice_pwd = None;
    let mut candidates = Vec::new();

    for raw_line in sdp.lines() {
        let line = raw_line.trim();
        if let Some(rest) = line
            .strip_prefix("c=IN IP4 ")
            .or_else(|| line.strip_prefix("c=IN IP6 "))
        {
            remote_ip = Some(rest.split('/').next().unwrap_or(rest).trim().to_string());
        } else if line.starts_with("m=audio ")
            || line.starts_with("m=video ")
            || line.starts_with("m=applicationsharing ")
        {
            let parts: Vec<&str> = line.split_whitespace().collect();
            if parts.len() >= 4 {
                remote_port = parts[1].parse::<u16>().ok();
                for pt in &parts[3..] {
                    if let Ok(n) = pt.parse::<u8>() {
                        payload_types.push(n);
                    }
                }
            }
        } else if let Some(rest) = line
            .strip_prefix("a=crypto:")
            .or_else(|| line.strip_prefix("a=cryptoscale:"))
        {
            if let Some(inline_idx) = rest.find("inline:") {
                let key_part = &rest[inline_idx + "inline:".len()..];
                let token = key_part.split_whitespace().next().unwrap_or("");
                if let Some(k) = SrtpKeyMaterial::from_sdp_inline_base64(token) {
                    remote_srtp_key = Some(k);
                }
            }
        } else if let Some(u) = line.strip_prefix("a=ice-ufrag:") {
            ice_ufrag = Some(u.trim().to_string());
        } else if let Some(p) = line.strip_prefix("a=ice-pwd:") {
            ice_pwd = Some(p.trim().to_string());
        } else if let Some(rest) = line.strip_prefix("a=candidate:") {
            let parts: Vec<&str> = rest.split_whitespace().collect();
            if parts.len() >= 8
                && let (Ok(comp), Ok(prio), Ok(port)) = (
                    parts[1].parse::<u8>(),
                    parts[3].parse::<u32>(),
                    parts[5].parse::<u16>(),
                )
            {
                candidates.push(IceCandidate {
                    foundation: parts[0].to_string(),
                    component_id: comp,
                    transport: parts[2].to_string(),
                    priority: prio,
                    ip: parts[4].to_string(),
                    port,
                    cand_type: parts[7].to_string(),
                });
            }
        }
    }

    let mut parsed = ParsedSdpAnswer {
        remote_ip: remote_ip?,
        remote_port: remote_port?,
        payload_types,
        remote_srtp_key,
        ice_ufrag,
        ice_pwd,
        ssrc_range_start: None,
        candidates,
    };

    // If the SfB A/V MCU advertised a public UDP `typ relay` candidate for component 1 (RTP),
    // prefer that over the internal `c=IN IP4` private host address.
    if let Some(relay) = parsed.candidates.iter().find(|c| {
        c.component_id == 1 && c.transport.eq_ignore_ascii_case("UDP") && c.cand_type == "relay"
    }) {
        parsed.remote_ip = relay.ip.clone();
        parsed.remote_port = relay.port;
    }

    Some(parsed)
}

/// Role in a Skype for Business RDP `applicationSharing` session.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum AppSharingRole {
    Viewer,
    Sharer,
}

impl AppSharingRole {
    pub fn as_sdp_str(self) -> &'static str {
        match self {
            AppSharingRole::Viewer => "viewer",
            AppSharingRole::Sharer => "sharer",
        }
    }
}

/// Builds an SDP offer for Skype for Business RDP `applicationSharing` (`viewer` or `sharer` role,
/// `TCP/RTP/SAVP 127` `x-data/90000`, `AES_CM_128_HMAC_SHA1_80` with 1-byte MKI `|1:1`).
#[allow(clippy::too_many_arguments)]
pub fn build_application_sharing_sdp_offer(
    local_ip: &str,
    public_ip: Option<&str>,
    local_port: u16,
    ice_ufrag: &str,
    ice_pwd: &str,
    local_srtp_key: &SrtpKeyMaterial,
    sdp_version: u32,
    remote_candidate: Option<(&str, u16)>,
    prflx_candidate: Option<(&str, u16, u16)>,
    role: AppSharingRole,
) -> String {
    let key_b64 = local_srtp_key.to_sdp_inline_base64();
    let role_str = role.as_sdp_str();
    let (conn_ip, media_port, cand_lines) = if let Some((pip, pport, rport)) = prflx_candidate {
        (
            pip,
            pport,
            format!(
                "a=candidate:8 1 TCP-ACT 1852570879 {pip} {pport} typ prflx raddr {local_ip} rport {rport}\r\n"
            ),
        )
    } else {
        let cip = public_ip.unwrap_or(local_ip);
        let srflx = match public_ip {
            Some(pub_ip) if pub_ip != local_ip => format!(
                "a=candidate:2 1 TCP-ACT 1852570879 {pub_ip} {local_port} typ srflx raddr {local_ip} rport {local_port}\r\n"
            ),
            _ => String::new(),
        };
        (
            cip,
            local_port,
            format!(
                "a=candidate:1 1 TCP-ACT 2121006591 {local_ip} {local_port} typ host\r\n{srflx}"
            ),
        )
    };
    let (connection_attr, remote_cand_line) = match remote_candidate {
        Some((rip, rport)) => (
            "a=connection:existing",
            format!("a=remote-candidates:1 {rip} {rport} 2 {rip} {rport}\r\n"),
        ),
        None => ("a=connection:new", String::new()),
    };
    let ip_ver = if conn_ip.contains(':') { "IP6" } else { "IP4" };
    format!(
        "v=0\r\n\
         o=- 0 {sdp_version} IN {ip_ver} {conn_ip}\r\n\
         s=session\r\n\
         c=IN {ip_ver} {conn_ip}\r\n\
         b=CT:53980\r\n\
         t=0 0\r\n\
         m=applicationsharing {media_port} TCP/RTP/SAVP 127\r\n\
         a=ice-ufrag:{ice_ufrag}\r\n\
         a=ice-pwd:{ice_pwd}\r\n\
         {cand_lines}\
         a=crypto:2 AES_CM_128_HMAC_SHA1_80 inline:{key_b64}|2^31|1:1\r\n\
         {remote_cand_line}\
         a=setup:active\r\n\
         {connection_attr}\r\n\
         a=mid:1\r\n\
         a=rtpmap:127 x-data/90000\r\n\
         a=rtcp-mux\r\n\
         a=extmap:1 http:\\\\www.webrtc.org\\experiments\\rtp-hdrext\\abs-send-time\r\n\
         a=x-bwealgorithm:packetpair\r\n\
         a=x-applicationsharing-session-id:1\r\n\
         a=x-applicationsharing-role:{role_str}\r\n\
         a=x-applicationsharing-media-type:rdp\r\n"
    )
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn roundtrips_srtp_key_material_and_sdp() {
        let key = SrtpKeyMaterial::generate();
        let b64 = key.to_sdp_inline_base64();
        assert_eq!(
            SrtpKeyMaterial::from_sdp_inline_base64(&b64),
            Some(key.clone())
        );
        assert_eq!(key.to_hex().len(), 60);

        let sdp = build_audio_sdp_offer("42", "10.0.0.5", 50004, &b64);
        let parsed = parse_sdp_answer(&sdp).unwrap();
        assert_eq!(parsed.remote_ip, "10.0.0.5");
        assert_eq!(parsed.remote_port, 50004);
        assert_eq!(parsed.remote_srtp_key, Some(key));
        assert_eq!(parsed.candidates.len(), 3);
        assert_eq!(parsed.candidates[0].port, 50004);
        assert_eq!(parsed.candidates[1].port, 50005);
        assert_eq!(parsed.candidates[2].transport, "tcp-act");
    }

    #[test]
    fn builds_vbss_video_sdp_offer() {
        let key = SrtpKeyMaterial::generate();
        let sdp =
            build_video_sdp_offer("99", "127.0.0.1", 50010, &key.to_sdp_inline_base64(), true);
        assert!(sdp.contains("a=content:applicationsharing"));
        assert!(sdp.contains("X-H264UC/90000"));
        assert!(sdp.contains("H264/90000"));
    }

    #[test]
    fn parses_sfb_2019_multiplexed_gallery_video_and_rejected_sections() {
        let key = SrtpKeyMaterial::generate();
        let b64 = key.to_sdp_inline_base64();
        let sdp = format!(
            "v=0\r\n\
             o=- 0 2 IN IP4 198.51.100.10\r\n\
             s=session\r\n\
             c=IN IP4 198.51.100.10\r\n\
             t=0 0\r\n\
             m=audio 50004 RTP/SAVP 9 0\r\n\
             a=ice-ufrag:audu\r\n\
             a=ice-pwd:audpwd1234567890123456\r\n\
             a=crypto:2 AES_CM_128_HMAC_SHA1_80 inline:{b64}|2^31|1:1\r\n\
             a=x-candidate-ipv6:1 1 UDP 2130706431 2001:db8::1 50004 typ host\r\n\
             a=candidate:1 1 UDP 2130706431 198.51.100.10 50004 typ relay raddr 10.0.0.1 rport 50004\r\n\
             m=video 50020 RTP/SAVP 122 121\r\n\
             a=label:main-video\r\n\
             a=x-ssrc-range:4828-4927\r\n\
             a=crypto:2 AES_CM_128_HMAC_SHA1_80 inline:{b64}|2^31|1:1\r\n\
             m=video 50020 RTP/SAVP 122\n\
             a=label:main-video\n\
             a=x-ssrc-range:4928-5027\n\
             a=recvonly\n\
             m=video 0 RTP/SAVP 122\r\n\
             a=label:main-video\r\n\
             a=x-ssrc-range:5028-5127\r\n"
        );
        let sections = parse_sdp_sections(&sdp);
        assert_eq!(sections.len(), 4);
        assert_eq!(sections[0].media_type, "audio");
        assert_eq!(sections[0].remote_srtp_key, Some(key.clone()));

        let active_videos: Vec<_> = sections
            .iter()
            .filter(|s| s.media_type == "video" && s.remote_port > 0)
            .collect();
        assert_eq!(active_videos.len(), 2);
        assert_eq!(active_videos[0].ssrc_range_start, Some(4828));
        assert_eq!(active_videos[0].payload_types, vec![122, 121]);
        assert_eq!(active_videos[1].ssrc_range_start, Some(4928));
        assert_eq!(sections[3].remote_port, 0);
    }

    #[test]
    fn parses_sfb_appsharing_tcp_pass_relay_endpoint() {
        let key = SrtpKeyMaterial::generate();
        let b64 = key.to_sdp_inline_base64();
        let sdp = format!(
            "v=0\r\n\
             o=- 0 1 IN IP4 203.0.113.5\r\n\
             s=session\r\n\
             c=IN IP4 203.0.113.5\r\n\
             t=0 0\r\n\
             m=applicationsharing 50443 TCP/RTP/SAVP 127\r\n\
             a=ice-ufrag:asuf\r\n\
             a=ice-pwd:aspwd123456789012345678\r\n\
             a=candidate:1 1 TCP-ACT 100 10.0.0.5 50443 typ host\r\n\
             a=candidate:2 1 TCP-PASS 200 203.0.113.5 50443 typ relay raddr 10.0.0.5 rport 50443\r\n\
             a=crypto:2 AES_CM_128_HMAC_SHA1_80 inline:{b64}|2^31|1:1\r\n\
             a=rtpmap:127 x-data/90000\r\n"
        );
        let parsed = parse_sdp_answer(&sdp).unwrap();
        assert_eq!(
            parsed.tcp_pass_relay_endpoint(),
            Some(("203.0.113.5".to_string(), 50443))
        );
        assert_eq!(parsed.remote_srtp_key, Some(key));
        assert_eq!(parsed.ice_ufrag.as_deref(), Some("asuf"));
    }
}
