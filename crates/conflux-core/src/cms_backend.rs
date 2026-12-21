//! Cisco Meeting Server (CMS) Web Bridge 3 protocol adapter implementing
//! [`MeetingProvider`] and [`MeetingBackend`].
//!
//! Enables Conflux to join any Cisco Meeting Server Web Bridge 3 meeting via:
//! - `https://<host>/invited.sf?id=<callId>&secret=<secret>`
//! - `https://<host>/<locale>/meeting/<callId>?passcode=<passcode>`
//! - `https://<host>/meeting/<callId>` (or SIP URI paths / `cms://...`)
//!
//! Media uses Conflux's shared protocol-independent WebRTC (`str0m`) + GStreamer stack:
//! - Unified Plan 3-transceiver offer (Main audio, Main camera video, Extended presentation video)
//! - Adaptive video quality (`str0m` TWCC/REMB BWE -> VP8 bitrate scaling)
//! - DeepFilterNet3 AI Studio (default) / RNNoise AI Fast Audio DSP + AEC3
//! - Guided-Filter halo-free virtual backgrounds & blur

use crate::protocol::{
    BackendProbeReport, Capabilities, ConferenceChatMessage, ConferenceEvent,
    ConferenceMediaBridge, ConferenceParticipant, ConferenceRole, ConferenceState, CoreError,
    CoreResult, MeetingBackend, MeetingProvider, ModeratorController, ScreenAudioMode,
    WebRtcMediaCommand,
};
use async_trait::async_trait;
use conflux_cms::client::build_default_stream_selection;
use conflux_cms::{
    CmsClient, CmsError, CmsEvent, CmsIceCandidate, CmsMeetingUrl, CmsOfferStream, CmsParticipant,
    CmsSessionState, CmsStreamPurpose,
};
use conflux_media::webrtc::{
    WebRtcDirection, WebRtcHandle, WebRtcInboundSample, WebRtcOutboundSample, WebRtcPeer,
    WebRtcSessionConfig,
};
use conflux_media::{AdaptiveBitrateConfig, AdaptiveVideoQuality};
use std::collections::HashMap;
use std::net::{IpAddr, Ipv4Addr, SocketAddr};
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering};
use std::time::Duration;
use tokio::sync::{Mutex, broadcast, mpsc};
use tracing::{info, warn};

pub fn cms_capabilities(is_moderator: bool) -> Capabilities {
    Capabilities {
        audio: true,
        video: true,
        screenshare: true,
        share_screen_audio: true,
        chat: true,
        private_chat: false,
        typing_indicator: false,
        breakout_rooms: false,
        breakout_control: false,
        presentation_view: false,
        whiteboard_draw: false,
        raise_hand: true,
        reactions: false,
        polls: false,
        poll_control: false,
        poll_publish: false,
        poll_cancel: false,
        moderator_controls: is_moderator,
        assign_presenter: is_moderator,
    }
}

struct CmsModeratorAdapter {
    client: Arc<Mutex<Option<Arc<CmsClient>>>>,
    participants: Arc<Mutex<HashMap<String, ConferenceParticipant>>>,
}

#[async_trait]
impl ModeratorController for CmsModeratorAdapter {
    async fn mute_participant(&self, user_id: &str, muted: bool) -> CoreResult<()> {
        let client = self
            .client
            .lock()
            .await
            .clone()
            .ok_or(CoreError::NotConnected)?;
        client
            .mute_participant(user_id, muted)
            .await
            .map_err(map_cms_error)
    }

    async fn mute_all(&self, except_presenters: bool) -> CoreResult<()> {
        let client = self
            .client
            .lock()
            .await
            .clone()
            .ok_or(CoreError::NotConnected)?;
        let self_guid = client.self_participant_guid().await;
        let targets: Vec<String> = self
            .participants
            .lock()
            .await
            .values()
            .filter(|p| {
                p.id != self_guid
                    && (!except_presenters
                        || !matches!(
                            p.role,
                            ConferenceRole::Organizer | ConferenceRole::Presenter
                        ))
            })
            .map(|p| p.id.clone())
            .collect();
        let mut first_err: Option<CoreError> = None;
        for guid in targets {
            if let Err(e) = client.mute_participant(&guid, true).await
                && first_err.is_none()
            {
                first_err = Some(map_cms_error(e));
            }
        }
        if let Some(err) = first_err {
            return Err(err);
        }
        Ok(())
    }

    async fn admit_guest(&self, user_id: &str, allow: bool) -> CoreResult<()> {
        let client = self
            .client
            .lock()
            .await
            .clone()
            .ok_or(CoreError::NotConnected)?;
        client
            .admit_lobby_participant(user_id, allow)
            .await
            .map_err(map_cms_error)
    }

    async fn kick_participant(&self, user_id: &str) -> CoreResult<()> {
        let client = self
            .client
            .lock()
            .await
            .clone()
            .ok_or(CoreError::NotConnected)?;
        client
            .remove_participant(user_id)
            .await
            .map_err(map_cms_error)
    }

    async fn assign_presenter(&self, user_id: &str) -> CoreResult<()> {
        let client = self
            .client
            .lock()
            .await
            .clone()
            .ok_or(CoreError::NotConnected)?;
        client
            .set_participant_important(user_id, true)
            .await
            .map_err(map_cms_error)
    }
}

pub struct CmsProvider;

impl MeetingProvider for CmsProvider {
    fn protocol_id(&self) -> &'static str {
        "cms"
    }

    fn display_name(&self) -> &'static str {
        "Cisco Meeting Server"
    }

    fn capabilities(&self) -> Capabilities {
        cms_capabilities(false)
    }

    fn matches_url(&self, url: &str) -> u8 {
        CmsMeetingUrl::match_score(url)
    }

    fn create_backend(&self) -> CoreResult<Box<dyn MeetingBackend>> {
        Ok(Box::new(CmsBackend::new()))
    }
}

struct CmsActivePeer {
    handle: WebRtcHandle,
    audio_mid: Option<String>,
    video_mid: Option<String>,
    screen_mid: Option<String>,
    offer_version: u32,
    inbound_task: tokio::task::JoinHandle<()>,
    ice_disconnected_since: Option<std::time::Instant>,
}

impl CmsActivePeer {
    fn stop(self) {
        // Drop handles aborting `inbound_task` and stopping `handle`.
        drop(self);
    }
}

impl Drop for CmsActivePeer {
    fn drop(&mut self) {
        self.inbound_task.abort();
        self.handle.stop();
    }
}

pub struct CmsBackend {
    client: Arc<Mutex<Option<Arc<CmsClient>>>>,
    peer: Arc<Mutex<Option<CmsActivePeer>>>,
    participants: Arc<Mutex<HashMap<String, ConferenceParticipant>>>,
    is_moderator: Arc<AtomicBool>,
    events_tx: broadcast::Sender<ConferenceEvent>,
    event_task: Option<tokio::task::JoinHandle<()>>,
    media_tasks: Arc<std::sync::Mutex<Vec<tokio::task::JoinHandle<()>>>>,
    media_active: Arc<AtomicBool>,
}

impl Default for CmsBackend {
    fn default() -> Self {
        Self::new()
    }
}

impl CmsBackend {
    pub fn new() -> Self {
        let (events_tx, _) = broadcast::channel(256);
        Self {
            client: Arc::new(Mutex::new(None)),
            peer: Arc::new(Mutex::new(None)),
            participants: Arc::new(Mutex::new(HashMap::new())),
            is_moderator: Arc::new(AtomicBool::new(false)),
            events_tx,
            event_task: None,
            media_tasks: Arc::new(std::sync::Mutex::new(Vec::new())),
            media_active: Arc::new(AtomicBool::new(false)),
        }
    }

    fn abort_media_tasks(&self) {
        self.media_active.store(false, Ordering::Relaxed);
        if let Ok(mut tasks) = self.media_tasks.lock() {
            for t in tasks.drain(..) {
                t.abort();
            }
        }
    }
}

impl Drop for CmsBackend {
    fn drop(&mut self) {
        if let Some(h) = self.event_task.take() {
            h.abort();
        }
        self.abort_media_tasks();
    }
}

fn map_cms_error(e: CmsError) -> CoreError {
    match e {
        CmsError::Unauthorized(m) | CmsError::Forbidden(m) => CoreError::Auth(m),
        other => CoreError::Protocol(other.to_string()),
    }
}

fn map_cms_participant(p: &CmsParticipant) -> ConferenceParticipant {
    let display_name = if !p.display_name.trim().is_empty() {
        p.display_name.clone()
    } else if !p.uri.trim().is_empty() {
        p.uri.clone()
    } else {
        p.guid.clone()
    };
    ConferenceParticipant {
        id: p.guid.clone(),
        display_name,
        role: if p.guest.unwrap_or(true) {
            ConferenceRole::Attendee
        } else {
            ConferenceRole::Presenter
        },
        in_lobby: p.awaiting_activation,
        audio_muted: p.audio_muted || p.audio_blocked,
        video_active: !p.audio_only && !p.video_blocked,
        screen_sharing: p.sharing,
        hand_raised: p.hand_raised(),
        reaction_emoji: None,
    }
}

/// Adapts a `str0m` Unified Plan SDP offer for Cisco Meeting Server (Acano) Web Bridge 3:
/// - Sets the `o=` session version (`2` for initial offer, `3`, `4`, ... for mid-call re-offers)
///   per RFC 3264 §8 so Acano recognizes renegotiations (e.g. Extended screen share).
/// - Removes `a=ssrc-group:FID` and the secondary RTX `a=ssrc:` lines so Acano's single-SSRC
///   video demuxer binds directly to the primary media SSRC (matching Chrome's Unified Plan offer).
/// - Omits `a=ssrc:` lines from `a=recvonly` / `a=inactive` m-sections.
pub(crate) fn prepare_cms_sdp_offer(raw: &str, session_version: u32) -> String {
    let lines: Vec<&str> = raw
        .lines()
        .map(str::trim)
        .filter(|l| !l.is_empty())
        .collect();

    let mut session_lines: Vec<String> = Vec::new();
    let mut media_sections: Vec<Vec<&str>> = Vec::new();
    for line in &lines {
        if line.starts_with("m=") {
            media_sections.push(vec![line]);
        } else if let Some(sec) = media_sections.last_mut() {
            sec.push(line);
        } else if let Some(rest) = line.strip_prefix("o=") {
            let mut parts: Vec<String> = rest.split_whitespace().map(str::to_string).collect();
            if parts.len() >= 3 {
                parts[2] = session_version.to_string();
                session_lines.push(format!("o={}", parts.join(" ")));
            } else {
                session_lines.push((*line).to_string());
            }
        } else {
            session_lines.push((*line).to_string());
        }
    }

    let mut out = String::with_capacity(raw.len());
    for l in &session_lines {
        out.push_str(l);
        out.push_str("\r\n");
    }

    let mut first_candidates: Vec<&str> = Vec::new();
    if let Some(first) = media_sections.first() {
        for l in first {
            if l.starts_with("a=candidate:") {
                first_candidates.push(*l);
            }
        }
    }

    for sec in media_sections {
        let is_recv_or_inactive = sec.iter().any(|l| *l == "a=recvonly" || *l == "a=inactive");
        let has_candidates = sec.iter().any(|l| l.starts_with("a=candidate:"));
        let mut rtx_ssrcs: std::collections::HashSet<&str> = std::collections::HashSet::new();
        for l in &sec {
            if let Some(rest) = l.strip_prefix("a=ssrc-group:FID ") {
                let parts: Vec<&str> = rest.split_whitespace().collect();
                for rtx in parts.iter().skip(1) {
                    rtx_ssrcs.insert(*rtx);
                }
            }
        }
        let mut inserted_candidates = has_candidates;
        for l in &sec {
            if l.starts_with("a=ssrc-group:FID ") {
                continue;
            }
            if let Some(rest) = l.strip_prefix("a=ssrc:") {
                if is_recv_or_inactive {
                    continue;
                }
                if let Some(ssrc) = rest.split_whitespace().next()
                    && rtx_ssrcs.contains(ssrc)
                {
                    continue;
                }
            }
            out.push_str(l);
            out.push_str("\r\n");
            if !inserted_candidates && l.starts_with("c=") {
                for cand in &first_candidates {
                    out.push_str(cand);
                    out.push_str("\r\n");
                }
                inserted_candidates = true;
            }
        }
    }
    out
}

/// Normalizes Cisco Meeting Server (Acano) Web Bridge 3 SDP answers for RFC 8829 / `str0m`
/// compatibility:
/// - Trims trailing whitespace on SDP lines (CMS appends a trailing space to `a=candidate:`).
/// - Upgrades legacy `RTP/SAVPF` transport token on `m=` lines to `UDP/TLS/RTP/SAVPF` when
///   DTLS-SRTP (`a=fingerprint:`) is negotiated.
/// - Replicates session-level `a=setup:`, `a=ice-ufrag:`, `a=ice-pwd:`, `a=fingerprint:`, and
///   `c=` attributes into each `m=` section if omitted at media level.
/// - Rewrites wildcard `a=rtcp-fb:* <val>` lines to concrete payload types from each `m=` line.
pub(crate) fn normalize_cms_sdp_answer(raw: &str) -> String {
    let lines: Vec<&str> = raw
        .lines()
        .map(str::trim)
        .filter(|l| !l.is_empty())
        .collect();
    let has_dtls = lines.iter().any(|l| l.starts_with("a=fingerprint:"));

    // Split into session header + per-media sections.
    let mut session_lines: Vec<&str> = Vec::new();
    let mut media_sections: Vec<Vec<&str>> = Vec::new();
    for line in &lines {
        if line.starts_with("m=") {
            media_sections.push(vec![line]);
        } else if let Some(sec) = media_sections.last_mut() {
            sec.push(line);
        } else {
            session_lines.push(line);
        }
    }

    // Collect session-level ICE/DTLS/connection attributes to mirror if missing in m-lines.
    let session_c = session_lines.iter().find(|l| l.starts_with("c=")).copied();
    let session_setup = session_lines
        .iter()
        .find(|l| l.starts_with("a=setup:"))
        .copied();
    let session_ufrag = session_lines
        .iter()
        .find(|l| l.starts_with("a=ice-ufrag:"))
        .copied();
    let session_pwd = session_lines
        .iter()
        .find(|l| l.starts_with("a=ice-pwd:"))
        .copied();
    let session_fp = session_lines
        .iter()
        .find(|l| l.starts_with("a=fingerprint:"))
        .copied();

    let mut out = String::with_capacity(raw.len() + 256);
    for l in &session_lines {
        out.push_str(l);
        out.push_str("\r\n");
    }

    for sec in media_sections {
        let mut pts: Vec<String> = Vec::new();
        let has_c = sec.iter().any(|l| l.starts_with("c="));
        let has_setup = sec.iter().any(|l| l.starts_with("a=setup:"));
        let has_ufrag = sec.iter().any(|l| l.starts_with("a=ice-ufrag:"));
        let has_pwd = sec.iter().any(|l| l.starts_with("a=ice-pwd:"));
        let has_fp = sec.iter().any(|l| l.starts_with("a=fingerprint:"));

        let mut header_lines: Vec<String> = Vec::new();
        let mut attr_lines: Vec<String> = Vec::new();
        let mut seen_rtpmap_pts: std::collections::HashSet<String> =
            std::collections::HashSet::new();

        for (i, l) in sec.iter().enumerate() {
            if i == 0 {
                // `m=<media> <port> <proto> <fmt...>`
                let mut parts: Vec<&str> = l.split_whitespace().collect();
                if parts.len() >= 4 {
                    if has_dtls && parts[2] == "RTP/SAVPF" {
                        parts[2] = "UDP/TLS/RTP/SAVPF";
                    }
                    for pt in &parts[3..] {
                        pts.push((*pt).to_string());
                    }
                }
                header_lines.push(parts.join(" "));
                if !has_c && let Some(c) = session_c {
                    header_lines.push(c.to_string());
                }
                continue;
            }
            // RFC 4566 media-section order: m=, i=, c=, b=, k=, a=...
            if l.starts_with("i=")
                || l.starts_with("c=")
                || l.starts_with("b=")
                || l.starts_with("k=")
            {
                header_lines.push((*l).to_string());
            } else if let Some(rest) = l.strip_prefix("a=rtpmap:") {
                // CMS (Acano) can emit duplicate `a=rtpmap:<pt>` lines on Extended m-lines;
                // keep the first occurrence per payload type so strict parsers (`str0m`) accept it.
                let pt = rest.split_whitespace().next().unwrap_or("").to_string();
                if seen_rtpmap_pts.insert(pt) {
                    attr_lines.push((*l).to_string());
                }
            } else if let Some(rest) = l.strip_prefix("a=rtcp-fb:* ") {
                for pt in &pts {
                    attr_lines.push(format!("a=rtcp-fb:{pt} {rest}"));
                }
            } else {
                attr_lines.push((*l).to_string());
            }
        }

        if !has_ufrag && let Some(u) = session_ufrag {
            attr_lines.push(u.to_string());
        }
        if !has_pwd && let Some(p) = session_pwd {
            attr_lines.push(p.to_string());
        }
        if !has_fp && let Some(f) = session_fp {
            attr_lines.push(f.to_string());
        }
        if !has_setup && let Some(s) = session_setup {
            attr_lines.push(s.to_string());
        }

        for hl in header_lines {
            out.push_str(&hl);
            out.push_str("\r\n");
        }
        for al in attr_lines {
            out.push_str(&al);
            out.push_str("\r\n");
        }
    }
    out
}

/// Extracts `a=candidate:...` lines from a Unified Plan SDP offer for all declared mids.
fn extract_cms_candidates(sdp: &str, mids: &[Option<&str>]) -> Vec<CmsIceCandidate> {
    let mut raw_cands: Vec<String> = Vec::new();
    for line in sdp.lines() {
        let trimmed = line.trim();
        if let Some(cand) = trimmed.strip_prefix("a=candidate:") {
            let formatted = format!("candidate:{cand}");
            if !raw_cands.contains(&formatted) {
                raw_cands.push(formatted);
            }
        }
    }
    let mut out = Vec::new();
    for cand in &raw_cands {
        for (idx, maybe_mid) in mids.iter().enumerate() {
            if let Some(mid) = maybe_mid {
                out.push(CmsIceCandidate {
                    candidate: cand.clone(),
                    sdp_mid: Some((*mid).to_string()),
                    sdp_mline_index: Some(idx as u16),
                });
            }
        }
    }
    out
}

/// Establishes a fresh Unified Plan WebRTC DTLS-SRTP peer against Cisco Meeting Server.
///
/// Used both on initial `start_webrtc_media()` and during transparent in-place media recovery
/// after network drops, ICE blackouts, server `session/move`, or long-outage JWT rejoins.
#[allow(clippy::too_many_arguments)]
async fn establish_cms_webrtc_peer(
    client: &Arc<CmsClient>,
    keyframe_requested: &Arc<AtomicBool>,
    screen_keyframe_requested: &Arc<AtomicBool>,
    quality: &Arc<AdaptiveVideoQuality>,
    inbound_tx: &broadcast::Sender<WebRtcInboundSample>,
    sharing_active: bool,
    audio_muted: bool,
    video_muted: bool,
) -> CoreResult<CmsActivePeer> {
    let bind_addr = SocketAddr::new(IpAddr::V4(Ipv4Addr::UNSPECIFIED), 0);

    // Resolve CMS-provided TURN/STUN server endpoints so we gather both a public `srflx`
    // candidate AND a `typ relay` candidate (TURN-UDP with TURN-TLS/TCP fallback for corporate
    // firewalls and symmetric NATs).
    let mut stun_servers: Vec<SocketAddr> = Vec::new();
    let mut turn_servers: Vec<conflux_media::TurnServerConfig> = Vec::new();
    for ts in client.turn_servers().await {
        info!(
            turn_addr = %ts.address,
            udp_port = ?ts.udp_port,
            tcp_port = ?ts.tcp_port,
            "CMS advertised TURN/STUN server"
        );
        if let Some(port) = ts.udp_port {
            let target = format!("{}:{port}", ts.address);
            if let Ok(addrs) = tokio::net::lookup_host(&target).await {
                for a in addrs {
                    if a.is_ipv4() && !stun_servers.contains(&a) {
                        stun_servers.push(a);
                    }
                }
            }
            if !ts.username.is_empty() && !ts.password.is_empty() {
                turn_servers.push(conflux_media::TurnServerConfig {
                    transport: conflux_media::TurnTransport::Udp,
                    host: ts.address.clone(),
                    port,
                    username: ts.username.clone(),
                    credential: ts.password.clone(),
                });
            }
        }
        if let Some(tcp_port) = ts.tcp_port
            && !ts.username.is_empty()
            && !ts.password.is_empty()
        {
            let transport = if ts.tls == Some(true) || tcp_port == 443 || tcp_port == 5349 {
                conflux_media::TurnTransport::Tls
            } else {
                conflux_media::TurnTransport::Tcp
            };
            turn_servers.push(conflux_media::TurnServerConfig {
                transport,
                host: ts.address.clone(),
                port: tcp_port,
                username: ts.username.clone(),
                credential: ts.password.clone(),
            });
        }
        if let Some(tls_port) = ts.tls_port
            && !ts.username.is_empty()
            && !ts.password.is_empty()
        {
            turn_servers.push(conflux_media::TurnServerConfig {
                transport: conflux_media::TurnTransport::Tls,
                host: ts.address.clone(),
                port: tls_port,
                username: ts.username.clone(),
                credential: ts.password.clone(),
            });
        }
    }
    if !stun_servers.is_empty()
        && let Ok(addrs) = tokio::net::lookup_host("stun.cloudflare.com:3478").await
    {
        for a in addrs {
            if a.is_ipv4() && !stun_servers.contains(&a) {
                stun_servers.push(a);
            }
        }
    }

    let screen_dir = if sharing_active {
        WebRtcDirection::SendOnly
    } else {
        WebRtcDirection::RecvOnly
    };
    let (mut peer, offer_sdp) = WebRtcPeer::new_offerer(WebRtcSessionConfig {
        audio: true,
        screen_audio: false,
        video: true,
        screen_video: true,
        screen_video_direction: Some(screen_dir),
        direction: WebRtcDirection::SendRecv,
        bind_addr,
        audio_stream_id: Some("conflux-main-stream".into()),
        audio_track_id: Some("conflux-main-audio".into()),
        video_stream_id: Some("conflux-main-stream".into()),
        video_track_id: Some("conflux-main-video".into()),
        opus_vp8_only: false,
        video_codec_policy: conflux_media::webrtc::WebRtcVideoCodecPolicy::Auto,
        simulcast_rids: Vec::new(),
        verify_fingerprint: true,
        keyframe_flag: Some(Arc::clone(keyframe_requested)),
        screen_keyframe_flag: Some(Arc::clone(screen_keyframe_requested)),
        enable_bwe: true,
        extended_vp8_descriptor: false,
        quality: Some(Arc::clone(quality)),
        sfu_subscribed_mask: None,
        stun_servers,
        turn_servers,
        e2ee: None,
        data_channels: Vec::new(),
    })
    .await
    .map_err(|e| CoreError::Media(format!("CMS WebRTC offerer failed: {e}")))?;

    let audio_mid = peer.audio_mid_str();
    let video_mid = peer.video_mid_str();
    let screen_mid = peer.screen_video_mid_str();

    // Match CMS Web Bridge 3 Chrome client: list Extended first when sharing, then Main.
    let mut offer_streams = Vec::new();
    if sharing_active && let Some(sm) = &screen_mid {
        offer_streams.push(CmsOfferStream {
            purpose: CmsStreamPurpose::Extended,
            audio_stream_identifier: None,
            video_stream_identifier: Some(sm.clone()),
        });
    }
    offer_streams.push(CmsOfferStream {
        purpose: CmsStreamPurpose::Main,
        audio_stream_identifier: audio_mid.clone(),
        video_stream_identifier: video_mid.clone(),
    });

    let offer_sdp = prepare_cms_sdp_offer(&offer_sdp, 2);
    let candidates = extract_cms_candidates(
        &offer_sdp,
        &[
            audio_mid.as_deref(),
            video_mid.as_deref(),
            screen_mid.as_deref(),
        ],
    );

    let _ = client
        .set_media_status(audio_muted, video_muted, !sharing_active)
        .await;
    let mut cms_rx = client.subscribe();
    info!(
        audio_mid = ?audio_mid,
        video_mid = ?video_mid,
        screen_mid = ?screen_mid,
        sharing_active,
        candidates = candidates.len(),
        "Sending Unified Plan SDP offer to Cisco Meeting Server"
    );
    client
        .send_offer(&offer_sdp, &candidates, &offer_streams)
        .await
        .map_err(map_cms_error)?;

    // Wait for `POST /api/call/description/answer` while buffering any early stream advertisement.
    let mut early_advertised = None;
    let answer_sdp = tokio::time::timeout(Duration::from_secs(12), async {
        loop {
            match cms_rx.recv().await {
                Ok(CmsEvent::RemoteSdpAnswer { sdp }) => return Ok(sdp),
                Ok(CmsEvent::StreamsAdvertised { streams }) => {
                    early_advertised = Some(streams);
                }
                Ok(CmsEvent::SessionEnded { reason }) => {
                    return Err(CoreError::Media(format!(
                        "CMS session ended before SDP answer: {}",
                        reason.unwrap_or_else(|| "unknown".into())
                    )));
                }
                Ok(_) => {}
                Err(broadcast::error::RecvError::Lagged(_)) => {}
                Err(broadcast::error::RecvError::Closed) => {
                    return Err(CoreError::Media(
                        "CMS signaling closed before SDP answer".into(),
                    ));
                }
            }
        }
    })
    .await
    .map_err(|_| CoreError::Media("Timed out waiting for CMS SDP Answer".into()))??;

    let redact_sdp = |s: &str| -> String {
        s.lines()
            .map(|l| {
                if l.trim_start().starts_with("a=ice-pwd:") {
                    "a=ice-pwd:[REDACTED]"
                } else {
                    l
                }
            })
            .collect::<Vec<_>>()
            .join("\r\n")
    };
    let normalized_answer = normalize_cms_sdp_answer(&answer_sdp);
    tracing::debug!(offer = %redact_sdp(&offer_sdp), "CMS local SDP offer");
    tracing::debug!(answer = %redact_sdp(&normalized_answer), "CMS normalized SDP answer");
    if let Err(e) = peer.apply_answer(&normalized_answer) {
        tracing::warn!(
            answer_len = normalized_answer.len(),
            answer_preview = %redact_sdp(&normalized_answer).chars().take(1500).collect::<String>(),
            "CMS WebRTC apply_answer failed"
        );
        return Err(CoreError::Media(format!(
            "CMS WebRTC apply_answer failed: {e}"
        )));
    }

    let mut handle = peer.start();
    let mut raw_in_rx = std::mem::replace(&mut handle.inbound_rx, mpsc::channel(1).1);

    // Reply immediately if CMS already advertised streams before/with the SDP answer.
    if let Some(streams) = early_advertised {
        let selection = build_default_stream_selection(&streams, true, true, true);
        if !selection.is_empty() {
            match client.send_stream_selection(&selection).await {
                Ok(()) => info!(
                    count = selection.len(),
                    "Sent CMS /api/call/streams/selection"
                ),
                Err(e) => warn!(error = %e, "CMS /api/call/streams/selection failed"),
            }
        }
    }

    let inbound_tx_bg = inbound_tx.clone();
    let screen_mid_for_in = screen_mid.clone();
    let inbound_task = tokio::spawn(async move {
        while let Some(mut sample) = raw_in_rx.recv().await {
            if sample.kind != conflux_media::webrtc::WebRtcMediaKind::Audio {
                if screen_mid_for_in.as_deref() == Some(sample.mid.as_str()) {
                    sample.kind = conflux_media::webrtc::WebRtcMediaKind::ScreenVideo;
                    if sample.label.is_none() {
                        sample.label = Some("Presentation".to_string());
                    }
                } else if sample.label.is_none() {
                    sample.label = Some("Cisco Meeting Video".to_string());
                }
            }
            let _ = inbound_tx_bg.send(sample);
        }
    });

    keyframe_requested.store(true, Ordering::Relaxed);
    let _ = client
        .set_media_status(audio_muted, video_muted, true)
        .await;

    Ok(CmsActivePeer {
        handle,
        audio_mid,
        video_mid,
        screen_mid,
        offer_version: 2,
        inbound_task,
        ice_disconnected_since: None,
    })
}

#[async_trait]
impl MeetingBackend for CmsBackend {
    fn protocol_id(&self) -> &'static str {
        "cms"
    }

    fn display_name(&self) -> &'static str {
        "Cisco Meeting Server"
    }

    fn capabilities(&self) -> Capabilities {
        cms_capabilities(self.is_moderator.load(Ordering::Relaxed))
    }

    fn moderation(&self) -> Option<Arc<dyn ModeratorController>> {
        if self.is_moderator.load(Ordering::Relaxed) {
            Some(Arc::new(CmsModeratorAdapter {
                client: Arc::clone(&self.client),
                participants: Arc::clone(&self.participants),
            }))
        } else {
            None
        }
    }

    fn subscribe(&self) -> broadcast::Receiver<ConferenceEvent> {
        self.events_tx.subscribe()
    }

    async fn probe(&self, url: &str) -> CoreResult<BackendProbeReport> {
        let parsed = CmsMeetingUrl::parse(url).map_err(map_cms_error)?;
        let host = parsed
            .origin
            .strip_prefix("https://")
            .or_else(|| parsed.origin.strip_prefix("http://"))
            .unwrap_or(&parsed.origin)
            .to_string();

        let probe_info = CmsClient::probe(url).await.ok();
        let ver_str = probe_info
            .as_ref()
            .and_then(|p| p.server_version.as_deref())
            .map(|v| format!(" v{v}"))
            .unwrap_or_default();
        let auth_mode = if parsed.secret.is_some() {
            "invite-secret"
        } else if parsed.passcode.is_some() {
            "passcode"
        } else {
            "open"
        };
        let summary = format!(
            "Cisco Meeting Server{ver_str} ({host}) | meeting={} | auth={auth_mode}",
            parsed.meeting_label()
        );
        Ok(BackendProbeReport {
            protocol_id: "cms".into(),
            protocol_name: "Cisco Meeting Server".into(),
            normalized_url: parsed.redacted_summary(),
            server_host: host,
            summary,
            capabilities: cms_capabilities(false),
        })
    }

    async fn join(&mut self, url: &str, display_name: &str) -> CoreResult<()> {
        let _ = self
            .events_tx
            .send(ConferenceEvent::StateChanged(ConferenceState::Connecting));

        let (client, mut cms_rx) = CmsClient::join(url, display_name)
            .await
            .map_err(map_cms_error)?;
        let client = Arc::new(client);
        let mut self_guid = client.self_participant_guid().await;
        let client_ev = Arc::clone(&client);
        let meeting_label = client.url().meeting_label().to_string();

        *self.client.lock().await = Some(Arc::clone(&client));
        self.participants.lock().await.clear();

        if let Some(old) = self.event_task.take() {
            old.abort();
        }
        let tx = self.events_tx.clone();
        let roster_bg = Arc::clone(&self.participants);
        let is_mod_bg = Arc::clone(&self.is_moderator);
        let media_active_bg = Arc::clone(&self.media_active);
        media_active_bg.store(false, Ordering::Relaxed);
        is_mod_bg.store(false, Ordering::Relaxed);
        self.event_task = Some(tokio::spawn(async move {
            let mut awaiting_reconnect_connected = false;
            loop {
                let ev = match cms_rx.recv().await {
                    Ok(ev) => ev,
                    Err(broadcast::error::RecvError::Lagged(skipped)) => {
                        warn!(skipped, "CMS backend event receiver lagged");
                        continue;
                    }
                    Err(broadcast::error::RecvError::Closed) => break,
                };
                match ev {
                    CmsEvent::StateChanged(st) => match st {
                        CmsSessionState::Connecting => {
                            let _ =
                                tx.send(ConferenceEvent::StateChanged(ConferenceState::Connecting));
                        }
                        CmsSessionState::InLobby => {
                            awaiting_reconnect_connected = false;
                            let _ =
                                tx.send(ConferenceEvent::StateChanged(ConferenceState::InLobby));
                        }
                        CmsSessionState::Connected => {
                            // Suppress ONLY post-reconnect `Connected` while WebRTC media is active
                            // so `ctrl_and_recovery_task` emits `Connected` after media recovery
                            // succeeds; initial connect and lobby admission always pass through.
                            let suppress_reconnect = awaiting_reconnect_connected
                                && media_active_bg.load(Ordering::Relaxed);
                            awaiting_reconnect_connected = false;
                            if !suppress_reconnect {
                                let _ = tx.send(ConferenceEvent::StateChanged(
                                    ConferenceState::Connected,
                                ));
                            }
                        }
                        CmsSessionState::Reconnecting => {
                            awaiting_reconnect_connected = true;
                            let _ = tx.send(ConferenceEvent::Error(
                                "Reconnecting Cisco Meeting Server…".into(),
                            ));
                        }
                        CmsSessionState::Disconnected { reason } => {
                            if let Some(r) = reason.filter(|s| !s.trim().is_empty()) {
                                let _ = tx.send(ConferenceEvent::StateChanged(
                                    ConferenceState::Failed(r),
                                ));
                            } else {
                                let _ =
                                    tx.send(ConferenceEvent::StateChanged(ConferenceState::Left));
                            }
                            break;
                        }
                    },
                    CmsEvent::ParticipantUpsert(p) => {
                        if !self_guid.is_empty() && p.guid == self_guid {
                            let is_mod = p.has_host_privileges();
                            let prev_mod = is_mod_bg.swap(is_mod, Ordering::Relaxed);
                            if is_mod != prev_mod {
                                let _ = tx.send(ConferenceEvent::CapabilitiesChanged(
                                    cms_capabilities(is_mod),
                                ));
                            }
                        }
                        let mapped = map_cms_participant(&p);
                        let prev = roster_bg
                            .lock()
                            .await
                            .insert(p.guid.clone(), mapped.clone());
                        let was_sharing = prev.as_ref().is_some_and(|old| old.screen_sharing);
                        if prev.is_none() {
                            let _ = tx.send(ConferenceEvent::ParticipantJoined(mapped.clone()));
                        } else {
                            let _ = tx.send(ConferenceEvent::ParticipantUpdated(mapped.clone()));
                        }
                        if mapped.screen_sharing && !was_sharing {
                            let _ = tx.send(ConferenceEvent::ScreenShareStarted {
                                presenter_id: mapped.id,
                                presenter_name: mapped.display_name,
                            });
                        } else if !mapped.screen_sharing && was_sharing {
                            let _ = tx.send(ConferenceEvent::ScreenShareStopped {
                                presenter_id: mapped.id,
                            });
                        }
                    }
                    CmsEvent::ParticipantRemoved { guid } => {
                        roster_bg.lock().await.remove(&guid);
                        let _ = tx.send(ConferenceEvent::ParticipantLeft { id: guid });
                    }
                    CmsEvent::ChatMessage(msg) => {
                        let is_self = !self_guid.is_empty() && msg.participant_guid == self_guid;
                        let _ = tx.send(ConferenceEvent::ChatReceived(ConferenceChatMessage {
                            id: msg.message_guid,
                            sender_id: msg.participant_guid,
                            sender_name: msg.display_name,
                            text: msg.body,
                            timestamp: msg.timestamp,
                            is_self,
                            recipient_id: None,
                            recipient_name: msg.is_direct.then(|| "You".to_string()),
                        }));
                    }
                    CmsEvent::RemoteMediaBlocked {
                        audio_blocked,
                        video_blocked: _,
                        awaiting_activation: _,
                    } => {
                        if audio_blocked {
                            let _ = tx.send(ConferenceEvent::LocalAudioMuted(true));
                        }
                    }
                    CmsEvent::CallInfoUpdated(info) => {
                        let title = info.name.unwrap_or_else(|| meeting_label.clone());
                        let mut detail = format!("Cisco Meeting Server · {title}");
                        if info.recording_active {
                            detail.push_str(" · Recording");
                        }
                        let _ = tx.send(ConferenceEvent::ServerInfo {
                            detail,
                            media_ready: true,
                        });
                    }
                    CmsEvent::ServerStreamSelection {
                        extended_video_active,
                    } => {
                        if !extended_video_active {
                            let _ = tx.send(ConferenceEvent::ScreenShareStopped {
                                presenter_id: String::new(),
                            });
                        }
                    }
                    CmsEvent::Reconnected {
                        call_moved,
                        rejoined,
                    } => {
                        if call_moved || rejoined {
                            let refreshed = client_ev.self_participant_guid().await;
                            if !refreshed.is_empty() {
                                self_guid = refreshed;
                            }
                        }
                    }
                    CmsEvent::SessionEnded { reason } => {
                        let is_denied = reason
                            .as_deref()
                            .is_some_and(|r| r.to_ascii_lowercase().contains("denied"));
                        if is_denied {
                            let detail = reason
                                .map(|r| format!("Admission denied by Cisco Meeting Server ({r})"))
                                .unwrap_or_else(|| "Admission denied by host".into());
                            let _ =
                                tx.send(ConferenceEvent::StateChanged(ConferenceState::Denied {
                                    reason: detail,
                                }));
                        } else {
                            if let Some(r) = reason {
                                let _ = tx.send(ConferenceEvent::Error(format!(
                                    "Disconnected by Cisco Meeting Server: {r}"
                                )));
                            }
                            let _ = tx.send(ConferenceEvent::StateChanged(ConferenceState::Left));
                        }
                        break;
                    }
                    _ => {}
                }
            }
        }));

        // `CmsClient::join` already enqueued `CmsSessionState::Connected` on `cms_rx` before any
        // server-pushed `InLobby` status; letting `event_task` forward it in FIFO order avoids a
        // duplicate `Connected` racing with `InLobby`.
        let _ = self.events_tx.send(ConferenceEvent::ServerInfo {
            detail: format!(
                "Cisco Meeting Server · Meeting {}",
                client.url().meeting_label()
            ),
            media_ready: true,
        });
        Ok(())
    }

    async fn send_chat(&self, text: &str) -> CoreResult<()> {
        let client = self
            .client
            .lock()
            .await
            .clone()
            .ok_or(CoreError::NotConnected)?;
        client.send_chat(text).await.map_err(map_cms_error)
    }

    async fn send_typing(&self) -> CoreResult<()> {
        Err(CoreError::UnsupportedCapability {
            backend: "cms",
            capability: "typing_indicator",
        })
    }

    async fn set_raise_hand(&self, raised: bool) -> CoreResult<()> {
        let client = self
            .client
            .lock()
            .await
            .clone()
            .ok_or(CoreError::NotConnected)?;
        client.set_hand_raised(raised).await.map_err(map_cms_error)
    }

    async fn participants(&self) -> Vec<ConferenceParticipant> {
        self.participants.lock().await.values().cloned().collect()
    }

    async fn leave(&mut self) -> CoreResult<()> {
        if let Some(h) = self.event_task.take() {
            h.abort();
        }
        self.abort_media_tasks();
        if let Some(peer) = self.peer.lock().await.take() {
            peer.stop();
        }
        self.participants.lock().await.clear();
        if let Some(client) = self.client.lock().await.take() {
            let _ = client.leave().await;
        }
        let _ = self
            .events_tx
            .send(ConferenceEvent::StateChanged(ConferenceState::Left));
        Ok(())
    }

    async fn start_webrtc_media(&self) -> CoreResult<Option<ConferenceMediaBridge>> {
        let Some(client) = self.client.lock().await.clone() else {
            return Ok(None);
        };

        let keyframe_requested = Arc::new(AtomicBool::new(false));
        let screen_keyframe_requested = Arc::new(AtomicBool::new(false));
        let quality = Arc::new(AdaptiveVideoQuality::new(
            AdaptiveBitrateConfig::webrtc_camera(),
        ));
        let (inbound_tx, inbound_rx) = broadcast::channel::<WebRtcInboundSample>(512);
        let (speakers_tx, speakers_rx) = broadcast::channel::<Vec<(String, f32)>>(32);

        // Tear down any previous media tasks/peer cleanly if start_webrtc_media is called again.
        self.abort_media_tasks();
        if let Some(old_peer) = self.peer.lock().await.take() {
            old_peer.stop();
        }

        // Subscribe BEFORE `establish_cms_webrtc_peer` so `/api/call/streams/advertisement`,
        // `ParticipantUpsert`, and `Reconnected` events pushed right after the SDP answer are
        // never missed between `establish_cms_webrtc_peer` returning and spawning `ctrl_and_recovery_task`.
        let mut cms_media_rx = client.subscribe();
        let initial_peer = establish_cms_webrtc_peer(
            &client,
            &keyframe_requested,
            &screen_keyframe_requested,
            &quality,
            &inbound_tx,
            false,
            false,
            false,
        )
        .await?;

        let outbound_pump = crate::resilience::ResilientOutboundPump::spawn(Some(
            initial_peer.handle.outbound_tx.clone(),
        ));
        let bridge_outbound_tx = outbound_pump.bridge_tx();
        let (codec_tx, negotiated_video_codec) =
            tokio::sync::watch::channel(initial_peer.handle.negotiated_video_codec());
        *self.peer.lock().await = Some(initial_peer);

        let (cmd_tx, mut cmd_rx) = mpsc::channel::<WebRtcMediaCommand>(32);
        let client_for_ctrl = Arc::clone(&client);
        let peer_for_ctrl = Arc::clone(&self.peer);
        let pump_for_ctrl = outbound_pump;
        let codec_tx_for_ctrl = codec_tx;
        let inbound_tx_for_ctrl = inbound_tx.clone();
        let kf_for_ctrl = Arc::clone(&keyframe_requested);
        let skf_for_ctrl = Arc::clone(&screen_keyframe_requested);
        let quality_for_ctrl = Arc::clone(&quality);
        let events_tx_for_ctrl = self.events_tx.clone();

        self.media_active.store(true, Ordering::Relaxed);
        let media_active_ctrl = Arc::clone(&self.media_active);
        let ctrl_and_recovery_task = tokio::spawn(async move {
            let sink_for_ctrl = pump_for_ctrl.sink_handle();
            let mut audio_muted = false;
            let mut video_muted = false;
            let mut sharing_active = false;
            let mut remote_extended_active = false;
            let mut last_advertised_streams = None;
            let mut speaking_participants: HashMap<String, String> = HashMap::new();
            let mut reconnect_backoff = crate::resilience::ReconnectBackoff::new(1, 6);
            let mut watchdog = tokio::time::interval(Duration::from_millis(1500));
            watchdog.set_missed_tick_behavior(tokio::time::MissedTickBehavior::Delay);
            watchdog.tick().await;

            // Helper closure for transparent in-place media rebuild.
            #[allow(clippy::too_many_arguments)]
            async fn rebuild_cms_media(
                reason: &str,
                client: &Arc<CmsClient>,
                peer_slot: &Arc<Mutex<Option<CmsActivePeer>>>,
                sink: &tokio::sync::watch::Sender<Option<mpsc::Sender<WebRtcOutboundSample>>>,
                codec_tx: &tokio::sync::watch::Sender<conflux_media::VideoCodec>,
                inbound_tx: &broadcast::Sender<WebRtcInboundSample>,
                kf: &Arc<AtomicBool>,
                skf: &Arc<AtomicBool>,
                quality: &Arc<AdaptiveVideoQuality>,
                events_tx: &broadcast::Sender<ConferenceEvent>,
                sharing_active: bool,
                audio_muted: bool,
                video_muted: bool,
            ) -> bool {
                warn!(
                    reason,
                    sharing_active, "Rebuilding CMS WebRTC media session in-place"
                );
                let _ = events_tx.send(ConferenceEvent::Error(
                    "Connection dropped — reconnecting CMS media…".into(),
                ));
                let _ = sink.send(None);
                let (prev_audio_mid, prev_video_mid, prev_screen_mid) = {
                    let mut guard = peer_slot.lock().await;
                    let old = guard.take();
                    let am = old.as_ref().and_then(|p| p.audio_mid.clone());
                    let vm = old.as_ref().and_then(|p| p.video_mid.clone());
                    let sm = old.as_ref().and_then(|p| p.screen_mid.clone());
                    if let Some(old_peer) = old {
                        old_peer.stop();
                    }
                    (am, vm, sm)
                };
                if let Some(am) = prev_audio_mid {
                    let _ = inbound_tx.send(WebRtcInboundSample::audio_ended(am));
                }
                if let Some(vm) = prev_video_mid {
                    let _ = inbound_tx.send(WebRtcInboundSample::video_ended(vm));
                }
                if let Some(sm) = prev_screen_mid {
                    let _ = inbound_tx.send(WebRtcInboundSample::video_ended(sm));
                }

                match establish_cms_webrtc_peer(
                    client,
                    kf,
                    skf,
                    quality,
                    inbound_tx,
                    sharing_active,
                    audio_muted,
                    video_muted,
                )
                .await
                {
                    Ok(fresh) => {
                        let _ = codec_tx.send_replace(fresh.handle.negotiated_video_codec());
                        let _ = sink.send_replace(Some(fresh.handle.outbound_tx.clone()));
                        fresh.handle.request_remote_keyframes().await;
                        *peer_slot.lock().await = Some(fresh);
                        kf.store(true, Ordering::Relaxed);
                        skf.store(true, Ordering::Relaxed);
                        let _ = events_tx
                            .send(ConferenceEvent::StateChanged(ConferenceState::Connected));
                        info!(
                            reason,
                            sharing_active, "CMS WebRTC media session recovered in-place"
                        );
                        true
                    }
                    Err(e) => {
                        warn!(reason, error = %e, "CMS WebRTC media rebuild attempt failed");
                        false
                    }
                }
            }

            loop {
                tokio::select! {
                    maybe_cmd = cmd_rx.recv() => {
                        let Some(cmd) = maybe_cmd else {
                            break;
                        };
                        match cmd {
                            WebRtcMediaCommand::SetMicMuted(muted) => {
                                audio_muted = muted;
                                let _ = client_for_ctrl
                                    .set_media_status(audio_muted, video_muted, true)
                                    .await;
                            }
                            WebRtcMediaCommand::SetCameraActive { active, .. } => {
                                video_muted = !active;
                                let _ = client_for_ctrl
                                    .set_media_status(audio_muted, video_muted, true)
                                    .await;
                            }
                            WebRtcMediaCommand::SetScreenShareActive { active, .. } => {
                                if active == sharing_active {
                                    continue;
                                }
                                let new_dir = if active {
                                    WebRtcDirection::SendOnly
                                } else {
                                    WebRtcDirection::RecvOnly
                                };
                                let reoffer_info = {
                                    let mut guard = peer_for_ctrl.lock().await;
                                    match guard.as_mut() {
                                        Some(p) => match p.screen_mid.clone() {
                                            Some(sm) => match p.handle.set_media_direction(&sm, new_dir).await {
                                                Ok(raw_sdp) => {
                                                    p.offer_version = p.offer_version.saturating_add(1);
                                                    Some(Ok((
                                                        sm,
                                                        raw_sdp,
                                                        p.offer_version,
                                                        p.audio_mid.clone(),
                                                        p.video_mid.clone(),
                                                    )))
                                                }
                                                Err(e) => Some(Err(e)),
                                            },
                                            None => None,
                                        },
                                        None => {
                                            // Media is currently rebuilding; remember desired state so
                                            // the next rebuild restores screen sharing automatically!
                                            sharing_active = active;
                                            None
                                        }
                                    }
                                };
                                let Some(res) = reoffer_info else {
                                    continue;
                                };
                                match res {
                                    Ok((sm, raw_reoffer_sdp, ver, am, vm)) => {
                                        let reoffer_sdp = prepare_cms_sdp_offer(&raw_reoffer_sdp, ver);
                                        let reoffer_cands = extract_cms_candidates(
                                            &reoffer_sdp,
                                            &[am.as_deref(), vm.as_deref(), Some(sm.as_str())],
                                        );
                                        let mut streams = Vec::new();
                                        if active {
                                            streams.push(CmsOfferStream {
                                                purpose: CmsStreamPurpose::Extended,
                                                audio_stream_identifier: None,
                                                video_stream_identifier: Some(sm.clone()),
                                            });
                                        }
                                        streams.push(CmsOfferStream {
                                            purpose: CmsStreamPurpose::Main,
                                            audio_stream_identifier: am,
                                            video_stream_identifier: vm,
                                        });
                                        let mut ans_rx = client_for_ctrl.subscribe();
                                        info!(
                                            active,
                                            screen_mid = %sm,
                                            candidates = reoffer_cands.len(),
                                            "Renegotiating CMS Extended presentation stream"
                                        );
                                        if let Err(e) = client_for_ctrl
                                            .send_offer(&reoffer_sdp, &reoffer_cands, &streams)
                                            .await
                                        {
                                            warn!(error = %e, "CMS screen share re-offer send failed; rebuilding peer");
                                            sharing_active = active;
                                            let _ = rebuild_cms_media(
                                                "CMS screen share re-offer send failed",
                                                &client_for_ctrl,
                                                &peer_for_ctrl,
                                                &sink_for_ctrl,
                                                &codec_tx_for_ctrl,
                                                &inbound_tx_for_ctrl,
                                                &kf_for_ctrl,
                                                &skf_for_ctrl,
                                                &quality_for_ctrl,
                                                &events_tx_for_ctrl,
                                                sharing_active,
                                                audio_muted,
                                                video_muted,
                                            )
                                            .await;
                                            continue;
                                        }
                                        let ans = tokio::time::timeout(Duration::from_secs(8), async {
                                            while let Ok(ev) = ans_rx.recv().await {
                                                if let CmsEvent::RemoteSdpAnswer { sdp } = ev {
                                                    return Some(sdp);
                                                }
                                            }
                                            None
                                        })
                                        .await
                                        .ok()
                                        .flatten();
                                        let mut renegotiation_failed = false;
                                        if let Some(raw_ans) = ans {
                                            let norm = normalize_cms_sdp_answer(&raw_ans);
                                            let guard = peer_for_ctrl.lock().await;
                                            if let Some(p) = guard.as_ref() {
                                                if let Err(e) = p.handle.apply_reoffer_answer(&norm).await {
                                                    warn!(error = %e, "CMS screen share apply_reoffer_answer failed; rebuilding peer");
                                                    renegotiation_failed = true;
                                                } else {
                                                    sharing_active = active;
                                                    skf_for_ctrl.store(true, Ordering::Relaxed);
                                                    info!(
                                                        active,
                                                        "CMS Extended presentation renegotiation complete"
                                                    );
                                                }
                                            }
                                        } else {
                                            warn!(
                                                active,
                                                "Timed out waiting for CMS screen share SDP answer; rebuilding peer"
                                            );
                                            renegotiation_failed = true;
                                        }
                                        if renegotiation_failed {
                                            sharing_active = active;
                                            let _ = rebuild_cms_media(
                                                "CMS screen share renegotiation failed",
                                                &client_for_ctrl,
                                                &peer_for_ctrl,
                                                &sink_for_ctrl,
                                                &codec_tx_for_ctrl,
                                                &inbound_tx_for_ctrl,
                                                &kf_for_ctrl,
                                                &skf_for_ctrl,
                                                &quality_for_ctrl,
                                                &events_tx_for_ctrl,
                                                sharing_active,
                                                audio_muted,
                                                video_muted,
                                            )
                                            .await;
                                        }
                                    }
                                    Err(e) => {
                                        warn!(error = %e, active, "CMS set_media_direction failed; rebuilding peer");
                                        sharing_active = active;
                                        let _ = rebuild_cms_media(
                                            "CMS screen share direction reset",
                                            &client_for_ctrl,
                                            &peer_for_ctrl,
                                            &sink_for_ctrl,
                                            &codec_tx_for_ctrl,
                                            &inbound_tx_for_ctrl,
                                            &kf_for_ctrl,
                                            &skf_for_ctrl,
                                            &quality_for_ctrl,
                                            &events_tx_for_ctrl,
                                            sharing_active,
                                            audio_muted,
                                            video_muted,
                                        )
                                        .await;
                                    }
                                }
                            }
                            WebRtcMediaCommand::SetRemoteVideoViewport { .. } => {}
                            WebRtcMediaCommand::Close => {
                                media_active_ctrl.store(false, Ordering::Relaxed);
                                break;
                            }
                        }
                    }
                    ev_res = cms_media_rx.recv() => {
                        match ev_res {
                            Ok(CmsEvent::StreamsAdvertised { streams }) => {
                                let has_extended = streams.iter().any(|s| {
                                    s.purpose == CmsStreamPurpose::Extended
                                        && s.video_stream_identifier
                                            .as_deref()
                                            .is_some_and(|id| !id.trim().is_empty())
                                });
                                if remote_extended_active && !has_extended {
                                    let sm_opt = peer_for_ctrl
                                        .lock()
                                        .await
                                        .as_ref()
                                        .and_then(|p| p.screen_mid.clone());
                                    if let Some(sm) = sm_opt {
                                        let _ = inbound_tx_for_ctrl
                                            .send(WebRtcInboundSample::video_ended(sm));
                                    }
                                }
                                remote_extended_active = has_extended;
                                last_advertised_streams = Some(streams.clone());
                                let selection =
                                    build_default_stream_selection(&streams, true, true, true);
                                if !selection.is_empty() {
                                    let _ = client_for_ctrl.send_stream_selection(&selection).await;
                                }
                            }
                            Ok(CmsEvent::ParticipantUpsert(p)) => {
                                if p.speaking && !p.display_name.is_empty() {
                                    speaking_participants.insert(p.guid, p.display_name);
                                } else {
                                    speaking_participants.remove(&p.guid);
                                }
                                let active: Vec<(String, f32)> = speaking_participants
                                    .keys()
                                    .map(|guid| (guid.clone(), 0.85_f32))
                                    .collect();
                                let _ = speakers_tx.send(active);
                            }
                            Ok(CmsEvent::ParticipantRemoved { guid }) => {
                                if speaking_participants.remove(&guid).is_some() {
                                    let active: Vec<(String, f32)> = speaking_participants
                                        .keys()
                                        .map(|guid| (guid.clone(), 0.85_f32))
                                        .collect();
                                    let _ = speakers_tx.send(active);
                                }
                            }
                            Ok(CmsEvent::Reconnected { call_moved, rejoined }) => {
                                let media_unhealthy = {
                                    let guard = peer_for_ctrl.lock().await;
                                    match guard.as_ref() {
                                        None => true,
                                        Some(p) => {
                                            p.handle.is_ice_disconnected()
                                                || (p.handle.is_connected()
                                                    && p.handle.idle_rx_ms() >= 4_000)
                                        }
                                    }
                                };
                                if call_moved || rejoined || media_unhealthy {
                                    let reason = if rejoined {
                                        "signaling rejoined with fresh JWT"
                                    } else if call_moved {
                                        "CMS call moved to new bridge"
                                    } else {
                                        "signaling reconnected while media was disrupted"
                                    };
                                    if rebuild_cms_media(
                                        reason,
                                        &client_for_ctrl,
                                        &peer_for_ctrl,
                                        &sink_for_ctrl,
                                        &codec_tx_for_ctrl,
                                        &inbound_tx_for_ctrl,
                                        &kf_for_ctrl,
                                        &skf_for_ctrl,
                                        &quality_for_ctrl,
                                        &events_tx_for_ctrl,
                                        sharing_active,
                                        audio_muted,
                                        video_muted,
                                    )
                                    .await
                                    {
                                        reconnect_backoff.record_success();
                                    } else {
                                        reconnect_backoff.record_failure();
                                    }
                                } else {
                                    // WebSocket briefly blipped while UDP stayed healthy: re-sync
                                    // mute state, stream selection, and request fresh keyframes.
                                    let _ = client_for_ctrl
                                        .set_media_status(audio_muted, video_muted, true)
                                        .await;
                                    if let Some(streams) = &last_advertised_streams {
                                        let sel = build_default_stream_selection(
                                            streams, true, true, true,
                                        );
                                        if !sel.is_empty() {
                                            let _ = client_for_ctrl.send_stream_selection(&sel).await;
                                        }
                                    }
                                    if let Some(p) = peer_for_ctrl.lock().await.as_ref() {
                                        p.handle.request_remote_keyframes().await;
                                    }
                                    kf_for_ctrl.store(true, Ordering::Relaxed);
                                    let _ = events_tx_for_ctrl.send(ConferenceEvent::StateChanged(
                                        ConferenceState::Connected,
                                    ));
                                }
                            }
                            Ok(CmsEvent::ServerStreamSelection {
                                extended_video_active,
                            }) => {
                                if !extended_video_active && !sharing_active {
                                    remote_extended_active = false;
                                    if let Some(sm) = peer_for_ctrl
                                        .lock()
                                        .await
                                        .as_ref()
                                        .and_then(|p| p.screen_mid.clone())
                                    {
                                        let _ = inbound_tx_for_ctrl
                                            .send(WebRtcInboundSample::video_ended(sm));
                                    }
                                } else if !extended_video_active && sharing_active {
                                    info!(
                                        "CMS server preempted Extended stream; resetting local sharing_active and returning screen_mid to RecvOnly"
                                    );
                                    sharing_active = false;
                                    // Return `screen_mid` to RecvOnly so we can both receive another
                                    // presenter's Extended stream and cleanly re-offer SendOnly later.
                                    let stop_reoffer = {
                                        let mut guard = peer_for_ctrl.lock().await;
                                        match guard.as_mut() {
                                            Some(p) => match p.screen_mid.clone() {
                                                Some(sm) => p
                                                    .handle
                                                    .set_media_direction(&sm, WebRtcDirection::RecvOnly)
                                                    .await
                                                    .ok()
                                                    .map(|raw_sdp| {
                                                        p.offer_version = p.offer_version.saturating_add(1);
                                                        (
                                                            sm,
                                                            raw_sdp,
                                                            p.offer_version,
                                                            p.audio_mid.clone(),
                                                            p.video_mid.clone(),
                                                        )
                                                    }),
                                                None => None,
                                            },
                                            None => None,
                                        }
                                    };
                                    if let Some((sm, raw_reoffer_sdp, ver, am, vm)) = stop_reoffer {
                                        let reoffer_sdp = prepare_cms_sdp_offer(&raw_reoffer_sdp, ver);
                                        let reoffer_cands = extract_cms_candidates(
                                            &reoffer_sdp,
                                            &[am.as_deref(), vm.as_deref(), Some(sm.as_str())],
                                        );
                                        let streams = vec![CmsOfferStream {
                                            purpose: CmsStreamPurpose::Main,
                                            audio_stream_identifier: am,
                                            video_stream_identifier: vm,
                                        }];
                                        let mut ans_rx = client_for_ctrl.subscribe();
                                        if client_for_ctrl
                                            .send_offer(&reoffer_sdp, &reoffer_cands, &streams)
                                            .await
                                            .is_ok()
                                            && let Some(raw_ans) = tokio::time::timeout(
                                                Duration::from_secs(5),
                                                async {
                                                    while let Ok(ev) = ans_rx.recv().await {
                                                        if let CmsEvent::RemoteSdpAnswer { sdp } = ev {
                                                            return Some(sdp);
                                                        }
                                                    }
                                                    None
                                                },
                                            )
                                            .await
                                            .ok()
                                            .flatten()
                                        {
                                            let norm = normalize_cms_sdp_answer(&raw_ans);
                                            if let Some(p) = peer_for_ctrl.lock().await.as_ref() {
                                                let _ = p.handle.apply_reoffer_answer(&norm).await;
                                            }
                                        }
                                    }
                                }
                            }
                            Ok(CmsEvent::SessionEnded { .. }) => {
                                break;
                            }
                            Ok(_) => {}
                            Err(broadcast::error::RecvError::Lagged(_)) => {}
                            Err(broadcast::error::RecvError::Closed) => break,
                        }
                    }
                    _ = watchdog.tick() => {
                        if !reconnect_backoff.is_ready() {
                            continue;
                        }
                        let rebuild_reason: Option<&'static str> = {
                            let mut guard = peer_for_ctrl.lock().await;
                            match guard.as_mut() {
                                None => Some("previous CMS media reconnect pending"),
                                Some(p) => match crate::resilience::evaluate_webrtc_health(
                                    &p.handle,
                                    &mut p.ice_disconnected_since,
                                    Duration::from_secs(4),
                                    Duration::from_secs(10),
                                ) {
                                    crate::resilience::MediaHealthDecision::NeedRebuild {
                                        reason,
                                    } => Some(reason),
                                    crate::resilience::MediaHealthDecision::Healthy => None,
                                },
                            }
                        };
                        if let Some(reason) = rebuild_reason {
                            if rebuild_cms_media(
                                reason,
                                &client_for_ctrl,
                                &peer_for_ctrl,
                                &sink_for_ctrl,
                                &codec_tx_for_ctrl,
                                &inbound_tx_for_ctrl,
                                &kf_for_ctrl,
                                &skf_for_ctrl,
                                &quality_for_ctrl,
                                &events_tx_for_ctrl,
                                sharing_active,
                                audio_muted,
                                video_muted,
                            )
                            .await
                            {
                                reconnect_backoff.record_success();
                            } else {
                                reconnect_backoff.record_failure();
                            }
                        }
                    }
                }
            }
            pump_for_ctrl.swap_sink(None);
            if let Some(p) = peer_for_ctrl.lock().await.take() {
                p.stop();
            }
        });

        if let Ok(mut tasks) = self.media_tasks.lock() {
            tasks.push(ctrl_and_recovery_task);
        }

        let (_, negotiated_simulcast_rids) = tokio::sync::watch::channel(Vec::new());
        let sfu_subscribed_simulcast_mask = Arc::new(std::sync::atomic::AtomicU8::new(
            conflux_media::SIMULCAST_MASK_ALL,
        ));
        Ok(Some(ConferenceMediaBridge {
            outbound_tx: bridge_outbound_tx,
            inbound_rx,
            speakers_rx,
            cmd_tx,
            keyframe_requested,
            screen_keyframe_requested,
            quality,
            negotiated_video_codec,
            negotiated_simulcast_rids,
            sfu_subscribed_simulcast_mask,
            screen_audio_mode: ScreenAudioMode::MixIntoMainAudio,
            e2ee: None,
        }))
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::default_registry;
    use conflux_cms::{MockCmsConfig, MockCmsServer};
    use conflux_media::webrtc::{WebRtcMediaKind, WebRtcOutboundSample};

    #[test]
    fn prepares_cms_sdp_offer_single_ssrc_and_reoffer_version() {
        let raw_offer = "\
v=0\r\n\
o=str0m-0.26.0 12345 2 IN IP4 0.0.0.0\r\n\
s=-\r\n\
t=0 0\r\n\
m=audio 9 UDP/TLS/RTP/SAVPF 111\r\n\
c=IN IP4 0.0.0.0\r\n\
a=candidate:1 1 udp 2130706175 192.168.1.10 50000 typ host\r\n\
a=sendrecv\r\n\
a=ssrc:1111 cname:audio\r\n\
m=video 9 UDP/TLS/RTP/SAVPF 96 97\r\n\
c=IN IP4 0.0.0.0\r\n\
a=sendrecv\r\n\
a=ssrc:2222 cname:video\r\n\
a=ssrc:3333 cname:video\r\n\
a=ssrc-group:FID 2222 3333\r\n\
m=video 9 UDP/TLS/RTP/SAVPF 96 97\r\n\
c=IN IP4 0.0.0.0\r\n\
a=recvonly\r\n\
a=ssrc:4444 cname:screen\r\n\
a=ssrc:5555 cname:screen\r\n\
a=ssrc-group:FID 4444 5555\r\n";

        let prepared = prepare_cms_sdp_offer(raw_offer, 3);
        assert!(prepared.contains("o=str0m-0.26.0 12345 3 IN IP4 0.0.0.0"));
        assert!(!prepared.contains("a=ssrc-group:FID"));
        assert!(prepared.contains("a=ssrc:1111 cname:audio"));
        assert!(prepared.contains("a=ssrc:2222 cname:video"));
        assert!(!prepared.contains("a=ssrc:3333"));
        assert!(!prepared.contains("a=ssrc:4444"));
        assert!(!prepared.contains("a=ssrc:5555"));
        // Candidates mirrored from first m-section into all 3 bundled m-sections
        assert_eq!(prepared.matches("a=candidate:1 1 udp").count(), 3);
    }

    #[test]
    fn normalizes_real_acano_cms_sdp_answer_for_str0m() {
        let raw_acano = "\
v=0\r\n\
o=Acano 0 0 IN IP4 10.0.0.2\r\n\
s=-\r\n\
c=IN IP4 10.0.0.2\r\n\
b=CT:1500\r\n\
t=0 0\r\n\
a=setup:active\r\n\
a=ice-ufrag:abcd\r\n\
a=ice-pwd:0123456789abcdefghijkl\r\n\
a=fingerprint:sha-256 00:11:22:33:44:55:66:77:88:99:AA:BB:CC:DD:EE:FF:00:11:22:33:44:55:66:77:88:99:AA:BB:CC:DD:EE:FF\r\n\
a=group:BUNDLE a0 v1 s2\r\n\
m=audio 40000 RTP/SAVPF 111\r\n\
a=rtcp-mux\r\n\
a=sendrecv\r\n\
a=candidate:1 1 udp 2130706431 10.0.0.2 40000 typ host \r\n\
a=rtpmap:111 opus/48000/2\r\n\
a=mid:a0\r\n\
m=video 40000 RTP/SAVPF 96\r\n\
b=TIAS:1500000\r\n\
a=rtcp-mux\r\n\
a=sendrecv\r\n\
a=rtcp-fb:* nack pli\r\n\
a=rtpmap:96 VP8/90000\r\n\
a=mid:v1\r\n\
m=video 40000 RTP/SAVPF 96 97\r\n\
b=TIAS:1500000\r\n\
a=rtcp-mux\r\n\
a=sendrecv\r\n\
a=rtpmap:96 VP8/90000\r\n\
a=rtpmap:97 rtx/90000\r\n\
a=rtpmap:97 rtx/90000\r\n\
a=mid:s2\r\n";

        let norm = normalize_cms_sdp_answer(raw_acano);
        assert!(norm.contains("m=audio 40000 UDP/TLS/RTP/SAVPF 111"));
        assert!(norm.contains("m=video 40000 UDP/TLS/RTP/SAVPF 96"));
        assert!(norm.contains("a=rtcp-fb:96 nack pli"));
        assert!(!norm.contains("a=rtcp-fb:* "));
        assert_eq!(norm.matches("a=rtpmap:97 ").count(), 1);
        // Ensure RFC 4566 ordering: b=TIAS appears before any a= line inside the video section.
        let vid_section = norm
            .split("m=video 40000 UDP/TLS/RTP/SAVPF 96\r\n")
            .nth(1)
            .unwrap();
        let b_pos = vid_section.find("b=TIAS:1500000").unwrap();
        let a_pos = vid_section.find("a=").unwrap();
        assert!(
            b_pos < a_pos,
            "b= line must precede a= lines in SDP m-section"
        );
    }

    #[tokio::test]
    async fn cms_provider_detect_probe_join_real_str0m_media_and_leave() {
        let server_peer_holder: Arc<Mutex<Option<WebRtcHandle>>> = Arc::new(Mutex::new(None));
        let holder_cb = Arc::clone(&server_peer_holder);
        let offer_handler = Arc::new(move |offer_sdp: String| {
            let holder = Arc::clone(&holder_cb);
            Box::pin(async move {
                let mut guard = holder.lock().await;
                if let Some(existing) = guard.as_ref() {
                    return existing.accept_reoffer(&offer_sdp).await.ok();
                }
                let bind: SocketAddr = "127.0.0.1:0".parse().unwrap();
                let (peer, answer_sdp) = WebRtcPeer::accept_offer(&offer_sdp, bind).await.ok()?;
                let handle = peer.start();
                *guard = Some(handle);
                Some(answer_sdp)
            })
                as std::pin::Pin<Box<dyn std::future::Future<Output = Option<String>> + Send>>
        });

        let mock = MockCmsServer::start(MockCmsConfig {
            expected_numeric_id: Some("5543327".into()),
            expected_passcode: Some("9850559056".into()),
            offer_handler: Some(offer_handler),
            ..Default::default()
        })
        .await;

        let url = mock.locale_meeting_url("en-US", "5543327", "9850559056");
        let reg = default_registry();
        let provider = reg.detect(&url).expect("registry must auto-detect CMS URL");
        assert_eq!(provider.protocol_id(), "cms");
        assert!(provider.matches_url(&url) >= 90);

        let mut backend = provider.create_backend().unwrap();
        let report = backend.probe(&url).await.expect("CMS probe should succeed");
        assert_eq!(report.protocol_id, "cms");
        assert!(report.summary.contains("Cisco Meeting Server"));

        let mut events = backend.subscribe();
        backend
            .join(&url, "Conflux Tester")
            .await
            .expect("CMS join should succeed");

        let bridge = backend
            .start_webrtc_media()
            .await
            .expect("start_webrtc_media should succeed")
            .expect("CMS must return ConferenceMediaBridge");

        // Wait for real str0m DTLS-SRTP connection on mock CMS server peer and send Opus + VP8 + ScreenVideo!
        let deadline = tokio::time::Instant::now() + Duration::from_secs(6);
        let mut connected = false;
        while tokio::time::Instant::now() < deadline {
            if let Some(sp) = server_peer_holder.lock().await.as_ref()
                && sp.is_connected()
            {
                connected = true;
                break;
            }
            tokio::time::sleep(Duration::from_millis(50)).await;
        }
        assert!(connected, "CMS str0m DTLS-SRTP peer did not connect");

        // Activate Extended screen share transceiver via SDP renegotiation, then push all 3 streams!
        bridge
            .cmd_tx
            .send(WebRtcMediaCommand::SetScreenShareActive {
                active: true,
                width: 1280,
                height: 720,
                has_audio: true,
            })
            .await
            .unwrap();
        tokio::time::sleep(Duration::from_millis(250)).await;

        // Push Opus audio + camera + screen share frames matching the negotiated codec to verify all 3 transceivers!
        let neg_codec = *bridge.negotiated_video_codec.borrow();
        let sample_video = if neg_codec == conflux_media::VideoCodec::H264 {
            vec![0x00, 0x00, 0x00, 0x01, 0x65, 0x88, 0x84, 0x21, 0xa0, 0x00]
        } else {
            vec![0x10, 0x00, 0x00, 0x9d, 0x01, 0x2a, 0x40, 0x01, 0xf0, 0x00]
        };
        for _ in 0..8 {
            let _ = bridge
                .outbound_tx
                .send(WebRtcOutboundSample::audio(vec![0xF8, 0xFF, 0xFE], 20))
                .await;
            let _ = bridge
                .outbound_tx
                .send(WebRtcOutboundSample::video(
                    WebRtcMediaKind::Video,
                    neg_codec,
                    sample_video.clone(),
                    33,
                ))
                .await;
            let _ = bridge
                .outbound_tx
                .send(WebRtcOutboundSample::video(
                    WebRtcMediaKind::ScreenVideo,
                    neg_codec,
                    sample_video.clone(),
                    33,
                ))
                .await;
            tokio::time::sleep(Duration::from_millis(25)).await;
        }

        let deadline = tokio::time::Instant::now() + Duration::from_secs(3);
        let (mut rx_a, mut rx_v) = (0, 0);
        while tokio::time::Instant::now() < deadline {
            if let Some(sp) = server_peer_holder.lock().await.as_ref() {
                rx_a = sp.rx_audio_count();
                rx_v = sp.rx_video_count();
                if rx_a > 0 && rx_v >= 2 {
                    break;
                }
            }
            tokio::time::sleep(Duration::from_millis(40)).await;
        }
        assert!(rx_a > 0, "expected CMS server peer to receive Opus audio");
        assert!(
            rx_v >= 2,
            "expected CMS server peer to receive camera + screen video frames, got {rx_v}"
        );

        // Chat + Raise hand roundtrip via MeetingBackend trait
        backend
            .send_chat("Hi from Conflux CMS!")
            .await
            .expect("CMS chat should succeed");
        backend
            .set_raise_hand(true)
            .await
            .expect("CMS raise hand should succeed");

        let mut saw_chat = false;
        let deadline = tokio::time::Instant::now() + Duration::from_secs(3);
        while tokio::time::Instant::now() < deadline && !saw_chat {
            if let Ok(Ok(ConferenceEvent::ChatReceived(msg))) =
                tokio::time::timeout(Duration::from_millis(300), events.recv()).await
                && msg.text == "Hi from Conflux CMS!"
            {
                saw_chat = true;
            }
        }
        assert!(saw_chat, "expected ChatReceived event from CMS");

        backend.leave().await.expect("CMS leave should succeed");
        if let Some(sp) = server_peer_holder.lock().await.take() {
            sp.stop();
        }
    }

    #[tokio::test]
    async fn cms_host_moderation_mute_admit_kick_and_spotlight_e2e() {
        let server = conflux_cms::mock_server::MockCmsServer::start(
            conflux_cms::mock_server::MockCmsConfig {
                expected_numeric_id: Some("777001".into()),
                expected_passcode: Some("hostpass".into()),
                join_as_host: true,
                ..Default::default()
            },
        )
        .await;
        let url = server.locale_meeting_url("de-DE", "777001", "hostpass");
        let remote_guid = server.remote_participant_guid().to_string();

        let mut backend = CmsBackend::new();
        let mut events = backend.subscribe();
        backend.join(&url, "CMS Host").await.expect("host join CMS");

        // Wait until self ParticipantUpsert upgrades capabilities to moderator_controls=true
        let deadline = tokio::time::Instant::now() + Duration::from_secs(4);
        let mut upgraded = false;
        while tokio::time::Instant::now() < deadline && !upgraded {
            if let Ok(Ok(ConferenceEvent::CapabilitiesChanged(caps))) =
                tokio::time::timeout(Duration::from_millis(200), events.recv()).await
                && caps.moderator_controls
            {
                upgraded = true;
            }
        }
        assert!(
            upgraded,
            "CMS host should emit CapabilitiesChanged(moderator_controls=true)"
        );
        assert!(backend.capabilities().moderator_controls);

        let mod_ctl = backend
            .moderation()
            .expect("CMS host must expose ModeratorController");

        // Wait briefly for remote participant to populate roster
        let r_deadline = tokio::time::Instant::now() + Duration::from_secs(2);
        while tokio::time::Instant::now() < r_deadline
            && !backend
                .participants()
                .await
                .iter()
                .any(|p| p.id == remote_guid)
        {
            tokio::time::sleep(Duration::from_millis(40)).await;
        }

        // Exercise every CMS host moderation RPC: mute, unmute, mute_all, admit_guest, spotlight, kick
        mod_ctl
            .mute_participant(&remote_guid, true)
            .await
            .expect("mute_participant");
        mod_ctl
            .mute_participant(&remote_guid, false)
            .await
            .expect("unmute_participant");
        mod_ctl.mute_all(false).await.expect("mute_all");
        mod_ctl
            .admit_guest("lobby-guest-1", true)
            .await
            .expect("admit_guest allow");
        mod_ctl
            .admit_guest("lobby-guest-2", false)
            .await
            .expect("admit_guest deny");
        mod_ctl
            .assign_presenter(&remote_guid)
            .await
            .expect("assign_presenter spotlight");
        mod_ctl
            .kick_participant(&remote_guid)
            .await
            .expect("kick_participant");

        let ops = server.received_moderation_ops().await;
        assert!(
            ops.iter().any(|(m, p, d)| {
                m == "PUT"
                    && p == &format!("/api/call/participants/{remote_guid}")
                    && d.get("audioMuted").and_then(|v| v.as_bool()) == Some(true)
            }),
            "expected PUT audioMuted=true, got {ops:?}"
        );
        assert!(
            ops.iter().any(|(m, p, d)| {
                m == "PUT"
                    && p == "/api/call/participants/lobby-guest-1"
                    && d.get("awaitingActivation").and_then(|v| v.as_bool()) == Some(false)
            }),
            "expected PUT awaitingActivation=false, got {ops:?}"
        );
        assert!(
            ops.iter()
                .any(|(m, p, _)| { m == "DELETE" && p == "/api/call/participants/lobby-guest-2" }),
            "expected DELETE deny lobby guest, got {ops:?}"
        );
        assert!(
            ops.iter().any(|(m, p, d)| {
                m == "PUT"
                    && p == &format!("/api/call/participants/{remote_guid}")
                    && d.get("isImportant").and_then(|v| v.as_bool()) == Some(true)
            }),
            "expected PUT isImportant=true, got {ops:?}"
        );
        assert!(
            ops.iter().any(|(m, p, _)| {
                m == "DELETE" && p == &format!("/api/call/participants/{remote_guid}")
            }),
            "expected DELETE kick participant, got {ops:?}"
        );

        backend.leave().await.expect("host leave CMS");
    }

    #[tokio::test]
    async fn cms_can_reshare_after_server_preempts_extended_stream() {
        let server_peer_holder: Arc<Mutex<Option<WebRtcHandle>>> = Arc::new(Mutex::new(None));
        let holder_cb = Arc::clone(&server_peer_holder);
        let offer_handler = Arc::new(move |offer_sdp: String| {
            let holder = Arc::clone(&holder_cb);
            Box::pin(async move {
                let mut guard = holder.lock().await;
                if let Some(existing) = guard.as_ref() {
                    return existing.accept_reoffer(&offer_sdp).await.ok();
                }
                let bind: SocketAddr = "127.0.0.1:0".parse().unwrap();
                let (peer, answer_sdp) = WebRtcPeer::accept_offer(&offer_sdp, bind).await.ok()?;
                let handle = peer.start();
                *guard = Some(handle);
                Some(answer_sdp)
            })
                as std::pin::Pin<Box<dyn std::future::Future<Output = Option<String>> + Send>>
        });

        let mock = MockCmsServer::start(MockCmsConfig {
            expected_numeric_id: Some("5543327".into()),
            expected_passcode: Some("9850559056".into()),
            offer_handler: Some(offer_handler),
            stop_screenshare_after_ms: Some(900),
            ..Default::default()
        })
        .await;

        let url = mock.locale_meeting_url("en-US", "5543327", "9850559056");
        let reg = default_registry();
        let mut backend = reg.create_backend_for_url(&url).unwrap();
        let mut events = backend.subscribe();
        backend.join(&url, "CMS Presenter").await.expect("join CMS");

        let bridge = backend
            .start_webrtc_media()
            .await
            .expect("start CMS media")
            .expect("CMS media bridge");

        // Wait for initial SDP offer (offer #1)
        let d1 = tokio::time::Instant::now() + Duration::from_secs(4);
        while tokio::time::Instant::now() < d1 && mock.received_offer_count().await < 1 {
            tokio::time::sleep(Duration::from_millis(30)).await;
        }
        assert_eq!(mock.received_offer_count().await, 1);

        // Start screen share -> triggers re-offer #2
        bridge
            .cmd_tx
            .send(WebRtcMediaCommand::SetScreenShareActive {
                active: true,
                width: 1280,
                height: 720,
                has_audio: false,
            })
            .await
            .unwrap();
        let d2 = tokio::time::Instant::now() + Duration::from_secs(4);
        while tokio::time::Instant::now() < d2 && mock.received_offer_count().await < 2 {
            tokio::time::sleep(Duration::from_millis(30)).await;
        }
        assert_eq!(
            mock.received_offer_count().await,
            2,
            "initial screen share must send re-offer #2"
        );

        // Wait for mock server to preempt our Extended stream via ServerStreamSelection(false)
        let mut saw_stopped = false;
        let d3 = tokio::time::Instant::now() + Duration::from_secs(4);
        while tokio::time::Instant::now() < d3 && !saw_stopped {
            if let Ok(Ok(ConferenceEvent::ScreenShareStopped { .. })) =
                tokio::time::timeout(Duration::from_millis(200), events.recv()).await
            {
                saw_stopped = true;
            }
        }
        assert!(
            saw_stopped,
            "expected ServerStreamSelection(extended=false) to emit ScreenShareStopped"
        );

        // Wait briefly for ServerStreamSelection(false) RecvOnly sync to settle before re-sharing
        tokio::time::sleep(Duration::from_millis(120)).await;
        let offers_before_reshare = mock.received_offer_count().await;

        // Now user clicks Share again -> must send a fresh SendOnly re-offer (not silently dropped!)
        bridge
            .cmd_tx
            .send(WebRtcMediaCommand::SetScreenShareActive {
                active: true,
                width: 1280,
                height: 720,
                has_audio: false,
            })
            .await
            .unwrap();
        let d4 = tokio::time::Instant::now() + Duration::from_secs(3);
        while tokio::time::Instant::now() < d4
            && mock.received_offer_count().await <= offers_before_reshare
        {
            tokio::time::sleep(Duration::from_millis(40)).await;
        }
        let all_offers = mock.received_offers().await;
        assert!(
            all_offers.len() > offers_before_reshare
                && all_offers
                    .last()
                    .is_some_and(|sdp| sdp.contains("a=sendonly")),
            "R2.13: re-sharing after CMS ServerStreamSelection(extended=false) must send a fresh a=sendonly re-offer (before={offers_before_reshare}, total={})",
            all_offers.len()
        );

        backend.leave().await.expect("leave CMS");
    }

    #[tokio::test]
    async fn cms_join_with_lobby_emits_single_connected_and_stays_in_lobby() {
        let mock = MockCmsServer::start(MockCmsConfig {
            expected_numeric_id: Some("5543327".into()),
            expected_passcode: Some("9850559056".into()),
            lobby_delay_ms: Some(1200),
            ..Default::default()
        })
        .await;

        let url = mock.locale_meeting_url("en-US", "5543327", "9850559056");
        let reg = default_registry();
        let mut backend = reg.create_backend_for_url(&url).unwrap();
        let mut events = backend.subscribe();
        backend
            .join(&url, "CMS Lobby Guest")
            .await
            .expect("join CMS");

        let mut states = Vec::new();
        let deadline = tokio::time::Instant::now() + Duration::from_millis(350);
        while tokio::time::Instant::now() < deadline {
            if let Ok(Ok(ConferenceEvent::StateChanged(st))) =
                tokio::time::timeout(Duration::from_millis(40), events.recv()).await
            {
                states.push(st);
            }
        }
        let connected_count = states
            .iter()
            .filter(|s| matches!(s, ConferenceState::Connected))
            .count();
        assert_eq!(
            connected_count, 1,
            "R6.5: CmsBackend::join must not emit duplicate ConferenceState::Connected that can race with InLobby (states={states:?})"
        );
        assert_eq!(
            states.last(),
            Some(&ConferenceState::InLobby),
            "R6.5: Lobby guest must remain in ConferenceState::InLobby while awaitingActivation (states={states:?})"
        );

        backend.leave().await.expect("leave CMS");
    }

    #[tokio::test]
    async fn cms_extended_presentation_stream_is_tagged_as_screen_video() {
        let server_peer_holder: Arc<Mutex<Option<WebRtcHandle>>> = Arc::new(Mutex::new(None));
        let holder_cb = Arc::clone(&server_peer_holder);
        let offer_handler = Arc::new(move |offer_sdp: String| {
            let holder = Arc::clone(&holder_cb);
            Box::pin(async move {
                let mut guard = holder.lock().await;
                if let Some(existing) = guard.as_ref() {
                    return existing.accept_reoffer(&offer_sdp).await.ok();
                }
                let bind: SocketAddr = "127.0.0.1:0".parse().unwrap();
                let (peer, answer_sdp) = WebRtcPeer::accept_offer(&offer_sdp, bind).await.ok()?;
                let handle = peer.start();
                *guard = Some(handle);
                Some(answer_sdp)
            })
                as std::pin::Pin<Box<dyn std::future::Future<Output = Option<String>> + Send>>
        });

        let mock = MockCmsServer::start(MockCmsConfig {
            expected_numeric_id: Some("5543327".into()),
            expected_passcode: Some("9850559056".into()),
            offer_handler: Some(offer_handler),
            ..Default::default()
        })
        .await;

        let url = mock.locale_meeting_url("en-US", "5543327", "9850559056");
        let reg = default_registry();
        let mut backend = reg.create_backend_for_url(&url).unwrap();
        backend.join(&url, "CMS Viewer").await.expect("join CMS");

        let mut bridge = backend
            .start_webrtc_media()
            .await
            .expect("start CMS media")
            .expect("CMS media bridge");

        let deadline = tokio::time::Instant::now() + Duration::from_secs(6);
        let mut connected = false;
        while tokio::time::Instant::now() < deadline {
            if let Some(sp) = server_peer_holder.lock().await.as_ref()
                && sp.is_connected()
            {
                connected = true;
                break;
            }
            tokio::time::sleep(Duration::from_millis(40)).await;
        }
        assert!(connected, "CMS str0m peer did not connect");

        // Server sends a presentation video frame on the Extended screen_mid transceiver.
        let neg_codec = *bridge.negotiated_video_codec.borrow();
        let sample_video = if neg_codec == conflux_media::VideoCodec::H264 {
            vec![0x00, 0x00, 0x00, 0x01, 0x65, 0x88, 0x84, 0x21, 0xa0, 0x00]
        } else {
            vec![0x10, 0x00, 0x00, 0x9d, 0x01, 0x2a, 0x40, 0x01, 0xf0, 0x00]
        };
        if let Some(sp) = server_peer_holder.lock().await.as_ref() {
            let tx = sp.outbound_tx.clone();
            for _ in 0..8 {
                let _ = tx
                    .send(WebRtcOutboundSample::video(
                        WebRtcMediaKind::ScreenVideo,
                        neg_codec,
                        sample_video.clone(),
                        33,
                    ))
                    .await;
                tokio::time::sleep(Duration::from_millis(25)).await;
            }
        }

        let mut pres_sample = None;
        let rx_deadline = tokio::time::Instant::now() + Duration::from_secs(3);
        while tokio::time::Instant::now() < rx_deadline {
            if let Ok(Ok(sample)) =
                tokio::time::timeout(Duration::from_millis(120), bridge.inbound_rx.recv()).await
                && sample.label.as_deref() == Some("Presentation")
            {
                pres_sample = Some(sample);
                break;
            }
        }
        let sample = pres_sample.expect("Expected inbound CMS Presentation frame");
        assert_eq!(
            sample.kind,
            WebRtcMediaKind::ScreenVideo,
            "R8.1: CMS Extended presentation stream must be tagged as WebRtcMediaKind::ScreenVideo"
        );

        backend.leave().await.expect("leave CMS");
    }

    #[tokio::test]
    async fn cms_moderator_mute_all_surfaces_rpc_error_when_disconnected() {
        let mock = MockCmsServer::start(MockCmsConfig {
            expected_numeric_id: Some("5543327".into()),
            expected_passcode: Some("9850559056".into()),
            join_as_host: true,
            ..Default::default()
        })
        .await;
        let url = mock.locale_meeting_url("en-US", "5543327", "9850559056");
        let mut backend = CmsBackend::new();
        backend.join(&url, "CMS Host").await.expect("join CMS host");

        let deadline = tokio::time::Instant::now() + Duration::from_secs(2);
        while tokio::time::Instant::now() < deadline && backend.participants().await.len() < 2 {
            tokio::time::sleep(Duration::from_millis(30)).await;
        }
        assert!(
            backend.participants().await.len() >= 2,
            "expected self + remote participant"
        );
        let mod_ctl = backend.moderation().expect("CMS host ModeratorController");
        // Close the underlying CMS client transport while keeping `participants` populated
        // so `CmsModeratorAdapter::mute_all` attempts the RPC and hits a transport failure.
        let inner_client = backend
            .client
            .lock()
            .await
            .clone()
            .expect("inner CmsClient");
        let _ = inner_client.leave().await;

        let res = tokio::time::timeout(Duration::from_secs(6), mod_ctl.mute_all(false))
            .await
            .expect("mute_all must not hang");
        assert!(
            res.is_err(),
            "R8.4: CmsModeratorAdapter::mute_all must surface RPC error instead of returning Ok(())"
        );
        let _ = backend.leave().await;
    }

    #[tokio::test]
    async fn cms_remote_screen_share_stop_selection_emits_video_ended_for_screen_mid() {
        let server_peer_holder: Arc<Mutex<Option<WebRtcHandle>>> = Arc::new(Mutex::new(None));
        let holder_cb = Arc::clone(&server_peer_holder);
        let offer_handler = Arc::new(move |offer_sdp: String| {
            let holder = Arc::clone(&holder_cb);
            Box::pin(async move {
                let mut guard = holder.lock().await;
                if let Some(existing) = guard.as_ref() {
                    return existing.accept_reoffer(&offer_sdp).await.ok();
                }
                let bind: SocketAddr = "127.0.0.1:0".parse().unwrap();
                let (peer, answer_sdp) = WebRtcPeer::accept_offer(&offer_sdp, bind).await.ok()?;
                let handle = peer.start();
                *guard = Some(handle);
                Some(answer_sdp)
            })
                as std::pin::Pin<Box<dyn std::future::Future<Output = Option<String>> + Send>>
        });

        let mock = MockCmsServer::start(MockCmsConfig {
            expected_numeric_id: Some("5543327".into()),
            expected_passcode: Some("9850559056".into()),
            offer_handler: Some(offer_handler),
            stop_screenshare_after_ms: Some(900),
            ..Default::default()
        })
        .await;

        let url = mock.locale_meeting_url("en-US", "5543327", "9850559056");
        let mut backend = CmsBackend::new();
        backend.join(&url, "CMS Viewer").await.expect("join CMS");
        // Local user is NOT sharing (`sharing_active == false`); server stops a remote Extended share.
        let mut bridge = backend
            .start_webrtc_media()
            .await
            .expect("start CMS media")
            .expect("CMS media bridge");

        let mut saw_ended = false;
        let deadline = tokio::time::Instant::now() + Duration::from_secs(2);
        while tokio::time::Instant::now() < deadline {
            if let Ok(Ok(sample)) =
                tokio::time::timeout(Duration::from_millis(120), bridge.inbound_rx.recv()).await
                && sample.ended
            {
                saw_ended = true;
                break;
            }
        }
        assert!(
            saw_ended,
            "R12.2: CMS ServerStreamSelection(extended_video_active=false) while viewing must emit video_ended(screen_mid)"
        );

        let _ = backend.leave().await;
    }

    #[tokio::test]
    async fn cms_backend_withholds_connected_when_rejoin_media_rebuild_fails() {
        let offer_count = Arc::new(std::sync::atomic::AtomicUsize::new(0));
        let offer_count_cb = Arc::clone(&offer_count);
        let server_peers: Arc<Mutex<Vec<conflux_media::webrtc::WebRtcHandle>>> =
            Arc::new(Mutex::new(Vec::new()));
        let peers_cb = Arc::clone(&server_peers);
        let offer_handler = Arc::new(move |offer_sdp: String| {
            let cnt = offer_count_cb.fetch_add(1, std::sync::atomic::Ordering::SeqCst);
            let peers_c = Arc::clone(&peers_cb);
            Box::pin(async move {
                if cnt > 0 {
                    // Fail post-rejoin rebuild_cms_media() deterministically
                    return Some("v=0\r\ninvalid".to_string());
                }
                let bind: SocketAddr = "127.0.0.1:0".parse().unwrap();
                let (peer, answer_sdp) = WebRtcPeer::accept_offer(&offer_sdp, bind).await.ok()?;
                peers_c.lock().await.push(peer.start());
                Some(answer_sdp)
            })
                as std::pin::Pin<Box<dyn std::future::Future<Output = Option<String>> + Send>>
        });

        let mock = MockCmsServer::start(MockCmsConfig {
            expected_numeric_id: Some("5543327".into()),
            expected_passcode: Some("9850559056".into()),
            offer_handler: Some(offer_handler),
            drop_ws_after_ms: Some(1600),
            expire_jwt_on_drop: true,
            ..Default::default()
        })
        .await;

        let url = mock.locale_meeting_url("en-US", "5543327", "9850559056");
        let mut backend = CmsBackend::new();
        let mut events = backend.subscribe();
        backend.join(&url, "CMS Reconnect").await.expect("join CMS");
        let _bridge = backend
            .start_webrtc_media()
            .await
            .expect("start CMS media")
            .expect("CMS media bridge");

        let mut saw_reconnecting = false;
        let mut saw_false_connected = false;
        let deadline = tokio::time::Instant::now() + Duration::from_millis(3200);
        while tokio::time::Instant::now() < deadline {
            if let Ok(Ok(ev)) =
                tokio::time::timeout(Duration::from_millis(100), events.recv()).await
            {
                match ev {
                    ConferenceEvent::Error(msg) if msg.contains("Reconnecting Cisco Meeting") => {
                        saw_reconnecting = true;
                    }
                    ConferenceEvent::StateChanged(ConferenceState::Connected)
                        if saw_reconnecting =>
                    {
                        saw_false_connected = true;
                    }
                    _ => {}
                }
            }
        }
        assert!(
            saw_reconnecting,
            "expected CMS WS drop + Reconnecting error event"
        );
        assert!(
            !saw_false_connected,
            "R16.2: CmsBackend must NOT emit false-green Connected when rejoin media rebuild fails"
        );

        let _ = backend.leave().await;
    }

    #[tokio::test]
    async fn cms_lobby_admission_reaches_connected_even_after_start_webrtc_media() {
        let server_peers: Arc<Mutex<Vec<conflux_media::webrtc::WebRtcHandle>>> =
            Arc::new(Mutex::new(Vec::new()));
        let peers_cb = Arc::clone(&server_peers);
        let offer_handler = Arc::new(move |offer_sdp: String| {
            let peers_c = Arc::clone(&peers_cb);
            Box::pin(async move {
                let bind: SocketAddr = "127.0.0.1:0".parse().unwrap();
                let (peer, answer_sdp) = WebRtcPeer::accept_offer(&offer_sdp, bind).await.ok()?;
                peers_c.lock().await.push(peer.start());
                Some(answer_sdp)
            })
                as std::pin::Pin<Box<dyn std::future::Future<Output = Option<String>> + Send>>
        });
        let mock = MockCmsServer::start(MockCmsConfig {
            expected_numeric_id: Some("5543327".into()),
            expected_passcode: Some("9850559056".into()),
            mid_call_lobby_after_ms: Some(300),
            offer_handler: Some(offer_handler),
            ..Default::default()
        })
        .await;

        let url = mock.locale_meeting_url("en-US", "5543327", "9850559056");
        let mut backend = CmsBackend::new();
        let mut events = backend.subscribe();
        backend.join(&url, "Lobby Guest").await.expect("join CMS");
        let _bridge = backend
            .start_webrtc_media()
            .await
            .expect("start CMS media")
            .expect("CMS media bridge");

        let mut saw_lobby = false;
        let mut saw_admitted_connected = false;
        let deadline = tokio::time::Instant::now() + Duration::from_millis(1600);
        while tokio::time::Instant::now() < deadline && !saw_admitted_connected {
            if let Ok(Ok(ConferenceEvent::StateChanged(st))) =
                tokio::time::timeout(Duration::from_millis(100), events.recv()).await
            {
                match st {
                    ConferenceState::InLobby => saw_lobby = true,
                    ConferenceState::Connected if saw_lobby => {
                        saw_admitted_connected = true;
                    }
                    _ => {}
                }
            }
        }
        assert!(saw_lobby, "expected CMS guest to enter InLobby");
        assert!(
            saw_admitted_connected,
            "R17.1: CMS lobby admission must deliver ConferenceState::Connected even after start_webrtc_media() set media_active"
        );

        let _ = backend.leave().await;
    }

    #[tokio::test]
    async fn cms_initial_start_webrtc_media_sends_stream_selection_on_advertisement() {
        let mock = MockCmsServer::start(MockCmsConfig {
            expected_numeric_id: Some("5543327".into()),
            expected_passcode: Some("9850559056".into()),
            ..Default::default()
        })
        .await;

        let url = mock.locale_meeting_url("en-US", "5543327", "9850559056");
        let mut backend = CmsBackend::new();
        backend.join(&url, "Stream Sub").await.expect("join CMS");
        let _bridge = backend
            .start_webrtc_media()
            .await
            .expect("start CMS media")
            .expect("CMS media bridge");

        let deadline = tokio::time::Instant::now() + Duration::from_millis(1200);
        let mut count = 0;
        while tokio::time::Instant::now() < deadline {
            count = mock.received_selection_count().await;
            if count >= 1 {
                break;
            }
            tokio::time::sleep(Duration::from_millis(40)).await;
        }
        assert!(
            count >= 1,
            "R17.2: CMS initial start_webrtc_media() must receive /api/call/streams/advertisement and send /api/call/streams/selection (count={count})"
        );

        let _ = backend.leave().await;
    }
}
