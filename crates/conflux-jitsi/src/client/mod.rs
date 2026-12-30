//! Pure-Rust Jitsi Meet XMPP-over-WebSocket (RFC 7395) + MUC (XEP-0045) + Jingle signaling client.

use crate::error::{JitsiError, Result};
use crate::jingle::{JingleStanza, parse_jingle_iq};
use crate::url::JitsiMeetingUrl;
use futures_util::{SinkExt, StreamExt};
use jiff::Timestamp;
use regex::Regex;
use reqwest::Client;
use roxmltree::Document;
use std::collections::HashMap;
use std::sync::Arc;
use tokio::sync::{Mutex, RwLock, broadcast, mpsc};
use tokio_tungstenite::tungstenite::Message;
use tokio_tungstenite::tungstenite::client::IntoClientRequest;
use tokio_tungstenite::tungstenite::http::HeaderValue;
use tracing::{debug, info, warn};
use uuid::Uuid;

use conflux_common::{BROWSER_ACCEPT_LANGUAGE, BROWSER_USER_AGENT, derive_http_origin};

mod controls;
mod message_json;
mod reconnect;
#[cfg(test)]
mod tests;
mod xmpp;

use controls::*;
pub use controls::{
    apply_jitsi_poll_answer, build_colibri_receiver_constraints, parse_colibri_dominant_speaker,
    parse_colibri_sender_constraints, parse_jitsi_breakout_rooms, parse_jitsi_new_poll,
    snap_jvb_height,
};

fn build_jitsi_ws_request(
    ws_url: &str,
    subprotocol: Option<&'static str>,
) -> Result<tokio_tungstenite::tungstenite::handshake::client::Request> {
    let mut req = ws_url.into_client_request().map_err(|_| {
        JitsiError::WebSocket(format!(
            "Invalid Jitsi WS request: {}",
            conflux_common::redact_url_secrets(ws_url)
        ))
    })?;
    let headers = req.headers_mut();
    headers.insert("User-Agent", HeaderValue::from_static(BROWSER_USER_AGENT));
    headers.insert(
        "Accept-Language",
        HeaderValue::from_static(BROWSER_ACCEPT_LANGUAGE),
    );
    if let Some(origin) = derive_http_origin(ws_url)
        && let Ok(val) = HeaderValue::from_str(&origin)
    {
        headers.insert("Origin", val);
    }
    if let Some(proto) = subprotocol {
        headers.insert("Sec-WebSocket-Protocol", HeaderValue::from_static(proto));
    }
    Ok(req)
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum JitsiState {
    Connecting,
    Reconnecting,
    InLobby,
    Connected,
    Denied(String),
    Left,
    Failed(String),
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct JitsiPollOption {
    pub id: u32,
    pub label: String,
    pub votes: u32,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct JitsiPoll {
    pub id: String,
    pub question: String,
    pub options: Vec<JitsiPollOption>,
    pub voters: HashMap<String, Vec<bool>>,
    pub ended: bool,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct JitsiBreakoutRoom {
    pub id: String,
    pub jid: String,
    pub name: String,
    pub is_main: bool,
    pub participants: Vec<(String, String)>,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct JitsiParticipant {
    pub nick: String,
    pub display_name: String,
    pub is_moderator: bool,
    pub in_lobby: bool,
    pub audio_muted: bool,
    pub video_muted: bool,
    pub hand_raised: bool,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct JitsiChatMessage {
    pub id: String,
    pub sender_nick: String,
    pub sender_name: String,
    pub text: String,
    pub timestamp: Timestamp,
    pub is_self: bool,
    pub recipient_nick: Option<String>,
    pub recipient_name: Option<String>,
}

#[derive(Debug, Clone)]
pub enum JitsiEvent {
    StateChanged(JitsiState),
    SelfNick(String),
    ParticipantJoined(JitsiParticipant),
    ParticipantUpdated(JitsiParticipant),
    ParticipantLeft {
        nick: String,
    },
    ChatReceived(JitsiChatMessage),
    ReactionReceived {
        sender_nick: String,
        sender_name: String,
        emoji: String,
    },
    JingleOffer(JingleStanza),
    JingleSourceAdd(JingleStanza),
    JingleSourceRemove(JingleStanza),
    JingleTerminated {
        sid: String,
    },
    SenderVideoConstraints {
        ideal_height: u32,
    },
    DominantSpeakerChanged {
        endpoint_id: String,
    },
    PollUpdated(Option<JitsiPoll>),
    BreakoutRoomsUpdated(Vec<JitsiBreakoutRoom>),
    BreakoutMoveRequested {
        room_id: String,
        room_name: String,
        join_url: Option<String>,
    },
    LocalAudioMuted(bool),
    RoleChanged {
        is_moderator: bool,
    },
    Error(String),
}

#[derive(Clone)]
pub struct JitsiServerConfig {
    pub domain: String,
    pub muc_domain: String,
    pub ws_url: String,
    pub stun_urls: Vec<String>,
    pub server_reachable: bool,
}

impl std::fmt::Debug for JitsiServerConfig {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("JitsiServerConfig")
            .field("domain", &self.domain)
            .field("muc_domain", &self.muc_domain)
            .field("ws_url", &conflux_common::redact_url_query(&self.ws_url))
            .field("stun_urls", &self.stun_urls)
            .field("server_reachable", &self.server_reachable)
            .finish()
    }
}

struct ActiveJitsiConn {
    ws_tx: mpsc::Sender<String>,
    leaving: Arc<std::sync::atomic::AtomicBool>,
    task: tokio::task::JoinHandle<()>,
}

impl Drop for ActiveJitsiConn {
    fn drop(&mut self) {
        self.leaving
            .store(true, std::sync::atomic::Ordering::SeqCst);
        self.task.abort();
    }
}

#[derive(Default)]
struct SharedJitsiState {
    url: Option<JitsiMeetingUrl>,
    domain: String,
    muc_domain: String,
    room_jid: String,
    local_jid: String,
    local_nick: String,
    display_name: String,
    joined_muc: bool,
    is_moderator: bool,
    audio_muted: bool,
    video_muted: bool,
    hand_raised_ts: Option<i64>,
    participants: HashMap<String, JitsiParticipant>,
    last_jingle_offer: Option<JingleStanza>,
    accepted_jingle_sid: Option<String>,
    pending_source_adds: Vec<JingleStanza>,
    stun_urls: Vec<String>,
    turn_servers: Vec<(String, String, String)>,
    lobby_room_jid: Option<String>,
    lobby_real_jids: HashMap<String, String>,
    active_poll: Option<JitsiPoll>,
    breakout_rooms: Vec<JitsiBreakoutRoom>,
    /// Maps MUC participant nick (and room/nick key) to the real full XMPP JID reported by
    /// Prosody `mod_muc_breakout_rooms` (`occupant.jid`), required for `move-to-room` routing.
    breakout_participant_jids: HashMap<String, String>,
}

#[derive(Clone)]
pub struct JitsiClient {
    http: Client,
    events_tx: broadcast::Sender<JitsiEvent>,
    conn: Arc<Mutex<Option<ActiveJitsiConn>>>,
    shared: Arc<RwLock<SharedJitsiState>>,
}

impl JitsiClient {
    pub fn new() -> Result<Self> {
        let mut default_headers = reqwest::header::HeaderMap::new();
        default_headers.insert(
            reqwest::header::ACCEPT_LANGUAGE,
            reqwest::header::HeaderValue::from_static(BROWSER_ACCEPT_LANGUAGE),
        );
        let redirect_policy = reqwest::redirect::Policy::custom(|attempt| {
            if attempt.previous().len() >= 10 {
                return attempt.error("too many redirects");
            }
            if let Some(prev) = attempt.previous().last()
                && prev.scheme() == "https"
                && attempt.url().scheme() != "https"
            {
                return attempt.error("refusing https -> http redirect downgrade");
            }
            attempt.follow()
        });
        let http = Client::builder()
            .user_agent(BROWSER_USER_AGENT)
            .default_headers(default_headers)
            .referer(false)
            .redirect(redirect_policy)
            .connect_timeout(std::time::Duration::from_secs(12))
            .timeout(std::time::Duration::from_secs(20))
            .build()?;
        let (events_tx, _) = broadcast::channel(256);
        Ok(Self {
            http,
            events_tx,
            conn: Arc::new(Mutex::new(None)),
            shared: Arc::new(RwLock::new(SharedJitsiState {
                audio_muted: true,
                video_muted: true,
                ..Default::default()
            })),
        })
    }

    pub fn subscribe(&self) -> broadcast::Receiver<JitsiEvent> {
        self.events_tx.subscribe()
    }

    pub async fn local_jid(&self) -> String {
        self.shared.read().await.local_jid.clone()
    }

    pub async fn local_nick(&self) -> String {
        self.shared.read().await.local_nick.clone()
    }

    pub async fn is_moderator(&self) -> bool {
        self.shared.read().await.is_moderator
    }

    pub async fn participants(&self) -> Vec<JitsiParticipant> {
        self.shared
            .read()
            .await
            .participants
            .values()
            .cloned()
            .collect()
    }

    /// Single-participant display name lookup without cloning the entire roster.
    pub async fn participant_display_name(&self, nick: &str) -> Option<String> {
        let shared = self.shared.read().await;
        shared
            .participants
            .get(nick)
            .or_else(|| shared.participants.values().find(|p| p.nick == nick))
            .map(|p| p.display_name.clone())
    }

    pub async fn last_jingle_offer(&self) -> Option<JingleStanza> {
        self.shared.read().await.last_jingle_offer.clone()
    }

    pub async fn mark_jingle_offer_accepted(&self, sid: &str) {
        self.shared.write().await.accepted_jingle_sid = Some(sid.to_string());
    }

    pub async fn last_accepted_jingle_sid(&self) -> Option<String> {
        self.shared.read().await.accepted_jingle_sid.clone()
    }

    /// Cycles MUC presence (`unavailable` -> fresh join `<presence>`) so Jicofo allocates a
    /// fresh JVB endpoint and sends a new `session-initiate` when resuming a parked main room
    /// after returning from a breakout room.
    pub async fn renegotiate_muc_media(&self) -> Result<()> {
        let (domain, rjid, lnick, dname, room_pw, am, vm, hr) = {
            let mut s = self.shared.write().await;
            s.last_jingle_offer = None;
            s.accepted_jingle_sid = None;
            s.pending_source_adds.clear();
            (
                s.domain.clone(),
                s.room_jid.clone(),
                s.local_nick.clone(),
                s.display_name.clone(),
                s.url.as_ref().and_then(|u| u.password.clone()),
                s.audio_muted,
                s.video_muted,
                s.hand_raised_ts,
            )
        };
        if rjid.is_empty() || lnick.is_empty() {
            return Ok(());
        }
        let unavail = format!(
            "<presence to='{}/{}' type='unavailable' xmlns='jabber:client'/>",
            xml_escape_attr(&rjid),
            xml_escape_attr(&lnick)
        );
        self.send_raw(unavail).await?;
        tokio::time::sleep(std::time::Duration::from_millis(120)).await;
        if !domain.is_empty() {
            let conf_iq = format!(
                "<iq id='conf-reneg' to='focus.{}' type='set' xmlns='jabber:client'>\
                 <conference xmlns='http://jitsi.org/protocol/focus' room='{}'/></iq>",
                xml_escape_attr(&domain),
                xml_escape_attr(&rjid)
            );
            let _ = self.send_raw(conf_iq).await;
        }
        let rejoin =
            build_muc_presence_with_password(&rjid, &lnick, &dname, am, vm, hr, room_pw.as_deref());
        self.send_raw(rejoin).await
    }

    pub async fn pending_source_adds(&self) -> Vec<JingleStanza> {
        self.shared.read().await.pending_source_adds.clone()
    }

    pub async fn stun_urls(&self) -> Vec<String> {
        self.shared.read().await.stun_urls.clone()
    }

    /// Returns TURN `(url, username, password)` tuples discovered via XEP-0215 `extdisco:2`.
    pub async fn turn_servers(&self) -> Vec<(String, String, String)> {
        self.shared.read().await.turn_servers.clone()
    }

    pub async fn active_poll(&self) -> Option<JitsiPoll> {
        self.shared.read().await.active_poll.clone()
    }

    pub async fn breakout_rooms(&self) -> Vec<JitsiBreakoutRoom> {
        self.shared.read().await.breakout_rooms.clone()
    }

    /// Connects a JVB Colibri WebSocket (`<web-socket url="..."/>` from Jingle transport),
    /// sends initial `ReceiverVideoConstraints`, returns a sender channel for dynamic per-tile
    /// constraint updates, and parses inbound `SenderVideoConstraints` (`idealHeight`) events.
    pub fn spawn_colibri_ws(
        &self,
        ws_url: String,
    ) -> (mpsc::Sender<String>, tokio::task::JoinHandle<()>) {
        self.spawn_colibri_ws_with_constraints(ws_url, 720, 12)
    }

    /// Connects a JVB Colibri WebSocket with explicit initial `(default_height, last_n)` receiver
    /// constraints (e.g. `(0, 0)` in `PublishOnly` mode to suppress all remote video downloads).
    pub fn spawn_colibri_ws_with_constraints(
        &self,
        ws_url: String,
        default_height: u32,
        last_n: usize,
    ) -> (mpsc::Sender<String>, tokio::task::JoinHandle<()>) {
        let (tx, mut rx) = mpsc::channel::<String>(32);
        let events_tx = self.events_tx.clone();
        let shared = Arc::clone(&self.shared);
        let handle = tokio::spawn(async move {
            let safe_url = crate::url::redact_url_for_error(&ws_url);
            let outer_origin = shared.read().await.url.as_ref().map(|u| u.origin.clone());
            if let Some(ref origin) = outer_origin
                && let Err(e) = conflux_common::validate_derived_endpoint_url(origin, &ws_url, true)
            {
                tracing::warn!(ws_url = %safe_url, error = %e, "Refusing unsafe Jitsi Colibri WebSocket URL");
                return;
            }
            let Ok(ws_req) = build_jitsi_ws_request(&ws_url, None) else {
                tracing::warn!(ws_url = %safe_url, "Invalid Jitsi Colibri WebSocket URL");
                return;
            };
            let mut ws_cfg = tokio_tungstenite::tungstenite::protocol::WebSocketConfig::default();
            ws_cfg.max_message_size = Some(4 * 1024 * 1024);
            ws_cfg.max_frame_size = Some(1024 * 1024);
            let Ok((ws_stream, _)) = conflux_common::proxy::connect_ws_with_proxy(
                ws_req,
                Some(ws_cfg),
                conflux_common::proxy::DEFAULT_CONNECT_TIMEOUT,
            )
            .await
            else {
                tracing::warn!(ws_url = %safe_url, "Failed to connect Jitsi Colibri WebSocket");
                return;
            };
            info!(ws_url = %safe_url, default_height, last_n, "Connected to Jitsi JVB Colibri WebSocket");
            let (mut sink, mut stream) = ws_stream.split();
            let initial =
                build_colibri_receiver_constraints(&[], default_height, last_n).to_string();
            let _ = sink.send(Message::Text(initial.into())).await;
            let mut iv = tokio::time::interval(std::time::Duration::from_secs(15));
            iv.tick().await;
            loop {
                tokio::select! {
                    maybe_payload = rx.recv() => {
                        let Some(payload) = maybe_payload else {
                            let _ = sink.send(Message::Close(None)).await;
                            break;
                        };
                        if sink.send(Message::Text(payload.into())).await.is_err() {
                            break;
                        }
                    }
                    _ = iv.tick() => {
                        if sink.send(Message::Ping(Vec::new().into())).await.is_err() {
                            break;
                        }
                    }
                    msg = stream.next() => {
                        match msg {
                            Some(Ok(Message::Text(t))) => {
                                if let Some(ideal_h) = parse_colibri_sender_constraints(&t) {
                                    let _ = events_tx.send(JitsiEvent::SenderVideoConstraints {
                                        ideal_height: ideal_h,
                                    });
                                } else if let Some(endpoint_id) =
                                    parse_colibri_dominant_speaker(&t)
                                {
                                    let _ = events_tx
                                        .send(JitsiEvent::DominantSpeakerChanged { endpoint_id });
                                }
                            }
                            Some(Ok(Message::Ping(p))) => {
                                let _ = sink.send(Message::Pong(p)).await;
                            }
                            Some(Ok(Message::Close(_))) | None | Some(Err(_)) => break,
                            _ => {}
                        }
                    }
                }
            }
        });
        (tx, handle)
    }

    /// Probes `https://<host>/config.js` to extract XMPP `hosts.domain`, `hosts.muc`, and
    /// `websocket` URL.
    pub async fn probe(&self, raw_url: &str) -> Result<(JitsiMeetingUrl, JitsiServerConfig)> {
        let parsed = JitsiMeetingUrl::parse(raw_url)?;
        let cfg_url = format!("{}/config.js", parsed.origin);
        let mut domain = "meet.jitsi".to_string();
        let mut muc_domain = "muc.meet.jitsi".to_string();
        let mut ws_url = parsed.default_ws_url();
        let mut stun_urls: Vec<String> = Vec::new();
        let mut reachable = false;

        let referer = format!("{}/{}", parsed.origin, parsed.room);
        if let Ok(resp) = self
            .http
            .get(&cfg_url)
            .header("Referer", &referer)
            .header("Sec-Fetch-Site", "same-origin")
            .header("Sec-Fetch-Mode", "no-cors")
            .header("Sec-Fetch-Dest", "script")
            .send()
            .await
            && resp.status().is_success()
            && let Ok(body) = resp.text().await
        {
            reachable = true;
            if let Some(d) = extract_js_string(&body, "domain") {
                domain = d;
            }
            if let Some(m) = extract_js_string(&body, "muc") {
                muc_domain = m;
            } else {
                muc_domain = format!("conference.{domain}");
            }
            stun_urls = extract_stun_urls(&body);
            if let Some(w) = extract_js_string(&body, "websocket") {
                let mut resolved = if w.starts_with("ws://") || w.starts_with("wss://") {
                    let is_safe =
                        conflux_common::validate_derived_endpoint_url(&parsed.origin, &w, true)
                            .ok()
                            .is_some_and(|wu| {
                                let host_ok = wu
                                    .host_str()
                                    .is_some_and(|h| h.eq_ignore_ascii_case(&parsed.host));
                                parsed.jwt.is_none() || host_ok
                            });
                    if is_safe {
                        w
                    } else {
                        warn!(
                            host = %parsed.host,
                            "Ignoring unsafe Jitsi config.js websocket (TLS downgrade, SSRF, or cross-host JWT)"
                        );
                        parsed.default_ws_url()
                    }
                } else if w.starts_with('/') {
                    let ws_origin = parsed
                        .origin
                        .replacen("https://", "wss://", 1)
                        .replacen("http://", "ws://", 1);
                    format!("{ws_origin}{w}")
                } else {
                    parsed.default_ws_url()
                };
                if !resolved.contains("room=") {
                    let sep = if resolved.contains('?') { '&' } else { '?' };
                    let enc_room: String =
                        url::form_urlencoded::byte_serialize(parsed.room.as_bytes()).collect();
                    resolved.push_str(&format!("{sep}room={enc_room}"));
                }
                if let Some(ref jwt) = parsed.jwt
                    && !resolved.contains("token=")
                {
                    let enc_jwt: String =
                        url::form_urlencoded::byte_serialize(jwt.as_bytes()).collect();
                    resolved.push_str(&format!("&token={enc_jwt}"));
                }
                ws_url = resolved;
            }
        }

        Ok((
            parsed,
            JitsiServerConfig {
                domain,
                muc_domain,
                ws_url,
                stun_urls,
                server_reachable: reachable,
            },
        ))
    }
}

pub(super) enum SelfMucExit {
    Kicked,
    Destroyed(Option<String>),
}

/// Inspects a self `type='unavailable'` MUC `<presence>` for XEP-0045 `<destroy/>` room
/// destruction or moderator kick/ban status codes (`307`, `301`, `321`, `322`).
pub(super) fn check_self_muc_unavailable(root: roxmltree::Node<'_, '_>) -> Option<SelfMucExit> {
    if let Some(destroy_el) = root
        .descendants()
        .find(|n| n.is_element() && n.tag_name().name() == "destroy")
    {
        let reason = destroy_el
            .descendants()
            .find(|n| n.is_element() && n.tag_name().name() == "reason")
            .and_then(|n| n.text())
            .map(str::trim)
            .filter(|s| !s.is_empty())
            .map(str::to_string);
        return Some(SelfMucExit::Destroyed(reason));
    }
    let kicked = root.descendants().any(|n| {
        n.is_element()
            && n.tag_name().name() == "status"
            && matches!(n.attribute("code"), Some("307" | "301" | "321" | "322"))
    });
    kicked.then_some(SelfMucExit::Kicked)
}

async fn apply_extdisco_services(
    root: roxmltree::Node<'_, '_>,
    shared: &Arc<RwLock<SharedJitsiState>>,
) {
    let mut new_stuns = Vec::new();
    let mut new_turns = Vec::new();
    for node in root
        .descendants()
        .filter(|n| n.is_element() && n.tag_name().name() == "service")
    {
        let stype = node.attribute("type").unwrap_or("");
        let Some(host) = node.attribute("host").filter(|h| !h.trim().is_empty()) else {
            continue;
        };
        let port = node.attribute("port").unwrap_or(match stype {
            "turns" | "stuns" => "5349",
            _ => "3478",
        });
        let host_fmt = if host.contains(':') && !host.starts_with('[') {
            format!("[{host}]")
        } else {
            host.to_string()
        };
        let transport = node.attribute("transport").unwrap_or("");
        match stype {
            "stun" | "stuns" => {
                let url = format!("{stype}:{host_fmt}:{port}");
                if !new_stuns.contains(&url) {
                    new_stuns.push(url);
                }
            }
            "turn" | "turns" => {
                let user = node.attribute("username").unwrap_or("");
                let pass = node.attribute("password").unwrap_or("");
                if !user.is_empty() && !pass.is_empty() {
                    let suffix = if transport.eq_ignore_ascii_case("tcp") {
                        "?transport=tcp"
                    } else if transport.eq_ignore_ascii_case("udp") {
                        "?transport=udp"
                    } else {
                        ""
                    };
                    new_turns.push((
                        format!("{stype}:{host_fmt}:{port}{suffix}"),
                        user.to_string(),
                        pass.to_string(),
                    ));
                }
            }
            _ => {}
        }
    }
    if !new_stuns.is_empty() || !new_turns.is_empty() {
        let mut s = shared.write().await;
        for u in new_stuns {
            if !s.stun_urls.contains(&u) {
                s.stun_urls.push(u);
            }
        }
        for t in new_turns {
            if !s.turn_servers.contains(&t) {
                s.turn_servers.push(t);
            }
        }
    }
}

pub(super) fn emit_self_muc_exit(
    exit: SelfMucExit,
    in_lobby: bool,
    events_tx: &broadcast::Sender<JitsiEvent>,
) {
    match exit {
        SelfMucExit::Kicked => {
            let reason = if in_lobby {
                "Host denied entry from Jitsi Lobby"
            } else {
                "You were removed from the meeting by a moderator."
            };
            let _ = events_tx.send(JitsiEvent::StateChanged(JitsiState::Denied(reason.into())));
        }
        SelfMucExit::Destroyed(reason) => {
            if let Some(r) = reason {
                let _ = events_tx.send(JitsiEvent::Error(format!("Meeting ended: {r}")));
            }
            let _ = events_tx.send(JitsiEvent::StateChanged(JitsiState::Left));
        }
    }
}

/// Clears cached Prosody lobby state & waiting-room guest entries when a moderator is demoted
/// or leaves the lobby MUC while remaining connected in the main room.
fn drain_jitsi_lobby_guests(s: &mut SharedJitsiState, events_tx: &broadcast::Sender<JitsiEvent>) {
    s.lobby_room_jid = None;
    s.lobby_real_jids.clear();
    let lobby_nicks: Vec<String> = s
        .participants
        .iter()
        .filter(|(_, p)| p.in_lobby)
        .map(|(k, _)| k.clone())
        .collect();
    for nick in lobby_nicks {
        s.participants.remove(&nick);
        let _ = events_tx.send(JitsiEvent::ParticipantLeft { nick });
    }
}
