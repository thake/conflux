//! Pure-Rust Jitsi Meet XMPP-over-WebSocket (RFC 7395) + MUC (XEP-0045) + Jingle signaling client.

use crate::error::{JitsiError, Result};
use crate::jingle::{JingleStanza, parse_jingle_iq};
use crate::url::JitsiMeetingUrl;
use chrono::{DateTime, Utc};
use futures_util::{SinkExt, StreamExt};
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

const JITSI_BROWSER_USER_AGENT: &str = "Mozilla/5.0 (X11; Linux x86_64) AppleWebKit/537.36 (KHTML, like Gecko) Chrome/136.0.0.0 Safari/537.36";

fn build_jitsi_ws_request(
    ws_url: &str,
    subprotocol: Option<&'static str>,
) -> Result<tokio_tungstenite::tungstenite::handshake::client::Request> {
    let mut req = ws_url
        .into_client_request()
        .map_err(|e| JitsiError::WebSocket(e.to_string()))?;
    let headers = req.headers_mut();
    headers.insert(
        "User-Agent",
        HeaderValue::from_static(JITSI_BROWSER_USER_AGENT),
    );
    headers.insert(
        "Accept-Language",
        HeaderValue::from_static("en-US,en;q=0.9"),
    );
    if let Ok(parsed) = url::Url::parse(ws_url) {
        let http_scheme = if parsed.scheme() == "wss" {
            "https"
        } else {
            "http"
        };
        if let Some(host) = parsed.host_str() {
            let origin = match parsed.port() {
                Some(port) => format!("{http_scheme}://{host}:{port}"),
                None => format!("{http_scheme}://{host}"),
            };
            if let Ok(val) = HeaderValue::from_str(&origin) {
                headers.insert("Origin", val);
            }
        }
    }
    if let Some(proto) = subprotocol {
        headers.insert("Sec-WebSocket-Protocol", HeaderValue::from_static(proto));
    }
    Ok(req)
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum JitsiState {
    Connecting,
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
    pub timestamp: DateTime<Utc>,
    pub is_self: bool,
    pub recipient_nick: Option<String>,
    pub recipient_name: Option<String>,
}

#[derive(Debug, Clone)]
pub enum JitsiEvent {
    StateChanged(JitsiState),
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
    PollUpdated(Option<JitsiPoll>),
    BreakoutRoomsUpdated(Vec<JitsiBreakoutRoom>),
    LocalAudioMuted(bool),
    RoleChanged {
        is_moderator: bool,
    },
    Error(String),
}

#[derive(Debug, Clone)]
pub struct JitsiServerConfig {
    pub domain: String,
    pub muc_domain: String,
    pub ws_url: String,
    pub stun_urls: Vec<String>,
    pub server_reachable: bool,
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
    is_moderator: bool,
    audio_muted: bool,
    video_muted: bool,
    hand_raised_ts: Option<i64>,
    participants: HashMap<String, JitsiParticipant>,
    last_jingle_offer: Option<JingleStanza>,
    pending_source_adds: Vec<JingleStanza>,
    stun_urls: Vec<String>,
    lobby_room_jid: Option<String>,
    active_poll: Option<JitsiPoll>,
    breakout_rooms: Vec<JitsiBreakoutRoom>,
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
            reqwest::header::HeaderValue::from_static("en-US,en;q=0.9"),
        );
        let http = Client::builder()
            .user_agent(JITSI_BROWSER_USER_AGENT)
            .default_headers(default_headers)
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

    pub async fn last_jingle_offer(&self) -> Option<JingleStanza> {
        self.shared.read().await.last_jingle_offer.clone()
    }

    pub async fn pending_source_adds(&self) -> Vec<JingleStanza> {
        self.shared.read().await.pending_source_adds.clone()
    }

    pub async fn stun_urls(&self) -> Vec<String> {
        self.shared.read().await.stun_urls.clone()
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
        let (tx, mut rx) = mpsc::channel::<String>(32);
        let events_tx = self.events_tx.clone();
        let handle = tokio::spawn(async move {
            let safe_url = redact_url_query(&ws_url);
            let Ok(ws_req) = build_jitsi_ws_request(&ws_url, None) else {
                tracing::warn!(ws_url = %safe_url, "Invalid Jitsi Colibri WebSocket URL");
                return;
            };
            let Ok((ws_stream, _)) = tokio_tungstenite::connect_async(ws_req).await else {
                tracing::warn!(ws_url = %safe_url, "Failed to connect Jitsi Colibri WebSocket");
                return;
            };
            info!(ws_url = %safe_url, "Connected to Jitsi JVB Colibri WebSocket");
            let (mut sink, mut stream) = ws_stream.split();
            let initial = build_colibri_receiver_constraints(&[], 720, 12).to_string();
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
                    let is_safe = url::Url::parse(&w).ok().is_some_and(|wu| {
                        let scheme_ok = if parsed.origin.starts_with("https://") {
                            wu.scheme() == "wss"
                        } else {
                            true
                        };
                        let host_ok = wu
                            .host_str()
                            .is_some_and(|h| h.eq_ignore_ascii_case(&parsed.host));
                        scheme_ok && (parsed.jwt.is_none() || host_ok)
                    });
                    if is_safe {
                        w
                    } else {
                        warn!(
                            host = %parsed.host,
                            "Ignoring Jitsi config.js websocket that downgrades TLS or crosses host with JWT"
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
                    resolved.push_str(&format!("{sep}room={}", parsed.room));
                }
                if let Some(ref jwt) = parsed.jwt
                    && !resolved.contains("token=")
                {
                    resolved.push_str(&format!("&token={jwt}"));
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

    pub async fn join(&self, raw_url: &str, display_name: &str) -> Result<()> {
        let (parsed, cfg) = self.probe(raw_url).await?;
        let _ = self
            .events_tx
            .send(JitsiEvent::StateChanged(JitsiState::Connecting));

        let local_nick = Uuid::new_v4()
            .simple()
            .to_string()
            .chars()
            .take(8)
            .collect::<String>();
        let room_jid = format!("{}@{}", parsed.room, cfg.muc_domain);
        let name_clean = if display_name.trim().is_empty() {
            "Fellow Jitster".to_string()
        } else {
            display_name.trim().to_string()
        };

        {
            let mut s = self.shared.write().await;
            s.url = Some(parsed.clone());
            s.domain = cfg.domain.clone();
            s.muc_domain = cfg.muc_domain.clone();
            s.room_jid = room_jid.clone();
            s.local_nick = local_nick.clone();
            s.display_name = name_clean.clone();
            s.participants.clear();
            s.last_jingle_offer = None;
            s.pending_source_adds.clear();
            s.audio_muted = true;
            s.video_muted = true;
            s.hand_raised_ts = None;
            s.stun_urls = cfg.stun_urls.clone();
            s.lobby_room_jid = None;
            s.active_poll = None;
            s.breakout_rooms.clear();
        }

        let req = build_jitsi_ws_request(&cfg.ws_url, Some("xmpp"))?;

        let safe_ws = redact_url_query(&cfg.ws_url);
        let (ws_stream, _) = tokio_tungstenite::connect_async(req)
            .await
            .map_err(|e| JitsiError::WebSocket(format!("connect {safe_ws}: {e}")))?;

        info!(ws = %safe_ws, room = %room_jid, nick = %local_nick, "Connected to Jitsi XMPP WebSocket");

        let (mut sink, mut stream) = ws_stream.split();
        let (ws_tx, mut ws_rx) = mpsc::channel::<String>(128);
        let leaving = Arc::new(std::sync::atomic::AtomicBool::new(false));
        let leaving_bg = Arc::clone(&leaving);

        let domain = cfg.domain.clone();
        let events_tx = self.events_tx.clone();
        let shared = Arc::clone(&self.shared);
        let ws_tx_bg = ws_tx.clone();

        // Send initial RFC 7395 XMPP stream open
        let open_frame = format!(
            "<open xmlns='urn:ietf:params:xml:ns:xmpp-framing' to='{}' version='1.0'/>",
            xml_esc(&domain)
        );
        let _ = sink.send(Message::Text(open_frame.into())).await;

        let task = tokio::spawn(async move {
            let mut authed = false;
            let mut bound = false;
            let mut joined_muc = false;
            let mut connected_emitted = false;
            let mut last_is_moderator: Option<bool> = None;
            let mut terminal_state_sent = false;
            let mut ping_iv = tokio::time::interval(std::time::Duration::from_secs(20));
            ping_iv.set_missed_tick_behavior(tokio::time::MissedTickBehavior::Delay);
            ping_iv.tick().await;
            let mut last_rx = tokio::time::Instant::now();

            loop {
                tokio::select! {
                    _ = ping_iv.tick() => {
                        if last_rx.elapsed() >= std::time::Duration::from_secs(50) {
                            warn!("Jitsi XMPP WebSocket silent for >50 s (half-open socket); disconnecting");
                            let _ = events_tx.send(JitsiEvent::Error(
                                "Jitsi signaling connection timed out".into(),
                            ));
                            break;
                        }
                        let ping_id = format!("ping-{}", Uuid::new_v4().simple());
                        let ping_iq = format!(
                            "<iq id='{ping_id}' to='{}' type='get' xmlns='jabber:client'><ping xmlns='urn:xmpp:ping'/></iq>",
                            xml_esc(&domain)
                        );
                        if sink.send(Message::Text(ping_iq.into())).await.is_err() {
                            break;
                        }
                    }
                    Some(outbound) = ws_rx.recv() => {
                        if sink.send(Message::Text(outbound.into())).await.is_err() {
                            break;
                        }
                    }
                    incoming = stream.next() => {
                        let Some(frame_res) = incoming else {
                            break;
                        };
                        let Ok(frame) = frame_res else {
                            break;
                        };
                        last_rx = tokio::time::Instant::now();
                        let text = match frame {
                            Message::Text(t) => t.to_string(),
                            Message::Ping(p) => {
                                let _ = sink.send(Message::Pong(p)).await;
                                continue;
                            }
                            Message::Close(_) => break,
                            _ => continue,
                        };
                        debug!(stanza = %text.chars().take(240).collect::<String>(), "Jitsi XMPP RX");

                        let Ok(doc) = Document::parse(&text) else {
                            continue;
                        };
                        let root = doc.root_element();
                        match root.tag_name().name() {
                            "features" => {
                                if !authed {
                                    let auth = "<auth xmlns='urn:ietf:params:xml:ns:xmpp-sasl' mechanism='ANONYMOUS'/>";
                                    let _ = ws_tx_bg.send(auth.to_string()).await;
                                } else if !bound {
                                    let bind_iq = "<iq id='bind-1' type='set' xmlns='jabber:client'><bind xmlns='urn:ietf:params:xml:ns:xmpp-bind'/></iq>";
                                    let _ = ws_tx_bg.send(bind_iq.to_string()).await;
                                }
                            }
                            "success" => {
                                authed = true;
                                let reopen = format!(
                                    "<open xmlns='urn:ietf:params:xml:ns:xmpp-framing' to='{}' version='1.0'/>",
                                    xml_esc(&domain)
                                );
                                let _ = ws_tx_bg.send(reopen).await;
                            }
                            "failure" => {
                                let _ = events_tx.send(JitsiEvent::Error("Jitsi XMPP SASL authentication failed".into()));
                                let _ = events_tx.send(JitsiEvent::StateChanged(JitsiState::Failed("SASL auth failed".into())));
                                terminal_state_sent = true;
                                break;
                            }
                            "iq" => {
                                let iq_id = root.attribute("id").unwrap_or("");
                                let iq_type = root.attribute("type").unwrap_or("");
                                let iq_from = root.attribute("from").unwrap_or("");

                                // 1. Resource bind response -> allocate focus + join MUC!
                                if iq_id == "bind-1" && iq_type == "result" {
                                    if let Some(jid_node) = root
                                        .descendants()
                                        .find(|n| n.is_element() && n.tag_name().name() == "jid")
                                        && let Some(jid) = jid_node.text()
                                    {
                                        let jid_trimmed = jid.trim();
                                        let mut s = shared.write().await;
                                        s.local_jid = jid_trimmed.to_string();
                                        // Match official `lib-jitsi-meet`: derive the 8-hex MUC
                                        // endpoint ID from the anonymous bare JID UUID prefix
                                        // (`ad36654a-156f-...` -> `ad36654a`).
                                        if let Some(prefix) = jid_trimmed
                                            .split('@')
                                            .next()
                                            .filter(|local| local.len() >= 8 && local.contains('-'))
                                            .and_then(|local| local.split('-').next())
                                            .filter(|p| p.len() == 8 && p.chars().all(|c| c.is_ascii_hexdigit()))
                                        {
                                            s.local_nick = prefix.to_ascii_lowercase();
                                        }
                                        info!(local_jid = %jid_trimmed, local_nick = %s.local_nick, "Jitsi XMPP resource bound");
                                    }
                                    bound = true;
                                    // Send Jicofo conference allocation IQ first (matching lib-jitsi-meet);
                                    // MUC presence is sent once Jicofo replies `<iq id='conf-1' type='result'>`.
                                    let rjid = shared.read().await.room_jid.clone();
                                    let conf_iq = format!(
                                        "<iq id='conf-1' to='focus.{}' type='set' xmlns='jabber:client'>\
                                         <conference xmlns='http://jitsi.org/protocol/focus' room='{}'/></iq>",
                                        xml_esc(&domain),
                                        xml_esc(&rjid)
                                    );
                                    let _ = ws_tx_bg.send(conf_iq).await;
                                    continue;
                                }

                                // 1a. Jicofo confirmed conference allocation -> join XEP-0045 MUC now
                                if iq_type == "result" && iq_id == "conf-1" && !joined_muc {
                                    let (rjid, dname, lnick, room_pw) = {
                                        let s = shared.read().await;
                                        (
                                            s.room_jid.clone(),
                                            s.display_name.clone(),
                                            s.local_nick.clone(),
                                            s.url.as_ref().and_then(|u| u.password.clone()),
                                        )
                                    };
                                    let pres = build_muc_presence_with_password(
                                        &rjid,
                                        &lnick,
                                        &dname,
                                        true,
                                        true,
                                        None,
                                        room_pw.as_deref(),
                                    );
                                    let _ = ws_tx_bg.send(pres).await;
                                    joined_muc = true;
                                    continue;
                                }

                                // 1b. Surface Jicofo conference focus errors (auth / lobby required)
                                if iq_type == "error" && iq_id == "conf-1" {
                                    let err_msg = format!(
                                        "Jitsi conference focus rejected room join ({})",
                                        iq_from
                                    );
                                    tracing::warn!("{err_msg}");
                                    let _ = events_tx.send(JitsiEvent::Error(err_msg.clone()));
                                    let _ = events_tx.send(JitsiEvent::StateChanged(
                                        JitsiState::Failed(err_msg),
                                    ));
                                    terminal_state_sent = true;
                                    break;
                                }

                                // 2. Respond to server ping IQs
                                if iq_type == "get"
                                    && root.children().any(|n| n.is_element() && n.tag_name().name() == "ping")
                                {
                                    let pong = format!(
                                        "<iq id='{}' to='{}' type='result' xmlns='jabber:client'/>",
                                        xml_escape_attr(iq_id),
                                        xml_escape_attr(iq_from)
                                    );
                                    let _ = ws_tx_bg.send(pong).await;
                                    continue;
                                }

                                // 2b. Respond to XEP-0030 / XEP-0115 disco#info feature discovery from Jicofo
                                if iq_type == "get"
                                    && let Some(q) = root.children().find(|n| {
                                        n.is_element()
                                            && n.tag_name().name() == "query"
                                            && n.tag_name().namespace()
                                                == Some("http://jabber.org/protocol/disco#info")
                                    })
                                {
                                    let disco_reply =
                                        build_disco_info_reply(iq_id, iq_from, q.attribute("node"));
                                    let _ = ws_tx_bg.send(disco_reply).await;
                                    continue;
                                }

                                // 3. Incoming moderator mute request
                                if iq_type == "set"
                                    && let Some(mute_node) = root
                                        .children()
                                        .find(|n| n.is_element() && n.tag_name().name() == "mute")
                                {
                                    let muted = mute_node.text().unwrap_or("true").trim() != "false";
                                    let ack = format!(
                                        "<iq id='{}' to='{}' type='result' xmlns='jabber:client'/>",
                                        xml_escape_attr(iq_id),
                                        xml_escape_attr(iq_from)
                                    );
                                    let _ = ws_tx_bg.send(ack).await;
                                    let _ = events_tx.send(JitsiEvent::LocalAudioMuted(muted));
                                    continue;
                                }

                                // 4. Incoming Jingle IQ (`session-initiate`, `source-add`, `source-remove`, `session-terminate`)
                                if iq_type == "set"
                                    && let Some(jingle) = parse_jingle_iq(&text)
                                {
                                    // Acknowledge Jingle IQ receipt per XEP-0166
                                    let ack = format!(
                                        "<iq id='{}' to='{}' type='result' xmlns='jabber:client'/>",
                                        xml_escape_attr(&jingle.iq_id),
                                        xml_escape_attr(&jingle.from)
                                    );
                                    let _ = ws_tx_bg.send(ack).await;

                                    match jingle.action.as_str() {
                                        "session-initiate" => {
                                            info!(sid = %jingle.sid, contents = jingle.contents.len(), "Received Jitsi Jingle session-initiate");
                                            {
                                                let mut s = shared.write().await;
                                                s.last_jingle_offer = Some(jingle.clone());
                                                s.pending_source_adds.clear();
                                            }
                                            let _ = events_tx.send(JitsiEvent::JingleOffer(jingle));
                                        }
                                        "source-add" => {
                                            shared.write().await.pending_source_adds.push(jingle.clone());
                                            let _ = events_tx.send(JitsiEvent::JingleSourceAdd(jingle));
                                        }
                                        "source-remove" => {
                                            // Prune removed SSRCs from pending_source_adds so it never grows unboundedly
                                            let removed_ssrcs: std::collections::HashSet<String> = jingle
                                                .contents
                                                .iter()
                                                .flat_map(|c| c.ssrcs.iter().map(|s| s.ssrc.clone()))
                                                .collect();
                                            if !removed_ssrcs.is_empty() {
                                                let mut s = shared.write().await;
                                                for sa in &mut s.pending_source_adds {
                                                    for c in &mut sa.contents {
                                                        c.ssrcs.retain(|src| !removed_ssrcs.contains(&src.ssrc));
                                                    }
                                                    sa.contents.retain(|c| !c.ssrcs.is_empty());
                                                }
                                                s.pending_source_adds.retain(|sa| !sa.contents.is_empty());
                                            }
                                            let _ = events_tx.send(JitsiEvent::JingleSourceRemove(jingle));
                                        }
                                        "session-terminate" => {
                                            let _ = events_tx.send(JitsiEvent::JingleTerminated {
                                                sid: jingle.sid,
                                            });
                                        }
                                        _ => {}
                                    }
                                }
                            }
                            "presence" => {
                                let from = root.attribute("from").unwrap_or("");
                                let ptype = root.attribute("type").unwrap_or("");
                                let Some((bare, nick)) = from.split_once('/') else {
                                    continue;
                                };
                                let (rjid, lnick) = {
                                    let s = shared.read().await;
                                    (s.room_jid.clone(), s.local_nick.clone())
                                };
                                if !bare.eq_ignore_ascii_case(&rjid) {
                                    continue;
                                }
                                // Skip Jicofo's hidden `focus` bot from the human roster
                                if nick.eq_ignore_ascii_case("focus") {
                                    continue;
                                }

                                if ptype == "error" && nick == lnick {
                                    // Prosody Lobby (`mod_muc_lobby_rooms`): `<error><registration-required/><lobbyroom>...</lobbyroom></error>`
                                    let lobby_jid = root
                                        .descendants()
                                        .find(|n| n.is_element() && n.tag_name().name() == "lobbyroom")
                                        .and_then(|n| n.text())
                                        .map(str::trim)
                                        .filter(|s| !s.is_empty())
                                        .map(str::to_string);
                                    if let Some(ljid) = lobby_jid {
                                        let dname = {
                                            let mut s = shared.write().await;
                                            s.lobby_room_jid = Some(ljid.clone());
                                            s.display_name.clone()
                                        };
                                        info!(lobby = %ljid, "Jitsi Prosody Lobby required; entering waiting room");
                                        connected_emitted = false;
                                        let pres = build_muc_presence(&ljid, &lnick, &dname, true, true, None);
                                        let _ = ws_tx_bg.send(pres).await;
                                        let _ = events_tx.send(JitsiEvent::StateChanged(JitsiState::InLobby));
                                    } else {
                                        let needs_password = root.descendants().any(|n| {
                                            n.is_element()
                                                && n.tag_name().name() == "not-authorized"
                                        });
                                        let reason = if needs_password {
                                            "Room password required (not-authorized)".into()
                                        } else {
                                            "Entry rejected by Jitsi room".into()
                                        };
                                        let _ = events_tx.send(JitsiEvent::StateChanged(
                                            JitsiState::Denied(reason),
                                        ));
                                        terminal_state_sent = true;
                                        break;
                                    }
                                    continue;
                                }

                                if ptype == "unavailable" {
                                    if nick != lnick {
                                        shared.write().await.participants.remove(nick);
                                        let _ = events_tx.send(JitsiEvent::ParticipantLeft {
                                            nick: nick.to_string(),
                                        });
                                    } else {
                                        let kicked = root.descendants().any(|n| {
                                            n.is_element()
                                                && n.tag_name().name() == "status"
                                                && matches!(
                                                    n.attribute("code"),
                                                    Some("307" | "301" | "321" | "322")
                                                )
                                        });
                                        if kicked {
                                            let _ = events_tx.send(JitsiEvent::StateChanged(
                                                JitsiState::Denied(
                                                    "You were removed from the meeting by a moderator."
                                                        .into(),
                                                ),
                                            ));
                                            terminal_state_sent = true;
                                            break;
                                        }
                                    }
                                    continue;
                                }

                                let role_str = root
                                    .descendants()
                                    .find(|n| n.is_element() && n.tag_name().name() == "item")
                                    .and_then(|n| n.attribute("role"))
                                    .unwrap_or("participant");
                                let is_mod = role_str.eq_ignore_ascii_case("moderator");

                                if nick == lnick {
                                    let mut s = shared.write().await;
                                    s.is_moderator = is_mod;
                                    drop(s);
                                    if joined_muc && !connected_emitted {
                                        connected_emitted = true;
                                        last_is_moderator = Some(is_mod);
                                        let _ = events_tx
                                            .send(JitsiEvent::StateChanged(JitsiState::Connected));
                                    } else if last_is_moderator != Some(is_mod) {
                                        last_is_moderator = Some(is_mod);
                                        let _ = events_tx.send(JitsiEvent::RoleChanged {
                                            is_moderator: is_mod,
                                        });
                                    }
                                    continue;
                                }

                                let display = root
                                    .children()
                                    .find(|n| n.is_element() && n.tag_name().name() == "nick")
                                    .and_then(|n| n.text())
                                    .map(str::trim)
                                    .filter(|s| !s.is_empty())
                                    .unwrap_or(nick)
                                    .to_string();
                                let audio_muted = root
                                    .children()
                                    .find(|n| n.is_element() && n.tag_name().name() == "audiomuted")
                                    .and_then(|n| n.text())
                                    .is_some_and(|t| t.trim() == "true");
                                let video_muted = root
                                    .children()
                                    .find(|n| n.is_element() && n.tag_name().name() == "videomuted")
                                    .and_then(|n| n.text())
                                    .is_some_and(|t| t.trim() == "true");
                                let hand_raised = root
                                    .children()
                                    .find(|n| n.is_element() && n.tag_name().name() == "jitsi_participant_raisedHand")
                                    .and_then(|n| n.text())
                                    .is_some_and(|t| !t.trim().is_empty() && t.trim() != "0");

                                let p = JitsiParticipant {
                                    nick: nick.to_string(),
                                    display_name: display,
                                    is_moderator: is_mod,
                                    audio_muted,
                                    video_muted,
                                    hand_raised,
                                };
                                let prev = shared
                                    .write()
                                    .await
                                    .participants
                                    .insert(nick.to_string(), p.clone());
                                match prev {
                                    None => {
                                        let _ = events_tx.send(JitsiEvent::ParticipantJoined(p));
                                    }
                                    Some(old) if old != p => {
                                        let _ = events_tx.send(JitsiEvent::ParticipantUpdated(p));
                                    }
                                    _ => {}
                                }
                            }
                            "message" => {
                                let from = root.attribute("from").unwrap_or("");
                                let mtype = root.attribute("type").unwrap_or("groupchat");
                                let mid = root
                                    .attribute("id")
                                    .filter(|s| !s.is_empty())
                                    .map(str::to_string)
                                    .unwrap_or_else(|| Uuid::new_v4().to_string());
                                let sender_nick = from
                                    .split_once('/')
                                    .map(|(_, r)| r)
                                    .unwrap_or(from)
                                    .to_string();
                                let (lnick, dname, sender_name) = {
                                    let s = shared.read().await;
                                    let sname = if sender_nick == s.local_nick {
                                        s.display_name.clone()
                                    } else {
                                        s.participants
                                            .get(&sender_nick)
                                            .map(|p| p.display_name.clone())
                                            .unwrap_or_else(|| sender_nick.clone())
                                    };
                                    (s.local_nick.clone(), s.display_name.clone(), sname)
                                };

                                // Prosody Lobby admission invite (`<x xmlns='http://jabber.org/protocol/muc#user'><invite .../><password>...</password></x>`)
                                // or lobby denial (`<decline>`).
                                if let Some(muc_x) = root.children().find(|n| {
                                    n.is_element()
                                        && n.tag_name().name() == "x"
                                        && n.tag_name().namespace()
                                            == Some("http://jabber.org/protocol/muc#user")
                                }) {
                                    if muc_x
                                        .children()
                                        .any(|n| n.is_element() && n.tag_name().name() == "invite")
                                    {
                                        let password = muc_x
                                            .children()
                                            .find(|n| n.is_element() && n.tag_name().name() == "password")
                                            .and_then(|n| n.text())
                                            .map(str::trim)
                                            .filter(|s| !s.is_empty());
                                        let (rjid, dname, lnick_now) = {
                                            let mut s = shared.write().await;
                                            s.lobby_room_jid = None;
                                            (s.room_jid.clone(), s.display_name.clone(), s.local_nick.clone())
                                        };
                                        info!(room = %rjid, "Admitted from Jitsi Prosody Lobby; joining main room");
                                        let pres = build_muc_presence_with_password(
                                            &rjid, &lnick_now, &dname, true, true, None, password,
                                        );
                                        let _ = ws_tx_bg.send(pres).await;
                                        continue;
                                    }
                                    if muc_x
                                        .children()
                                        .any(|n| n.is_element() && n.tag_name().name() == "decline")
                                    {
                                        shared.write().await.lobby_room_jid = None;
                                        let _ = events_tx.send(JitsiEvent::StateChanged(
                                            JitsiState::Denied("Host denied entry from Jitsi Lobby".into()),
                                        ));
                                        terminal_state_sent = true;
                                        break;
                                    }
                                }

                                // Check Jitsi JSON-in-XMPP payloads (`<json-message>`): reactions, polls, breakout rooms
                                if let Some(jm) = root
                                    .children()
                                    .find(|n| n.is_element() && n.tag_name().name() == "json-message")
                                    .and_then(|n| n.text())
                                    && let Ok(v) = serde_json::from_str::<serde_json::Value>(jm)
                                {
                                    let jtype = v
                                        .get("type")
                                        .and_then(serde_json::Value::as_str)
                                        .unwrap_or("");
                                    match jtype {
                                        "reactions" => {
                                            if let Some(arr) =
                                                v.get("reactions").and_then(serde_json::Value::as_array)
                                            {
                                                for r in arr {
                                                    if let Some(emoji) = r.as_str().filter(|e| !e.is_empty()) {
                                                        let _ = events_tx.send(JitsiEvent::ReactionReceived {
                                                            sender_nick: sender_nick.clone(),
                                                            sender_name: sender_name.clone(),
                                                            emoji: emoji.to_string(),
                                                        });
                                                    }
                                                }
                                            }
                                            continue;
                                        }
                                        "new-poll" => {
                                            if let Some(poll) = parse_jitsi_new_poll(&v) {
                                                let mut s = shared.write().await;
                                                if s.active_poll
                                                    .as_ref()
                                                    .map(|p| p.id.as_str())
                                                    != Some(poll.id.as_str())
                                                {
                                                    s.active_poll = Some(poll.clone());
                                                    drop(s);
                                                    let _ = events_tx
                                                        .send(JitsiEvent::PollUpdated(Some(poll)));
                                                }
                                            }
                                            continue;
                                        }
                                        "answer-poll" => {
                                            let updated = {
                                                let mut s = shared.write().await;
                                                apply_jitsi_poll_answer(
                                                    s.active_poll.as_mut(),
                                                    &sender_nick,
                                                    &v,
                                                )
                                            };
                                            if let Some(poll) = updated {
                                                let _ = events_tx.send(JitsiEvent::PollUpdated(Some(poll)));
                                            }
                                            continue;
                                        }
                                        "breakout-rooms" => {
                                            if let Some(rooms) = parse_jitsi_breakout_rooms(&v) {
                                                shared.write().await.breakout_rooms = rooms.clone();
                                                let _ = events_tx.send(JitsiEvent::BreakoutRoomsUpdated(rooms));
                                            }
                                            continue;
                                        }
                                        _ => {}
                                    }
                                }

                                // Standard XEP-0045 `<body>` (groupchat or private `chat`)
                                if let Some(body) = root
                                    .children()
                                    .find(|n| n.is_element() && n.tag_name().name() == "body")
                                    .and_then(|n| n.text())
                                    .map(str::trim)
                                    .filter(|b| !b.is_empty())
                                {
                                    let is_self = sender_nick == lnick;
                                    let is_private = mtype == "chat";
                                    if is_private && is_self {
                                        continue;
                                    }
                                    let _ = events_tx.send(JitsiEvent::ChatReceived(
                                        JitsiChatMessage {
                                            id: mid,
                                            sender_nick,
                                            sender_name,
                                            text: body.to_string(),
                                            timestamp: Utc::now(),
                                            is_self,
                                            recipient_nick: is_private.then_some(lnick),
                                            recipient_name: is_private.then_some(dname),
                                        },
                                    ));
                                }
                            }
                            _ => {}
                        }
                    }
                }
            }
            if !terminal_state_sent && !leaving_bg.load(std::sync::atomic::Ordering::SeqCst) {
                let msg = if joined_muc {
                    "Connection to Jitsi server lost. Please rejoin."
                } else {
                    "Disconnected from Jitsi server before joining the room."
                };
                let _ = events_tx.send(JitsiEvent::StateChanged(JitsiState::Failed(msg.into())));
            }
        });

        *self.conn.lock().await = Some(ActiveJitsiConn {
            ws_tx,
            leaving,
            task,
        });
        Ok(())
    }

    async fn send_raw(&self, stanza: String) -> Result<()> {
        let guard = self.conn.lock().await;
        let Some(conn) = guard.as_ref() else {
            return Err(JitsiError::NotConnected);
        };
        conn.ws_tx
            .send(stanza)
            .await
            .map_err(|_| JitsiError::NotConnected)
    }

    async fn broadcast_presence(&self) -> Result<()> {
        let (rjid, lnick, dname, am, vm, hr) = {
            let s = self.shared.read().await;
            (
                s.room_jid.clone(),
                s.local_nick.clone(),
                s.display_name.clone(),
                s.audio_muted,
                s.video_muted,
                s.hand_raised_ts,
            )
        };
        let xml = build_muc_presence(&rjid, &lnick, &dname, am, vm, hr);
        self.send_raw(xml).await
    }

    pub async fn send_chat(&self, text: &str) -> Result<()> {
        let room_jid = self.shared.read().await.room_jid.clone();
        let mid = Uuid::new_v4().to_string();
        let xml = format!(
            "<message id='{}' to='{}' type='groupchat' xmlns='jabber:client'><body>{}</body></message>",
            xml_escape_attr(&mid),
            xml_escape_attr(&room_jid),
            xml_esc(text)
        );
        self.send_raw(xml).await
    }

    pub async fn send_private_chat(&self, target_nick: &str, text: &str) -> Result<()> {
        let (room_jid, lnick, dname, target_name) = {
            let s = self.shared.read().await;
            let tname = s
                .participants
                .get(target_nick)
                .map(|p| p.display_name.clone())
                .unwrap_or_else(|| target_nick.to_string());
            (
                s.room_jid.clone(),
                s.local_nick.clone(),
                s.display_name.clone(),
                tname,
            )
        };
        let mid = Uuid::new_v4().to_string();
        let xml = format!(
            "<message id='{}' to='{}/{}' type='chat' xmlns='jabber:client'><body>{}</body></message>",
            xml_escape_attr(&mid),
            xml_escape_attr(&room_jid),
            xml_escape_attr(target_nick),
            xml_esc(text)
        );
        self.send_raw(xml).await?;
        let _ = self
            .events_tx
            .send(JitsiEvent::ChatReceived(JitsiChatMessage {
                id: mid,
                sender_nick: lnick,
                sender_name: dname,
                text: text.to_string(),
                timestamp: Utc::now(),
                is_self: true,
                recipient_nick: Some(target_nick.to_string()),
                recipient_name: Some(target_name),
            }));
        Ok(())
    }

    pub async fn send_reaction(&self, emoji: &str) -> Result<()> {
        let room_jid = self.shared.read().await.room_jid.clone();
        let payload = serde_json::json!({
            "type": "reactions",
            "reactions": [emoji],
        })
        .to_string();
        let xml = format!(
            "<message to='{}' type='groupchat' xmlns='jabber:client'><json-message xmlns='http://jitsi.org/protocol/json-message'>{}</json-message></message>",
            xml_escape_attr(&room_jid),
            xml_esc(&payload)
        );
        self.send_raw(xml).await
    }

    pub async fn set_audio_muted(&self, muted: bool) -> Result<()> {
        self.shared.write().await.audio_muted = muted;
        self.broadcast_presence().await
    }

    pub async fn set_video_muted(&self, muted: bool) -> Result<()> {
        self.shared.write().await.video_muted = muted;
        self.broadcast_presence().await
    }

    pub async fn set_raise_hand(&self, raised: bool) -> Result<()> {
        self.shared.write().await.hand_raised_ts = raised.then(|| Utc::now().timestamp_millis());
        self.broadcast_presence().await
    }

    pub async fn mute_participant(&self, target_nick: &str, muted: bool) -> Result<()> {
        let room_jid = self.shared.read().await.room_jid.clone();
        let iq_id = format!("mute-{}", Uuid::new_v4().simple());
        let xml = format!(
            "<iq id='{}' to='{}/{}' type='set' xmlns='jabber:client'><mute xmlns='http://jitsi.org/protocol/audio'>{}</mute></iq>",
            xml_escape_attr(&iq_id),
            xml_escape_attr(&room_jid),
            xml_escape_attr(target_nick),
            if muted { "true" } else { "false" }
        );
        self.send_raw(xml).await
    }

    pub async fn kick_participant(&self, target_nick: &str) -> Result<()> {
        let room_jid = self.shared.read().await.room_jid.clone();
        let iq_id = format!("kick-{}", Uuid::new_v4().simple());
        let xml = format!(
            "<iq id='{}' to='{}' type='set' xmlns='jabber:client'><query xmlns='http://jabber.org/protocol/muc#admin'><item nick='{}' role='none'/></query></iq>",
            xml_escape_attr(&iq_id),
            xml_escape_attr(&room_jid),
            xml_escape_attr(target_nick)
        );
        self.send_raw(xml).await
    }

    pub async fn send_jingle_xml(&self, xml: String) -> Result<()> {
        self.send_raw(xml).await
    }

    /// Admits or denies a participant waiting in the Jitsi Prosody Lobby.
    pub async fn admit_lobby_guest(&self, target_nick: &str, allow: bool) -> Result<()> {
        let (room_jid, lobby_jid) = {
            let s = self.shared.read().await;
            let lobby = s.lobby_room_jid.clone().unwrap_or_else(|| {
                let room = s.room_jid.split('@').next().unwrap_or("room");
                format!("{room}@lobby.{}", s.domain)
            });
            (s.room_jid.clone(), lobby)
        };
        let xml = if allow {
            format!(
                "<message to='{}' xmlns='jabber:client'><x xmlns='http://jabber.org/protocol/muc#user'><invite to='{}/{}'/></x></message>",
                xml_escape_attr(&room_jid),
                xml_escape_attr(&lobby_jid),
                xml_escape_attr(target_nick)
            )
        } else {
            format!(
                "<iq id='deny-{}' to='{}' type='set' xmlns='jabber:client'><query xmlns='http://jabber.org/protocol/muc#admin'><item nick='{}' role='none'/></query></iq>",
                Uuid::new_v4().simple(),
                xml_escape_attr(&lobby_jid),
                xml_escape_attr(target_nick)
            )
        };
        self.send_raw(xml).await
    }

    /// Creates and broadcasts a Jitsi MUC JSON poll (`type: "new-poll"`).
    pub async fn create_poll(&self, question: &str, options: &[String]) -> Result<JitsiPoll> {
        let (room_jid, lnick, dname) = {
            let s = self.shared.read().await;
            (
                s.room_jid.clone(),
                s.local_nick.clone(),
                s.display_name.clone(),
            )
        };
        let poll_id = Uuid::new_v4().to_string();
        let answers_json: Vec<serde_json::Value> = options
            .iter()
            .map(|o| serde_json::json!({ "name": o }))
            .collect();
        let payload = serde_json::json!({
            "type": "new-poll",
            "pollId": poll_id,
            "senderId": lnick,
            "senderName": dname,
            "question": question,
            "answers": answers_json,
        })
        .to_string();
        let xml = format!(
            "<message to='{}' type='groupchat' xmlns='jabber:client'><json-message xmlns='http://jitsi.org/protocol/json-message'>{}</json-message></message>",
            xml_escape_attr(&room_jid),
            xml_esc(&payload)
        );
        self.send_raw(xml).await?;
        let poll = JitsiPoll {
            id: poll_id,
            question: question.to_string(),
            options: options
                .iter()
                .enumerate()
                .map(|(i, label)| JitsiPollOption {
                    id: i as u32,
                    label: label.clone(),
                    votes: 0,
                })
                .collect(),
            voters: HashMap::new(),
            ended: false,
        };
        self.shared.write().await.active_poll = Some(poll.clone());
        let _ = self
            .events_tx
            .send(JitsiEvent::PollUpdated(Some(poll.clone())));
        Ok(poll)
    }

    /// Votes in an active Jitsi MUC JSON poll (`type: "answer-poll"`).
    pub async fn vote_poll(&self, poll_id: &str, option_ids: &[u32]) -> Result<()> {
        let (room_jid, lnick, num_opts) = {
            let s = self.shared.read().await;
            let cnt = s
                .active_poll
                .as_ref()
                .filter(|p| p.id == poll_id)
                .map(|p| p.options.len())
                .unwrap_or(0);
            (s.room_jid.clone(), s.local_nick.clone(), cnt)
        };
        let answers: Vec<bool> = (0..num_opts)
            .map(|i| option_ids.contains(&(i as u32)))
            .collect();
        let payload = serde_json::json!({
            "type": "answer-poll",
            "id": poll_id,
            "answers": answers,
        });
        let xml = format!(
            "<message to='{}' type='groupchat' xmlns='jabber:client'><json-message xmlns='http://jitsi.org/protocol/json-message'>{}</json-message></message>",
            xml_escape_attr(&room_jid),
            xml_esc(&payload.to_string())
        );
        self.send_raw(xml).await?;
        let updated = {
            let mut s = self.shared.write().await;
            apply_jitsi_poll_answer(s.active_poll.as_mut(), &lnick, &payload)
        };
        if let Some(p) = updated {
            let _ = self.events_tx.send(JitsiEvent::PollUpdated(Some(p)));
        }
        Ok(())
    }

    /// Requests creation of a Prosody Jitsi breakout room (`mod_muc_breakout_rooms`).
    pub async fn create_breakout_room(&self, name: &str) -> Result<()> {
        let domain = self.shared.read().await.domain.clone();
        let xml = format!(
            "<message to='breakout.{}' xmlns='jabber:client'><breakout_rooms xmlns='http://jitsi.org/protocol/breakout_rooms' add='true' subject='{}'/></message>",
            xml_escape_attr(&domain),
            xml_escape_attr(name)
        );
        self.send_raw(xml).await
    }

    /// Requests removal of a Prosody Jitsi breakout room.
    pub async fn remove_breakout_room(&self, room_jid: &str) -> Result<()> {
        let domain = self.shared.read().await.domain.clone();
        let xml = format!(
            "<message to='breakout.{}' xmlns='jabber:client'><breakout_rooms xmlns='http://jitsi.org/protocol/breakout_rooms' remove='true' room_jid='{}'/></message>",
            xml_escape_attr(&domain),
            xml_escape_attr(room_jid)
        );
        self.send_raw(xml).await
    }

    /// Returns a joinable Jitsi room URL for a given breakout room JID.
    pub async fn breakout_room_join_url(&self, room_id: &str) -> Option<String> {
        let s = self.shared.read().await;
        let origin = s.url.as_ref().map(|u| u.origin.as_str())?;
        let room = s
            .breakout_rooms
            .iter()
            .find(|r| r.id == room_id || r.jid == room_id)?;
        let slug = room.jid.split('@').next().unwrap_or(&room.id);
        Some(format!("{origin}/{slug}"))
    }

    pub async fn leave(&self) -> Result<()> {
        if let Some(conn) = self.conn.lock().await.take() {
            conn.leaving
                .store(true, std::sync::atomic::Ordering::SeqCst);
            let (rjid, lnick) = {
                let s = self.shared.read().await;
                (s.room_jid.clone(), s.local_nick.clone())
            };
            if !rjid.is_empty() && !lnick.is_empty() {
                let _ = conn
                    .ws_tx
                    .send(format!(
                        "<presence to='{}/{}' type='unavailable' xmlns='jabber:client'/>",
                        xml_escape_attr(&rjid),
                        xml_escape_attr(&lnick)
                    ))
                    .await;
            }
            let _ = conn
                .ws_tx
                .send("<close xmlns='urn:ietf:params:xml:ns:xmpp-framing'/>".to_string())
                .await;
            tokio::time::sleep(std::time::Duration::from_millis(80)).await;
            drop(conn);
        }
        {
            let mut s = self.shared.write().await;
            s.participants.clear();
            s.last_jingle_offer = None;
            s.pending_source_adds.clear();
        }
        let _ = self
            .events_tx
            .send(JitsiEvent::StateChanged(JitsiState::Left));
        Ok(())
    }
}

fn build_muc_presence(
    room_jid: &str,
    nick: &str,
    display_name: &str,
    audio_muted: bool,
    video_muted: bool,
    hand_raised_ts: Option<i64>,
) -> String {
    build_muc_presence_with_password(
        room_jid,
        nick,
        display_name,
        audio_muted,
        video_muted,
        hand_raised_ts,
        None,
    )
}

fn build_muc_presence_with_password(
    room_jid: &str,
    nick: &str,
    display_name: &str,
    audio_muted: bool,
    video_muted: bool,
    hand_raised_ts: Option<i64>,
    password: Option<&str>,
) -> String {
    let hand_el = match hand_raised_ts {
        Some(ts) => format!("<jitsi_participant_raisedHand>{ts}</jitsi_participant_raisedHand>"),
        None => "<jitsi_participant_raisedHand/>".to_string(),
    };
    let muc_x = match password {
        Some(pw) => format!(
            "<x xmlns='http://jabber.org/protocol/muc'><password>{}</password></x>",
            xml_esc(pw)
        ),
        None => "<x xmlns='http://jabber.org/protocol/muc'/>".to_string(),
    };
    let stats_id = derive_jitsi_stats_id(nick);
    format!(
        "<presence to='{}/{}' xmlns='jabber:client'>\
         {muc_x}\
         <c hash='sha-1' node='https://jitsi.org/jitsi-meet' ver='jm2026v1' xmlns='http://jabber.org/protocol/caps'/>\
         <stats-id>{}</stats-id>\
         <nick xmlns='http://jabber.org/protocol/nick'>{}</nick>\
         <audiomuted>{}</audiomuted>\
         <videomuted>{}</videomuted>\
         {hand_el}\
         </presence>",
        xml_escape_attr(room_jid),
        xml_escape_attr(nick),
        xml_esc(&stats_id),
        xml_esc(display_name),
        audio_muted,
        video_muted,
    )
}

/// Generates a `lib-jitsi-meet`-style session `<stats-id>` (`<FirstName>-<3-alnum>`, e.g.
/// `Maya-K4p`) deterministically from the participant's endpoint ID so every presence stanza
/// within a conference carries a consistent stats-id.
fn derive_jitsi_stats_id(nick: &str) -> String {
    const NAMES: [&str; 16] = [
        "Aria", "Cora", "Elena", "Finn", "Iris", "Jude", "Lila", "Milo", "Nora", "Owen", "Ruby",
        "Theo", "Vera", "Wren", "Zara", "Liam",
    ];
    const ALNUM: &[u8] = b"0123456789ABCDEFGHIJKLMNOPQRSTUVWXYZabcdefghijklmnopqrstuvwxyz";
    let mut h: u64 = 0xcbf29ce484222325;
    for b in nick.as_bytes() {
        h ^= u64::from(*b);
        h = h.wrapping_mul(0x100000001b3);
    }
    let name = NAMES[(h as usize) % NAMES.len()];
    let c1 = ALNUM[((h >> 8) as usize) % ALNUM.len()] as char;
    let c2 = ALNUM[((h >> 16) as usize) % ALNUM.len()] as char;
    let c3 = ALNUM[((h >> 24) as usize) % ALNUM.len()] as char;
    format!("{name}-{c1}{c2}{c3}")
}

fn extract_stun_urls(js: &str) -> Vec<String> {
    let Ok(re) = Regex::new(r#"['"](stuns?:[^'"]+)['"]"#) else {
        return Vec::new();
    };
    let mut out = Vec::new();
    for cap in re.captures_iter(js) {
        if let Some(m) = cap.get(1) {
            let url = m.as_str().trim().to_string();
            if !url.is_empty() && !out.contains(&url) {
                out.push(url);
            }
        }
    }
    out
}

pub fn parse_jitsi_new_poll(v: &serde_json::Value) -> Option<JitsiPoll> {
    let id = v
        .get("pollId")
        .and_then(serde_json::Value::as_str)?
        .to_string();
    let question = v
        .get("question")
        .and_then(serde_json::Value::as_str)
        .unwrap_or("")
        .to_string();
    let options = v
        .get("answers")
        .and_then(serde_json::Value::as_array)?
        .iter()
        .enumerate()
        .map(|(i, a)| {
            let label = a
                .get("name")
                .and_then(serde_json::Value::as_str)
                .or_else(|| a.as_str())
                .unwrap_or("Option")
                .to_string();
            JitsiPollOption {
                id: i as u32,
                label,
                votes: 0,
            }
        })
        .collect();
    Some(JitsiPoll {
        id,
        question,
        options,
        voters: HashMap::new(),
        ended: false,
    })
}

pub fn apply_jitsi_poll_answer(
    active: Option<&mut JitsiPoll>,
    voter_nick: &str,
    v: &serde_json::Value,
) -> Option<JitsiPoll> {
    let poll = active?;
    let pid = v.get("id").and_then(serde_json::Value::as_str)?;
    if poll.id != pid {
        return None;
    }
    let answers: Vec<bool> = v
        .get("answers")
        .and_then(serde_json::Value::as_array)?
        .iter()
        .map(|b| b.as_bool().unwrap_or(false))
        .collect();
    poll.voters.insert(voter_nick.to_string(), answers);
    for (idx, opt) in poll.options.iter_mut().enumerate() {
        opt.votes = poll
            .voters
            .values()
            .filter(|a| a.get(idx).copied().unwrap_or(false))
            .count() as u32;
    }
    Some(poll.clone())
}

pub fn parse_jitsi_breakout_rooms(v: &serde_json::Value) -> Option<Vec<JitsiBreakoutRoom>> {
    let rooms_obj = v.get("rooms").and_then(serde_json::Value::as_object)?;
    let mut rooms = Vec::new();
    for (jid, val) in rooms_obj {
        let id = val
            .get("id")
            .and_then(serde_json::Value::as_str)
            .unwrap_or(jid.as_str())
            .to_string();
        let name = val
            .get("name")
            .and_then(serde_json::Value::as_str)
            .unwrap_or("Breakout Room")
            .to_string();
        let is_main = val
            .get("isMainRoom")
            .and_then(serde_json::Value::as_bool)
            .unwrap_or(false);
        let participants = val
            .get("participants")
            .and_then(serde_json::Value::as_object)
            .map(|pm| {
                pm.iter()
                    .map(|(pjid, pv)| {
                        let pname = pv
                            .get("displayName")
                            .and_then(serde_json::Value::as_str)
                            .unwrap_or(pjid.as_str())
                            .to_string();
                        (pjid.clone(), pname)
                    })
                    .collect()
            })
            .unwrap_or_default();
        rooms.push(JitsiBreakoutRoom {
            id,
            jid: jid.clone(),
            name,
            is_main,
            participants,
        });
    }
    rooms.sort_by(|a, b| a.name.cmp(&b.name));
    Some(rooms)
}

fn extract_js_string(js: &str, key: &str) -> Option<String> {
    // 1. Handle JS assignment expressions including Jitsi's `'muc.' + subdomain + 'meet.jitsi'`
    //    and `'wss://host/' + subdir + 'xmpp-websocket'` concatenations.
    let assign_pat = format!(r#"(?m)(?:^|[\s.;])(?:[\w.]+\.)?{key}\s*=\s*([^\r\n;]+)"#);
    if let Ok(re) = Regex::new(&assign_pat)
        && let Some(cap) = re.captures(js)
        && let Some(rhs) = cap.get(1)
    {
        let lit_re = Regex::new(r#"['"]([^'"]*)['"]"#).ok()?;
        let combined: String = lit_re
            .captures_iter(rhs.as_str())
            .filter_map(|c| c.get(1).map(|m| m.as_str()))
            .collect();
        if !combined.trim().is_empty() {
            return Some(combined.trim().to_string());
        }
    }
    // 2. Handle JS object literal properties (`domain: 'meet.jitsi'`)
    let pattern = format!(r#"(?m)(?:^|[\s{{,])['"]?{key}['"]?\s*:\s*['"]([^'"]+)['"]"#);
    let re = Regex::new(&pattern).ok()?;
    re.captures(js)
        .and_then(|c| c.get(1))
        .map(|m| m.as_str().trim().to_string())
        .filter(|s| !s.is_empty())
}

fn redact_url_query(url: &str) -> &str {
    url.split(['?', '#']).next().unwrap_or(url)
}

fn xml_esc(s: &str) -> String {
    s.replace('&', "&amp;")
        .replace('<', "&lt;")
        .replace('>', "&gt;")
}

fn xml_escape_attr(s: &str) -> String {
    xml_esc(s).replace('\'', "&apos;").replace('"', "&quot;")
}

/// Snaps a requested UI tile height in pixels to a standard JVB simulcast/constraint rung.
pub fn snap_jvb_height(height: u32, visible: bool) -> u32 {
    if !visible || height == 0 {
        0
    } else if height <= 200 {
        180
    } else if height <= 420 {
        360
    } else if height <= 800 {
        720
    } else {
        1080
    }
}

/// Builds a JVB Colibri `ReceiverVideoConstraints` JSON message from per-participant viewport
/// tuples `(endpoint_nick, height_px, visible, priority)`.
pub fn build_colibri_receiver_constraints(
    viewports: &[(String, u32, bool, u8)],
    default_max_height: u32,
    default_last_n: usize,
) -> serde_json::Value {
    let mut constraints = serde_json::Map::new();
    let mut on_stage: Vec<serde_json::Value> = Vec::new();
    let mut visible_count = 0usize;

    for (nick, height, visible, priority) in viewports {
        let source_name = format!("{nick}-v0");
        let max_h = snap_jvb_height(*height, *visible);
        constraints.insert(
            source_name.clone(),
            serde_json::json!({ "maxHeight": max_h }),
        );
        if *visible && max_h > 0 {
            visible_count += 1;
            if *priority > 0 {
                on_stage.push(serde_json::Value::String(source_name));
            }
        }
    }

    let last_n = if viewports.is_empty() {
        default_last_n
    } else {
        visible_count.min(25)
    };

    let mut obj = serde_json::json!({
        "colibriClass": "ReceiverVideoConstraints",
        "defaultConstraints": { "maxHeight": default_max_height },
        "lastN": last_n,
    });
    if !constraints.is_empty() {
        obj["constraints"] = serde_json::Value::Object(constraints);
    }
    if !on_stage.is_empty() {
        obj["onStageSources"] = serde_json::Value::Array(on_stage.clone());
        obj["selectedSources"] = serde_json::Value::Array(on_stage);
    }
    obj
}

/// Parses a JVB Colibri `SenderVideoConstraints` message and returns its `idealHeight` ceiling.
pub fn parse_colibri_sender_constraints(raw_json: &str) -> Option<u32> {
    let v: serde_json::Value = serde_json::from_str(raw_json).ok()?;
    if v.get("colibriClass").and_then(serde_json::Value::as_str) != Some("SenderVideoConstraints") {
        return None;
    }
    v.pointer("/videoConstraints/idealHeight")
        .and_then(serde_json::Value::as_u64)
        .map(|h| h as u32)
}

pub(crate) fn build_disco_info_reply(iq_id: &str, iq_from: &str, node: Option<&str>) -> String {
    let node_attr = node
        .map(|n| format!(" node='{}'", xml_escape_attr(n)))
        .unwrap_or_default();
    format!(
        "<iq id='{}' to='{}' type='result' xmlns='jabber:client'>\
         <query xmlns='http://jabber.org/protocol/disco#info'{node_attr}>\
         <identity category='client' name='Jitsi Meet' type='web'/>\
         <feature var='http://jabber.org/protocol/caps'/>\
         <feature var='http://jitsi.org/json-encoded-sources'/>\
         <feature var='http://jitsi.org/receive-multiple-video-streams'/>\
         <feature var='http://jitsi.org/remb'/>\
         <feature var='http://jitsi.org/source-name'/>\
         <feature var='http://jitsi.org/tcc'/>\
         <feature var='http://jitsi.org/visitors-1'/>\
         <feature var='https://jitsi.org/meet/e2ee'/>\
         <feature var='urn:ietf:rfc:4588'/>\
         <feature var='urn:xmpp:jingle:1'/>\
         <feature var='urn:xmpp:jingle:apps:dtls:0'/>\
         <feature var='urn:xmpp:jingle:apps:rtp:1'/>\
         <feature var='urn:xmpp:jingle:apps:rtp:audio'/>\
         <feature var='urn:xmpp:jingle:apps:rtp:video'/>\
         <feature var='urn:xmpp:jingle:transports:dtls-sctp:1'/>\
         <feature var='urn:xmpp:jingle:transports:ice-udp:1'/>\
         <feature var='urn:xmpp:rayo:client:1'/>\
         </query></iq>",
        xml_escape_attr(iq_id),
        xml_escape_attr(iq_from)
    )
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn snaps_jvb_heights_and_builds_receiver_video_constraints() {
        assert_eq!(snap_jvb_height(720, false), 0);
        assert_eq!(snap_jvb_height(0, true), 0);
        assert_eq!(snap_jvb_height(160, true), 180);
        assert_eq!(snap_jvb_height(360, true), 360);
        assert_eq!(snap_jvb_height(720, true), 720);
        assert_eq!(snap_jvb_height(1080, true), 1080);

        let msg = build_colibri_receiver_constraints(
            &[
                ("alice".to_string(), 720, true, 1),
                ("bob".to_string(), 180, true, 0),
                ("carol".to_string(), 720, false, 0),
            ],
            360,
            12,
        );
        assert_eq!(msg["colibriClass"], "ReceiverVideoConstraints");
        assert_eq!(msg["lastN"], 2);
        assert_eq!(msg["constraints"]["alice-v0"]["maxHeight"], 720);
        assert_eq!(msg["constraints"]["bob-v0"]["maxHeight"], 180);
        assert_eq!(msg["constraints"]["carol-v0"]["maxHeight"], 0);
        assert_eq!(msg["onStageSources"], serde_json::json!(["alice-v0"]));
        assert_eq!(msg["selectedSources"], serde_json::json!(["alice-v0"]));
    }

    #[test]
    fn parses_colibri_sender_video_constraints() {
        let json =
            r#"{"colibriClass":"SenderVideoConstraints","videoConstraints":{"idealHeight":360}}"#;
        assert_eq!(parse_colibri_sender_constraints(json), Some(360));
        let zero =
            r#"{"colibriClass":"SenderVideoConstraints","videoConstraints":{"idealHeight":0}}"#;
        assert_eq!(parse_colibri_sender_constraints(zero), Some(0));
        let other = r#"{"colibriClass":"DominantSpeakerEndpointChangeEvent","dominantSpeakerEndpoint":"alice"}"#;
        assert_eq!(parse_colibri_sender_constraints(other), None);
    }

    #[tokio::test]
    async fn dropping_colibri_ws_sender_shuts_down_task_and_closes_socket() {
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let port = listener.local_addr().unwrap().port();
        let (closed_tx, closed_rx) = tokio::sync::oneshot::channel::<()>();
        tokio::spawn(async move {
            let Ok((stream, _)) = listener.accept().await else {
                return;
            };
            let Ok(mut ws) = tokio_tungstenite::accept_async(stream).await else {
                return;
            };
            while let Some(msg) = ws.next().await {
                if matches!(msg, Ok(Message::Close(_)) | Err(_)) {
                    break;
                }
            }
            let _ = closed_tx.send(());
        });

        let client = JitsiClient::new().unwrap();
        let (ws_tx, handle) =
            client.spawn_colibri_ws(format!("ws://127.0.0.1:{port}/colibri-ws?pwd=secret"));
        tokio::time::sleep(std::time::Duration::from_millis(80)).await;
        // Drop sender WITHOUT aborting handle -> task must exit and close WS promptly!
        drop(ws_tx);
        tokio::time::timeout(std::time::Duration::from_millis(500), handle)
            .await
            .expect("spawn_colibri_ws leaked after ws_tx drop")
            .unwrap();
        tokio::time::timeout(std::time::Duration::from_millis(500), closed_rx)
            .await
            .expect("mock Colibri WS server did not observe clean close")
            .unwrap();
    }

    #[test]
    fn parses_jitsi_muc_polls_and_breakout_rooms() {
        let new_poll = serde_json::json!({
            "type": "new-poll",
            "pollId": "p-1",
            "question": "Ready?",
            "answers": [{"name": "Yes"}, {"name": "No"}]
        });
        let mut poll = parse_jitsi_new_poll(&new_poll).expect("parse new-poll");
        assert_eq!(poll.options.len(), 2);
        let ans = serde_json::json!({
            "type": "answer-poll",
            "id": "p-1",
            "answers": [true, false]
        });
        let updated =
            apply_jitsi_poll_answer(Some(&mut poll), "alice", &ans).expect("apply answer");
        assert_eq!(updated.options[0].votes, 1);
        assert_eq!(updated.options[1].votes, 0);

        let br = serde_json::json!({
            "type": "breakout-rooms",
            "event": "update",
            "rooms": {
                "r1@breakout.meet.jitsi": {
                    "id": "r1",
                    "name": "Room Alpha",
                    "isMainRoom": false,
                    "participants": {
                        "u1": { "displayName": "Alice" }
                    }
                }
            }
        });
        let rooms = parse_jitsi_breakout_rooms(&br).expect("parse breakout rooms");
        assert_eq!(rooms.len(), 1);
        assert_eq!(rooms[0].name, "Room Alpha");
        assert_eq!(rooms[0].participants.len(), 1);
    }

    #[test]
    fn jitsi_presence_and_disco_align_with_jitsi_meet_without_conflux_identifiers() {
        let pres = build_muc_presence_with_password(
            "room@muc.meet.jitsi",
            "ad36654a",
            "Devon Clarke",
            true,
            true,
            None,
            None,
        );
        assert!(
            !pres.to_lowercase().contains("conflux") && !pres.contains("github.com/thake"),
            "MUC presence must never leak 'conflux' or repo URL (got: {pres})"
        );
        assert!(
            pres.contains("node='https://jitsi.org/jitsi-meet'"),
            "MUC presence caps must advertise official Jitsi Meet caps node (got: {pres})"
        );
        assert!(
            pres.contains("<stats-id>") && pres.contains("</stats-id>"),
            "MUC presence must include <stats-id> so Jicofo/JVB do not log stats-id=null (got: {pres})"
        );
    }

    #[test]
    fn jitsi_disco_info_matches_jicofo_recognized_uris_and_json_sources() {
        let reply = build_disco_info_reply(
            "d-1",
            "room@muc.meet.jitsi/focus",
            Some("https://jitsi.org/jitsi-meet#v1"),
        );
        assert!(
            reply.contains("<feature var='https://jitsi.org/meet/e2ee'/>"),
            "Must advertise Jicofo's exact E2EE URI (got: {reply})"
        );
        assert!(
            reply.contains("<feature var='http://jitsi.org/visitors-1'/>"),
            "Must advertise Jicofo's exact visitors-1 URI (got: {reply})"
        );
        assert!(
            reply.contains("<feature var='http://jitsi.org/json-encoded-sources'/>"),
            "Must advertise json-encoded-sources so Jicofo preserves <content name='data'> SCTP in session-initiate (got: {reply})"
        );
        assert!(
            !reply.contains("http://jitsi.org/protocol/e2ee")
                && !reply.contains("http://jitsi.org/visitors/1"),
            "Must not advertise unrecognized Jicofo feature URIs (got: {reply})"
        );
    }
}
