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

use crate::client::build_default_stream_selection;
use crate::{
    CmsClient, CmsError, CmsEvent, CmsIceCandidate, CmsMeetingUrl, CmsOfferStream, CmsParticipant,
    CmsSessionState, CmsStreamPurpose, CmsStreamSizeHint,
};
use async_trait::async_trait;
use conflux_core::protocol::{
    BackendProbeReport, Capabilities, ConferenceChatMessage, ConferenceEvent,
    ConferenceMediaBridge, ConferenceParticipant, ConferenceRole, ConferenceState, CoreError,
    CoreResult, MeetingBackend, MeetingProvider, ModeratorController, ScreenAudioMode,
    WebRtcMediaCommand,
};
use conflux_rtc::webrtc::{
    WebRtcDirection, WebRtcHandle, WebRtcInboundSample, WebRtcOfferOptions, WebRtcOutboundSample,
    WebRtcPeer, WebRtcSessionConfig, WebRtcVideoCodecPolicy,
};
use conflux_rtc::{AdaptiveBitrateConfig, AdaptiveVideoQuality};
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
        breakout_duration: false,
        breakout_free_join: false,
        breakout_broadcast: false,
        presentation_view: false,
        whiteboard_draw: false,
        raise_hand: true,
        reactions: false,
        reaction_palette: conflux_core::protocol::ReactionPalette::None,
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

    fn owns_custom_scheme(&self, raw_url: &str) -> bool {
        raw_url
            .trim()
            .get(..6)
            .is_some_and(|p| p.eq_ignore_ascii_case("cms://"))
    }

    fn matches_url(&self, url: &str) -> u8 {
        CmsMeetingUrl::match_score(url)
    }

    fn error_requests_passcode(&self, err: &str) -> bool {
        err.to_ascii_lowercase().contains("invalidpasscode")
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
    shared_cname: String,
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
        CmsError::Unauthorized(_) => CoreError::PasscodeRequired(format!("CMS 401: {e}")),
        CmsError::Forbidden(m) => CoreError::Auth(m),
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

/// Generates a 16-character mixed-case alphanumeric CNAME matching Chrome's WebRTC CNAME format.
/// Generated once per [`CmsActivePeer`] and reused across all mid-call re-offers per RFC 3550 §6.5.1.
pub(crate) fn generate_cms_cname() -> String {
    const CNAME_ALPHABET: &[u8] = b"ABCDEFGHIJKLMNOPQRSTUVWXYZabcdefghijklmnopqrstuvwxyz0123456789";
    let uuid_bytes = *uuid::Uuid::new_v4().as_bytes();
    uuid_bytes
        .iter()
        .map(|b| CNAME_ALPHABET[(*b as usize) % CNAME_ALPHABET.len()] as char)
        .collect()
}

/// Adapts a `str0m` Unified Plan SDP offer for Cisco Meeting Server (Acano) Web Bridge 3:
/// - Scrubs `o=str0m-... 0.0.0.0` to Chrome's `o=- <sessid> <ver> IN IP4 127.0.0.1` and sets the
///   `o=` session version (`2` for initial offer, `3`, `4`, ... for mid-call re-offers) per
///   RFC 3264 §8 so Acano recognizes renegotiations (e.g. Extended screen share).
/// - Unifies `a=ssrc:<id> cname:<val>` across all sending tracks to `shared_cname` (immutable
///   across mid-call re-offers per RFC 5576 §6.1 / RFC 3550 §6.5.1).
/// - Removes `a=ssrc-group:FID` and the secondary RTX `a=ssrc:` lines so Acano's single-SSRC
///   video demuxer binds directly to the primary media SSRC.
/// - Omits `a=ssrc:` and `a=msid:` lines from `a=recvonly` / `a=inactive` m-sections and trims
///   `a=msid-semantic: WMS ...` to only non-placeholder (`!= "-"`) stream IDs referenced by kept `a=msid:` lines.
/// - Injects `a=rtcp-rsize` after `a=rtcp-mux` in each `m=` section when missing.
/// - Strips inline `a=candidate:` lines on initial offers (`keep_inline_candidates = false`)
///   because CMS Web Bridge 3 transmits ICE candidates out-of-band in the JSON `candidates` array.
pub(crate) fn prepare_cms_sdp_offer(raw: &str, session_version: u32, shared_cname: &str) -> String {
    prepare_cms_sdp_offer_with_options(raw, session_version, shared_cname, false)
}

pub(crate) fn prepare_cms_sdp_offer_with_options(
    raw: &str,
    session_version: u32,
    shared_cname: &str,
    keep_inline_candidates: bool,
) -> String {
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
                if parts[0].starts_with("str0m") {
                    parts[0] = "-".to_string();
                }
                parts[2] = session_version.to_string();
                if parts.len() >= 6 && parts[5] == "0.0.0.0" {
                    parts[5] = "127.0.0.1".to_string();
                }
                session_lines.push(format!("o={}", parts.join(" ")));
            } else {
                session_lines.push((*line).to_string());
            }
        } else {
            session_lines.push((*line).to_string());
        }
    }

    // Collect stream IDs actually referenced by retained `a=msid:` lines (excluding recvonly/inactive and "-").
    let mut active_stream_ids: Vec<String> = Vec::new();
    for sec in &media_sections {
        let is_recv_or_inactive = sec.iter().any(|l| *l == "a=recvonly" || *l == "a=inactive");
        if is_recv_or_inactive {
            continue;
        }
        for l in sec {
            if let Some(rest) = l.strip_prefix("a=msid:")
                && let Some(stream_id) = rest.split_whitespace().next()
                && stream_id != "-"
                && !active_stream_ids.iter().any(|s| s == stream_id)
            {
                active_stream_ids.push(stream_id.to_string());
            }
        }
    }

    let mut out = String::with_capacity(raw.len());
    for l in &session_lines {
        if l.starts_with("a=msid-semantic:") {
            if !active_stream_ids.is_empty() {
                out.push_str(&format!(
                    "a=msid-semantic: WMS {}\r\n",
                    active_stream_ids.join(" ")
                ));
            } else {
                out.push_str("a=msid-semantic: WMS\r\n");
            }
            continue;
        }
        out.push_str(l);
        out.push_str("\r\n");
    }

    let primary_candidates: Vec<&str> = if keep_inline_candidates {
        media_sections
            .iter()
            .find_map(|sec| {
                let cands: Vec<&str> = sec
                    .iter()
                    .copied()
                    .filter(|l| l.starts_with("a=candidate:"))
                    .collect();
                (!cands.is_empty()).then_some(cands)
            })
            .unwrap_or_default()
    } else {
        Vec::new()
    };

    for sec in media_sections {
        let is_recv_or_inactive = sec.iter().any(|l| *l == "a=recvonly" || *l == "a=inactive");
        let has_rtcp_rsize = sec.contains(&"a=rtcp-rsize");
        let sec_has_candidates = sec.iter().any(|l| l.starts_with("a=candidate:"));
        let mut need_replicated_candidates =
            keep_inline_candidates && !sec_has_candidates && !primary_candidates.is_empty();
        let mut rtx_ssrcs: std::collections::HashSet<&str> = std::collections::HashSet::new();
        for l in &sec {
            if let Some(rest) = l.strip_prefix("a=ssrc-group:FID ") {
                let parts: Vec<&str> = rest.split_whitespace().collect();
                for rtx in parts.iter().skip(1) {
                    rtx_ssrcs.insert(*rtx);
                }
            }
        }
        for l in &sec {
            if l.starts_with("a=ssrc-group:FID ")
                || (!keep_inline_candidates && l.starts_with("a=candidate:"))
            {
                continue;
            }
            if is_recv_or_inactive && l.starts_with("a=msid:") {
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
                if let Some((ssrc, attr)) = rest.split_once(' ')
                    && attr.starts_with("cname:")
                {
                    out.push_str(&format!("a=ssrc:{ssrc} cname:{shared_cname}\r\n"));
                    continue;
                }
            }
            out.push_str(l);
            out.push_str("\r\n");
            if need_replicated_candidates && l.starts_with("c=") {
                for cand in &primary_candidates {
                    out.push_str(cand);
                    out.push_str("\r\n");
                }
                need_replicated_candidates = false;
            }
            if *l == "a=rtcp-mux" && !has_rtcp_rsize {
                out.push_str("a=rtcp-rsize\r\n");
            }
        }
        if need_replicated_candidates {
            for cand in &primary_candidates {
                out.push_str(cand);
                out.push_str("\r\n");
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

mod backend_impl;
mod media;
mod media_loop;
#[cfg(test)]
mod parity_tests;
#[cfg(test)]
mod tests;

#[cfg(test)]
use media::extract_cms_candidates;
use media::{establish_cms_webrtc_peer, send_stream_size_hint};
use media_loop::spawn_cms_media_control_loop;
