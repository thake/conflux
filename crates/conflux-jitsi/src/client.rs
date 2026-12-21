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
use tracing::{debug, info};
use uuid::Uuid;

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum JitsiState {
    Connecting,
    Connected,
    Left,
    Failed(String),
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
    LocalAudioMuted(bool),
    Error(String),
}

#[derive(Debug, Clone)]
pub struct JitsiServerConfig {
    pub domain: String,
    pub muc_domain: String,
    pub ws_url: String,
    pub server_reachable: bool,
}

struct ActiveJitsiConn {
    ws_tx: mpsc::Sender<String>,
    task: tokio::task::JoinHandle<()>,
}

impl Drop for ActiveJitsiConn {
    fn drop(&mut self) {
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
        let http = Client::builder()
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
            let Ok((ws_stream, _)) = tokio_tungstenite::connect_async(&ws_url).await else {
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
        let mut reachable = false;

        if let Ok(resp) = self.http.get(&cfg_url).send().await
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
            if let Some(w) = extract_js_string(&body, "websocket") {
                let mut resolved = if w.starts_with("ws://") || w.starts_with("wss://") {
                    w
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
            "Conflux".to_string()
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
        }

        let mut req = cfg
            .ws_url
            .as_str()
            .into_client_request()
            .map_err(|e| JitsiError::WebSocket(e.to_string()))?;
        req.headers_mut()
            .insert("Sec-WebSocket-Protocol", HeaderValue::from_static("xmpp"));

        let safe_ws = redact_url_query(&cfg.ws_url);
        let (ws_stream, _) = tokio_tungstenite::connect_async(req)
            .await
            .map_err(|e| JitsiError::WebSocket(format!("connect {safe_ws}: {e}")))?;

        info!(ws = %safe_ws, room = %room_jid, nick = %local_nick, "Connected to Jitsi XMPP WebSocket");

        let (mut sink, mut stream) = ws_stream.split();
        let (ws_tx, mut ws_rx) = mpsc::channel::<String>(128);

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
            let mut ping_iv = tokio::time::interval(std::time::Duration::from_secs(20));
            ping_iv.set_missed_tick_behavior(tokio::time::MissedTickBehavior::Delay);
            ping_iv.tick().await;

            loop {
                tokio::select! {
                    _ = ping_iv.tick() => {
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
                                        shared.write().await.local_jid = jid.trim().to_string();
                                        info!(local_jid = %jid.trim(), "Jitsi XMPP resource bound");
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
                                    let (rjid, dname, lnick) = {
                                        let s = shared.read().await;
                                        (s.room_jid.clone(), s.display_name.clone(), s.local_nick.clone())
                                    };
                                    let pres = build_muc_presence(&rjid, &lnick, &dname, true, true, None);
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
                                    continue;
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
                                    let node_attr = q
                                        .attribute("node")
                                        .map(|n| format!(" node='{}'", xml_escape_attr(n)))
                                        .unwrap_or_default();
                                    let disco_reply = format!(
                                        "<iq id='{}' to='{}' type='result' xmlns='jabber:client'>\
                                         <query xmlns='http://jabber.org/protocol/disco#info'{node_attr}>\
                                         <identity category='client' name='Conflux' type='pc'/>\
                                         <feature var='urn:xmpp:jingle:1'/>\
                                         <feature var='urn:xmpp:jingle:apps:rtp:1'/>\
                                         <feature var='urn:xmpp:jingle:apps:rtp:audio'/>\
                                         <feature var='urn:xmpp:jingle:apps:rtp:video'/>\
                                         <feature var='urn:xmpp:jingle:transports:ice-udp:1'/>\
                                         <feature var='urn:xmpp:jingle:apps:dtls:0'/>\
                                         <feature var='urn:xmpp:jingle:transports:dtls-sctp:1'/>\
                                         <feature var='urn:ietf:rfc:5888'/>\
                                         <feature var='urn:ietf:rfc:5761'/>\
                                         <feature var='urn:ietf:rfc:4588'/>\
                                         <feature var='http://jitsi.org/tcc'/>\
                                         <feature var='http://jitsi.org/remb'/>\
                                         </query></iq>",
                                        xml_escape_attr(iq_id),
                                        xml_escape_attr(iq_from)
                                    );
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

                                if ptype == "unavailable" {
                                    if nick != lnick {
                                        shared.write().await.participants.remove(nick);
                                        let _ = events_tx.send(JitsiEvent::ParticipantLeft {
                                            nick: nick.to_string(),
                                        });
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
                                    if joined_muc {
                                        let _ = events_tx.send(JitsiEvent::StateChanged(JitsiState::Connected));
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

                                // Check Jitsi JSON-in-XMPP reactions (`<json-message>`)
                                if let Some(jm) = root
                                    .children()
                                    .find(|n| n.is_element() && n.tag_name().name() == "json-message")
                                    .and_then(|n| n.text())
                                    && let Ok(v) = serde_json::from_str::<serde_json::Value>(jm)
                                    && v.get("type").and_then(serde_json::Value::as_str)
                                        == Some("reactions")
                                    && let Some(arr) =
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
                                    continue;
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
            let _ = events_tx.send(JitsiEvent::StateChanged(JitsiState::Left));
        });

        *self.conn.lock().await = Some(ActiveJitsiConn { ws_tx, task });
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

    pub async fn leave(&self) -> Result<()> {
        if let Some(conn) = self.conn.lock().await.take() {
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
    let hand_el = match hand_raised_ts {
        Some(ts) => format!("<jitsi_participant_raisedHand>{ts}</jitsi_participant_raisedHand>"),
        None => "<jitsi_participant_raisedHand/>".to_string(),
    };
    format!(
        "<presence to='{}/{}' xmlns='jabber:client'>\
         <x xmlns='http://jabber.org/protocol/muc'/>\
         <c hash='sha-1' node='https://github.com/thake/conflux' ver='conflux1' xmlns='http://jabber.org/protocol/caps'/>\
         <nick xmlns='http://jabber.org/protocol/nick'>{}</nick>\
         <audiomuted>{}</audiomuted>\
         <videomuted>{}</videomuted>\
         {hand_el}\
         </presence>",
        xml_escape_attr(room_jid),
        xml_escape_attr(nick),
        xml_esc(display_name),
        audio_muted,
        video_muted,
    )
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
}
